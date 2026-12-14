//! Do Not Disturb and Night Light against mock KWin and Plasma services on a
//! private bus that, like the real ones, re-read their settings files only
//! when KConfig's change signal arrives.

use mados_api::night_light::{self, NightLightMode};
use mados_api::{dnd, kconfig};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

mod common;
use common::mock_kde;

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

/// Waits until `cond` holds (signals are delivered asynchronously).
async fn eventually(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..100 {
        if cond() {
            return;
        }
        async_io_sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn async_io_sleep(d: Duration) {
    blocking::unblock(move || std::thread::sleep(d)).await;
}

#[test]
fn desktop_picks_up_changes_live() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let kwinrc = dir.path().join(night_light::CONFIG_FILE);
    let notifyrc = dir.path().join(dnd::CONFIG_FILE);
    zbus::block_on(async {
        let mock = mock_kde::serve(&bus.1, dir.path().to_path_buf(), true).await;
        let conn = zbus::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();

        // Night Light: off at first; KWin sees the change only after the signal.
        let live = night_light::live(&conn).await.unwrap().unwrap();
        assert!(live.available && !live.enabled && !live.running, "{live:?}");
        night_light::set_kelvin(&kwinrc, 3200).unwrap();
        night_light::set_mode(&kwinrc, NightLightMode::AlwaysOn).unwrap();
        assert!(
            !night_light::live(&conn).await.unwrap().unwrap().running,
            "not before the signal"
        );
        night_light::apply(&conn).await.unwrap();
        let st = mock.state.clone();
        eventually("KWin to turn Night Light on", || {
            st.lock()
                .unwrap()
                .night
                .is_some_and(|n| n.mode == NightLightMode::AlwaysOn)
        })
        .await;
        let live = night_light::live(&conn).await.unwrap().unwrap();
        assert!(live.enabled && live.running, "{live:?}");
        assert_eq!(live.current_kelvin, 3200);
        assert_eq!(live.next_change, None, "always on has no schedule");

        night_light::set_mode(&kwinrc, NightLightMode::Schedule).unwrap();
        night_light::apply(&conn).await.unwrap();
        eventually("the schedule", || {
            st.lock()
                .unwrap()
                .night
                .is_some_and(|n| n.mode == NightLightMode::Schedule)
        })
        .await;
        let live = night_light::live(&conn).await.unwrap().unwrap();
        assert!(live.daylight && live.next_change.is_some(), "{live:?}");

        night_light::preview(&conn, 2000).await.unwrap();
        night_light::preview(&conn, 99_999).await.unwrap();
        night_light::stop_preview(&conn).await.unwrap();
        assert_eq!(st.lock().unwrap().previews, vec![2000, night_light::MAX_KELVIN, 0]);

        // Do Not Disturb.
        assert_eq!(dnd::shell_quiet(&conn).await, Some(false));
        let now = kconfig::now();
        dnd::set(&notifyrc, Some(dnd::DndLength::Minutes(30).end(now))).unwrap();
        dnd::apply(&conn).await.unwrap();
        eventually("Plasma to hold notifications", || st.lock().unwrap().dnd_on).await;
        assert_eq!(dnd::shell_quiet(&conn).await, Some(true));
        dnd::set(&notifyrc, None).unwrap();
        dnd::apply(&conn).await.unwrap();
        eventually("Plasma to show notifications again", || !st.lock().unwrap().dnd_on).await;

        // The signals look like KConfig's own.
        let signals = st.lock().unwrap().signals.clone();
        assert!(signals.contains(&(
            "/kwinrc".into(),
            "NightColor".into(),
            vec!["Active".into(), "Mode".into(), "NightTemperature".into()]
        )));
        assert!(signals.contains(&(
            "/plasmanotifyrc".into(),
            "DoNotDisturb".into(),
            vec![
                "Until".into(),
                "WhenFullscreen".into(),
                "WhenScreenSharing".into(),
                "WhenScreensMirrored".into()
            ]
        )));
    });
}

#[test]
fn without_kwin_there_is_no_live_state() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("SKIP: dbus-daemon not available");
        return;
    };
    zbus::block_on(async {
        let conn = zbus::connection::Builder::address(bus.1.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        assert_eq!(night_light::live(&conn).await.unwrap(), None);
        assert_eq!(dnd::shell_quiet(&conn).await, None);
        // Nobody listens, but sending the signal still works.
        dnd::apply(&conn).await.unwrap();
    });
}
