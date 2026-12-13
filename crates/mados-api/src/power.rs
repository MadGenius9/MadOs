//! Power: battery (UPower), power profiles (power-profiles-daemon API) and
//! the idle timeouts of KDE's power manager (PowerDevil).
//!
//! All three are upstream services used directly, like NetworkManager:
//! UPower is read-only, the power-profiles API (served by tuned-ppd or
//! power-profiles-daemon) authorizes profile switches with its own polkit
//! action, and the idle timeouts are the user's own PowerDevil settings in
//! `~/.config/powerdevilrc`, written the way KDE's power settings module
//! writes them, after which PowerDevil is asked over the session bus to
//! reload them. Nothing here needs privileges.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::Connection;

pub const UPOWER_SERVICE: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const DISPLAY_DEVICE: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const DEVICE_INTERFACE: &str = "org.freedesktop.UPower.Device";
/// UPower device type of a laptop battery.
pub const DEVICE_TYPE_BATTERY: u32 = 2;

/// (service, object path, interface) of the power-profiles API, newest name
/// first; tuned-ppd and power-profiles-daemon serve both.
const PROFILE_SERVICES: [(&str, &str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
        "org.freedesktop.UPower.PowerProfiles",
    ),
    (
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    ),
];

pub const POWERDEVIL_SERVICE: &str = "org.kde.Solid.PowerManagement";

// ---------------------------------------------------------------- Battery

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Battery {
    /// Combined charge of all system batteries, 0–100.
    pub percent: f64,
    /// "charging", "discharging", "empty", "full", "not charging" or "unknown".
    pub state: String,
    /// Seconds until empty while discharging, when UPower knows.
    pub time_to_empty: Option<u64>,
    /// Seconds until full while charging, when UPower knows.
    pub time_to_full: Option<u64>,
    /// Full-charge capacity relative to the design capacity (battery health),
    /// of the first system battery, when the hardware reports it.
    pub capacity: Option<f64>,
    /// Whether the computer is running on battery power now.
    pub on_battery: bool,
}

/// UPower `Device.State` as a short word.
pub fn battery_state_name(state: u32) -> &'static str {
    match state {
        1 => "charging",
        2 => "discharging",
        3 => "empty",
        4 => "full",
        // 5 = pending charge (plugged in, held back), 6 = pending discharge.
        5 | 6 => "not charging",
        _ => "unknown",
    }
}

async fn device(conn: &Connection, path: &str) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::Proxy::new(conn, UPOWER_SERVICE, path.to_string(), DEVICE_INTERFACE).await
}

fn nonzero(v: i64) -> Option<u64> {
    (v > 0).then_some(v as u64)
}

/// The system battery, or `None` when the computer has none (desktop,
/// virtual machine). An error means UPower could not be asked.
pub async fn battery(conn: &Connection) -> zbus::Result<Option<Battery>> {
    let display = device(conn, DISPLAY_DEVICE).await?;
    let present: bool = display.get_property("IsPresent").await?;
    let kind: u32 = display.get_property("Type").await?;
    if !present || kind != DEVICE_TYPE_BATTERY {
        return Ok(None);
    }
    let upower = zbus::Proxy::new(conn, UPOWER_SERVICE, UPOWER_PATH, UPOWER_SERVICE).await?;
    let on_battery: bool = upower.get_property("OnBattery").await.unwrap_or(false);
    // Health is per battery; the display device only aggregates charge.
    let mut capacity = None;
    let devices: Vec<OwnedObjectPath> = upower.call("EnumerateDevices", &()).await.unwrap_or_default();
    for path in devices {
        let d = device(conn, path.as_str()).await?;
        let is_battery = d.get_property::<u32>("Type").await.ok() == Some(DEVICE_TYPE_BATTERY);
        if is_battery && d.get_property::<bool>("PowerSupply").await.unwrap_or(false) {
            capacity = d
                .get_property::<f64>("Capacity")
                .await
                .ok()
                .filter(|c| *c > 0.0 && *c <= 100.0);
            break;
        }
    }
    Ok(Some(Battery {
        percent: display.get_property::<f64>("Percentage").await?.clamp(0.0, 100.0),
        state: battery_state_name(display.get_property("State").await?).into(),
        time_to_empty: nonzero(display.get_property("TimeToEmpty").await.unwrap_or(0)),
        time_to_full: nonzero(display.get_property("TimeToFull").await.unwrap_or(0)),
        capacity,
        on_battery,
    }))
}

/// "3 h 12 min", "45 min" or "less than a minute".
pub fn format_duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "less than a minute".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

// ---------------------------------------------------------------- Power profiles

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct PowerProfiles {
    /// "power-saver", "balanced" or "performance".
    pub active: String,
    /// Profiles this computer offers, in the order power-saver, balanced,
    /// performance.
    pub available: Vec<String>,
    /// Why performance is currently held back (e.g. "high-operating-temperature").
    pub degraded: Option<String>,
}

/// Display name of a power profile.
pub fn profile_label(profile: &str) -> &str {
    match profile {
        "power-saver" => "Power Saver",
        "balanced" => "Balanced",
        "performance" => "Performance",
        other => other,
    }
}

fn is_missing_service(e: &zbus::Error) -> bool {
    let s = e.to_string();
    s.contains("ServiceUnknown") || s.contains("NameHasNoOwner")
}

/// The first power-profiles service that answers, with its proxy.
async fn profiles_proxy(conn: &Connection) -> zbus::Result<Option<zbus::Proxy<'static>>> {
    for (service, path, interface) in PROFILE_SERVICES {
        let p = zbus::Proxy::new(conn, service, path, interface).await?;
        match p.get_property::<String>("ActiveProfile").await {
            Ok(_) => return Ok(Some(p)),
            Err(e) if is_missing_service(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// Current and available power profiles, or `None` when no power-profiles
/// service is installed.
pub async fn power_profiles(conn: &Connection) -> zbus::Result<Option<PowerProfiles>> {
    let Some(p) = profiles_proxy(conn).await? else {
        return Ok(None);
    };
    let listed: Vec<HashMap<String, OwnedValue>> = p.get_property("Profiles").await?;
    let names: Vec<String> = listed
        .iter()
        .filter_map(|m| String::try_from(m.get("Profile")?.try_clone().ok()?).ok())
        .collect();
    let available = ["power-saver", "balanced", "performance"]
        .into_iter()
        .filter(|n| names.iter().any(|x| x == n))
        .map(str::to_string)
        .collect();
    let degraded: String = p.get_property("PerformanceDegraded").await.unwrap_or_default();
    Ok(Some(PowerProfiles {
        active: p.get_property("ActiveProfile").await?,
        available,
        degraded: Some(degraded).filter(|d| !d.is_empty()),
    }))
}

/// Switches the power profile. The service checks polkit
/// (`org.freedesktop.UPower.PowerProfiles.switch-profile`, allowed for the
/// active local session by default).
pub async fn set_power_profile(conn: &Connection, profile: &str) -> zbus::Result<()> {
    let Some(p) = profiles_proxy(conn).await? else {
        return Err(zbus::Error::Failure("power profiles are not available".into()));
    };
    p.set_property("ActiveProfile", profile)
        .await
        .map_err(zbus::Error::from)
}

// ---------------------------------------------------------------- Idle timeouts

/// PowerDevil profile, chosen by PowerDevil from the power source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    Battery,
}

impl PowerSource {
    fn group(self) -> &'static str {
        match self {
            PowerSource::Ac => "AC",
            PowerSource::Battery => "Battery",
        }
    }
}

/// What PowerDevil does when the user is idle; `None` = never.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct IdleSettings {
    pub dim_after: Option<u32>,
    pub screen_off_after: Option<u32>,
    pub sleep_after: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleAction {
    DimScreen,
    ScreenOff,
    Sleep,
}

/// Facts PowerDevil's defaults depend on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Platform {
    pub virtual_machine: bool,
    pub can_suspend: bool,
}

/// Asks systemd whether this is a virtual machine and logind whether the
/// system can suspend, as PowerDevil does. Unknown answers count as a
/// physical machine that can suspend.
pub async fn platform(system: &Connection) -> Platform {
    let virt = async {
        let p = zbus::Proxy::new(
            system,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
        .await?;
        p.get_property::<String>("Virtualization").await
    };
    let suspend = async {
        let p = zbus::Proxy::new(
            system,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await?;
        p.call::<_, _, String>("CanSuspend", &()).await
    };
    Platform {
        virtual_machine: virt.await.map(|v| !v.is_empty()).unwrap_or(false),
        can_suspend: suspend.await.map(|v| v != "no" && v != "na").unwrap_or(true),
    }
}

/// PowerDevil's built-in defaults for a desktop or laptop (not a phone).
pub fn default_idle(source: PowerSource, platform: Platform) -> IdleSettings {
    let (dim, off, sleep) = match source {
        PowerSource::Ac => (300, 600, 900),
        PowerSource::Battery => (120, 300, 600),
    };
    // PowerDevil never suspends a VM by default (KDE bug 473835).
    let sleeps = !platform.virtual_machine && platform.can_suspend;
    IdleSettings {
        dim_after: Some(dim),
        screen_off_after: Some(off),
        sleep_after: sleeps.then_some(sleep),
    }
}

/// `$XDG_CONFIG_HOME/powerdevilrc`, or `~/.config/powerdevilrc`.
pub fn powerdevil_config() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("powerdevilrc"))
}

/// AutoSuspendAction value for "sleep" (PowerDevil `PowerButtonAction::Sleep`).
const ACTION_SLEEP: u32 = 1;

fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// The idle settings in effect for `source`: the user's file over
/// PowerDevil's defaults. A missing or unreadable file means defaults.
pub fn idle_settings(config: &Path, source: PowerSource, platform: Platform) -> IdleSettings {
    let text = fs::read_to_string(config).unwrap_or_default();
    let cfg = KConfig::parse(&text);
    let defaults = default_idle(source, platform);
    let g = source.group();
    let display = [g, "Display"];
    let suspend = [g, "SuspendAndShutdown"];
    let num = |group: &[&str], key| cfg.get(group, key).and_then(|v| v.parse::<u32>().ok());
    let flag = |group: &[&str], key| cfg.get(group, key).and_then(|v| parse_bool(&v));
    let timed = |enabled: Option<bool>, secs: Option<u32>, default: Option<u32>| match enabled {
        Some(false) => None,
        // Enabled but without a timeout falls back to the default timeout.
        _ => secs.or(default).filter(|s| *s > 0),
    };
    let sleep_action = num(&suspend, "AutoSuspendAction");
    IdleSettings {
        dim_after: timed(
            flag(&display, "DimDisplayWhenIdle"),
            num(&display, "DimDisplayIdleTimeoutSec"),
            defaults.dim_after,
        ),
        screen_off_after: timed(
            flag(&display, "TurnOffDisplayWhenIdle"),
            num(&display, "TurnOffDisplayIdleTimeoutSec"),
            defaults.screen_off_after,
        ),
        sleep_after: match sleep_action {
            Some(0) => None,
            Some(_) => num(&suspend, "AutoSuspendIdleTimeoutSec").or(Some(900)),
            None => num(&suspend, "AutoSuspendIdleTimeoutSec")
                .filter(|_| defaults.sleep_after.is_some())
                .or(defaults.sleep_after),
        }
        .filter(|s| *s > 0),
    }
}

/// Saves one idle timeout (`None` = never) for `source`, keeping every other
/// setting in the file. Call [`reload_powerdevil`] afterwards.
pub fn set_idle(config: &Path, source: PowerSource, action: IdleAction, after: Option<u32>) -> io::Result<()> {
    let text = match fs::read_to_string(config) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut cfg = KConfig::parse(&text);
    let g = source.group();
    let display = [g, "Display"];
    let suspend = [g, "SuspendAndShutdown"];
    let after = after.filter(|s| *s > 0);
    match action {
        IdleAction::DimScreen | IdleAction::ScreenOff => {
            let (flag, secs) = if action == IdleAction::DimScreen {
                ("DimDisplayWhenIdle", "DimDisplayIdleTimeoutSec")
            } else {
                ("TurnOffDisplayWhenIdle", "TurnOffDisplayIdleTimeoutSec")
            };
            cfg.set(&display, flag, if after.is_some() { "true" } else { "false" });
            if let Some(s) = after {
                cfg.set(&display, secs, &s.to_string());
            }
        }
        IdleAction::Sleep => match after {
            None => cfg.set(&suspend, "AutoSuspendAction", "0"),
            Some(s) => {
                // Keep a hibernate or shut-down action chosen in KDE's settings.
                let current = cfg
                    .get(&suspend, "AutoSuspendAction")
                    .and_then(|v| v.parse::<u32>().ok())
                    .filter(|a| *a != 0)
                    .unwrap_or(ACTION_SLEEP);
                cfg.set(&suspend, "AutoSuspendAction", &current.to_string());
                cfg.set(&suspend, "AutoSuspendIdleTimeoutSec", &s.to_string());
            }
        },
    }
    if let Some(dir) = config.parent() {
        fs::create_dir_all(dir)?;
    }
    // Replace the file in one step so PowerDevil never reads half of it.
    let tmp = config.with_extension("mados-tmp");
    fs::write(&tmp, cfg.to_string())?;
    fs::rename(&tmp, config)
}

/// Asks PowerDevil (session bus) to re-read its settings, as KDE's power
/// settings module does after saving. `Ok(false)` when PowerDevil is not
/// running; the settings then apply when it next starts.
pub async fn reload_powerdevil(session: &Connection) -> zbus::Result<bool> {
    let p = zbus::Proxy::new(
        session,
        POWERDEVIL_SERVICE,
        "/org/kde/Solid/PowerManagement",
        POWERDEVIL_SERVICE,
    )
    .await?;
    match p.call::<_, _, ()>("refreshStatus", &()).await {
        Ok(()) => Ok(true),
        Err(e) if is_missing_service(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------- KConfig file

/// Minimal reader/writer for KDE's INI dialect (KConfig): groups such as
/// `[AC][Display]`, `key=value` entries, comments. Edits keep every other
/// line of the file as it was.
#[derive(Debug, Default)]
struct KConfig {
    lines: Vec<String>,
}

/// `[AC][Display]` -> `["AC", "Display"]`; `None` for non-group lines.
fn group_of(line: &str) -> Option<Vec<String>> {
    let mut rest = line.trim();
    if !rest.starts_with('[') {
        return None;
    }
    let mut parts = Vec::new();
    while let Some(r) = rest.strip_prefix('[') {
        let end = r.find(']')?;
        let part = &r[..end];
        // `[$i]` and other `$` markers are options, not part of the name.
        if !part.starts_with('$') {
            parts.push(part.to_string());
        }
        rest = &r[end + 1..];
    }
    rest.trim().is_empty().then_some(parts)
}

/// Key of an entry line, without option markers such as `[$e]`.
fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, _) = t.split_once('=')?;
    let k = k.trim_end();
    Some(k.split_once("[$").map_or(k, |(base, _)| base))
}

impl KConfig {
    fn parse(text: &str) -> Self {
        Self {
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    fn matches(found: &[String], group: &[&str]) -> bool {
        found.len() == group.len() && found.iter().zip(group).all(|(a, b)| a == b)
    }

    /// Value of `key` in `group`; the last entry wins, as in KConfig.
    fn get(&self, group: &[&str], key: &str) -> Option<String> {
        let mut current: Vec<String> = Vec::new();
        let mut value = None;
        for line in &self.lines {
            if let Some(g) = group_of(line) {
                current = g;
            } else if Self::matches(&current, group) && key_of(line) == Some(key) {
                value = line.split_once('=').map(|(_, v)| v.trim().to_string());
            }
        }
        value
    }

    fn set(&mut self, group: &[&str], key: &str, value: &str) {
        let entry = format!("{key}={value}");
        let mut current: Vec<String> = Vec::new();
        let mut existing = None;
        let mut group_end = None;
        for (i, line) in self.lines.iter().enumerate() {
            let header = group_of(line);
            let is_header = header.is_some();
            if let Some(g) = header {
                current = g;
            }
            if !Self::matches(&current, group) {
                continue;
            }
            if !is_header && key_of(line) == Some(key) {
                existing = Some(i);
            }
            // New entries go after the group's last non-blank line.
            if is_header || !line.trim().is_empty() {
                group_end = Some(i + 1);
            }
        }
        if let Some(i) = existing {
            self.lines[i] = entry;
        } else if let Some(i) = group_end {
            self.lines.insert(i, entry);
        } else {
            if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                self.lines.push(String::new());
            }
            self.lines
                .push(group.iter().map(|g| format!("[{g}]")).collect::<String>());
            self.lines.push(entry);
        }
    }
}

impl std::fmt::Display for KConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for line in &self.lines {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHYSICAL: Platform = Platform {
        virtual_machine: false,
        can_suspend: true,
    };

    #[test]
    fn kconfig_groups_keys_and_edits() {
        let text = "# comment\n[General]\nfoo=1\n\n[AC][Display]\nDimDisplayWhenIdle[$e]=false\nTurnOffDisplayIdleTimeoutSec=60\n\n[AC]\nicon=x\n";
        let mut c = KConfig::parse(text);
        assert_eq!(
            c.get(&["AC", "Display"], "DimDisplayWhenIdle").as_deref(),
            Some("false")
        );
        assert_eq!(c.get(&["AC"], "icon").as_deref(), Some("x"));
        assert_eq!(c.get(&["AC"], "TurnOffDisplayIdleTimeoutSec"), None, "other group");
        c.set(&["AC", "Display"], "TurnOffDisplayIdleTimeoutSec", "120");
        c.set(&["AC", "Display"], "DimDisplayIdleTimeoutSec", "30");
        c.set(&["Battery", "SuspendAndShutdown"], "AutoSuspendAction", "0");
        assert_eq!(
            c.to_string(),
            "# comment\n[General]\nfoo=1\n\n[AC][Display]\nDimDisplayWhenIdle[$e]=false\nTurnOffDisplayIdleTimeoutSec=120\nDimDisplayIdleTimeoutSec=30\n\n[AC]\nicon=x\n\n[Battery][SuspendAndShutdown]\nAutoSuspendAction=0\n"
        );
        assert_eq!(group_of("[AC][Display][$i]"), Some(vec!["AC".into(), "Display".into()]));
        assert_eq!(group_of("[broken"), None);
        assert_eq!(key_of("  # x=1"), None);
    }

    #[test]
    fn kconfig_empty_group_and_empty_file() {
        let mut c = KConfig::parse("[AC][Display]\n[Other]\nx=1\n");
        c.set(&["AC", "Display"], "k", "v");
        assert_eq!(c.to_string(), "[AC][Display]\nk=v\n[Other]\nx=1\n");
        let mut e = KConfig::parse("");
        e.set(&["AC", "Display"], "k", "v");
        assert_eq!(e.to_string(), "[AC][Display]\nk=v\n");
    }

    #[test]
    fn idle_defaults_follow_powerdevil() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join("powerdevilrc");
        assert_eq!(
            idle_settings(&rc, PowerSource::Ac, PHYSICAL),
            IdleSettings {
                dim_after: Some(300),
                screen_off_after: Some(600),
                sleep_after: Some(900)
            }
        );
        assert_eq!(
            idle_settings(&rc, PowerSource::Battery, PHYSICAL).sleep_after,
            Some(600)
        );
        let vm = Platform {
            virtual_machine: true,
            can_suspend: true,
        };
        assert_eq!(
            idle_settings(&rc, PowerSource::Ac, vm).sleep_after,
            None,
            "no sleep in a VM"
        );
        let no_suspend = Platform {
            virtual_machine: false,
            can_suspend: false,
        };
        assert_eq!(idle_settings(&rc, PowerSource::Ac, no_suspend).sleep_after, None);
    }

    #[test]
    fn idle_round_trip_keeps_other_settings() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join("sub/powerdevilrc");
        set_idle(&rc, PowerSource::Ac, IdleAction::ScreenOff, Some(120)).unwrap();
        set_idle(&rc, PowerSource::Ac, IdleAction::DimScreen, None).unwrap();
        set_idle(&rc, PowerSource::Battery, IdleAction::Sleep, None).unwrap();
        let ac = idle_settings(&rc, PowerSource::Ac, PHYSICAL);
        assert_eq!(
            ac,
            IdleSettings {
                dim_after: None,
                screen_off_after: Some(120),
                sleep_after: Some(900)
            }
        );
        assert_eq!(idle_settings(&rc, PowerSource::Battery, PHYSICAL).sleep_after, None);

        // A hibernate action set in KDE's settings survives a timeout change.
        let text = fs::read_to_string(&rc).unwrap() + "\n[AC][SuspendAndShutdown]\nAutoSuspendAction=2\nLidAction=1\n";
        fs::write(&rc, text).unwrap();
        set_idle(&rc, PowerSource::Ac, IdleAction::Sleep, Some(1800)).unwrap();
        let text = fs::read_to_string(&rc).unwrap();
        assert!(
            text.contains("AutoSuspendAction=2\nLidAction=1\nAutoSuspendIdleTimeoutSec=1800"),
            "{text}"
        );
        assert_eq!(idle_settings(&rc, PowerSource::Ac, PHYSICAL).sleep_after, Some(1800));

        // Turning sleep on again in a VM, where the default is off.
        let vm = Platform {
            virtual_machine: true,
            can_suspend: true,
        };
        set_idle(&rc, PowerSource::Battery, IdleAction::Sleep, Some(300)).unwrap();
        assert_eq!(idle_settings(&rc, PowerSource::Battery, vm).sleep_after, Some(300));
        assert!(!rc.with_extension("mados-tmp").exists());
    }

    #[test]
    fn labels_and_durations() {
        assert_eq!(battery_state_name(1), "charging");
        assert_eq!(battery_state_name(5), "not charging");
        assert_eq!(battery_state_name(99), "unknown");
        assert_eq!(profile_label("power-saver"), "Power Saver");
        assert_eq!(format_duration(30), "less than a minute");
        assert_eq!(format_duration(45 * 60), "45 min");
        assert_eq!(format_duration(7200), "2 h");
        assert_eq!(format_duration(3 * 3600 + 12 * 60 + 5), "3 h 12 min");
    }
}
