//! Structured intents: the ONLY things the assistant can ever do.
//!
//! Any language provider (rule-based today; local or cloud models later)
//! must produce one of these values. Provider output is deserialized
//! strictly into [`Intent`]; anything else is rejected. There is no
//! "run this command" intent that executes — [`Intent::RunCommand`] exists
//! only so such requests can be recognised and refused explicitly.

pub use mados_api::cleanup::Item as CleanupItem;
pub use mados_api::night_light::NightLightMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "intent", rename_all = "snake_case", deny_unknown_fields)]
pub enum Intent {
    SystemInfo,
    BatteryStatus,
    DiagnosePerformance,
    /// "What's wrong with my computer?": the health check, with fixes offered.
    HealthCheck,
    NetworkStatus,
    BluetoothStatus,
    PowerOff,
    Reboot,
    SetWifi {
        enabled: bool,
    },
    SetBluetooth {
        enabled: bool,
    },
    SetBrightness {
        percent: u8,
    },
    SetVolume {
        percent: u8,
    },
    SetMuted {
        muted: bool,
    },
    /// Whether Do Not Disturb is on, and until when.
    DoNotDisturbStatus,
    /// Do Not Disturb on for `minutes` (0 = until turned off), or off
    /// (`minutes` is then 0).
    SetDoNotDisturb {
        enabled: bool,
        minutes: u32,
    },
    NightLightStatus,
    SetNightLight {
        mode: NightLightMode,
    },
    /// Resolution, refresh rate and scale of the screens.
    DisplayStatus,
    /// Scale of the main screen in percent: how big text and everything else
    /// is. Every display change is kept only if the user keeps it.
    SetDisplayScale {
        percent: u32,
    },
    /// Everything on the main screen one step bigger or smaller.
    ChangeDisplayScale {
        bigger: bool,
    },
    /// Resolution of the main screen; 0 × 0 = its recommended (native)
    /// resolution.
    SetResolution {
        width: u32,
        height: u32,
    },
    CheckUpdates,
    InstallUpdate,
    /// "How much space can I free?": what a cleanup would delete, with the
    /// cleanup offered.
    CleanupStatus,
    /// Free up space by cleaning these items (trash, caches, old logs,
    /// unused runtimes). Asks first, with the amounts; system items are
    /// authorized again by mados-daemon (polkit, administrator).
    FreeUpSpace {
        items: Vec<CleanupItem>,
    },
    /// Start a failed service again (a health check fix). Only units that
    /// are failed when it runs are restarted; `user` = the user's own
    /// service manager.
    RestartService {
        unit: String,
        user: bool,
    },
    /// Connect an already paired Bluetooth device.
    ConnectDevice {
        name: String,
    },
    DisconnectDevice {
        name: String,
    },
    /// Show a page of the Settings app. The page is a closed set too.
    OpenSettings {
        page: SettingsPage,
    },
    /// Look for files by name, type and date; the answer offers to open them.
    FindFile {
        query: String,
    },
    /// Start an installed app, or show one of the user's standard folders.
    OpenApp {
        name: String,
    },
    /// Look `name` up in the app store and offer to install it.
    InstallApp {
        name: String,
    },
    /// Open a file or folder that [`Intent::FindFile`] found. Never a program.
    OpenFile {
        path: String,
    },
    /// Show a found file selected in its folder.
    ShowInFolder {
        path: String,
    },
    /// Install this Flathub app, found by [`Intent::InstallApp`].
    InstallStoreApp {
        id: String,
        name: String,
    },
    /// Open a web page in the browser (ADR-014). `url` is an absolute
    /// http(s) address (`mados_core::web::is_web_url`).
    OpenWebsite {
        url: String,
    },
    /// Search the web for `query` in the browser.
    SearchWeb {
        query: String,
    },
    /// A request to run arbitrary commands. Always denied.
    RunCommand {
        command: String,
    },
}

/// Settings pages the assistant may open. The serialized names are the
/// page names `mados-settings --page=` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsPage {
    About,
    Health,
    Network,
    Bluetooth,
    Display,
    Sound,
    Notifications,
    Power,
    Storage,
    Users,
    Apps,
    Updates,
    Assistant,
    Privacy,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 14] = [
        Self::About,
        Self::Health,
        Self::Network,
        Self::Bluetooth,
        Self::Display,
        Self::Sound,
        Self::Notifications,
        Self::Power,
        Self::Storage,
        Self::Users,
        Self::Apps,
        Self::Updates,
        Self::Assistant,
        Self::Privacy,
    ];

    /// Page name in mados-settings (its `gtk::Stack` child name).
    pub fn id(self) -> &'static str {
        match self {
            Self::About => "about",
            Self::Health => "health",
            Self::Network => "network",
            Self::Bluetooth => "bluetooth",
            Self::Display => "display",
            Self::Sound => "sound",
            Self::Notifications => "notifications",
            Self::Power => "power",
            Self::Storage => "storage",
            Self::Users => "users",
            Self::Apps => "apps",
            Self::Updates => "updates",
            Self::Assistant => "assistant",
            Self::Privacy => "privacy",
        }
    }

    /// Title as shown in the Settings sidebar.
    pub fn title(self) -> &'static str {
        match self {
            Self::About => "About",
            Self::Health => "Health check",
            Self::Network => "Network & Wi-Fi",
            Self::Bluetooth => "Bluetooth",
            Self::Display => "Display",
            Self::Sound => "Sound",
            Self::Notifications => "Notifications",
            Self::Power => "Power",
            Self::Storage => "Storage",
            Self::Users => "Users",
            Self::Apps => "Applications",
            Self::Updates => "Updates",
            Self::Assistant => "Assistant",
            Self::Privacy => "Privacy",
        }
    }
}

impl Intent {
    /// Parses strict JSON produced by a model provider.
    pub fn from_provider_json(json: &str) -> Result<Self, String> {
        let raw: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let intent: Intent = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
        // serde's deny_unknown_fields is not enforced for unit variants of
        // internally tagged enums, so require the input to have exactly the
        // keys of the canonical encoding.
        let canonical = serde_json::to_value(&intent).map_err(|e| e.to_string())?;
        let keys = |v: &serde_json::Value| {
            let mut k: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
            k.sort();
            k
        };
        if keys(&raw) != keys(&canonical) {
            return Err("unexpected fields in intent".into());
        }
        if intent.only_offered() {
            return Err("this action is only offered by the assistant itself".into());
        }
        intent.validate()?;
        Ok(intent)
    }

    /// Actions with a file path or app id that the assistant looked up. They
    /// come only from its own answers, never from text or a model.
    pub fn only_offered(&self) -> bool {
        matches!(
            self,
            Intent::OpenFile { .. } | Intent::ShowInFolder { .. } | Intent::InstallStoreApp { .. }
        )
    }

    /// Value-level validation (serde only checks shape).
    pub fn validate(&self) -> Result<(), String> {
        let check = |s: &str, what: &str| {
            if s.trim().is_empty() || s.len() > 256 || s.chars().any(char::is_control) {
                Err(format!("invalid {what}"))
            } else {
                Ok(())
            }
        };
        match self {
            Intent::SetBrightness { percent } if *percent > 100 => Err("brightness must be 0-100".into()),
            Intent::SetVolume { percent } if *percent > 100 => Err("volume must be 0-100".into()),
            Intent::SetDoNotDisturb {
                enabled: false,
                minutes,
            } if *minutes != 0 => Err("turning Do Not Disturb off takes no duration".into()),
            Intent::SetDoNotDisturb { minutes, .. } if *minutes > mados_api::dnd::MAX_MINUTES => {
                Err("Do Not Disturb can be timed for at most a week".into())
            }
            Intent::ConnectDevice { name }
            | Intent::DisconnectDevice { name }
            | Intent::OpenApp { name }
            | Intent::InstallApp { name } => check(name, "name"),
            Intent::FindFile { query } | Intent::SearchWeb { query } => check(query, "query"),
            Intent::OpenFile { path } | Intent::ShowInFolder { path } if !path.starts_with('/') => {
                Err("invalid file".into())
            }
            Intent::InstallStoreApp { id, .. } if !crate::appstore::valid_app_id(id) => Err("invalid app".into()),
            Intent::OpenWebsite { url } => {
                if url.len() <= 2048 && mados_core::web::is_web_url(url) {
                    Ok(())
                } else {
                    Err("invalid web address".into())
                }
            }
            Intent::FreeUpSpace { items } if items.is_empty() => Err("nothing to clean".into()),
            Intent::SetDisplayScale { percent }
                if !(mados_display::MIN_SCALE..=mados_display::MAX_SCALE).contains(percent) =>
            {
                Err(format!(
                    "scale must be {}-{}%",
                    mados_display::MIN_SCALE,
                    mados_display::MAX_SCALE
                ))
            }
            Intent::SetResolution { width: 0, height: 0 } => Ok(()),
            Intent::SetResolution { width, height }
                if !(320..=16384).contains(width) || !(200..=16384).contains(height) =>
            {
                Err("invalid resolution".into())
            }
            Intent::RestartService { unit, .. } => {
                if unit.ends_with(".service") && mados_api::health::valid_unit_name(unit) {
                    Ok(())
                } else {
                    Err("invalid service name".into())
                }
            }
            _ => Ok(()),
        }
    }
}
