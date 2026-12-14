//! Health check: "What's wrong with my computer?"
//!
//! Reads the state that the owning services already publish and turns it
//! into plain-English findings, each with a one-click fix where a safe one
//! exists. Shared by Settings → Health check and the assistant (mados-ai),
//! like the other clients in this crate. Nothing here needs privileges:
//!
//! | Area | Source |
//! |---|---|
//! | storage | `statvfs` of the writable filesystems (mados-core) |
//! | memory, processor | `/proc/meminfo`, `/proc/loadavg`, `/proc/<pid>/status` |
//! | battery | UPower ([`crate::power`]) |
//! | network | NetworkManager ([`crate::network`]) |
//! | updates | `org.mados.System1.GetUpdateStatus` (bootc deployments) |
//! | services | systemd `ListUnitsByPatterns(["failed"])`, system and user managers |
//!
//! A [`Fix`] is a closed set of actions, never a command. Running one is up to
//! the caller, after the user confirms: Settings calls the owning service
//! itself, the assistant turns it into an `Intent` that goes through its
//! policy. [`restart_failed_unit`] is the only fix implemented here; it asks
//! systemd, which authorizes system services with its own polkit action
//! (`org.freedesktop.systemd1.manage-units`, administrator) and the user's own
//! services without a prompt.

use crate::network::NetworkStatus;
use crate::power::Battery;
use crate::UpdateStatus;
use futures_util::StreamExt;
use mados_core::sysinfo::{format_bytes, Probe, StorageInfo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use zbus::zvariant::OwnedObjectPath;
use zbus::Connection;

pub const HEALTH_SCHEMA: u32 = 1;

const SYSTEMD_SERVICE: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";

/// How much a finding matters; findings are sorted by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Something is broken or about to be.
    Problem,
    /// Worth attention soon.
    Warning,
    /// Good to know; nothing is wrong.
    Info,
}

/// Settings pages a fix may open (`mados-settings --page=` names).
pub const FIX_PAGES: [&str; 5] = ["storage", "network", "updates", "power", "apps"];

/// A safe, one-click fix. Closed set: never a command or a file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "fix", rename_all = "snake_case", deny_unknown_fields)]
pub enum Fix {
    /// Show a Settings page (one of [`FIX_PAGES`]); changes nothing.
    OpenSettings { page: String },
    /// Turn the Wi-Fi radio on (NetworkManager).
    TurnWifiOn,
    /// Restart the computer to finish installing an update.
    Restart,
    /// Show what can be cleaned safely (trash, old caches and logs, unused
    /// runtimes) and clean it after the user agrees ([`crate::cleanup`]).
    FreeUpSpace,
    /// Start a failed service again (systemd `RestartUnit`); `user` for the
    /// user's own service manager.
    RestartService { unit: String, user: bool },
}

impl Fix {
    /// Button label.
    pub fn label(&self) -> String {
        match self {
            Fix::OpenSettings { page } => format!("Open {} settings", page_title(page)),
            Fix::TurnWifiOn => "Turn Wi-Fi on".into(),
            Fix::Restart => "Restart now".into(),
            Fix::FreeUpSpace => "Free up space".into(),
            Fix::RestartService { .. } => "Try again".into(),
        }
    }

    /// Question asked before the fix runs, or None for fixes that change
    /// nothing (opening a page).
    pub fn question(&self) -> Option<String> {
        match self {
            // Shows what can be cleaned; the cleanup asks with the amounts.
            Fix::OpenSettings { .. } | Fix::FreeUpSpace => None,
            Fix::TurnWifiOn => Some("Turn Wi-Fi on?".into()),
            Fix::Restart => Some("Restart the computer now to finish the update? Unsaved work may be lost.".into()),
            Fix::RestartService { unit, user } => Some(format!(
                "Start the service \"{unit}\" again?{}",
                if *user {
                    ""
                } else {
                    " This needs an administrator password."
                }
            )),
        }
    }
}

/// Sidebar title of a Settings page a fix opens.
pub fn page_title(page: &str) -> &str {
    match page {
        "storage" => "Storage",
        "network" => "Network & Wi-Fi",
        "updates" => "Updates",
        "power" => "Power",
        "apps" => "Applications",
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Finding {
    /// Stable id, e.g. `disk-full:/var` or `service-failed:cups.service`.
    pub id: String,
    pub severity: Severity,
    /// One short sentence: what is wrong.
    pub title: String,
    /// Why it matters and what helps, in plain English.
    pub detail: String,
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct HealthReport {
    pub schema: u32,
    /// Most important first.
    pub findings: Vec<Finding>,
    /// Areas that were looked at ("storage", "memory", …).
    pub checked: Vec<String>,
    /// Areas that could not be checked, with the reason.
    pub skipped: Vec<(String, String)>,
}

impl HealthReport {
    pub fn count(&self, severity: Severity) -> usize {
        self.findings.iter().filter(|f| f.severity == severity).count()
    }

    /// One line for the top of the report.
    pub fn headline(&self) -> String {
        let (p, w) = (self.count(Severity::Problem), self.count(Severity::Warning));
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        match (p, w) {
            (0, 0) => "Everything looks fine.".into(),
            (0, w) => format!("{} worth a look.", plural(w, "thing is", "things are")),
            (p, 0) => format!("Found {}.", plural(p, "problem", "problems")),
            (p, w) => format!(
                "Found {} and {} worth a look.",
                plural(p, "problem", "problems"),
                plural(w, "thing", "more things")
            ),
        }
    }

    /// The whole report as text (the assistant's answer).
    pub fn summary(&self) -> String {
        let mut lines = vec![self.headline()];
        for f in &self.findings {
            lines.push(format!("• {} {}", f.title, f.detail));
        }
        if self.findings.is_empty() && !self.checked.is_empty() {
            lines.push(format!("I checked {}.", join_and(&self.checked)));
        }
        if !self.skipped.is_empty() {
            let names: Vec<String> = self.skipped.iter().map(|(a, _)| a.clone()).collect();
            lines.push(format!("I couldn't check {}.", join_and(&names)));
        }
        lines.join("\n")
    }
}

fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A unit systemd reports as failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct FailedUnit {
    pub name: String,
    pub description: String,
}

/// Memory and processor numbers from `/proc`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Load {
    pub mem_total_kib: u64,
    pub mem_available_kib: u64,
    /// One-minute load average and number of logical CPUs.
    pub load1: f64,
    pub cpus: usize,
    /// Largest processes by resident memory: (name, KiB).
    pub top_memory: Vec<(String, u64)>,
}

/// Everything the check looks at; `Err` = could not be read (the reason).
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub storage: Vec<StorageInfo>,
    pub load: Option<Load>,
    pub battery: Option<Result<Option<Battery>, String>>,
    pub network: Option<Result<NetworkStatus, String>>,
    pub updates: Option<Result<UpdateStatus, String>>,
    pub failed_units: Option<Result<Vec<FailedUnit>, String>>,
    pub failed_user_units: Option<Result<Vec<FailedUnit>, String>>,
}

// ------------------------------------------------------------------ rules

/// Free space below this share of the disk is a warning, below half of it a problem.
const DISK_LOW_PERCENT: u64 = 10;
/// Less free space than this is always a problem.
const DISK_CRITICAL_BYTES: u64 = 1 << 30;
const MEMORY_LOW_PERCENT: u64 = 10;
/// Battery health (full charge vs. design capacity) below this is worn.
const BATTERY_WORN_PERCENT: f64 = 60.0;
const BATTERY_AGING_PERCENT: f64 = 80.0;
/// Failed services listed one by one; more are summed up.
const MAX_UNITS: usize = 4;

/// Turns inputs into findings. Pure, so every rule is unit-tested.
pub fn evaluate(i: &Inputs) -> HealthReport {
    let mut r = HealthReport {
        schema: HEALTH_SCHEMA,
        ..Default::default()
    };
    storage(&i.storage, &mut r);
    if let Some(load) = &i.load {
        memory_and_cpu(load, &mut r);
    } else {
        r.skipped.push(("memory".into(), "/proc is not readable".into()));
    }
    match &i.battery {
        Some(Ok(b)) => {
            r.checked.push("battery".into());
            if let Some(b) = b {
                battery(b, &mut r);
            }
        }
        Some(Err(e)) => r.skipped.push(("battery".into(), e.clone())),
        None => {}
    }
    match &i.network {
        Some(Ok(n)) => {
            r.checked.push("network".into());
            network(n, &mut r);
        }
        Some(Err(e)) => r.skipped.push(("network".into(), e.clone())),
        None => {}
    }
    match &i.updates {
        Some(Ok(u)) if u.available => {
            r.checked.push("updates".into());
            updates(u, &mut r);
        }
        // Not an image-based (bootc) system, e.g. a development machine.
        Some(Ok(_)) => {}
        Some(Err(e)) => r.skipped.push(("updates".into(), e.clone())),
        None => {}
    }
    for (units, user) in [(&i.failed_units, false), (&i.failed_user_units, true)] {
        let area = if user { "your services" } else { "system services" };
        match units {
            Some(Ok(u)) => {
                r.checked.push(area.into());
                services(u, user, &mut r);
            }
            Some(Err(e)) => r.skipped.push((area.into(), e.clone())),
            None => {}
        }
    }
    // Stable: equal severities keep the order above.
    r.findings.sort_by_key(|f| f.severity);
    r
}

fn open(page: &str) -> Option<Fix> {
    Some(Fix::OpenSettings { page: page.into() })
}

fn disk_name(mount: &str) -> String {
    match mount {
        "/" => "the system disk".into(),
        // bootc: /var holds home folders, apps and everything else that changes.
        "/var" => "the disk with your files and apps".into(),
        other => format!("the disk at {other}"),
    }
}

fn storage(disks: &[StorageInfo], r: &mut HealthReport) {
    let writable: Vec<&StorageInfo> = disks.iter().filter(|d| !d.read_only && d.total_bytes > 0).collect();
    if writable.is_empty() {
        r.skipped.push(("storage".into(), "no writable disk found".into()));
        return;
    }
    r.checked.push("storage".into());
    for d in writable {
        let percent = d.available_bytes.saturating_mul(100) / d.total_bytes;
        let critical = d.available_bytes < DISK_CRITICAL_BYTES || percent < DISK_LOW_PERCENT / 2;
        if !critical && percent >= DISK_LOW_PERCENT {
            continue;
        }
        let free = format!(
            "Only {} of {} is free on {}.",
            format_bytes(d.available_bytes),
            format_bytes(d.total_bytes),
            disk_name(&d.mount_point)
        );
        r.findings.push(Finding {
            id: format!("disk-low:{}", d.mount_point),
            severity: if critical { Severity::Problem } else { Severity::Warning },
            title: if critical {
                "Your disk is almost full.".into()
            } else {
                "Disk space is running low.".into()
            },
            detail: format!(
                "{free} {}",
                if critical {
                    "Apps can fail to save files and updates can't install. Free up space safely, or remove files or apps you don't need."
                } else {
                    "Freeing up space (trash, old caches and logs) keeps the computer working well."
                }
            ),
            fix: Some(Fix::FreeUpSpace),
        });
    }
}

fn memory_and_cpu(l: &Load, r: &mut HealthReport) {
    r.checked.push("memory".into());
    r.checked.push("processor".into());
    let top: Vec<String> = l
        .top_memory
        .iter()
        .map(|(n, kib)| format!("{n} ({})", format_bytes(kib * 1024)))
        .collect();
    if let Some(percent) = (l.mem_available_kib * 100).checked_div(l.mem_total_kib) {
        if percent < MEMORY_LOW_PERCENT {
            let mut detail = format!(
                "{} of {} is free, so apps get slow.",
                format_bytes(l.mem_available_kib * 1024),
                format_bytes(l.mem_total_kib * 1024)
            );
            if !top.is_empty() {
                detail.push_str(&format!(" The apps using the most are {}.", join_and(&top)));
            }
            detail.push_str(" Closing apps you aren't using frees memory.");
            r.findings.push(Finding {
                id: "memory-low".into(),
                severity: if percent < MEMORY_LOW_PERCENT / 2 {
                    Severity::Problem
                } else {
                    Severity::Warning
                },
                title: "Memory is nearly full.".into(),
                detail,
                fix: None,
            });
        }
    }
    if l.cpus > 0 && l.load1 > l.cpus as f64 * 1.5 {
        r.findings.push(Finding {
            id: "cpu-busy".into(),
            severity: Severity::Warning,
            title: "The processor is very busy.".into(),
            detail: format!(
                "It has more work than it can keep up with (load {:.1} on {} threads), so everything feels slow. \
                 It usually settles once a big task, such as an install or a game, finishes.",
                l.load1, l.cpus
            ),
            fix: None,
        });
    }
}

fn battery(b: &Battery, r: &mut HealthReport) {
    if b.on_battery && b.percent <= 20.0 {
        let critical = b.percent <= 10.0;
        r.findings.push(Finding {
            id: "battery-low".into(),
            severity: if critical { Severity::Problem } else { Severity::Warning },
            title: format!("The battery is low ({:.0}%).", b.percent),
            detail: "Plug in the charger soon. The power saver mode in Power settings makes the rest last longer."
                .into(),
            fix: open("power"),
        });
    }
    if let Some(cap) = b.capacity.filter(|c| *c > 0.0 && *c < BATTERY_AGING_PERCENT) {
        let worn = cap < BATTERY_WORN_PERCENT;
        r.findings.push(Finding {
            id: "battery-worn".into(),
            severity: if worn { Severity::Warning } else { Severity::Info },
            title: if worn {
                "The battery is worn out.".into()
            } else {
                "The battery has aged.".into()
            },
            detail: format!(
                "It holds {cap:.0}% of the charge it held when it was new, so it runs out sooner. {}",
                if worn {
                    "A new battery would fix this."
                } else {
                    "That is normal wear; nothing needs doing yet."
                }
            ),
            fix: None,
        });
    }
}

fn network(n: &NetworkStatus, r: &mut HealthReport) {
    let devices: Vec<_> = n.devices.iter().filter(|d| d.kind != "loopback").collect();
    if devices.is_empty() {
        r.findings.push(Finding {
            id: "network-no-adapter".into(),
            severity: Severity::Warning,
            title: "No network adapter was found.".into(),
            detail: "The computer can't go online without one. A USB network adapter or a driver update may help."
                .into(),
            fix: None,
        });
        return;
    }
    let connected: Vec<_> = devices.iter().filter(|d| d.connected).collect();
    if connected.is_empty() {
        let wifi = n.has_wifi_device();
        let (title, detail, fix) = if wifi && !n.wifi_hardware_enabled {
            (
                "You're offline: Wi-Fi is turned off by a switch.",
                "Use the Wi-Fi key or switch on the computer (often a key with an antenna or airplane icon).",
                None,
            )
        } else if wifi && !n.wifi_enabled {
            (
                "You're offline: Wi-Fi is off.",
                "Turn it on to join a network.",
                Some(Fix::TurnWifiOn),
            )
        } else {
            (
                "You're not connected to a network.",
                "Choose a Wi-Fi network, or check that the network cable is plugged in.",
                open("network"),
            )
        };
        r.findings.push(Finding {
            id: "network-offline".into(),
            severity: Severity::Problem,
            title: title.into(),
            detail: detail.into(),
            fix,
        });
        return;
    }
    let name = connected[0]
        .connection
        .as_deref()
        .map(|c| format!(" \"{c}\""))
        .unwrap_or_default();
    match n.connectivity.as_str() {
        "none" | "limited" => r.findings.push(Finding {
            id: "network-no-internet".into(),
            severity: Severity::Problem,
            title: format!("Connected to{name}, but the internet doesn't work."),
            detail: "The network itself may be down. Restarting the router often helps, or try another network.".into(),
            fix: open("network"),
        }),
        "captive portal" => r.findings.push(Finding {
            id: "network-sign-in".into(),
            severity: Severity::Warning,
            title: format!("The network{name} wants you to sign in."),
            detail: "Open any web page in the browser to see its sign-in page.".into(),
            fix: None,
        }),
        _ => {}
    }
}

fn updates(u: &UpdateStatus, r: &mut HealthReport) {
    let version = |d: &crate::Deployment| d.version.clone().unwrap_or_else(|| "a newer version".into());
    if let Some(staged) = &u.staged {
        r.findings.push(Finding {
            id: "update-pending-restart".into(),
            severity: Severity::Info,
            title: "An update is ready.".into(),
            detail: format!("Version {} is installed and starts after a restart.", version(staged)),
            fix: Some(Fix::Restart),
        });
    }
    // The previous deployment is newer than the running one: the newest
    // update was undone, by the automatic rollback after a failed start
    // (ADR-004) or by hand.
    if let (Some(booted), Some(rollback)) = (&u.booted, &u.rollback) {
        if let (Some(bt), Some(rt)) = (&booted.timestamp, &rollback.timestamp) {
            if rt > bt && u.staged.is_none() {
                r.findings.push(Finding {
                    id: "update-rolled-back".into(),
                    severity: Severity::Warning,
                    title: "The last update was undone.".into(),
                    detail: format!(
                        "Version {} was installed, but the computer is running the earlier version {}. \
                         That happens when an update doesn't start correctly, or after going back by hand. \
                         Your files are not affected; a later update can be installed as usual.",
                        version(rollback),
                        booted.version.as_deref().unwrap_or("")
                    ),
                    fix: open("updates"),
                });
            }
        }
    }
}

fn services(units: &[FailedUnit], user: bool, r: &mut HealthReport) {
    for u in units.iter().take(MAX_UNITS) {
        let what = if u.description.is_empty() || u.description == u.name {
            format!("\"{}\"", u.name)
        } else {
            format!("\"{}\" ({})", u.description, u.name)
        };
        let fix = (u.name.ends_with(".service") && valid_unit_name(&u.name)).then(|| Fix::RestartService {
            unit: u.name.clone(),
            user,
        });
        r.findings.push(Finding {
            id: format!("{}-failed:{}", if user { "user-service" } else { "service" }, u.name),
            severity: Severity::Problem,
            title: if user {
                "One of your background services stopped working.".into()
            } else {
                "A system service stopped working.".into()
            },
            detail: format!(
                "{what} stopped with an error.{}",
                if fix.is_some() {
                    " Starting it again often helps. If it keeps failing, an update may fix it."
                } else {
                    ""
                }
            ),
            fix,
        });
    }
    if units.len() > MAX_UNITS {
        r.findings.push(Finding {
            id: format!("{}-failed:more", if user { "user-service" } else { "service" }),
            severity: Severity::Problem,
            title: format!("{} more services stopped working.", units.len() - MAX_UNITS),
            detail: units[MAX_UNITS..]
                .iter()
                .map(|u| u.name.clone())
                .collect::<Vec<_>>()
                .join(", "),
            fix: None,
        });
    }
}

/// systemd unit names: letters, digits and `:-_.\@`, at most 255 bytes, with a type suffix.
pub fn valid_unit_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name.contains('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":-_.\\@".contains(&b))
}

// ---------------------------------------------------------------- gather

/// Memory, load and the largest processes, relative to `root`.
pub fn read_load(root: &Path) -> Option<Load> {
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).ok();
    let mem: HashMap<String, u64> = read("proc/meminfo")?
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.trim_end_matches(':').to_string(), it.next()?.parse().ok()?))
        })
        .collect();
    let load1 = read("proc/loadavg")?.split_whitespace().next()?.parse().ok()?;
    let cpus = read("proc/cpuinfo")
        .map(|c| c.lines().filter(|l| l.starts_with("processor")).count())
        .filter(|n| *n > 0)
        .unwrap_or(1);
    Some(Load {
        mem_total_kib: *mem.get("MemTotal")?,
        mem_available_kib: *mem.get("MemAvailable")?,
        load1,
        cpus,
        top_memory: top_memory_processes(root, 3),
    })
}

/// The `n` processes using the most memory: (name, resident KiB).
pub fn top_memory_processes(root: &Path, n: usize) -> Vec<(String, u64)> {
    let Ok(rd) = std::fs::read_dir(root.join("proc")) else {
        return Vec::new();
    };
    let mut procs: Vec<(String, u64)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|e| {
            let status = std::fs::read_to_string(e.path().join("status")).ok()?;
            let mut name = None;
            let mut rss = None;
            for l in status.lines() {
                if let Some(v) = l.strip_prefix("Name:") {
                    name = Some(v.trim().to_string());
                } else if let Some(v) = l.strip_prefix("VmRSS:") {
                    rss = v.split_whitespace().next().and_then(|x| x.parse().ok());
                }
            }
            Some((name?, rss?))
        })
        .collect();
    procs.sort_by_key(|p| std::cmp::Reverse(p.1));
    procs.truncate(n);
    procs
}

fn describe(e: &zbus::Error) -> String {
    let unknown = match e {
        zbus::Error::FDO(f) => matches!(**f, zbus::fdo::Error::ServiceUnknown(_)),
        zbus::Error::MethodError(name, _, _) => name.as_str().ends_with("ServiceUnknown"),
        _ => false,
    };
    if unknown {
        "the service is not running".into()
    } else {
        e.to_string()
    }
}

async fn systemd(conn: &Connection) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::Proxy::new(conn, SYSTEMD_SERVICE, SYSTEMD_PATH, SYSTEMD_MANAGER).await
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

/// Units the service manager on `conn` reports as failed.
pub async fn failed_units(conn: &Connection) -> zbus::Result<Vec<FailedUnit>> {
    let rows: Vec<UnitRow> = systemd(conn)
        .await?
        .call("ListUnitsByPatterns", &(vec!["failed"], Vec::<&str>::new()))
        .await?;
    let mut units: Vec<FailedUnit> = rows
        .into_iter()
        .map(|r| FailedUnit {
            name: r.0,
            description: r.1,
        })
        .collect();
    units.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(units)
}

/// Reads every area. `system` / `session` are the buses (None = unavailable).
pub async fn gather(system: Option<&Connection>, session: Option<&Connection>, root: &Path) -> Inputs {
    const NO_BUS: &str = "the system bus is not available";
    let mut i = Inputs {
        storage: Probe::with_root(root).storage(),
        load: read_load(root),
        ..Default::default()
    };
    match system {
        Some(bus) => {
            i.battery = Some(crate::power::battery(bus).await.map_err(|e| describe(&e)));
            i.network = Some(crate::network::status(bus).await.map_err(|e| describe(&e)));
            i.updates = Some(
                async {
                    let json = crate::SystemProxy::new(bus).await?.get_update_status().await?;
                    serde_json::from_str::<UpdateStatus>(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
                }
                .await
                .map_err(|e| describe(&e)),
            );
            i.failed_units = Some(failed_units(bus).await.map_err(|e| describe(&e)));
        }
        None => {
            i.battery = Some(Err(NO_BUS.into()));
            i.network = Some(Err(NO_BUS.into()));
            i.updates = Some(Err(NO_BUS.into()));
            i.failed_units = Some(Err(NO_BUS.into()));
        }
    }
    if let Some(bus) = session {
        i.failed_user_units = Some(failed_units(bus).await.map_err(|e| describe(&e)));
    }
    i
}

/// Runs the whole check.
pub async fn check(system: Option<&Connection>, session: Option<&Connection>, root: &Path) -> HealthReport {
    evaluate(&gather(system, session, root).await)
}

// ------------------------------------------------------------------- fix

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartError {
    /// Not a valid `.service` name.
    InvalidName,
    /// The unit is not failed (any more), so there is nothing to fix.
    NotFailed,
    /// systemd (or polkit) refused.
    Refused(String),
    /// The restart job ended without success (systemd's job result).
    Failed(String),
}

impl std::fmt::Display for RestartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RestartError::InvalidName => write!(f, "That is not a service name."),
            RestartError::NotFailed => write!(f, "That service is not failed any more; nothing to fix."),
            RestartError::Refused(e) => write!(f, "{e}"),
            RestartError::Failed(result) => write!(f, "It stopped again (systemd: {result})."),
        }
    }
}

/// Starts a failed `.service` again through the service manager on `conn`
/// and waits for systemd's job to finish. Only units that are failed right
/// now are restarted, so this cannot be used to restart arbitrary services.
pub async fn restart_failed_unit(conn: &Connection, unit: &str) -> Result<(), RestartError> {
    if !unit.ends_with(".service") || !valid_unit_name(unit) {
        return Err(RestartError::InvalidName);
    }
    let failed = failed_units(conn)
        .await
        .map_err(|e| RestartError::Refused(describe(&e)))?;
    if !failed.iter().any(|u| u.name == unit) {
        return Err(RestartError::NotFailed);
    }
    let proxy = systemd(conn).await.map_err(|e| RestartError::Refused(e.to_string()))?;
    // systemd sends job signals only to subscribed clients; subscribe and
    // listen before starting so the end of the job cannot be missed.
    let _ = proxy.call::<_, _, ()>("Subscribe", &()).await;
    let mut removed = proxy
        .receive_signal("JobRemoved")
        .await
        .map_err(|e| RestartError::Refused(e.to_string()))?;
    let job: OwnedObjectPath = proxy
        .call_with_flags(
            "RestartUnit",
            zbus::proxy::MethodFlags::AllowInteractiveAuth.into(),
            &(unit, "replace"),
        )
        .await
        .map_err(|e| RestartError::Refused(refusal(&e)))?
        .ok_or_else(|| RestartError::Refused("no job".into()))?;
    while let Some(msg) = removed.next().await {
        let Ok((_, path, _, result)) = msg.body().deserialize::<(u32, OwnedObjectPath, String, String)>() else {
            continue;
        };
        if path == job {
            let _ = proxy.call::<_, _, ()>("Unsubscribe", &()).await;
            return if result == "done" {
                Ok(())
            } else {
                Err(RestartError::Failed(result))
            };
        }
    }
    Err(RestartError::Refused("the service manager went away".into()))
}

fn refusal(e: &zbus::Error) -> String {
    let s = e.to_string();
    if s.contains("AccessDenied") || s.contains("InteractiveAuthorizationRequired") || s.contains("not authorized") {
        "Not authorized: starting a system service needs an administrator.".into()
    } else {
        describe(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::NetDevice;
    use crate::Deployment;

    fn disk(mp: &str, total_gib: u64, free_mib: u64) -> StorageInfo {
        StorageInfo {
            mount_point: mp.into(),
            total_bytes: total_gib << 30,
            available_bytes: free_mib << 20,
            read_only: false,
        }
    }

    fn ids(r: &HealthReport) -> Vec<&str> {
        r.findings.iter().map(|f| f.id.as_str()).collect()
    }

    fn healthy_load() -> Load {
        Load {
            mem_total_kib: 8 << 20,
            mem_available_kib: 4 << 20,
            load1: 0.5,
            cpus: 4,
            top_memory: vec![("firefox".into(), 900 << 10)],
        }
    }

    fn online() -> NetworkStatus {
        NetworkStatus {
            schema: 1,
            state: "connected (global)".into(),
            connectivity: "full".into(),
            wifi_enabled: true,
            wifi_hardware_enabled: true,
            devices: vec![
                NetDevice {
                    interface: "lo".into(),
                    kind: "loopback".into(),
                    connected: true,
                    ..Default::default()
                },
                NetDevice {
                    interface: "wlp2s0".into(),
                    kind: "wifi".into(),
                    connected: true,
                    connection: Some("Home".into()),
                    ..Default::default()
                },
            ],
        }
    }

    fn healthy() -> Inputs {
        Inputs {
            storage: vec![
                // bootc's read-only system image looks full and is ignored.
                StorageInfo {
                    mount_point: "/".into(),
                    total_bytes: 5 << 30,
                    available_bytes: 0,
                    read_only: true,
                },
                disk("/var", 100, 60 << 10),
            ],
            load: Some(healthy_load()),
            battery: Some(Ok(None)),
            network: Some(Ok(online())),
            updates: Some(Ok(UpdateStatus {
                schema: 1,
                available: true,
                ..Default::default()
            })),
            failed_units: Some(Ok(vec![])),
            failed_user_units: Some(Ok(vec![])),
        }
    }

    #[test]
    fn healthy_system_has_no_findings() {
        let r = evaluate(&healthy());
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        assert!(r.skipped.is_empty(), "{:?}", r.skipped);
        assert_eq!(r.headline(), "Everything looks fine.");
        assert!(
            r.summary().contains("I checked storage, memory, processor"),
            "{}",
            r.summary()
        );
    }

    #[test]
    fn disk_thresholds() {
        let mut i = healthy();
        i.storage = vec![disk("/var", 100, 8 << 10)];
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["disk-low:/var"]);
        assert_eq!(r.findings[0].severity, Severity::Warning);
        assert_eq!(r.findings[0].fix, Some(Fix::FreeUpSpace));
        assert!(
            r.findings[0].detail.contains("8.0 GiB of 100.0 GiB"),
            "{}",
            r.findings[0].detail
        );

        i.storage = vec![disk("/var", 100, 3 << 10)];
        assert_eq!(evaluate(&i).findings[0].severity, Severity::Problem);
        // A small disk: 10% free but under 1 GiB is still critical.
        i.storage = vec![disk("/", 8, 900)];
        let r = evaluate(&i);
        assert_eq!(r.findings[0].severity, Severity::Problem);
        assert!(r.findings[0].detail.contains("the system disk"));
    }

    #[test]
    fn memory_names_the_biggest_apps() {
        let mut i = healthy();
        i.load = Some(Load {
            mem_available_kib: 600 << 10,
            ..healthy_load()
        });
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["memory-low"]);
        assert!(
            r.findings[0].detail.contains("firefox (900.0 MiB)"),
            "{}",
            r.findings[0].detail
        );
        assert_eq!(r.findings[0].fix, None, "closing apps is the user's choice");

        i.load = Some(Load {
            load1: 9.0,
            ..healthy_load()
        });
        assert_eq!(ids(&evaluate(&i)), ["cpu-busy"]);
    }

    #[test]
    fn battery_low_and_worn() {
        let mut i = healthy();
        i.battery = Some(Ok(Some(Battery {
            percent: 8.0,
            state: "discharging".into(),
            on_battery: true,
            capacity: Some(52.0),
            ..Default::default()
        })));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["battery-low", "battery-worn"]);
        assert_eq!(r.findings[0].severity, Severity::Problem);
        assert_eq!(r.findings[1].severity, Severity::Warning);
        assert!(r.findings[1].detail.contains("52%"));

        i.battery = Some(Ok(Some(Battery {
            percent: 8.0,
            on_battery: false,
            capacity: Some(75.0),
            ..Default::default()
        })));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["battery-worn"], "charging: not low");
        assert_eq!(r.findings[0].severity, Severity::Info);
    }

    #[test]
    fn network_offline_and_fixes() {
        let mut i = healthy();
        let mut n = online();
        n.devices[1].connected = false;
        n.wifi_enabled = false;
        i.network = Some(Ok(n.clone()));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["network-offline"]);
        assert_eq!(r.findings[0].fix, Some(Fix::TurnWifiOn));

        n.wifi_hardware_enabled = false;
        i.network = Some(Ok(n.clone()));
        assert_eq!(
            evaluate(&i).findings[0].fix,
            None,
            "a hardware switch can't be flipped from here"
        );

        n.wifi_hardware_enabled = true;
        n.wifi_enabled = true;
        i.network = Some(Ok(n));
        assert_eq!(evaluate(&i).findings[0].fix, open("network"));

        let mut n = online();
        n.connectivity = "limited".into();
        i.network = Some(Ok(n));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["network-no-internet"]);
        assert!(r.findings[0].title.contains("\"Home\""));
    }

    #[test]
    fn updates_waiting_and_rolled_back() {
        let dep = |v: &str, t: &str| Deployment {
            version: Some(v.into()),
            timestamp: Some(t.into()),
            ..Default::default()
        };
        let mut i = healthy();
        i.updates = Some(Ok(UpdateStatus {
            schema: 1,
            available: true,
            booted: Some(dep("0.1.0", "2026-12-01T00:00:00Z")),
            rollback: Some(dep("0.1.1", "2026-12-10T00:00:00Z")),
            ..Default::default()
        }));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["update-rolled-back"]);
        assert!(r.findings[0].detail.contains("0.1.1"), "{}", r.findings[0].detail);

        i.updates = Some(Ok(UpdateStatus {
            schema: 1,
            available: true,
            booted: Some(dep("0.1.1", "2026-12-10T00:00:00Z")),
            rollback: Some(dep("0.1.0", "2026-12-01T00:00:00Z")),
            staged: Some(dep("0.1.2", "2026-12-12T00:00:00Z")),
            ..Default::default()
        }));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["update-pending-restart"]);
        assert_eq!(r.findings[0].fix, Some(Fix::Restart));

        // Not a bootc system: nothing to say, nothing skipped.
        i.updates = Some(Ok(UpdateStatus::default()));
        let r = evaluate(&i);
        assert!(r.findings.is_empty() && r.skipped.is_empty());
    }

    #[test]
    fn failed_services_offer_a_restart() {
        let mut i = healthy();
        i.failed_units = Some(Ok(vec![
            FailedUnit {
                name: "cups.service".into(),
                description: "CUPS Scheduler".into(),
            },
            FailedUnit {
                name: "var-mnt.mount".into(),
                description: "/var/mnt".into(),
            },
        ]));
        i.failed_user_units = Some(Ok(vec![FailedUnit {
            name: "app-sync.service".into(),
            description: String::new(),
        }]));
        let r = evaluate(&i);
        assert_eq!(
            ids(&r),
            [
                "service-failed:cups.service",
                "service-failed:var-mnt.mount",
                "user-service-failed:app-sync.service"
            ]
        );
        assert_eq!(
            r.findings[0].fix,
            Some(Fix::RestartService {
                unit: "cups.service".into(),
                user: false
            })
        );
        assert_eq!(r.findings[1].fix, None, "only services are restarted");
        assert!(r.findings[2].detail.starts_with("\"app-sync.service\" stopped"));

        let many: Vec<FailedUnit> = (0..7)
            .map(|n| FailedUnit {
                name: format!("s{n}.service"),
                description: String::new(),
            })
            .collect();
        i.failed_units = Some(Ok(many));
        i.failed_user_units = Some(Ok(vec![]));
        let r = evaluate(&i);
        assert_eq!(r.findings.len(), MAX_UNITS + 1);
        assert_eq!(r.findings.last().unwrap().title, "3 more services stopped working.");
    }

    #[test]
    fn findings_are_sorted_and_summarised() {
        let mut i = healthy();
        i.battery = Some(Ok(Some(Battery {
            percent: 90.0,
            capacity: Some(75.0),
            ..Default::default()
        })));
        i.storage = vec![disk("/var", 100, 500)];
        i.network = Some(Err("the service is not running".into()));
        let r = evaluate(&i);
        assert_eq!(ids(&r), ["disk-low:/var", "battery-worn"]);
        assert_eq!(r.headline(), "Found 1 problem.");
        let s = r.summary();
        assert!(s.contains("• Your disk is almost full."), "{s}");
        assert!(s.ends_with("I couldn't check network."), "{s}");
    }

    #[test]
    fn unit_names() {
        assert!(valid_unit_name("cups.service"));
        assert!(valid_unit_name("getty@tty1.service"));
        assert!(valid_unit_name("systemd-fsck@dev-disk-by\\x2duuid-1.service"));
        assert!(!valid_unit_name("a b.service"));
        assert!(!valid_unit_name("x;rm.service"));
        assert!(!valid_unit_name(".service"));
        assert!(!valid_unit_name("noext"));
    }

    #[test]
    fn fixes_are_strict_json() {
        let f = Fix::RestartService {
            unit: "cups.service".into(),
            user: false,
        };
        let j = serde_json::to_string(&f).unwrap();
        assert_eq!(j, r#"{"fix":"restart_service","unit":"cups.service","user":false}"#);
        assert_eq!(serde_json::from_str::<Fix>(&j).unwrap(), f);
        assert!(serde_json::from_str::<Fix>(r#"{"fix":"run","cmd":"ls"}"#).is_err());
        assert_eq!(Fix::TurnWifiOn.label(), "Turn Wi-Fi on");
        assert_eq!(open("storage").unwrap().label(), "Open Storage settings");
        assert!(
            open("storage").unwrap().question().is_none(),
            "opening a page changes nothing"
        );
        assert!(f.question().unwrap().contains("administrator"));
    }
}
