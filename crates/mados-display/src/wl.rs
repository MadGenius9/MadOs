//! The Wayland side: reads screens from `kde_output_device_v2` and applies
//! settings with `kde_output_management_v2`.

use crate::protocol::device::kde_output_device_mode_v2::{self, KdeOutputDeviceModeV2};
use crate::protocol::device::kde_output_device_registry_v2::{self, KdeOutputDeviceRegistryV2};
use crate::protocol::device::kde_output_device_v2::{self, KdeOutputDeviceV2};
use crate::protocol::management::kde_output_configuration_v2::{self, KdeOutputConfigurationV2};
use crate::protocol::management::kde_output_management_v2::KdeOutputManagementV2;
use crate::{DisplayError, Mode, Screen, Setting};
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};

/// Newest versions this client knows; the registry exists since 21.
const REGISTRY_VERSION: u32 = 26;
const REGISTRY_MIN: u32 = 21;
const MANAGEMENT_VERSION: u32 = 22;
const TIMEOUT: Duration = Duration::from_secs(10);

struct DevMode {
    proxy: KdeOutputDeviceModeV2,
    mode: Mode,
    removed: bool,
}

struct Dev {
    proxy: KdeOutputDeviceV2,
    name: String,
    make: String,
    model: String,
    enabled: bool,
    x: i32,
    y: i32,
    scale: f64,
    transform: i32,
    priority: u32,
    modes: Vec<DevMode>,
    current: Option<wayland_client::backend::ObjectId>,
    done: bool,
    removed: bool,
}

#[derive(Default)]
struct State {
    registry_global: Option<(u32, u32)>,
    management_global: Option<(u32, u32)>,
    devices: Vec<Dev>,
    result: Option<Result<(), String>>,
    reason: Option<String>,
}

impl State {
    fn dev(&mut self, proxy: &KdeOutputDeviceV2) -> Option<&mut Dev> {
        self.devices.iter_mut().find(|d| &d.proxy == proxy)
    }

    fn mode(&mut self, proxy: &KdeOutputDeviceModeV2) -> Option<&mut DevMode> {
        self.devices
            .iter_mut()
            .flat_map(|d| d.modes.iter_mut())
            .find(|m| &m.proxy == proxy)
    }
}

pub struct Session {
    queue: EventQueue<State>,
    state: State,
    management: KdeOutputManagementV2,
}

impl Session {
    pub fn connect() -> Result<Session, DisplayError> {
        let conn = connect()?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = State::default();
        queue.roundtrip(&mut state).map_err(other)?;
        let (Some((rname, rver)), Some((mname, mver))) = (state.registry_global, state.management_global) else {
            return Err(DisplayError::Unsupported);
        };
        if rver < REGISTRY_MIN {
            return Err(DisplayError::Unsupported);
        }
        let _devices: KdeOutputDeviceRegistryV2 = registry.bind(rname, rver.min(REGISTRY_VERSION), &qh, ());
        let management: KdeOutputManagementV2 = registry.bind(mname, mver.min(MANAGEMENT_VERSION), &qh, ());
        let mut s = Session {
            queue,
            state,
            management,
        };
        // Outputs are announced, then each sends its state and `done`.
        let start = Instant::now();
        loop {
            s.queue.roundtrip(&mut s.state).map_err(other)?;
            if s.state.devices.iter().all(|d| d.done || d.removed) {
                break;
            }
            if start.elapsed() > TIMEOUT {
                return Err(DisplayError::Timeout);
            }
        }
        Ok(s)
    }

    pub fn screens(&mut self) -> Vec<Screen> {
        let mut out: Vec<Screen> = self
            .state
            .devices
            .iter()
            .filter(|d| !d.removed)
            .map(|d| {
                let mut modes: Vec<Mode> = d.modes.iter().filter(|m| !m.removed).map(|m| m.mode).collect();
                modes.sort_by(|a, b| {
                    (b.width * b.height, b.width, b.refresh_mhz).cmp(&(a.width * a.height, a.width, a.refresh_mhz))
                });
                modes.dedup_by(|a, b| a.same_size(b) && a.refresh_mhz == b.refresh_mhz);
                let current = d
                    .current
                    .as_ref()
                    .and_then(|id| d.modes.iter().find(|m| &m.proxy.id() == id))
                    .map(|m| m.mode);
                Screen {
                    name: d.name.clone(),
                    description: describe(&d.make, &d.model),
                    enabled: d.enabled,
                    x: d.x,
                    y: d.y,
                    scale: d.scale,
                    transform: d.transform,
                    priority: d.priority,
                    modes,
                    current,
                }
            })
            .collect();
        out.sort_by_key(|s| (!s.enabled, s.rank()));
        out
    }

    pub fn apply(&mut self, settings: &[Setting]) -> Result<(), DisplayError> {
        let qh: QueueHandle<State> = self.queue.handle();
        let config = self.management.create_configuration(&qh, ());
        for s in settings {
            let dev = self
                .state
                .devices
                .iter()
                .find(|d| d.name == s.name && !d.removed)
                .ok_or(DisplayError::UnknownScreen)?;
            let mode = dev
                .modes
                .iter()
                .filter(|m| !m.removed && m.mode.same_size(&s.mode))
                .min_by_key(|m| m.mode.refresh_mhz.abs_diff(s.mode.refresh_mhz))
                .ok_or_else(|| DisplayError::NoSuchMode(s.mode.resolution()))?;
            config.mode(&dev.proxy, &mode.proxy);
            config.scale(&dev.proxy, s.scale);
            config.position(&dev.proxy, s.x, s.y);
        }
        self.state.result = None;
        self.state.reason = None;
        config.apply();
        let start = Instant::now();
        let result = loop {
            self.queue.roundtrip(&mut self.state).map_err(other)?;
            if let Some(r) = self.state.result.take() {
                break r;
            }
            if start.elapsed() > TIMEOUT {
                config.destroy();
                return Err(DisplayError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        config.destroy();
        let _ = self.queue.roundtrip(&mut self.state);
        result.map_err(DisplayError::Refused)
    }
}

/// The session's compositor: `WAYLAND_DISPLAY`, else KWin's usual socket
/// (a service started before the desktop may lack the variable).
fn connect() -> Result<Connection, DisplayError> {
    if let Ok(c) = Connection::connect_to_env() {
        return Ok(c);
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or(DisplayError::NoSession)?;
    let stream = std::os::unix::net::UnixStream::connect(std::path::Path::new(&dir).join("wayland-0"))
        .map_err(|_| DisplayError::NoSession)?;
    Connection::from_socket(stream).map_err(|_| DisplayError::NoSession)
}

fn other(e: impl std::fmt::Display) -> DisplayError {
    DisplayError::Other(e.to_string())
}

fn describe(make: &str, model: &str) -> String {
    let make = make.trim();
    let model = model.trim();
    if model.starts_with(make) {
        model.to_string()
    } else {
        format!("{make} {model}").trim().to_string()
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == KdeOutputDeviceRegistryV2::interface().name {
                state.registry_global = Some((name, version));
            } else if interface == KdeOutputManagementV2::interface().name {
                state.management_global = Some((name, version));
            }
        }
    }
}

impl Dispatch<KdeOutputDeviceRegistryV2, ()> for State {
    fn event(
        state: &mut Self,
        _: &KdeOutputDeviceRegistryV2,
        event: kde_output_device_registry_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kde_output_device_registry_v2::Event::Output { output } = event {
            state.devices.push(Dev {
                proxy: output,
                name: String::new(),
                make: String::new(),
                model: String::new(),
                enabled: false,
                x: 0,
                y: 0,
                scale: 1.0,
                transform: 0,
                priority: 0,
                modes: Vec::new(),
                current: None,
                done: false,
                removed: false,
            });
        }
    }

    event_created_child!(State, KdeOutputDeviceRegistryV2, [
        kde_output_device_registry_v2::EVT_OUTPUT_OPCODE => (KdeOutputDeviceV2, ()),
    ]);
}

impl Dispatch<KdeOutputDeviceV2, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &KdeOutputDeviceV2,
        event: kde_output_device_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use kde_output_device_v2::Event as E;
        let Some(d) = state.dev(proxy) else {
            return;
        };
        match event {
            E::Geometry {
                x,
                y,
                make,
                model,
                transform,
                ..
            } => {
                (d.x, d.y, d.make, d.model) = (x, y, make, model);
                d.transform = transform;
            }
            E::CurrentMode { mode } => d.current = Some(mode.id()),
            E::Mode { mode } => d.modes.push(DevMode {
                proxy: mode,
                mode: Mode::default(),
                removed: false,
            }),
            E::Done => d.done = true,
            E::Scale { factor } => d.scale = factor,
            E::Enabled { enabled } => d.enabled = enabled != 0,
            E::Name { name } => d.name = name,
            E::Priority { priority } => d.priority = priority,
            E::Removed => d.removed = true,
            _ => {}
        }
    }

    event_created_child!(State, KdeOutputDeviceV2, [
        kde_output_device_v2::EVT_MODE_OPCODE => (KdeOutputDeviceModeV2, ()),
    ]);
}

impl Dispatch<KdeOutputDeviceModeV2, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &KdeOutputDeviceModeV2,
        event: kde_output_device_mode_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use kde_output_device_mode_v2::Event as E;
        let Some(m) = state.mode(proxy) else {
            return;
        };
        match event {
            E::Size { width, height } => {
                m.mode.width = width.max(0) as u32;
                m.mode.height = height.max(0) as u32;
            }
            E::Refresh { refresh } => m.mode.refresh_mhz = refresh.max(0) as u32,
            E::Preferred => m.mode.preferred = true,
            E::Removed => m.removed = true,
            _ => {}
        }
    }
}

impl Dispatch<KdeOutputManagementV2, ()> for State {
    fn event(
        _: &mut Self,
        _: &KdeOutputManagementV2,
        _: <KdeOutputManagementV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KdeOutputConfigurationV2, ()> for State {
    fn event(
        state: &mut Self,
        _: &KdeOutputConfigurationV2,
        event: kde_output_configuration_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use kde_output_configuration_v2::Event as E;
        match event {
            E::Applied => state.result = Some(Ok(())),
            E::Failed => {
                let why = state.reason.take().unwrap_or_else(|| "no reason given".into());
                state.result = Some(Err(why));
            }
            E::FailureReason { reason } => state.reason = Some(reason),
        }
    }
}
