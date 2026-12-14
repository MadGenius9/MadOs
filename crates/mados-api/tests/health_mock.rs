//! health::check and health::restart_failed_unit against mock systemd,
//! UPower and NetworkManager services on a private bus (same names, paths,
//! interfaces and signals as the real ones).

use mados_api::health::{self, Fix, RestartError};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

mod common;
use common::{mock_nm, mock_power};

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

fn set_failed(mock: &mock_power::Mock, names: &[&str]) {
    *mock.failed.lock().unwrap() = names.iter().map(|n| (n.to_string(), format!("The {n}"))).collect();
}

#[test]
fn report_from_live_services_and_restart() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let mock = mock_power::serve(&bus.1, true, false).await;
        let _nm = mock_nm::serve(&bus.1, false).await;
        let conn = client(&bus).await;
        set_failed(&mock, &["cups.service", "broken.service", "home.mount"]);

        let units = health::failed_units(&conn).await.unwrap();
        let names: Vec<&str> = units.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["broken.service", "cups.service", "home.mount"]);
        assert_eq!(units[1].description, "The cups.service");

        let root = tempfile::tempdir().unwrap();
        let r = health::check(Some(&conn), None, root.path()).await;
        let fixes: Vec<_> = r.findings.iter().filter_map(|f| f.fix.clone()).collect();
        assert!(
            fixes.contains(&Fix::RestartService {
                unit: "cups.service".into(),
                user: false
            }),
            "{r:?}"
        );
        assert!(r.checked.contains(&"battery".to_string()), "{r:?}");
        assert!(r.checked.contains(&"network".to_string()), "{r:?}");
        assert!(r.checked.contains(&"system services".to_string()), "{r:?}");
        // No org.mados.System1 on this bus, and no /proc under the temp root.
        let skipped: Vec<&str> = r.skipped.iter().map(|(a, _)| a.as_str()).collect();
        assert!(skipped.contains(&"updates"), "{skipped:?}");
        assert!(skipped.contains(&"memory"), "{skipped:?}");

        assert_eq!(health::restart_failed_unit(&conn, "cups.service").await, Ok(()));
        assert!(!mock.failed.lock().unwrap().iter().any(|(n, _)| n == "cups.service"));
        assert_eq!(
            health::restart_failed_unit(&conn, "cups.service").await,
            Err(RestartError::NotFailed),
            "only failed units are restarted"
        );
        assert_eq!(
            health::restart_failed_unit(&conn, "broken.service").await,
            Err(RestartError::Failed("failed".into()))
        );
        assert_eq!(
            health::restart_failed_unit(&conn, "home.mount").await,
            Err(RestartError::InvalidName)
        );
        assert_eq!(
            health::restart_failed_unit(&conn, "sshd.service; reboot").await,
            Err(RestartError::InvalidName)
        );
    });
}

#[test]
fn refused_restart_says_why() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let mock = mock_power::serve(&bus.1, false, true).await;
        let conn = client(&bus).await;
        set_failed(&mock, &["cups.service"]);
        match health::restart_failed_unit(&conn, "cups.service").await {
            Err(RestartError::Refused(msg)) => assert!(msg.starts_with("Not authorized"), "{msg}"),
            other => panic!("{other:?}"),
        }
    });
}

#[test]
fn no_system_bus_is_reported_not_hidden() {
    let root = tempfile::tempdir().unwrap();
    let r = zbus::block_on(health::check(None, None, root.path()));
    let skipped: Vec<&str> = r.skipped.iter().map(|(a, _)| a.as_str()).collect();
    for area in ["battery", "network", "updates", "system services"] {
        assert!(skipped.contains(&area), "{area}: {skipped:?}");
    }
}
