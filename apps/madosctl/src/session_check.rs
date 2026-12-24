//! `madosctl session-check`: development-image check run inside the user's
//! graphical session by the dev-only `mados-session-check.service` user unit.
//!
//! Launches the default applications and records whether each one reached
//! its main loop, detected by the application claiming its D-Bus name on the
//! session bus (a stronger signal than "the process was spawned"). Also
//! checks that an audio device and a PipeWire default sink exist, and which
//! first-login welcome window is open (MadOS's, not KDE's) and whether
//! Plasma reads the MadOS desktop defaults, and that the app store (Discover)
//! starts with Flathub configured. The result
//! is written to `$XDG_RUNTIME_DIR/mados/session-check.json`, which
//! `madosctl boot-report` (system service) relays to the serial console as a
//! `MADOS_APPS` marker for the VM smoke test.
//!
//! It also asks the assistant to turn Do Not Disturb and Night Light on and
//! off (confirming, as a user would) and checks that Plasma's notification
//! server and KWin really apply each change at once, then puts the user's
//! settings back.
//!
//! "Free up space" is checked too: the system service must size the system
//! items under its real sandbox (journal, crash dumps, Flatpak asked what is
//! unused), and the assistant must empty a trash holding only a test file,
//! after confirming. A trash with anything else in it is left alone.
//!
//! The desktop look (ADR-012) is checked from what Plasma made of it: the
//! look-and-feel defaults it copied for the user (colour scheme), the layout
//! its script created (Ask button, lightning wallpaper) and plasmashell's log
//! (no QML errors from the MadOS packages).
//!
//! The assistant must also open an installed app by name and a test file it
//! finds in Documents (ADR-015), both through the user's service manager.
//! Whether it finds an app on Flathub and installs a very small one is
//! reported but not required, because that needs the internet.
//!
//! Then it checks the Ask bar's global shortcut end to end: the smoke test
//! presses Meta+Space on the VM's virtual keyboard once it sees `MADOS_APPS`,
//! and this check waits for the bar (`org.mados.Ask`) to claim its bus name.
//! That result goes to `$XDG_RUNTIME_DIR/mados/ask-check.json`, relayed as
//! `MADOS_ASK`. Before that it leaves the Settings Display page open, which
//! the smoke test photographs once the Ask bar is closed again.
//!
//! Programs are started by fixed absolute paths with fixed arguments.

use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const REPORT_SCHEMA: u32 = 1;
pub const REPORT_FILE: &str = "mados/session-check.json";
pub const ASK_REPORT_FILE: &str = "mados/ask-check.json";
/// How long to wait for the smoke test's Meta+Space key press to open the Ask bar.
pub const ASK_WAIT: Duration = Duration::from_secs(180);
/// kglobalaccel's name for the shortcut of a desktop-file component.
const KGLOBALACCEL_LAUNCH: &str = "_launch";
/// Qt key code of Meta+Space (`Qt::MetaModifier | Qt::Key_Space`), as
/// kglobalaccel reports a key sequence's keys.
const QT_META_SPACE: i32 = 0x1000_0000 | 0x20;

/// Default applications of the 0.1 desktop: (report key, program, args, D-Bus name prefix).
const APPS: &[(&str, &str, &[&str], &str)] = &[
    ("terminal", "/usr/bin/konsole", &[], "org.kde.konsole"),
    ("files", "/usr/bin/dolphin", &[], "org.kde.dolphin"),
    // The MadOS browser (ADR-014); Firefox stays installed as a second browser.
    ("browser", BROWSER, &["--new-window"], "org.mados.Browser"),
    (
        "firefox",
        "/usr/bin/firefox",
        &["--new-instance", "about:blank"],
        "org.mozilla.firefox",
    ),
    ("settings", "/usr/bin/mados-settings", &[], "org.mados.Settings"),
];
const BROWSER: &str = "/usr/bin/mados-browser";
/// The app store (ADR-007): Discover and its D-Bus name.
const STORE: (&str, &str) = (mados_core::store::DISCOVER, "org.kde.discover");
const FLATPAK: &str = "/usr/bin/flatpak";
const WPCTL: &str = "/usr/bin/wpctl";
const JOURNALCTL: &str = "/usr/bin/journalctl";
/// KDE's file opener; exits once it has started the app.
const KDE_OPEN: &str = "/usr/bin/kde-open";
/// KWrite's process name (no other check opens it).
const KWRITE_COMM: &str = "kwrite";
/// Process names (`/proc/<pid>/comm`) of the first-login welcome windows.
const FIRST_RUN_COMM: &str = "mados-first-run";
const KDE_WELCOME_COMM: &str = "plasma-welcome";
const PLASMASHELL_COMM: &str = "plasmashell";
/// MadOS desktop defaults (look-and-feel, accent, kded); must come first in
/// Plasma's XDG_CONFIG_DIRS (scripts/stage-system.py).
const MADOS_XDG_DIR: &str = "/usr/share/mados/xdg";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Claimed its D-Bus name: initialised and running its main loop.
    Ok,
    /// Still running at the deadline but never claimed its name.
    Running,
    /// Exited before the deadline.
    Exited,
    /// Program not installed.
    Missing,
    /// Could not be started.
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Running => "running",
            Outcome::Exited => "exited",
            Outcome::Missing => "missing",
            Outcome::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppResult {
    pub name: String,
    pub outcome: Outcome,
    pub seconds: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub schema: u32,
    pub apps: Vec<AppResult>,
    /// "ok" (device and default sink), "no-device", "no-sink", "unknown".
    pub audio: String,
    /// org.mados.System1 reachable from the session (system bus activation).
    #[serde(default)]
    pub daemon: String,
    /// bootc deployment status through the daemon: "ok" or a short reason.
    #[serde(default)]
    pub bootc: String,
    /// org.mados.Assistant1 answered a read-only request.
    #[serde(default)]
    pub assistant: String,
    /// MadOS first-run window (XDG autostart): "running" or "absent".
    #[serde(default)]
    pub first_run: String,
    /// KDE Welcome Center, which MadOS turns off: "absent" or "running".
    #[serde(default)]
    pub kde_welcome: String,
    /// Plasma's config search path starts with the MadOS defaults: "ok" or why not.
    #[serde(default)]
    pub defaults: String,
    /// The app store (Discover) started: an [`Outcome`] string.
    #[serde(default)]
    pub store: String,
    /// Flathub is a system Flatpak remote: "ok", "missing" or "unknown".
    #[serde(default)]
    pub flathub: String,
    /// The Settings sound page's calls against the session's sound server
    /// (`mados-settings --check-sound`): "ok", or what failed.
    #[serde(default)]
    pub sound: String,
    /// The Ask bar's global shortcut as kglobalaccel has it: "meta+space",
    /// "none", other keys, or an error.
    #[serde(default)]
    pub ask_shortcut: String,
    /// The assistant answered "What's wrong with my computer?" with a health
    /// check: "ok", or its reply status or error.
    #[serde(default)]
    pub checkup: String,
    /// The health check's finding ids (comma-separated, "none"), then areas
    /// it could not check as `skipped-AREA`.
    #[serde(default)]
    pub checkup_findings: String,
    /// Do Not Disturb through the assistant reached Plasma (its notification
    /// server's `Inhibited` went on and off): "ok", or the step that failed.
    #[serde(default)]
    pub dnd: String,
    /// Night Light through the assistant reached KWin (`enabled`, always-on
    /// mode, then off): "ok", or the step that failed; `-nocolour` is added
    /// when the display can't change colours (a VM's virtual GPU may not).
    #[serde(default)]
    pub night_light: String,
    /// "Free up space": the system service sized the system items and the
    /// assistant emptied a trash holding a test file: "ok", or the step that
    /// failed; `ok-trash-skipped` when the trash held the user's own files.
    #[serde(default)]
    pub cleanup: String,
    /// What the system service found, for humans: `system_logs:3,crash_reports:0,…`
    /// (file counts) or `ITEM:problem`.
    #[serde(default)]
    pub cleanup_found: String,
    /// The desktop look as Plasma applied it: "ok", or what is missing
    /// (`no-colours`, `no-askbutton`, `no-lightning`, `qml-errors-N`).
    #[serde(default)]
    pub theme: String,
    /// Screens through the assistant (ADR-013): a scale change reached KWin
    /// and went back on "go back"; a resolution change went back by itself
    /// when not kept. "ok", `ok-one-mode` (no second resolution to try), or
    /// the step that failed.
    #[serde(default)]
    pub display: String,
    /// The screens as KWin reported them, for humans:
    /// `Virtual-1:1280x800@60,scale100,modes12`.
    #[serde(default)]
    pub display_found: String,
    /// The browser's engine self-test (`mados-browser --self-test`: a page
    /// loads in the sandboxed web process, its script runs, the tracker
    /// blocker compiles): "ok", or what failed.
    #[serde(default)]
    pub browser_engine: String,
    /// "Search the web for …" through the assistant started the browser by
    /// D-Bus activation: "ok", or the reply status or step that failed.
    #[serde(default)]
    pub browser_ask: String,
    /// "Open KWrite" through the assistant started it: "ok", or the reply
    /// status or step that failed.
    #[serde(default)]
    pub app_open: String,
    /// The assistant found a test file in Documents and opened it in an app:
    /// "ok", or the step that failed.
    #[serde(default)]
    pub file_open: String,
    /// "Install Discord" found it on Flathub and asked (then cancelled):
    /// "ok", or the reply status; needs the internet.
    #[serde(default)]
    pub store_find: String,
    /// The assistant installed a very small app from Flathub: "ok", or the
    /// step that failed or the last line of the install's log; needs the
    /// internet.
    #[serde(default)]
    pub store_install: String,
}

/// Result of the Ask bar key-press check.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AskReport {
    pub schema: u32,
    /// "ok" when the bar claimed its bus name after the key press, else "timeout".
    pub opened: String,
    pub seconds: f32,
}

impl AskReport {
    pub fn marker(&self) -> String {
        format!("opened={} seconds={:.1}", self.opened, self.seconds)
    }
}

impl Report {
    /// One-line marker body: `terminal=ok files=ok … audio=ok`.
    pub fn marker(&self) -> String {
        let mut parts: Vec<String> = self
            .apps
            .iter()
            .map(|a| format!("{}={}", a.name, a.outcome.as_str()))
            .collect();
        parts.push(format!("audio={}", self.audio));
        for (k, v) in [
            ("daemon", &self.daemon),
            ("bootc", &self.bootc),
            ("assistant", &self.assistant),
            ("first_run", &self.first_run),
            ("kde_welcome", &self.kde_welcome),
            ("defaults", &self.defaults),
            ("store", &self.store),
            ("flathub", &self.flathub),
            ("sound", &self.sound),
            ("ask_shortcut", &self.ask_shortcut),
            ("checkup", &self.checkup),
            ("checkup_findings", &self.checkup_findings),
            ("dnd", &self.dnd),
            ("night_light", &self.night_light),
            ("cleanup", &self.cleanup),
            ("cleanup_found", &self.cleanup_found),
            ("theme", &self.theme),
            ("display", &self.display),
            ("display_found", &self.display_found),
            ("browser_engine", &self.browser_engine),
            ("browser_ask", &self.browser_ask),
            ("app_open", &self.app_open),
            ("file_open", &self.file_open),
            ("store_find", &self.store_find),
            ("store_install", &self.store_install),
        ] {
            if !v.is_empty() {
                parts.push(format!("{k}={v}"));
            }
        }
        parts.join(" ")
    }
}

fn bus_has_prefix(conn: &zbus::blocking::Connection, prefix: &str) -> bool {
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(conn) else {
        return false;
    };
    dbus.list_names()
        .map(|names| {
            names.iter().any(|n| {
                n.as_str() == prefix
                    || n.as_str().starts_with(&format!("{prefix}-"))
                    || n.as_str().starts_with(&format!("{prefix}."))
            })
        })
        .unwrap_or(false)
}

/// Starts `cmd` and waits until a bus name matching `prefix` appears on `conn`.
pub fn check_command(
    conn: &zbus::blocking::Connection,
    name: &str,
    mut cmd: Command,
    prefix: &str,
    timeout: Duration,
) -> (AppResult, Option<Child>) {
    let start = Instant::now();
    let result = |outcome| AppResult {
        name: name.to_string(),
        outcome,
        seconds: start.elapsed().as_secs_f32(),
    };
    let mut child = match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return (result(Outcome::Failed), None),
    };
    let deadline = start + timeout;
    loop {
        if bus_has_prefix(conn, prefix) {
            return (result(Outcome::Ok), Some(child));
        }
        if let Ok(Some(_)) = child.try_wait() {
            return (result(Outcome::Exited), None);
        }
        if Instant::now() >= deadline {
            return (result(Outcome::Running), Some(child));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Number of sound cards the kernel detected, from `/proc/asound/cards`.
pub fn sound_cards(text: &str) -> usize {
    text.lines()
        .filter(|l| {
            let t = l.trim_start();
            t.split_whitespace()
                .next()
                .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
                && t.contains('[')
        })
        .count()
}

fn audio_status() -> String {
    let cards = std::fs::read_to_string("/proc/asound/cards")
        .map(|t| sound_cards(&t))
        .unwrap_or(0);
    if cards == 0 {
        return "no-device".into();
    }
    if !Path::new(WPCTL).exists() {
        return "unknown".into();
    }
    // Exit status 0 when PipeWire/WirePlumber have a default output sink.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let ok = Command::new(WPCTL)
            .args(["inspect", "@DEFAULT_AUDIO_SINK@"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return "ok".into();
        }
        if Instant::now() >= deadline {
            return "no-sink".into();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Runs the Settings sound page's own self-check (`mados-settings
/// --check-sound`) as the session's user, so the sound library is exercised
/// by the binary that ships it and never linked into this root-capable tool.
fn check_sound() -> String {
    let settings = APPS.iter().find(|a| a.0 == "settings").map(|a| a.1).unwrap_or_default();
    if !Path::new(settings).exists() {
        return "missing".into();
    }
    let Ok(mut child) = Command::new(settings)
        .arg("--check-sound")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return "not-started".into();
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(200)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return "timeout".into();
            }
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
    }
    match out.lines().next().map(str::trim) {
        Some(line) if !line.is_empty() => token(line),
        _ => "no-answer".into(),
    }
}

/// Names the keys kglobalaccel reports for a shortcut (`a(ai)`: key
/// sequences of Qt key codes, padded with zeros to four keys; CI run #70
/// reported Meta+Space as `[0x10000020, 0, 0, 0]`).
pub fn shortcut_name(keys: &[(Vec<i32>,)]) -> String {
    let trimmed = |seq: &[i32]| -> Vec<i32> { seq.iter().copied().take_while(|k| *k != 0).collect() };
    match keys.iter().map(|(seq,)| trimmed(seq)).find(|seq| !seq.is_empty()) {
        None => "none".into(),
        Some(seq) if seq.as_slice() == [QT_META_SPACE] => "meta+space".into(),
        Some(seq) => format!(
            "keys-{}",
            seq.iter().map(|k| format!("{k:x}")).collect::<Vec<_>>().join("-")
        ),
    }
}

/// The Ask bar's shortcut as registered with KDE's global shortcut daemon.
pub fn check_ask_shortcut(conn: &zbus::blocking::Connection) -> String {
    let component = format!("{}.desktop", mados_core::names::ASK_APP_ID);
    let action = vec![component.as_str(), KGLOBALACCEL_LAUNCH, "", ""];
    let r = conn
        .call_method(
            Some("org.kde.kglobalaccel"),
            "/kglobalaccel",
            Some("org.kde.KGlobalAccel"),
            "shortcutKeys",
            &(action,),
        )
        .and_then(|m| m.body().deserialize::<Vec<(Vec<i32>,)>>());
    match r {
        Ok(keys) => shortcut_name(&keys),
        Err(e) => format!("error-{}", token(&e.to_string())),
    }
}

/// Waits for the Ask bar to claim its bus name (opened by a key press).
pub fn wait_for_ask(conn: &zbus::blocking::Connection, timeout: Duration) -> AskReport {
    let start = Instant::now();
    let opened = loop {
        if bus_has_prefix(conn, mados_core::names::ASK_APP_ID) {
            break "ok";
        }
        if start.elapsed() >= timeout {
            break "timeout";
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    AskReport {
        schema: REPORT_SCHEMA,
        opened: opened.into(),
        seconds: start.elapsed().as_secs_f32(),
    }
}

/// One-word value for the marker (no spaces).
fn token(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect()
}

/// Exercises org.mados.System1 on the system bus: (daemon, bootc).
fn check_daemon() -> (String, String) {
    let r = (|| -> zbus::Result<(String, String)> {
        let conn = zbus::blocking::Connection::system()?;
        let p = mados_api::SystemProxyBlocking::new(&conn)?;
        let info: mados_core::SystemInfo =
            serde_json::from_str(&p.get_system_info()?).map_err(|e| zbus::Error::Failure(e.to_string()))?;
        let daemon = if info.product_version.is_empty() {
            "bad-reply".to_string()
        } else {
            "ok".to_string()
        };
        let upd: mados_api::UpdateStatus =
            serde_json::from_str(&p.get_update_status()?).map_err(|e| zbus::Error::Failure(e.to_string()))?;
        let bootc = if upd.available {
            "ok".into()
        } else {
            token(upd.message.as_deref().unwrap_or("unavailable"))
        };
        Ok((daemon, bootc))
    })();
    r.unwrap_or_else(|e| (format!("error-{}", token(&e.to_string())), "unknown".into()))
}

/// Exercises org.mados.Assistant1 on the session bus with a read-only request.
fn check_assistant() -> String {
    let r = (|| -> zbus::Result<mados_api::AssistantReply> {
        let conn = zbus::blocking::Connection::session()?;
        let json = mados_api::AssistantProxyBlocking::new(&conn)?.ask("what version am I running")?;
        serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
    })();
    match r {
        Ok(reply) if reply.status == mados_api::ReplyStatus::Done => "ok".into(),
        Ok(reply) => token(&format!("{:?}", reply.status)),
        Err(e) => format!("error-{}", token(&e.to_string())),
    }
}

/// The browser's own engine self-test, as the session's user.
fn check_browser_engine() -> String {
    if !Path::new(BROWSER).exists() {
        return "missing".into();
    }
    let out = Command::new(BROWSER)
        .arg("--self-test")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            let last = text.lines().last().unwrap_or("").trim();
            if o.status.success() && last == "ok" {
                "ok".into()
            } else if last.is_empty() {
                format!("exit-{}", o.status.code().unwrap_or(-1))
            } else {
                token(last)
            }
        }
        Err(e) => format!("error-{}", token(&e.to_string())),
    }
}

/// "Search the web for …" as a user would ask; the assistant must open the
/// browser (D-Bus activation of `org.mados.Browser`).
fn check_browser_ask(conn: &zbus::blocking::Connection) -> String {
    let asked = (|| -> zbus::Result<mados_api::AssistantReply> {
        let json = mados_api::AssistantProxyBlocking::new(conn)?.ask("search the web for the weather")?;
        serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
    })();
    match asked {
        Ok(r) if r.status == mados_api::ReplyStatus::Done => {}
        Ok(r) => return token(&format!("{:?}", r.status)),
        Err(e) => return format!("error-{}", token(&e.to_string())),
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if bus_has_prefix(conn, mados_core::names::BROWSER_APP_ID) {
            return "ok".into();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    "not-opened".into()
}

/// `/proc/<pid>` directories of the user's processes whose command line has
/// `text`, except the launcher that only passes it on.
pub fn processes_with(proc_root: &Path, text: &str, uid: u32) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.uid() == uid)
                && std::fs::read(p.join("cmdline")).is_ok_and(|c| {
                    let c = String::from_utf8_lossy(&c);
                    c.contains(text) && !c.starts_with(KDE_OPEN)
                })
        })
        .collect()
}

/// Ends the test's own app windows.
fn end(processes: &[PathBuf]) {
    for p in processes {
        if let Some(pid) = p.file_name().and_then(|n| n.to_str()) {
            let _ = Command::new("/usr/bin/kill").arg(pid).status();
        }
    }
}

/// "Open KWrite" as a user would ask.
fn check_app_open(conn: &zbus::blocking::Connection, uid: u32) -> String {
    let proc_root = Path::new("/proc");
    if process_running(proc_root, KWRITE_COMM, uid) {
        return "already-running".into();
    }
    let asked = (|| -> zbus::Result<mados_api::AssistantReply> {
        let json = mados_api::AssistantProxyBlocking::new(conn)?.ask("open kwrite")?;
        serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
    })();
    match asked {
        Ok(r) if r.status == mados_api::ReplyStatus::Done && r.actions.is_empty() => {}
        Ok(r) => return token(&format!("{:?}-{}", r.status, r.message)),
        Err(e) => return format!("error-{}", token(&e.to_string())),
    }
    let started = wait_until(
        true,
        || Some(process_running(proc_root, KWRITE_COMM, uid)),
        Duration::from_secs(60),
    );
    // Still there a moment later: its unit did not end with the launcher.
    std::thread::sleep(Duration::from_secs(3));
    let result = match (started, find_process(proc_root, KWRITE_COMM, uid)) {
        (false, _) => "not-opened",
        (true, None) => "closed-at-once",
        (true, Some(p)) => {
            end(&[p]);
            "ok"
        }
    };
    result.into()
}

/// Finds a test file by name through the assistant and opens it.
fn check_file_open(conn: &zbus::blocking::Connection, uid: u32) -> String {
    const NAME: &str = "mados-smoke-note.txt";
    let Some(dir) = mados_core::apps::home_dir().map(|h| h.join("Documents")) else {
        return "no-home".into();
    };
    let file = dir.join(NAME);
    if file.exists() || std::fs::create_dir_all(&dir).is_err() || std::fs::write(&file, "test\n").is_err() {
        return "no-test-file".into();
    }
    let result = (|| -> Result<(), String> {
        let error = |e: zbus::Error| format!("error-{}", token(&e.to_string()));
        let p = mados_api::AssistantProxyBlocking::new(conn).map_err(error)?;
        let reply = |json: String| -> Result<mados_api::AssistantReply, String> {
            serde_json::from_str(&json).map_err(|e| format!("error-{}", token(&e.to_string())))
        };
        let found = reply(p.ask("find the mados-smoke-note from today").map_err(error)?)?;
        let Some(open) = found.actions.first().filter(|_| found.message.contains(NAME)) else {
            return Err(format!("not-found-{}", token(&found.message)));
        };
        let opened = reply(p.confirm(&open.request_id).map_err(error)?)?;
        if opened.status != mados_api::ReplyStatus::Done {
            return Err(format!("open-{}", token(&opened.message)));
        }
        let shown = || processes_with(Path::new("/proc"), NAME, uid);
        if !wait_until(true, || Some(!shown().is_empty()), Duration::from_secs(60)) {
            return Err("not-opened".into());
        }
        std::thread::sleep(Duration::from_secs(3));
        let apps = shown();
        end(&apps);
        if apps.is_empty() {
            return Err("closed-at-once".into());
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&file);
    result.map(|()| "ok".to_string()).unwrap_or_else(|e| e)
}

/// "Install Discord": found on Flathub and asked about, then cancelled.
fn check_store_find(conn: &zbus::blocking::Connection) -> String {
    let asked = (|| -> zbus::Result<mados_api::AssistantReply> {
        let p = mados_api::AssistantProxyBlocking::new(conn)?;
        let r: mados_api::AssistantReply =
            serde_json::from_str(&p.ask("install discord")?).map_err(|e| zbus::Error::Failure(e.to_string()))?;
        if let Some(id) = &r.request_id {
            p.cancel(id)?;
        }
        Ok(r)
    })();
    match asked {
        Ok(r)
            if r.status == mados_api::ReplyStatus::NeedsConfirmation
                && r.message.contains("com.discordapp.Discord") =>
        {
            "ok".into()
        }
        Ok(r) => token(&format!("{:?}-{}", r.status, r.message)),
        Err(e) => format!("error-{}", token(&e.to_string())),
    }
}

/// Installs a very small app (its runtime is the real download) as a user
/// would, through the confirmation and Flatpak's own authorization.
fn check_store_install(conn: &zbus::blocking::Connection) -> String {
    const ID: &str = "com.daidouji.oneko";
    let installed = || Path::new("/var/lib/flatpak/app").join(ID).join("current").exists();
    if installed() {
        return "ok".into();
    }
    let started = (|| -> zbus::Result<mados_api::AssistantReply> {
        let p = mados_api::AssistantProxyBlocking::new(conn)?;
        let parse = |json: String| -> zbus::Result<mados_api::AssistantReply> {
            serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
        };
        let asked = parse(p.ask("install oneko")?)?;
        match &asked.request_id {
            Some(id) if asked.message.contains(ID) => parse(p.confirm(id)?),
            _ => Ok(asked),
        }
    })();
    match started {
        Ok(r) if r.status == mados_api::ReplyStatus::Done && r.message.contains("nstalling") => {}
        Ok(r) => return token(&format!("{:?}-{}", r.status, r.message)),
        Err(e) => return format!("error-{}", token(&e.to_string())),
    }
    if wait_until(true, || Some(installed()), Duration::from_secs(240)) {
        return "ok".into();
    }
    let unit = format!("--user-unit=mados-install-{ID}.service");
    let log = Command::new(JOURNALCTL)
        .args(["-b", "-o", "cat", "--no-pager", &unit])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    println!("{log}");
    let error = log.lines().rev().find(|l| l.to_lowercase().contains("error"));
    format!("not-installed-{}", token(error.unwrap_or("timeout")))
}

/// Asks the assistant what is wrong, as a user would, and lists what the
/// health check found (ids only: the marker is one line of `key=value`).
fn check_health() -> (String, String) {
    let asked = (|| -> zbus::Result<mados_api::AssistantReply> {
        let conn = zbus::blocking::Connection::session()?;
        let json = mados_api::AssistantProxyBlocking::new(&conn)?.ask("What's wrong with my computer?")?;
        serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
    })();
    let health = match asked {
        Ok(r) if r.status == mados_api::ReplyStatus::Done && r.capability.as_deref() == Some("system.health") => {
            "ok".into()
        }
        Ok(r) => token(&format!("{:?}-{}", r.status, r.capability.unwrap_or_default())),
        Err(e) => format!("error-{}", token(&e.to_string())),
    };
    let system = zbus::blocking::Connection::system().ok();
    let session = zbus::blocking::Connection::session().ok();
    let report = zbus::block_on(mados_api::health::check(
        system.as_ref().map(|c| c.inner()),
        session.as_ref().map(|c| c.inner()),
        Path::new("/"),
    ));
    (health, finding_ids(&report))
}

/// Asks the assistant `text` and confirms its question on the same
/// connection, as the Ask bar does. `Err` names the step that went wrong.
fn ask_and_confirm(conn: &zbus::blocking::Connection, text: &str) -> Result<(), String> {
    let p = mados_api::AssistantProxyBlocking::new(conn).map_err(|e| format!("error-{}", token(&e.to_string())))?;
    let parse = |r: zbus::Result<String>| -> Result<mados_api::AssistantReply, String> {
        let json = r.map_err(|e| format!("error-{}", token(&e.to_string())))?;
        serde_json::from_str(&json).map_err(|e| format!("error-{}", token(&e.to_string())))
    };
    let asked = parse(p.ask(text))?;
    let id = match (asked.status, asked.request_id) {
        (mados_api::ReplyStatus::NeedsConfirmation, Some(id)) => id,
        (st, _) => return Err(format!("ask-{}", token(&format!("{st:?}")))),
    };
    match parse(p.confirm(&id))?.status {
        mados_api::ReplyStatus::Done => Ok(()),
        st => Err(format!("confirm-{}", token(&format!("{st:?}")))),
    }
}

/// Asks for a display change and confirms it; returns the id that keeps it.
fn ask_and_change(conn: &zbus::blocking::Connection, text: &str) -> Result<String, String> {
    let p = mados_api::AssistantProxyBlocking::new(conn).map_err(|e| format!("error-{}", token(&e.to_string())))?;
    let parse = |r: zbus::Result<String>| -> Result<mados_api::AssistantReply, String> {
        let json = r.map_err(|e| format!("error-{}", token(&e.to_string())))?;
        serde_json::from_str(&json).map_err(|e| format!("error-{}", token(&e.to_string())))
    };
    let asked = parse(p.ask(text))?;
    let Some(id) = asked
        .request_id
        .filter(|_| asked.status == mados_api::ReplyStatus::NeedsConfirmation)
    else {
        return Err(format!("ask-{}", token(&format!("{:?}", asked.status))));
    };
    let changed = parse(p.confirm(&id))?;
    match (changed.status, changed.request_id) {
        (mados_api::ReplyStatus::NeedsConfirmation, Some(keep)) => Ok(keep),
        (st, _) => Err(format!("change-{}", token(&format!("{st:?}")))),
    }
}

/// `Virtual-1:1280x800@60,scale100,modes12` for each screen that is on.
pub fn display_found(screens: &[mados_display::Screen]) -> String {
    let on: Vec<String> = screens
        .iter()
        .filter(|s| s.enabled)
        .map(|s| {
            let m = s.current.unwrap_or_default();
            format!(
                "{}:{}x{}@{},scale{},modes{}",
                token(&s.name),
                m.width,
                m.height,
                (m.refresh_mhz + 500) / 1000,
                s.scale_percent(),
                s.modes.len()
            )
        })
        .collect();
    if on.is_empty() {
        "none".into()
    } else {
        on.join(",")
    }
}

/// A resolution to try on a screen showing `cur`: a smaller one that every
/// display shows well, else any other.
pub fn other_resolution(screen: &mados_display::Screen) -> Option<mados_display::Mode> {
    let cur = screen.current?;
    let others: Vec<mados_display::Mode> = screen
        .resolutions()
        .into_iter()
        .filter(|m| !m.same_size(&cur))
        .collect();
    others
        .iter()
        .find(|m| m.width < cur.width && m.width >= 1024 && m.height >= 600)
        .or_else(|| others.first())
        .copied()
}

/// The main screen's scale and size now.
fn main_screen() -> Option<(u32, u32, u32)> {
    let screens = mados_display::screens().ok()?;
    let s = screens
        .iter()
        .filter(|s| s.enabled && s.current.is_some())
        .min_by_key(|s| s.rank())?;
    let m = s.current?;
    Some((s.scale_percent(), m.width, m.height))
}

/// Display changes through the assistant reach KWin and go back: the scale
/// on "go back", a resolution by itself when it is not kept.
fn check_display(conn: &zbus::blocking::Connection) -> (String, String) {
    let screens = match mados_display::screens() {
        Ok(s) => s,
        Err(e) => return (format!("no-screens-{}", token(&e.to_string())), String::new()),
    };
    let found = display_found(&screens);
    let Some(main) = screens
        .iter()
        .filter(|s| s.enabled && s.current.is_some())
        .min_by_key(|s| s.rank())
    else {
        return ("no-screen".into(), found);
    };
    let cur = main.current.unwrap_or_default();
    let (scale, w, h) = (main.scale_percent(), cur.width, cur.height);
    let before = mados_display::Snapshot::of(&screens);
    let wait = Duration::from_secs(15);
    let result = (|| -> Result<&'static str, String> {
        let target = if scale == 125 { 150 } else { 125 };
        let keep = ask_and_change(conn, &format!("set display scale to {target}%"))?;
        if !wait_until(Some(target), || Some(main_screen().map(|m| m.0)), wait) {
            return Err("scale-not-applied".into());
        }
        let p = mados_api::AssistantProxyBlocking::new(conn).map_err(|e| format!("error-{}", token(&e.to_string())))?;
        p.cancel(&keep)
            .map_err(|e| format!("cancel-{}", token(&e.to_string())))?;
        if !wait_until(Some((scale, w, h)), || Some(main_screen()), wait) {
            return Err("scale-not-undone".into());
        }
        let Some(other) = other_resolution(main) else {
            return Ok("ok-one-mode");
        };
        ask_and_change(conn, &format!("set the resolution to {}x{}", other.width, other.height))?;
        if !wait_until(
            Some((other.width, other.height)),
            || Some(main_screen().map(|m| (m.1, m.2))),
            wait,
        ) {
            return Err("resolution-not-applied".into());
        }
        // Not kept: goes back by itself.
        let back = Duration::from_secs(mados_display::KEEP_SECONDS) + wait;
        if !wait_until(Some((scale, w, h)), || Some(main_screen()), back) {
            return Err("resolution-not-undone".into());
        }
        Ok("ok")
    })();
    match result {
        Ok(s) => (s.to_string(), found),
        Err(e) => {
            // Never leave the test machine changed.
            let _ = mados_display::restore(&before);
            (e, found)
        }
    }
}

/// Polls `read` until it returns `want` (the desktop applies a change a
/// moment after the signal).
fn wait_until<T: PartialEq>(want: T, mut read: impl FnMut() -> Option<T>, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if read().as_ref() == Some(&want) {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Do Not Disturb on and off through the assistant; Plasma must follow.
fn check_dnd(conn: &zbus::blocking::Connection) -> String {
    use mados_api::dnd;
    let Some(rc) = dnd::config_path() else {
        return "no-config-dir".into();
    };
    let before = std::fs::read(&rc).ok();
    let quiet = || zbus::block_on(dnd::shell_quiet(conn.inner()));
    let result = (|| -> Result<(), String> {
        if quiet().is_none() {
            return Err("no-notification-server".into());
        }
        ask_and_confirm(conn, "Turn on do not disturb for 10 minutes")?;
        if !wait_until(true, quiet, Duration::from_secs(15)) {
            return Err("on-not-applied".into());
        }
        ask_and_confirm(conn, "Turn off do not disturb")?;
        if !wait_until(false, quiet, Duration::from_secs(15)) {
            return Err("off-not-applied".into());
        }
        Ok(())
    })();
    restore(&rc, before);
    let _ = zbus::block_on(dnd::apply(conn.inner()));
    result.map(|()| "ok".to_string()).unwrap_or_else(|e| e)
}

/// Night Light always on, then off, through the assistant; KWin must follow.
fn check_night_light(conn: &zbus::blocking::Connection) -> String {
    use mados_api::night_light;
    let Some(rc) = night_light::config_path() else {
        return "no-config-dir".into();
    };
    let before = std::fs::read(&rc).ok();
    let live = || zbus::block_on(night_light::live(conn.inner())).ok().flatten();
    // KWin's mode property: 0 = always on.
    let on_always = || live().map(|l| l.enabled && night_light_mode(conn) == Some(0));
    let result = (|| -> Result<bool, String> {
        let Some(first) = live() else {
            return Err("no-kwin".into());
        };
        ask_and_confirm(conn, "Turn on night light")?;
        if !wait_until(true, on_always, Duration::from_secs(15)) {
            return Err("on-not-applied".into());
        }
        ask_and_confirm(conn, "Turn off night light")?;
        if !wait_until(false, || live().map(|l| l.enabled), Duration::from_secs(15)) {
            return Err("off-not-applied".into());
        }
        Ok(first.available)
    })();
    restore(&rc, before);
    let _ = zbus::block_on(night_light::apply(conn.inner()));
    match result {
        Ok(true) => "ok".into(),
        Ok(false) => "ok-nocolour".into(),
        Err(e) => e,
    }
}

fn night_light_mode(conn: &zbus::blocking::Connection) -> Option<u32> {
    let p = zbus::blocking::Proxy::new(
        conn,
        "org.kde.KWin.NightLight",
        "/org/kde/KWin/NightLight",
        "org.kde.KWin.NightLight",
    )
    .ok()?;
    p.get_property("mode").ok()
}

/// `system_logs:3,crash_reports:0,unused_runtimes:problem` from the daemon's report.
pub fn cleanup_found(r: &mados_api::cleanup::Report) -> String {
    let parts: Vec<String> = r
        .entries
        .iter()
        .map(|e| match &e.problem {
            Some(_) => format!("{}:problem", e.item.id()),
            None => format!("{}:{}", e.item.id(), e.count),
        })
        .collect();
    if parts.is_empty() {
        "none".into()
    } else {
        parts.join(",")
    }
}

/// "Free up space": the daemon's system scan, then the assistant empties a
/// trash that holds only a test file. Returns (result, what the daemon found).
fn check_cleanup(conn: &zbus::blocking::Connection) -> (String, String) {
    use mados_api::cleanup::{self, Item};
    let report = (|| -> zbus::Result<cleanup::Report> {
        let sys = zbus::blocking::Connection::system()?;
        let json = mados_api::SystemProxyBlocking::new(&sys)?.get_cleanup_status()?;
        serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
    })();
    let report = match report {
        Ok(r) => r,
        Err(e) => return (format!("daemon-error-{}", token(&e.to_string())), "unknown".into()),
    };
    let found = cleanup_found(&report);
    let complete = Item::SYSTEM
        .iter()
        .all(|i| report.entry(*i).is_some_and(|e| e.problem.is_none()));
    if !complete {
        return ("daemon-scan-incomplete".into(), found);
    }
    let Some(dirs) = cleanup::UserDirs::from_env() else {
        return ("no-home".into(), found);
    };
    let files = dirs.trash.join("files");
    if std::fs::read_dir(&files).is_ok_and(|mut d| d.next().is_some()) {
        return ("ok-trash-skipped".into(), found);
    }
    let result = (|| -> Result<(), String> {
        let info = dirs.trash.join("info");
        std::fs::create_dir_all(&files).map_err(|e| format!("trash-{}", token(&e.to_string())))?;
        std::fs::create_dir_all(&info).map_err(|e| format!("trash-{}", token(&e.to_string())))?;
        std::fs::write(files.join("mados-smoke-test.txt"), vec![b'x'; 64 << 10])
            .map_err(|e| format!("trash-{}", token(&e.to_string())))?;
        std::fs::write(
            info.join("mados-smoke-test.txt.trashinfo"),
            "[Trash Info]\nPath=/tmp/mados-smoke-test.txt\nDeletionDate=2026-12-14T00:00:00\n",
        )
        .map_err(|e| format!("trash-{}", token(&e.to_string())))?;
        ask_and_confirm(conn, "Empty the trash")?;
        if files.join("mados-smoke-test.txt").exists() {
            return Err("trash-not-emptied".into());
        }
        Ok(())
    })();
    // Never leave the test file behind, whatever happened.
    let _ = std::fs::remove_file(files.join("mados-smoke-test.txt"));
    let _ = std::fs::remove_file(dirs.trash.join("info/mados-smoke-test.txt.trashinfo"));
    (result.map(|()| "ok".to_string()).unwrap_or_else(|e| e), found)
}

/// Puts a settings file back as it was (removed if it did not exist).
fn restore(path: &Path, before: Option<Vec<u8>>) {
    let _ = match before {
        Some(bytes) => std::fs::write(path, bytes),
        None => std::fs::remove_file(path),
    };
}

/// `disk-low:/var,service-failed:x.service,skipped-battery`, or `none`.
pub fn finding_ids(r: &mados_api::health::HealthReport) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "-_.:@/".contains(c) {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    };
    let ids: Vec<String> = r
        .findings
        .iter()
        .map(|f| clean(&f.id))
        .chain(r.skipped.iter().map(|(a, _)| format!("skipped-{}", clean(a))))
        .collect();
    if ids.is_empty() {
        "none".into()
    } else {
        ids.join(",").chars().take(300).collect()
    }
}

/// The `/proc/<pid>` directory of a process named `comm` owned by `uid`,
/// scanning `proc_root` (normally `/proc`).
pub fn find_process(proc_root: &Path, comm: &str, uid: u32) -> Option<PathBuf> {
    std::fs::read_dir(proc_root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|n| n.to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
                && std::fs::metadata(path).map(|m| m.uid() == uid).unwrap_or(false)
                && std::fs::read_to_string(path.join("comm")).is_ok_and(|c| c.trim_end() == comm)
        })
}

pub fn process_running(proc_root: &Path, comm: &str, uid: u32) -> bool {
    find_process(proc_root, comm, uid).is_some()
}

/// Checks a process environment (`/proc/<pid>/environ`, NUL-separated) for
/// the MadOS defaults directory ahead of every system config directory in
/// XDG_CONFIG_DIRS. startplasma itself prepends the user's
/// `~/.config/kdedefaults` (defaults of the active look-and-feel package),
/// so that one entry may come first.
pub fn defaults_status(environ: &[u8]) -> String {
    let Some(dirs) = environ
        .split(|b| *b == 0)
        .find_map(|v| v.strip_prefix(b"XDG_CONFIG_DIRS="))
        .map(|v| String::from_utf8_lossy(v).into_owned())
    else {
        return "no-xdg-config-dirs".into();
    };
    let mut entries = dirs.split(':').filter(|d| !d.is_empty()).peekable();
    while entries.next_if(|d| d.ends_with("/kdedefaults")).is_some() {}
    match entries.next() {
        Some(MADOS_XDG_DIR) => "ok".into(),
        Some(first) if dirs.split(':').any(|x| x == MADOS_XDG_DIR) => format!("after-{}", token(first)),
        _ => "missing".into(),
    }
}

/// The desktop look from the user's Plasma files: `kdedefaults_globals` is
/// `~/.config/kdedefaults/kdeglobals` (look-and-feel defaults Plasma copied
/// at login), `appletsrc` the desktop layout, `shell_log` plasmashell's
/// messages this boot.
pub fn theme_status(scheme: &str, kdedefaults_globals: &str, appletsrc: &str, shell_log: &str) -> String {
    use mados_core::names::{THEME_ASK_APPLET, THEME_LOOK_AND_FEEL, THEME_WALLPAPER_PLUGIN};
    let mut problems = Vec::new();
    if !kdedefaults_globals
        .lines()
        .any(|l| l.trim() == format!("ColorScheme={scheme}"))
    {
        problems.push("no-colours".to_string());
    }
    if !appletsrc
        .lines()
        .any(|l| l.trim() == format!("plugin={THEME_ASK_APPLET}"))
    {
        problems.push("no-askbutton".to_string());
    }
    if !appletsrc
        .lines()
        .any(|l| l.trim() == format!("wallpaperplugin={THEME_WALLPAPER_PLUGIN}"))
    {
        problems.push("no-lightning".to_string());
    }
    let errors = shell_log
        .lines()
        .filter(|l| {
            [THEME_ASK_APPLET, THEME_WALLPAPER_PLUGIN, THEME_LOOK_AND_FEEL]
                .iter()
                .any(|id| l.contains(&format!("/{id}/")))
                && l.contains(".qml")
        })
        .count();
    if errors > 0 {
        problems.push(format!("qml-errors-{errors}"));
    }
    if problems.is_empty() {
        "ok".into()
    } else {
        problems.join(",")
    }
}

fn check_theme() -> String {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return "no-home".into();
    };
    let read = |rel: &str| std::fs::read_to_string(home.join(rel)).unwrap_or_default();
    let log = Command::new(JOURNALCTL)
        .args(["--user", "-b", "-o", "cat", "--no-pager", "_COMM=plasmashell"])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let status = theme_status(
        &mados_core::Product::load().colour_scheme_id(),
        &read(".config/kdedefaults/kdeglobals"),
        &read(".config/plasma-org.kde.plasma.desktop-appletsrc"),
        &log,
    );
    // Show what went wrong in the boot log (the VM smoke test's only view).
    if status.contains("qml-errors") {
        for l in log
            .lines()
            .filter(|l| l.contains("/org.mados.") && l.contains(".qml"))
            .take(10)
        {
            println!("theme: {l}");
        }
    }
    status
}

fn check_defaults(uid: u32) -> String {
    match find_process(Path::new("/proc"), PLASMASHELL_COMM, uid) {
        None => "no-plasmashell".into(),
        Some(pid) => match std::fs::read(pid.join("environ")) {
            Ok(env) => defaults_status(&env),
            Err(_) => "unreadable".into(),
        },
    }
}

/// Whether `flatpak remotes --columns=name` output lists Flathub.
pub fn flathub_status(remotes: &str) -> String {
    if remotes.lines().any(|l| l.trim() == "flathub") {
        "ok".into()
    } else {
        "missing".into()
    }
}

fn check_flathub() -> String {
    match Command::new(FLATPAK)
        .args(["remotes", "--system", "--columns=name"])
        .stderr(Stdio::null())
        .output()
    {
        Ok(o) if o.status.success() => flathub_status(&String::from_utf8_lossy(&o.stdout)),
        _ => "unknown".into(),
    }
}

fn presence(running: bool) -> String {
    if running { "running" } else { "absent" }.to_string()
}

fn report_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join(REPORT_FILE))
}

pub fn run(args: &[&str]) -> i32 {
    let mut timeout = Duration::from_secs(90);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--timeout" => match it.next().and_then(|v| v.parse().ok()) {
                Some(s) => timeout = Duration::from_secs(s),
                None => return usage(),
            },
            _ => return usage(),
        }
    }
    let Some(path) = report_path() else {
        eprintln!("session-check: XDG_RUNTIME_DIR is not set (not in a user session)");
        return 1;
    };
    let conn = match zbus::blocking::Connection::session() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("session-check: no session bus: {e}");
            return 1;
        }
    };
    // Before the app launches below start the browser: this one must start
    // it through D-Bus activation, as the assistant does for a user.
    let browser_ask = check_browser_ask(&conn);
    let browser_engine = check_browser_engine();
    let mut results = Vec::new();
    let mut children = Vec::new();
    for (name, program, args, prefix) in APPS {
        let (res, child) = if Path::new(program).exists() {
            let mut cmd = Command::new(program);
            cmd.args(*args);
            check_command(&conn, name, cmd, prefix, timeout)
        } else {
            (
                AppResult {
                    name: name.to_string(),
                    outcome: Outcome::Missing,
                    seconds: 0.0,
                },
                None,
            )
        };
        println!("{name}: {} after {:.1}s", res.outcome.as_str(), res.seconds);
        results.push(res);
        children.extend(child);
    }
    let store = if Path::new(STORE.0).exists() {
        let (res, child) = check_command(&conn, "store", Command::new(STORE.0), STORE.1, timeout);
        println!("store: {} after {:.1}s", res.outcome.as_str(), res.seconds);
        children.extend(child);
        res.outcome.as_str().to_string()
    } else {
        Outcome::Missing.as_str().to_string()
    };
    let (daemon, bootc) = check_daemon();
    // /proc/self belongs to this process's user.
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(u32::MAX);
    let (checkup, checkup_findings) = check_health();
    let dnd = check_dnd(&conn);
    let night_light = check_night_light(&conn);
    let (cleanup, cleanup_found) = check_cleanup(&conn);
    let app_open = check_app_open(&conn, uid);
    let file_open = check_file_open(&conn, uid);
    let store_find = check_store_find(&conn);
    let store_install = check_store_install(&conn);
    println!("app_open: {app_open} file_open: {file_open} store_find: {store_find} store_install: {store_install}");
    let (display, display_found) = check_display(&conn);
    let report = Report {
        schema: REPORT_SCHEMA,
        apps: results,
        audio: audio_status(),
        daemon,
        bootc,
        assistant: check_assistant(),
        first_run: presence(process_running(Path::new("/proc"), FIRST_RUN_COMM, uid)),
        kde_welcome: presence(process_running(Path::new("/proc"), KDE_WELCOME_COMM, uid)),
        defaults: check_defaults(uid),
        store,
        flathub: check_flathub(),
        sound: check_sound(),
        ask_shortcut: check_ask_shortcut(&conn),
        checkup,
        checkup_findings,
        dnd,
        night_light,
        cleanup,
        cleanup_found,
        theme: check_theme(),
        display,
        display_found,
        browser_engine,
        browser_ask,
        app_open,
        file_open,
        store_find,
        store_install,
    };
    println!(
        "audio: {} daemon: {} bootc: {} assistant: {} first_run: {} kde_welcome: {} defaults: {} flathub: {} sound: {} \
         ask_shortcut: {} checkup: {} findings: {} dnd: {} night_light: {} cleanup: {} cleanup_found: {} theme: {} \
         display: {} display_found: {} browser_engine: {} browser_ask: {}",
        report.audio,
        report.daemon,
        report.bootc,
        report.assistant,
        report.first_run,
        report.kde_welcome,
        report.defaults,
        report.flathub,
        report.sound,
        report.ask_shortcut,
        report.checkup,
        report.checkup_findings,
        report.dnd,
        report.night_light,
        report.cleanup,
        report.cleanup_found,
        report.theme,
        report.display,
        report.display_found,
        report.browser_engine,
        report.browser_ask
    );
    for mut c in children {
        let _ = c.kill();
        let _ = c.wait();
    }
    // Leaves the Display page open (in its own D-Bus activated unit) for
    // the smoke test's screenshot after the Ask bar closes.
    if let Ok(p) = mados_api::AssistantProxyBlocking::new(&conn) {
        let _ = p.ask("open display settings");
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, serde_json::to_string(&report).expect("serializable")) {
        eprintln!("session-check: cannot write {}: {e}", path.display());
        return 1;
    }
    // The smoke test presses Meta+Space once it has seen the report above.
    let ask = wait_for_ask(&conn, ASK_WAIT);
    println!("ask bar: {}", ask.marker());
    let ask_path = path.with_file_name(Path::new(ASK_REPORT_FILE).file_name().expect("file name"));
    match std::fs::write(&ask_path, serde_json::to_string(&ask).expect("serializable")) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("session-check: cannot write {}: {e}", ask_path.display());
            1
        }
    }
}

fn usage() -> i32 {
    eprintln!("usage: madosctl session-check [--timeout SECS]");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Private dbus-daemon, killed on drop.
    struct PrivateBus(std::process::Child, String);

    impl PrivateBus {
        fn start() -> Option<Self> {
            use std::io::BufRead;
            let mut child = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take()?)
                .read_line(&mut line)
                .ok()?;
            Some(Self(child, line.trim().to_string()))
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Helper process: when re-executed with MADOS_TEST_CLAIM set, claims
    /// that bus name and stays alive (a stand-in for an application).
    #[test]
    fn claimer_helper() {
        let Ok(name) = std::env::var("MADOS_TEST_CLAIM") else {
            return;
        };
        let conn = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name(name)
            .unwrap()
            .build()
            .unwrap();
        std::thread::sleep(Duration::from_secs(30));
        drop(conn);
    }

    #[test]
    fn detects_bus_name_running_and_exit() {
        let Some(bus) = PrivateBus::start() else {
            eprintln!("SKIP: dbus-daemon not available");
            return;
        };
        let conn = zbus::blocking::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .build()
            .unwrap();

        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "session_check::tests::claimer_helper", "--nocapture"])
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.1)
            .env("MADOS_TEST_CLAIM", "org.example.App-123");
        let (r, child) = check_command(&conn, "app", cmd, "org.example.App", Duration::from_secs(20));
        assert_eq!(r.outcome, Outcome::Ok);
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }

        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let (r, child) = check_command(&conn, "idle", cmd, "org.example.Never", Duration::from_secs(1));
        assert_eq!(r.outcome, Outcome::Running, "alive but never claimed its name");
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }

        let (r, child) = check_command(
            &conn,
            "crash",
            Command::new("false"),
            "org.example.Never",
            Duration::from_secs(5),
        );
        assert_eq!(r.outcome, Outcome::Exited);
        assert!(child.is_none());

        let (r, _) = check_command(
            &conn,
            "absent",
            Command::new("/nonexistent/app"),
            "x",
            Duration::from_secs(1),
        );
        assert_eq!(r.outcome, Outcome::Failed);
    }

    #[test]
    fn names_shortcut_keys() {
        assert_eq!(shortcut_name(&[(vec![QT_META_SPACE],)]), "meta+space");
        // As kglobalaccel sends it: QKeySequence padded to four keys.
        assert_eq!(shortcut_name(&[(vec![QT_META_SPACE, 0, 0, 0],)]), "meta+space");
        assert_eq!(shortcut_name(&[(vec![0, 0, 0, 0],)]), "none");
        assert_eq!(shortcut_name(&[(vec![],), (vec![QT_META_SPACE],)]), "meta+space");
        assert_eq!(shortcut_name(&[]), "none");
        assert_eq!(shortcut_name(&[(vec![],)]), "none");
        // Alt+Space (KRunner's default) is not ours.
        assert_eq!(shortcut_name(&[(vec![0x0800_0020],)]), "keys-8000020");
    }

    /// Stand-in for kglobalacceld: knows only the Ask bar's shortcut.
    struct MockAccel;

    #[zbus::interface(name = "org.kde.KGlobalAccel")]
    impl MockAccel {
        // kglobalaccel's Qt-style method names are camelCase.
        #[zbus(name = "shortcutKeys")]
        fn shortcut_keys(&self, action: Vec<String>) -> Vec<(Vec<i32>,)> {
            if action.first().map(String::as_str) == Some("org.mados.Ask.desktop")
                && action.get(1).map(String::as_str) == Some("_launch")
            {
                vec![(vec![QT_META_SPACE, 0, 0, 0],)]
            } else {
                vec![]
            }
        }
    }

    #[test]
    fn ask_bar_shortcut_and_opening() {
        let Some(bus) = PrivateBus::start() else {
            eprintln!("SKIP: dbus-daemon not available");
            return;
        };
        let conn = zbus::blocking::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .build()
            .unwrap();
        assert!(
            check_ask_shortcut(&conn).starts_with("error-"),
            "no shortcut daemon: reported, not assumed"
        );
        let _accel = zbus::blocking::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .name("org.kde.kglobalaccel")
            .unwrap()
            .serve_at("/kglobalaccel", MockAccel)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(check_ask_shortcut(&conn), "meta+space");

        let r = wait_for_ask(&conn, Duration::from_millis(600));
        assert_eq!(r.opened, "timeout");
        let _bar = zbus::blocking::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .name(mados_core::names::ASK_APP_ID)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(wait_for_ask(&conn, Duration::from_secs(5)).opened, "ok");
    }

    #[test]
    fn counts_sound_cards() {
        let qemu = " 0 [Intel         ]: HDA-Intel - HDA Intel\n                      HDA Intel at 0xfebf0000 irq 34\n";
        assert_eq!(sound_cards(qemu), 1);
        assert_eq!(sound_cards("--- no soundcards ---\n"), 0);
        let two = " 0 [PCH            ]: HDA-Intel - HDA Intel PCH\n    x\n 1 [NVidia         ]: HDA-Intel - HDA NVidia\n    y\n";
        assert_eq!(sound_cards(two), 2);
    }

    #[test]
    fn finds_processes_by_name_and_owner() {
        let root = std::env::temp_dir().join(format!("mados-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (pid, comm) in [("42", "mados-first-run\n"), ("7", "plasmashell\n")] {
            std::fs::create_dir_all(root.join(pid)).unwrap();
            std::fs::write(root.join(pid).join("comm"), comm).unwrap();
        }
        std::fs::create_dir_all(root.join("self")).unwrap();
        std::fs::write(root.join("self").join("comm"), "plasma-welcome\n").unwrap();
        let me = std::fs::metadata(&root).unwrap().uid();
        assert!(process_running(&root, "mados-first-run", me));
        assert!(!process_running(&root, "mados-first-run", me + 1));
        assert!(!process_running(&root, "plasma-welcome", me)); // not a pid directory
        assert!(!process_running(&root.join("missing"), "plasmashell", me));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn checks_mados_defaults_first_in_config_dirs() {
        let env = |v: &str| format!("HOME=/home/m\0{v}\0LANG=C\0").into_bytes();
        assert_eq!(
            defaults_status(&env("XDG_CONFIG_DIRS=/usr/share/mados/xdg:/etc/xdg")),
            "ok"
        );
        // As in a real Plasma session (CI run #11): startplasma prepends kdedefaults.
        assert_eq!(
            defaults_status(&env(
                "XDG_CONFIG_DIRS=/home/m/.config/kdedefaults:/usr/share/mados/xdg:/etc/xdg"
            )),
            "ok"
        );
        assert_eq!(
            defaults_status(&env("XDG_CONFIG_DIRS=/etc/xdg:/usr/share/mados/xdg")),
            "after--etc-xdg"
        );
        assert_eq!(defaults_status(&env("XDG_CONFIG_DIRS=/etc/xdg")), "missing");
        assert_eq!(defaults_status(&env("X=1")), "no-xdg-config-dirs");
    }

    #[test]
    fn display_test_choices() {
        use mados_display::{Mode, Screen};
        let m = |width, height, preferred| Mode {
            width,
            height,
            refresh_mhz: 60_000,
            preferred,
        };
        let mut s = Screen {
            name: "Virtual-1".into(),
            enabled: true,
            scale: 1.0,
            modes: vec![
                m(2560, 1600, true),
                m(1920, 1080, false),
                m(1280, 800, false),
                m(800, 600, false),
            ],
            current: Some(m(1920, 1080, false)),
            ..Screen::default()
        };
        assert_eq!(other_resolution(&s), Some(m(1280, 800, false)));
        s.current = Some(m(1280, 800, false));
        assert_eq!(
            other_resolution(&s),
            Some(m(2560, 1600, true)),
            "nothing smaller that fits"
        );
        s.modes.clear();
        assert_eq!(other_resolution(&s), None);
        assert_eq!(display_found(&[s]), "Virtual-1:1280x800@60,scale100,modes0");
        assert_eq!(display_found(&[]), "none");
    }

    #[test]
    fn theme_from_plasma_files() {
        let globals = "[General]\nColorScheme=MadosAfterglow\n";
        let applets = "[Containments][1]\nwallpaperplugin=org.mados.lightning\n\
                       [Containments][2][Applets][5]\nplugin=org.mados.askbutton\n";
        assert_eq!(theme_status("MadosAfterglow", globals, applets, ""), "ok");
        assert_eq!(
            theme_status("MadosAfterglow", "", "", ""),
            "no-colours,no-askbutton,no-lightning"
        );
        let log = "file:///usr/share/plasma/wallpapers/org.mados.lightning/contents/ui/main.qml:40: TypeError: x\n\
                   file:///usr/share/plasma/plasmoids/org.kde.other/contents/ui/main.qml:1: unrelated\n";
        assert_eq!(theme_status("MadosAfterglow", globals, applets, log), "qml-errors-1");
    }

    #[test]
    fn marker_format() {
        let r = Report {
            schema: 1,
            apps: vec![
                AppResult {
                    name: "terminal".into(),
                    outcome: Outcome::Ok,
                    seconds: 1.0,
                },
                AppResult {
                    name: "browser".into(),
                    outcome: Outcome::Running,
                    seconds: 90.0,
                },
            ],
            audio: "ok".into(),
            daemon: "ok".into(),
            bootc: "ok".into(),
            assistant: String::new(),
            first_run: "running".into(),
            kde_welcome: "absent".into(),
            defaults: "ok".into(),
            store: "ok".into(),
            flathub: "ok".into(),
            sound: "ok".into(),
            ask_shortcut: "meta+space".into(),
            checkup: "ok".into(),
            checkup_findings: "none".into(),
            dnd: "ok".into(),
            night_light: "ok-nocolour".into(),
            cleanup: "ok".into(),
            cleanup_found: "system_logs:2,crash_reports:0,unused_runtimes:problem".into(),
            theme: "ok".into(),
            display: "ok".into(),
            display_found: "Virtual-1:1280x800@60,scale100,modes12".into(),
            browser_engine: "ok".into(),
            browser_ask: "ok".into(),
            app_open: "ok".into(),
            file_open: "ok".into(),
            store_find: "ok".into(),
            store_install: "ok".into(),
        };
        assert_eq!(
            r.marker(),
            "terminal=ok browser=running audio=ok daemon=ok bootc=ok first_run=running kde_welcome=absent defaults=ok \
             store=ok flathub=ok sound=ok ask_shortcut=meta+space checkup=ok checkup_findings=none \
             dnd=ok night_light=ok-nocolour cleanup=ok cleanup_found=system_logs:2,crash_reports:0,unused_runtimes:problem \
             theme=ok display=ok display_found=Virtual-1:1280x800@60,scale100,modes12 browser_engine=ok browser_ask=ok \
             app_open=ok file_open=ok store_find=ok store_install=ok"
        );
        let hr = mados_api::health::HealthReport {
            schema: 1,
            findings: vec![mados_api::health::Finding {
                id: "service-failed:getty@tty1.service".into(),
                severity: mados_api::health::Severity::Problem,
                title: String::new(),
                detail: String::new(),
                fix: None,
            }],
            checked: vec![],
            skipped: vec![("your services".into(), "x".into())],
        };
        assert_eq!(
            finding_ids(&hr),
            "service-failed:getty@tty1.service,skipped-your-services"
        );
        let a = AskReport {
            schema: 1,
            opened: "ok".into(),
            seconds: 2.0,
        };
        assert_eq!(a.marker(), "opened=ok seconds=2.0");
        assert_eq!(flathub_status("fedora\nflathub\n"), "ok");
        assert_eq!(flathub_status("fedora\n"), "missing");
        assert_eq!(flathub_status(""), "missing");
        assert_eq!(token("bootc is not installed; x"), "bootc-is-not-installed--x");
    }
}
