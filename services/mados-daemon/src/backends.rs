//! Production backends: polkit, logind, bootc and system cleanup.

use crate::{Authorizer, BoxFuture, CleanupBackend, PowerAction, PowerBackend, UpdateBackend};
use mados_api::cleanup::{self, disk_usage, Entry, Item, Outcome};
use mados_api::{Deployment, UpdateStatus};
use mados_core::log_warn;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use zbus::zvariant::Value as ZValue;
use zbus::{proxy, Connection};

#[proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
trait PolkitAuthority {
    #[allow(clippy::type_complexity)]
    fn check_authorization(
        &self,
        subject: &(&str, HashMap<&str, ZValue<'_>>),
        action_id: &str,
        details: &HashMap<&str, &str>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<(bool, bool, HashMap<String, String>)>;
}

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait LogindManager {
    fn power_off(&self, interactive: bool) -> zbus::Result<()>;
    fn reboot(&self, interactive: bool) -> zbus::Result<()>;
}

/// polkit `CheckAuthorizationFlags.AllowUserInteraction`.
const POLKIT_ALLOW_USER_INTERACTION: u32 = 1;

/// Authorizes callers with polkit, using the caller's unique bus name as the
/// subject (`system-bus-name`), so polkit evaluates the *caller's* identity
/// and session, never the daemon's.
pub struct PolkitAuthorizer {
    conn: Connection,
}

impl PolkitAuthorizer {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }
}

impl Authorizer for PolkitAuthorizer {
    fn check<'a>(&'a self, sender: &'a str, action: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let proxy = PolkitAuthorityProxy::new(&self.conn).await.map_err(|e| e.to_string())?;
            let mut subject_details = HashMap::new();
            subject_details.insert("name", ZValue::from(sender));
            let (authorized, _challenge, _) = proxy
                .check_authorization(
                    &("system-bus-name", subject_details),
                    action,
                    &HashMap::new(),
                    POLKIT_ALLOW_USER_INTERACTION,
                    "",
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(authorized)
        })
    }
}

/// Performs power actions through systemd-logind.
pub struct LogindPower {
    conn: Connection,
}

impl LogindPower {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }
}

impl PowerBackend for LogindPower {
    fn execute(&self, action: PowerAction) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let proxy = LogindManagerProxy::new(&self.conn).await.map_err(|e| e.to_string())?;
            // interactive=false: authorization already happened in polkit
            // against the original caller.
            match action {
                PowerAction::PowerOff => proxy.power_off(false).await,
                PowerAction::Reboot => proxy.reboot(false).await,
            }
            .map_err(|e| e.to_string())
        })
    }
}

/// Reads deployment status from `bootc status` and runs `bootc upgrade` and
/// `bootc rollback`.
///
/// Those two run in their own transient unit (`systemd-run --wait`), not in
/// the daemon's sandbox: `RestrictSUIDSGID=` answers openat2 with ENOSYS and
/// refuses set-uid files such as sudo, and `NoNewPrivileges=` keeps SELinux
/// from giving bootc its own domain (ADR-004, "Updates from Settings").
#[derive(Clone)]
pub struct BootcUpdates {
    pub bootc: PathBuf,
    pub systemd_run: PathBuf,
    pub journalctl: PathBuf,
    pub timeout: Duration,
}

impl Default for BootcUpdates {
    fn default() -> Self {
        Self {
            bootc: PathBuf::from("/usr/bin/bootc"),
            systemd_run: PathBuf::from("/usr/bin/systemd-run"),
            journalctl: PathBuf::from("/usr/bin/journalctl"),
            timeout: Duration::from_secs(30),
        }
    }
}

/// Upper bound for downloading and staging an update.
const STAGE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Upper bound for fetching update metadata or switching deployments.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5 * 60);

impl BootcUpdates {
    /// Runs `bootc args` in its own unit and waits for it. The unit writes to
    /// the journal, not to pipes of the daemon: systemd would have to take
    /// those over, and SELinux refused that in the VM test.
    fn run_in_unit(&self, args: &[&str], timeout: Duration) -> Result<(), String> {
        let name = format!("bootc {}", args.join(" "));
        let unit = format!("mados-{}.service", name.replace(" --", "-").replace(' ', "-"));
        let unit_arg = format!("--unit={unit}");
        let limit = format!("--property=RuntimeMaxSec={}", timeout.as_secs());
        let bootc = self.bootc.to_string_lossy();
        let mut full = vec!["--quiet", "--collect", "--wait", &unit_arg, &limit, "--", &bootc];
        full.extend(args);
        // systemd ends the unit at the limit; stop waiting only after that.
        let (ok, _, err) = run_program(&self.systemd_run, &full, timeout + Duration::from_secs(30), b"")?;
        if ok {
            return Ok(());
        }
        // systemd-run explains itself only when the unit did not start.
        let reason = if err.is_empty() { self.last_message(&unit) } else { err };
        log_warn!("{name} failed: {reason}");
        Err(format!("{name} failed: {reason}"))
    }

    /// The last line a unit's process wrote to the journal: bootc's error.
    fn last_message(&self, unit: &str) -> String {
        let source = format!("_SYSTEMD_UNIT={unit}");
        let args = ["--boot", "--no-pager", "--output=cat", "--lines=1", &source];
        match run_program(&self.journalctl, &args, self.timeout, b"") {
            Ok((true, out, _)) if !out.trim().is_empty() => out.trim().to_string(),
            _ => format!("see `journalctl -u {unit}`"),
        }
    }
}

impl UpdateBackend for BootcUpdates {
    fn status(&self) -> BoxFuture<'_, UpdateStatus> {
        let bootc = self.bootc.clone();
        let timeout = self.timeout;
        Box::pin(blocking::unblock(move || run_bootc_status(&bootc, timeout)))
    }

    fn check(&self) -> BoxFuture<'_, Result<UpdateStatus, String>> {
        let this = self.clone();
        Box::pin(blocking::unblock(move || {
            // Fetches metadata only; bootc records the result as cachedUpdate.
            this.run_in_unit(&["upgrade", "--check"], CHECK_TIMEOUT)?;
            Ok(run_bootc_status(&this.bootc, this.timeout))
        }))
    }

    fn stage(&self) -> BoxFuture<'_, Result<String, String>> {
        let this = self.clone();
        Box::pin(blocking::unblock(move || {
            // No --apply: the new deployment takes effect at the next boot,
            // never as an automatic reboot.
            this.run_in_unit(&["upgrade"], STAGE_TIMEOUT)?;
            Ok("Update installed. Restart to use it; the current version stays available for rollback.".into())
        }))
    }

    fn rollback(&self) -> BoxFuture<'_, Result<String, String>> {
        let this = self.clone();
        Box::pin(blocking::unblock(move || {
            this.run_in_unit(&["rollback"], CHECK_TIMEOUT)?;
            Ok("Rollback prepared. Restart to boot the previous version.".into())
        }))
    }
}

fn unavailable(message: impl Into<String>) -> UpdateStatus {
    UpdateStatus {
        schema: 1,
        available: false,
        message: Some(message.into()),
        ..Default::default()
    }
}

/// Runs bootc with fixed arguments and a deadline; returns stdout.
fn run_bootc(bootc: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    if !bootc.exists() {
        return Err("bootc is not installed; this system is not image-based".into());
    }
    match run_program(bootc, args, timeout, b"")? {
        (true, out, _) => Ok(out),
        (false, _, err) => {
            log_warn!("bootc {} failed: {err}", args.join(" "));
            Err(format!("bootc {} failed: {err}", args.join(" ")))
        }
    }
}

/// errno "Text file busy" (Linux).
const ETXTBSY: i32 = 26;

/// Runs `program` (absolute path) with fixed `args`, `input` on stdin, the C
/// locale and a deadline. Returns (succeeded, stdout, stderr); `Err` when it
/// could not run or timed out.
fn run_program(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    input: &[u8],
) -> Result<(bool, String, String), String> {
    let name = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let spawn = || {
        Command::new(program)
            .args(args)
            // Output is parsed and logged; keep it in one language.
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    // "Text file busy": the program file was just written and another
    // thread's child, between fork and exec, still holds it open. Happens
    // with freshly written test tools; retry briefly.
    let mut tries = 0;
    let mut child = loop {
        match spawn() {
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            other => break other.map_err(|e| format!("cannot run {name}: {e}"))?,
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        // A closed pipe (the program did not read) is fine.
        let _ = std::io::Write::write_all(&mut stdin, input);
    }
    // Drain pipes on threads so a chatty child cannot block on a full pipe.
    let mut out_pipe = child.stdout.take().expect("piped");
    let mut err_pipe = child.stderr.take().expect("piped");
    let out_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut out_pipe, &mut v);
        v
    });
    let err_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = std::io::Read::read_to_end(&mut err_pipe, &mut v);
        v
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                log_warn!("{name} {} timed out after {timeout:?}", args.join(" "));
                return Err(format!("{name} {} timed out", args.join(" ")));
            }
            Err(e) => return Err(format!("{name} wait failed: {e}")),
        }
    };
    let stdout = String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_t.join().unwrap_or_default())
        .trim()
        .to_string();
    // Failures are logged by the caller: for some (Flatpak answering "n")
    // a non-zero exit is the expected answer.
    Ok((status.success(), stdout, stderr))
}

fn run_bootc_status(bootc: &Path, timeout: Duration) -> UpdateStatus {
    match run_bootc(bootc, &["status", "--format=json", "--format-version=1"], timeout) {
        Ok(json) => parse_bootc_status(&json),
        Err(e) => unavailable(e),
    }
}

/// Parses `bootc status --format=json --format-version=1` output leniently.
pub fn parse_bootc_status(json: &str) -> UpdateStatus {
    let v: Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(e) => return unavailable(format!("unparseable bootc status: {e}")),
    };
    let status = &v["status"];
    // ImageStatus object -> Deployment (same shape for "image" and "cachedUpdate").
    let image = |img: &Value| -> Option<Deployment> {
        if img.is_null() || !img.is_object() {
            return None;
        }
        let s = |val: &Value| val.as_str().map(str::to_string);
        Some(Deployment {
            image: s(&img["image"]["image"]),
            version: s(&img["version"]),
            timestamp: s(&img["timestamp"]),
            digest: s(&img["imageDigest"]),
        })
    };
    let dep = |key: &str| -> Option<Deployment> { image(status.get(key)?.get("image")?) };
    let cached_update = status.get("booted").and_then(|b| b.get("cachedUpdate")).and_then(image);
    let booted = dep("booted");
    UpdateStatus {
        schema: 1,
        available: booted.is_some(),
        staged: dep("staged"),
        rollback: dep("rollback"),
        cached_update,
        message: if booted.is_none() {
            Some("system is not booted from a bootc deployment".into())
        } else {
            None
        },
        booted,
    }
}

// ---------------------------------------------------------------- cleanup

/// Upper bound for vacuuming the journal or removing runtimes.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Upper bound for asking Flatpak what is unused.
const FLATPAK_LIST_TIMEOUT: Duration = Duration::from_secs(60);

/// The system part of "Free up space", on the real system.
pub struct SystemCleanup {
    /// `/` (a test directory in tests).
    pub root: PathBuf,
    pub journalctl: PathBuf,
    pub flatpak: PathBuf,
}

impl Default for SystemCleanup {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/"),
            journalctl: PathBuf::from("/usr/bin/journalctl"),
            flatpak: PathBuf::from("/usr/bin/flatpak"),
        }
    }
}

/// journald's archived files: `system@….journal`, `user-1000@….journal~`.
/// The active files (`system.journal`) are never counted or removed.
pub fn is_archived_journal(name: &str) -> bool {
    name.contains('@') && (name.ends_with(".journal") || name.ends_with(".journal~"))
}

fn older_than(m: &std::fs::Metadata, now: SystemTime, days: u64) -> bool {
    m.modified()
        .ok()
        .and_then(|t| now.duration_since(t).ok())
        .is_some_and(|age| age > Duration::from_secs(days * 86_400))
}

/// Parses the list `flatpak uninstall --unused` prints before its question:
/// `  1.\t\torg.freedesktop.Platform\t23.08\tr` → ("org.freedesktop.Platform", "23.08").
pub fn parse_unused_runtimes(out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').map(str::trim).filter(|f| !f.is_empty()).collect();
            let n = f.first()?.strip_suffix('.')?;
            (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && f.len() >= 3)
                .then(|| (f[1].to_string(), f[2].to_string()))
        })
        .collect()
}

/// Parses a size as Flatpak prints it (GLib's `g_format_size`, SI units):
/// "789.5 kB", "1.2 GB", "512 bytes".
pub fn parse_flatpak_size(s: &str) -> Option<u64> {
    let s = s.trim().replace('\u{a0}', " ");
    let (num, unit) = s.split_once(' ')?;
    let num: f64 = num.replace(',', ".").parse().ok()?;
    let mult = match unit.trim() {
        "bytes" | "byte" | "B" => 1.0,
        "kB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((num * mult) as u64)
}

/// Installed size by (id, branch) from `flatpak list --columns=application,branch,size`.
pub fn parse_runtime_sizes(out: &str) -> Vec<((String, String), u64)> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').map(str::trim).collect();
            let [id, branch, size] = f.as_slice() else { return None };
            Some(((id.to_string(), branch.to_string()), parse_flatpak_size(size)?))
        })
        .collect()
}

impl SystemCleanup {
    fn journal(&self, now: SystemTime) -> Entry {
        let mut e = Entry::new(Item::SystemLogs);
        let Ok(machines) = std::fs::read_dir(self.root.join("var/log/journal")) else {
            return e;
        };
        for dir in machines
            .filter_map(|d| d.ok())
            .filter(|d| d.file_type().is_ok_and(|t| t.is_dir()))
        {
            let Ok(files) = std::fs::read_dir(dir.path()) else {
                continue;
            };
            for f in files.filter_map(|f| f.ok()) {
                let Ok(m) = f.metadata() else { continue };
                if m.is_file()
                    && is_archived_journal(&f.file_name().to_string_lossy())
                    && older_than(&m, now, cleanup::LOG_AGE_DAYS)
                {
                    e.bytes += disk_usage(&m);
                    e.count += 1;
                }
            }
        }
        e
    }

    fn coredump_dir(&self) -> PathBuf {
        self.root.join("var/lib/systemd/coredump")
    }

    fn crash_reports(&self) -> Entry {
        let mut e = Entry::new(Item::CrashReports);
        if let Ok(rd) = std::fs::read_dir(self.coredump_dir()) {
            for f in rd.filter_map(|f| f.ok()) {
                if let Ok(m) = f.metadata() {
                    if m.is_file() {
                        e.bytes += disk_usage(&m);
                        e.count += 1;
                    }
                }
            }
        }
        e
    }

    /// Asks Flatpak which system runtimes are unused. Flatpak has no
    /// dry run, so it is asked to uninstall them and told "n" at its
    /// question; nothing changes.
    fn runtimes(&self) -> Entry {
        let mut e = Entry::new(Item::UnusedRuntimes);
        if !self.flatpak.exists() {
            return e;
        }
        let unused = match run_program(
            &self.flatpak,
            &["uninstall", "--system", "--unused"],
            FLATPAK_LIST_TIMEOUT,
            b"n\n",
        ) {
            // Exit status 1 is the answer "n"; the list comes first either way.
            Ok((_, out, _)) => parse_unused_runtimes(&out),
            Err(why) => return Entry::failed(Item::UnusedRuntimes, why),
        };
        if unused.is_empty() {
            return e;
        }
        let sizes = match run_program(
            &self.flatpak,
            &["list", "--system", "--runtime", "--columns=application,branch,size"],
            FLATPAK_LIST_TIMEOUT,
            b"",
        ) {
            Ok((true, out, _)) => parse_runtime_sizes(&out),
            _ => Vec::new(),
        };
        e.count = unused.len() as u64;
        for r in &unused {
            e.bytes += sizes.iter().find(|(k, _)| k == r).map(|(_, b)| *b).unwrap_or(0);
        }
        e.names = unused
            .iter()
            .take(5)
            .map(|(id, branch)| format!("{id} {branch}"))
            .collect();
        e
    }

    pub fn scan_now(&self) -> Vec<Entry> {
        let now = SystemTime::now();
        vec![self.journal(now), self.crash_reports(), self.runtimes()]
    }

    fn clean_item(&self, item: Item) -> Result<u64, String> {
        match item {
            Item::SystemLogs => {
                let before = self.journal(SystemTime::now()).bytes;
                if before == 0 {
                    return Ok(0);
                }
                let arg = format!("--vacuum-time={}d", cleanup::LOG_AGE_DAYS);
                match run_program(&self.journalctl, &[arg.as_str()], CLEANUP_TIMEOUT, b"")? {
                    (true, ..) => Ok(before.saturating_sub(self.journal(SystemTime::now()).bytes)),
                    (false, _, err) => Err(format!("journalctl failed: {err}")),
                }
            }
            Item::CrashReports => {
                let mut freed = 0;
                let mut error = None;
                if let Ok(rd) = std::fs::read_dir(self.coredump_dir()) {
                    for f in rd.filter_map(|f| f.ok()) {
                        let Ok(m) = f.metadata() else { continue };
                        if !m.is_file() {
                            continue;
                        }
                        match std::fs::remove_file(f.path()) {
                            Ok(()) => freed += disk_usage(&m),
                            Err(e) => error = Some(e.to_string()),
                        }
                    }
                }
                match error {
                    Some(e) if freed == 0 => Err(e),
                    _ => Ok(freed),
                }
            }
            Item::UnusedRuntimes => {
                let before = self.runtimes();
                if let Some(p) = before.problem {
                    return Err(p);
                }
                if before.count == 0 {
                    return Ok(0);
                }
                match run_program(
                    &self.flatpak,
                    &["uninstall", "--system", "--unused", "--noninteractive", "-y"],
                    CLEANUP_TIMEOUT,
                    b"",
                )? {
                    (true, ..) => Ok(before.bytes.saturating_sub(self.runtimes().bytes)),
                    (false, _, err) => Err(format!("flatpak failed: {err}")),
                }
            }
            other => Err(format!("{} is not a system item", other.id())),
        }
    }

    pub fn clean_now(&self, items: &[Item]) -> Outcome {
        let mut out = Outcome {
            schema: cleanup::CLEANUP_SCHEMA,
            ..Default::default()
        };
        for item in Item::SYSTEM.into_iter().filter(|i| items.contains(i)) {
            match self.clean_item(item) {
                Ok(b) => out.freed.push((item, b)),
                Err(e) => {
                    log_warn!("cleanup of {} failed: {e}", item.id());
                    out.failed.push((item, e));
                }
            }
        }
        out
    }
}

impl CleanupBackend for SystemCleanup {
    fn scan(&self) -> BoxFuture<'_, Vec<Entry>> {
        Box::pin(async move {
            let me = SystemCleanup {
                root: self.root.clone(),
                journalctl: self.journalctl.clone(),
                flatpak: self.flatpak.clone(),
            };
            blocking::unblock(move || me.scan_now()).await
        })
    }

    fn clean(&self, items: Vec<Item>) -> BoxFuture<'_, Outcome> {
        Box::pin(async move {
            let me = SystemCleanup {
                root: self.root.clone(),
                journalctl: self.journalctl.clone(),
                flatpak: self.flatpak.clone(),
            };
            blocking::unblock(move || me.clean_now(&items)).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "apiVersion": "org.containers.bootc/v1", "kind": "BootcHost",
      "spec": {"image": {"image": "ghcr.io/madgenius9/mados:dev", "transport": "registry"}},
      "status": {
        "staged": null,
        "booted": {"image": {"image": {"image": "ghcr.io/madgenius9/mados:dev", "transport": "registry"},
                   "version": "0.1.0-dev", "timestamp": "2026-10-06T00:00:00Z", "imageDigest": "sha256:aaa"},
                   "pinned": false},
        "rollback": {"image": {"image": {"image": "ghcr.io/madgenius9/mados:dev", "transport": "registry"},
                   "version": "0.1.0-dev", "timestamp": "2026-10-01T00:00:00Z", "imageDigest": "sha256:bbb"}}
      }
    }"#;

    #[test]
    fn parses_bootc_status() {
        let s = parse_bootc_status(SAMPLE);
        assert!(s.available);
        let booted = s.booted.unwrap();
        assert_eq!(booted.image.as_deref(), Some("ghcr.io/madgenius9/mados:dev"));
        assert_eq!(booted.digest.as_deref(), Some("sha256:aaa"));
        assert!(s.staged.is_none());
        assert_eq!(s.rollback.unwrap().digest.as_deref(), Some("sha256:bbb"));
    }

    #[test]
    fn handles_garbage_and_non_bootc() {
        assert!(!parse_bootc_status("not json").available);
        let s = parse_bootc_status(r#"{"status":{"booted":null}}"#);
        assert!(!s.available);
        assert!(s.message.is_some());
    }

    /// Writes a fake `bootc` that logs its arguments and answers like bootc.
    fn fake_bootc(dir: &std::path::Path, fail_upgrade: bool) -> PathBuf {
        let path = dir.join("bootc");
        let status = SAMPLE.replace(
            r#""pinned": false},"#,
            r#""pinned": false, "cachedUpdate": {"image": {"image": "ghcr.io/madgenius9/mados:dev", "transport": "registry"}, "version": "0.1.1-dev", "timestamp": "2026-10-07T00:00:00Z", "imageDigest": "sha256:ccc"}},"#,
        );
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\ncase \"$1\" in\n  status) cat <<'JSON'\n{status}\nJSON\n  ;;\n  upgrade) {upgrade} ;;\n  rollback) echo 'Next boot: rollback deployment' ;;\nesac\n",
            log = dir.join("calls.log").display(),
            upgrade = if fail_upgrade { "echo 'error: registry unreachable' >&2; exit 1" } else { "echo staged" },
        );
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A stand-in for systemd-run: logs its options, then runs the command
    /// with its output in the "journal", journal.log.
    fn fake_systemd_run(dir: &std::path::Path) -> PathBuf {
        script(
            dir,
            "systemd-run",
            &format!(
                "cd '{}'\nwhile [ \"$1\" != -- ]; do echo \"$1\" >> unit.log; shift; done\nshift\nexec \"$@\" >> journal.log 2>&1",
                dir.display()
            ),
        )
    }

    fn fake_updates(dir: &std::path::Path, fail_upgrade: bool) -> BootcUpdates {
        BootcUpdates {
            bootc: fake_bootc(dir, fail_upgrade),
            systemd_run: fake_systemd_run(dir),
            journalctl: script(
                dir,
                "journalctl",
                &format!("tail -n 1 '{}'", dir.join("journal.log").display()),
            ),
            timeout: Duration::from_secs(10),
        }
    }

    #[test]
    fn check_stage_and_rollback_use_fixed_bootc_commands() {
        let d = tempfile::tempdir().unwrap();
        let b = fake_updates(d.path(), false);
        let st = zbus::block_on(b.check()).unwrap();
        assert!(st.available);
        let upd = st.cached_update.expect("cached update parsed");
        assert_eq!(
            (upd.version.as_deref(), upd.digest.as_deref()),
            (Some("0.1.1-dev"), Some("sha256:ccc"))
        );
        assert!(zbus::block_on(b.stage()).unwrap().contains("Restart"));
        assert!(zbus::block_on(b.rollback()).unwrap().contains("previous version"));
        let calls = std::fs::read_to_string(d.path().join("calls.log")).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "upgrade --check",
                "status --format=json --format-version=1",
                "upgrade",
                "rollback"
            ]
        );
        // Upgrade and rollback run in their own unit, status in the daemon.
        let unit = std::fs::read_to_string(d.path().join("unit.log")).unwrap();
        assert_eq!(unit.lines().filter(|l| *l == "--wait").count(), 3);
        assert!(unit.lines().any(|l| l == "--property=RuntimeMaxSec=3600"), "{unit}");
        let names: Vec<_> = unit.lines().filter_map(|l| l.strip_prefix("--unit=")).collect();
        assert_eq!(
            names,
            [
                "mados-bootc-upgrade-check.service",
                "mados-bootc-upgrade.service",
                "mados-bootc-rollback.service"
            ]
        );
    }

    #[test]
    fn failed_upgrade_reports_stderr() {
        let d = tempfile::tempdir().unwrap();
        let b = fake_updates(d.path(), true);
        let err = zbus::block_on(b.stage()).unwrap_err();
        assert!(err.contains("registry unreachable"), "{err}");
        assert!(
            zbus::block_on(b.check()).is_err(),
            "check fails when upgrade --check fails"
        );
    }

    #[test]
    fn missing_bootc_binary() {
        let s = run_bootc_status(std::path::Path::new("/nonexistent/bootc"), Duration::from_secs(1));
        assert!(!s.available);
    }

    fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn aged(path: &std::path::Path, bytes: usize, days: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![b'x'; bytes]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(days * 86_400);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    const UNUSED: &str = "\n\n 1.\t   \torg.freedesktop.Platform.openh264\t2.5.1\tr\n 2.\t   \torg.kde.Platform\t6.7\tr\n\nProceed with these changes to the system installation? [Y/n]: n\n";

    #[test]
    fn parses_flatpak_output() {
        assert_eq!(
            parse_unused_runtimes(UNUSED),
            [
                ("org.freedesktop.Platform.openh264".to_string(), "2.5.1".to_string()),
                ("org.kde.Platform".to_string(), "6.7".to_string())
            ]
        );
        assert!(parse_unused_runtimes("Nothing unused to uninstall\n").is_empty());
        assert!(parse_unused_runtimes(
            "These runtimes in installation 'system' are pinned and won't be removed; see flatpak-pin(1):\n  runtime/org.x/x86_64/1\n"
        )
        .is_empty());
        assert_eq!(parse_flatpak_size("789.5 kB"), Some(789_500));
        assert_eq!(parse_flatpak_size("1.2\u{a0}GB"), Some(1_200_000_000));
        assert_eq!(parse_flatpak_size("512 bytes"), Some(512));
        assert_eq!(parse_flatpak_size("lots"), None);
        assert_eq!(
            parse_runtime_sizes("org.kde.Platform\t6.7\t1.0 GB\nbroken line\n"),
            [(("org.kde.Platform".to_string(), "6.7".to_string()), 1_000_000_000)]
        );
    }

    #[test]
    fn scans_and_cleans_system_items() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let j = root.join("var/log/journal/0123456789abcdef");
        aged(&j.join("system@0001-0002.journal"), 40_000, 30);
        aged(&j.join("user-1000@0003-0004.journal~"), 8_000, 20);
        aged(&j.join("system@0005-0006.journal"), 8_000, 3);
        aged(&j.join("system.journal"), 50_000, 60);
        aged(&root.join("var/lib/systemd/coredump/core.app.1000.zst"), 12_000, 1);
        let calls = d.path().join("calls.log");
        let journalctl = script(
            d.path(),
            "journalctl",
            &format!(
                "echo \"journalctl $*\" >> '{c}'\nrm -f '{j}'/system@0001-0002.journal '{j}'/user-1000@0003-0004.journal~",
                c = calls.display(),
                j = j.display()
            ),
        );
        let state = d.path().join("installed");
        std::fs::write(&state, "yes").unwrap();
        let flatpak = script(
            d.path(),
            "flatpak",
            &format!(
                "echo \"flatpak $* LC_ALL=$LC_ALL\" >> '{c}'\ncase \"$*\" in\n                 \"uninstall --system --unused\") if [ -s '{s}' ]; then printf '{u}'; read a; echo \"answer=$a\" >> '{c}'; else echo 'Nothing unused to uninstall'; fi; exit 1;;\n                 \"list --system --runtime --columns=application,branch,size\") printf 'org.freedesktop.Platform.openh264\\t2.5.1\\t789.5 kB\\norg.kde.Platform\\t6.7\\t1.0 GB\\n';;\n                 *--noninteractive*) : > '{s}';;\n                 esac",
                c = calls.display(),
                s = state.display(),
                u = UNUSED.replace('\t', "\\t").replace('\n', "\\n"),
            ),
        );
        let c = SystemCleanup {
            root: root.clone(),
            journalctl,
            flatpak,
        };
        let scan = c.scan_now();
        let logs = &scan[0];
        assert_eq!((logs.item, logs.count), (Item::SystemLogs, 2), "{logs:?}");
        assert!(logs.bytes >= 48_000, "{logs:?}");
        assert_eq!((scan[1].item, scan[1].count), (Item::CrashReports, 1));
        let rt = &scan[2];
        assert_eq!(
            (rt.item, rt.count, rt.bytes),
            (Item::UnusedRuntimes, 2, 1_000_789_500),
            "{rt:?}"
        );
        assert_eq!(
            rt.names,
            ["org.freedesktop.Platform.openh264 2.5.1", "org.kde.Platform 6.7"]
        );
        let log = std::fs::read_to_string(&calls).unwrap();
        assert!(log.contains("answer=n"), "Flatpak is told no when only asked: {log}");
        assert!(!log.contains("--noninteractive"), "scanning removes nothing: {log}");

        let out = c.clean_now(&Item::ALL);
        assert!(out.failed.is_empty(), "{out:?}");
        let freed: Vec<Item> = out.freed.iter().map(|(i, _)| *i).collect();
        assert_eq!(freed, Item::SYSTEM, "user items are never cleaned by the daemon");
        assert!(out.freed[0].1 >= 48_000);
        assert_eq!(out.freed[2].1, 1_000_789_500);
        assert!(j.join("system.journal").exists(), "the active journal stays");
        assert!(j.join("system@0005-0006.journal").exists(), "recent logs stay");
        assert!(!root.join("var/lib/systemd/coredump/core.app.1000.zst").exists());
        let log = std::fs::read_to_string(&calls).unwrap();
        assert!(log.contains("journalctl --vacuum-time=14d"), "{log}");
        assert!(
            log.contains("flatpak uninstall --system --unused --noninteractive -y LC_ALL=C"),
            "{log}"
        );
        // Nothing left: nothing runs.
        std::fs::write(&calls, "").unwrap();
        let again = c.clean_now(&Item::SYSTEM);
        assert!(again.freed.iter().all(|(_, b)| *b == 0), "{again:?}");
        let log = std::fs::read_to_string(&calls).unwrap();
        assert!(!log.contains("journalctl"), "{log}");
        assert!(!log.contains("-y"), "{log}");
    }

    #[test]
    fn failing_tools_are_reported() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        aged(&root.join("var/log/journal/m/system@1.journal"), 1000, 30);
        let c = SystemCleanup {
            root,
            journalctl: script(d.path(), "journalctl", "echo 'Permission denied' >&2; exit 1"),
            flatpak: d.path().join("no-flatpak"),
        };
        let scan = c.scan_now();
        assert_eq!(scan[2].count, 0, "no Flatpak: nothing to clean");
        let out = c.clean_now(&[Item::SystemLogs, Item::UnusedRuntimes]);
        assert_eq!(out.failed.len(), 1, "{out:?}");
        assert!(out.failed[0].1.contains("Permission denied"));
    }
}
