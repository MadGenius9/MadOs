//! Mock KWin Night Light (`org.kde.KWin.NightLight`) and Plasma's
//! notification server (`org.freedesktop.Notifications`, its `Inhibited`
//! property): same names, paths, interfaces and property names as the real
//! ones. Like KWin and Plasma (KConfigWatcher), the mock re-reads `kwinrc`
//! and `plasmanotifyrc` in its config directory only when
//! `org.kde.kconfig.notify.ConfigChanged` arrives for that file, and only if
//! the signal has KConfig's signature (`a{saay}`).

use futures_util::StreamExt;
use mados_api::{dnd, night_light};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zbus::interface;

#[derive(Debug, Default)]
pub struct State {
    pub night: Option<night_light::NightLightSettings>,
    pub dnd_on: bool,
    /// Kelvin values previewed, in order; `0` = stopPreview.
    pub previews: Vec<u32>,
    /// Config change signals received: (path, group, keys).
    pub signals: Vec<(String, String, Vec<String>)>,
    /// Whether the display can change colours (false in a VM).
    pub available: bool,
}

pub struct NightLight(Arc<Mutex<State>>);

impl NightLight {
    fn running(&self) -> bool {
        let s = self.0.lock().unwrap();
        s.available && s.night.is_some_and(|n| n.mode != night_light::NightLightMode::Off)
    }
}

#[interface(name = "org.kde.KWin.NightLight")]
impl NightLight {
    #[zbus(property, name = "available")]
    fn available(&self) -> bool {
        self.0.lock().unwrap().available
    }
    #[zbus(property, name = "enabled")]
    fn enabled(&self) -> bool {
        let s = self.0.lock().unwrap();
        s.night.is_some_and(|n| n.mode != night_light::NightLightMode::Off)
    }
    #[zbus(property, name = "running")]
    fn running_prop(&self) -> bool {
        self.running()
    }
    #[zbus(property, name = "inhibited")]
    fn inhibited(&self) -> bool {
        false
    }
    #[zbus(property, name = "daylight")]
    fn daylight(&self) -> bool {
        true
    }
    #[zbus(property, name = "mode")]
    fn mode(&self) -> u32 {
        let s = self.0.lock().unwrap();
        u32::from(s.night.map(|n| n.mode) != Some(night_light::NightLightMode::AlwaysOn))
    }
    #[zbus(property, name = "currentTemperature")]
    fn current_temperature(&self) -> u32 {
        let running = self.running();
        let s = self.0.lock().unwrap();
        match s.night {
            Some(n) if running && n.mode == night_light::NightLightMode::AlwaysOn => n.kelvin,
            _ => 6500,
        }
    }
    #[zbus(property, name = "scheduledTransitionDateTime")]
    fn scheduled_transition_date_time(&self) -> u64 {
        let s = self.0.lock().unwrap();
        match s.night.map(|n| n.mode) {
            Some(night_light::NightLightMode::Schedule) => mados_api::kconfig::now() as u64 + 3 * 3600,
            _ => 0,
        }
    }
    #[zbus(name = "preview")]
    fn preview(&self, temperature: u32) {
        self.0.lock().unwrap().previews.push(temperature);
    }
    #[zbus(name = "stopPreview")]
    fn stop_preview(&self) {
        self.0.lock().unwrap().previews.push(0);
    }
}

pub struct Notifications(Arc<Mutex<State>>);

#[interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[zbus(property)]
    fn inhibited(&self) -> bool {
        self.0.lock().unwrap().dnd_on
    }
    fn get_server_information(&self) -> (String, String, String, String) {
        ("Plasma".into(), "KDE".into(), "6.8".into(), "1.2".into())
    }
}

pub struct Mock {
    pub state: Arc<Mutex<State>>,
    _kwin: zbus::Connection,
    _notifications: zbus::Connection,
}

/// Serves both on `address`; the "programs" read their files in `config_dir`.
pub async fn serve(address: &str, config_dir: PathBuf, available: bool) -> Mock {
    let state = Arc::new(Mutex::new(State {
        available,
        ..Default::default()
    }));
    // Like KWin and Plasma at startup: read the files once.
    {
        let mut s = state.lock().unwrap();
        s.night = Some(night_light::settings(&config_dir.join(night_light::CONFIG_FILE)));
        s.dnd_on = dnd::status(&config_dir.join(dnd::CONFIG_FILE), mados_api::kconfig::now()).on;
    }
    let kwin = zbus::connection::Builder::address(address)
        .unwrap()
        .name("org.kde.KWin.NightLight")
        .unwrap()
        .serve_at("/org/kde/KWin/NightLight", NightLight(state.clone()))
        .unwrap()
        .build()
        .await
        .unwrap();
    let notifications = zbus::connection::Builder::address(address)
        .unwrap()
        .name("org.freedesktop.Notifications")
        .unwrap()
        .serve_at("/org/freedesktop/Notifications", Notifications(state.clone()))
        .unwrap()
        .build()
        .await
        .unwrap();
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.kde.kconfig.notify")
        .unwrap()
        .member("ConfigChanged")
        .unwrap()
        .build();
    let mut stream = zbus::MessageStream::for_match_rule(rule, &kwin, None).await.unwrap();
    let watched = state.clone();
    kwin.executor()
        .spawn(
            async move {
                while let Some(Ok(msg)) = stream.next().await {
                    let header = msg.header();
                    let path = header.path().map(|p| p.to_string()).unwrap_or_default();
                    let Ok(changes) = msg.body().deserialize::<HashMap<String, Vec<Vec<u8>>>>() else {
                        continue;
                    };
                    let mut s = watched.lock().unwrap();
                    for (group, keys) in &changes {
                        let keys = keys.iter().map(|k| String::from_utf8_lossy(k).into_owned()).collect();
                        s.signals.push((path.clone(), group.clone(), keys));
                    }
                    match path.as_str() {
                        "/kwinrc" if changes.contains_key("NightColor") => {
                            s.night = Some(night_light::settings(&config_dir.join(night_light::CONFIG_FILE)));
                        }
                        "/plasmanotifyrc" if changes.contains_key("DoNotDisturb") => {
                            s.dnd_on = dnd::status(&config_dir.join(dnd::CONFIG_FILE), mados_api::kconfig::now()).on;
                        }
                        _ => {}
                    }
                }
            },
            "kconfig-watch",
        )
        .detach();
    Mock {
        state,
        _kwin: kwin,
        _notifications: notifications,
    }
}
