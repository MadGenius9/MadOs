//! MadOS audio client.
//!
//! Talks to the user's sound server through the PulseAudio client protocol
//! (libpulse). On Fedora that server is PipeWire's `pipewire-pulse`; the
//! protocol is PipeWire's stable, documented compatibility API, used the
//! same way by pavucontrol and desktop volume applets. Everything runs as
//! the user against the user's own server — no privileges involved.
//!
//! Devices are sinks (outputs) and sources (inputs); the monitor sources
//! that the server creates for every sink are not inputs and are left out.
//!
//! The API is synchronous (each call connects, does its work and
//! disconnects); callers run it off their UI thread.

use pulse::callbacks::ListResult;
use pulse::context::subscribe::InterestMaskSet;
use pulse::context::{Context, FlagSet, State};
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::operation::{Operation, State as OpState};
use pulse::volume::{ChannelVolumes, Volume};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

extern crate libpulse_binding as pulse;

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("no sound server is running for this user")]
    NoServer,
    #[error("the sound server did not answer in time")]
    Timeout,
    #[error("there is no output device")]
    NoOutput,
    #[error("there is no input device")]
    NoInput,
    #[error("that sound device is no longer available")]
    UnknownDevice,
    #[error("the sound server refused the change")]
    Refused,
    #[error("sound server error: {0}")]
    Other(String),
}

/// Which side of the sound server a device is on.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    /// A sink: speakers, headphones, HDMI.
    Output,
    /// A source: microphones, line in (never a sink's monitor).
    Input,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Device {
    /// Server-side device name, e.g. `alsa_output.pci-0000_00_1b.0.analog-stereo`.
    pub name: String,
    /// Human-readable description, e.g. `Built-in Audio Analog Stereo`.
    pub description: String,
    /// Average channel volume, 0–100 (values above 100 are reported as is).
    pub volume_percent: u32,
    pub muted: bool,
    pub is_default: bool,
}

/// An output device (sink).
pub type Output = Device;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct AudioStatus {
    pub schema: u32,
    /// Server name and version, e.g. `PulseAudio (on PipeWire 1.4.2)`.
    pub server: String,
    /// Default first, then by description.
    pub outputs: Vec<Device>,
    /// Default first, then by description. Added in schema 2.
    #[serde(default)]
    pub inputs: Vec<Device>,
}

impl AudioStatus {
    pub fn devices(&self, kind: DeviceKind) -> &[Device] {
        match kind {
            DeviceKind::Output => &self.outputs,
            DeviceKind::Input => &self.inputs,
        }
    }

    pub fn default_device(&self, kind: DeviceKind) -> Option<&Device> {
        self.devices(kind).iter().find(|d| d.is_default)
    }

    pub fn default_output(&self) -> Option<&Output> {
        self.default_device(DeviceKind::Output)
    }

    pub fn default_input(&self) -> Option<&Device> {
        self.default_device(DeviceKind::Input)
    }

    pub fn find(&self, kind: DeviceKind, name: &str) -> Option<&Device> {
        self.devices(kind).iter().find(|d| d.name == name)
    }
}

/// Default first, then by description (then name, so the order is stable).
fn sort_devices(devices: &mut [Device]) {
    devices.sort_by(|a, b| (!a.is_default, &a.description, &a.name).cmp(&(!b.is_default, &b.description, &b.name)));
}

pub fn volume_to_percent(v: Volume) -> u32 {
    ((u64::from(v.0) * 100 + u64::from(Volume::NORMAL.0) / 2) / u64::from(Volume::NORMAL.0)) as u32
}

pub fn percent_to_volume(percent: u32) -> Volume {
    // No amplification beyond 100% from MadOS controls.
    Volume((u64::from(percent.min(100)) * u64::from(Volume::NORMAL.0) / 100) as u32)
}

/// A connected client; disconnects on drop.
struct Client {
    mainloop: Mainloop,
    context: Context,
}

impl Client {
    fn connect() -> Result<Self, AudioError> {
        let mut mainloop = Mainloop::new().ok_or_else(|| AudioError::Other("cannot create main loop".into()))?;
        // Client name shown by sound-server tools (e.g. volume mixers).
        let client_name = mados_core::Product::load().product.name;
        let mut context =
            Context::new(&mainloop, &client_name).ok_or_else(|| AudioError::Other("cannot create context".into()))?;
        // NOAUTOSPAWN: never start a sound server as a side effect.
        context
            .connect(None, FlagSet::NOAUTOSPAWN, None)
            .map_err(|_| AudioError::NoServer)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            iterate(&mut mainloop)?;
            match context.get_state() {
                State::Ready => break,
                State::Failed | State::Terminated => return Err(AudioError::NoServer),
                _ if Instant::now() > deadline => return Err(AudioError::Timeout),
                _ => {}
            }
        }
        Ok(Self { mainloop, context })
    }

    fn wait<T: ?Sized>(&mut self, mut op: Operation<T>) -> Result<(), AudioError> {
        let deadline = Instant::now() + TIMEOUT;
        while op.get_state() == OpState::Running {
            if Instant::now() > deadline {
                op.cancel();
                return Err(AudioError::Timeout);
            }
            iterate(&mut self.mainloop)?;
        }
        if op.get_state() == OpState::Cancelled {
            return Err(AudioError::Other("operation cancelled".into()));
        }
        Ok(())
    }

    fn status(&mut self) -> Result<AudioStatus, AudioError> {
        // (server name and version, default sink, default source)
        type ServerInfo = (String, Option<String>, Option<String>);
        let server: Rc<RefCell<ServerInfo>> = Rc::default();
        let s = server.clone();
        let op = self.context.introspect().get_server_info(move |info| {
            let name = info.server_name.as_deref().unwrap_or("unknown").to_string();
            let version = info.server_version.as_deref().unwrap_or("").to_string();
            *s.borrow_mut() = (
                format!("{name} {version}").trim().to_string(),
                info.default_sink_name.as_ref().map(|n| n.to_string()),
                info.default_source_name.as_ref().map(|n| n.to_string()),
            );
        });
        self.wait(op)?;
        let (server_name, default_sink, default_source) = server.borrow().clone();

        let outputs: Rc<RefCell<Vec<Device>>> = Rc::default();
        let o = outputs.clone();
        let default = default_sink.clone();
        let op = self.context.introspect().get_sink_info_list(move |r| {
            if let ListResult::Item(sink) = r {
                let name = sink.name.as_deref().unwrap_or_default().to_string();
                o.borrow_mut().push(Device {
                    description: sink.description.as_deref().unwrap_or(&name).to_string(),
                    volume_percent: volume_to_percent(sink.volume.avg()),
                    muted: sink.mute,
                    is_default: default.as_deref() == Some(name.as_str()),
                    name,
                });
            }
        });
        self.wait(op)?;

        let inputs: Rc<RefCell<Vec<Device>>> = Rc::default();
        let i = inputs.clone();
        let default = default_source.clone();
        let op = self.context.introspect().get_source_info_list(move |r| {
            // A sink's monitor records what the sink plays; it is not an input.
            if let ListResult::Item(source) = r {
                if source.monitor_of_sink.is_some() {
                    return;
                }
                let name = source.name.as_deref().unwrap_or_default().to_string();
                i.borrow_mut().push(Device {
                    description: source.description.as_deref().unwrap_or(&name).to_string(),
                    volume_percent: volume_to_percent(source.volume.avg()),
                    muted: source.mute,
                    is_default: default.as_deref() == Some(name.as_str()),
                    name,
                });
            }
        });
        self.wait(op)?;

        let mut outputs = outputs.borrow().clone();
        let mut inputs = inputs.borrow().clone();
        sort_devices(&mut outputs);
        sort_devices(&mut inputs);
        Ok(AudioStatus {
            schema: 2,
            server: server_name,
            outputs,
            inputs,
        })
    }

    fn device_volumes(&mut self, kind: DeviceKind, name: &str) -> Result<ChannelVolumes, AudioError> {
        let cv: Rc<RefCell<Option<ChannelVolumes>>> = Rc::default();
        let c = cv.clone();
        let introspect = self.context.introspect();
        match kind {
            DeviceKind::Output => {
                let op = introspect.get_sink_info_by_name(name, move |r| {
                    if let ListResult::Item(sink) = r {
                        *c.borrow_mut() = Some(sink.volume);
                    }
                });
                self.wait(op)?;
            }
            DeviceKind::Input => {
                let op = introspect.get_source_info_by_name(name, move |r| {
                    if let ListResult::Item(source) = r {
                        *c.borrow_mut() = Some(source.volume);
                    }
                });
                self.wait(op)?;
            }
        }
        let v = *cv.borrow();
        v.ok_or(AudioError::UnknownDevice)
    }

    fn run_success_op(
        &mut self,
        start: impl FnOnce(&mut Context, Box<dyn FnMut(bool) + 'static>) -> Operation<dyn FnMut(bool)>,
    ) -> Result<(), AudioError> {
        let ok = Rc::new(RefCell::new(false));
        let k = ok.clone();
        let op = start(&mut self.context, Box::new(move |success| *k.borrow_mut() = success));
        self.wait(op)?;
        let done = *ok.borrow();
        if done {
            Ok(())
        } else {
            Err(AudioError::Refused)
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

fn iterate(mainloop: &mut Mainloop) -> Result<(), AudioError> {
    match mainloop.iterate(true) {
        IterateResult::Success(_) => Ok(()),
        IterateResult::Quit(_) => Err(AudioError::Other("main loop quit".into())),
        IterateResult::Err(e) => Err(AudioError::Other(
            e.to_string().unwrap_or_else(|| "main loop error".into()),
        )),
    }
}

/// Output and input devices with volume and mute state.
pub fn status() -> Result<AudioStatus, AudioError> {
    Client::connect()?.status()
}

/// Blocks and calls `on_change` whenever an output or input appears, goes
/// away or changes (volume, mute), or the default device changes; and once
/// as soon as it is subscribed, so a caller that reconnects catches up on
/// what it missed. Returns
/// when the connection to the sound server ends (an error); callers that want
/// to keep watching connect again. Events come in bursts: callers coalesce.
pub fn watch(mut on_change: impl FnMut() + 'static) -> Result<(), AudioError> {
    let mut client = Client::connect()?;
    let fired = Rc::new(std::cell::Cell::new(false));
    let f = fired.clone();
    client
        .context
        .set_subscribe_callback(Some(Box::new(move |_, _, _| f.set(true))));
    let ok = Rc::new(std::cell::Cell::new(false));
    let k = ok.clone();
    let op = client.context.subscribe(
        InterestMaskSet::SINK | InterestMaskSet::SOURCE | InterestMaskSet::SERVER,
        move |success| k.set(success),
    );
    client.wait(op)?;
    if !ok.get() {
        return Err(AudioError::Refused);
    }
    on_change();
    loop {
        iterate(&mut client.mainloop)?;
        if matches!(client.context.get_state(), State::Failed | State::Terminated) {
            return Err(AudioError::NoServer);
        }
        if fired.replace(false) {
            on_change();
        }
    }
}

/// Resolves `name`, or the current default when `None`, to an existing device.
fn device_name(client: &mut Client, kind: DeviceKind, name: Option<&str>) -> Result<String, AudioError> {
    let st = client.status()?;
    let found = match name {
        Some(n) => st.find(kind, n).ok_or(AudioError::UnknownDevice)?,
        None => st.default_device(kind).ok_or(match kind {
            DeviceKind::Output => AudioError::NoOutput,
            DeviceKind::Input => AudioError::NoInput,
        })?,
    };
    Ok(found.name.clone())
}

fn set_volume_of(kind: DeviceKind, name: Option<&str>, percent: u32) -> Result<(), AudioError> {
    let mut client = Client::connect()?;
    let name = device_name(&mut client, kind, name)?;
    let mut cv = client.device_volumes(kind, &name)?;
    let channels = cv.len();
    cv.set(channels, percent_to_volume(percent));
    client.run_success_op(|ctx, cb| match kind {
        DeviceKind::Output => ctx.introspect().set_sink_volume_by_name(&name, &cv, Some(cb)),
        DeviceKind::Input => ctx.introspect().set_source_volume_by_name(&name, &cv, Some(cb)),
    })
}

fn set_muted_of(kind: DeviceKind, name: Option<&str>, muted: bool) -> Result<(), AudioError> {
    let mut client = Client::connect()?;
    let name = device_name(&mut client, kind, name)?;
    client.run_success_op(|ctx, cb| match kind {
        DeviceKind::Output => ctx.introspect().set_sink_mute_by_name(&name, muted, Some(cb)),
        DeviceKind::Input => ctx.introspect().set_source_mute_by_name(&name, muted, Some(cb)),
    })
}

/// Sets the default output's volume (all channels) to `percent` (capped at 100).
pub fn set_volume(percent: u32) -> Result<(), AudioError> {
    set_volume_of(DeviceKind::Output, None, percent)
}

/// Mutes or unmutes the default output.
pub fn set_muted(muted: bool) -> Result<(), AudioError> {
    set_muted_of(DeviceKind::Output, None, muted)
}

/// Sets one device's volume (all channels) to `percent` (capped at 100).
pub fn set_device_volume(kind: DeviceKind, name: &str, percent: u32) -> Result<(), AudioError> {
    set_volume_of(kind, Some(name), percent)
}

/// Mutes or unmutes one device.
pub fn set_device_muted(kind: DeviceKind, name: &str, muted: bool) -> Result<(), AudioError> {
    set_muted_of(kind, Some(name), muted)
}

/// Makes `name` the default output or input. New sounds and recordings use
/// it; the server (WirePlumber on PipeWire) moves streams that follow the
/// default and remembers the choice across restarts.
pub fn set_default_device(kind: DeviceKind, name: &str) -> Result<(), AudioError> {
    let mut client = Client::connect()?;
    // Check first: a server may store an unknown name as a preference.
    let name = device_name(&mut client, kind, Some(name))?;
    client.run_success_op(|ctx, cb| match kind {
        DeviceKind::Output => ctx.set_default_sink(&name, cb),
        DeviceKind::Input => ctx.set_default_source(&name, cb),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_conversion() {
        assert_eq!(volume_to_percent(Volume::NORMAL), 100);
        assert_eq!(volume_to_percent(Volume::MUTED), 0);
        assert_eq!(volume_to_percent(percent_to_volume(37)), 37);
        assert_eq!(percent_to_volume(250), Volume::NORMAL, "never amplify above 100%");
    }

    fn dev(name: &str, description: &str, is_default: bool) -> Device {
        Device {
            name: name.into(),
            description: description.into(),
            is_default,
            ..Default::default()
        }
    }

    #[test]
    fn default_device_sorts_first() {
        let mut d = vec![
            dev("b", "Speakers", false),
            dev("c", "HDMI", true),
            dev("a", "Headphones", false),
        ];
        sort_devices(&mut d);
        let names: Vec<&str> = d.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["c", "a", "b"]);
    }

    #[test]
    fn status_lookup_by_kind() {
        let st = AudioStatus {
            schema: 2,
            server: "test".into(),
            outputs: vec![dev("spk", "Speakers", true)],
            inputs: vec![dev("mic", "Microphone", false)],
        };
        assert_eq!(st.default_output().unwrap().name, "spk");
        assert!(st.default_input().is_none());
        assert!(st.find(DeviceKind::Input, "mic").is_some());
        assert!(st.find(DeviceKind::Output, "mic").is_none());
    }

    #[test]
    fn schema_1_status_still_parses() {
        let json = r#"{"schema":1,"server":"x","outputs":[]}"#;
        let st: AudioStatus = serde_json::from_str(json).unwrap();
        assert!(st.inputs.is_empty());
        assert_eq!(serde_json::to_value(DeviceKind::Input).unwrap(), "input");
    }
}
