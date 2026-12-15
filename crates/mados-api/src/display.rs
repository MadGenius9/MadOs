//! Displays: the built-in backlight.
//!
//! Brightness changes go through systemd-logind's `Session.SetBrightness`,
//! which lets the user of the active session adjust the backlight without
//! privileges. Screens, resolution and scale belong to the compositor (KWin)
//! and live in the `mados-display` crate.
//!
//! Filesystem reads take a `root` so tests can use a fixture tree.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use zbus::zvariant::OwnedObjectPath;
use zbus::Connection;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Backlight {
    /// sysfs device name, e.g. `intel_backlight`.
    pub name: String,
    pub max: u32,
    pub current: u32,
}

impl Backlight {
    pub fn percent(&self) -> u8 {
        if self.max == 0 {
            return 0;
        }
        ((u64::from(self.current) * 100 + u64::from(self.max) / 2) / u64::from(self.max)).min(100) as u8
    }

    /// Raw value for a percentage. Never 0 for percent > 0, so a low setting
    /// cannot turn the panel fully dark.
    pub fn raw_for(&self, percent: u8) -> u32 {
        let raw = (u64::from(percent.min(100)) * u64::from(self.max) / 100) as u32;
        if percent > 0 {
            raw.max(1)
        } else {
            0
        }
    }
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// The first backlight device with a usable range, if any.
pub fn backlight(root: &Path) -> Option<Backlight> {
    let dir = root.join("sys/class/backlight");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.into_iter().find_map(|name| {
        let max: u32 = read_trim(&dir.join(&name).join("max_brightness"))?.parse().ok()?;
        let current: u32 = read_trim(&dir.join(&name).join("brightness"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        (max > 0).then_some(Backlight { name, max, current })
    })
}

/// Sets the backlight to `percent` via logind on the caller's graphical
/// session. Returns `Ok(false)` when there is no backlight.
pub async fn set_brightness(conn: &Connection, root: &Path, percent: u8) -> zbus::Result<bool> {
    let Some(bl) = backlight(root) else {
        return Ok(false);
    };
    let user = zbus::Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/user/self",
        "org.freedesktop.login1.User",
    )
    .await?;
    let (_id, session): (String, OwnedObjectPath) = user.get_property("Display").await?;
    let session = zbus::Proxy::new(
        conn,
        "org.freedesktop.login1",
        session,
        "org.freedesktop.login1.Session",
    )
    .await?;
    session
        .call_method("SetBrightness", &("backlight", bl.name.as_str(), bl.raw_for(percent)))
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(root: &Path, rel: &str, s: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn backlight_and_percent() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(backlight(d.path()), None);
        w(d.path(), "sys/class/backlight/acpi_video0/max_brightness", "0\n");
        assert_eq!(backlight(d.path()), None, "zero range is unusable");
        w(
            d.path(),
            "sys/class/backlight/intel_backlight/max_brightness",
            "96000\n",
        );
        w(d.path(), "sys/class/backlight/intel_backlight/brightness", "48000\n");
        let bl = backlight(d.path()).unwrap();
        assert_eq!(
            (bl.name.as_str(), bl.max, bl.current, bl.percent()),
            ("intel_backlight", 96000, 48000, 50)
        );
        assert_eq!(bl.raw_for(100), 96000);
        assert_eq!(bl.raw_for(0), 0);
        assert_eq!(bl.raw_for(250), 96000);
        let tiny = Backlight {
            name: "x".into(),
            max: 7,
            current: 0,
        };
        assert_eq!(tiny.raw_for(1), 1, "1% must not be fully dark");
    }
}
