//! Do Not Disturb: notifications stay quiet (no pop-ups, no sounds) until a
//! time, or until the user turns it off.
//!
//! This is Plasma's own Do Not Disturb, so the bell in the panel, KDE's
//! notification settings and MadOS show and change the same thing. Plasma
//! keeps it as `[DoNotDisturb] Until=<date and time>` in the user's
//! `~/.config/plasmanotifyrc`; the notification applet watches that file
//! (KConfigWatcher) and applies a change at once after the change signal
//! ([`crate::kconfig::notify_changed`]). "Until turned off" is a time a year
//! ahead, as Plasma's own switch writes it. Notifications that arrive in the
//! meantime still go to the notification history. Nothing here needs
//! privileges.

use crate::kconfig::{self, KConfig};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use zbus::Connection;

pub const CONFIG_FILE: &str = "plasmanotifyrc";
const GROUP: &str = "DoNotDisturb";
const KEY: &str = "Until";
/// How far ahead Plasma's switch sets the end time for "until turned off".
pub const UNTIL_TURNED_OFF_SECS: i64 = 365 * 86400;
/// End times further ahead than this read as "until turned off" (Plasma's
/// applet does the same when it shows the end time).
const OPEN_ENDED_AFTER_SECS: i64 = 100 * 86400;
/// The longest timed Do Not Disturb the assistant accepts (a week).
pub const MAX_MINUTES: u32 = 7 * 24 * 60;

/// `~/.config/plasmanotifyrc`.
pub fn config_path() -> Option<PathBuf> {
    kconfig::user_config(CONFIG_FILE)
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct DndStatus {
    pub on: bool,
    /// When it ends by itself (Unix time); `None` when off or until turned off.
    pub until: Option<i64>,
    /// On until the user turns it off.
    pub until_turned_off: bool,
}

/// How long Do Not Disturb stays on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DndLength {
    Minutes(u32),
    /// Until 08:00 the next morning.
    UntilMorning,
    UntilTurnedOff,
}

impl DndLength {
    /// The end time for this length, starting `now`.
    pub fn end(self, now: i64) -> i64 {
        match self {
            DndLength::Minutes(m) => now + i64::from(m.clamp(1, MAX_MINUTES)) * 60,
            DndLength::UntilMorning => kconfig::next_local_hour(now, 8).unwrap_or(now + 12 * 3600),
            DndLength::UntilTurnedOff => now + UNTIL_TURNED_OFF_SECS,
        }
    }

    /// "for 1 hour", "until tomorrow morning", "until you turn it off".
    pub fn phrase(self) -> String {
        match self {
            DndLength::Minutes(m) => format!("for {}", minutes_phrase(m)),
            DndLength::UntilMorning => "until tomorrow morning".into(),
            DndLength::UntilTurnedOff => "until you turn it off".into(),
        }
    }
}

/// "30 minutes", "1 hour", "2 hours", "1 hour 30 minutes", "2 days".
pub fn minutes_phrase(minutes: u32) -> String {
    let plural = |n: u32, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let (d, h, m) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    match (d, h, m) {
        (0, 0, m) => plural(m, "minute"),
        (0, h, 0) => plural(h, "hour"),
        (0, h, m) => format!("{} {}", plural(h, "hour"), plural(m, "minute")),
        (d, 0, 0) => plural(d, "day"),
        _ => plural(minutes.div_ceil(60), "hour"),
    }
}

/// Do Not Disturb as set in `config`, at time `now`.
pub fn status(config: &Path, now: i64) -> DndStatus {
    let cfg = KConfig::read_or_default(config);
    let until = cfg.get(&[GROUP], KEY).and_then(|v| kconfig::parse_datetime(&v));
    match until {
        Some(t) if t > now => {
            let open = t - now > OPEN_ENDED_AFTER_SECS;
            DndStatus {
                on: true,
                until: (!open).then_some(t),
                until_turned_off: open,
            }
        }
        _ => DndStatus::default(),
    }
}

/// Turns Do Not Disturb on until `until` (Unix time), or off with `None`,
/// keeping every other notification setting. Call [`apply`] afterwards.
pub fn set(config: &Path, until: Option<i64>) -> io::Result<()> {
    let mut cfg = KConfig::read(config)?;
    match until.and_then(kconfig::format_datetime) {
        Some(v) => cfg.set(&[GROUP], KEY, &v),
        // Plasma's own "off" leaves no end time.
        None => cfg.remove(&[GROUP], KEY),
    }
    cfg.write(config)
}

/// When Plasma turns Do Not Disturb on by itself (its defaults: both on).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub struct AutoQuiet {
    /// While an app is full screen (a film, a game, a presentation).
    pub fullscreen: bool,
    /// While the screen is shared or mirrored (a call, a projector).
    pub sharing: bool,
}

const AUTO_KEYS: [&str; 3] = ["WhenFullscreen", "WhenScreenSharing", "WhenScreensMirrored"];

pub fn auto_quiet(config: &Path) -> AutoQuiet {
    let cfg = KConfig::read_or_default(config);
    let flag = |key| {
        cfg.get(&[GROUP], key)
            .and_then(|v| kconfig::parse_bool(&v))
            .unwrap_or(true)
    };
    AutoQuiet {
        fullscreen: flag("WhenFullscreen"),
        // Shown as one choice; on when either is on.
        sharing: flag("WhenScreenSharing") || flag("WhenScreensMirrored"),
    }
}

/// Saves the automatic rules; call [`apply`] afterwards.
pub fn set_auto_quiet(config: &Path, auto: AutoQuiet) -> io::Result<()> {
    let mut cfg = KConfig::read(config)?;
    let b = |v: bool| if v { "true" } else { "false" };
    cfg.set(&[GROUP], "WhenFullscreen", b(auto.fullscreen));
    cfg.set(&[GROUP], "WhenScreenSharing", b(auto.sharing));
    cfg.set(&[GROUP], "WhenScreensMirrored", b(auto.sharing));
    cfg.write(config)
}

/// Tells Plasma's notifications to re-read the setting, as KDE's own switch
/// does. Without a session bus the setting applies at the next login.
pub async fn apply(session: &Connection) -> zbus::Result<()> {
    let mut keys = vec![KEY];
    keys.extend(AUTO_KEYS);
    kconfig::notify_changed(session, CONFIG_FILE, GROUP, &keys).await
}

/// Whether the desktop's notification server is holding notifications back
/// now (Plasma's `Inhibited` property; also true while an app such as a
/// presentation asks for quiet). `None` when the server does not say.
pub async fn shell_quiet(session: &Connection) -> Option<bool> {
    let p = zbus::Proxy::new(
        session,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await
    .ok()?;
    p.get_property::<bool>("Inhibited").await.ok()
}

/// "Do Not Disturb is on until 14:05." and the like.
pub fn describe(st: &DndStatus, now: i64) -> String {
    match (st.on, st.until) {
        (false, _) => "Do Not Disturb is off. Notifications pop up as usual.".into(),
        (true, None) => "Do Not Disturb is on until you turn it off.".into(),
        (true, Some(t)) => format!("Do Not Disturb is on until {}.", when(t, now)),
    }
}

/// "14:05" today, "tomorrow 08:00", or a date further ahead.
pub fn when(t: i64, now: i64) -> String {
    let clock = kconfig::format_clock(t);
    if kconfig::same_local_day(t, now) {
        clock
    } else if kconfig::same_local_day(t, now + 86400) {
        format!("tomorrow {clock}")
    } else {
        let days = (t - now + 86399) / 86400;
        format!("{clock} in {days} days")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn on_off_and_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join(CONFIG_FILE);
        assert_eq!(status(&rc, NOW), DndStatus::default(), "missing file = off");

        fs::write(&rc, "[Applications][vlc]\nShowInHistory=false\n").unwrap();
        let end = DndLength::Minutes(60).end(NOW);
        set(&rc, Some(end)).unwrap();
        assert_eq!(
            status(&rc, NOW),
            DndStatus {
                on: true,
                until: Some(NOW + 3600),
                until_turned_off: false
            }
        );
        assert!(!status(&rc, NOW + 3600).on, "ends by itself");
        let text = fs::read_to_string(&rc).unwrap();
        assert!(text.starts_with("[Applications][vlc]\nShowInHistory=false\n"), "{text}");

        set(&rc, Some(DndLength::UntilTurnedOff.end(NOW))).unwrap();
        let st = status(&rc, NOW);
        assert!(st.on && st.until_turned_off && st.until.is_none(), "{st:?}");

        set(&rc, None).unwrap();
        assert_eq!(status(&rc, NOW), DndStatus::default());
        assert!(!fs::read_to_string(&rc).unwrap().contains("Until="));
    }

    #[test]
    fn reads_what_plasma_writes() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join(CONFIG_FILE);
        let end = NOW + 1800;
        let plasma = kconfig::format_datetime(end)
            .unwrap()
            .replace(&format!(",{}", end % 60), ",0.5");
        fs::write(&rc, format!("[DoNotDisturb]\nUntil={plasma}\nWhenFullscreen=false\n")).unwrap();
        let st = status(&rc, NOW);
        assert!(st.on && !st.until_turned_off, "{st:?}");
        fs::write(&rc, "[DoNotDisturb]\nUntil=\n").unwrap();
        assert!(!status(&rc, NOW).on, "empty = off");
        fs::write(&rc, "[DoNotDisturb]\nUntil=garbage\n").unwrap();
        assert!(!status(&rc, NOW).on);
    }

    #[test]
    fn automatic_rules() {
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join(CONFIG_FILE);
        let both = AutoQuiet {
            fullscreen: true,
            sharing: true,
        };
        assert_eq!(auto_quiet(&rc), both, "Plasma's defaults");
        set(&rc, Some(NOW + 600)).unwrap();
        let none = AutoQuiet {
            fullscreen: false,
            sharing: false,
        };
        set_auto_quiet(&rc, none).unwrap();
        assert_eq!(auto_quiet(&rc), none);
        assert!(status(&rc, NOW).on, "the end time is kept");
        fs::write(&rc, "[DoNotDisturb]\nWhenScreenSharing=false\n").unwrap();
        assert!(auto_quiet(&rc).sharing, "mirroring still on");
    }

    #[test]
    fn lengths_and_words() {
        assert_eq!(DndLength::Minutes(0).end(NOW), NOW + 60, "at least a minute");
        assert_eq!(DndLength::Minutes(u32::MAX).end(NOW), NOW + i64::from(MAX_MINUTES) * 60);
        let morning = DndLength::UntilMorning.end(NOW);
        assert!(morning > NOW && morning - NOW <= 25 * 3600);
        assert_eq!(minutes_phrase(1), "1 minute");
        assert_eq!(minutes_phrase(45), "45 minutes");
        assert_eq!(minutes_phrase(60), "1 hour");
        assert_eq!(minutes_phrase(90), "1 hour 30 minutes");
        assert_eq!(minutes_phrase(2880), "2 days");
        assert_eq!(DndLength::Minutes(120).phrase(), "for 2 hours");
        assert_eq!(
            describe(&DndStatus::default(), NOW),
            "Do Not Disturb is off. Notifications pop up as usual."
        );
        let st = DndStatus {
            on: true,
            until: Some(NOW + 60),
            until_turned_off: false,
        };
        assert!(describe(&st, NOW).contains(&kconfig::format_clock(NOW + 60)));
    }
}
