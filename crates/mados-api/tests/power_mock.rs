//! power::battery / power_profiles / platform / reload_powerdevil against
//! mock UPower, power-profiles, systemd, logind and PowerDevil services on a
//! private bus (same names, paths, interfaces and properties as the real ones).

use mados_api::power::{self, IdleAction, Platform, PowerSource};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

mod common;
use common::{mock_logind, mock_power};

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
fn laptop_battery_and_profiles() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _mock = mock_power::serve(&bus.1, true, false).await;
        let _logind = mock_logind::serve(&bus.1, false).await;
        let conn = client(&bus).await;

        let b = power::battery(&conn).await.unwrap().expect("battery");
        assert_eq!(b.percent, 84.0);
        assert_eq!(b.state, "discharging");
        assert_eq!(b.time_to_empty, Some(3 * 3600 + 12 * 60));
        assert_eq!(b.time_to_full, None);
        assert_eq!(b.capacity, Some(91.6));
        assert!(b.on_battery);

        let p = power::power_profiles(&conn).await.unwrap().expect("profiles");
        assert_eq!(p.active, "balanced");
        assert_eq!(
            p.available,
            vec!["power-saver", "balanced"],
            "sorted, only offered ones"
        );
        assert_eq!(p.degraded, None);
        power::set_power_profile(&conn, "power-saver").await.unwrap();
        assert_eq!(
            power::power_profiles(&conn).await.unwrap().unwrap().active,
            "power-saver"
        );

        assert_eq!(
            power::platform(&conn).await,
            Platform {
                virtual_machine: false,
                can_suspend: true
            }
        );
    });
}

#[test]
fn desktop_vm_has_no_battery() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _mock = mock_power::serve(&bus.1, false, false).await;
        let conn = client(&bus).await;
        assert_eq!(power::battery(&conn).await.unwrap(), None);
        // No logind on this bus: suspend is assumed possible.
        assert_eq!(
            power::platform(&conn).await,
            Platform {
                virtual_machine: true,
                can_suspend: true
            }
        );
    });
}

#[test]
fn refused_profile_switch_is_reported() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let _mock = mock_power::serve(&bus.1, true, true).await;
        let conn = client(&bus).await;
        let err = power::set_power_profile(&conn, "power-saver")
            .await
            .expect_err("refused");
        assert!(err.to_string().contains("AccessDenied"), "{err}");
        assert_eq!(power::power_profiles(&conn).await.unwrap().unwrap().active, "balanced");
    });
}

#[test]
fn missing_services() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let conn = client(&bus).await;
        assert_eq!(power::power_profiles(&conn).await.unwrap(), None);
        assert!(power::set_power_profile(&conn, "balanced").await.is_err());
        assert!(
            !power::reload_powerdevil(&conn).await.unwrap(),
            "PowerDevil not running"
        );
        assert!(
            power::battery(&conn).await.is_err(),
            "no UPower is an error, not 'no battery'"
        );
    });
}

#[test]
fn idle_change_reloads_powerdevil() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let mock = mock_power::serve(&bus.1, true, false).await;
        let conn = client(&bus).await;
        let d = tempfile::tempdir().unwrap();
        let rc = d.path().join("powerdevilrc");
        power::set_idle(&rc, PowerSource::Ac, IdleAction::ScreenOff, Some(60)).unwrap();
        assert!(power::reload_powerdevil(&conn).await.unwrap());
        assert_eq!(*mock.reloads.lock().unwrap(), 1);
        let text = std::fs::read_to_string(&rc).unwrap();
        assert_eq!(
            text,
            "[AC][Display]\nTurnOffDisplayWhenIdle=true\nTurnOffDisplayIdleTimeoutSec=60\n"
        );
    });
}
