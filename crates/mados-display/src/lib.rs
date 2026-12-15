//! MadOS display client: screens, resolution, refresh rate and scale.
//!
//! The compositor (KWin) owns the screens. It offers their state and takes
//! changes through KDE's output protocols (`kde_output_device_v2`,
//! `kde_output_management_v2`), the same protocols KDE's own display
//! settings (libkscreen) use. KWin applies a change at once and remembers it
//! for the next login. Nothing here needs privileges: every client of the
//! user's session may use these protocols.
//!
//! A display change can leave the screen unreadable or black, so callers
//! must offer to keep it and go back to the [`Snapshot`] that
//! [`change`] returns when the user does not confirm within
//! [`KEEP_SECONDS`].
//!
//! The API is synchronous (each call connects, does its work and
//! disconnects); callers run it off their UI thread.

mod plan;
mod protocol;
mod wl;

pub use plan::{describe, plan, scale_step, Change};
use serde::{Deserialize, Serialize};

/// How long a display change waits for the user to keep it.
pub const KEEP_SECONDS: u64 = 15;

/// Scales offered to the user, in percent.
pub const SCALES: [u32; 9] = [100, 125, 150, 175, 200, 225, 250, 275, 300];

/// Lowest and highest scale accepted, in percent (KWin's own range).
pub const MIN_SCALE: u32 = 50;
pub const MAX_SCALE: u32 = 300;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum DisplayError {
    #[error("not running in a graphical session")]
    NoSession,
    #[error("the desktop does not offer display settings to apps")]
    Unsupported,
    #[error("no screen is turned on")]
    NoScreen,
    #[error("that screen is no longer connected")]
    UnknownScreen,
    #[error("the screen does not support {0}")]
    NoSuchMode(String),
    #[error("the scale must be between {MIN_SCALE}% and {MAX_SCALE}%")]
    BadScale,
    #[error("the desktop refused the change: {0}")]
    Refused(String),
    #[error("the desktop did not answer in time")]
    Timeout,
    #[error("display error: {0}")]
    Other(String),
}

/// One video mode a screen supports.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Refresh rate in millihertz (60 Hz = 60000), as KWin reports it.
    pub refresh_mhz: u32,
    /// The mode the screen itself recommends (its native resolution).
    pub preferred: bool,
}

impl Mode {
    pub fn same_size(&self, other: &Mode) -> bool {
        (self.width, self.height) == (other.width, other.height)
    }

    /// "1920 × 1080".
    pub fn resolution(&self) -> String {
        format!("{} × {}", self.width, self.height)
    }

    /// Refresh rate rounded to whole hertz ("60 Hz").
    pub fn refresh(&self) -> String {
        format!("{} Hz", (self.refresh_mhz + 500) / 1000)
    }

    /// Refresh rates closer than half a hertz count as the same.
    pub fn same_refresh(&self, mhz: u32) -> bool {
        self.refresh_mhz.abs_diff(mhz) < 500
    }
}

/// A screen as the compositor sees it.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Screen {
    /// Connector name, e.g. `eDP-1`, `HDMI-A-1`, `Virtual-1`.
    pub name: String,
    /// Maker and model, e.g. "Dell U2720Q"; empty when the screen does not say.
    pub description: String,
    pub enabled: bool,
    /// Position of the top left corner in the desktop, in logical pixels.
    pub x: i32,
    pub y: i32,
    /// 1.0 = 100%.
    pub scale: f64,
    /// wl_output transform: 0 normal, 1 = 90°, 2 = 180°, 3 = 270°, 4–7 flipped.
    pub transform: i32,
    /// Order of importance: 1 is the main screen.
    pub priority: u32,
    /// Distinct modes, largest first; each resolution's rates fastest first.
    pub modes: Vec<Mode>,
    pub current: Option<Mode>,
}

impl Screen {
    /// A laptop's own panel.
    pub fn builtin(&self) -> bool {
        ["eDP", "LVDS", "DSI"].iter().any(|p| self.name.starts_with(p))
    }

    /// What to call the screen in a sentence.
    pub fn label(&self) -> String {
        if self.builtin() {
            "Built-in display".to_string()
        } else if self.description.is_empty() {
            self.name.clone()
        } else {
            self.description.clone()
        }
    }

    /// Sort key for "main screen first": KWin sends no priority (0) for
    /// some outputs, which then go last.
    pub fn rank(&self) -> u32 {
        if self.priority == 0 {
            u32::MAX
        } else {
            self.priority
        }
    }

    pub fn scale_percent(&self) -> u32 {
        (self.scale * 100.0).round() as u32
    }

    /// Distinct resolutions, largest first.
    pub fn resolutions(&self) -> Vec<Mode> {
        let mut out: Vec<Mode> = Vec::new();
        for m in &self.modes {
            if !out.iter().any(|o| o.same_size(m)) {
                out.push(*m);
            }
        }
        out
    }

    /// Refresh rates of the current resolution, fastest first.
    pub fn refresh_rates(&self) -> Vec<Mode> {
        let Some(cur) = self.current else {
            return Vec::new();
        };
        self.modes.iter().filter(|m| m.same_size(&cur)).copied().collect()
    }

    /// Size on the desktop in logical pixels (after scale and rotation).
    pub fn logical_size(&self) -> (i32, i32) {
        self.current
            .map(|m| plan::logical_size(m, self.scale, self.transform))
            .unwrap_or((0, 0))
    }
}

/// What one screen should be set to.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Setting {
    pub name: String,
    pub mode: Mode,
    pub scale: f64,
    pub x: i32,
    pub y: i32,
}

/// The settings of every screen that is turned on: what a change goes back to.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Snapshot {
    pub screens: Vec<Setting>,
}

impl Snapshot {
    pub fn of(screens: &[Screen]) -> Snapshot {
        Snapshot {
            screens: screens
                .iter()
                .filter(|s| s.enabled)
                .filter_map(|s| {
                    Some(Setting {
                        name: s.name.clone(),
                        mode: s.current?,
                        scale: s.scale,
                        x: s.x,
                        y: s.y,
                    })
                })
                .collect(),
        }
    }
}

/// The screens, main screen first.
pub fn screens() -> Result<Vec<Screen>, DisplayError> {
    let mut s = wl::Session::connect()?;
    Ok(s.screens())
}

/// Sets the screens to `settings` (screens not listed are left alone).
pub fn apply(settings: &[Setting]) -> Result<(), DisplayError> {
    let mut s = wl::Session::connect()?;
    s.apply(settings)
}

/// Makes one change to `screen` (None = the main screen). Returns the
/// settings from before, for going back.
pub fn change(screen: Option<&str>, change: &Change) -> Result<Snapshot, DisplayError> {
    let mut s = wl::Session::connect()?;
    let screens = s.screens();
    let before = Snapshot::of(&screens);
    let settings = plan(&screens, screen, change)?;
    s.apply(&settings)?;
    Ok(before)
}

/// Goes back to `snapshot`.
pub fn restore(snapshot: &Snapshot) -> Result<(), DisplayError> {
    apply(&snapshot.screens)
}
