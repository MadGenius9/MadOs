//! Turning a requested change into settings for every screen. Pure, so it
//! is tested without a compositor.

use crate::{DisplayError, Mode, Screen, Setting, Snapshot, MAX_SCALE, MIN_SCALE, SCALES};
use serde::{Deserialize, Serialize};

/// One change to one screen.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "change", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// A resolution the screen supports, at the closest refresh rate to the
    /// current one.
    Resolution { width: u32, height: u32 },
    /// The screen's own recommended (native) resolution.
    NativeResolution,
    /// A refresh rate of the current resolution, in millihertz.
    Refresh { refresh_mhz: u32 },
    /// Scale in percent: how big text and everything else is.
    Scale { percent: u32 },
}

/// Size on the desktop of `mode` at `scale`, turned by `transform`.
pub(crate) fn logical_size(mode: Mode, scale: f64, transform: i32) -> (i32, i32) {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let w = (f64::from(mode.width) / scale).round() as i32;
    let h = (f64::from(mode.height) / scale).round() as i32;
    // Odd transforms turn the screen by 90° or 270°.
    if transform % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

/// The screen a change is for: the named one, or the main screen.
fn target<'a>(screens: &'a [Screen], name: Option<&str>) -> Result<&'a Screen, DisplayError> {
    match name {
        Some(n) => screens
            .iter()
            .find(|s| s.name == n && s.enabled)
            .ok_or(DisplayError::UnknownScreen),
        None => screens
            .iter()
            .filter(|s| s.enabled && s.current.is_some())
            .min_by_key(|s| s.rank())
            .ok_or(DisplayError::NoScreen),
    }
}

/// Picks the mode of `size` with the closest refresh rate to `rate`,
/// preferring the screen's recommended mode, then the fastest.
fn closest(modes: &[Mode], size: &Mode, rate: u32) -> Option<Mode> {
    let same: Vec<&Mode> = modes.iter().filter(|m| m.same_size(size)).collect();
    same.iter()
        .find(|m| m.same_refresh(rate))
        .or_else(|| same.iter().find(|m| m.preferred))
        .or_else(|| same.iter().max_by_key(|m| m.refresh_mhz))
        .map(|m| **m)
}

/// Settings for every screen that is on after making `change` to `name`
/// (None = the main screen). Screens to the right of or below the changed
/// one move with its new size, so the screens stay side by side.
pub fn plan(screens: &[Screen], name: Option<&str>, change: &Change) -> Result<Vec<Setting>, DisplayError> {
    let screen = target(screens, name)?;
    let cur = screen.current.ok_or(DisplayError::NoScreen)?;
    let (mode, scale) = match *change {
        Change::Resolution { width, height } => {
            let size = Mode {
                width,
                height,
                ..Mode::default()
            };
            let m = closest(&screen.modes, &size, cur.refresh_mhz)
                .ok_or_else(|| DisplayError::NoSuchMode(format!("{width} × {height}")))?;
            (m, screen.scale)
        }
        Change::NativeResolution => {
            let native = screen
                .modes
                .iter()
                .find(|m| m.preferred)
                .or_else(|| screen.modes.first())
                .copied()
                .ok_or_else(|| DisplayError::NoSuchMode("its native resolution".into()))?;
            (
                closest(&screen.modes, &native, cur.refresh_mhz).unwrap_or(native),
                screen.scale,
            )
        }
        Change::Refresh { refresh_mhz } => {
            let m = screen
                .modes
                .iter()
                .find(|m| m.same_size(&cur) && m.same_refresh(refresh_mhz))
                .copied()
                .ok_or_else(|| {
                    DisplayError::NoSuchMode(format!("{} Hz at {}", (refresh_mhz + 500) / 1000, cur.resolution()))
                })?;
            (m, screen.scale)
        }
        Change::Scale { percent } => {
            if !(MIN_SCALE..=MAX_SCALE).contains(&percent) {
                return Err(DisplayError::BadScale);
            }
            (cur, f64::from(percent) / 100.0)
        }
    };

    let (w0, h0) = logical_size(cur, screen.scale, screen.transform);
    let (w1, h1) = logical_size(mode, scale, screen.transform);
    let (dx, dy) = (w1 - w0, h1 - h0);
    let mut out = Snapshot::of(screens).screens;
    for s in &mut out {
        if s.name == screen.name {
            s.mode = mode;
            s.scale = scale;
            continue;
        }
        if s.x >= screen.x + w0 {
            s.x += dx;
        }
        if s.y >= screen.y + h0 {
            s.y += dy;
        }
    }
    Ok(out)
}

/// The next scale up (`bigger`) or down from `percent` in [`SCALES`], or
/// None at the end of the list.
pub fn scale_step(percent: u32, bigger: bool) -> Option<u32> {
    if bigger {
        SCALES.iter().copied().find(|&s| s > percent)
    } else {
        SCALES.iter().rev().copied().find(|&s| s < percent)
    }
}

/// One sentence per screen that is on: "Built-in display: 1920 × 1080 at
/// 60 Hz, scale 125%."
pub fn describe(screens: &[Screen]) -> String {
    let on: Vec<String> = screens
        .iter()
        .filter(|s| s.enabled)
        .filter_map(|s| {
            let m = s.current?;
            let native = s
                .modes
                .iter()
                .find(|n| n.preferred)
                .filter(|n| !n.same_size(&m))
                .map(|n| format!(" (its best resolution is {})", n.resolution()))
                .unwrap_or_default();
            Some(format!(
                "{}: {} at {}, scale {}%{native}.",
                s.label(),
                m.resolution(),
                m.refresh(),
                s.scale_percent()
            ))
        })
        .collect();
    if on.is_empty() {
        "No screen is turned on.".to_string()
    } else {
        on.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, hz: u32, preferred: bool) -> Mode {
        Mode {
            width,
            height,
            refresh_mhz: hz * 1000,
            preferred,
        }
    }

    fn laptop() -> Screen {
        Screen {
            name: "eDP-1".into(),
            description: "BOE 0x0BCA".into(),
            enabled: true,
            scale: 1.5,
            priority: 1,
            modes: vec![
                mode(2880, 1800, 120, true),
                mode(2880, 1800, 60, false),
                mode(1920, 1200, 60, false),
                mode(1280, 800, 60, false),
            ],
            current: Some(mode(2880, 1800, 120, true)),
            ..Screen::default()
        }
    }

    fn monitor() -> Screen {
        Screen {
            name: "HDMI-A-1".into(),
            description: "Dell U2720Q".into(),
            enabled: true,
            x: 1920,
            scale: 1.0,
            priority: 2,
            modes: vec![mode(3840, 2160, 60, true), mode(1920, 1080, 60, false)],
            current: Some(mode(1920, 1080, 60, false)),
            ..Screen::default()
        }
    }

    #[test]
    fn resolution_keeps_refresh_and_moves_neighbours() {
        let screens = [laptop(), monitor()];
        // Laptop is 2880/1.5 = 1920 wide; 1920x1200 at 1.5 is 1280 wide.
        let s = plan(
            &screens,
            None,
            &Change::Resolution {
                width: 1920,
                height: 1200,
            },
        )
        .unwrap();
        assert_eq!(s[0].name, "eDP-1");
        assert_eq!(s[0].mode, mode(1920, 1200, 60, false), "no 120 Hz there: the only rate");
        assert_eq!(s[1].x, 1280, "monitor moves left with the narrower laptop");
        assert_eq!(s[1].mode, mode(1920, 1080, 60, false));

        let s = plan(
            &screens,
            None,
            &Change::Resolution {
                width: 2880,
                height: 1800,
            },
        )
        .unwrap();
        assert_eq!(s[0].mode.refresh_mhz, 120_000, "keeps 120 Hz where it exists");
        assert_eq!(
            plan(
                &screens,
                None,
                &Change::Resolution {
                    width: 800,
                    height: 600
                }
            ),
            Err(DisplayError::NoSuchMode("800 × 600".into()))
        );
    }

    #[test]
    fn scale_moves_neighbours_and_is_checked() {
        let screens = [laptop(), monitor()];
        let s = plan(&screens, Some("eDP-1"), &Change::Scale { percent: 200 }).unwrap();
        assert_eq!(s[0].scale, 2.0);
        assert_eq!(s[1].x, 1440, "2880/2 = 1440 wide");
        // Scaling the monitor (on the right) moves nothing.
        let s = plan(&screens, Some("HDMI-A-1"), &Change::Scale { percent: 125 }).unwrap();
        assert_eq!((s[0].x, s[1].x, s[1].scale), (0, 1920, 1.25));
        assert_eq!(
            plan(&screens, None, &Change::Scale { percent: 20 }),
            Err(DisplayError::BadScale)
        );
        assert_eq!(
            plan(&screens, None, &Change::Scale { percent: 400 }),
            Err(DisplayError::BadScale)
        );
    }

    #[test]
    fn native_refresh_and_targets() {
        let screens = [monitor(), laptop()];
        let s = plan(&screens, Some("HDMI-A-1"), &Change::NativeResolution).unwrap();
        assert_eq!(s[0].mode, mode(3840, 2160, 60, true));
        let s = plan(&screens, None, &Change::Refresh { refresh_mhz: 59_950 }).unwrap();
        let laptop_setting = s.iter().find(|x| x.name == "eDP-1").unwrap();
        assert_eq!(
            laptop_setting.mode,
            mode(2880, 1800, 60, false),
            "main screen is priority 1"
        );
        assert_eq!(
            plan(&screens, None, &Change::Refresh { refresh_mhz: 144_000 }),
            Err(DisplayError::NoSuchMode("144 Hz at 2880 × 1800".into()))
        );
        assert_eq!(
            plan(&screens, Some("DP-9"), &Change::NativeResolution),
            Err(DisplayError::UnknownScreen)
        );
        assert_eq!(plan(&[], None, &Change::NativeResolution), Err(DisplayError::NoScreen));
    }

    #[test]
    fn rotated_screens_swap_sides() {
        let mut m = monitor();
        m.transform = 1;
        assert_eq!(m.logical_size(), (1080, 1920));
    }

    #[test]
    fn steps_and_descriptions() {
        assert_eq!(scale_step(100, true), Some(125));
        assert_eq!(scale_step(110, true), Some(125));
        assert_eq!(scale_step(150, false), Some(125));
        assert_eq!(scale_step(100, false), None);
        assert_eq!(scale_step(300, true), None);
        assert_eq!(
            describe(&[laptop(), monitor()]),
            "Built-in display: 2880 × 1800 at 120 Hz, scale 150%. \
             Dell U2720Q: 1920 × 1080 at 60 Hz, scale 100% (its best resolution is 3840 × 2160)."
        );
        assert_eq!(describe(&[]), "No screen is turned on.");
        let l = laptop();
        assert_eq!(l.resolutions().len(), 3);
        assert_eq!(l.refresh_rates().len(), 2);
    }

    #[test]
    fn change_wire_format() {
        let c: Change = serde_json::from_str(r#"{"change":"scale","percent":150}"#).unwrap();
        assert_eq!(c, Change::Scale { percent: 150 });
        assert!(serde_json::from_str::<Change>(r#"{"change":"scale","percent":150,"x":1}"#).is_err());
    }
}
