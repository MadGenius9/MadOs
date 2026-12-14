//! Mock UPower, power-profiles service (tuned-ppd's newer bus name only),
//! systemd's Virtualization property and PowerDevil's refreshStatus: same
//! names, paths, interfaces and property names as the real services.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zbus::interface;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const BATTERY: &str = "/org/freedesktop/UPower/devices/battery_BAT0";
const AC: &str = "/org/freedesktop/UPower/devices/line_power_AC";

pub struct UPower {
    pub on_battery: bool,
    pub battery: bool,
}

#[interface(name = "org.freedesktop.UPower")]
impl UPower {
    #[zbus(property)]
    fn on_battery(&self) -> bool {
        self.on_battery
    }
    fn enumerate_devices(&self) -> Vec<OwnedObjectPath> {
        let mut v = vec![ObjectPath::try_from(AC).unwrap().into()];
        if self.battery {
            v.push(ObjectPath::try_from(BATTERY).unwrap().into());
        }
        v
    }
}

/// A UPower device: the display device, a battery or the AC adapter.
pub struct Device {
    pub kind: u32,
    pub present: bool,
    pub power_supply: bool,
    pub percentage: f64,
    pub state: u32,
    pub time_to_empty: i64,
    pub capacity: f64,
}

#[interface(name = "org.freedesktop.UPower.Device")]
impl Device {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> u32 {
        self.kind
    }
    #[zbus(property)]
    fn is_present(&self) -> bool {
        self.present
    }
    #[zbus(property)]
    fn power_supply(&self) -> bool {
        self.power_supply
    }
    #[zbus(property)]
    fn percentage(&self) -> f64 {
        self.percentage
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        self.state
    }
    #[zbus(property)]
    fn time_to_empty(&self) -> i64 {
        self.time_to_empty
    }
    #[zbus(property)]
    fn time_to_full(&self) -> i64 {
        0
    }
    #[zbus(property)]
    fn capacity(&self) -> f64 {
        self.capacity
    }
}

pub struct Profiles {
    pub active: String,
    pub deny: bool,
}

#[interface(name = "org.freedesktop.UPower.PowerProfiles")]
impl Profiles {
    #[zbus(property)]
    fn active_profile(&self) -> String {
        self.active.clone()
    }
    #[zbus(property)]
    fn set_active_profile(&mut self, value: String) -> zbus::fdo::Result<()> {
        if self.deny {
            return Err(zbus::fdo::Error::AccessDenied("not authorized".into()));
        }
        if !["power-saver", "balanced", "performance"].contains(&value.as_str()) {
            return Err(zbus::fdo::Error::InvalidArgs(format!("invalid profile {value}")));
        }
        self.active = value;
        Ok(())
    }
    #[zbus(property)]
    fn profiles(&self) -> Vec<HashMap<String, OwnedValue>> {
        // Listed out of order, as a service may; no performance profile.
        ["balanced", "power-saver"]
            .into_iter()
            .map(|p| {
                HashMap::from([
                    ("Profile".to_string(), OwnedValue::try_from(Value::from(p)).unwrap()),
                    (
                        "Driver".to_string(),
                        OwnedValue::try_from(Value::from("tuned")).unwrap(),
                    ),
                ])
            })
            .collect()
    }
    #[zbus(property)]
    fn performance_degraded(&self) -> String {
        String::new()
    }
}

pub struct Systemd {
    pub virtualization: String,
    /// Failed units: (name, description). Set from `MOCK_FAILED_UNITS`
    /// (comma-separated `name` or `name=Description`) when serving.
    pub failed: Arc<Mutex<Vec<(String, String)>>>,
    pub deny: bool,
    pub jobs: u32,
}

type UnitRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

#[interface(name = "org.freedesktop.systemd1.Manager")]
impl Systemd {
    #[zbus(property)]
    fn virtualization(&self) -> String {
        self.virtualization.clone()
    }

    fn list_units_by_patterns(&self, states: Vec<String>, _patterns: Vec<String>) -> Vec<UnitRow> {
        let root: OwnedObjectPath = ObjectPath::try_from("/").unwrap().into();
        if !states.iter().any(|s| s == "failed") {
            return Vec::new();
        }
        self.failed
            .lock()
            .unwrap()
            .iter()
            .map(|(name, desc)| {
                (
                    name.clone(),
                    desc.clone(),
                    "loaded".into(),
                    "failed".into(),
                    "failed".into(),
                    String::new(),
                    root.clone(),
                    0,
                    String::new(),
                    root.clone(),
                )
            })
            .collect()
    }

    fn subscribe(&self) {}

    fn unsubscribe(&self) {}

    /// Restarts a unit: it stops being failed unless its name contains
    /// "broken", whose job fails again.
    async fn restart_unit(
        &mut self,
        name: String,
        _mode: String,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        if self.deny {
            return Err(zbus::fdo::Error::AccessDenied(
                "Interactive authentication required.".into(),
            ));
        }
        self.jobs += 1;
        let job: OwnedObjectPath = ObjectPath::try_from(format!("/org/freedesktop/systemd1/job/{}", self.jobs))
            .unwrap()
            .into();
        let result = if name.contains("broken") {
            "failed"
        } else {
            self.failed.lock().unwrap().retain(|(n, _)| *n != name);
            "done"
        };
        Self::job_removed(&emitter, self.jobs, job.clone(), &name, result).await?;
        Ok(job)
    }

    #[zbus(signal)]
    async fn job_removed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        job: OwnedObjectPath,
        unit: &str,
        result: &str,
    ) -> zbus::Result<()>;
}

pub struct PowerDevil {
    pub reloads: Arc<Mutex<u32>>,
}

#[interface(name = "org.kde.Solid.PowerManagement")]
impl PowerDevil {
    #[zbus(name = "refreshStatus")]
    fn refresh_status(&self) {
        *self.reloads.lock().unwrap() += 1;
    }
}

pub struct Mock {
    pub upower: zbus::Connection,
    pub profiles: zbus::Connection,
    pub systemd: zbus::Connection,
    pub powerdevil: zbus::Connection,
    pub reloads: Arc<Mutex<u32>>,
    /// systemd's failed units (name, description); tests change them.
    pub failed: Arc<Mutex<Vec<(String, String)>>>,
}

/// Serves all four on `address`; `battery` adds a discharging laptop battery.
pub async fn serve(address: &str, battery: bool, deny: bool) -> Mock {
    let display = Device {
        kind: if battery { 2 } else { 0 },
        present: battery,
        power_supply: true,
        percentage: if battery { 84.0 } else { 0.0 },
        state: if battery { 2 } else { 0 },
        time_to_empty: if battery { 3 * 3600 + 12 * 60 } else { 0 },
        capacity: 0.0,
    };
    let mut b = zbus::connection::Builder::address(address)
        .unwrap()
        .name("org.freedesktop.UPower")
        .unwrap()
        .serve_at(
            "/org/freedesktop/UPower",
            UPower {
                on_battery: battery,
                battery,
            },
        )
        .unwrap()
        .serve_at("/org/freedesktop/UPower/devices/DisplayDevice", display)
        .unwrap()
        .serve_at(
            AC,
            Device {
                kind: 1,
                present: true,
                power_supply: true,
                percentage: 0.0,
                state: 0,
                time_to_empty: 0,
                capacity: 0.0,
            },
        )
        .unwrap();
    if battery {
        b = b
            .serve_at(
                BATTERY,
                Device {
                    kind: 2,
                    present: true,
                    power_supply: true,
                    percentage: 84.0,
                    state: 2,
                    time_to_empty: 3 * 3600 + 12 * 60,
                    capacity: 91.6,
                },
            )
            .unwrap();
    }
    let upower = b.build().await.unwrap();
    let profiles = zbus::connection::Builder::address(address)
        .unwrap()
        .name("org.freedesktop.UPower.PowerProfiles")
        .unwrap()
        .serve_at(
            "/org/freedesktop/UPower/PowerProfiles",
            Profiles {
                active: "balanced".into(),
                deny,
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let failed = Arc::new(Mutex::new(
        std::env::var("MOCK_FAILED_UNITS")
            .unwrap_or_default()
            .split(',')
            .filter(|n| !n.is_empty())
            .map(|n| match n.split_once('=') {
                Some((name, desc)) => (name.to_string(), desc.to_string()),
                None => (n.to_string(), String::new()),
            })
            .collect(),
    ));
    let systemd = zbus::connection::Builder::address(address)
        .unwrap()
        .name("org.freedesktop.systemd1")
        .unwrap()
        .serve_at(
            "/org/freedesktop/systemd1",
            Systemd {
                virtualization: if battery { String::new() } else { "kvm".into() },
                failed: failed.clone(),
                deny,
                jobs: 0,
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    let reloads = Arc::new(Mutex::new(0));
    let powerdevil = zbus::connection::Builder::address(address)
        .unwrap()
        .name("org.kde.Solid.PowerManagement")
        .unwrap()
        .serve_at(
            "/org/kde/Solid/PowerManagement",
            PowerDevil {
                reloads: reloads.clone(),
            },
        )
        .unwrap()
        .build()
        .await
        .unwrap();
    Mock {
        upower,
        profiles,
        systemd,
        powerdevil,
        reloads,
        failed,
    }
}
