//! mados-audio against a real PulseAudio server (null sinks) started for the
//! test. Skips when `pulseaudio` is not installed. One test function, because
//! PULSE_SERVER is process-global.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    /// Keeps the socket directory alive for the server's lifetime.
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server() -> Option<Server> {
    let dir = tempfile::tempdir().ok()?;
    let sock = dir.path().join("native");
    let child = Command::new("pulseaudio")
        .args([
            "--daemonize=no",
            "-n",
            "--exit-idle-time=-1",
            "--disallow-exit",
            "--use-pid-file=no",
            "--system=no",
            &format!(
                "--load=module-native-protocol-unix socket={} auth-anonymous=1",
                sock.display()
            ),
            "--load=module-null-sink sink_name=speakers sink_properties=device.description=Speakers",
            "--load=module-null-sink sink_name=headphones sink_properties=device.description=Headphones",
            "--load=module-null-source source_name=mic description=Microphone",
            "--load=module-null-source source_name=linein description=Line-In",
            "--load=module-default-device-restore",
        ])
        .env("HOME", dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !sock.exists() {
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::env::set_var("PULSE_SERVER", format!("unix:{}", sock.display()));
    Some(Server { child, _dir: dir })
}

fn pactl(args: &[&str]) -> String {
    let out = Command::new("pactl").args(args).output().expect("pactl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn status_volume_and_mute_against_real_server() {
    if Command::new("pulseaudio").arg("--version").output().is_err() {
        eprintln!("SKIP: pulseaudio not installed");
        return;
    }
    // No server -> a clear error, never a made-up status.
    std::env::set_var("PULSE_SERVER", "unix:/nonexistent/mados-test/native");
    assert!(matches!(mados_audio::status(), Err(mados_audio::AudioError::NoServer)));

    let Some(_server) = start_server() else {
        eprintln!("SKIP: could not start pulseaudio");
        return;
    };
    let st = mados_audio::status().unwrap();
    assert!(st.server.to_lowercase().contains("pulseaudio"), "{}", st.server);
    let names: Vec<&str> = st.outputs.iter().map(|o| o.description.as_str()).collect();
    assert_eq!(st.outputs.len(), 2, "{names:?}");
    let default = st.default_output().expect("a default output").clone();
    assert_eq!(st.outputs[0], default, "default output listed first");

    mados_audio::set_volume(35).unwrap();
    let st = mados_audio::status().unwrap();
    assert_eq!(st.default_output().unwrap().volume_percent, 35);
    // Cross-check with pactl: an independent client sees the same volume.
    assert!(pactl(&["get-sink-volume", &default.name]).contains("35%"));
    // The other output is untouched.
    let other = st.outputs.iter().find(|o| !o.is_default).unwrap();
    assert_eq!(other.volume_percent, 100);

    mados_audio::set_volume(400).unwrap();
    assert_eq!(
        mados_audio::status().unwrap().default_output().unwrap().volume_percent,
        100,
        "capped at 100%"
    );

    mados_audio::set_muted(true).unwrap();
    assert!(mados_audio::status().unwrap().default_output().unwrap().muted);
    assert!(pactl(&["get-sink-mute", &default.name]).contains("yes"));
    mados_audio::set_muted(false).unwrap();
    assert!(!mados_audio::status().unwrap().default_output().unwrap().muted);

    devices_against_real_server();
    watch_against_real_server();
}

/// `watch` reports changes made by another client: volume and a new device.
fn watch_against_real_server() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = mados_audio::watch(move || {
            let _ = tx.send(());
        });
    });
    // The first call says the watcher is subscribed; then change something from outside.
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "watch reports that it is subscribed"
    );
    pactl(&["set-sink-volume", "speakers", "61%"]);
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "a volume change made by pactl reaches the watcher"
    );
    while rx.try_recv().is_ok() {}
    pactl(&["load-module", "module-null-sink", "sink_name=hdmi"]);
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "a new output reaches the watcher"
    );
    assert!(mados_audio::status().unwrap().outputs.iter().any(|o| o.name == "hdmi"));
}

/// The device picker: inputs without monitors, choosing defaults, and
/// volume/mute of a device that is not the default.
fn devices_against_real_server() {
    use mados_audio::{AudioError, DeviceKind};
    let st = mados_audio::status().unwrap();
    assert_eq!(st.schema, 2);
    let inputs: Vec<&str> = st.inputs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(inputs.len(), 2, "monitor sources are not inputs: {inputs:?}");
    assert!(inputs.contains(&"mic") && inputs.contains(&"linein"), "{inputs:?}");

    // Switch the default output to the other device, as the picker does.
    let other = st.outputs.iter().find(|o| !o.is_default).unwrap().clone();
    mados_audio::set_default_device(DeviceKind::Output, &other.name).unwrap();
    let st = mados_audio::status().unwrap();
    assert_eq!(st.default_output().unwrap().name, other.name);
    assert_eq!(st.outputs[0].name, other.name, "new default listed first");
    assert!(pactl(&["get-default-sink"]).contains(&other.name));

    // Default input: pick each one in turn, checked by an independent client.
    for name in ["linein", "mic"] {
        mados_audio::set_default_device(DeviceKind::Input, name).unwrap();
        assert_eq!(mados_audio::status().unwrap().default_input().unwrap().name, name);
        assert!(pactl(&["get-default-source"]).contains(name));
    }

    // Volume and mute of one device leave the others alone.
    mados_audio::set_device_volume(DeviceKind::Input, "linein", 42).unwrap();
    mados_audio::set_device_muted(DeviceKind::Input, "linein", true).unwrap();
    let st = mados_audio::status().unwrap();
    let linein = st.find(DeviceKind::Input, "linein").unwrap();
    assert_eq!((linein.volume_percent, linein.muted), (42, true));
    let mic = st.find(DeviceKind::Input, "mic").unwrap();
    assert_eq!((mic.volume_percent, mic.muted), (100, false));
    assert!(pactl(&["get-source-volume", "linein"]).contains("42%"));
    assert!(pactl(&["get-source-mute", "linein"]).contains("yes"));

    let speakers_before = st.find(DeviceKind::Output, "speakers").unwrap().clone();
    let target = if other.name == "speakers" {
        "headphones"
    } else {
        "speakers"
    };
    mados_audio::set_device_volume(DeviceKind::Output, target, 20).unwrap();
    let st = mados_audio::status().unwrap();
    assert_eq!(st.find(DeviceKind::Output, target).unwrap().volume_percent, 20);
    if target == "headphones" {
        assert_eq!(st.find(DeviceKind::Output, "speakers").unwrap(), &speakers_before);
    }

    // Names are checked: no made-up devices, no monitor as an input.
    for (kind, name) in [
        (DeviceKind::Output, "nonexistent"),
        (DeviceKind::Input, "speakers.monitor"),
        (DeviceKind::Output, "mic"),
    ] {
        assert!(matches!(
            mados_audio::set_default_device(kind, name),
            Err(AudioError::UnknownDevice)
        ));
        assert!(matches!(
            mados_audio::set_device_volume(kind, name, 10),
            Err(AudioError::UnknownDevice)
        ));
    }
}
