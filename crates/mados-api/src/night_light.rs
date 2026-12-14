//! Night Light: warmer screen colours in the evening, or all the time.
//!
//! The compositor (KWin) does the colour change. Its settings are the user's
//! `[NightColor]` group in `~/.config/kwinrc`, the same keys KDE's Night
//! Light settings write: `Active`, `Mode` (`Constant` = always on,
//! `DarkLight` = from sunset to sunrise, following the desktop's day and
//! night schedule) and `NightTemperature` (kelvin). KWin watches the file
//! and applies a change at once after the change signal
//! ([`crate::kconfig::notify_changed`]). What it is doing right now (running,
//! paused, day or night, the next change) comes from KWin's
//! `org.kde.KWin.NightLight` D-Bus interface, which also offers a short
//! preview of a colour temperature. Nothing here needs privileges.

use crate::kconfig::{self, parse_bool, KConfig};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use zbus::Connection;

pub const CONFIG_FILE: &str = "kwinrc";
const GROUP: &str = "NightColor";
const SERVICE: &str = "org.kde.KWin.NightLight";
const PATH: &str = "/org/kde/KWin/NightLight";

/// KWin's limits and default for the night colour temperature (kelvin).
pub const MIN_KELVIN: u32 = 1000;
pub const MAX_KELVIN: u32 = 6500;
pub const DEFAULT_KELVIN: u32 = 4500;

/// `~/.config/kwinrc`.
pub fn config_path() -> Option<PathBuf> {
    kconfig::user_config(CONFIG_FILE)
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NightLightMode {
    #[default]
    Off,
    /// From sunset to sunrise.
    Schedule,
    AlwaysOn,
}

impl NightLightMode {
    pub const ALL: [NightLightMode; 3] = [Self::Off, Self::Schedule, Self::AlwaysOn];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Schedule => "Sunset to sunrise",
            Self::AlwaysOn => "Always on",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub struct NightLightSettings {
    pub mode: NightLightMode,
    /// Colour temperature at night (kelvin); lower is warmer.
    pub kelvin: u32,
}

/// The settings in `config`; a missing file means KDE's defaults (off).
pub fn settings(config: &Path) -> NightLightSettings {
    let cfg = KConfig::read_or_default(config);
    let active = cfg
        .get(&[GROUP], "Active")
        .and_then(|v| parse_bool(&v))
        .unwrap_or(false);
    // KWin reads the mode by name; any other value means the schedule.
    let constant = matches!(cfg.get(&[GROUP], "Mode").as_deref(), Some("Constant" | "0"));
    let kelvin = cfg
        .get(&[GROUP], "NightTemperature")
        .and_then(|v| v.parse::<u32>().ok())
        .map(|k| k.clamp(MIN_KELVIN, MAX_KELVIN))
        .unwrap_or(DEFAULT_KELVIN);
    NightLightSettings {
        mode: match (active, constant) {
            (false, _) => NightLightMode::Off,
            (true, true) => NightLightMode::AlwaysOn,
            (true, false) => NightLightMode::Schedule,
        },
        kelvin,
    }
}

/// Saves the mode, keeping every other setting (the temperature, KDE's
/// schedule). Call [`apply`] afterwards.
pub fn set_mode(config: &Path, mode: NightLightMode) -> io::Result<()> {
    let mut cfg = KConfig::read(config)?;
    match mode {
        // The mode stays as it was, so turning it on again restores it.
        NightLightMode::Off => cfg.set(&[GROUP], "Active", "false"),
        NightLightMode::Schedule | NightLightMode::AlwaysOn => {
            cfg.set(&[GROUP], "Active", "true");
            let name = if mode == NightLightMode::AlwaysOn {
                "Constant"
            } else {
                "DarkLight"
            };
            cfg.set(&[GROUP], "Mode", name);
        }
    }
    cfg.write(config)
}

/// Saves the night colour temperature (clamped to KWin's range). Call
/// [`apply`] afterwards.
pub fn set_kelvin(config: &Path, kelvin: u32) -> io::Result<()> {
    let mut cfg = KConfig::read(config)?;
    cfg.set(
        &[GROUP],
        "NightTemperature",
        &kelvin.clamp(MIN_KELVIN, MAX_KELVIN).to_string(),
    );
    cfg.write(config)
}

/// Tells KWin to re-read its Night Light settings, as KDE's settings do.
pub async fn apply(session: &Connection) -> zbus::Result<()> {
    kconfig::notify_changed(session, CONFIG_FILE, GROUP, &["Active", "Mode", "NightTemperature"]).await
}

/// What KWin is doing now.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct NightLightLive {
    /// The display hardware and driver can change colour temperature.
    pub available: bool,
    /// Turned on in the settings.
    pub enabled: bool,
    /// Turned on and not paused.
    pub running: bool,
    /// Paused for now (KDE's "Suspend Night Light" or an app).
    pub inhibited: bool,
    /// On the schedule, whether it is daytime now.
    pub daylight: bool,
    pub current_kelvin: u32,
    /// Unix time of the next change on the schedule; `None` when always on.
    pub next_change: Option<i64>,
}

fn proxy(session: &Connection) -> impl std::future::Future<Output = zbus::Result<zbus::Proxy<'static>>> + '_ {
    zbus::Proxy::new(session, SERVICE, PATH, SERVICE)
}

fn is_missing(e: &zbus::Error) -> bool {
    let s = e.to_string();
    s.contains("ServiceUnknown") || s.contains("NameHasNoOwner") || s.contains("UnknownObject")
}

/// KWin's live state, or `None` when KWin's Night Light is not on the bus
/// (no KDE session, or an X11/other compositor).
pub async fn live(session: &Connection) -> zbus::Result<Option<NightLightLive>> {
    let p = proxy(session).await?;
    let available = match p.get_property::<bool>("available").await {
        Ok(v) => v,
        Err(e) if is_missing(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let next: u64 = p.get_property("scheduledTransitionDateTime").await.unwrap_or(0);
    Ok(Some(NightLightLive {
        available,
        enabled: p.get_property("enabled").await?,
        running: p.get_property("running").await?,
        inhibited: p.get_property("inhibited").await.unwrap_or(false),
        daylight: p.get_property("daylight").await.unwrap_or(false),
        current_kelvin: p.get_property("currentTemperature").await.unwrap_or(0),
        next_change: (next > 0).then_some(next as i64),
    }))
}

/// Shows `kelvin` on screen for a moment, without saving it (KWin's preview,
/// as KDE's settings do while the slider moves).
pub async fn preview(session: &Connection, kelvin: u32) -> zbus::Result<()> {
    proxy(session)
        .await?
        .call::<_, _, ()>("preview", &(kelvin.clamp(MIN_KELVIN, MAX_KELVIN),))
        .await
}

/// Ends a [`preview`].
pub async fn stop_preview(session: &Connection) -> zbus::Result<()> {
    proxy(session).await?.call::<_, _, ()>("stopPreview", &()).await
}

/// How warm a colour temperature looks, in words.
pub fn warmth_label(kelvin: u32) -> &'static str {
    match kelvin {
        0..=2499 => "very warm",
        2500..=3499 => "warm",
        3500..=4999 => "slightly warm",
        _ => "barely warm",
    }
}

/// One or two sentences for the assistant and the Settings page.
pub fn describe(s: &NightLightSettings, live: Option<&NightLightLive>, now: i64) -> String {
    let mut msg = match s.mode {
        NightLightMode::Off => return "Night Light is off.".into(),
        NightLightMode::AlwaysOn => "Night Light is always on".to_string(),
        NightLightMode::Schedule => "Night Light is on from sunset to sunrise".to_string(),
    };
    msg.push_str(&format!(" ({} K, {}).", s.kelvin, warmth_label(s.kelvin)));
    let Some(l) = live else { return msg };
    if !l.available {
        msg.push_str(" This display can't change its colours (common in virtual machines).");
    } else if l.inhibited {
        msg.push_str(" It is paused right now.");
    } else if s.mode == NightLightMode::Schedule {
        let next = l.next_change.map(|t| crate::dnd::when(t, now));
        msg.push_str(&match (l.daylight, next) {
            (true, Some(t)) => format!(" It's daytime: the screen turns warmer at {t}."),
            (false, Some(t)) => format!(" It's on now, until {t}."),
            (true, None) => " It's daytime now.".into(),
            (false, None) => " It's on now.".into(),
        });
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn defaults_and_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join(CONFIG_FILE);
        assert_eq!(
            settings(&rc),
            NightLightSettings {
                mode: NightLightMode::Off,
                kelvin: DEFAULT_KELVIN
            }
        );
        fs::write(
            &rc,
            "[Compositing]\nBackend=OpenGL\n\n[NightColor]\nDayTemperature=6000\n",
        )
        .unwrap();
        set_mode(&rc, NightLightMode::AlwaysOn).unwrap();
        set_kelvin(&rc, 3000).unwrap();
        assert_eq!(
            settings(&rc),
            NightLightSettings {
                mode: NightLightMode::AlwaysOn,
                kelvin: 3000
            }
        );
        set_mode(&rc, NightLightMode::Schedule).unwrap();
        assert_eq!(settings(&rc).mode, NightLightMode::Schedule);
        set_mode(&rc, NightLightMode::Off).unwrap();
        assert_eq!(settings(&rc).mode, NightLightMode::Off);
        let text = fs::read_to_string(&rc).unwrap();
        assert!(text.starts_with("[Compositing]\nBackend=OpenGL\n"), "{text}");
        assert!(text.contains("DayTemperature=6000"), "{text}");
        assert!(text.contains("Mode=DarkLight"), "the mode is kept while off: {text}");
        set_kelvin(&rc, 99_999).unwrap();
        assert_eq!(settings(&rc).kelvin, MAX_KELVIN);
    }

    #[test]
    fn reads_what_kde_writes() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join(CONFIG_FILE);
        fs::write(&rc, "[NightColor]\nActive=true\n").unwrap();
        assert_eq!(settings(&rc).mode, NightLightMode::Schedule, "KWin's default mode");
        fs::write(&rc, "[NightColor]\nActive=true\nMode=Constant\nNightTemperature=200\n").unwrap();
        assert_eq!(
            settings(&rc),
            NightLightSettings {
                mode: NightLightMode::AlwaysOn,
                kelvin: MIN_KELVIN
            }
        );
    }

    #[test]
    fn descriptions() {
        let now = 1_800_000_000;
        let s = NightLightSettings {
            mode: NightLightMode::Schedule,
            kelvin: 3000,
        };
        assert_eq!(
            describe(&s, None, now),
            "Night Light is on from sunset to sunrise (3000 K, warm)."
        );
        let day = NightLightLive {
            available: true,
            enabled: true,
            daylight: true,
            next_change: Some(now + 600),
            ..Default::default()
        };
        assert!(describe(&s, Some(&day), now).contains("turns warmer at"));
        let vm = NightLightLive::default();
        assert!(describe(&s, Some(&vm), now).contains("can't change"));
        let off = NightLightSettings {
            mode: NightLightMode::Off,
            kelvin: 3000,
        };
        assert_eq!(describe(&off, Some(&day), now), "Night Light is off.");
        assert_eq!(
            serde_json::to_string(&NightLightMode::AlwaysOn).unwrap(),
            "\"always_on\""
        );
    }
}
