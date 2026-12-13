//! Boot/session markers for automated VM smoke tests.
//!
//! Run by `mados-boot-report.service` after `graphical.target`. Writes
//! single-line machine-readable markers to stdout, which the unit routes to
//! the journal and the console (the serial port in test VMs):
//!
//!   MADOS_BOOT_OK version=… build=… kernel=… selinux=enforcing|permissive|disabled labels=ok|n/a|FILE:TYPE,…
//!                 state=running|degraded failed=…
//!                 greenboot=green|red|off|absent|… grub=ok|missing|unknown   (one line)
//!   MADOS_SESSION_OK type=wayland class=user desktop=… user=…   (or MADOS_SESSION_NONE)
//!   MADOS_APPS terminal=ok files=ok browser=ok settings=ok audio=ok
//!                                                        (dev images only; relayed
//!                                                        from `madosctl session-check`)
//!   MADOS_ASK opened=ok seconds=…                        (dev images; after the smoke test
//!                                                        pressed Meta+Space; or MADOS_ASK_NONE)
//!   MADOS_SHUTDOWN                                       (`--stop`, at shutdown)
//!
//! tests/smoke/vm_smoke.py waits for these strings. The format is a test
//! contract: change both together.

use crate::session_check;
use mados_core::{BuildInfo, Product};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const SYSTEMCTL: &str = "/usr/bin/systemctl";
const JOURNALCTL: &str = "/usr/bin/journalctl";
const STAT: &str = "/usr/bin/stat";
/// greenboot's health check (automatic rollback, ADR-004) and the GRUB
/// configuration whose boot counter makes the rollback happen.
const GREENBOOT_UNIT: &str = "greenboot-healthcheck.service";
const GRUB_CFG: &str = "/boot/grub2/grub.cfg";
/// Account database files and the SELinux type Fedora's policy gives them
/// (file_contexts). Anaconda once left some as etc_t (CI runs #15, #19);
/// mados-account-labels.service restores them at boot.
const ACCOUNT_LABELS: &[(&str, &str)] = &[
    ("/etc/passwd", "passwd_file_t"),
    ("/etc/group", "passwd_file_t"),
    ("/etc/shadow", "shadow_t"),
    ("/etc/gshadow", "shadow_t"),
    ("/etc/.pwd.lock", "passwd_file_t"),
];
/// Present only in development images (system/variants/dev).
const SESSION_CHECK_UNIT: &str = "/usr/lib/systemd/user/mados-session-check.service";
/// The session check may take up to 5 apps (with the store) x 90 s plus 30 s for audio
/// and 60 s for the sound device check;
/// matches vm_smoke.py's default --apps-timeout.
const SESSION_CHECK_WAIT: Duration = Duration::from_secs(600);

pub fn run(args: &[&str]) -> i32 {
    let mut timeout = Duration::from_secs(180);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--stop" => {
                println!("MADOS_SHUTDOWN");
                return 0;
            }
            "--session-timeout" => match it.next().and_then(|v| v.parse().ok()) {
                Some(s) => timeout = Duration::from_secs(s),
                None => return usage(),
            },
            _ => return usage(),
        }
    }

    let product = Product::load();
    let build = BuildInfo::load().map(|b| b.build_id).unwrap_or_else(|| "none".into());
    // --wait: block until startup finishes (this unit is Type=simple, so it
    // does not hold up startup itself) to report the final state.
    let state = systemctl(&["is-system-running", "--wait"]).unwrap_or_else(|| "unknown".into());
    let failed = systemctl(&["list-units", "--failed", "--plain", "--no-legend", "--no-pager"])
        .map(|out| {
            out.lines()
                .filter_map(|l| l.split_whitespace().next())
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    // Last log lines of failed units, so a failed smoke test is diagnosable
    // from the serial console alone.
    for unit in failed.split(',').filter(|u| !u.is_empty()).take(5) {
        let log = Command::new(JOURNALCTL)
            .args(["-b", "-u", unit, "-n", "5", "-o", "cat", "--no-pager"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        for line in log.lines().filter(|l| !l.trim().is_empty()) {
            println!("MADOS_UNIT_LOG {unit}: {}", line.chars().take(200).collect::<String>());
        }
    }
    // SELinux denials of this boot, so a policy or labelling problem is
    // diagnosable from the serial console too.
    let avc = Command::new(JOURNALCTL)
        .args(["-b", "-o", "cat", "--no-pager", "-n", "8", "--grep", "avc: +denied"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    for line in avc.lines().filter(|l| l.contains("avc:")) {
        println!("MADOS_AVC {}", line.chars().take(300).collect::<String>());
    }
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let selinux = selinux_mode(std::fs::read_to_string("/sys/fs/selinux/enforce").ok().as_deref());
    let labels = if selinux == "disabled" {
        "n/a".to_string()
    } else {
        // `stat` skips (and complains on stderr about) files that do not exist.
        let out = Command::new(STAT)
            .arg("--printf=%n %C\\n")
            .args(ACCOUNT_LABELS.iter().map(|(path, _)| path))
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        label_summary(&out)
    };
    // is-system-running --wait above has waited for the health check, which
    // is part of startup.
    let greenboot = greenboot_state(
        &systemctl(&[
            "show",
            "-p",
            "LoadState",
            "-p",
            "UnitFileState",
            "-p",
            "ActiveState",
            GREENBOOT_UNIT,
        ])
        .unwrap_or_default(),
    );
    let grub = match std::fs::read_to_string(GRUB_CFG) {
        Ok(cfg) if cfg.contains("boot_counter") => "ok",
        Ok(_) => "missing",
        Err(_) => "unknown",
    };
    println!(
        "MADOS_BOOT_OK version={} build={build} kernel={} selinux={selinux} labels={labels} state={state} failed={} \
         greenboot={greenboot} grub={grub}",
        product.version.full(),
        kernel.trim(),
        if failed.is_empty() { "none" } else { &failed }
    );

    let deadline = Instant::now() + timeout;
    loop {
        match graphical_session() {
            Ok(Some((s, uid))) => {
                println!("MADOS_SESSION_OK {s}");
                if Path::new(SESSION_CHECK_UNIT).exists() {
                    relay_session_check(uid, SESSION_CHECK_WAIT);
                }
                return 0;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_secs(2)),
            Ok(None) => {
                println!("MADOS_SESSION_NONE reason=timeout");
                return 0;
            }
            Err(e) => {
                println!("MADOS_SESSION_NONE reason=logind-error");
                eprintln!("cannot query logind: {e}");
                return 0;
            }
        }
    }
}

/// SELinux mode from the contents of /sys/fs/selinux/enforce (absent when
/// SELinux is disabled).
pub fn selinux_mode(enforce: Option<&str>) -> &'static str {
    match enforce.map(str::trim) {
        Some("1") => "enforcing",
        Some("0") => "permissive",
        Some(_) => "unknown",
        None => "disabled",
    }
}

/// Outcome of this boot's greenboot health check, from
/// `systemctl show -p LoadState -p UnitFileState -p ActiveState`.
pub fn greenboot_state(show: &str) -> String {
    let get = |key: &str| {
        show.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
            .unwrap_or("")
            .trim()
    };
    match (get("LoadState"), get("UnitFileState"), get("ActiveState")) {
        ("loaded", _, "active") => "green".into(),
        ("loaded", _, "failed") => "red".into(),
        ("loaded", "enabled", other) => {
            if other.is_empty() {
                "unknown".into()
            } else {
                other.into()
            }
        }
        ("loaded", _, _) => "off".into(),
        _ => "absent".into(),
    }
}

/// `ok` when every account database file listed in `stat --printf='%n %C\n'`
/// output has its expected SELinux type, else `NAME:TYPE,…` for those that
/// do not (`unknown` when `stat` printed nothing at all).
pub fn label_summary(stat_output: &str) -> String {
    let mut seen = 0;
    let mut bad = Vec::new();
    for line in stat_output.lines() {
        let Some((path, context)) = line.split_once(' ') else {
            continue;
        };
        let Some((_, expected)) = ACCOUNT_LABELS.iter().find(|(p, _)| *p == path) else {
            continue;
        };
        seen += 1;
        // user:role:type:level; `?` when the file has no label.
        let actual = context.split(':').nth(2).unwrap_or("unlabeled");
        if actual != *expected {
            let name = path.rsplit('/').next().unwrap_or(path);
            bad.push(format!("{name}:{actual}"));
        }
    }
    match (seen, bad.is_empty()) {
        (0, _) => "unknown".into(),
        (_, true) => "ok".into(),
        _ => bad.join(","),
    }
}

/// Waits for the dev session check's report and prints it as `MADOS_APPS`.
fn relay_session_check(uid: u32, timeout: Duration) {
    let path = Path::new("/run/user")
        .join(uid.to_string())
        .join(session_check::REPORT_FILE);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(r) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<session_check::Report>(&t).ok())
        {
            println!("MADOS_APPS {}", r.marker());
            relay_ask_check(
                &path.with_file_name(
                    Path::new(session_check::ASK_REPORT_FILE)
                        .file_name()
                        .expect("file name"),
                ),
            );
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    // Say whether the user's runtime directory was visible at all, so a
    // sandboxing problem is distinguishable from a session check that never ran.
    let runtime = if path.parent().is_some_and(|p| p.exists()) {
        "report-dir-present"
    } else if path.ancestors().nth(2).is_some_and(|p| p.exists()) {
        "runtime-dir-present"
    } else {
        "runtime-dir-missing"
    };
    println!("MADOS_APPS_NONE reason=timeout {runtime}");
}

/// Waits for the session check's Ask bar result (the smoke test presses
/// Meta+Space after `MADOS_APPS`) and prints it as `MADOS_ASK`.
fn relay_ask_check(path: &Path) {
    let deadline = Instant::now() + session_check::ASK_WAIT + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Some(r) = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<session_check::AskReport>(&t).ok())
        {
            println!("MADOS_ASK {}", r.marker());
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    println!("MADOS_ASK_NONE reason=timeout");
}

fn usage() -> i32 {
    eprintln!("usage: madosctl boot-report [--session-timeout SECS] | --stop");
    2
}

fn systemctl(args: &[&str]) -> Option<String> {
    let out = Command::new(SYSTEMCTL).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Finds an active graphical (wayland/x11) user session via logind; returns
/// its description and the owner's uid.
fn graphical_session() -> zbus::Result<Option<(String, u32)>> {
    zbus::block_on(async {
        let conn = zbus::Connection::system().await?;
        let mgr = zbus::Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await?;
        let sessions: Vec<(String, u32, String, String, zbus::zvariant::OwnedObjectPath)> =
            mgr.call("ListSessions", &()).await?;
        for (_id, uid, user, _seat, path) in sessions {
            let s = zbus::Proxy::new(&conn, "org.freedesktop.login1", path, "org.freedesktop.login1.Session").await?;
            let typ: String = s.get_property("Type").await?;
            let class: String = s.get_property("Class").await?;
            let state: String = s.get_property("State").await?;
            if (typ == "wayland" || typ == "x11") && class == "user" && state == "active" {
                let desktop: String = s.get_property("Desktop").await.unwrap_or_default();
                return Ok(Some((
                    format!(
                        "type={typ} class={class} desktop={} user={user}",
                        if desktop.is_empty() { "unknown" } else { &desktop }
                    ),
                    uid,
                )));
            }
        }
        Ok(None)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn selinux_modes() {
        assert_eq!(super::selinux_mode(Some("1\n")), "enforcing");
        assert_eq!(super::selinux_mode(Some("0")), "permissive");
        assert_eq!(super::selinux_mode(None), "disabled");
    }

    #[test]
    fn greenboot_states() {
        let show = |load: &str, file: &str, active: &str| {
            super::greenboot_state(&format!(
                "LoadState={load}\nUnitFileState={file}\nActiveState={active}\n"
            ))
        };
        assert_eq!(show("loaded", "enabled", "active"), "green");
        assert_eq!(show("loaded", "enabled", "failed"), "red");
        assert_eq!(show("loaded", "enabled", "activating"), "activating");
        assert_eq!(show("loaded", "disabled", "inactive"), "off");
        assert_eq!(show("not-found", "", "inactive"), "absent");
    }

    #[test]
    fn label_summaries() {
        let good = "/etc/passwd system_u:object_r:passwd_file_t:s0\n\
                    /etc/group system_u:object_r:passwd_file_t:s0\n\
                    /etc/shadow system_u:object_r:shadow_t:s0\n\
                    /etc/gshadow system_u:object_r:shadow_t:s0\n";
        assert_eq!(super::label_summary(good), "ok");
        // What an Anaconda install left behind (CI run #19).
        let bad = "/etc/passwd system_u:object_r:passwd_file_t:s0\n\
                   /etc/shadow system_u:object_r:etc_t:s0\n\
                   /etc/gshadow system_u:object_r:etc_t:s0\n\
                   /etc/.pwd.lock ?\n";
        assert_eq!(
            super::label_summary(bad),
            "shadow:etc_t,gshadow:etc_t,.pwd.lock:unlabeled"
        );
        assert_eq!(super::label_summary(""), "unknown");
        assert_eq!(
            super::label_summary("/etc/hostname system_u:object_r:etc_t:s0\n"),
            "unknown"
        );
    }
}
