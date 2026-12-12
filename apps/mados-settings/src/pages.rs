//! Settings pages. Each page shows real data or performs a real action through
//! the MadOS system API; anything not implemented says so explicitly.

use crate::bg;
use crate::widgets::{self, InfoGrid};
use gtk::glib;
use gtk::prelude::*;
use mados_api::power;
use mados_api::{AssistantProxyBlocking, AssistantReply, ReplyStatus, SystemProxyBlocking, UpdateStatus};
use mados_core::store::{self, StoreView};
use mados_core::sysinfo::{self, format_bytes, SessionEnv};
use mados_core::{Product, SystemInfo};
use std::cell::RefCell;
use std::rc::Rc;

fn product_name() -> String {
    Product::load().product.name
}

fn na() -> String {
    "Unavailable".into()
}

// ---------------------------------------------------------------- About

pub fn about(product: &Product) -> gtk::Widget {
    let (root, content) = widgets::page("About", None);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    let logo = gtk::Image::builder()
        .pixel_size(72)
        .icon_name("org.mados.Settings")
        .build();
    if let Some(path) = crate::logo_path() {
        logo.set_from_file(Some(path));
    }
    header.append(&logo);
    let names = gtk::Box::new(gtk::Orientation::Vertical, 4);
    names.append(
        &gtk::Label::builder()
            .label(&product.product.full_name)
            .xalign(0.0)
            .css_classes(["title-1"])
            .build(),
    );
    names.append(
        &gtk::Label::builder()
            .label(format!(
                "Version {} · {}",
                product.version.full(),
                product.product.tagline
            ))
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build(),
    );
    header.append(&names);
    content.append(&header);

    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    let refresh = gtk::Button::builder()
        .label("Refresh")
        .halign(gtk::Align::Start)
        .build();
    content.append(&refresh);

    let load = {
        let grid = grid.clone();
        move || {
            let grid = grid.clone();
            bg::run(
                || sysinfo::collect(&SessionEnv::from_process_env()),
                move |info| fill_about(&mut grid.borrow_mut(), &info),
            );
        }
    };
    load();
    refresh.connect_clicked(move |_| load());
    root.upcast()
}

fn fill_about(g: &mut InfoGrid, i: &SystemInfo) {
    g.clear();
    g.row("Version", &format!("{} {}", i.product_name, i.product_version));
    g.row(
        "Build ID",
        &i.build_id
            .clone()
            .unwrap_or_else(|| format!("Not a {} image build", i.product_name)),
    );
    if let Some(v) = &i.variant {
        g.row("Image variant", v);
    }
    g.row(
        "Base system",
        &i.base_os
            .clone()
            .or_else(|| i.os_pretty_name.clone())
            .unwrap_or_else(na),
    );
    g.row("Linux kernel", &i.kernel.clone().unwrap_or_else(na));
    g.row("Architecture", &i.architecture);
    g.row("Hostname", &i.hostname.clone().unwrap_or_else(na));
    g.row(
        "Processor",
        &i.cpu
            .as_ref()
            .map(|c| format!("{} ({} threads)", c.model, c.logical_cpus))
            .unwrap_or_else(na),
    );
    g.row(
        "Memory",
        &i.memory
            .as_ref()
            .map(|m| format_bytes(m.total_bytes))
            .unwrap_or_else(na),
    );
    if i.gpus.is_empty() {
        g.row("Graphics", &na());
    }
    for gpu in &i.gpus {
        let name: Vec<&str> = [gpu.vendor.as_deref(), gpu.model.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        let mut s = if name.is_empty() {
            gpu.card.clone()
        } else {
            name.join(" ")
        };
        if let Some(d) = &gpu.driver {
            s.push_str(&format!(" (driver: {d})"));
        }
        g.row("Graphics", &s);
    }
    let storage: Vec<String> = i
        .storage
        .iter()
        .map(|s| {
            format!(
                "{} free of {} ({})",
                format_bytes(s.available_bytes),
                format_bytes(s.total_bytes),
                s.mount_point
            )
        })
        .collect();
    g.row("Storage", &if storage.is_empty() { na() } else { storage.join("\n") });
    let session = match (&i.desktop, &i.session_type) {
        (Some(d), Some(t)) => format!("{d} on {t}"),
        (Some(d), None) => d.clone(),
        (None, Some(t)) => t.clone(),
        (None, None) => na(),
    };
    g.row("Desktop session", &session);
}

// ---------------------------------------------------------------- Storage

pub fn storage() -> gtk::Widget {
    let (root, content) = widgets::page("Storage", Some("Space on the system and data filesystems."));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&list);
    let l = list.clone();
    bg::run(
        || sysinfo::collect(&SessionEnv::default()).storage,
        move |entries| {
            if entries.is_empty() {
                l.append(&gtk::Label::new(Some("Storage information is unavailable.")));
            }
            for s in entries {
                let used = s.total_bytes.saturating_sub(s.available_bytes);
                let card = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(6)
                    .css_classes(["card"])
                    .build();
                card.append(
                    &gtk::Label::builder()
                        .label(&s.mount_point)
                        .xalign(0.0)
                        .css_classes(["heading"])
                        .build(),
                );
                let bar = gtk::LevelBar::builder().min_value(0.0).max_value(1.0).build();
                if s.total_bytes > 0 {
                    bar.set_value(used as f64 / s.total_bytes as f64);
                }
                card.append(&bar);
                card.append(
                    &gtk::Label::builder()
                        .label(format!(
                            "{} used · {} free · {} total",
                            format_bytes(used),
                            format_bytes(s.available_bytes),
                            format_bytes(s.total_bytes)
                        ))
                        .xalign(0.0)
                        .css_classes(["dim-label"])
                        .build(),
                );
                l.append(&card);
            }
        },
    );
    root.upcast()
}

// ---------------------------------------------------------------- Power

type LoadFn = Rc<dyn Fn()>;

/// Everything the Power page shows, read off the UI thread.
struct PowerRead {
    battery: zbus::Result<Option<power::Battery>>,
    profiles: zbus::Result<Option<power::PowerProfiles>>,
    platform: power::Platform,
    /// Idle settings on AC and on battery, with the file they come from.
    idle: Option<(std::path::PathBuf, power::IdleSettings, power::IdleSettings)>,
}

fn read_power() -> PowerRead {
    let (battery, profiles, platform) = match bg::system_bus() {
        Ok(conn) => zbus::block_on(async {
            (
                power::battery(conn.inner()).await,
                power::power_profiles(conn.inner()).await,
                power::platform(conn.inner()).await,
            )
        }),
        Err(e) => (Err(e.clone()), Err(e), power::Platform::default()),
    };
    let idle = power::powerdevil_config().map(|rc| {
        let ac = power::idle_settings(&rc, power::PowerSource::Ac, platform);
        let bat = power::idle_settings(&rc, power::PowerSource::Battery, platform);
        (rc, ac, bat)
    });
    PowerRead {
        battery,
        profiles,
        platform,
        idle,
    }
}

/// Idle timeout choices (seconds; `None` = never).
const IDLE_CHOICES: [Option<u32>; 9] = [
    None,
    Some(60),
    Some(120),
    Some(300),
    Some(600),
    Some(900),
    Some(1800),
    Some(3600),
    Some(7200),
];

fn idle_label(after: Option<u32>) -> String {
    match after {
        None => "Never".into(),
        Some(s) if s % 3600 == 0 => format!("After {} h", s / 3600),
        Some(s) if s >= 60 => format!("After {} min", s / 60),
        Some(s) => format!("After {s} s"),
    }
}

fn degraded_reason(reason: &str) -> String {
    match reason {
        "high-operating-temperature" => "Performance is reduced because the computer is hot.".into(),
        "lap-detected" => "Performance is reduced because the computer is on a lap.".into(),
        other => format!("Performance is reduced ({other})."),
    }
}

fn section(content: &gtk::Box, title: &str) {
    content.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .css_classes(["heading"])
            .margin_top(8)
            .build(),
    );
}

fn card() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["card"])
        .build()
}

/// A drop-down of idle timeouts showing `current`, which is added to the
/// choices when it is not one of them (set elsewhere, e.g. in KDE's settings).
fn idle_dropdown(current: Option<u32>) -> (gtk::DropDown, Vec<Option<u32>>) {
    let mut values: Vec<Option<u32>> = IDLE_CHOICES.to_vec();
    if !values.contains(&current) {
        values.push(current);
        values.sort_by_key(|v| v.unwrap_or(0));
    }
    let labels: Vec<String> = values.iter().map(|v| idle_label(*v)).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let dd = gtk::DropDown::from_strings(&labels);
    let pos = values.iter().position(|v| *v == current).unwrap_or(0);
    dd.set_selected(pos as u32);
    (dd, values)
}

pub fn power() -> gtk::Widget {
    let (root, content) = widgets::page("Power", None);

    section(&content, "Battery");
    let battery_card = card();
    let level = gtk::LevelBar::builder()
        .min_value(0.0)
        .max_value(100.0)
        .visible(false)
        .build();
    let battery_text = gtk::Label::builder().xalign(0.0).wrap(true).label("Reading…").build();
    let battery_note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .visible(false)
        .build();
    battery_card.append(&battery_text);
    battery_card.append(&level);
    battery_card.append(&battery_note);
    content.append(&battery_card);

    section(&content, "Power Mode");
    let mode_card = card();
    let modes = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    modes.add_css_class("linked");
    let mode_note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    mode_card.append(&modes);
    mode_card.append(&mode_note);
    content.append(&mode_card);

    section(&content, "Screen and Sleep");
    let idle_card = card();
    let idle_grid = gtk::Grid::builder().column_spacing(16).row_spacing(8).build();
    let idle_note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .label("When the computer is not in use.")
        .build();
    idle_card.append(&idle_note);
    idle_card.append(&idle_grid);
    content.append(&idle_card);

    let status = widgets::status_label();
    content.append(&status);
    let kde = gtk::Button::builder()
        .label("More in KDE System Settings")
        .halign(gtk::Align::Start)
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_powerdevilprofilesconfig")
            .spawn();
    });
    content.append(
        &gtk::Label::builder()
            .label("Lid, power button and battery charge limits are set in KDE System Settings.")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    content.append(&kde);

    section(&content, "Restart and Shut Down");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let restart = gtk::Button::with_label("Restart…");
    let shutdown = gtk::Button::builder()
        .label("Shut Down…")
        .css_classes(["destructive-action"])
        .build();
    row.append(&restart);
    row.append(&shutdown);
    content.append(&row);
    let power_status = widgets::status_label();
    content.append(&power_status);

    // Set while widgets are filled from the system's state, so that is not
    // sent back as a change.
    let syncing = Rc::new(std::cell::Cell::new(false));

    // Filled below; the page's controls call it to re-read the system.
    let load: Rc<RefCell<Option<LoadFn>>> = Rc::default();
    let reload = {
        let load = load.clone();
        move || {
            if let Some(f) = load.borrow().clone() {
                f();
            }
        }
    };
    *load.borrow_mut() = Some(Rc::new({
        let (battery_text, level, battery_note) = (battery_text.clone(), level.clone(), battery_note.clone());
        let (modes, mode_note, idle_grid, idle_note) =
            (modes.clone(), mode_note.clone(), idle_grid.clone(), idle_note.clone());
        let (status, syncing, reload) = (status.clone(), syncing.clone(), reload.clone());
        move || {
            let (battery_text, level, battery_note) = (battery_text.clone(), level.clone(), battery_note.clone());
            let (modes, mode_note, idle_grid, idle_note) =
                (modes.clone(), mode_note.clone(), idle_grid.clone(), idle_note.clone());
            let (status, syncing, reload) = (status.clone(), syncing.clone(), reload.clone());
            bg::run(read_power, move |r| {
                syncing.set(true);
                let has_battery = fill_battery(&r.battery, &battery_text, &level, &battery_note);
                fill_modes(&r.profiles, &modes, &mode_note, &status, &syncing, &reload);
                fill_idle(&r, has_battery, &idle_grid, &idle_note, &status, &syncing);
                syncing.set(false);
            });
        }
    }));
    reload();

    let act = |reboot: bool, status: gtk::Label| {
        move |btn: &gtk::Button| {
            let status = status.clone();
            let (msg, verb) = if reboot {
                ("Restart now?", "Restart")
            } else {
                ("Shut down now?", "Shut Down")
            };
            widgets::confirm(
                btn,
                msg,
                "Unsaved work in open applications may be lost.",
                verb,
                move || {
                    let status = status.clone();
                    status.set_label("Requesting…");
                    bg::run(
                        move || -> zbus::Result<()> {
                            let p = SystemProxyBlocking::new(&bg::system_bus()?)?;
                            if reboot {
                                p.reboot()
                            } else {
                                p.power_off()
                            }
                        },
                        move |r| match r {
                            Ok(()) => status.set_label("Request accepted."),
                            Err(e) => status.set_label(&bg::describe(&e)),
                        },
                    );
                },
            );
        }
    };
    restart.connect_clicked(act(true, power_status.clone()));
    shutdown.connect_clicked(act(false, power_status));
    root.upcast()
}

/// Fills the battery card; returns whether there is a battery.
fn fill_battery(
    r: &zbus::Result<Option<power::Battery>>,
    text: &gtk::Label,
    level: &gtk::LevelBar,
    note: &gtk::Label,
) -> bool {
    match r {
        Ok(Some(b)) => {
            let mut parts = vec![format!("{:.0} %", b.percent)];
            let state = match b.state.as_str() {
                "charging" => "Charging",
                "discharging" => "On battery",
                "full" => "Fully charged",
                "not charging" => "Plugged in, not charging",
                "empty" => "Empty",
                _ => "",
            };
            if !state.is_empty() {
                parts.push(state.into());
            }
            match (b.time_to_empty, b.time_to_full) {
                (Some(s), _) if b.state == "discharging" => parts.push(format!("{} left", power::format_duration(s))),
                (_, Some(s)) if b.state == "charging" => parts.push(format!("full in {}", power::format_duration(s))),
                _ => {}
            }
            text.set_label(&parts.join(" · "));
            level.set_value(b.percent);
            level.set_visible(true);
            if let Some(c) = b.capacity {
                note.set_label(&format!("Battery health: {c:.0} % of its original capacity"));
            }
            note.set_visible(b.capacity.is_some());
            true
        }
        Ok(None) => {
            text.set_label("No battery. This computer runs on mains power.");
            level.set_visible(false);
            note.set_visible(false);
            false
        }
        Err(e) => {
            text.set_label(&format!("Battery status unavailable: {}", bg::describe(e)));
            level.set_visible(false);
            note.set_visible(false);
            false
        }
    }
}

fn clear_box(b: &gtk::Box) {
    while let Some(child) = b.first_child() {
        b.remove(&child);
    }
}

fn fill_modes(
    r: &zbus::Result<Option<power::PowerProfiles>>,
    modes: &gtk::Box,
    note: &gtk::Label,
    status: &gtk::Label,
    syncing: &Rc<std::cell::Cell<bool>>,
    reload: &(impl Fn() + Clone + 'static),
) {
    let p = match r {
        Ok(Some(p)) if !p.available.is_empty() => p,
        Ok(_) => {
            clear_box(modes);
            note.set_label("Power modes are not available on this computer.");
            return;
        }
        Err(e) => {
            clear_box(modes);
            note.set_label(&format!("Power modes unavailable: {}", bg::describe(e)));
            return;
        }
    };
    note.set_label(&p.degraded.as_deref().map(degraded_reason).unwrap_or_else(|| {
        if p.available.iter().any(|n| n == "performance") {
            "Power Saver uses less energy; Performance trades energy for speed.".into()
        } else {
            "Power Saver uses less energy.".into()
        }
    }));
    // Same profiles as shown: only move the selection, so a button is never
    // replaced while it is being clicked.
    let mut shown = Vec::new();
    let mut child = modes.first_child();
    while let Some(c) = child {
        child = c.next_sibling();
        shown.push(c);
    }
    if shown
        .iter()
        .map(|c| c.widget_name().to_string())
        .eq(p.available.iter().cloned())
    {
        for c in shown {
            if let Ok(b) = c.downcast::<gtk::ToggleButton>() {
                b.set_active(b.widget_name() == p.active.as_str());
            }
        }
        return;
    }
    clear_box(modes);
    let mut first: Option<gtk::ToggleButton> = None;
    for name in &p.available {
        let b = gtk::ToggleButton::with_label(power::profile_label(name));
        b.set_widget_name(name);
        if let Some(f) = &first {
            b.set_group(Some(f));
        } else {
            first = Some(b.clone());
        }
        b.set_active(*name == p.active);
        let (name, status, syncing, reload) = (name.clone(), status.clone(), syncing.clone(), reload.clone());
        b.connect_toggled(move |b| {
            if syncing.get() || !b.is_active() {
                return;
            }
            let (name, status, reload) = (name.clone(), status.clone(), reload.clone());
            status.set_label("");
            bg::run(
                move || -> zbus::Result<()> {
                    let conn = bg::system_bus()?;
                    zbus::block_on(power::set_power_profile(conn.inner(), &name))
                },
                move |res| {
                    if let Err(e) = res {
                        status.set_label(&format!("Could not change the power mode: {}", bg::describe(&e)));
                        // Show the mode the service still uses.
                        reload();
                    }
                },
            );
        });
        modes.append(&b);
    }
}

fn fill_idle(
    r: &PowerRead,
    has_battery: bool,
    grid: &gtk::Grid,
    note: &gtk::Label,
    status: &gtk::Label,
    syncing: &Rc<std::cell::Cell<bool>>,
) {
    while let Some(child) = grid.first_child() {
        grid.remove(&child);
    }
    let Some((rc, ac, bat)) = r.idle.clone() else {
        note.set_label("Screen and sleep settings are unavailable: no home folder.");
        return;
    };

    let mut sources = vec![(power::PowerSource::Ac, ac, "Plugged in")];
    if has_battery {
        sources.push((power::PowerSource::Battery, bat, "On battery"));
    }
    if sources.len() > 1 {
        for (col, (_, _, title)) in sources.iter().enumerate() {
            grid.attach(
                &gtk::Label::builder()
                    .label(*title)
                    .xalign(0.0)
                    .css_classes(["dim-label"])
                    .build(),
                col as i32 + 1,
                0,
                1,
                1,
            );
        }
    }
    let rows = [
        (power::IdleAction::DimScreen, "Dim the screen"),
        (power::IdleAction::ScreenOff, "Turn off the screen"),
        (power::IdleAction::Sleep, "Sleep"),
    ];
    for (row, (action, label)) in rows.into_iter().enumerate() {
        let row = row as i32 + 1;
        grid.attach(
            &gtk::Label::builder().label(label).xalign(0.0).hexpand(true).build(),
            0,
            row,
            1,
            1,
        );
        for (col, (source, settings, _)) in sources.iter().enumerate() {
            let current = match action {
                power::IdleAction::DimScreen => settings.dim_after,
                power::IdleAction::ScreenOff => settings.screen_off_after,
                power::IdleAction::Sleep => settings.sleep_after,
            };
            let (dd, values) = idle_dropdown(current);
            if action == power::IdleAction::Sleep && !r.platform.can_suspend {
                dd.set_sensitive(false);
                dd.set_tooltip_text(Some("This computer cannot sleep."));
            }
            let (source, rc, status, syncing, note) =
                (*source, rc.clone(), status.clone(), syncing.clone(), note.clone());
            let platform = r.platform;
            dd.connect_selected_notify(move |dd| {
                if syncing.get() {
                    return;
                }
                let Some(after) = values.get(dd.selected() as usize).copied() else {
                    return;
                };
                let (rc, status, note) = (rc.clone(), status.clone(), note.clone());
                bg::run(
                    move || {
                        let saved = power::set_idle(&rc, source, action, after)
                            .map_err(|e| e.to_string())
                            .and_then(|()| {
                                let conn = bg::session_bus().map_err(|e| bg::describe(&e))?;
                                zbus::block_on(power::reload_powerdevil(conn.inner())).map_err(|e| bg::describe(&e))
                            });
                        let ac = power::idle_settings(&rc, power::PowerSource::Ac, platform);
                        let bat = power::idle_settings(&rc, power::PowerSource::Battery, platform);
                        (saved, ac, bat)
                    },
                    move |(saved, ac, bat)| {
                        match saved {
                            Ok(true) => status.set_label("Saved."),
                            Ok(false) => status.set_label("Saved. It applies when the desktop's power manager starts."),
                            Err(e) => status.set_label(&format!("Could not save: {e}")),
                        }
                        note.set_label(&idle_hints(platform, &ac, has_battery.then_some(&bat)));
                    },
                );
            });
            grid.attach(&dd, col as i32 + 1, row, 1, 1);
        }
    }
    note.set_label(&idle_hints(r.platform, &ac, has_battery.then_some(&bat)));
}

/// The note above the screen and sleep settings.
fn idle_hints(platform: power::Platform, ac: &power::IdleSettings, battery: Option<&power::IdleSettings>) -> String {
    let mut hints = vec!["When the computer is not in use.".to_string()];
    let dims_too_late =
        |s: &power::IdleSettings| matches!((s.dim_after, s.screen_off_after), (Some(d), Some(o)) if d >= o);
    if dims_too_late(ac) || battery.is_some_and(dims_too_late) {
        hints.push("The screen turns off before it would dim.".into());
    }
    if !platform.can_suspend {
        hints.push("This computer cannot sleep.".into());
    } else if platform.virtual_machine && ac.sleep_after.is_none() {
        hints.push("Sleep is off by default in a virtual machine.".into());
    }
    hints.join(" ")
}

// ---------------------------------------------------------------- Updates

/// Deployment status plus whether a job is running.
type UpdateRead = zbus::Result<(UpdateStatus, bool)>;

fn read_update_status(check: bool) -> UpdateRead {
    let proxy = SystemProxyBlocking::new(&bg::system_bus()?)?;
    let json = if check {
        proxy.check_for_update()?
    } else {
        proxy.get_update_status()?
    };
    let status = serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))?;
    Ok((status, proxy.busy().unwrap_or(false)))
}

/// Starts an update/rollback job and waits for its UpdateJobFinished signal.
fn run_update_job(operation: &'static str) -> zbus::Result<(bool, String)> {
    let conn = bg::system_bus()?;
    let proxy = SystemProxyBlocking::new(&conn)?;
    // Subscribe first so the completion signal cannot be missed.
    let signals = proxy.receive_update_job_finished()?;
    if operation == "update" {
        proxy.start_update()?;
    } else {
        proxy.start_rollback()?;
    }
    for sig in signals {
        let args = sig.args()?;
        if *args.operation() == operation {
            return Ok((*args.success(), args.message().to_string()));
        }
    }
    Err(zbus::Error::Failure("the system service stopped".into()))
}

fn describe_deployment(d: &mados_api::Deployment) -> String {
    format!(
        "{}\n{}{}",
        d.image.as_deref().unwrap_or("unknown image"),
        d.version
            .as_deref()
            .map(|v| format!("version {v} "))
            .unwrap_or_default(),
        d.timestamp.as_deref().unwrap_or("")
    )
}

pub fn updates() -> gtk::Widget {
    let (root, content) = widgets::page(
        "Updates",
        Some(&format!(
            "{} is image-based: an update installs as a new version next to the running one and takes effect \
             after a restart. The previous version is kept, so you can roll back.",
            product_name()
        )),
    );
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    let status = widgets::status_label();
    content.append(&status);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let check = gtk::Button::with_label("Check for Updates");
    let install = gtk::Button::builder()
        .label("Download and Install")
        .css_classes(["suggested-action"])
        .build();
    let rollback = gtk::Button::with_label("Roll Back…");
    let restart = gtk::Button::builder().label("Restart Now…").visible(false).build();
    for b in [&check, &install, &rollback, &restart] {
        b.set_sensitive(false);
        buttons.append(b);
    }
    content.append(&buttons);
    content.append(
        &gtk::Label::builder()
            .label("Installing or rolling back requires an administrator password. Nothing restarts automatically.")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );

    // Renders a status read (or check) result and enables what is possible.
    let render: Rc<dyn Fn(UpdateRead)> = {
        let (grid, status) = (grid.clone(), status.clone());
        let (check, install, rollback, restart) = (check.clone(), install.clone(), rollback.clone(), restart.clone());
        Rc::new(move |r| {
            let mut g = grid.borrow_mut();
            g.clear();
            match r {
                Ok((s, busy)) if s.available => {
                    g.row(
                        "Running",
                        &s.booted
                            .as_ref()
                            .map(describe_deployment)
                            .unwrap_or_else(|| "Unknown".into()),
                    );
                    g.row(
                        "Installed, pending restart",
                        &s.staged
                            .as_ref()
                            .map(describe_deployment)
                            .unwrap_or_else(|| "None".into()),
                    );
                    g.row(
                        "Rollback",
                        &s.rollback
                            .as_ref()
                            .map(describe_deployment)
                            .unwrap_or_else(|| "None".into()),
                    );
                    g.row(
                        "Available update",
                        &s.cached_update
                            .as_ref()
                            .map(describe_deployment)
                            .unwrap_or_else(|| "None known (check for updates)".into()),
                    );
                    if busy {
                        status.set_label("An update or rollback is in progress…");
                    }
                    check.set_sensitive(!busy);
                    install.set_sensitive(!busy && s.cached_update.is_some());
                    rollback.set_sensitive(!busy && s.rollback.is_some());
                    restart.set_visible(s.staged.is_some());
                    restart.set_sensitive(s.staged.is_some());
                }
                Ok((s, _)) => {
                    status.set_label(&format!("Updates unavailable: {}", s.message.unwrap_or_default()));
                    for b in [&check, &install, &rollback] {
                        b.set_sensitive(false);
                    }
                }
                Err(e) => {
                    status.set_label(&format!("Updates unavailable: {}", bg::describe(&e)));
                    for b in [&check, &install, &rollback] {
                        b.set_sensitive(false);
                    }
                }
            }
        })
    };
    // Reloads (or checks); `notice` is shown once the reload has finished so
    // it is not overwritten by the reload's own progress text.
    let load: Rc<dyn Fn(bool, Option<String>)> = {
        let (render, status) = (render.clone(), status.clone());
        Rc::new(move |do_check: bool, notice: Option<String>| {
            status.set_label(if do_check {
                "Checking for updates…"
            } else {
                "Reading update status…"
            });
            let (render, status) = (render.clone(), status.clone());
            bg::run(
                move || read_update_status(do_check),
                move |r| {
                    if r.is_ok() {
                        status.set_label(notice.as_deref().unwrap_or(""));
                    }
                    render(r)
                },
            );
        })
    };
    let job = {
        let (load, status, buttons) = (
            load.clone(),
            status.clone(),
            [check.clone(), install.clone(), rollback.clone()],
        );
        move |operation: &'static str| {
            for b in &buttons {
                b.set_sensitive(false);
            }
            status.set_label(if operation == "update" {
                "Downloading and installing the update…"
            } else {
                "Preparing rollback…"
            });
            let load = load.clone();
            bg::run(
                move || run_update_job(operation),
                move |r| match r {
                    Ok((_, message)) => load(false, Some(message)),
                    Err(e) => load(false, Some(bg::describe(&e))),
                },
            );
        }
    };
    {
        let load = load.clone();
        check.connect_clicked(move |_| load(true, None));
    }
    {
        let job = job.clone();
        install.connect_clicked(move |_| job("update"));
    }
    rollback.connect_clicked(move |btn| {
        let job = job.clone();
        widgets::confirm(
            btn,
            "Roll back to the previous version?",
            "The previous version becomes active after the next restart.",
            "Roll Back",
            move || job("rollback"),
        );
    });
    {
        let status = status.clone();
        restart.connect_clicked(move |btn| {
            let status = status.clone();
            widgets::confirm(
                btn,
                "Restart now?",
                "Unsaved work in open applications may be lost.",
                "Restart",
                move || {
                    let status = status.clone();
                    bg::run(
                        || -> zbus::Result<()> { SystemProxyBlocking::new(&bg::system_bus()?)?.reboot() },
                        move |r| {
                            if let Err(e) = r {
                                status.set_label(&bg::describe(&e));
                            }
                        },
                    );
                },
            );
        });
    }
    load(false, None);
    root.upcast()
}

// ---------------------------------------------------------------- Assistant

pub fn assistant() -> gtk::Widget {
    let (root, content) = widgets::page(
        "Assistant",
        Some("Development preview. Requests are matched to a fixed set of permission-checked actions; the assistant cannot run commands. Changes always ask for confirmation."),
    );
    let entry = gtk::Entry::builder()
        .placeholder_text("Try: How much battery is left?")
        .hexpand(true)
        .build();
    let ask = gtk::Button::with_label("Ask");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&entry);
    row.append(&ask);
    content.append(&row);
    let answer = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .selectable(true)
        .css_classes(["card"])
        .visible(false)
        .build();
    content.append(&answer);
    let confirm_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .visible(false)
        .build();
    let yes = gtk::Button::builder()
        .label("Confirm")
        .css_classes(["suggested-action"])
        .build();
    let no = gtk::Button::with_label("Cancel");
    confirm_row.append(&yes);
    confirm_row.append(&no);
    content.append(&confirm_row);

    let pending: Rc<RefCell<Option<String>>> = Rc::default();

    let show = {
        let answer = answer.clone();
        let confirm_row = confirm_row.clone();
        let pending = pending.clone();
        move |r: zbus::Result<AssistantReply>| {
            answer.set_visible(true);
            match r {
                Ok(reply) => {
                    answer.set_label(&reply.message);
                    let needs = reply.status == ReplyStatus::NeedsConfirmation;
                    confirm_row.set_visible(needs);
                    *pending.borrow_mut() = if needs { reply.request_id } else { None };
                }
                Err(e) => {
                    confirm_row.set_visible(false);
                    answer.set_label(&format!("Assistant unavailable: {}", bg::describe(&e)));
                }
            }
        }
    };

    let submit = {
        let entry = entry.clone();
        let show = show.clone();
        move || {
            let text = entry.text().to_string();
            if text.trim().is_empty() {
                return;
            }
            let show = show.clone();
            bg::run(move || assistant_call(|p| p.ask(&text)), show);
        }
    };
    {
        let submit = submit.clone();
        entry.connect_activate(move |_| submit());
    }
    ask.connect_clicked(move |_| submit());
    {
        let pending = pending.clone();
        let show = show.clone();
        yes.connect_clicked(move |_| {
            if let Some(id) = pending.borrow_mut().take() {
                let show = show.clone();
                bg::run(move || assistant_call(|p| p.confirm(&id)), show);
            }
        });
    }
    no.connect_clicked(move |_| {
        if let Some(id) = pending.borrow_mut().take() {
            bg::run(
                move || -> zbus::Result<()> { AssistantProxyBlocking::new(&bg::session_bus()?)?.cancel(&id) },
                |_| {},
            );
        }
        confirm_row.set_visible(false);
        answer.set_label("Cancelled.");
    });
    root.upcast()
}

// ---------------------------------------------------------------- Network

fn network_status() -> zbus::Result<mados_api::network::NetworkStatus> {
    let conn = bg::system_bus()?;
    zbus::block_on(mados_api::network::status(conn.inner()))
}

pub fn network() -> gtk::Widget {
    let (root, content) = widgets::page("Network & Wi-Fi", None);
    let summary = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["heading"])
        .build();
    content.append(&summary);

    let wifi_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .css_classes(["card"])
        .build();
    let wifi_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    wifi_text.append(
        &gtk::Label::builder()
            .label("Wi-Fi")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let wifi_note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    wifi_text.append(&wifi_note);
    wifi_text.set_hexpand(true);
    wifi_row.append(&wifi_text);
    let switch = gtk::Switch::builder()
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    wifi_row.append(&switch);
    content.append(&wifi_row);

    let status = widgets::status_label();
    let wifi = WifiList::new(status.clone());
    content.append(&wifi.card);
    content.append(&status);
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    content.append(
        &gtk::Label::builder()
            .label(format!(
                "Hidden and enterprise (802.1X) networks, VPNs and connection details are not yet available in {} \
                 Settings.",
                product_name()
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let refresh = gtk::Button::with_label("Refresh");
    buttons.append(&refresh);
    let kde = gtk::Button::builder()
        .label("Open in KDE System Settings")
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_networkmanagement")
            .spawn();
    });
    buttons.append(&kde);
    content.append(&buttons);

    // Set while the switch is updated from NetworkManager's state, so that
    // programmatic changes are not treated as user requests.
    let syncing = Rc::new(std::cell::Cell::new(false));

    let load: Rc<dyn Fn()> = {
        let (grid, status, summary, switch, wifi_note, syncing, wifi) = (
            grid.clone(),
            status.clone(),
            summary.clone(),
            switch.clone(),
            wifi_note.clone(),
            syncing.clone(),
            wifi.clone(),
        );
        Rc::new(move || {
            let (grid, status, summary, switch, wifi_note, syncing, wifi) = (
                grid.clone(),
                status.clone(),
                summary.clone(),
                switch.clone(),
                wifi_note.clone(),
                syncing.clone(),
                wifi.clone(),
            );
            bg::run(network_status, move |r| {
                let mut g = grid.borrow_mut();
                g.clear();
                match r {
                    Ok(s) => {
                        summary.set_label(&format!("Network: {} · Internet access: {}", s.state, s.connectivity));
                        syncing.set(true);
                        switch.set_active(s.wifi_enabled);
                        switch.set_state(s.wifi_enabled);
                        syncing.set(false);
                        let has_wifi = s.has_wifi_device();
                        switch.set_sensitive(has_wifi && s.wifi_hardware_enabled);
                        wifi.set_available(has_wifi && s.wifi_enabled && s.wifi_hardware_enabled);
                        wifi_note.set_label(if !has_wifi {
                            "No Wi-Fi adapter detected."
                        } else if !s.wifi_hardware_enabled {
                            "Wi-Fi is disabled by a hardware switch."
                        } else if s.wifi_enabled {
                            "Wi-Fi radio is on."
                        } else {
                            "Wi-Fi radio is off."
                        });
                        if s.devices.is_empty() {
                            g.row("Devices", "No network devices");
                        }
                        for d in &s.devices {
                            let mut text = d.state.clone();
                            if let Some(c) = &d.connection {
                                text.push_str(&format!(" · {c}"));
                            }
                            if !d.ipv4.is_empty() {
                                text.push_str(&format!("\n{}", d.ipv4.join(", ")));
                            }
                            g.row(&format!("{} ({})", d.interface, d.kind), &text);
                        }
                    }
                    Err(e) => {
                        summary.set_label("Network status unavailable");
                        switch.set_sensitive(false);
                        wifi.set_available(false);
                        status.set_label(&format!("NetworkManager: {}", bg::describe(&e)));
                    }
                }
            });
        })
    };

    {
        let (load, status, syncing) = (load.clone(), status.clone(), syncing.clone());
        switch.connect_state_set(move |sw, want| {
            if syncing.get() {
                return glib::Propagation::Proceed;
            }
            sw.set_sensitive(false);
            status.set_label(if want {
                "Turning Wi-Fi on…"
            } else {
                "Turning Wi-Fi off…"
            });
            let (load, status) = (load.clone(), status.clone());
            bg::run(
                move || -> zbus::Result<()> {
                    let conn = bg::system_bus()?;
                    zbus::block_on(mados_api::network::set_wifi_enabled(conn.inner(), want))
                },
                move |r| {
                    match r {
                        Ok(()) => status.set_label(""),
                        Err(e) => status.set_label(&format!("Could not change Wi-Fi: {}", bg::describe(&e))),
                    }
                    // Show NetworkManager's actual state either way.
                    load();
                },
            );
            glib::Propagation::Stop
        });
    }
    *wifi.after_change.borrow_mut() = Some(load.clone());
    load();
    refresh.connect_clicked(move |_| load());
    root.upcast()
}

/// What became of a request to join a network.
enum JoinResult {
    Connected,
    /// NetworkManager tried and failed (often a wrong password).
    Failed,
    /// Still connecting when we stopped waiting.
    Pending,
    /// Refused before trying (not authorized, out of range, bad password…).
    Refused(String),
}

/// Joins `ssid` and waits for NetworkManager's verdict. A profile created
/// for a failed attempt is removed again, so a wrong password is not kept.
fn join_wifi(ssid: &str, password: Option<&str>) -> JoinResult {
    use mados_api::network;
    let conn = match bg::system_bus() {
        Ok(c) => c,
        Err(e) => return JoinResult::Refused(bg::describe(&e)),
    };
    let attempt = match zbus::block_on(network::connect_wifi(conn.inner(), ssid, password)) {
        Ok(a) => a,
        Err(zbus::Error::Failure(m)) => return JoinResult::Refused(m),
        Err(e) => return JoinResult::Refused(bg::describe(&e)),
    };
    for _ in 0..90 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        match zbus::block_on(network::activation_state(conn.inner(), &attempt.active_connection)) {
            Ok(Some(network::ACTIVE_STATE_ACTIVATED)) => return JoinResult::Connected,
            Ok(Some(s)) if s <= network::ACTIVE_STATE_ACTIVATING => continue,
            Ok(_) | Err(_) => {
                if let Some(p) = &attempt.created_profile {
                    let _ = zbus::block_on(network::forget_profile(conn.inner(), p));
                }
                return JoinResult::Failed;
            }
        }
    }
    JoinResult::Pending
}

fn scan_wifi(scan: bool) -> zbus::Result<mados_api::network::WifiScan> {
    let conn = bg::system_bus()?;
    if scan && zbus::block_on(mados_api::network::request_wifi_scan(conn.inner()))? {
        // NetworkManager publishes results as access points answer.
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
    zbus::block_on(mados_api::network::wifi_networks(conn.inner()))
}

fn signal_icon(strength: u8) -> &'static str {
    match strength {
        80.. => "network-wireless-signal-excellent-symbolic",
        55.. => "network-wireless-signal-good-symbolic",
        30.. => "network-wireless-signal-ok-symbolic",
        5.. => "network-wireless-signal-weak-symbolic",
        _ => "network-wireless-signal-none-symbolic",
    }
}

/// The list of visible Wi-Fi networks with Scan and Connect.
struct WifiList {
    card: gtk::Box,
    list: gtk::ListBox,
    note: gtk::Label,
    scan: gtk::Button,
    status: gtk::Label,
    busy: std::cell::Cell<bool>,
    available: std::cell::Cell<Option<bool>>,
    /// Reloads the page's network status after a change.
    after_change: RefCell<Option<Rc<dyn Fn()>>>,
}

impl WifiList {
    fn new(status: gtk::Label) -> Rc<Self> {
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .css_classes(["card"])
            .visible(false)
            .build();
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        header.append(
            &gtk::Label::builder()
                .label("Wi-Fi networks")
                .xalign(0.0)
                .hexpand(true)
                .css_classes(["heading"])
                .build(),
        );
        let scan = gtk::Button::with_label("Scan");
        header.append(&scan);
        card.append(&header);
        let note = widgets::status_label();
        card.append(&note);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        card.append(&list);
        let this = Rc::new(Self {
            card,
            list,
            note,
            scan,
            status,
            busy: Default::default(),
            available: Default::default(),
            after_change: Default::default(),
        });
        let weak = Rc::downgrade(&this);
        this.scan.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.refresh(true);
            }
        });
        this
    }

    /// Shows the list when the radio is on; lists (and scans) on first show.
    fn set_available(self: &Rc<Self>, available: bool) {
        self.card.set_visible(available);
        if self.available.replace(Some(available)) != Some(available) && available {
            self.refresh(true);
        }
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.scan.set_sensitive(!busy);
        self.list.set_sensitive(!busy);
    }

    fn refresh(self: &Rc<Self>, scan: bool) {
        if self.busy.get() {
            return;
        }
        self.set_busy(true);
        if scan {
            self.note.set_label("Scanning…");
        }
        let this = self.clone();
        bg::run(
            move || scan_wifi(scan),
            move |r| {
                this.set_busy(false);
                match r {
                    Ok(s) => this.show(&s.networks),
                    Err(e) => {
                        this.show(&[]);
                        this.note
                            .set_label(&format!("Could not list networks: {}", bg::describe(&e)));
                    }
                }
            },
        );
    }

    fn show(self: &Rc<Self>, networks: &[mados_api::network::WifiNetwork]) {
        self.list.remove_all();
        self.list.set_visible(!networks.is_empty());
        self.note
            .set_label(if networks.is_empty() { "No networks found." } else { "" });
        for n in networks {
            self.list.append(&self.row(n));
        }
    }

    fn row(self: &Rc<Self>, n: &mados_api::network::WifiNetwork) -> gtk::Box {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        row.append(&gtk::Image::from_icon_name(signal_icon(n.strength)));
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        text.append(&gtk::Label::builder().label(&n.ssid).xalign(0.0).build());
        let mut detail = vec![n.security.label().to_string(), format!("{}%", n.strength)];
        if n.frequency_mhz >= 5900 {
            detail.push("6 GHz".into());
        } else if n.frequency_mhz >= 4900 {
            detail.push("5 GHz".into());
        } else if n.frequency_mhz > 0 {
            detail.push("2.4 GHz".into());
        }
        if n.active {
            detail.insert(0, "Connected".into());
        } else if n.saved {
            detail.insert(0, "Saved".into());
        }
        text.append(
            &gtk::Label::builder()
                .label(detail.join(" · "))
                .xalign(0.0)
                .css_classes(["dim-label"])
                .build(),
        );
        row.append(&text);
        let button = gtk::Button::builder().valign(gtk::Align::Center).build();
        if n.active {
            button.set_label("Connected");
            button.set_sensitive(false);
        } else if !n.security.supported() {
            button.set_label("Not supported");
            button.set_sensitive(false);
            button.set_tooltip_text(Some("Use KDE System Settings for this network."));
        } else {
            button.set_label("Connect");
            let (this, n) = (self.clone(), n.clone());
            button.connect_clicked(move |_| {
                if n.security.needs_password() && !n.saved {
                    this.ask_password(n.clone(), None);
                } else {
                    this.join(n.clone(), None);
                }
            });
        }
        row.append(&button);
        row
    }

    fn join(self: &Rc<Self>, n: mados_api::network::WifiNetwork, password: Option<String>) {
        self.set_busy(true);
        self.status.set_label(&format!("Connecting to “{}”…", n.ssid));
        let this = self.clone();
        let ssid = n.ssid.clone();
        bg::run(
            move || join_wifi(&ssid, password.as_deref()),
            move |r| {
                this.set_busy(false);
                this.status.set_label("");
                match r {
                    JoinResult::Connected => this.status.set_label(&format!("Connected to “{}”.", n.ssid)),
                    JoinResult::Pending => this.status.set_label(&format!("Still connecting to “{}”…", n.ssid)),
                    JoinResult::Failed if n.security.needs_password() => {
                        this.ask_password(n.clone(), Some("Could not connect. Check the password and try again."))
                    }
                    JoinResult::Failed => this.status.set_label(&format!("Could not connect to “{}”.", n.ssid)),
                    JoinResult::Refused(m) => this
                        .status
                        .set_label(&format!("Could not connect to “{}”: {m}", n.ssid)),
                }
                if let Some(reload) = this.after_change.borrow().as_ref() {
                    reload();
                }
                this.refresh(false);
            },
        );
    }

    /// Modal password prompt; joins on Connect.
    fn ask_password(self: &Rc<Self>, n: mados_api::network::WifiNetwork, error: Option<&str>) {
        let window = gtk::Window::builder()
            .title("Wi-Fi password")
            .modal(true)
            .resizable(false)
            .default_width(360)
            .build();
        if let Some(parent) = self.card.root().and_downcast::<gtk::Window>() {
            window.set_transient_for(Some(&parent));
        }
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.add_css_class("page");
        body.append(
            &gtk::Label::builder()
                .label(format!("Enter the password for “{}”.", n.ssid))
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        let entry = gtk::PasswordEntry::builder()
            .show_peek_icon(true)
            .activates_default(true)
            .build();
        body.append(&entry);
        let problem = widgets::status_label();
        problem.set_label(error.unwrap_or(""));
        body.append(&problem);
        let buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::End)
            .build();
        let cancel = gtk::Button::with_label("Cancel");
        let connect = gtk::Button::builder()
            .label("Connect")
            .css_classes(["suggested-action"])
            .build();
        buttons.append(&cancel);
        buttons.append(&connect);
        body.append(&buttons);
        window.set_child(Some(&body));
        window.set_default_widget(Some(&connect));
        {
            let window = window.clone();
            cancel.connect_clicked(move |_| window.close());
        }
        {
            let (this, window, entry) = (self.clone(), window.clone(), entry.clone());
            connect.connect_clicked(move |_| {
                let password = entry.text().to_string();
                match mados_api::network::validate_password(n.security, &password) {
                    Ok(()) => {
                        window.close();
                        this.join(n.clone(), Some(password));
                    }
                    Err(m) => problem.set_label(m),
                }
            });
        }
        window.present();
        entry.grab_focus();
    }
}

// ---------------------------------------------------------------- Bluetooth

fn bluetooth_status() -> zbus::Result<mados_api::bluetooth::BluetoothStatus> {
    let conn = bg::system_bus()?;
    zbus::block_on(mados_api::bluetooth::status(conn.inner()))
}

pub fn bluetooth() -> gtk::Widget {
    let (root, content) = widgets::page("Bluetooth", None);
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .css_classes(["card"])
        .build();
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(
        &gtk::Label::builder()
            .label("Bluetooth")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    text.append(&note);
    card.append(&text);
    let switch = gtk::Switch::builder()
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    card.append(&switch);
    content.append(&card);

    content.append(
        &gtk::Label::builder()
            .label("Paired devices")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    let status = widgets::status_label();
    content.append(&status);
    content.append(
        &gtk::Label::builder()
            .label(format!(
                "Pairing and connecting devices is not yet implemented in {} Settings.",
                product_name()
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let refresh = gtk::Button::with_label("Refresh");
    buttons.append(&refresh);
    let kde = gtk::Button::builder()
        .label("Open in KDE System Settings")
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_bluetooth")
            .spawn();
    });
    buttons.append(&kde);
    content.append(&buttons);

    let syncing = Rc::new(std::cell::Cell::new(false));
    let load: Rc<dyn Fn()> = {
        let (grid, status, note, switch, syncing) = (
            grid.clone(),
            status.clone(),
            note.clone(),
            switch.clone(),
            syncing.clone(),
        );
        Rc::new(move || {
            let (grid, status, note, switch, syncing) = (
                grid.clone(),
                status.clone(),
                note.clone(),
                switch.clone(),
                syncing.clone(),
            );
            bg::run(bluetooth_status, move |r| {
                let mut g = grid.borrow_mut();
                g.clear();
                match r {
                    Ok(s) => match s.adapter {
                        Some(a) => {
                            syncing.set(true);
                            switch.set_active(a.powered);
                            switch.set_state(a.powered);
                            syncing.set(false);
                            switch.set_sensitive(true);
                            note.set_label(&format!(
                                "{} ({}) is {}.",
                                if a.name.is_empty() { "Adapter" } else { &a.name },
                                a.address,
                                if a.powered { "on" } else { "off" }
                            ));
                            if s.devices.is_empty() {
                                g.row("Devices", "No paired devices");
                            }
                            for d in &s.devices {
                                let state = match (d.connected, d.paired) {
                                    (true, _) => "Connected",
                                    (false, true) => "Paired, not connected",
                                    _ => "Not paired",
                                };
                                g.row(&d.name, &format!("{state}\n{}", d.address));
                            }
                        }
                        None => {
                            switch.set_sensitive(false);
                            note.set_label("No Bluetooth adapter detected.");
                        }
                    },
                    Err(e) => {
                        switch.set_sensitive(false);
                        note.set_label("Bluetooth service unavailable.");
                        status.set_label(&format!("BlueZ: {}", bg::describe(&e)));
                    }
                }
            });
        })
    };
    {
        let (load, status, syncing) = (load.clone(), status.clone(), syncing.clone());
        switch.connect_state_set(move |sw, want| {
            if syncing.get() {
                return glib::Propagation::Proceed;
            }
            sw.set_sensitive(false);
            status.set_label(if want {
                "Turning Bluetooth on…"
            } else {
                "Turning Bluetooth off…"
            });
            let (load, status) = (load.clone(), status.clone());
            bg::run(
                move || -> zbus::Result<bool> {
                    let conn = bg::system_bus()?;
                    zbus::block_on(mados_api::bluetooth::set_powered(conn.inner(), want))
                },
                move |r| {
                    match r {
                        Ok(_) => status.set_label(""),
                        Err(e) => status.set_label(&format!("Could not change Bluetooth: {}", bg::describe(&e))),
                    }
                    load();
                },
            );
            glib::Propagation::Stop
        });
    }
    load();
    refresh.connect_clicked(move |_| load());
    root.upcast()
}

// ---------------------------------------------------------------- Display

pub fn display() -> gtk::Widget {
    let (root, content) = widgets::page("Display", None);
    let root_fs = std::path::PathBuf::from("/");

    content.append(
        &gtk::Label::builder()
            .label("Brightness")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .css_classes(["card"])
        .build();
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 1.0, 100.0, 1.0);
    scale.set_hexpand(true);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    let note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    card.append(&scale);
    card.append(&note);
    content.append(&card);

    content.append(
        &gtk::Label::builder()
            .label("Outputs")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    let status = widgets::status_label();
    content.append(&status);
    content.append(
        &gtk::Label::builder()
            .label(format!(
                "Resolution, scaling and arrangement are not yet implemented in {} Settings.",
                product_name()
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let kde = gtk::Button::builder()
        .label("Open in KDE System Settings")
        .halign(gtk::Align::Start)
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_kscreen")
            .spawn();
    });
    content.append(&kde);

    // Set while the slider shows the value read from sysfs, so that is not
    // sent back as a brightness request.
    let syncing = Rc::new(std::cell::Cell::new(false));

    // Outputs and current brightness (sysfs reads, unprivileged).
    {
        let (grid, scale, note, syncing) = (grid.clone(), scale.clone(), note.clone(), syncing.clone());
        let r = root_fs.clone();
        bg::run(
            move || (mados_api::display::outputs(&r), mados_api::display::backlight(&r)),
            move |(outs, bl)| {
                let mut g = grid.borrow_mut();
                if outs.is_empty() {
                    g.row("Outputs", "No display connectors found");
                }
                for o in &outs {
                    let state = match (o.connected, &o.preferred_mode) {
                        (true, Some(m)) => format!("Connected · preferred mode {m}"),
                        (true, None) => "Connected".to_string(),
                        (false, _) => "Disconnected".to_string(),
                    };
                    g.row(&o.name, &state);
                }
                match bl {
                    Some(b) => {
                        syncing.set(true);
                        scale.set_value(f64::from(b.percent().max(1)));
                        syncing.set(false);
                        note.set_label(&format!("Built-in display backlight ({})", b.name));
                    }
                    None => {
                        // No fake value: there is nothing to adjust.
                        scale.set_visible(false);
                        note.set_label("No adjustable built-in display (external monitor or virtual machine).");
                    }
                }
            },
        );
    }

    // Apply slider changes through logind, debounced so dragging sends a
    // request only after the value settles.
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    scale.connect_value_changed(move |sc| {
        if syncing.get() {
            return;
        }
        if let Some(id) = pending.borrow_mut().take() {
            id.remove();
        }
        let percent = sc.value().round().clamp(1.0, 100.0) as u8;
        let (status, pending_inner, r) = (status.clone(), pending.clone(), root_fs.clone());
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
            pending_inner.borrow_mut().take();
            bg::run(
                move || -> zbus::Result<bool> {
                    let conn = bg::system_bus()?;
                    zbus::block_on(mados_api::display::set_brightness(conn.inner(), &r, percent))
                },
                move |res| match res {
                    Ok(_) => status.set_label(""),
                    Err(e) => status.set_label(&format!("Could not change brightness: {}", bg::describe(&e))),
                },
            );
        });
        *pending.borrow_mut() = Some(id);
    });
    root.upcast()
}

// ---------------------------------------------------------------- Sound

pub fn sound() -> gtk::Widget {
    let (root, content) = widgets::page("Sound", None);
    content.append(
        &gtk::Label::builder()
            .label("Output")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["card"])
        .build();
    let device = gtk::Label::builder().xalign(0.0).wrap(true).build();
    card.append(&device);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    scale.set_hexpand(true);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    row.append(&scale);
    row.append(&gtk::Label::new(Some("Mute")));
    let mute = gtk::Switch::builder().valign(gtk::Align::Center).build();
    row.append(&mute);
    card.append(&row);
    content.append(&card);

    content.append(
        &gtk::Label::builder()
            .label("Output devices")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    let status = widgets::status_label();
    content.append(&status);
    content.append(
        &gtk::Label::builder()
            .label(format!(
                "Choosing the output device and input settings are not yet implemented in {} Settings.",
                product_name()
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let kde = gtk::Button::builder()
        .label("Open in KDE System Settings")
        .halign(gtk::Align::Start)
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_pulseaudio")
            .spawn();
    });
    content.append(&kde);

    let syncing = Rc::new(std::cell::Cell::new(false));
    let load: Rc<dyn Fn()> = {
        let (grid, status, device, scale, mute, row, syncing) = (
            grid.clone(),
            status.clone(),
            device.clone(),
            scale.clone(),
            mute.clone(),
            row.clone(),
            syncing.clone(),
        );
        Rc::new(move || {
            let (grid, status, device, scale, mute, row, syncing) = (
                grid.clone(),
                status.clone(),
                device.clone(),
                scale.clone(),
                mute.clone(),
                row.clone(),
                syncing.clone(),
            );
            bg::run(mados_audio::status, move |r| {
                let mut g = grid.borrow_mut();
                g.clear();
                match r {
                    Ok(st) => {
                        match st.default_output() {
                            Some(o) => {
                                device.set_label(&o.description);
                                syncing.set(true);
                                scale.set_value(f64::from(o.volume_percent.min(100)));
                                mute.set_active(o.muted);
                                mute.set_state(o.muted);
                                syncing.set(false);
                                row.set_visible(true);
                            }
                            None => {
                                device.set_label("No output device.");
                                row.set_visible(false);
                            }
                        }
                        for o in &st.outputs {
                            let mut text = format!("{}%{}", o.volume_percent, if o.muted { " · muted" } else { "" });
                            if o.is_default {
                                text.push_str(" · default");
                            }
                            g.row(&o.description, &text);
                        }
                        status.set_label(&format!("Sound server: {}", st.server));
                    }
                    Err(e) => {
                        device.set_label("Sound is unavailable.");
                        row.set_visible(false);
                        status.set_label(&e.to_string());
                    }
                }
            });
        })
    };

    {
        let (status, syncing) = (status.clone(), syncing.clone());
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
        scale.connect_value_changed(move |sc| {
            if syncing.get() {
                return;
            }
            if let Some(id) = pending.borrow_mut().take() {
                id.remove();
            }
            let percent = sc.value().round().clamp(0.0, 100.0) as u32;
            let (status, pending_inner) = (status.clone(), pending.clone());
            let id = glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                pending_inner.borrow_mut().take();
                bg::run(
                    move || mados_audio::set_volume(percent),
                    move |r| {
                        if let Err(e) = r {
                            status.set_label(&format!("Could not change volume: {e}"));
                        }
                    },
                );
            });
            *pending.borrow_mut() = Some(id);
        });
    }
    {
        let (load, status, syncing) = (load.clone(), status.clone(), syncing.clone());
        mute.connect_state_set(move |sw, want| {
            if syncing.get() {
                return glib::Propagation::Proceed;
            }
            sw.set_sensitive(false);
            let (load, status, sw) = (load.clone(), status.clone(), sw.clone());
            bg::run(
                move || mados_audio::set_muted(want),
                move |r| {
                    if let Err(e) = r {
                        status.set_label(&format!("Could not change mute: {e}"));
                    }
                    sw.set_sensitive(true);
                    load();
                },
            );
            glib::Propagation::Stop
        });
    }
    load();
    root.upcast()
}

// ---------------------------------------------------------------- Privacy

pub fn privacy() -> gtk::Widget {
    let (root, content) = widgets::page("Privacy", None);
    content.append(
        &gtk::Label::builder()
            .label("Assistant")
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    content.append(
        &gtk::Label::builder()
            .label(format!(
                "Location, screen lock and usage history settings are not yet implemented in {} Settings.",
                product_name()
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let g = grid.clone();
    bg::run(
        || -> zbus::Result<(String, bool)> {
            let proxy = AssistantProxyBlocking::new(&bg::session_bus()?)?;
            Ok((proxy.provider()?, proxy.local()?))
        },
        move |r| {
            let mut g = g.borrow_mut();
            match r {
                Ok((provider, local)) => {
                    g.row("Language provider", &provider);
                    g.row(
                        "Where requests are processed",
                        if local {
                            "On this device. Nothing you ask is sent over the network."
                        } else {
                            "By an online service. Requests leave this device."
                        },
                    );
                    g.row(
                        "What it can do",
                        "Only a fixed set of permission-checked actions; it cannot run commands. Changes always ask first.",
                    );
                    g.row("Configuration", "~/.config/mados/assistant.toml");
                }
                Err(e) => g.row("Assistant", &format!("Not running ({})", bg::describe(&e))),
            }
        },
    );
    root.upcast()
}

// ---------------------------------------------------------------- Users

/// The uid this app runs as (owner of /proc/self).
fn current_uid() -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").ok().map(|m| u64::from(m.uid()))
}

pub fn users() -> gtk::Widget {
    let (root, content) = widgets::page("Users", None);
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    let status = widgets::status_label();
    content.append(&status);
    content.append(
        &gtk::Label::builder()
            .label(format!(
                "Adding users and changing passwords or account types are not yet implemented in {} Settings.",
                product_name()
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let kde = gtk::Button::builder()
        .label("Open in KDE System Settings")
        .halign(gtk::Align::Start)
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS).arg("kcm_users").spawn();
    });
    content.append(&kde);

    let g = grid.clone();
    bg::run(
        || -> zbus::Result<Vec<mados_api::accounts::Account>> {
            let conn = bg::system_bus()?;
            zbus::block_on(mados_api::accounts::list(conn.inner()))
        },
        move |r| {
            let mut g = g.borrow_mut();
            match r {
                Ok(users) if users.is_empty() => g.row("Users", "No user accounts reported"),
                Ok(users) => {
                    let me = current_uid();
                    for u in &users {
                        let mut role = if u.administrator { "Administrator" } else { "Standard" }.to_string();
                        if u.locked {
                            role.push_str(" · locked");
                        }
                        if Some(u.uid) == me {
                            role.push_str(" · you");
                        }
                        let name = if u.real_name.is_empty() {
                            u.user_name.clone()
                        } else {
                            format!("{} ({})", u.real_name, u.user_name)
                        };
                        g.row(&name, &role);
                    }
                }
                Err(e) => {
                    g.row("Users", "Unavailable");
                    status.set_label(&format!("AccountsService: {}", bg::describe(&e)));
                }
            }
        },
    );
    root.upcast()
}

// ---------------------------------------------------------------- Applications

pub fn applications() -> gtk::Widget {
    let (root, content) = widgets::page("Applications", None);
    let summary = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["heading"])
        .build();
    content.append(&summary);
    let grid = Rc::new(RefCell::new(InfoGrid::new()));
    content.append(&grid.borrow().grid);
    content.append(
        &gtk::Label::builder()
            .label(
                "Get apps and games from Discover, the app store. It installs them from Flathub, \
                 separately from the system, so they keep working across system updates. \
                 Remove apps in Discover too.",
            )
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    for (label, view) in [
        ("Get Apps (Discover)", StoreView::Home),
        ("Browse Games", StoreView::Games),
        ("Get Steam", StoreView::Steam),
    ] {
        let b = gtk::Button::builder()
            .label(label)
            .sensitive(store::available())
            .build();
        b.connect_clicked(move |_| {
            let _ = view.open();
        });
        buttons.append(&b);
    }
    let defaults = gtk::Button::builder()
        .label("Default Apps (KDE System Settings)")
        .sensitive(crate::kde_settings_available())
        .build();
    defaults.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_componentchooser")
            .spawn();
    });
    buttons.append(&defaults);
    content.append(&buttons);

    let g = grid.clone();
    bg::run(
        || mados_core::apps::installed(std::path::Path::new("/"), mados_core::apps::home_dir().as_deref()),
        move |apps| {
            use mados_core::apps::AppSource;
            let count = |src| apps.iter().filter(|a| a.source == src).count();
            summary.set_label(&format!(
                "{} apps: {} included with the system, {} Flatpak (all users), {} Flatpak (just you)",
                apps.len(),
                count(AppSource::System),
                count(AppSource::FlatpakSystem),
                count(AppSource::FlatpakUser)
            ));
            let mut g = g.borrow_mut();
            for a in &apps {
                let source = match a.source {
                    AppSource::System => "Included with the system",
                    AppSource::FlatpakSystem => "Flatpak · all users",
                    AppSource::FlatpakUser => "Flatpak · just you",
                };
                g.row(&a.name, source);
            }
        },
    );
    root.upcast()
}

fn assistant_call(
    f: impl FnOnce(&AssistantProxyBlocking<'static>) -> zbus::Result<String>,
) -> zbus::Result<AssistantReply> {
    let proxy = AssistantProxyBlocking::new(&bg::session_bus()?)?;
    let json = f(&proxy)?;
    serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
}
