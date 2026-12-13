//! `madosctl health-check`: the boot health check behind automatic rollback
//! (ADR-004).
//!
//! greenboot (Fedora's boot health framework, upstream) runs it on every boot
//! from `/usr/lib/greenboot/check/required.d/`. A non-zero exit marks the boot
//! unhealthy: greenboot reboots up to `GREENBOOT_MAX_BOOT_ATTEMPTS` times and
//! then returns to the previous deployment (`bootc rollback`).
//!
//! Checks, each printed as one `MADOS_HEALTH check=… result=ok|fail …` line:
//!
//!   system-service   mados-daemon starts and answers on the system bus; without
//!                    it Settings cannot install or roll back updates
//!   display-manager  when the system boots to the desktop (graphical.target),
//!                    the login manager becomes active
//!
//! A failed check fails the boot only when a previous deployment exists:
//! with nothing to return to, rebooting would only repeat the failure, so the
//! problem is reported and the boot is left alone.
//!
//! Programs are run by fixed absolute paths with fixed arguments.

use std::process::Command;
use std::time::{Duration, Instant};

const SYSTEMCTL: &str = "/usr/bin/systemctl";
const BOOTC: &str = "/usr/bin/bootc";
const DISPLAY_MANAGER: &str = "display-manager.service";
/// How long the login manager may take to start (it starts in parallel with
/// the health check, which runs before boot-complete.target).
const DEFAULT_WAIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub fn run(args: &[&str]) -> i32 {
    let mut wait = DEFAULT_WAIT;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--wait" => match it.next().and_then(|v| v.parse().ok()) {
                Some(s) => wait = Duration::from_secs(s),
                None => return usage(),
            },
            _ => return usage(),
        }
    }

    let results = [check_system_service(), check_display_manager(wait)];
    for r in &results {
        println!(
            "MADOS_HEALTH check={} result={} {}",
            r.name,
            if r.ok { "ok" } else { "fail" },
            r.detail
        );
    }
    let (code, message) = verdict(&results, has_rollback());
    println!("{message}");
    code
}

fn usage() -> i32 {
    eprintln!("usage: madosctl health-check [--wait SECS]");
    2
}

/// Exit code and summary for greenboot: fail (1) only when something failed
/// and there is a previous deployment to return to.
pub fn verdict(results: &[CheckResult], rollback_available: bool) -> (i32, String) {
    let failed: Vec<&str> = results.iter().filter(|r| !r.ok).map(|r| r.name).collect();
    match (failed.is_empty(), rollback_available) {
        (true, _) => (0, "healthy".into()),
        (false, true) => (1, format!("unhealthy ({}): boot marked failed", failed.join(", "))),
        (false, false) => (
            0,
            format!(
                "unhealthy ({}): no previous version to return to, boot not marked failed",
                failed.join(", ")
            ),
        ),
    }
}

fn check_system_service() -> CheckResult {
    let r: zbus::Result<u32> = zbus::block_on(async {
        let conn = zbus::Connection::system().await?;
        mados_api::SystemProxy::new(&conn).await?.api_level().await
    });
    CheckResult {
        name: "system-service",
        ok: r.is_ok(),
        detail: match r {
            Ok(level) => format!("api_level={level}"),
            Err(e) => format!("error={}", one_line(&e.to_string())),
        },
    }
}

/// State of the display manager, from `systemctl show -p Id -p LoadState -p ActiveState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DmState {
    Active(String),
    Failed(String),
    /// No display manager is installed or enabled.
    Missing,
    /// Not active yet (inactive, activating, auto-restart, …).
    Pending(String),
}

pub fn parse_dm_state(show: &str) -> DmState {
    let get = |key: &str| {
        show.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let (id, load, active) = (get("Id"), get("LoadState"), get("ActiveState"));
    if load != "loaded" || id == DISPLAY_MANAGER {
        // An unresolved alias keeps its own name as Id.
        return DmState::Missing;
    }
    match active.as_str() {
        "active" => DmState::Active(id),
        "failed" => DmState::Failed(id),
        _ => DmState::Pending(format!("{id}:{active}")),
    }
}

fn check_display_manager(wait: Duration) -> CheckResult {
    let fail = |detail: String| CheckResult {
        name: "display-manager",
        ok: false,
        detail,
    };
    let target = systemctl(&["get-default"]).unwrap_or_default();
    if target != "graphical.target" {
        return CheckResult {
            name: "display-manager",
            ok: true,
            detail: format!(
                "not-used default={}",
                if target.is_empty() { "unknown" } else { &target }
            ),
        };
    }
    let started = Instant::now();
    loop {
        let show = systemctl(&[
            "show",
            "-p",
            "Id",
            "-p",
            "LoadState",
            "-p",
            "ActiveState",
            DISPLAY_MANAGER,
        ])
        .unwrap_or_default();
        match parse_dm_state(&show) {
            DmState::Active(id) => {
                return CheckResult {
                    name: "display-manager",
                    ok: true,
                    detail: format!("unit={id} after={}s", started.elapsed().as_secs()),
                }
            }
            DmState::Failed(id) => return fail(format!("unit={id} state=failed")),
            DmState::Missing => return fail("unit=none".into()),
            DmState::Pending(state) if started.elapsed() >= wait => {
                return fail(format!("unit={state} timeout={}s", wait.as_secs()))
            }
            DmState::Pending(_) => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

/// True when bootc reports a rollback deployment.
fn has_rollback() -> bool {
    Command::new(BOOTC)
        .args(["status", "--format=json", "--format-version=1"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| rollback_in_status(&String::from_utf8_lossy(&o.stdout)))
}

/// Whether `bootc status --format=json` output names a rollback deployment.
pub fn rollback_in_status(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.pointer("/status/rollback").cloned())
        .is_some_and(|r| !r.is_null())
}

fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new(SYSTEMCTL).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn one_line(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .take(160)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(name: &'static str, ok: bool) -> CheckResult {
        CheckResult {
            name,
            ok,
            detail: String::new(),
        }
    }

    #[test]
    fn verdicts() {
        let good = [result("system-service", true), result("display-manager", true)];
        assert_eq!(verdict(&good, true).0, 0);
        assert_eq!(verdict(&good, false).0, 0);
        let bad = [result("system-service", false), result("display-manager", true)];
        let (code, msg) = verdict(&bad, true);
        assert_eq!(code, 1);
        assert!(msg.contains("system-service"), "{msg}");
        // Nothing to roll back to: report, but do not send greenboot into reboots.
        let (code, msg) = verdict(&bad, false);
        assert_eq!(code, 0);
        assert!(msg.contains("no previous version"), "{msg}");
    }

    #[test]
    fn display_manager_states() {
        let show = |id: &str, load: &str, active: &str| format!("Id={id}\nLoadState={load}\nActiveState={active}\n");
        assert_eq!(
            parse_dm_state(&show("plasmalogin.service", "loaded", "active")),
            DmState::Active("plasmalogin.service".into())
        );
        assert_eq!(
            parse_dm_state(&show("plasmalogin.service", "loaded", "failed")),
            DmState::Failed("plasmalogin.service".into())
        );
        assert_eq!(
            parse_dm_state(&show("plasmalogin.service", "loaded", "activating")),
            DmState::Pending("plasmalogin.service:activating".into())
        );
        // No display manager enabled: the alias does not resolve.
        assert_eq!(
            parse_dm_state(&show("display-manager.service", "not-found", "inactive")),
            DmState::Missing
        );
        assert_eq!(parse_dm_state(""), DmState::Missing);
    }

    #[test]
    fn rollback_detection() {
        let with = r#"{"apiVersion":"org.containers.bootc/v1","kind":"BootcHost",
            "status":{"booted":{"image":null},"staged":null,"rollback":{"image":null}}}"#;
        let without = r#"{"status":{"booted":{"image":null},"staged":null,"rollback":null}}"#;
        assert!(rollback_in_status(with));
        assert!(!rollback_in_status(without));
        assert!(!rollback_in_status("not json"));
        assert!(!rollback_in_status("{}"));
    }
}
