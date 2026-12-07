//! network::status / set_wifi_enabled against a mock NetworkManager on a
//! private bus (same object paths, interfaces and property names as the real one).

use mados_api::network::{self, WifiSecurity};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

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

mod common;
use common::mock_nm;

async fn client(bus: &PrivateBus) -> zbus::Connection {
    zbus::connection::Builder::address(bus.1.as_str())
        .unwrap()
        .build()
        .await
        .unwrap()
}

#[test]
fn reads_status_and_toggles_wifi() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_nm::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        let s = network::status(&conn).await.unwrap();
        assert_eq!(s.state, "connected");
        assert_eq!(s.connectivity, "full");
        assert!(s.wifi_enabled && s.wifi_hardware_enabled);
        assert_eq!(s.devices.len(), 2, "loopback must be hidden: {:?}", s.devices);
        let eth = &s.devices[0];
        assert_eq!(eth.interface, "enp1s0");
        assert_eq!(eth.kind, "ethernet");
        assert!(eth.connected);
        assert_eq!(eth.connection.as_deref(), Some("Wired connection 1"));
        assert_eq!(eth.ipv4, vec!["10.0.2.15/24".to_string()]);
        let wifi = &s.devices[1];
        assert_eq!(
            (wifi.kind.as_str(), wifi.state.as_str(), wifi.connected),
            ("wifi", "disconnected", false)
        );
        assert!(wifi.ipv4.is_empty() && wifi.connection.is_none());
        assert!(s.has_wifi_device());

        network::set_wifi_enabled(&conn, false).await.unwrap();
        // Fresh connection: no cached property values.
        let conn2 = client(&bus).await;
        assert!(!network::status(&conn2).await.unwrap().wifi_enabled);
    });
}

#[test]
fn wifi_change_refusal_is_reported() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _server = mock_nm::serve(&bus.1, true).await;
        let conn = client(&bus).await;
        let err = network::set_wifi_enabled(&conn, false)
            .await
            .expect_err("must be refused");
        assert!(err.to_string().contains("not authorized"), "{err}");
        assert!(network::status(&conn).await.unwrap().wifi_enabled);
    });
}

#[test]
fn lists_wifi_networks() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let (_server, state) = mock_nm::serve_with_state(&bus.1, false).await;
        let conn = client(&bus).await;
        assert!(network::request_wifi_scan(&conn).await.unwrap());
        assert_eq!(state.lock().unwrap().scans, 1);
        let scan = network::wifi_networks(&conn).await.unwrap();
        assert_eq!(scan.interface.as_deref(), Some("wlp2s0"));
        let names: Vec<&str> = scan.networks.iter().map(|n| n.ssid.as_str()).collect();
        // Strongest first, one entry per SSID, hidden network left out.
        assert_eq!(names, ["HomeNet", "CorpNet", "CoffeeShop", "Neighbor WPA3"]);
        let home = &scan.networks[0];
        assert_eq!(
            (
                home.strength,
                home.frequency_mhz,
                home.security,
                home.saved,
                home.active
            ),
            (82, 5180, WifiSecurity::WpaPsk, true, false)
        );
        let sec: Vec<WifiSecurity> = scan.networks.iter().map(|n| n.security).collect();
        assert_eq!(
            sec,
            [
                WifiSecurity::WpaPsk,
                WifiSecurity::Enterprise,
                WifiSecurity::Open,
                WifiSecurity::Sae
            ]
        );
        assert!(scan.networks[1..].iter().all(|n| !n.saved));
    });
}

async fn wait(conn: &zbus::Connection, attempt: &network::WifiAttempt) -> Option<u32> {
    network::activation_state(conn, &attempt.active_connection)
        .await
        .unwrap()
}

#[test]
fn joins_open_saved_and_protected_networks() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let (_server, state) = mock_nm::serve_with_state(&bus.1, false).await;
        let conn = client(&bus).await;
        let profiles = || state.lock().unwrap().profiles.len();
        assert_eq!(profiles(), 2);

        // Saved network: its stored password is used, nothing new is saved.
        let a = network::connect_wifi(&conn, "HomeNet", None).await.unwrap();
        assert!(a.created_profile.is_none() && a.saved_profile.is_some());
        assert_eq!(wait(&conn, &a).await, Some(network::ACTIVE_STATE_ACTIVATED));
        assert_eq!(profiles(), 2);

        // Open network: a profile without security settings.
        let a = network::connect_wifi(&conn, "CoffeeShop", None).await.unwrap();
        assert_eq!(wait(&conn, &a).await, Some(network::ACTIVE_STATE_ACTIVATED));
        assert_eq!(profiles(), 3);
        assert!(!state.lock().unwrap().profiles[2]
            .1
            .contains_key("802-11-wireless-security"));

        // WPA3 network: refused without a password, before NetworkManager is asked.
        let err = network::connect_wifi(&conn, "Neighbor WPA3", None).await.unwrap_err();
        assert!(err.to_string().contains("needs a password"), "{err}");
        assert_eq!(profiles(), 3);

        // Wrong password: the attempt fails and its profile can be removed.
        let a = network::connect_wifi(&conn, "Neighbor WPA3", Some("wrong one"))
            .await
            .unwrap();
        assert_eq!(wait(&conn, &a).await, None, "failed activations disappear");
        network::forget_profile(&conn, a.created_profile.as_ref().unwrap())
            .await
            .unwrap();
        assert_eq!(profiles(), 3);

        // Right password: saved with key-mgmt "sae".
        let a = network::connect_wifi(&conn, "Neighbor WPA3", Some(mock_nm::PASSWORD))
            .await
            .unwrap();
        assert_eq!(wait(&conn, &a).await, Some(network::ACTIVE_STATE_ACTIVATED));
        let st = state.lock().unwrap();
        let sec = &st.profiles.last().unwrap().1["802-11-wireless-security"];
        assert_eq!(String::try_from(sec["key-mgmt"].try_clone().unwrap()).unwrap(), "sae");
    });
}

#[test]
fn new_password_replaces_a_saved_one() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let (_server, state) = mock_nm::serve_with_state(&bus.1, false).await;
        let conn = client(&bus).await;
        let a = network::connect_wifi(&conn, "HomeNet", Some("old password"))
            .await
            .unwrap();
        assert_eq!(wait(&conn, &a).await, None);
        let a = network::connect_wifi(&conn, "HomeNet", Some(mock_nm::PASSWORD))
            .await
            .unwrap();
        assert_eq!(wait(&conn, &a).await, Some(network::ACTIVE_STATE_ACTIVATED));
        let st = state.lock().unwrap();
        assert_eq!(st.profiles.len(), 2, "the saved profile is updated, not duplicated");
        let home = &st.profiles[1].1;
        assert!(home.contains_key("connection") && home.contains_key("802-11-wireless"));
    });
}

#[test]
fn unsupported_or_refused_joins_are_reported() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let (_server, state) = mock_nm::serve_with_state(&bus.1, true).await;
        let conn = client(&bus).await;
        let err = network::connect_wifi(&conn, "CorpNet", Some("x")).await.unwrap_err();
        assert!(err.to_string().contains("Enterprise"), "{err}");
        let err = network::connect_wifi(&conn, "Nowhere", None).await.unwrap_err();
        assert!(err.to_string().contains("not in range"), "{err}");
        let err = network::connect_wifi(&conn, "HomeNet", Some("short"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("8 to 63"), "{err}");
        let err = network::connect_wifi(&conn, "CoffeeShop", None).await.unwrap_err();
        assert!(err.to_string().contains("not authorized"), "{err}");
        let err = network::request_wifi_scan(&conn).await.unwrap_err();
        assert!(err.to_string().contains("not authorized"), "{err}");
        assert_eq!(state.lock().unwrap().profiles.len(), 2);
    });
}

#[test]
fn wifi_security_and_passwords() {
    use WifiSecurity::*;
    assert_eq!(WifiSecurity::from_flags(0, 0, 0), Open);
    assert_eq!(WifiSecurity::from_flags(1, 0, 0), Wep);
    assert_eq!(WifiSecurity::from_flags(1, 0x188, 0), WpaPsk);
    assert_eq!(WifiSecurity::from_flags(1, 0, 0x588), WpaPsk, "WPA2/WPA3 transition");
    assert_eq!(WifiSecurity::from_flags(1, 0, 0x400), Sae);
    assert_eq!(WifiSecurity::from_flags(1, 0, 0x800), Owe);
    assert_eq!(WifiSecurity::from_flags(1, 0, 0x2000), Enterprise);
    assert!(network::validate_password(WpaPsk, "12345678").is_ok());
    assert!(network::validate_password(WpaPsk, "1234567").is_err());
    assert!(network::validate_password(WpaPsk, &"a".repeat(63)).is_ok());
    assert!(
        network::validate_password(WpaPsk, &"a".repeat(64)).is_ok(),
        "64 hex digits"
    );
    assert!(network::validate_password(WpaPsk, &"g".repeat(64)).is_err());
    assert!(network::validate_password(WpaPsk, "pässwörd").is_err());
    assert!(network::validate_password(Sae, "").is_err());
    assert!(network::validate_password(Sae, "x").is_ok());
    assert!(Open.supported() && !Open.needs_password());
    assert!(!Enterprise.supported() && !Wep.supported());
}
