//! Mock BlueZ for tests and UI development: one adapter (hci0) with a
//! connected headset, a paired-but-disconnected mouse and an unpaired
//! nearby TV, published through an ObjectManager at "/" like bluetoothd.
//! Devices answer `Connect`/`Disconnect` like BlueZ: unpaired devices fail,
//! and with `deny` every call is refused.
//!
//! Pairing works like bluetoothd's: `Pair` asks the agent that the calling
//! connection registered with `AgentManager1.RegisterAgent`, and each device
//! uses one way of checking (see [`Check`]). `StartDiscovery` makes more
//! devices appear, one for each check, plus one that never sent a name.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zbus::message::Header;
use zbus::zvariant::{ObjectPath, OwnedObjectPath};
use zbus::{interface, Connection, ObjectServer};

pub const PIN_CODE: &str = "0000";
pub const CONFIRM_PASSKEY: u32 = 482_193;
pub const DISPLAY_PASSKEY: u32 = 13_579;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub enum BluezError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotReady(String),
    Failed(String),
    AlreadyExists(String),
    DoesNotExist(String),
    AuthenticationFailed(String),
    AuthenticationRejected(String),
    AuthenticationCanceled(String),
    InProgress(String),
}

fn denied() -> BluezError {
    BluezError::ZBus(zbus::Error::FDO(Box::new(zbus::fdo::Error::AccessDenied(
        "not authorized".into(),
    ))))
}

/// Agents by the unique bus name that registered them.
type Agents = Arc<Mutex<HashMap<String, OwnedObjectPath>>>;

pub struct AgentManager {
    agents: Agents,
}

#[interface(name = "org.bluez.AgentManager1")]
impl AgentManager {
    fn register_agent(
        &self,
        agent: ObjectPath<'_>,
        _capability: String,
        #[zbus(header)] hdr: Header<'_>,
    ) -> Result<(), BluezError> {
        let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        let mut agents = self.agents.lock().unwrap();
        if agents.contains_key(&sender) {
            return Err(BluezError::AlreadyExists("Already Exists".into()));
        }
        agents.insert(sender, agent.into());
        Ok(())
    }

    fn unregister_agent(&self, _agent: ObjectPath<'_>, #[zbus(header)] hdr: Header<'_>) -> Result<(), BluezError> {
        let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        match self.agents.lock().unwrap().remove(&sender) {
            Some(_) => Ok(()),
            None => Err(BluezError::DoesNotExist("Does Not Exist".into())),
        }
    }
}

pub struct Adapter {
    pub powered: bool,
    pub deny_power_change: bool,
    pub discovering: bool,
    deny: bool,
    agents: Agents,
}

#[interface(name = "org.bluez.Adapter1")]
impl Adapter {
    async fn start_discovery(&mut self, #[zbus(object_server)] server: &ObjectServer) -> Result<(), BluezError> {
        if self.deny {
            return Err(denied());
        }
        if !self.powered {
            return Err(BluezError::NotReady("Resource Not Ready".into()));
        }
        self.discovering = true;
        for d in discovered(self.deny, &self.agents) {
            let path = d.path();
            // A device found earlier (or forgotten and found again) stays.
            let _ = server.at(path, d).await;
        }
        Ok(())
    }

    fn stop_discovery(&mut self) -> Result<(), BluezError> {
        if !self.discovering {
            return Err(BluezError::Failed("No discovery started".into()));
        }
        self.discovering = false;
        Ok(())
    }

    async fn remove_device(
        &self,
        device: ObjectPath<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> Result<(), BluezError> {
        if self.deny {
            return Err(denied());
        }
        match server.remove::<Device, _>(&device).await {
            Ok(true) => Ok(()),
            _ => Err(BluezError::DoesNotExist("Does Not Exist".into())),
        }
    }

    #[zbus(property)]
    fn address(&self) -> String {
        "00:1A:7D:DA:71:13".into()
    }
    #[zbus(property)]
    fn alias(&self) -> String {
        "mados-vm".into()
    }
    #[zbus(property)]
    fn powered(&self) -> bool {
        self.powered
    }
    #[zbus(property)]
    fn set_powered(&mut self, value: bool) -> zbus::fdo::Result<()> {
        if self.deny_power_change {
            return Err(zbus::fdo::Error::AccessDenied("not authorized".into()));
        }
        self.powered = value;
        if !value {
            self.discovering = false;
        }
        Ok(())
    }
    #[zbus(property)]
    fn discovering(&self) -> bool {
        self.discovering
    }
}

/// How a device checks a pairing, i.e. which agent method BlueZ calls.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Check {
    /// `RequestConfirmation` with [`CONFIRM_PASSKEY`] (phones, TVs).
    Confirm,
    /// `RequestPinCode`; the device expects [`PIN_CODE`] (older car kits).
    PinCode,
    /// `DisplayPasskey` with [`DISPLAY_PASSKEY`]; the "user" types it on the
    /// device, which takes about two seconds (keyboards).
    DisplayPasskey,
    /// `RequestAuthorization` (speakers and mice without a display).
    Authorize,
}

pub struct Device {
    pub alias: &'static str,
    pub address: &'static str,
    /// What the device sent as its name; `None` for silent devices.
    pub name: Option<&'static str>,
    pub icon: &'static str,
    pub rssi: Option<i16>,
    pub check: Check,
    pub deny: bool,
    paired: AtomicBool,
    connected: AtomicBool,
    trusted: AtomicBool,
    /// 0 idle, 1 pairing, 2 pairing canceled.
    pairing: AtomicU8,
    agents: Agents,
}

impl Device {
    fn path(&self) -> String {
        format!("/org/bluez/hci0/dev_{}", self.address.replace(':', "_"))
    }

    /// Calls the pairing caller's agent; maps its refusal like bluetoothd.
    async fn ask<B>(
        &self,
        conn: &Connection,
        agent: &(String, OwnedObjectPath),
        method: &str,
        body: &B,
    ) -> Result<zbus::message::Message, BluezError>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        conn.call_method(
            Some(agent.0.as_str()),
            agent.1.as_str(),
            Some("org.bluez.Agent1"),
            method,
            body,
        )
        .await
        .map_err(|e| match e {
            zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.Canceled" => {
                BluezError::AuthenticationCanceled("Authentication Canceled".into())
            }
            _ => BluezError::AuthenticationRejected("Authentication Rejected".into()),
        })
    }

    async fn run_pairing(&self, conn: &Connection, agent: Option<(String, OwnedObjectPath)>) -> Result<(), BluezError> {
        // Without an agent BlueZ can only do "just works" pairing.
        let Some(agent) = agent else {
            return if self.check == Check::Authorize {
                Ok(())
            } else {
                Err(BluezError::AuthenticationFailed("Authentication Failed".into()))
            };
        };
        let me = ObjectPath::try_from(self.path()).unwrap();
        match self.check {
            Check::Confirm => {
                self.ask(conn, &agent, "RequestConfirmation", &(&me, CONFIRM_PASSKEY))
                    .await?;
            }
            Check::Authorize => {
                self.ask(conn, &agent, "RequestAuthorization", &(&me,)).await?;
            }
            Check::PinCode => {
                let reply = self.ask(conn, &agent, "RequestPinCode", &(&me,)).await?;
                let pin: String = reply.body().deserialize()?;
                if pin != PIN_CODE {
                    return Err(BluezError::AuthenticationFailed("Authentication Failed".into()));
                }
            }
            Check::DisplayPasskey => {
                for entered in 0..=6u16 {
                    self.ask(conn, &agent, "DisplayPasskey", &(&me, DISPLAY_PASSKEY, entered))
                        .await?;
                    for _ in 0..3 {
                        if self.pairing.load(Ordering::SeqCst) == 2 {
                            let _ = self.ask(conn, &agent, "Cancel", &()).await;
                            return Err(BluezError::AuthenticationCanceled("Authentication Canceled".into()));
                        }
                        blocking::unblock(|| std::thread::sleep(Duration::from_millis(100))).await;
                    }
                }
            }
        }
        if self.pairing.load(Ordering::SeqCst) == 2 {
            return Err(BluezError::AuthenticationCanceled("Authentication Canceled".into()));
        }
        Ok(())
    }
}

#[interface(name = "org.bluez.Device1")]
impl Device {
    async fn connect(&self) -> zbus::fdo::Result<()> {
        if self.deny {
            return Err(zbus::fdo::Error::AccessDenied("not authorized".into()));
        }
        if !self.paired.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("Page Timeout".into()));
        }
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn disconnect(&self) -> zbus::fdo::Result<()> {
        if self.deny {
            return Err(zbus::fdo::Error::AccessDenied("not authorized".into()));
        }
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }
    async fn pair(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(), BluezError> {
        if self.deny {
            return Err(denied());
        }
        if self.paired.load(Ordering::SeqCst) {
            return Err(BluezError::AlreadyExists("Already Exists".into()));
        }
        if self
            .pairing
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(BluezError::InProgress("In Progress".into()));
        }
        let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        let agent = self.agents.lock().unwrap().get(&sender).cloned().map(|p| (sender, p));
        let result = self.run_pairing(conn, agent).await;
        self.pairing.store(0, Ordering::SeqCst);
        if result.is_ok() {
            self.paired.store(true, Ordering::SeqCst);
        }
        result
    }
    fn cancel_pairing(&self) -> Result<(), BluezError> {
        match self.pairing.compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => Ok(()),
            Err(_) => Err(BluezError::DoesNotExist("Does Not Exist".into())),
        }
    }
    #[zbus(property)]
    fn alias(&self) -> String {
        self.alias.into()
    }
    #[zbus(property)]
    fn name(&self) -> zbus::fdo::Result<String> {
        self.name
            .map(String::from)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("No such property 'Name'".into()))
    }
    #[zbus(property)]
    fn address(&self) -> String {
        self.address.into()
    }
    #[zbus(property)]
    fn paired(&self) -> bool {
        self.paired.load(Ordering::SeqCst)
    }
    #[zbus(property)]
    fn connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    #[zbus(property)]
    fn trusted(&self) -> bool {
        self.trusted.load(Ordering::SeqCst)
    }
    #[zbus(property)]
    fn set_trusted(&self, value: bool) {
        self.trusted.store(value, Ordering::SeqCst);
    }
    #[zbus(property, name = "RSSI")]
    fn rssi(&self) -> zbus::fdo::Result<i16> {
        self.rssi
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("No such property 'RSSI'".into()))
    }
    #[zbus(property)]
    fn icon(&self) -> String {
        self.icon.into()
    }
    #[zbus(property)]
    fn adapter(&self) -> OwnedObjectPath {
        ObjectPath::try_from("/org/bluez/hci0").unwrap().into()
    }
}

#[allow(clippy::too_many_arguments)]
fn device(
    alias: &'static str,
    address: &'static str,
    named: bool,
    paired: bool,
    connected: bool,
    icon: &'static str,
    rssi: Option<i16>,
    check: Check,
    deny: bool,
    agents: &Agents,
) -> Device {
    Device {
        alias,
        address,
        name: named.then_some(alias),
        icon,
        rssi,
        check,
        deny,
        paired: AtomicBool::new(paired),
        connected: AtomicBool::new(connected),
        trusted: AtomicBool::new(paired),
        pairing: AtomicU8::new(0),
        agents: agents.clone(),
    }
}

/// Devices that answer a search.
fn discovered(deny: bool, agents: &Agents) -> Vec<Device> {
    vec![
        device(
            "MX Keys",
            "AA:BB:CC:DD:EE:04",
            true,
            false,
            false,
            "input-keyboard",
            Some(-48),
            Check::DisplayPasskey,
            deny,
            agents,
        ),
        device(
            "Car Audio",
            "AA:BB:CC:DD:EE:05",
            true,
            false,
            false,
            "audio-card",
            Some(-71),
            Check::PinCode,
            deny,
            agents,
        ),
        device(
            "Flip 6",
            "AA:BB:CC:DD:EE:06",
            true,
            false,
            false,
            "audio-speakers",
            Some(-60),
            Check::Authorize,
            deny,
            agents,
        ),
        // Never sent a name; BlueZ makes the alias up from the address.
        device(
            "12-34-56-78-9A-BC",
            "12:34:56:78:9A:BC",
            false,
            false,
            false,
            "",
            Some(-80),
            Check::Authorize,
            deny,
            agents,
        ),
    ]
}

/// Serves the mock on the bus at `address` under the name `org.bluez`.
pub async fn serve(address: &str, deny: bool) -> zbus::Connection {
    let agents = Agents::default();
    let mut builder = zbus::connection::Builder::address(address)
        .unwrap()
        .name(mados_api::bluetooth::BLUEZ_SERVICE)
        .unwrap()
        .serve_at("/", zbus::fdo::ObjectManager)
        .unwrap()
        .serve_at("/org/bluez", AgentManager { agents: agents.clone() })
        .unwrap()
        .serve_at(
            "/org/bluez/hci0",
            Adapter {
                powered: true,
                deny_power_change: deny,
                discovering: false,
                deny,
                agents: agents.clone(),
            },
        )
        .unwrap();
    let known = [
        device(
            "Headphones",
            "AA:BB:CC:DD:EE:01",
            true,
            true,
            true,
            "audio-headset",
            None,
            Check::Authorize,
            deny,
            &agents,
        ),
        device(
            "Mouse",
            "AA:BB:CC:DD:EE:02",
            true,
            true,
            false,
            "input-mouse",
            None,
            Check::Authorize,
            deny,
            &agents,
        ),
        device(
            "Neighbour TV",
            "AA:BB:CC:DD:EE:03",
            true,
            false,
            false,
            "video-display",
            Some(-66),
            Check::Confirm,
            deny,
            &agents,
        ),
    ];
    for d in known {
        builder = builder.serve_at(d.path(), d).unwrap();
    }
    builder.build().await.unwrap()
}
