//! Night Light section of the Display page.
//!
//! Reads and writes KWin's own Night Light setting
//! (`mados_api::night_light`, the user's `kwinrc`), so KDE's settings, the
//! panel and this page always agree; KWin applies a change at once. While
//! the warmth slider moves, KWin previews the colour, as KDE's settings do.
//! Nothing here needs privileges.

use crate::{bg, widgets};
use gtk::glib;
use gtk::prelude::*;
use mados_api::kconfig;
use mados_api::night_light::{self, NightLightLive, NightLightMode, NightLightSettings};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

struct Read {
    settings: NightLightSettings,
    live: Option<NightLightLive>,
}

fn read(rc: PathBuf) -> Read {
    let live = bg::session_bus()
        .ok()
        .and_then(|c| zbus::block_on(night_light::live(c.inner())).ok().flatten());
    Read {
        settings: night_light::settings(&rc),
        live,
    }
}

/// Saves with `edit`, then tells KWin.
fn save(rc: PathBuf, edit: impl FnOnce(&std::path::Path) -> std::io::Result<()>) -> Result<(), String> {
    edit(&rc).map_err(|e| format!("Could not save the Night Light setting: {e}"))?;
    if let Ok(conn) = bg::session_bus() {
        // Without the signal KWin reads the setting at the next login.
        let _ = zbus::block_on(night_light::apply(conn.inner()));
    }
    Ok(())
}

/// What is happening now, below the controls.
fn now_text(r: &Read) -> String {
    let s = &r.settings;
    let Some(live) = &r.live else {
        return match s.mode {
            NightLightMode::Off => {
                "Warmer colours in the evening are easier on the eyes and help you wind down.".into()
            }
            _ => "The desktop's Night Light service is not answering; changes apply at the next login.".into(),
        };
    };
    if !live.available {
        return "This display can't change its colours, so Night Light has no visible effect here (common in virtual machines).".into();
    }
    let now = kconfig::now();
    match s.mode {
        NightLightMode::Off => "Warmer colours in the evening are easier on the eyes and help you wind down.".into(),
        _ if live.inhibited => "Paused for now. It continues when the pause ends.".into(),
        NightLightMode::AlwaysOn => "On now.".into(),
        NightLightMode::Schedule => match (live.daylight, live.next_change) {
            (true, Some(t)) => format!(
                "It's daytime. The screen turns warmer at {}.",
                mados_api::dnd::when(t, now)
            ),
            (false, Some(t)) => format!("On now, until {}.", mados_api::dnd::when(t, now)),
            (true, None) => "It's daytime. The screen turns warmer at sunset.".into(),
            (false, None) => "On now, until sunrise.".into(),
        },
    }
}

/// Appends the Night Light heading and card to the Display page.
pub fn section(content: &gtk::Box) {
    content.append(&crate::pages::section_label("Night Light"));
    let card = crate::pages::card();
    let Some(rc) = night_light::config_path() else {
        card.append(&widgets::status_label());
        content.append(&card);
        return;
    };

    let modes = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    modes.add_css_class("linked");
    let mut first: Option<gtk::ToggleButton> = None;
    let mut buttons = Vec::new();
    for mode in NightLightMode::ALL {
        let b = gtk::ToggleButton::with_label(mode.label());
        if let Some(f) = &first {
            b.set_group(Some(f));
        } else {
            first = Some(b.clone());
        }
        modes.append(&b);
        buttons.push((mode, b));
    }
    card.append(&modes);

    let warmth_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let cooler = gtk::Label::builder().label("Cooler").css_classes(["dim-label"]).build();
    let warmer = gtk::Label::builder().label("Warmer").css_classes(["dim-label"]).build();
    // Left = cooler (higher kelvin), as in KDE's settings.
    let scale = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        f64::from(night_light::MIN_KELVIN),
        f64::from(night_light::MAX_KELVIN),
        100.0,
    );
    scale.set_inverted(true);
    scale.set_hexpand(true);
    scale.set_draw_value(false);
    scale.add_mark(f64::from(night_light::DEFAULT_KELVIN), gtk::PositionType::Bottom, None);
    scale.set_tooltip_text(Some("Colour temperature at night"));
    warmth_row.append(&cooler);
    warmth_row.append(&scale);
    warmth_row.append(&warmer);
    card.append(&warmth_row);

    let now = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .label("Reading…")
        .build();
    card.append(&now);
    let schedule = gtk::Button::builder()
        .label("Change Sunset and Sunrise Times…")
        .halign(gtk::Align::Start)
        .visible(false)
        .sensitive(crate::kde_settings_available())
        .tooltip_text("Your location or fixed times, in KDE System Settings")
        .build();
    schedule.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_nighttime")
            .spawn();
    });
    card.append(&schedule);
    let status = widgets::status_label();
    status.set_visible(false);
    card.append(&status);
    content.append(&card);

    let syncing = Rc::new(Cell::new(false));
    let reload: Rc<dyn Fn()> = Rc::new({
        let (rc, buttons, scale, now, schedule, syncing) = (
            rc.clone(),
            buttons.clone(),
            scale.clone(),
            now.clone(),
            schedule.clone(),
            syncing.clone(),
        );
        move || {
            let (buttons, scale, now, schedule, syncing) = (
                buttons.clone(),
                scale.clone(),
                now.clone(),
                schedule.clone(),
                syncing.clone(),
            );
            let rc = rc.clone();
            bg::run(
                move || read(rc),
                move |r| {
                    syncing.set(true);
                    for (mode, b) in &buttons {
                        b.set_active(*mode == r.settings.mode);
                    }
                    scale.set_value(f64::from(r.settings.kelvin));
                    now.set_label(&now_text(&r));
                    schedule.set_visible(r.settings.mode == NightLightMode::Schedule);
                    syncing.set(false);
                },
            );
        }
    });
    reload();

    for (mode, b) in &buttons {
        let (mode, rc, status, syncing, reload) = (*mode, rc.clone(), status.clone(), syncing.clone(), reload.clone());
        b.connect_toggled(move |b| {
            if syncing.get() || !b.is_active() {
                return;
            }
            let (rc, status, reload) = (rc.clone(), status.clone(), reload.clone());
            bg::run(
                move || save(rc, |p| night_light::set_mode(p, mode)),
                move |r| {
                    widgets::show_status(&status, r.err().as_deref().unwrap_or(""));
                    // KWin answers with the new state a moment later.
                    glib::timeout_add_local_once(Duration::from_millis(300), move || reload());
                },
            );
        });
    }

    // Preview while the slider moves; save once it settles, then end the
    // preview so KWin shows what the schedule says.
    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    scale.connect_value_changed(move |sc| {
        if syncing.get() {
            return;
        }
        let kelvin = (sc.value() / 100.0).round() as u32 * 100;
        bg::run(
            move || {
                if let Ok(c) = bg::session_bus() {
                    let _ = zbus::block_on(night_light::preview(c.inner(), kelvin));
                }
            },
            |_| {},
        );
        if let Some(id) = pending.borrow_mut().take() {
            id.remove();
        }
        let (rc, status, pending_inner, reload) = (rc.clone(), status.clone(), pending.clone(), reload.clone());
        let id = glib::timeout_add_local_once(Duration::from_millis(1200), move || {
            pending_inner.borrow_mut().take();
            bg::run(
                move || {
                    let r = save(rc, |p| night_light::set_kelvin(p, kelvin));
                    if let Ok(c) = bg::session_bus() {
                        let _ = zbus::block_on(night_light::stop_preview(c.inner()));
                    }
                    r
                },
                move |r| {
                    widgets::show_status(&status, r.err().as_deref().unwrap_or(""));
                    reload();
                },
            );
        });
        *pending.borrow_mut() = Some(id);
    });
}
