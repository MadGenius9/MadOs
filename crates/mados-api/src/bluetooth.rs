//! BlueZ client (upstream `org.bluez`, system bus).
//!
//! Like NetworkManager, BlueZ is used directly: its D-Bus policy and agent
//! model govern what callers may do. This is the single MadOS client for it,
//! shared by Settings and the assistant.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::Connection;

pub const BLUEZ_SERVICE: &str = "org.bluez";
pub const ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
pub const DEVICE_INTERFACE: &str = "org.bluez.Device1";
pub const AGENT_MANAGER_PATH: &str = "/org/bluez";
pub const AGENT_MANAGER_INTERFACE: &str = "org.bluez.AgentManager1";
/// Where a client serves its pairing agent (`org.bluez.Agent1`).
pub const AGENT_PATH: &str = "/org/mados/BluetoothAgent";

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Adapter {
    pub path: String,
    pub name: String,
    pub address: String,
    pub powered: bool,
    /// The adapter is searching for nearby devices.
    #[serde(default)]
    pub discovering: bool,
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
    /// Signal strength (dBm) from the last discovery, if the device answered.
    #[serde(default)]
    pub rssi: Option<i16>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct BluetoothStatus {
    pub schema: u32,
    /// First adapter (sorted by object path); `None` when there is none.
    pub adapter: Option<Adapter>,
    /// Paired or connected devices of that adapter.
    pub devices: Vec<BtDevice>,
    /// Named devices nearby that are not paired (found by discovery),
    /// strongest signal first.
    #[serde(default)]
    pub nearby: Vec<BtDevice>,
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

fn prop_i16(p: &Props, key: &str) -> Option<i16> {
    match p.get(key).map(|v| &**v) {
        Some(Value::I16(n)) => Some(*n),
        _ => None,
    }
}

fn device_from_props(path: &str, p: &Props) -> BtDevice {
    let address = prop_str(p, "Address").unwrap_or_default();
    BtDevice {
        path: path.to_string(),
        name: prop_str(p, "Alias")
            .or_else(|| prop_str(p, "Name"))
            .unwrap_or_else(|| address.clone()),
        address,
        paired: prop_bool(p, "Paired"),
        connected: prop_bool(p, "Connected"),
        icon: prop_str(p, "Icon"),
        rssi: prop_i16(p, "RSSI"),
    }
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
    let of_adapter: Vec<(&String, &Props)> = objects
        .iter()
        .filter_map(|(path, ifaces)| ifaces.get(DEVICE_INTERFACE).map(|p| (path, p)))
        .filter(|(_, p)| prop_str(p, "Adapter").as_deref() == Some(apath.as_str()))
        .collect();
    let mut devices: Vec<BtDevice> = of_adapter
        .iter()
        .filter(|(_, p)| prop_bool(p, "Paired") || prop_bool(p, "Connected"))
        .map(|(path, p)| device_from_props(path, p))
        .collect();
    devices.sort_by(|a, b| (!a.connected, &a.name).cmp(&(!b.connected, &b.name)));
    // BlueZ makes up an alias from the address for devices that never sent
    // a name; those are noise in a list meant for people, so only named
    // devices are offered for pairing.
    let mut nearby: Vec<BtDevice> = of_adapter
        .iter()
        .filter(|(_, p)| !prop_bool(p, "Paired") && !prop_bool(p, "Connected"))
        .filter(|(_, p)| prop_str(p, "Name").is_some_and(|n| !n.trim().is_empty()))
        .map(|(path, p)| device_from_props(path, p))
        .collect();
    nearby.sort_by(|a, b| (std::cmp::Reverse(a.rssi), &a.name).cmp(&(std::cmp::Reverse(b.rssi), &b.name)));
    BluetoothStatus {
        schema: 1,
        adapter: Some(Adapter {
            path: apath.to_string(),
            name: prop_str(aprops, "Alias")
                .or_else(|| prop_str(aprops, "Name"))
                .unwrap_or_default(),
            address: prop_str(aprops, "Address").unwrap_or_default(),
            powered: prop_bool(aprops, "Powered"),
            discovering: prop_bool(aprops, "Discovering"),
        }),
        devices,
        nearby,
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

async fn adapter_proxy<'a>(conn: &'a Connection, adapter_path: &'a str) -> zbus::Result<zbus::Proxy<'a>> {
    zbus::Proxy::new(conn, BLUEZ_SERVICE, adapter_path, ADAPTER_INTERFACE).await
}

/// Starts searching for nearby devices (`Adapter1.StartDiscovery`). BlueZ
/// ties the search to this connection: it ends on [`stop_discovery`] or when
/// the connection closes. Found devices appear in [`BluetoothStatus::nearby`].
pub async fn start_discovery(conn: &Connection, adapter_path: &str) -> zbus::Result<()> {
    adapter_proxy(conn, adapter_path)
        .await?
        .call_method("StartDiscovery", &())
        .await?;
    Ok(())
}

/// Ends this connection's search. BlueZ answers `NotReady`/`Failed` when
/// none is running (e.g. the adapter was switched off), which is not an error
/// for the caller.
pub async fn stop_discovery(conn: &Connection, adapter_path: &str) -> zbus::Result<()> {
    match adapter_proxy(conn, adapter_path)
        .await?
        .call_method("StopDiscovery", &())
        .await
    {
        Ok(_) => Ok(()),
        Err(zbus::Error::MethodError(name, _, _))
            if matches!(name.as_str(), "org.bluez.Error.NotReady" | "org.bluez.Error.Failed") =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Pairs with a device (`Device1.Pair`), then marks it trusted so that it
/// may reconnect by itself later, as desktop Bluetooth settings do.
///
/// BlueZ asks the agent registered by this connection (see [`Agent`] and
/// [`register_agent`]) for PIN codes and confirmations; without one it uses
/// the desktop's default agent. The call returns when pairing is done or has
/// failed (`org.bluez.Error.AuthenticationFailed`, `…Canceled`, …).
pub async fn pair(conn: &Connection, device_path: &str) -> zbus::Result<()> {
    device_proxy(conn, device_path).await?.call_method("Pair", &()).await?;
    set_trusted(conn, device_path, true).await
}

/// Stops a pairing that [`pair`] started.
pub async fn cancel_pairing(conn: &Connection, device_path: &str) -> zbus::Result<()> {
    device_proxy(conn, device_path)
        .await?
        .call_method("CancelPairing", &())
        .await?;
    Ok(())
}

async fn set_trusted(conn: &Connection, device_path: &str, trusted: bool) -> zbus::Result<()> {
    zbus::fdo::PropertiesProxy::builder(conn)
        .destination(BLUEZ_SERVICE)?
        .path(device_path)?
        .build()
        .await?
        .set(
            DEVICE_INTERFACE.try_into().expect("valid interface name"),
            "Trusted",
            Value::from(trusted),
        )
        .await?;
    Ok(())
}

/// Forgets a device (`Adapter1.RemoveDevice`): BlueZ disconnects it and
/// deletes its pairing keys. It must be paired again to be used.
pub async fn forget(conn: &Connection, adapter_path: &str, device_path: &str) -> zbus::Result<()> {
    let device = zbus::zvariant::ObjectPath::try_from(device_path)?;
    adapter_proxy(conn, adapter_path)
        .await?
        .call_method("RemoveDevice", &(device,))
        .await?;
    Ok(())
}

/// What BlueZ asks the user during pairing.
#[derive(Debug, Clone, PartialEq)]
pub enum PairingRequest {
    /// Type the PIN code the device expects (legacy pairing, e.g. car kits).
    /// Answer with [`PairingAnswer::PinCode`].
    PinCode,
    /// Type the 6-digit passkey the device shows. Answer with [`PairingAnswer::Passkey`].
    Passkey,
    /// Check that the device shows the same 6-digit number. Answer Accept or Reject.
    Confirm(u32),
    /// Allow a device that offers no code check (e.g. a mouse) to pair. Accept or Reject.
    Authorize,
    /// Type this PIN code on the device. No answer is expected.
    DisplayPinCode(String),
    /// Type this passkey on the device (a keyboard); `entered` digits typed so
    /// far. No answer is expected; BlueZ sends it again as keys are pressed.
    DisplayPasskey { passkey: u32, entered: u16 },
    /// BlueZ withdrew its last request (the device gave up or timed out).
    Cancel,
}

/// The user's answer to a [`PairingRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum PairingAnswer {
    PinCode(String),
    Passkey(u32),
    Accept,
    Reject,
}

/// One request from BlueZ, with the device it concerns.
pub struct PairingPrompt {
    /// BlueZ object path of the device.
    pub device: String,
    pub request: PairingRequest,
    reply: Option<async_channel::Sender<PairingAnswer>>,
}

impl PairingPrompt {
    /// Whether BlueZ waits for an answer to this request.
    pub fn needs_answer(&self) -> bool {
        self.reply.is_some()
    }

    /// Sends the user's answer. Dropping the prompt unanswered cancels the request.
    pub fn answer(self, answer: PairingAnswer) {
        if let Some(tx) = self.reply {
            let _ = tx.try_send(answer);
        }
    }
}

/// Formats a passkey the way devices show it: six digits, zero-padded.
pub fn format_passkey(passkey: u32) -> String {
    format!("{passkey:06}")
}

/// Checks a PIN code typed by the user: BlueZ accepts 1 to 16 characters.
pub fn parse_pin_code(text: &str) -> Result<String, &'static str> {
    let pin = text.trim();
    match pin.chars().count() {
        0 => Err("Enter the PIN code."),
        1..=16 => Ok(pin.to_string()),
        _ => Err("A PIN code has at most 16 characters."),
    }
}

/// Checks a passkey typed by the user: a number from 0 to 999999.
pub fn parse_passkey(text: &str) -> Result<u32, &'static str> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err("Enter the 6-digit passkey.");
    }
    digits.parse().map_err(|_| "Enter the 6-digit passkey.")
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    Canceled(String),
}

/// A pairing agent (`org.bluez.Agent1`) that hands BlueZ's requests to a
/// callback, for a user interface to answer.
///
/// BlueZ sends a pairing to the agent of the connection that called
/// `Device1.Pair`, so serving this on the caller's connection keeps prompts
/// for pairings the user started in that app, while the desktop's default
/// agent keeps handling pairings started elsewhere.
pub struct Agent {
    on_prompt: Box<dyn Fn(PairingPrompt) + Send + Sync>,
}

impl Agent {
    pub fn new(on_prompt: impl Fn(PairingPrompt) + Send + Sync + 'static) -> Self {
        Self {
            on_prompt: Box::new(on_prompt),
        }
    }

    fn notify(&self, device: &ObjectPath<'_>, request: PairingRequest) {
        (self.on_prompt)(PairingPrompt {
            device: device.to_string(),
            request,
            reply: None,
        });
    }

    async fn ask(&self, device: &ObjectPath<'_>, request: PairingRequest) -> Result<PairingAnswer, AgentError> {
        let (tx, rx) = async_channel::bounded(1);
        (self.on_prompt)(PairingPrompt {
            device: device.to_string(),
            request,
            reply: Some(tx),
        });
        match rx.recv().await {
            Ok(PairingAnswer::Reject) => Err(AgentError::Rejected("rejected by the user".into())),
            Ok(answer) => Ok(answer),
            Err(_) => Err(AgentError::Canceled("canceled by the user".into())),
        }
    }

    async fn ask_accept(&self, device: &ObjectPath<'_>, request: PairingRequest) -> Result<(), AgentError> {
        match self.ask(device, request).await? {
            PairingAnswer::Accept => Ok(()),
            _ => Err(AgentError::Rejected("unexpected answer".into())),
        }
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}

    async fn request_pin_code(&self, device: ObjectPath<'_>) -> Result<String, AgentError> {
        match self.ask(&device, PairingRequest::PinCode).await? {
            PairingAnswer::PinCode(pin) => Ok(pin),
            _ => Err(AgentError::Rejected("unexpected answer".into())),
        }
    }

    fn display_pin_code(&self, device: ObjectPath<'_>, pincode: String) {
        self.notify(&device, PairingRequest::DisplayPinCode(pincode));
    }

    async fn request_passkey(&self, device: ObjectPath<'_>) -> Result<u32, AgentError> {
        match self.ask(&device, PairingRequest::Passkey).await? {
            PairingAnswer::Passkey(key) => Ok(key),
            _ => Err(AgentError::Rejected("unexpected answer".into())),
        }
    }

    fn display_passkey(&self, device: ObjectPath<'_>, passkey: u32, entered: u16) {
        self.notify(&device, PairingRequest::DisplayPasskey { passkey, entered });
    }

    async fn request_confirmation(&self, device: ObjectPath<'_>, passkey: u32) -> Result<(), AgentError> {
        self.ask_accept(&device, PairingRequest::Confirm(passkey)).await
    }

    async fn request_authorization(&self, device: ObjectPath<'_>) -> Result<(), AgentError> {
        self.ask_accept(&device, PairingRequest::Authorize).await
    }

    /// Services of a device this agent is pairing (e.g. HID during a
    /// keyboard pairing). The user already chose to pair it, so no prompt.
    fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: String) {}

    fn cancel(&self) {
        (self.on_prompt)(PairingPrompt {
            device: String::new(),
            request: PairingRequest::Cancel,
            reply: None,
        });
    }
}

/// Serves `agent` on `conn` at [`AGENT_PATH`] and registers it with BlueZ
/// (not as the default agent). Registering again on the same connection is
/// harmless, so this can run before every pairing: it also recovers after
/// bluetoothd restarts.
pub async fn register_agent(conn: &Connection, agent: Agent) -> zbus::Result<()> {
    // `at` keeps an agent that is already served.
    conn.object_server().at(AGENT_PATH, agent).await?;
    let path = ObjectPath::try_from(AGENT_PATH)?;
    let manager = zbus::Proxy::new(conn, BLUEZ_SERVICE, AGENT_MANAGER_PATH, AGENT_MANAGER_INTERFACE).await?;
    match manager.call_method("RegisterAgent", &(path, "KeyboardDisplay")).await {
        Ok(_) => Ok(()),
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.AlreadyExists" => Ok(()),
        Err(e) => Err(e),
    }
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
            rssi: None,
        }
    }

    #[test]
    fn find_device_by_name_then_kind() {
        let s = BluetoothStatus {
            schema: 1,
            adapter: None,
            nearby: vec![],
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

    #[test]
    fn pairing_input_checks() {
        assert_eq!(format_passkey(4821), "004821");
        assert_eq!(parse_passkey(" 004 821 "), Ok(4821));
        assert_eq!(parse_passkey("999999"), Ok(999_999));
        assert!(parse_passkey("1234567").is_err());
        assert!(parse_passkey("12ab56").is_err());
        assert!(parse_passkey("").is_err());
        assert_eq!(parse_pin_code(" 0000 "), Ok("0000".into()));
        assert!(parse_pin_code("").is_err());
        assert!(parse_pin_code(&"1".repeat(17)).is_err());
    }
}
