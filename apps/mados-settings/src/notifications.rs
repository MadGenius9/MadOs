//! Notifications page: Do Not Disturb.
//!
//! Reads and writes Plasma's own Do Not Disturb setting (`mados_api::dnd`,
//! the user's `plasmanotifyrc`), so the panel's bell and this page always
//! agree; Plasma applies a change at once. Nothing here needs privileges.

use crate::{bg, widgets};
use gtk::glib;
use gtk::prelude::*;
use mados_api::dnd::{self, AutoQuiet, DndLength, DndStatus};
use mados_api::kconfig;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

/// Lengths offered for Do Not Disturb, in drop-down order.
const LENGTHS: [(DndLength, &str); 5] = [
    (DndLength::UntilTurnedOff, "Until I turn it off"),
    (DndLength::Minutes(60), "For 1 hour"),
    (DndLength::Minutes(4 * 60), "For 4 hours"),
    (DndLength::UntilMorning, "Until tomorrow morning"),
    (DndLength::Minutes(24 * 60), "For 24 hours"),
];

struct Read {
    status: DndStatus,
    auto: AutoQuiet,
    /// An app asked the notification server for quiet (Plasma's `Inhibited`
    /// while Do Not Disturb itself is off).
    app_quiet: bool,
    /// The desktop's notification server answered.
    server: bool,
}

fn read(rc: PathBuf) -> Read {
    let status = dnd::status(&rc, kconfig::now());
    let quiet = bg::session_bus()
        .ok()
        .and_then(|c| zbus::block_on(dnd::shell_quiet(c.inner())));
    Read {
        status,
        auto: dnd::auto_quiet(&rc),
        app_quiet: quiet == Some(true) && !status.on,
        server: quiet.is_some(),
    }
}

/// Saves with `edit`, then tells Plasma. The error is shown to the user.
fn save(
    rc: PathBuf,
    edit: impl FnOnce(&std::path::Path) -> std::io::Result<()> + Send + 'static,
) -> Result<(), String> {
    edit(&rc).map_err(|e| format!("Could not save the setting: {e}"))?;
    if let Ok(conn) = bg::session_bus() {
        // Without the signal Plasma reads the setting at the next login.
        let _ = zbus::block_on(dnd::apply(conn.inner()));
    }
    Ok(())
}

fn headline(st: &DndStatus) -> String {
    let now = kconfig::now();
    match (st.on, st.until) {
        (false, _) => "Off. Notifications pop up as usual.".into(),
        (true, None) => "On until you turn it off.".into(),
        (true, Some(t)) => format!("On until {}.", dnd::when(t, now)),
    }
}

pub fn page() -> gtk::Widget {
    let (root, content) = widgets::page("Notifications", Some("Choose when notifications may interrupt you."));
    let Some(rc) = dnd::config_path() else {
        content.append(&widgets::status_label());
        return root.upcast();
    };

    let card = crate::pages::card();
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    texts.set_hexpand(true);
    let title = gtk::Label::builder()
        .label("Do Not Disturb")
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let state = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .label("Reading…")
        .css_classes(["dim-label"])
        .build();
    texts.append(&title);
    texts.append(&state);
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    top.append(&texts);
    top.append(&switch);
    card.append(&top);

    let length_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    length_row.append(
        &gtk::Label::builder()
            .label("How long")
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    let labels: Vec<&str> = LENGTHS.iter().map(|(_, l)| *l).collect();
    let length = gtk::DropDown::from_strings(&labels);
    length_row.append(&length);
    card.append(&length_row);
    card.append(
        &gtk::Label::builder()
            .label("Notifications stay quiet: no pop-ups and no sounds. They still wait for you in the notification history, and urgent warnings such as a nearly empty battery still show.")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let app_note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .css_classes(["sev-info"])
        .label("An app has paused notifications for now, for example a presentation or a full-screen game.")
        .build();
    card.append(&app_note);
    content.append(&card);

    content.append(&crate::pages::section_label("Turn On Automatically"));
    let auto_card = crate::pages::card();
    let fullscreen = gtk::CheckButton::with_label("While an app is full screen (films, games, presentations)");
    let sharing = gtk::CheckButton::with_label("While sharing or mirroring the screen (calls, projectors)");
    auto_card.append(&fullscreen);
    auto_card.append(&sharing);
    content.append(&auto_card);

    let status = widgets::status_label();
    status.set_visible(false);
    content.append(&status);
    content.append(
        &gtk::Label::builder()
            .label("Which apps may show notifications, their sounds and the pop-up position are set in KDE System Settings.")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let kde = gtk::Button::builder()
        .label("More in KDE System Settings")
        .halign(gtk::Align::Start)
        .sensitive(crate::kde_settings_available())
        .build();
    kde.connect_clicked(|_| {
        let _ = std::process::Command::new(crate::KDE_SETTINGS)
            .arg("kcm_notifications")
            .spawn();
    });
    content.append(&kde);

    // Set while the controls show what was read, so that is not saved back.
    let syncing = Rc::new(Cell::new(false));

    let reload: Rc<dyn Fn()> = Rc::new({
        let length_row = length_row.clone();
        let (rc, switch, state, length, app_note, fullscreen, sharing, status, syncing) = (
            rc.clone(),
            switch.clone(),
            state.clone(),
            length.clone(),
            app_note.clone(),
            fullscreen.clone(),
            sharing.clone(),
            status.clone(),
            syncing.clone(),
        );
        move || {
            let length_row = length_row.clone();
            let (rc, switch, state, length, app_note, fullscreen, sharing, status, syncing) = (
                rc.clone(),
                switch.clone(),
                state.clone(),
                length.clone(),
                app_note.clone(),
                fullscreen.clone(),
                sharing.clone(),
                status.clone(),
                syncing.clone(),
            );
            bg::run(
                move || read(rc),
                move |r| {
                    syncing.set(true);
                    switch.set_active(r.status.on);
                    state.set_label(&headline(&r.status));
                    // While on, the drop-down shows the length in use; a timed
                    // Do Not Disturb says when it ends instead.
                    if r.status.until_turned_off {
                        length.set_selected(0);
                    }
                    length_row.set_visible(!(r.status.on && !r.status.until_turned_off));
                    app_note.set_visible(r.app_quiet);
                    fullscreen.set_active(r.auto.fullscreen);
                    sharing.set_active(r.auto.sharing);
                    if !r.server {
                        widgets::show_status(
                            &status,
                            "The desktop's notification service is not answering; changes apply at the next login.",
                        );
                    }
                    syncing.set(false);
                },
            );
        }
    });
    reload();

    // Turning on uses the chosen length; changing the length while on
    // starts that length now.
    let turn = {
        let (rc, status, reload) = (rc.clone(), status.clone(), reload.clone());
        move |on: bool, choice: u32| {
            let (status, reload) = (status.clone(), reload.clone());
            let (len, _) = LENGTHS[(choice as usize).min(LENGTHS.len() - 1)];
            let until = on.then(|| len.end(kconfig::now()));
            bg::run(
                {
                    let rc = rc.clone();
                    move || save(rc, move |p| dnd::set(p, until))
                },
                move |r| {
                    widgets::show_status(&status, r.err().as_deref().unwrap_or(""));
                    reload();
                },
            );
        }
    };
    {
        let (turn, length, syncing) = (turn.clone(), length.clone(), syncing.clone());
        switch.connect_active_notify(move |s| {
            if !syncing.get() {
                turn(s.is_active(), length.selected());
            }
        });
    }
    {
        let (switch, syncing) = (switch.clone(), syncing.clone());
        length.connect_selected_notify(move |d| {
            if !syncing.get() && switch.is_active() {
                turn(true, d.selected());
            }
        });
    }
    let save_auto = {
        let (rc, fullscreen, sharing, status, syncing) = (
            rc.clone(),
            fullscreen.clone(),
            sharing.clone(),
            status.clone(),
            syncing.clone(),
        );
        move |_: &gtk::CheckButton| {
            if syncing.get() {
                return;
            }
            let auto = AutoQuiet {
                fullscreen: fullscreen.is_active(),
                sharing: sharing.is_active(),
            };
            let status = status.clone();
            let rc = rc.clone();
            bg::run(
                move || save(rc, move |p| dnd::set_auto_quiet(p, auto)),
                move |r| widgets::show_status(&status, r.err().as_deref().unwrap_or("")),
            );
        }
    };
    fullscreen.connect_toggled(save_auto.clone());
    sharing.connect_toggled(save_auto);

    // A timed Do Not Disturb ends by itself; keep the page current while shown.
    {
        let (root_weak, reload) = (root.downgrade(), reload.clone());
        glib::timeout_add_seconds_local(30, move || match root_weak.upgrade() {
            Some(r) => {
                if r.is_mapped() {
                    reload();
                }
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
    }
    root.connect_map(move |_| reload());
    root.upcast()
}
