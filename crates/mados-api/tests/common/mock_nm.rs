//! Mock NetworkManager for tests and UI development: same object paths,
//! interfaces and property names as the real service.

use mados_api::network;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, ObjectServer};

/// The one password every protected mock network accepts.
pub const PASSWORD: &str = "correct horse";
const SETTINGS: &str = "/org/freedesktop/NetworkManager/Settings";
const WIFI_DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/3";

pub fn path(p: &str) -> OwnedObjectPath {
    ObjectPath::try_from(p).unwrap().into()
}

pub type Settings = HashMap<String, HashMap<String, OwnedValue>>;

/// Saved profiles and counters shared by the mock objects.
#[derive(Default)]
pub struct State {
    /// (object path, settings including secrets).
    pub profiles: Vec<(String, Settings)>,
    pub next_id: u32,
    pub scans: u32,
}

pub type Shared = Arc<Mutex<State>>;

fn sv(v: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(v).unwrap()
}

fn section(entries: &[(&str, Value<'_>)]) -> HashMap<String, OwnedValue> {
    entries.iter().map(|(k, v)| (k.to_string(), sv(v.clone()))).collect()
}

fn wifi_ssid(s: &Settings) -> Option<Vec<u8>> {
    Vec::<u8>::try_from(s.get("802-11-wireless")?.get("ssid")?.try_clone().ok()?).ok()
}

/// Whether a profile would get connected: open networks always, protected
/// ones only with [`PASSWORD`].
fn would_connect(s: &Settings) -> bool {
    let Some(sec) = s.get("802-11-wireless-security") else {
        return true;
    };
    let key_mgmt = sec
        .get("key-mgmt")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok());
    if key_mgmt.as_deref() == Some("owe") {
        return true;
    }
    sec.get("psk")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .as_deref()
        == Some(PASSWORD)
}

fn denied() -> zbus::fdo::Error {
    zbus::fdo::Error::AccessDenied("not authorized".into())
}

pub struct Manager {
    pub wifi: bool,
    pub deny_wifi_change: bool,
    pub state: Shared,
}

impl Manager {
    /// Starts an activation; like NetworkManager, a failed one disappears.
    async fn activate(&self, server: &ObjectServer, profile: &Settings) -> OwnedObjectPath {
        let id = {
            let mut st = self.state.lock().unwrap();
            st.next_id += 1;
            st.next_id
        };
        let p = format!("/org/freedesktop/NetworkManager/ActiveConnection/{id}");
        if would_connect(profile) {
            let name = profile
                .get("connection")
                .and_then(|c| c.get("id"))
                .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
                .unwrap_or_default();
            server.at(p.as_str(), Active { id: name, state: 2 }).await.unwrap();
        }
        path(&p)
    }
}

#[interface(name = "org.freedesktop.NetworkManager")]
impl Manager {
    #[zbus(property)]
    fn devices(&self) -> Vec<OwnedObjectPath> {
        [
            "/org/freedesktop/NetworkManager/Devices/1",
            "/org/freedesktop/NetworkManager/Devices/2",
            "/org/freedesktop/NetworkManager/Devices/3",
        ]
        .into_iter()
        .map(path)
        .collect()
    }
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        self.wifi
    }
    #[zbus(property)]
    fn set_wireless_enabled(&mut self, value: bool) -> zbus::fdo::Result<()> {
        if self.deny_wifi_change {
            return Err(zbus::fdo::Error::AccessDenied("not authorized".into()));
        }
        self.wifi = value;
        Ok(())
    }
    #[zbus(property)]
    fn wireless_hardware_enabled(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        70
    }
    #[zbus(property)]
    fn connectivity(&self) -> u32 {
        4
    }

    async fn activate_connection(
        &self,
        connection: OwnedObjectPath,
        device: OwnedObjectPath,
        _specific_object: OwnedObjectPath,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        if self.deny_wifi_change {
            return Err(denied());
        }
        if device.as_str() != WIFI_DEVICE {
            return Err(zbus::fdo::Error::Failed("unknown device".into()));
        }
        let profile = {
            let st = self.state.lock().unwrap();
            st.profiles
                .iter()
                .find(|(p, _)| p == connection.as_str())
                .map(|(_, s)| s.clone())
        };
        let profile = profile.ok_or_else(|| zbus::fdo::Error::UnknownObject("no such connection".into()))?;
        Ok(self.activate(server, &profile).await)
    }

    async fn add_and_activate_connection(
        &self,
        connection: Settings,
        device: OwnedObjectPath,
        _specific_object: OwnedObjectPath,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
        if self.deny_wifi_change {
            return Err(denied());
        }
        if device.as_str() != WIFI_DEVICE {
            return Err(zbus::fdo::Error::Failed("unknown device".into()));
        }
        let id = {
            let mut st = self.state.lock().unwrap();
            st.next_id += 1;
            st.next_id
        };
        let p = format!("{SETTINGS}/{id}");
        self.state
            .lock()
            .unwrap()
            .profiles
            .push((p.clone(), connection.clone()));
        server
            .at(
                p.as_str(),
                SavedConnection {
                    path: p.clone(),
                    state: self.state.clone(),
                    deny: self.deny_wifi_change,
                },
            )
            .await
            .unwrap();
        Ok((path(&p), self.activate(server, &connection).await))
    }
}

pub struct Wireless {
    pub deny: bool,
    pub state: Shared,
}

/// Visible access points: (path suffix, SSID, strength, flags, WPA flags, RSN flags, MHz).
pub const ACCESS_POINTS: &[(u32, &str, u8, u32, u32, u32, u32)] = &[
    (1, "HomeNet", 82, 1, 0, 0x188, 5180),
    (2, "HomeNet", 30, 1, 0, 0x188, 2412),
    (3, "CoffeeShop", 55, 0, 0, 0, 2437),
    (4, "Neighbor WPA3", 40, 1, 0, 0x488, 5200),
    (5, "CorpNet", 60, 1, 0, 0x288, 5240),
    (6, "", 70, 1, 0, 0x188, 2462),
];

#[interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl Wireless {
    fn get_all_access_points(&self) -> Vec<OwnedObjectPath> {
        ACCESS_POINTS
            .iter()
            .map(|ap| path(&format!("/org/freedesktop/NetworkManager/AccessPoint/{}", ap.0)))
            .collect()
    }
    fn request_scan(&self, _options: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        if self.deny {
            return Err(denied());
        }
        self.state.lock().unwrap().scans += 1;
        Ok(())
    }
    #[zbus(property)]
    fn active_access_point(&self) -> OwnedObjectPath {
        path("/")
    }
}

pub struct AccessPoint(pub usize);

#[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl AccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> Vec<u8> {
        ACCESS_POINTS[self.0].1.as_bytes().to_vec()
    }
    #[zbus(property)]
    fn strength(&self) -> u8 {
        ACCESS_POINTS[self.0].2
    }
    #[zbus(property)]
    fn flags(&self) -> u32 {
        ACCESS_POINTS[self.0].3
    }
    #[zbus(property)]
    fn wpa_flags(&self) -> u32 {
        ACCESS_POINTS[self.0].4
    }
    #[zbus(property)]
    fn rsn_flags(&self) -> u32 {
        ACCESS_POINTS[self.0].5
    }
    #[zbus(property)]
    fn frequency(&self) -> u32 {
        ACCESS_POINTS[self.0].6
    }
}

pub struct SettingsManager {
    pub state: Shared,
}

#[interface(name = "org.freedesktop.NetworkManager.Settings")]
impl SettingsManager {
    fn list_connections(&self) -> Vec<OwnedObjectPath> {
        self.state
            .lock()
            .unwrap()
            .profiles
            .iter()
            .map(|(p, _)| path(p))
            .collect()
    }
}

pub struct SavedConnection {
    pub path: String,
    pub state: Shared,
    pub deny: bool,
}

#[interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl SavedConnection {
    /// Like NetworkManager, never returns secrets.
    fn get_settings(&self) -> zbus::fdo::Result<Settings> {
        let st = self.state.lock().unwrap();
        let (_, s) = st
            .profiles
            .iter()
            .find(|(p, _)| *p == self.path)
            .ok_or_else(|| zbus::fdo::Error::UnknownObject("gone".into()))?;
        let mut s: Settings = s
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.iter().map(|(k, v)| (k.clone(), v.try_clone().unwrap())).collect(),
                )
            })
            .collect();
        if let Some(sec) = s.get_mut("802-11-wireless-security") {
            sec.remove("psk");
        }
        Ok(s)
    }
    fn update(&self, properties: Settings) -> zbus::fdo::Result<()> {
        if self.deny {
            return Err(denied());
        }
        let mut st = self.state.lock().unwrap();
        let entry = st.profiles.iter_mut().find(|(p, _)| *p == self.path).unwrap();
        entry.1 = properties;
        Ok(())
    }
    async fn delete(&self, #[zbus(object_server)] server: &ObjectServer) -> zbus::fdo::Result<()> {
        if self.deny {
            return Err(denied());
        }
        self.state.lock().unwrap().profiles.retain(|(p, _)| *p != self.path);
        server.remove::<Self, _>(self.path.as_str()).await?;
        Ok(())
    }
}

pub struct Device {
    pub iface: &'static str,
    pub kind: u32,
    pub state: u32,
    pub ip4: &'static str,
    pub active: &'static str,
}

#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl Device {
    #[zbus(property)]
    fn interface(&self) -> String {
        self.iface.into()
    }
    #[zbus(property)]
    fn device_type(&self) -> u32 {
        self.kind
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        self.state
    }
    #[zbus(property)]
    fn ip4_config(&self) -> OwnedObjectPath {
        path(self.ip4)
    }
    #[zbus(property)]
    fn active_connection(&self) -> OwnedObjectPath {
        path(self.active)
    }
}

pub struct Active {
    pub id: String,
    pub state: u32,
}

#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property)]
    fn id(&self) -> String {
        self.id.clone()
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        self.state
    }
}

pub struct Ip4;

#[interface(name = "org.freedesktop.NetworkManager.IP4Config")]
impl Ip4 {
    #[zbus(property)]
    fn address_data(&self) -> Vec<HashMap<String, OwnedValue>> {
        let mut m = HashMap::new();
        m.insert(
            "address".to_string(),
            OwnedValue::try_from(Value::from("10.0.2.15")).unwrap(),
        );
        m.insert("prefix".to_string(), OwnedValue::from(24u32));
        vec![m]
    }
}

/// Profiles saved at start: the wired connection and "HomeNet" (password [`PASSWORD`]).
fn initial_state() -> State {
    let wired = HashMap::from([(
        "connection".to_string(),
        section(&[("id", "Wired connection 1".into()), ("type", "802-3-ethernet".into())]),
    )]);
    let home = HashMap::from([
        (
            "connection".to_string(),
            section(&[("id", "HomeNet".into()), ("type", "802-11-wireless".into())]),
        ),
        (
            "802-11-wireless".to_string(),
            section(&[
                ("ssid", Value::from(b"HomeNet".to_vec())),
                ("mode", "infrastructure".into()),
            ]),
        ),
        (
            "802-11-wireless-security".to_string(),
            section(&[("key-mgmt", "wpa-psk".into()), ("psk", PASSWORD.into())]),
        ),
    ]);
    State {
        profiles: vec![(format!("{SETTINGS}/1"), wired), (format!("{SETTINGS}/2"), home)],
        next_id: 10,
        scans: 0,
    }
}

/// Serves a mock NetworkManager (one wired connection, one idle Wi-Fi
/// adapter that sees a few networks, loopback) on the bus at `address`.
pub async fn serve(address: &str, deny: bool) -> zbus::Connection {
    serve_with_state(address, deny).await.0
}

/// Like [`serve`], also returning the mock's state for inspection.
pub async fn serve_with_state(address: &str, deny: bool) -> (zbus::Connection, Shared) {
    let state: Shared = Arc::new(Mutex::new(initial_state()));
    let mut b = zbus::connection::Builder::address(address)
        .unwrap()
        .name(network::NM_SERVICE)
        .unwrap()
        .serve_at(
            network::NM_PATH,
            Manager {
                wifi: true,
                deny_wifi_change: deny,
                state: state.clone(),
            },
        )
        .unwrap()
        .serve_at(SETTINGS, SettingsManager { state: state.clone() })
        .unwrap()
        .serve_at(
            WIFI_DEVICE,
            Wireless {
                deny,
                state: state.clone(),
            },
        )
        .unwrap();
    for (i, ap) in ACCESS_POINTS.iter().enumerate() {
        b = b
            .serve_at(
                format!("/org/freedesktop/NetworkManager/AccessPoint/{}", ap.0),
                AccessPoint(i),
            )
            .unwrap();
    }
    for p in [format!("{SETTINGS}/1"), format!("{SETTINGS}/2")] {
        b = b
            .serve_at(
                p.clone(),
                SavedConnection {
                    path: p,
                    state: state.clone(),
                    deny,
                },
            )
            .unwrap();
    }
    let conn = b
        .serve_at(
            "/org/freedesktop/NetworkManager/Devices/1",
            Device {
                iface: "enp1s0",
                kind: network::DEVICE_TYPE_ETHERNET,
                state: 100,
                ip4: "/org/freedesktop/NetworkManager/IP4Config/1",
                active: "/org/freedesktop/NetworkManager/ActiveConnection/1",
            },
        )
        .unwrap()
        .serve_at(
            "/org/freedesktop/NetworkManager/Devices/2",
            Device {
                iface: "lo",
                kind: network::DEVICE_TYPE_LOOPBACK,
                state: 100,
                ip4: "/",
                active: "/",
            },
        )
        .unwrap()
        .serve_at(
            "/org/freedesktop/NetworkManager/Devices/3",
            Device {
                iface: "wlp2s0",
                kind: network::DEVICE_TYPE_WIFI,
                state: 30,
                ip4: "/",
                active: "/",
            },
        )
        .unwrap()
        .serve_at(
            "/org/freedesktop/NetworkManager/ActiveConnection/1",
            Active {
                id: "Wired connection 1".into(),
                state: 2,
            },
        )
        .unwrap()
        .serve_at("/org/freedesktop/NetworkManager/IP4Config/1", Ip4)
        .unwrap()
        .build()
        .await
        .unwrap();
    (conn, state)
}
