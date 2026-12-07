//! BlueZ client (upstream `org.bluez`, system bus).
//!
//! Like NetworkManager, BlueZ is used directly: its D-Bus policy and agent
//! model govern what callers may do. This is the single MadOS client for it,
//! shared by Settings and the assistant.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zbus::zvariant::{OwnedValue, Value};
use zbus::Connection;

pub const BLUEZ_SERVICE: &str = "org.bluez";
pub const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
pub const DEVICE_INTERFACE: &str = "org.bluez.Device1";

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Adapter {
    pub path: String,
    pub name: String,
    pub address: String,
    pub powered: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct BtDevice {
    /// BlueZ object path, used to connect or disconnect the device.
    #[serde(default)]
    pub path: String,
    pub name: String,
    pub address: String,
    pub paired: bool,
    pub connected: bool,
    /// freedesktop icon name BlueZ reports (e.g. `audio-headset`), if any.
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct BluetoothStatus {
    pub schema: u32,
    /// First adapter (sorted by object path); `None` when there is none.
    pub adapter: Option<Adapter>,
    /// Paired or connected devices of that adapter.
    pub devices: Vec<BtDevice>,
}

type Props = HashMap<String, OwnedValue>;

fn prop_str(p: &Props, key: &str) -> Option<String> {
    match p.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => Some(s.to_string()),
        Some(Value::ObjectPath(o)) => Some(o.to_string()),
        _ => None,
    }
}

fn prop_bool(p: &Props, key: &str) -> bool {
    matches!(p.get(key).map(|v| &**v), Some(Value::Bool(true)))
}

/// Builds the status from BlueZ's `GetManagedObjects` result.
pub fn status_from_objects(objects: &HashMap<String, HashMap<String, Props>>) -> BluetoothStatus {
    let mut adapters: Vec<(&String, &Props)> = objects
        .iter()
        .filter_map(|(path, ifaces)| ifaces.get(ADAPTER_INTERFACE).map(|p| (path, p)))
        .collect();
    adapters.sort_by(|a, b| a.0.cmp(b.0));
    let Some((apath, aprops)) = adapters.first() else {
        return BluetoothStatus {
            schema: 1,
            ..Default::default()
        };
    };
    let mut devices: Vec<BtDevice> = objects
        .iter()
        .filter_map(|(path, ifaces)| ifaces.get(DEVICE_INTERFACE).map(|p| (path, p)))
        .filter(|(_, p)| prop_str(p, "Adapter").as_deref() == Some(apath.as_str()))
        .filter(|(_, p)| prop_bool(p, "Paired") || prop_bool(p, "Connected"))
        .map(|(path, p)| {
            let address = prop_str(p, "Address").unwrap_or_default();
            BtDevice {
                path: path.clone(),
                name: prop_str(p, "Alias")
                    .or_else(|| prop_str(p, "Name"))
                    .unwrap_or_else(|| address.clone()),
                address,
                paired: prop_bool(p, "Paired"),
                connected: prop_bool(p, "Connected"),
                icon: prop_str(p, "Icon"),
            }
        })
        .collect();
    devices.sort_by(|a, b| (!a.connected, &a.name).cmp(&(!b.connected, &b.name)));
    BluetoothStatus {
        schema: 1,
        adapter: Some(Adapter {
            path: apath.to_string(),
            name: prop_str(aprops, "Alias")
                .or_else(|| prop_str(aprops, "Name"))
                .unwrap_or_default(),
            address: prop_str(aprops, "Address").unwrap_or_default(),
            powered: prop_bool(aprops, "Powered"),
        }),
        devices,
    }
}

async fn managed_objects(conn: &Connection) -> zbus::Result<HashMap<String, HashMap<String, Props>>> {
    let om = zbus::fdo::ObjectManagerProxy::builder(conn)
        .destination(BLUEZ_SERVICE)?
        .path("/")?
        .build()
        .await?;
    Ok(om
        .get_managed_objects()
        .await?
        .into_iter()
        .map(|(path, ifaces)| {
            (
                path.to_string(),
                ifaces.into_iter().map(|(i, p)| (i.to_string(), p)).collect(),
            )
        })
        .collect())
}

/// Reads adapter and device state. Errors when BlueZ is not running.
pub async fn status(conn: &Connection) -> zbus::Result<BluetoothStatus> {
    Ok(status_from_objects(&managed_objects(conn).await?))
}

/// Powers the first adapter on or off. Returns `Ok(false)` when there is no adapter.
pub async fn set_powered(conn: &Connection, enabled: bool) -> zbus::Result<bool> {
    let Some(adapter) = status(conn).await?.adapter else {
        return Ok(false);
    };
    let props = zbus::fdo::PropertiesProxy::builder(conn)
        .destination(BLUEZ_SERVICE)?
        .path(adapter.path.as_str())?
        .build()
        .await?;
    props
        .set(
            ADAPTER_INTERFACE.try_into().expect("valid interface name"),
            "Powered",
            Value::from(enabled),
        )
        .await?;
    Ok(true)
}

/// Outcome of looking up a paired device by what the user called it.
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceMatch<'a> {
    Found(&'a BtDevice),
    /// Several devices fit; their names, for the user to choose from.
    Ambiguous(Vec<String>),
    NotFound,
}

/// Device kinds people name instead of the device ("my headphones") and the
/// BlueZ icon names that belong to them.
const KIND_ICONS: &[(&[&str], &[&str])] = &[
    (
        &["headphones", "headphone", "headset", "earbuds", "earphones", "airpods"],
        &["audio-headphones", "audio-headset"],
    ),
    (&["speaker", "speakers"], &["audio-speakers", "audio-card"]),
    (&["mouse"], &["input-mouse"]),
    (&["keyboard"], &["input-keyboard"]),
    (&["controller", "gamepad", "joystick"], &["input-gaming"]),
    (&["phone"], &["phone"]),
];

/// Finds the paired device `query` refers to: by name (case-insensitive,
/// exact before partial), then by kind ("headphones", "mouse").
pub fn find_device<'a>(status: &'a BluetoothStatus, query: &str) -> DeviceMatch<'a> {
    let q = query.trim().to_lowercase();
    let paired: Vec<&BtDevice> = status.devices.iter().filter(|d| d.paired).collect();
    let pick = |hits: Vec<&'a BtDevice>| match hits.len() {
        0 => None,
        1 => Some(DeviceMatch::Found(hits[0])),
        _ => Some(DeviceMatch::Ambiguous(hits.iter().map(|d| d.name.clone()).collect())),
    };
    if q.is_empty() {
        return DeviceMatch::NotFound;
    }
    let exact = paired
        .iter()
        .copied()
        .filter(|d| d.name.to_lowercase() == q || d.address.to_lowercase() == q)
        .collect();
    if let Some(m) = pick(exact) {
        return m;
    }
    let partial = paired
        .iter()
        .copied()
        .filter(|d| d.name.to_lowercase().contains(&q))
        .collect();
    if let Some(m) = pick(partial) {
        return m;
    }
    let icons: Vec<&str> = KIND_ICONS
        .iter()
        .filter(|(words, _)| q.split_whitespace().any(|w| words.contains(&w)))
        .flat_map(|(_, icons)| icons.iter().copied())
        .collect();
    let by_kind = paired
        .iter()
        .copied()
        .filter(|d| d.icon.as_deref().is_some_and(|i| icons.contains(&i)))
        .collect();
    pick(by_kind).unwrap_or(DeviceMatch::NotFound)
}

async fn device_proxy<'a>(conn: &'a Connection, device_path: &'a str) -> zbus::Result<zbus::Proxy<'a>> {
    zbus::Proxy::new(conn, BLUEZ_SERVICE, device_path, DEVICE_INTERFACE).await
}

/// Connects a paired device (`Device1.Connect`). BlueZ returns when the
/// connection is up or has failed; its errors (e.g. `org.bluez.Error.NotReady`
/// while the adapter is off) are passed through.
pub async fn connect(conn: &Connection, device_path: &str) -> zbus::Result<()> {
    device_proxy(conn, device_path)
        .await?
        .call_method("Connect", &())
        .await?;
    Ok(())
}

/// Disconnects a device (`Device1.Disconnect`). It stays paired.
pub async fn disconnect(conn: &Connection, device_path: &str) -> zbus::Result<()> {
    device_proxy(conn, device_path)
        .await?
        .call_method("Disconnect", &())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, paired: bool, icon: &str) -> BtDevice {
        BtDevice {
            path: format!("/org/bluez/hci0/{name}"),
            name: name.into(),
            address: "AA:BB:CC:DD:EE:FF".into(),
            paired,
            connected: false,
            icon: Some(icon.into()),
        }
    }

    #[test]
    fn find_device_by_name_then_kind() {
        let s = BluetoothStatus {
            schema: 1,
            adapter: None,
            devices: vec![
                dev("WH-1000XM4", true, "audio-headset"),
                dev("MX Master 3", true, "input-mouse"),
                dev("Logi M720", true, "input-mouse"),
                dev("Neighbour TV", false, "video-display"),
            ],
        };
        let name = |m: DeviceMatch| match m {
            DeviceMatch::Found(d) => d.name.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(name(find_device(&s, "wh-1000xm4")), "WH-1000XM4");
        assert_eq!(name(find_device(&s, "master")), "MX Master 3");
        assert_eq!(name(find_device(&s, "headphones")), "WH-1000XM4");
        assert_eq!(name(find_device(&s, "m720")), "Logi M720");
        assert_eq!(
            find_device(&s, "mouse"),
            DeviceMatch::Ambiguous(vec!["MX Master 3".into(), "Logi M720".into()]),
            "two mice: the user has to say which"
        );
        assert_eq!(find_device(&s, "neighbour tv"), DeviceMatch::NotFound, "unpaired");
        assert_eq!(find_device(&s, "car"), DeviceMatch::NotFound);
        assert_eq!(find_device(&s, " "), DeviceMatch::NotFound);
    }
}
