//! Execution of approved intents through system APIs.
//!
//! Read-only answers come from `/proc` and `/sys` directly (unprivileged).
//! State changes go through the owning system service's D-Bus API, so the
//! service's own authorization (polkit) applies to the *user*:
//!   power      → org.mados.System1 (mados-daemon, polkit org.mados.system.power)
//!   Wi-Fi      → NetworkManager WirelessEnabled
//!   Bluetooth  → BlueZ Adapter1.Powered
//!   brightness → logind Session.SetBrightness (active session only)
//!   Bluetooth devices → BlueZ Device1.Connect / Disconnect (paired only)
//!   Settings pages → org.mados.Settings `show-page` action (session bus)
//!   health check → `mados_api::health` (read-only); restarting a failed
//!                service → systemd `RestartUnit` (its polkit for system units)
//!   Do Not Disturb → the user's Plasma notification setting
//!                (`mados_api::dnd`), applied live through KConfig's signal
//!   Night Light → the user's KWin setting (`mados_api::night_light`)
//!   screens → the compositor (KWin) through `mados_display`; a change
//!                returns how to go back, for the keep-or-undo step
//!   Free up space → `mados_api::cleanup`: the user's trash and caches here,
//!                as the user; old system logs, crash reports and unused
//!                runtimes through org.mados.System1.FreeUpSpace (polkit
//!                org.mados.system.cleanup, administrator)
//!   apps, files, installs → `launch`: fixed programs started by the user's
//!                service manager; showing a file in its folder →
//!                org.freedesktop.FileManager1; installs are authorized by
//!                Flatpak's own polkit rules (ADR-015)

use crate::appstore::{self, StoreApp};
use crate::files;
use crate::intent::{NightLightMode, SettingsPage};
use crate::launch;
use mados_api::bluetooth::{self, DeviceMatch};
use mados_api::cleanup::{self, Item};
use mados_api::health::{self, HealthReport};
use mados_api::night_light;
use mados_api::{dnd, kconfig};
use mados_core::apps::{self, AppEntry};
use mados_core::sysinfo::{self, format_bytes, SessionEnv};
use mados_core::{log_info, log_warn};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use zbus::Connection;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type OpResult = Result<String, String>;
/// Puts the screens back as they were before a display change.
pub type Undo = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// A display change the assistant may make to the main screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayRequest {
    Scale(u32),
    /// One step bigger (true) or smaller in `mados_display::SCALES`.
    Step(bool),
    /// 0 × 0 = the screen's recommended resolution.
    Resolution(u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Off,
    Reboot,
}

pub trait SystemOps: Send + Sync {
    fn system_info(&self) -> BoxFuture<'_, OpResult>;
    fn battery(&self) -> BoxFuture<'_, OpResult>;
    fn diagnose(&self) -> BoxFuture<'_, OpResult>;
    fn health(&self) -> BoxFuture<'_, Result<HealthReport, String>>;
    fn restart_service<'a>(&'a self, unit: &'a str, user: bool) -> BoxFuture<'a, OpResult>;
    fn network_status(&self) -> BoxFuture<'_, OpResult>;
    fn bluetooth_status(&self) -> BoxFuture<'_, OpResult>;
    fn connect_device<'a>(&'a self, name: &'a str) -> BoxFuture<'a, OpResult>;
    fn disconnect_device<'a>(&'a self, name: &'a str) -> BoxFuture<'a, OpResult>;
    fn open_settings(&self, page: SettingsPage) -> BoxFuture<'_, OpResult>;
    /// Shows a web address or a search in the browser (ADR-014).
    fn open_web(&self, target: WebTarget) -> BoxFuture<'_, OpResult>;
    fn power(&self, action: Power) -> BoxFuture<'_, OpResult>;
    fn set_wifi(&self, enabled: bool) -> BoxFuture<'_, OpResult>;
    fn set_bluetooth(&self, enabled: bool) -> BoxFuture<'_, OpResult>;
    fn set_brightness(&self, percent: u8) -> BoxFuture<'_, OpResult>;
    fn set_volume(&self, percent: u8) -> BoxFuture<'_, OpResult>;
    fn set_muted(&self, muted: bool) -> BoxFuture<'_, OpResult>;
    fn check_updates(&self) -> BoxFuture<'_, OpResult>;
    fn install_update(&self) -> BoxFuture<'_, OpResult>;
    fn dnd_status(&self) -> BoxFuture<'_, OpResult>;
    /// `minutes` 0 = until turned off.
    fn set_dnd(&self, enabled: bool, minutes: u32) -> BoxFuture<'_, OpResult>;
    fn night_light_status(&self) -> BoxFuture<'_, OpResult>;
    fn set_night_light(&self, mode: NightLightMode) -> BoxFuture<'_, OpResult>;
    /// What a cleanup would free (read-only).
    fn cleanup_report(&self) -> BoxFuture<'_, Result<cleanup::Report, String>>;
    fn free_up_space(&self, items: Vec<Item>) -> BoxFuture<'_, OpResult>;
    /// The installed apps `name` may mean.
    fn find_apps(&self, name: &str) -> BoxFuture<'_, Vec<AppEntry>>;
    fn launch_app(&self, app: AppEntry) -> BoxFuture<'_, OpResult>;
    /// The user's standard folder called `name` ("downloads").
    fn user_folder(&self, name: &str) -> BoxFuture<'_, Option<PathBuf>>;
    /// The files `query` describes, and the answer listing them.
    fn find_files(&self, query: &str) -> BoxFuture<'_, Result<(String, files::Results), String>>;
    fn open_file(&self, path: &str) -> BoxFuture<'_, OpResult>;
    fn show_in_folder(&self, path: &str) -> BoxFuture<'_, OpResult>;
    /// What the app store has for `name`, best match first.
    fn search_store(&self, name: &str) -> BoxFuture<'_, Result<Vec<StoreApp>, String>>;
    /// Starts installing a store app; a notification says when it is done.
    fn install_app(&self, app: StoreApp) -> BoxFuture<'_, OpResult>;
    fn display_status(&self) -> BoxFuture<'_, OpResult>;
    /// Makes the change; returns what the screen is now and how to go back.
    fn change_display(&self, request: DisplayRequest) -> BoxFuture<'_, Result<(String, Undo), String>>;
}

/// Live implementation against the running system.
pub struct LiveOps {
    pub root: PathBuf,
    pub system_bus: Option<Connection>,
    pub session_env: SessionEnv,
    pub session_bus: Option<Connection>,
    /// The user's home folder, where files are looked for.
    pub home: Option<PathBuf>,
}

/// The Settings app's bus name and object path (GApplication).
pub const SETTINGS_BUS_NAME: &str = "org.mados.Settings";
use mados_core::names::{BROWSER_APP_ID, BROWSER_OBJECT_PATH};

/// What to show in the browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebTarget {
    Url(String),
    Search(String),
}
pub const SETTINGS_PATH: &str = "/org/mados/Settings";

impl LiveOps {
    pub async fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
            system_bus: Connection::system().await.ok(),
            session_env: SessionEnv::from_process_env(),
            session_bus: Connection::session().await.ok(),
            home: apps::home_dir().filter(|h| h.is_absolute()),
        }
    }

    /// Looks up the paired device `name` refers to; the error is the reply.
    async fn paired_device(&self, name: &str) -> Result<bluetooth::BtDevice, String> {
        let status = bluetooth::status(self.bus()?).await.map_err(|e| bluez_error(&e))?;
        if status.adapter.is_none() {
            return Err("No Bluetooth adapter found.".into());
        }
        match bluetooth::find_device(&status, name) {
            DeviceMatch::Found(d) => Ok(d.clone()),
            DeviceMatch::Ambiguous(names) => Err(format!(
                "Several paired devices match \"{name}\": {}. Which one?",
                names.join(", ")
            )),
            DeviceMatch::NotFound => Err(format!(
                "No paired Bluetooth device matches \"{name}\". Pair it first in Settings → Bluetooth."
            )),
        }
    }

    /// Path of a KDE settings file of the user (`~/.config/<name>`).
    fn user_config(name: &str) -> Result<PathBuf, String> {
        kconfig::user_config(name).ok_or_else(|| "Can't find your settings folder (HOME is not set).".to_string())
    }

    fn session(&self) -> Result<&Connection, String> {
        self.session_bus
            .as_ref()
            .ok_or_else(|| "session bus unavailable".to_string())
    }

    fn home(&self) -> Result<PathBuf, String> {
        self.home
            .clone()
            .ok_or_else(|| "Can't find your home folder (HOME is not set).".to_string())
    }

    /// Asks the file manager to show `path`: a folder opened, or an item
    /// selected in its folder.
    async fn file_manager(&self, method: &str, path: &Path) -> Result<(), String> {
        self.session()?
            .call_method(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                Some("org.freedesktop.FileManager1"),
                method,
                &(vec![files::file_uri(path)], ""),
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("Could not open the file manager: {e}"))
    }

    fn bus(&self) -> Result<&Connection, String> {
        self.system_bus
            .as_ref()
            .ok_or_else(|| "system bus unavailable".to_string())
    }
}

fn on_off(b: bool) -> &'static str {
    if b {
        "on"
    } else {
        "off"
    }
}

impl SystemOps for LiveOps {
    fn system_info(&self) -> BoxFuture<'_, OpResult> {
        let env = self.session_env.clone();
        Box::pin(async move {
            let info = blocking::unblock(move || sysinfo::collect(&env)).await;
            Ok(summarize_info(&info))
        })
    }

    fn battery(&self) -> BoxFuture<'_, OpResult> {
        let root = self.root.clone();
        Box::pin(async move { blocking::unblock(move || battery_report(&root)).await })
    }

    fn diagnose(&self) -> BoxFuture<'_, OpResult> {
        let root = self.root.clone();
        Box::pin(async move { blocking::unblock(move || performance_report(&root)).await })
    }

    fn health(&self) -> BoxFuture<'_, Result<HealthReport, String>> {
        Box::pin(
            async move { Ok(health::check(self.system_bus.as_ref(), self.session_bus.as_ref(), &self.root).await) },
        )
    }

    fn restart_service<'a>(&'a self, unit: &'a str, user: bool) -> BoxFuture<'a, OpResult> {
        Box::pin(async move {
            let bus = if user {
                self.session_bus
                    .as_ref()
                    .ok_or_else(|| "session bus unavailable".to_string())?
            } else {
                self.bus()?
            };
            health::restart_failed_unit(bus, unit)
                .await
                .map(|()| format!("\"{unit}\" started again without errors."))
                .map_err(|e| format!("Could not start \"{unit}\" again. {e}"))
        })
    }

    fn network_status(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let st = mados_api::network::status(self.bus()?)
                .await
                .map_err(|e| format!("Cannot read the network status from NetworkManager: {e}"))?;
            Ok(summarize_network(&st))
        })
    }

    fn bluetooth_status(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let st = bluetooth::status(self.bus()?).await.map_err(|e| bluez_error(&e))?;
            Ok(summarize_bluetooth(&st))
        })
    }

    fn connect_device<'a>(&'a self, name: &'a str) -> BoxFuture<'a, OpResult> {
        Box::pin(async move {
            let dev = self.paired_device(name).await?;
            if dev.connected {
                return Ok(format!("{} is already connected.", dev.name));
            }
            bluetooth::connect(self.bus()?, &dev.path)
                .await
                .map_err(|e| format!("Could not connect {}. {}", dev.name, bluez_error(&e)))?;
            Ok(format!("Connected to {}.", dev.name))
        })
    }

    fn disconnect_device<'a>(&'a self, name: &'a str) -> BoxFuture<'a, OpResult> {
        Box::pin(async move {
            let dev = self.paired_device(name).await?;
            if !dev.connected {
                return Ok(format!("{} is not connected.", dev.name));
            }
            bluetooth::disconnect(self.bus()?, &dev.path)
                .await
                .map_err(|e| format!("Could not disconnect {}. {}", dev.name, bluez_error(&e)))?;
            Ok(format!("Disconnected {}. It stays paired.", dev.name))
        })
    }

    fn open_settings(&self, page: SettingsPage) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let bus = self
                .session_bus
                .as_ref()
                .ok_or_else(|| "session bus unavailable".to_string())?;
            // No program is started from here: the bus starts Settings when it
            // is not running (D-Bus activation), and the page name is one of
            // a closed set.
            let proxy = zbus::Proxy::new(bus, SETTINGS_BUS_NAME, SETTINGS_PATH, "org.freedesktop.Application")
                .await
                .map_err(|e| e.to_string())?;
            let platform: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
            proxy
                .call_method(
                    "ActivateAction",
                    &("show-page", vec![zbus::zvariant::Value::from(page.id())], platform),
                )
                .await
                .map_err(|e| format!("Could not open Settings: {e}"))?;
            Ok(format!("Opened Settings → {}.", page.title()))
        })
    }

    fn open_web(&self, target: WebTarget) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let bus = self
                .session_bus
                .as_ref()
                .ok_or_else(|| "session bus unavailable".to_string())?;
            // Like Settings: the bus starts the browser when it is not running
            // (D-Bus activation); only its two fixed actions are used.
            let proxy = zbus::Proxy::new(bus, BROWSER_APP_ID, BROWSER_OBJECT_PATH, "org.freedesktop.Application")
                .await
                .map_err(|e| e.to_string())?;
            let (action, arg, done) = match &target {
                WebTarget::Url(url) => (
                    "open-url",
                    url.clone(),
                    format!("Opened {} in the browser.", mados_core::web::display_host(url)),
                ),
                WebTarget::Search(q) => ("search", q.clone(), format!("Searching the web for \"{q}\".")),
            };
            let platform: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
            proxy
                .call_method(
                    "ActivateAction",
                    &(action, vec![zbus::zvariant::Value::from(arg)], platform),
                )
                .await
                .map_err(|e| format!("Could not open the browser: {e}"))?;
            Ok(done)
        })
    }

    fn power(&self, action: Power) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let proxy = mados_api::SystemProxy::new(self.bus()?)
                .await
                .map_err(|e| e.to_string())?;
            let r = match action {
                Power::Off => proxy.power_off().await,
                Power::Reboot => proxy.reboot().await,
            };
            match r {
                Ok(()) => Ok(match action {
                    Power::Off => "Shutting down.".into(),
                    Power::Reboot => "Restarting.".into(),
                }),
                Err(zbus::Error::MethodError(name, _, _)) if name.as_str().ends_with("NotAuthorized") => {
                    Err("Not authorized to change the power state.".into())
                }
                Err(e) => Err(format!("System service error: {e}")),
            }
        })
    }

    fn set_wifi(&self, enabled: bool) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            mados_api::network::set_wifi_enabled(self.bus()?, enabled)
                .await
                .map_err(|e| format!("NetworkManager refused: {e}"))?;
            Ok(format!("Wi-Fi turned {}.", on_off(enabled)))
        })
    }

    fn set_bluetooth(&self, enabled: bool) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            match mados_api::bluetooth::set_powered(self.bus()?, enabled).await {
                Ok(true) => Ok(format!("Bluetooth turned {}.", on_off(enabled))),
                Ok(false) => Err("No Bluetooth adapter found.".into()),
                Err(e) if is_service_unknown(&e) => Err("Bluetooth service is not running.".into()),
                Err(e) => Err(format!("BlueZ refused: {e}")),
            }
        })
    }

    fn set_brightness(&self, percent: u8) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            match mados_api::display::set_brightness(self.bus()?, &self.root, percent).await {
                Ok(true) => Ok(format!("Brightness set to {percent}%.")),
                Ok(false) => Err("No adjustable display backlight found (external monitor or VM).".into()),
                Err(e) => Err(format!("logind refused: {e}")),
            }
        })
    }

    fn set_volume(&self, percent: u8) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            blocking::unblock(move || mados_audio::set_volume(u32::from(percent)))
                .await
                .map_err(|e| e.to_string())?;
            Ok(format!("Volume set to {percent}%."))
        })
    }

    fn set_muted(&self, muted: bool) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            blocking::unblock(move || mados_audio::set_muted(muted))
                .await
                .map_err(|e| e.to_string())?;
            Ok(if muted { "Sound muted." } else { "Sound unmuted." }.into())
        })
    }

    fn check_updates(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let proxy = mados_api::SystemProxy::new(self.bus()?)
                .await
                .map_err(|e| e.to_string())?;
            let json = proxy.check_for_update().await.map_err(|e| describe_system_error(&e))?;
            let st: mados_api::UpdateStatus = serde_json::from_str(&json).map_err(|e| e.to_string())?;
            if !st.available {
                return Err(st
                    .message
                    .unwrap_or_else(|| "Updates are not available on this system.".into()));
            }
            Ok(match (&st.staged, &st.cached_update) {
                (Some(staged), _) => format!(
                    "An update ({}) is already installed and waits for a restart.",
                    staged.version.as_deref().unwrap_or("new version")
                ),
                (None, Some(upd)) => format!(
                    "An update is available: version {}. Say \"install updates\" to install it.",
                    upd.version.as_deref().unwrap_or("unknown")
                ),
                (None, None) => "You're up to date.".into(),
            })
        })
    }

    fn dnd_status(&self) -> BoxFuture<'_, OpResult> {
        self.dnd()
    }

    fn set_dnd(&self, enabled: bool, minutes: u32) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let rc = Self::user_config(dnd::CONFIG_FILE)?;
            let now = kconfig::now();
            let length = match minutes {
                0 => dnd::DndLength::UntilTurnedOff,
                m => dnd::DndLength::Minutes(m),
            };
            let until = enabled.then(|| length.end(now));
            blocking::unblock(move || dnd::set(&rc, until))
                .await
                .map_err(|e| format!("Could not save the notification setting: {e}"))?;
            // Without a session bus the setting applies at the next login.
            let live = match &self.session_bus {
                Some(bus) => dnd::apply(bus).await.is_ok(),
                None => false,
            };
            let mut msg = match until {
                None => "Do Not Disturb is off. Notifications pop up again.".to_string(),
                Some(_) if minutes == 0 => "Do Not Disturb is on until you turn it off.".to_string(),
                Some(t) => format!("Do Not Disturb is on until {}.", dnd::when(t, now)),
            };
            if !live {
                msg.push_str(" It takes effect at your next login.");
            }
            Ok(msg)
        })
    }

    fn night_light_status(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let rc = Self::user_config(night_light::CONFIG_FILE)?;
            let settings = blocking::unblock(move || night_light::settings(&rc)).await;
            let live = match &self.session_bus {
                Some(bus) => night_light::live(bus).await.ok().flatten(),
                None => None,
            };
            Ok(night_light::describe(&settings, live.as_ref(), kconfig::now()))
        })
    }

    fn set_night_light(&self, mode: NightLightMode) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let rc = Self::user_config(night_light::CONFIG_FILE)?;
            let path = rc.clone();
            blocking::unblock(move || night_light::set_mode(&path, mode))
                .await
                .map_err(|e| format!("Could not save the Night Light setting: {e}"))?;
            let live = match &self.session_bus {
                Some(bus) => night_light::apply(bus).await.is_ok(),
                None => false,
            };
            let mut msg = match mode {
                NightLightMode::Off => "Night Light is off.".to_string(),
                NightLightMode::AlwaysOn => "Night Light is on.".to_string(),
                NightLightMode::Schedule => "Night Light is on from sunset to sunrise.".to_string(),
            };
            if !live {
                msg.push_str(" It takes effect at your next login.");
            } else if mode != NightLightMode::Off {
                if let Some(bus) = &self.session_bus {
                    if let Ok(Some(l)) = night_light::live(bus).await {
                        if !l.available {
                            msg.push_str(" This display can't change its colours, so you won't see a difference (common in virtual machines).");
                        }
                    }
                }
            }
            Ok(msg)
        })
    }

    fn cleanup_report(&self) -> BoxFuture<'_, Result<cleanup::Report, String>> {
        Box::pin(async move {
            let dirs = Self::user_dirs()?;
            let user = blocking::unblock(move || cleanup::scan_user(&dirs, std::time::SystemTime::now())).await;
            let system = match &self.system_bus {
                Some(bus) => cleanup::system_report(bus).await,
                None => Err("the system bus is not available".into()),
            };
            Ok(cleanup::combine(user, system))
        })
    }

    fn free_up_space(&self, items: Vec<Item>) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let dirs = Self::user_dirs()?;
            let now = std::time::SystemTime::now();
            // The user's own files first, on a worker thread; then the system's.
            let user_items = items.clone();
            let mut out = blocking::unblock(move || cleanup::clean_user(&dirs, &user_items, now)).await;
            out.merge(cleanup::clean_system(self.system_bus.as_ref(), &items).await);
            let msg = out.message();
            if out.freed.is_empty() && !out.failed.is_empty() {
                Err(msg)
            } else {
                Ok(msg)
            }
        })
    }

    fn install_update(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            use futures_util::StreamExt;
            let proxy = mados_api::SystemProxy::new(self.bus()?)
                .await
                .map_err(|e| e.to_string())?;
            // Subscribe before starting so the completion cannot be missed.
            let mut finished = proxy.receive_update_job_finished().await.map_err(|e| e.to_string())?;
            proxy.start_update().await.map_err(|e| describe_system_error(&e))?;
            while let Some(sig) = finished.next().await {
                let args = sig.args().map_err(|e| e.to_string())?;
                if *args.operation() == "update" {
                    return if *args.success() {
                        Ok(args.message().to_string())
                    } else {
                        Err(args.message().to_string())
                    };
                }
            }
            Err("The system service stopped before the update finished.".into())
        })
    }

    fn find_apps(&self, name: &str) -> BoxFuture<'_, Vec<AppEntry>> {
        let (root, home, name) = (self.root.clone(), self.home.clone(), name.to_string());
        Box::pin(async move {
            blocking::unblock(move || {
                let installed = apps::installed(&root, home.as_deref());
                apps::find(&installed, &name).into_iter().cloned().collect()
            })
            .await
        })
    }

    fn launch_app(&self, app: AppEntry) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            launch::app(self.session()?, &app.id)
                .await
                .map_err(|e| format!("Could not open {}: {e}", app.name))?;
            Ok(format!("Opening {}.", app.name))
        })
    }

    fn user_folder(&self, name: &str) -> BoxFuture<'_, Option<PathBuf>> {
        let (home, name) = (self.home.clone(), name.to_string());
        Box::pin(async move { blocking::unblock(move || files::standard_folder(&home?, &name)).await })
    }

    fn find_files(&self, query: &str) -> BoxFuture<'_, Result<(String, files::Results), String>> {
        let query = query.to_string();
        Box::pin(async move {
            let home = self.home()?;
            blocking::unblock(move || {
                let now = kconfig::now();
                let r = files::search(&home, &query, now, &files::Limits::default())?;
                Ok((files::describe(&home, &r, now), r))
            })
            .await
        })
    }

    fn open_file(&self, path: &str) -> BoxFuture<'_, OpResult> {
        let path = PathBuf::from(path);
        Box::pin(async move {
            let (real, meta) = files::check(&self.home()?, &path)?;
            let name = files::shown_name(&real);
            if meta.is_dir() {
                self.file_manager("ShowFolders", &real).await?;
            } else if files::is_program(&real, &meta) {
                return Err(format!(
                    "\"{name}\" is a program or script. I don't run those; you can open it from its folder yourself."
                ));
            } else {
                launch::file(self.session()?, &files::file_uri(&real))
                    .await
                    .map_err(|e| format!("Could not open \"{name}\": {e}"))?;
            }
            Ok(format!("Opening \"{name}\"."))
        })
    }

    fn show_in_folder(&self, path: &str) -> BoxFuture<'_, OpResult> {
        let path = PathBuf::from(path);
        Box::pin(async move {
            let (real, _) = files::check(&self.home()?, &path)?;
            self.file_manager("ShowItems", &real).await?;
            Ok(format!("Showing \"{}\" in its folder.", files::shown_name(&real)))
        })
    }

    fn search_store(&self, name: &str) -> BoxFuture<'_, Result<Vec<StoreApp>, String>> {
        let name = name.to_string();
        Box::pin(async move {
            blocking::unblock(move || appstore::search(&name).map(|apps| appstore::best(&apps, &name))).await
        })
    }

    fn install_app(&self, app: StoreApp) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let bus = self.session()?.clone();
            let done = match launch::install(&bus, &app.id).await {
                Ok(done) => done,
                Err(launch::InstallError::AlreadyRunning) => {
                    return Ok(format!("{} is already being installed.", app.name))
                }
                Err(launch::InstallError::Refused(e)) => return Err(format!("Could not install {}: {e}", app.name)),
            };
            let name = app.name.clone();
            let task = async move {
                let (title, body) = if done.await {
                    log_info!("installed {}", app.id);
                    (
                        format!("{} is installed", app.name),
                        format!("Say \"open {}\" or find it in your apps.", app.name),
                    )
                } else {
                    log_warn!("installing {} failed; see its unit's log", app.id);
                    (
                        format!("{} could not be installed", app.name),
                        "Check the internet connection and free space, or try it in Discover.".to_string(),
                    )
                };
                if let Err(e) = launch::notify(&bus, &title, &body).await {
                    log_warn!("could not show a notification: {e}");
                }
            };
            // The answer comes now; the install goes on by itself.
            std::thread::spawn(move || zbus::block_on(task));
            Ok(format!(
                "Installing {name}. This can take a few minutes; a notification tells you when it's ready."
            ))
        })
    }

    fn display_status(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let screens = blocking::unblock(mados_display::screens)
                .await
                .map_err(|e| display_error(&e))?;
            Ok(mados_display::describe(&screens))
        })
    }

    fn change_display(&self, request: DisplayRequest) -> BoxFuture<'_, Result<(String, Undo), String>> {
        Box::pin(async move {
            blocking::unblock(move || {
                let screens = mados_display::screens().map_err(|e| display_error(&e))?;
                let change = display_change(&screens, request)?;
                let before = mados_display::change(None, &change).map_err(|e| display_error(&e))?;
                let now = mados_display::screens().map_err(|e| display_error(&e))?;
                let undo: Undo = Box::new(move || mados_display::restore(&before).map_err(|e| display_error(&e)));
                Ok((display_now(&now, &change), undo))
            })
            .await
        })
    }
}

impl LiveOps {
    fn user_dirs() -> Result<cleanup::UserDirs, String> {
        cleanup::UserDirs::from_env().ok_or_else(|| "Can't find your home folder (HOME is not set).".to_string())
    }

    fn dnd(&self) -> BoxFuture<'_, OpResult> {
        Box::pin(async move {
            let rc = Self::user_config(dnd::CONFIG_FILE)?;
            let st = blocking::unblock(move || dnd::status(&rc, kconfig::now())).await;
            let mut msg = dnd::describe(&st, kconfig::now());
            // An app (a presentation, a full-screen game) can ask for quiet too.
            if !st.on {
                if let Some(bus) = &self.session_bus {
                    if dnd::shell_quiet(bus).await == Some(true) {
                        msg = "Notifications are paused right now because an app asked for quiet (for example a presentation or a full-screen game).".into();
                    }
                }
            }
            Ok(msg)
        })
    }
}

/// The service is not on the bus. fdo proxies (ObjectManager, Properties)
/// report it as an fdo error, plain method calls as a method error.
fn is_service_unknown(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(fdo) => matches!(**fdo, zbus::fdo::Error::ServiceUnknown(_)),
        zbus::Error::MethodError(name, _, _) => name.as_str().ends_with("ServiceUnknown"),
        _ => false,
    }
}

/// Short user-facing text for BlueZ errors.
fn bluez_error(e: &zbus::Error) -> String {
    match e {
        e if is_service_unknown(e) => "The Bluetooth service is not running.".into(),
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.NotReady" => {
            "Bluetooth is off. Say \"turn Bluetooth on\" first.".into()
        }
        zbus::Error::MethodError(_, Some(msg), _) => msg.clone(),
        other => other.to_string(),
    }
}

pub fn summarize_network(st: &mados_api::network::NetworkStatus) -> String {
    let mut parts = Vec::new();
    if st.has_wifi_device() {
        parts.push(match (st.wifi_hardware_enabled, st.wifi_enabled) {
            (false, _) => "Wi-Fi is switched off by a hardware switch.".to_string(),
            (true, enabled) => format!("Wi-Fi is {}.", on_off(enabled)),
        });
    } else {
        parts.push("No Wi-Fi adapter found.".into());
    }
    let connected: Vec<String> = st
        .devices
        .iter()
        .filter(|d| d.connected)
        .map(|d| {
            let how = if d.kind == "wifi" { "Wi-Fi" } else { "a wired network" };
            match &d.connection {
                Some(c) => format!("{how} \"{c}\""),
                None => how.to_string(),
            }
        })
        .collect();
    if connected.is_empty() {
        parts.push("Not connected to any network.".into());
    } else {
        parts.push(format!("Connected to {}.", connected.join(" and ")));
        parts.push(match st.connectivity.as_str() {
            "full" => "Internet access works.".to_string(),
            "captive portal" => "The network wants a sign-in page before the internet works.".to_string(),
            "none" | "limited" => "There is no internet access.".to_string(),
            _ => "Internet access is unknown.".to_string(),
        });
    }
    parts.join(" ")
}

pub fn summarize_bluetooth(st: &bluetooth::BluetoothStatus) -> String {
    let Some(adapter) = &st.adapter else {
        return "No Bluetooth adapter found.".into();
    };
    let mut msg = format!("Bluetooth is {}.", on_off(adapter.powered));
    let connected: Vec<&str> = st
        .devices
        .iter()
        .filter(|d| d.connected)
        .map(|d| d.name.as_str())
        .collect();
    let idle: Vec<&str> = st
        .devices
        .iter()
        .filter(|d| d.paired && !d.connected)
        .map(|d| d.name.as_str())
        .collect();
    if !connected.is_empty() {
        msg.push_str(&format!(" Connected: {}.", connected.join(", ")));
    }
    if !idle.is_empty() {
        msg.push_str(&format!(" Paired, not connected: {}.", idle.join(", ")));
    }
    if st.devices.is_empty() {
        msg.push_str(" No paired devices.");
    }
    msg
}

/// Short user-facing text for org.mados.System1 errors.
fn describe_system_error(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("NotAuthorized") => {
            "Not authorized (administrator authentication is required).".into()
        }
        zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("Busy") => {
            "An update or rollback is already in progress.".into()
        }
        other => format!("System service error: {other}"),
    }
}

pub fn summarize_info(i: &mados_core::SystemInfo) -> String {
    let na = "unavailable";
    let mut lines = vec![format!("{} {}", i.product_name, i.product_version)];
    if let Some(b) = &i.base_os {
        lines.push(format!("Base: {b}"));
    }
    lines.push(format!("Kernel: {}", i.kernel.as_deref().unwrap_or(na)));
    lines.push(format!(
        "CPU: {}",
        i.cpu
            .as_ref()
            .map(|c| format!("{} ({} threads)", c.model, c.logical_cpus))
            .unwrap_or(na.into())
    ));
    lines.push(format!(
        "Memory: {}",
        i.memory
            .as_ref()
            .map(|m| format_bytes(m.total_bytes))
            .unwrap_or(na.into())
    ));
    for g in &i.gpus {
        lines.push(format!(
            "GPU: {}",
            [g.vendor.as_deref(), g.model.as_deref()]
                .iter()
                .flatten()
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    lines.join("\n")
}

fn read(root: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(root.join(rel))
        .ok()
        .map(|s| s.trim().to_string())
}

pub fn battery_report(root: &Path) -> OpResult {
    let dir = root.join("sys/class/power_supply");
    let mut supplies: Vec<_> = std::fs::read_dir(&dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    supplies.sort();
    let mut parts = Vec::new();
    for p in supplies {
        let r = |f: &str| std::fs::read_to_string(p.join(f)).ok().map(|s| s.trim().to_string());
        if r("type").as_deref() != Some("Battery") {
            continue;
        }
        let Some(cap) = r("capacity") else { continue };
        let status = r("status").unwrap_or_else(|| "Unknown".into());
        parts.push(format!("{cap}% ({})", status.to_lowercase()));
    }
    if parts.is_empty() {
        Ok("No battery detected. This looks like a desktop or a virtual machine.".into())
    } else {
        Ok(format!("Battery: {}.", parts.join(", ")))
    }
}

fn display_error(e: &mados_display::DisplayError) -> String {
    use mados_display::DisplayError as E;
    match e {
        E::NoSession | E::Unsupported => "I can change the screen only in the desktop session.".into(),
        other => {
            let mut s = other.to_string();
            if let Some(c) = s.get_mut(0..1) {
                c.make_ascii_uppercase();
            }
            format!("{s}.")
        }
    }
}

/// The `mados_display` change for `request`, given the screens now.
pub fn display_change(
    screens: &[mados_display::Screen],
    request: DisplayRequest,
) -> Result<mados_display::Change, String> {
    use mados_display::Change;
    Ok(match request {
        DisplayRequest::Scale(percent) => Change::Scale { percent },
        DisplayRequest::Resolution(0, 0) => Change::NativeResolution,
        DisplayRequest::Resolution(width, height) => Change::Resolution { width, height },
        DisplayRequest::Step(bigger) => {
            let main = screens
                .iter()
                .filter(|s| s.enabled && s.current.is_some())
                .min_by_key(|s| s.rank())
                .ok_or("No screen is turned on.")?;
            let now = main.scale_percent();
            let percent = mados_display::scale_step(now, bigger).ok_or_else(|| {
                if bigger {
                    format!("Everything is already as big as it goes ({now}%).")
                } else {
                    format!("Everything is already as small as it goes ({now}%).")
                }
            })?;
            Change::Scale { percent }
        }
    })
}

/// What the main screen is after `change`.
fn display_now(screens: &[mados_display::Screen], change: &mados_display::Change) -> String {
    let Some(main) = screens
        .iter()
        .filter(|s| s.enabled && s.current.is_some())
        .min_by_key(|s| s.rank())
    else {
        return "The screen changed.".into();
    };
    match change {
        mados_display::Change::Scale { .. } => format!("The screen's scale is now {}%.", main.scale_percent()),
        _ => format!(
            "The screen is now {}.",
            main.current.map(|m| m.resolution()).unwrap_or_default()
        ),
    }
}

pub fn performance_report(root: &Path) -> OpResult {
    let load = read(root, "proc/loadavg").ok_or("cannot read /proc/loadavg")?;
    let load1: f64 = load
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    let cpus = read(root, "proc/cpuinfo")
        .map(|c| c.lines().filter(|l| l.starts_with("processor")).count())
        .filter(|n| *n > 0)
        .unwrap_or(1);
    let mem: HashMap<String, u64> = read(root, "proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.trim_end_matches(':').to_string(), it.next()?.parse().ok()?))
        })
        .collect();
    let mut findings = Vec::new();
    if load1 > cpus as f64 * 1.5 {
        findings.push(format!("The CPU is overloaded (load {load1:.2} on {cpus} threads)."));
    }
    if let (Some(total), Some(avail)) = (mem.get("MemTotal"), mem.get("MemAvailable")) {
        if *total > 0 && avail * 100 / total < 10 {
            findings.push(format!(
                "Memory is nearly full ({} free of {}).",
                format_bytes(avail * 1024),
                format_bytes(total * 1024)
            ));
        }
    }
    let top = health::top_memory_processes(root, 3);
    let mut msg = if findings.is_empty() {
        format!("Nothing looks overloaded right now (load {load1:.2} on {cpus} threads).")
    } else {
        findings.join(" ")
    };
    if !top.is_empty() {
        let list: Vec<String> = top
            .iter()
            .map(|(n, kib)| format!("{n} ({})", format_bytes(kib * 1024)))
            .collect();
        msg.push_str(&format!(" Largest memory users: {}.", list.join(", ")));
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn w(root: &Path, rel: &str, s: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn battery_present_and_absent() {
        let d = tempfile::tempdir().unwrap();
        assert!(battery_report(d.path()).unwrap().starts_with("No battery"));
        w(d.path(), "sys/class/power_supply/AC/type", "Mains\n");
        w(d.path(), "sys/class/power_supply/BAT0/type", "Battery\n");
        w(d.path(), "sys/class/power_supply/BAT0/capacity", "73\n");
        w(d.path(), "sys/class/power_supply/BAT0/status", "Discharging\n");
        assert_eq!(battery_report(d.path()).unwrap(), "Battery: 73% (discharging).");
    }

    #[test]
    fn performance_findings() {
        let d = tempfile::tempdir().unwrap();
        w(d.path(), "proc/loadavg", "9.00 5.00 2.00 3/400 1234\n");
        w(d.path(), "proc/cpuinfo", "processor : 0\nprocessor : 1\n");
        w(
            d.path(),
            "proc/meminfo",
            "MemTotal: 1000000 kB\nMemAvailable: 50000 kB\n",
        );
        w(d.path(), "proc/42/status", "Name:\tfirefox\nVmRSS:\t 800000 kB\n");
        w(d.path(), "proc/43/status", "Name:\tkworker\n");
        let r = performance_report(d.path()).unwrap();
        assert!(r.contains("CPU is overloaded"), "{r}");
        assert!(r.contains("Memory is nearly full"), "{r}");
        assert!(r.contains("firefox"), "{r}");
    }
}
