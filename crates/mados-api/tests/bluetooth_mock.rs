//! bluetooth::status / set_powered against a mock BlueZ on a private bus.

use mados_api::bluetooth;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

mod common;
use common::mock_bluez;

struct PrivateBus(Child, String);

impl PrivateBus {
    fn start() -> Option<Self> {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
        Some(Self(child, line.trim().to_string()))
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn client(bus: &PrivateBus) -> zbus::Connection {
    zbus::connection::Builder::address(bus.1.as_str())
        .unwrap()
        .build()
        .await
        .unwrap()
}

#[test]
fn reads_adapter_and_devices_and_powers_off() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        let s = bluetooth::status(&conn).await.unwrap();
        let a = s.adapter.clone().expect("adapter");
        assert_eq!(
            (a.name.as_str(), a.address.as_str(), a.powered),
            ("mados-vm", "00:1A:7D:DA:71:13", true)
        );
        let names: Vec<&str> = s.devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            ["Headphones", "Mouse"],
            "unpaired devices hidden; connected first"
        );
        assert!(s.devices[0].connected && s.devices[0].paired);
        assert_eq!(s.devices[0].icon.as_deref(), Some("audio-headset"));
        assert!(!s.devices[1].connected);

        assert!(bluetooth::set_powered(&conn, false).await.unwrap());
        let conn2 = client(&bus).await;
        assert!(!bluetooth::status(&conn2).await.unwrap().adapter.unwrap().powered);
    });
}

#[test]
fn refusal_and_missing_service() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let conn = client(&bus).await;
        assert!(
            bluetooth::status(&conn).await.is_err(),
            "no bluetoothd -> error, not a fake status"
        );
        let _server = mock_bluez::serve(&bus.1, true).await;
        let err = bluetooth::set_powered(&conn, false).await.expect_err("refused");
        assert!(err.to_string().contains("not authorized"), "{err}");
    });
}

#[test]
fn connects_and_disconnects_paired_devices() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        let s = bluetooth::status(&conn).await.unwrap();
        let bluetooth::DeviceMatch::Found(mouse) = bluetooth::find_device(&s, "mouse") else {
            panic!("mouse not found");
        };
        assert_eq!(mouse.path, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02");
        bluetooth::connect(&conn, &mouse.path).await.unwrap();
        bluetooth::disconnect(&conn, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01")
            .await
            .unwrap();
        let after = bluetooth::status(&conn).await.unwrap();
        let state: Vec<(&str, bool)> = after.devices.iter().map(|d| (d.name.as_str(), d.connected)).collect();
        assert_eq!(state, [("Mouse", true), ("Headphones", false)]);
        assert!(
            bluetooth::connect(&conn, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_03")
                .await
                .is_err(),
            "an unpaired device does not connect"
        );
    });
}

#[test]
fn connect_refused() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, true).await;
        let conn = client(&bus).await;
        let err = bluetooth::connect(&conn, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02")
            .await
            .expect_err("refused");
        assert!(err.to_string().contains("not authorized"), "{err}");
    });
}

/// An agent that answers every request with `answer` and records what BlueZ asked.
fn answering_agent(
    answer: impl Fn(&bluetooth::PairingRequest) -> Option<bluetooth::PairingAnswer> + Send + Sync + 'static,
) -> (
    bluetooth::Agent,
    std::sync::Arc<std::sync::Mutex<Vec<bluetooth::PairingRequest>>>,
) {
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let agent = bluetooth::Agent::new(move |prompt| {
        log.lock().unwrap().push(prompt.request.clone());
        if let Some(a) = answer(&prompt.request) {
            prompt.answer(a);
        }
        // A prompt dropped unanswered cancels the request.
    });
    (agent, asked)
}

const TV: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_03";
const KEYBOARD: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_04";
const CAR: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_05";
const SPEAKER: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_06";

#[test]
fn discovery_lists_named_nearby_devices() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        let before = bluetooth::status(&conn).await.unwrap();
        let names: Vec<&str> = before.nearby.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Neighbour TV"], "unpaired devices are listed as nearby");
        assert!(!before.adapter.as_ref().unwrap().discovering);

        bluetooth::start_discovery(&conn, "/org/bluez/hci0").await.unwrap();
        let s = bluetooth::status(&conn).await.unwrap();
        assert!(s.adapter.as_ref().unwrap().discovering);
        let nearby: Vec<(&str, Option<i16>)> = s.nearby.iter().map(|d| (d.name.as_str(), d.rssi)).collect();
        assert_eq!(
            nearby,
            [
                ("MX Keys", Some(-48)),
                ("Flip 6", Some(-60)),
                ("Neighbour TV", Some(-66)),
                ("Car Audio", Some(-71))
            ],
            "strongest first; the nameless device is left out"
        );
        assert_eq!(s.devices.len(), 2, "paired list unchanged");

        bluetooth::stop_discovery(&conn, "/org/bluez/hci0").await.unwrap();
        bluetooth::stop_discovery(&conn, "/org/bluez/hci0")
            .await
            .expect("stopping twice is not an error");
        assert!(!bluetooth::status(&conn).await.unwrap().adapter.unwrap().discovering);

        bluetooth::set_powered(&conn, false).await.unwrap();
        let err = bluetooth::start_discovery(&conn, "/org/bluez/hci0")
            .await
            .expect_err("adapter off");
        assert!(err.to_string().contains("NotReady"), "{err}");
    });
}

#[test]
fn pairs_with_each_kind_of_check() {
    use bluetooth::{PairingAnswer, PairingRequest};
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        let (agent, asked) = answering_agent(|r| match r {
            PairingRequest::Confirm(_) | PairingRequest::Authorize => Some(PairingAnswer::Accept),
            PairingRequest::PinCode => Some(PairingAnswer::PinCode(mock_bluez::PIN_CODE.into())),
            _ => None,
        });
        bluetooth::register_agent(&conn, agent).await.unwrap();
        let (again, _) = answering_agent(|_| None);
        bluetooth::register_agent(&conn, again)
            .await
            .expect("registering twice is harmless");
        bluetooth::start_discovery(&conn, "/org/bluez/hci0").await.unwrap();

        bluetooth::pair(&conn, TV).await.unwrap();
        bluetooth::pair(&conn, CAR).await.unwrap();
        bluetooth::pair(&conn, SPEAKER).await.unwrap();
        bluetooth::pair(&conn, KEYBOARD).await.unwrap();
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked[0], PairingRequest::Confirm(mock_bluez::CONFIRM_PASSKEY));
        assert_eq!(asked[1], PairingRequest::PinCode);
        assert_eq!(asked[2], PairingRequest::Authorize);
        assert_eq!(
            asked[3],
            PairingRequest::DisplayPasskey {
                passkey: mock_bluez::DISPLAY_PASSKEY,
                entered: 0
            }
        );
        assert_eq!(
            asked.last(),
            Some(&PairingRequest::DisplayPasskey {
                passkey: mock_bluez::DISPLAY_PASSKEY,
                entered: 6
            })
        );
        assert_eq!(bluetooth::format_passkey(mock_bluez::DISPLAY_PASSKEY), "013579");

        let s = bluetooth::status(&conn).await.unwrap();
        let paired: Vec<&str> = s.devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            paired,
            ["Headphones", "Car Audio", "Flip 6", "MX Keys", "Mouse", "Neighbour TV"]
        );
        assert!(s.nearby.is_empty());
        let trusted: bool = zbus::Proxy::new(&conn, "org.bluez", TV, "org.bluez.Device1")
            .await
            .unwrap()
            .get_property("Trusted")
            .await
            .unwrap();
        assert!(trusted, "paired devices are trusted so they can reconnect");
        bluetooth::connect(&conn, TV).await.unwrap();
    });
}

#[test]
fn refused_wrong_or_canceled_pairing_fails() {
    use bluetooth::{PairingAnswer, PairingRequest};
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        let (agent, _) = answering_agent(|r| match r {
            PairingRequest::Confirm(_) => Some(PairingAnswer::Reject),
            PairingRequest::PinCode => Some(PairingAnswer::PinCode("1234".into())),
            // Authorization: dropped unanswered, like a closed dialog.
            _ => None,
        });
        bluetooth::register_agent(&conn, agent).await.unwrap();
        bluetooth::start_discovery(&conn, "/org/bluez/hci0").await.unwrap();

        let err = bluetooth::pair(&conn, TV).await.expect_err("rejected");
        assert!(err.to_string().contains("AuthenticationRejected"), "{err}");
        let err = bluetooth::pair(&conn, CAR).await.expect_err("wrong PIN");
        assert!(err.to_string().contains("AuthenticationFailed"), "{err}");
        let err = bluetooth::pair(&conn, SPEAKER).await.expect_err("dialog closed");
        assert!(err.to_string().contains("AuthenticationCanceled"), "{err}");

        // The keyboard waits for typing; cancel it from a second connection
        // like the Cancel button does while the first one waits in Pair.
        let pairing = {
            let conn = conn.clone();
            std::thread::spawn(move || zbus::block_on(bluetooth::pair(&conn, KEYBOARD)))
        };
        let canceler = client(&bus).await;
        let mut canceled = false;
        for _ in 0..50 {
            if bluetooth::cancel_pairing(&canceler, KEYBOARD).await.is_ok() {
                canceled = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(canceled);
        let err = pairing.join().unwrap().expect_err("canceled");
        assert!(err.to_string().contains("AuthenticationCanceled"), "{err}");

        let s = bluetooth::status(&conn).await.unwrap();
        assert_eq!(s.devices.len(), 2, "nothing got paired");
        assert_eq!(s.nearby.len(), 4);
    });
}

#[test]
fn forgets_a_device() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_bluez::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        bluetooth::forget(&conn, "/org/bluez/hci0", "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02")
            .await
            .unwrap();
        let s = bluetooth::status(&conn).await.unwrap();
        let names: Vec<&str> = s.devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Headphones"]);
        assert!(
            bluetooth::forget(&conn, "/org/bluez/hci0", "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02")
                .await
                .is_err(),
            "already gone"
        );
    });
}
