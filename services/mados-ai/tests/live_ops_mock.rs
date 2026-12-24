//! The assistant end to end (rules → policy → confirmation → LiveOps) against
//! mock NetworkManager and BlueZ and a mock Settings app on a private bus.

use mados_ai::assistant::Assistant;
use mados_ai::ops::{LiveOps, SETTINGS_BUS_NAME, SETTINGS_PATH};
use mados_ai::provider::RulesProvider;
use mados_api::{bluetooth, ReplyStatus};
use mados_core::sysinfo::SessionEnv;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use zbus::zvariant::OwnedValue;

#[path = "../../../crates/mados-api/tests/common/mod.rs"]
mod common;
mod desktop;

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

    async fn client(&self) -> zbus::Connection {
        zbus::connection::Builder::address(self.1.as_str())
            .unwrap()
            .build()
            .await
            .unwrap()
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Action name and string parameters of each `ActivateAction` call.
type Activations = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// What a GApplication exports for its actions; records each activation.
struct MockSettings(Activations);

#[zbus::interface(name = "org.freedesktop.Application")]
impl MockSettings {
    fn activate_action(&self, name: String, parameter: Vec<OwnedValue>, _platform: HashMap<String, OwnedValue>) {
        let params = parameter
            .iter()
            .map(|v| String::try_from(v.try_clone().unwrap()).unwrap())
            .collect();
        self.0.lock().unwrap().push((name, params));
    }
}

async fn assistant(bus: &PrivateBus) -> Assistant<LiveOps> {
    assistant_in(bus, Path::new("/"), None).await
}

async fn assistant_in(bus: &PrivateBus, root: &Path, home: Option<&Path>) -> Assistant<LiveOps> {
    // The private bus stands in for both the system and the session bus.
    let ops = LiveOps {
        root: root.into(),
        system_bus: Some(bus.client().await),
        session_env: SessionEnv::default(),
        session_bus: Some(bus.client().await),
        home: home.map(Into::into),
    };
    Assistant::new(Arc::new(RulesProvider), ops)
}

#[test]
fn bluetooth_devices_connect_only_after_confirmation() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _bluez = common::mock_bluez::serve(&bus.1, false).await;
        let a = assistant(&bus).await;
        let check = bus.client().await;
        let connected = |s: bluetooth::BluetoothStatus| -> Vec<String> {
            s.devices.into_iter().filter(|d| d.connected).map(|d| d.name).collect()
        };

        let status = a.ask(":1.1", "Is Bluetooth on?").await;
        assert_eq!(status.status, ReplyStatus::Done);
        assert_eq!(
            status.message,
            "Bluetooth is on. Connected: Headphones. Paired, not connected: Mouse."
        );

        let r = a.ask(":1.1", "Connect my mouse").await;
        assert_eq!(r.status, ReplyStatus::NeedsConfirmation);
        assert_eq!(r.capability.as_deref(), Some("bluetooth.connect"));
        assert_eq!(
            connected(bluetooth::status(&check).await.unwrap()),
            ["Headphones"],
            "nothing changes before confirmation"
        );
        let done = a.confirm(":1.1", &r.request_id.unwrap()).await;
        assert_eq!(
            (done.status, done.message.as_str()),
            (ReplyStatus::Done, "Connected to Mouse.")
        );
        assert_eq!(
            connected(bluetooth::status(&check).await.unwrap()),
            ["Headphones", "Mouse"]
        );

        let r = a.ask(":1.1", "disconnect my headphones").await;
        let done = a.confirm(":1.1", &r.request_id.unwrap()).await;
        assert_eq!(
            done.message, "Disconnected Headphones. It stays paired.",
            "matched by kind: headphones → audio-headset"
        );
        assert_eq!(connected(bluetooth::status(&check).await.unwrap()), ["Mouse"]);

        // An unpaired device is not connected behind the user's back.
        let r = a.ask(":1.1", "connect to neighbour tv").await;
        let refused = a.confirm(":1.1", &r.request_id.unwrap()).await;
        assert_eq!(refused.status, ReplyStatus::Error);
        assert!(refused.message.contains("Pair it first"), "{}", refused.message);
    });
}

#[test]
fn bluez_refusal_is_reported() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let a = assistant(&bus).await;
        let r = a.ask(":1.1", "connect my mouse").await;
        let no_service = a.confirm(":1.1", &r.request_id.unwrap()).await;
        assert_eq!(no_service.status, ReplyStatus::Error);
        assert!(no_service.message.contains("not running"), "{}", no_service.message);
        let r = a.ask(":1.1", "turn bluetooth on").await;
        let radio = a.confirm(":1.1", &r.request_id.unwrap()).await;
        assert_eq!(radio.message, "Bluetooth service is not running.");

        let _bluez = common::mock_bluez::serve(&bus.1, true).await;
        let r = a.ask(":1.1", "connect my mouse").await;
        let denied = a.confirm(":1.1", &r.request_id.unwrap()).await;
        assert_eq!(denied.status, ReplyStatus::Error);
        assert!(
            denied.message.starts_with("Could not connect Mouse."),
            "{}",
            denied.message
        );
    });
}

#[test]
fn network_status_from_networkmanager() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _nm = common::mock_nm::serve(&bus.1, false).await;
        let a = assistant(&bus).await;
        let r = a.ask(":1.1", "Is Wi-Fi on?").await;
        assert_eq!(r.status, ReplyStatus::Done);
        assert_eq!(r.capability.as_deref(), Some("network.status"));
        assert!(
            r.message
                .starts_with("Wi-Fi is on. Connected to a wired network \"Wired connection 1\"."),
            "{}",
            r.message
        );
    });
}

#[test]
fn settings_pages_open_through_the_app_action() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let a = assistant(&bus).await;
        let missing = a.ask(":1.1", "open wifi settings").await;
        assert_eq!(missing.status, ReplyStatus::Error, "no Settings app on the bus");

        let calls = Activations::default();
        let _app = zbus::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .name(SETTINGS_BUS_NAME)
            .unwrap()
            .serve_at(SETTINGS_PATH, MockSettings(calls.clone()))
            .unwrap()
            .build()
            .await
            .unwrap();
        for (text, page) in [
            ("open wifi settings", "network"),
            ("show bluetooth settings", "bluetooth"),
            ("connect to wifi", "network"),
        ] {
            let r = a.ask(":1.1", text).await;
            assert_eq!(r.status, ReplyStatus::Done, "{text}: {}", r.message);
            assert_eq!(
                calls.lock().unwrap().pop(),
                Some(("show-page".to_string(), vec![page.to_string()]))
            );
        }
    });
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

#[test]
fn apps_and_files_open_through_the_users_service_manager() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let (root, home) = (d.path().join("root"), d.path().join("home"));
    write(
        &root,
        "usr/share/applications/org.kde.konsole.desktop",
        "[Desktop Entry]\nType=Application\nName=Konsole\nGenericName=Terminal\nExec=konsole\n",
    );
    write(&home, "Documents/Tax $HOME 100%.pdf", "x");
    write(&home, "Downloads/setup.sh", "x");
    zbus::block_on(async {
        let a = assistant_in(&bus, &root, Some(&home)).await;
        let r = a.ask(":1.1", "open the terminal").await;
        assert_eq!(r.status, ReplyStatus::Error, "no service manager on the bus");

        let desktop = desktop::serve(&bus.1).await;
        let r = a.ask(":1.1", "open the terminal").await;
        assert_eq!((r.status, r.message.as_str()), (ReplyStatus::Done, "Opening Konsole."));
        let unit = desktop.units.lock().unwrap().pop().unwrap();
        assert_eq!(unit.argv, ["/usr/bin/kstart", "--application", "org.kde.konsole"]);
        assert_eq!(unit.flags, ["no-env-expand"]);
        assert!(unit.name.starts_with("app-mados-launch-") && unit.name.ends_with(".service"));

        let r = a.ask(":1.1", "find my tax pdf").await;
        assert!(
            r.message.contains("Tax $HOME 100%.pdf (Documents, today"),
            "{}",
            r.message
        );
        assert!(desktop.units.lock().unwrap().is_empty(), "finding opens nothing");
        let opened = a.confirm(":1.1", &r.actions[0].request_id).await;
        assert_eq!(opened.status, ReplyStatus::Done, "{}", opened.message);
        let real = home.canonicalize().unwrap();
        let uri = format!("file://{}/Documents/Tax%20%24HOME%20100%25.pdf", real.display());
        assert_eq!(
            desktop.units.lock().unwrap().pop().unwrap().argv,
            ["/usr/bin/kde-open", &uri]
        );
        a.confirm(":1.1", &r.actions[1].request_id).await;
        assert_eq!(
            desktop.shown.lock().unwrap().pop(),
            Some(("ShowItems".to_string(), uri))
        );

        let r = a.ask(":1.1", "open my downloads folder").await;
        assert_eq!(r.status, ReplyStatus::Done, "{}", r.message);
        let shown = desktop.shown.lock().unwrap().pop().unwrap();
        assert_eq!(shown.0, "ShowFolders");
        assert!(shown.1.ends_with("/Downloads"), "{}", shown.1);

        // A script is shown in its folder, never run.
        let r = a.ask(":1.1", "find setup").await;
        assert_eq!(r.actions.len(), 1);
        assert_eq!(r.actions[0].label, "Show in folder");
        assert!(desktop.units.lock().unwrap().is_empty());
    });
}

#[test]
fn installs_run_flatpak_and_end_with_a_notification() {
    use mados_ai::appstore::StoreApp;
    use mados_ai::ops::SystemOps;
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let desktop = desktop::serve(&bus.1).await;
        let ops = LiveOps {
            root: "/".into(),
            system_bus: None,
            session_env: SessionEnv::default(),
            session_bus: Some(bus.client().await),
            home: None,
        };
        let app = |id: &str, name: &str| StoreApp {
            id: id.into(),
            name: name.into(),
            summary: String::new(),
        };
        let bad = ops.install_app(app("--user", "Bad")).await;
        assert!(bad.is_err());
        assert!(desktop.units.lock().unwrap().is_empty());

        for (id, name, title) in [
            ("org.example.Good", "Good", "Good is installed"),
            ("org.example.broken", "Broken", "Broken could not be installed"),
        ] {
            let msg = ops.install_app(app(id, name)).await.unwrap();
            assert!(msg.starts_with(&format!("Installing {name}.")), "{msg}");
            let again = ops.install_app(app(id, name)).await.unwrap();
            assert_eq!(again, format!("{name} is already being installed."));
            let unit = desktop.units.lock().unwrap().pop().unwrap();
            assert_eq!(unit.name, format!("mados-install-{id}.service"));
            assert_eq!(
                unit.argv,
                [
                    "/usr/bin/flatpak",
                    "install",
                    "--system",
                    "--assumeyes",
                    "--app",
                    "flathub",
                    id
                ]
            );
            assert!(desktop.notes.lock().unwrap().is_empty(), "not finished yet");
            desktop.finish(&unit).await;
            let mut tries = 0;
            let note = loop {
                if let Some(n) = desktop.notes.lock().unwrap().pop() {
                    break n;
                }
                tries += 1;
                assert!(tries < 100, "no notification");
                std::thread::sleep(std::time::Duration::from_millis(50));
            };
            assert_eq!(note, title);
        }
    });
}
