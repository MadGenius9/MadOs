//! NetworkManager client (upstream `org.freedesktop.NetworkManager`, system bus).
//!
//! MadOS does not wrap NetworkManager in its own service: NetworkManager
//! already authorizes callers with polkit, so Settings and the assistant use
//! its API directly as the user. This module is the single MadOS client for it.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{proxy, Connection};

pub const NM_SERVICE: &str = "org.freedesktop.NetworkManager";
pub const NM_PATH: &str = "/org/freedesktop/NetworkManager";

#[proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
pub trait NetworkManager {
    #[zbus(property)]
    fn devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_wireless_enabled(&self, value: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn wireless_hardware_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn connectivity(&self) -> zbus::Result<u32>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmDevice {
    #[zbus(property)]
    fn interface(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn ip4_config(&self) -> zbus::Result<OwnedObjectPath>;
    #[zbus(property)]
    fn active_connection(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Connection.Active",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmActiveConnection {
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.IP4Config",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmIp4Config {
    #[zbus(property)]
    fn address_data(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;
}

// NetworkManager enum values (NMDeviceType, NMDeviceState, NMState, NMConnectivityState).
pub const DEVICE_TYPE_ETHERNET: u32 = 1;
pub const DEVICE_TYPE_WIFI: u32 = 2;
pub const DEVICE_TYPE_LOOPBACK: u32 = 32;
pub const DEVICE_STATE_UNMANAGED: u32 = 10;
pub const DEVICE_STATE_ACTIVATED: u32 = 100;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct NetDevice {
    pub interface: String,
    /// "ethernet", "wifi", "loopback" or "other".
    pub kind: String,
    /// Human-readable device state.
    pub state: String,
    pub connected: bool,
    /// Active connection profile name.
    pub connection: Option<String>,
    /// IPv4 addresses in CIDR notation.
    pub ipv4: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct NetworkStatus {
    pub schema: u32,
    pub state: String,
    pub connectivity: String,
    pub wifi_enabled: bool,
    pub wifi_hardware_enabled: bool,
    pub devices: Vec<NetDevice>,
}

impl NetworkStatus {
    pub fn has_wifi_device(&self) -> bool {
        self.devices.iter().any(|d| d.kind == "wifi")
    }
}

pub fn device_kind(t: u32) -> &'static str {
    match t {
        DEVICE_TYPE_ETHERNET => "ethernet",
        DEVICE_TYPE_WIFI => "wifi",
        DEVICE_TYPE_LOOPBACK => "loopback",
        _ => "other",
    }
}

pub fn device_state(s: u32) -> &'static str {
    match s {
        10 => "unmanaged",
        20 => "unavailable",
        30 => "disconnected",
        40..=90 => "connecting",
        100 => "connected",
        110 => "disconnecting",
        120 => "failed",
        _ => "unknown",
    }
}

pub fn manager_state(s: u32) -> &'static str {
    match s {
        10 => "asleep",
        20 => "disconnected",
        30 => "disconnecting",
        40 => "connecting",
        50 => "connected (local only)",
        60 => "connected (site only)",
        70 => "connected",
        _ => "unknown",
    }
}

pub fn connectivity(c: u32) -> &'static str {
    match c {
        1 => "none",
        2 => "captive portal",
        3 => "limited",
        4 => "full",
        _ => "unknown",
    }
}

fn is_null_path(p: &OwnedObjectPath) -> bool {
    p.as_str() == "/"
}

async fn ipv4_addresses(conn: &Connection, path: &OwnedObjectPath) -> Vec<String> {
    if is_null_path(path) {
        return Vec::new();
    }
    let Ok(builder) = NmIp4ConfigProxy::builder(conn).path(path.clone()) else {
        return Vec::new();
    };
    let Ok(proxy) = builder.build().await else {
        return Vec::new();
    };
    let Ok(data) = proxy.address_data().await else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|entry| {
            let addr = match &**entry.get("address")? {
                Value::Str(s) => s.to_string(),
                _ => return None,
            };
            let prefix = match entry.get("prefix").map(|v| &**v) {
                Some(Value::U32(p)) => *p,
                _ => 32,
            };
            Some(format!("{addr}/{prefix}"))
        })
        .collect()
}

async fn active_connection_id(conn: &Connection, path: &OwnedObjectPath) -> Option<String> {
    if is_null_path(path) {
        return None;
    }
    let proxy = NmActiveConnectionProxy::builder(conn)
        .path(path.clone())
        .ok()?
        .build()
        .await
        .ok()?;
    proxy.id().await.ok()
}

/// Reads the current network status. Loopback and unmanaged devices are omitted.
pub async fn status(conn: &Connection) -> zbus::Result<NetworkStatus> {
    let nm = NetworkManagerProxy::new(conn).await?;
    let mut devices = Vec::new();
    for path in nm.devices().await? {
        let dev = NmDeviceProxy::builder(conn).path(path)?.build().await?;
        let kind = device_kind(dev.device_type().await.unwrap_or(0));
        let state = dev.state().await.unwrap_or(0);
        if kind == "loopback" || state == DEVICE_STATE_UNMANAGED {
            continue;
        }
        let connected = state == DEVICE_STATE_ACTIVATED;
        let (connection, ipv4) = if connected {
            let ac = dev.active_connection().await.ok();
            let ip = dev.ip4_config().await.ok();
            (
                match ac {
                    Some(p) => active_connection_id(conn, &p).await,
                    None => None,
                },
                match ip {
                    Some(p) => ipv4_addresses(conn, &p).await,
                    None => Vec::new(),
                },
            )
        } else {
            (None, Vec::new())
        };
        devices.push(NetDevice {
            interface: dev.interface().await.unwrap_or_default(),
            kind: kind.to_string(),
            state: device_state(state).to_string(),
            connected,
            connection,
            ipv4,
        });
    }
    devices.sort_by(|a, b| a.interface.cmp(&b.interface));
    Ok(NetworkStatus {
        schema: 1,
        state: manager_state(nm.state().await.unwrap_or(0)).to_string(),
        connectivity: connectivity(nm.connectivity().await.unwrap_or(0)).to_string(),
        wifi_enabled: nm.wireless_enabled().await.unwrap_or(false),
        wifi_hardware_enabled: nm.wireless_hardware_enabled().await.unwrap_or(false),
        devices,
    })
}

/// Turns the Wi-Fi radio on or off. NetworkManager authorizes the caller
/// (polkit `org.freedesktop.NetworkManager.enable-disable-wifi`).
pub async fn set_wifi_enabled(conn: &Connection, enabled: bool) -> zbus::Result<()> {
    NetworkManagerProxy::new(conn)
        .await?
        .set_wireless_enabled(enabled)
        .await
}

// ---------------------------------------------------------------- Wi-Fi networks

#[proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
pub trait NmActivation {
    fn activate_connection(
        &self,
        connection: &ObjectPath<'_>,
        device: &ObjectPath<'_>,
        specific_object: &ObjectPath<'_>,
    ) -> zbus::Result<OwnedObjectPath>;
    fn add_and_activate_connection(
        &self,
        connection: HashMap<&str, HashMap<&str, Value<'_>>>,
        device: &ObjectPath<'_>,
        specific_object: &ObjectPath<'_>,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Device.Wireless",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmWireless {
    fn get_all_access_points(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
    fn request_scan(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<()>;
    #[zbus(property)]
    fn active_access_point(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.AccessPoint",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmAccessPoint {
    #[zbus(property)]
    fn ssid(&self) -> zbus::Result<Vec<u8>>;
    #[zbus(property)]
    fn strength(&self) -> zbus::Result<u8>;
    #[zbus(property)]
    fn flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn wpa_flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn rsn_flags(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn frequency(&self) -> zbus::Result<u32>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Settings",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager/Settings"
)]
pub trait NmSettings {
    fn list_connections(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

pub type ConnectionSettings = HashMap<String, HashMap<String, OwnedValue>>;

#[proxy(
    interface = "org.freedesktop.NetworkManager.Settings.Connection",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmSettingsConnection {
    fn get_settings(&self) -> zbus::Result<ConnectionSettings>;
    fn update(&self, properties: HashMap<&str, HashMap<&str, Value<'_>>>) -> zbus::Result<()>;
    fn delete(&self) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.NetworkManager.Connection.Active",
    default_service = "org.freedesktop.NetworkManager"
)]
pub trait NmActiveState {
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
}

// NM80211ApFlags / NM80211ApSecurityFlags bits.
const AP_FLAGS_PRIVACY: u32 = 0x1;
const AP_SEC_KEY_MGMT_PSK: u32 = 0x100;
const AP_SEC_KEY_MGMT_802_1X: u32 = 0x200;
const AP_SEC_KEY_MGMT_SAE: u32 = 0x400;
const AP_SEC_KEY_MGMT_OWE: u32 = 0x800;
const AP_SEC_KEY_MGMT_OWE_TM: u32 = 0x1000;
const AP_SEC_KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;

// NMActiveConnectionState.
pub const ACTIVE_STATE_ACTIVATING: u32 = 1;
pub const ACTIVE_STATE_ACTIVATED: u32 = 2;

/// How a Wi-Fi network is secured, as far as joining it is concerned.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WifiSecurity {
    /// No encryption.
    Open,
    /// Opportunistic Wireless Encryption (Enhanced Open): encrypted, no password.
    Owe,
    /// WPA/WPA2 Personal (also WPA2/WPA3 transition networks).
    WpaPsk,
    /// WPA3 Personal only.
    Sae,
    /// WPA/WPA2/WPA3 Enterprise (802.1X): needs certificates/identities.
    Enterprise,
    /// Legacy WEP.
    Wep,
}

impl WifiSecurity {
    pub fn from_flags(flags: u32, wpa: u32, rsn: u32) -> Self {
        let sec = wpa | rsn;
        if sec & (AP_SEC_KEY_MGMT_802_1X | AP_SEC_KEY_MGMT_EAP_SUITE_B_192) != 0 {
            Self::Enterprise
        } else if sec & AP_SEC_KEY_MGMT_PSK != 0 {
            Self::WpaPsk
        } else if sec & AP_SEC_KEY_MGMT_SAE != 0 {
            Self::Sae
        } else if sec & (AP_SEC_KEY_MGMT_OWE | AP_SEC_KEY_MGMT_OWE_TM) != 0 {
            Self::Owe
        } else if flags & AP_FLAGS_PRIVACY != 0 {
            Self::Wep
        } else {
            Self::Open
        }
    }

    pub fn needs_password(self) -> bool {
        matches!(self, Self::WpaPsk | Self::Sae)
    }

    /// Whether Settings can join this network itself (enterprise and WEP
    /// need options it does not offer).
    pub fn supported(self) -> bool {
        !matches!(self, Self::Enterprise | Self::Wep)
    }

    /// NetworkManager `802-11-wireless-security.key-mgmt`, if any.
    fn key_mgmt(self) -> Option<&'static str> {
        match self {
            Self::WpaPsk => Some("wpa-psk"),
            Self::Sae => Some("sae"),
            Self::Owe => Some("owe"),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Owe => "Enhanced Open",
            Self::WpaPsk => "WPA/WPA2 Personal",
            Self::Sae => "WPA3 Personal",
            Self::Enterprise => "Enterprise",
            Self::Wep => "WEP",
        }
    }
}

/// One Wi-Fi network (all access points sharing an SSID).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct WifiNetwork {
    pub ssid: String,
    /// Signal strength of the strongest access point, 0–100.
    pub strength: u8,
    pub frequency_mhz: u32,
    pub security: WifiSecurity,
    /// The adapter is currently associated with this network.
    pub active: bool,
    /// A saved NetworkManager profile exists for it.
    pub saved: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct WifiScan {
    pub schema: u32,
    /// Interface of the Wi-Fi adapter used, if there is one.
    pub interface: Option<String>,
    /// Visible networks: active first, then strongest first. Hidden SSIDs are omitted.
    pub networks: Vec<WifiNetwork>,
}

/// Checks a password before it is handed to NetworkManager, so that the user
/// gets an immediate explanation instead of a failed connection attempt.
pub fn validate_password(security: WifiSecurity, password: &str) -> Result<(), &'static str> {
    match security {
        WifiSecurity::WpaPsk => {
            let n = password.len();
            let hex_key = n == 64 && password.bytes().all(|b| b.is_ascii_hexdigit());
            if hex_key || ((8..=63).contains(&n) && password.bytes().all(|b| (0x20..=0x7e).contains(&b))) {
                Ok(())
            } else {
                Err("A WPA password has 8 to 63 characters.")
            }
        }
        WifiSecurity::Sae if password.is_empty() => Err("Enter the network's password."),
        _ => Ok(()),
    }
}

async fn wifi_device(conn: &Connection) -> zbus::Result<Option<(OwnedObjectPath, String)>> {
    let nm = NetworkManagerProxy::new(conn).await?;
    let mut found = Vec::new();
    for path in nm.devices().await? {
        let dev = NmDeviceProxy::builder(conn).path(path.clone())?.build().await?;
        if dev.device_type().await.unwrap_or(0) != DEVICE_TYPE_WIFI
            || dev.state().await.unwrap_or(DEVICE_STATE_UNMANAGED) == DEVICE_STATE_UNMANAGED
        {
            continue;
        }
        found.push((path, dev.interface().await.unwrap_or_default()));
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(found.into_iter().next())
}

async fn wireless(conn: &Connection, device: &OwnedObjectPath) -> zbus::Result<NmWirelessProxy<'static>> {
    NmWirelessProxy::builder(conn).path(device.clone())?.build().await
}

fn get_str(settings: &ConnectionSettings, section: &str, key: &str) -> Option<String> {
    match &**settings.get(section)?.get(key)? {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}

fn get_bytes(settings: &ConnectionSettings, section: &str, key: &str) -> Option<Vec<u8>> {
    Vec::<u8>::try_from(settings.get(section)?.get(key)?.try_clone().ok()?).ok()
}

/// Saved Wi-Fi profiles as (SSID bytes, settings object path).
async fn saved_wifi_profiles(conn: &Connection) -> zbus::Result<Vec<(Vec<u8>, OwnedObjectPath)>> {
    let mut out = Vec::new();
    for path in NmSettingsProxy::new(conn).await?.list_connections().await? {
        let proxy = NmSettingsConnectionProxy::builder(conn)
            .path(path.clone())?
            .build()
            .await?;
        // A profile the caller may not read is skipped, not an error.
        let Ok(s) = proxy.get_settings().await else {
            continue;
        };
        if get_str(&s, "connection", "type").as_deref() != Some("802-11-wireless") {
            continue;
        }
        if let Some(ssid) = get_bytes(&s, "802-11-wireless", "ssid") {
            out.push((ssid, path));
        }
    }
    Ok(out)
}

struct VisibleAp {
    path: OwnedObjectPath,
    ssid: Vec<u8>,
    strength: u8,
    frequency: u32,
    security: WifiSecurity,
}

async fn visible_aps(conn: &Connection, wifi: &NmWirelessProxy<'_>) -> zbus::Result<Vec<VisibleAp>> {
    let mut out = Vec::new();
    for path in wifi.get_all_access_points().await? {
        // Access points come and go during a scan; skip ones that vanished.
        let Ok(b) = NmAccessPointProxy::builder(conn).path(path.clone()) else {
            continue;
        };
        let Ok(ap) = b.build().await else { continue };
        let Ok(ssid) = ap.ssid().await else { continue };
        if ssid.is_empty() || ssid.iter().all(|&b| b == 0) {
            continue;
        }
        out.push(VisibleAp {
            security: WifiSecurity::from_flags(
                ap.flags().await.unwrap_or(0),
                ap.wpa_flags().await.unwrap_or(0),
                ap.rsn_flags().await.unwrap_or(0),
            ),
            strength: ap.strength().await.unwrap_or(0),
            frequency: ap.frequency().await.unwrap_or(0),
            ssid,
            path,
        });
    }
    Ok(out)
}

/// Lists visible Wi-Fi networks from NetworkManager's last scan.
pub async fn wifi_networks(conn: &Connection) -> zbus::Result<WifiScan> {
    let Some((device, interface)) = wifi_device(conn).await? else {
        return Ok(WifiScan {
            schema: 1,
            ..Default::default()
        });
    };
    let wifi = wireless(conn, &device).await?;
    let active_ap = wifi.active_access_point().await.ok();
    let saved: Vec<Vec<u8>> = saved_wifi_profiles(conn)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    let mut by_ssid: Vec<WifiNetwork> = Vec::new();
    for ap in visible_aps(conn, &wifi).await? {
        let name = String::from_utf8_lossy(&ap.ssid).into_owned();
        let active = active_ap.as_ref() == Some(&ap.path);
        match by_ssid.iter_mut().find(|n| n.ssid == name) {
            Some(n) => {
                n.active |= active;
                if ap.strength > n.strength {
                    (n.strength, n.frequency_mhz, n.security) = (ap.strength, ap.frequency, ap.security);
                }
            }
            None => by_ssid.push(WifiNetwork {
                saved: saved.contains(&ap.ssid),
                ssid: name,
                strength: ap.strength,
                frequency_mhz: ap.frequency,
                security: ap.security,
                active,
            }),
        }
    }
    by_ssid.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then(b.strength.cmp(&a.strength))
            .then(a.ssid.cmp(&b.ssid))
    });
    Ok(WifiScan {
        schema: 1,
        interface: Some(interface),
        networks: by_ssid,
    })
}

/// Asks NetworkManager to scan for networks (polkit
/// `org.freedesktop.NetworkManager.wifi.scan`). Results arrive a few seconds
/// later; read them with [`wifi_networks`]. Returns false without a Wi-Fi adapter.
pub async fn request_wifi_scan(conn: &Connection) -> zbus::Result<bool> {
    let Some((device, _)) = wifi_device(conn).await? else {
        return Ok(false);
    };
    match wireless(conn, &device).await?.request_scan(HashMap::new()).await {
        Ok(()) => Ok(true),
        // NetworkManager refuses a scan right after another one or while
        // connecting; its last results are still current enough.
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str().ends_with("NotAllowed") => Ok(true),
        Err(e) => Err(e),
    }
}

/// A connection attempt NetworkManager accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct WifiAttempt {
    pub active_connection: OwnedObjectPath,
    /// The profile created for this attempt (absent when a saved one was used).
    /// Remove it with [`forget_profile`] if the attempt fails, so that a wrong
    /// password is not kept.
    pub created_profile: Option<OwnedObjectPath>,
    /// The saved profile that was used, possibly with a new password.
    pub saved_profile: Option<OwnedObjectPath>,
}

fn security_section(security: WifiSecurity, password: Option<&str>) -> Option<HashMap<&'static str, Value<'_>>> {
    let key_mgmt = security.key_mgmt()?;
    let mut s = HashMap::from([("key-mgmt", Value::from(key_mgmt))]);
    if let Some(p) = password {
        s.insert("psk", Value::from(p));
    }
    Some(s)
}

/// Starts joining the visible network `ssid`. A saved profile is reused
/// (its password replaced when `password` is given); otherwise a new profile
/// is created. NetworkManager authorizes the caller with polkit
/// (`network-control`, and `settings.modify.*` to save a profile). The
/// attempt runs asynchronously: follow it with [`activation_state`].
pub async fn connect_wifi(conn: &Connection, ssid: &str, password: Option<&str>) -> zbus::Result<WifiAttempt> {
    let not_found = || zbus::Error::Failure(format!("The network “{ssid}” is not in range."));
    let (device, _) = wifi_device(conn)
        .await?
        .ok_or_else(|| zbus::Error::Failure("No Wi-Fi adapter.".into()))?;
    let wifi = wireless(conn, &device).await?;
    let ap = visible_aps(conn, &wifi)
        .await?
        .into_iter()
        .filter(|ap| ap.ssid == ssid.as_bytes())
        .max_by_key(|ap| ap.strength)
        .ok_or_else(not_found)?;
    if !ap.security.supported() {
        return Err(zbus::Error::Failure(format!(
            "{} networks are not supported here yet.",
            ap.security.label()
        )));
    }
    if let Some(p) = password {
        validate_password(ap.security, p).map_err(|m| zbus::Error::Failure(m.into()))?;
    }
    let nm = NmActivationProxy::new(conn).await?;
    let saved = saved_wifi_profiles(conn)
        .await?
        .into_iter()
        .find(|(s, _)| s == ssid.as_bytes())
        .map(|(_, p)| p);

    if let Some(profile) = saved {
        if let (Some(p), Some(_)) = (password, ap.security.key_mgmt()) {
            let proxy = NmSettingsConnectionProxy::builder(conn)
                .path(profile.clone())?
                .build()
                .await?;
            let current = proxy.get_settings().await?;
            let mut update: HashMap<&str, HashMap<&str, Value<'_>>> = HashMap::new();
            for (section, values) in &current {
                let mut out = HashMap::new();
                for (k, v) in values {
                    out.insert(k.as_str(), Value::from(v.try_clone()?));
                }
                update.insert(section.as_str(), out);
            }
            update.insert(
                "802-11-wireless-security",
                security_section(ap.security, Some(p)).unwrap_or_default(),
            );
            proxy.update(update).await?;
        }
        let active = nm.activate_connection(&profile, &device, &ap.path).await?;
        return Ok(WifiAttempt {
            active_connection: active,
            created_profile: None,
            saved_profile: Some(profile),
        });
    }

    if ap.security.needs_password() && password.is_none() {
        return Err(zbus::Error::Failure(format!("“{ssid}” needs a password.")));
    }
    let mut settings: HashMap<&str, HashMap<&str, Value<'_>>> = HashMap::from([
        (
            "connection",
            HashMap::from([("type", Value::from("802-11-wireless")), ("id", Value::from(ssid))]),
        ),
        (
            "802-11-wireless",
            HashMap::from([
                ("ssid", Value::from(ssid.as_bytes())),
                ("mode", Value::from("infrastructure")),
            ]),
        ),
    ]);
    if let Some(sec) = security_section(ap.security, password) {
        settings.insert("802-11-wireless-security", sec);
    }
    let (profile, active) = nm.add_and_activate_connection(settings, &device, &ap.path).await?;
    Ok(WifiAttempt {
        active_connection: active,
        created_profile: Some(profile),
        saved_profile: None,
    })
}

/// State of an activation (`NMActiveConnectionState`), or None once
/// NetworkManager has dropped it, which means it failed or was cancelled.
pub async fn activation_state(conn: &Connection, active: &OwnedObjectPath) -> zbus::Result<Option<u32>> {
    // Polled, and the object may vanish: read the property directly, uncached.
    let proxy = NmActiveStateProxy::builder(conn)
        .path(active.clone())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    match proxy.state().await {
        Ok(s) => Ok(Some(s)),
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.freedesktop.DBus.Error.UnknownObject" => {
            Ok(None)
        }
        Err(zbus::Error::FDO(e)) if matches!(*e, zbus::fdo::Error::UnknownObject(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Deletes a saved profile, e.g. one created by a failed [`connect_wifi`].
pub async fn forget_profile(conn: &Connection, profile: &OwnedObjectPath) -> zbus::Result<()> {
    NmSettingsConnectionProxy::builder(conn)
        .path(profile.clone())?
        .build()
        .await?
        .delete()
        .await
}
