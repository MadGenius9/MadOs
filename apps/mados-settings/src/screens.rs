//! Screens section of the Display page: resolution, refresh rate and scale.
//!
//! The compositor (KWin) owns the screens; `mados_display` reads and changes
//! them through KDE's output protocols, as KDE's own display settings do.
//! Every change asks "Keep these display settings?" and goes back by itself
//! after [`mados_display::KEEP_SECONDS`], so a resolution the screen cannot
//! show never leaves the user stuck. Closing the question also goes back.

use crate::{bg, pages, widgets};
use gtk::glib;
use gtk::prelude::*;
use mados_display::{Change, DisplayError, Screen, Snapshot, KEEP_SECONDS, SCALES};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// Reloads the section; set once the loader exists.
type Reload = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// A dropdown with the values behind its labels.
struct Choice<T> {
    dropdown: gtk::DropDown,
    values: Vec<T>,
}

impl<T: Copy + PartialEq> Choice<T> {
    fn new(items: &[(T, String)], current: Option<T>) -> Choice<T> {
        let labels: Vec<&str> = items.iter().map(|(_, l)| l.as_str()).collect();
        let dropdown = gtk::DropDown::from_strings(&labels);
        let values: Vec<T> = items.iter().map(|(v, _)| *v).collect();
        if let Some(i) = current.and_then(|c| values.iter().position(|v| *v == c)) {
            dropdown.set_selected(i as u32);
        }
        Choice { dropdown, values }
    }

    fn selected(&self) -> Option<T> {
        self.values.get(self.dropdown.selected() as usize).copied()
    }
}

fn row(label: &str, hint: Option<&str>, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let texts = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .build();
    texts.append(&gtk::Label::builder().label(label).xalign(0.0).build());
    if let Some(h) = hint {
        texts.append(
            &gtk::Label::builder()
                .label(h)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    row.append(&texts);
    control.set_valign(gtk::Align::Center);
    row.append(control);
    row
}

fn scale_label(p: u32) -> String {
    if p == 100 {
        "100% (normal size)".into()
    } else {
        format!("{p}%")
    }
}

/// Appends the Screens heading and one card per screen that is on.
pub fn section(content: &gtk::Box) {
    content.append(&pages::section_label("Screens"));
    let cards = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    content.append(&cards);
    let status = widgets::status_label();
    status.set_visible(false);
    content.append(&status);

    // Set while the dropdowns show what was read, so that is not sent back.
    let syncing = Rc::new(Cell::new(false));
    let reload: Reload = Rc::default();
    let load: Rc<dyn Fn()> = Rc::new({
        let (cards, status, syncing, reload) = (cards.clone(), status.clone(), syncing.clone(), reload.clone());
        move || {
            let (cards, status, syncing, reload) = (cards.clone(), status.clone(), syncing.clone(), reload.clone());
            bg::run(mados_display::screens, move |res| {
                while let Some(c) = cards.first_child() {
                    cards.remove(&c);
                }
                let screens = match res {
                    Ok(s) => s,
                    Err(e) => {
                        widgets::show_status(&status, &unavailable(&e));
                        return;
                    }
                };
                let Some(again) = reload.borrow().clone() else {
                    return;
                };
                syncing.set(true);
                let on: Vec<&Screen> = screens.iter().filter(|s| s.enabled && s.current.is_some()).collect();
                if on.is_empty() {
                    widgets::show_status(&status, "No screen is turned on.");
                }
                for s in &on {
                    cards.append(&screen_card(s, on.len() > 1, &status, &syncing, &again));
                }
                syncing.set(false);
            });
        }
    });
    *reload.borrow_mut() = Some(load.clone());
    load();
}

fn unavailable(e: &DisplayError) -> String {
    match e {
        DisplayError::NoSession | DisplayError::Unsupported => {
            "Resolution and scale can be changed only in the desktop session.".into()
        }
        other => format!("Could not read the screens: {other}."),
    }
}

fn screen_card(
    s: &Screen,
    several: bool,
    status: &gtk::Label,
    syncing: &Rc<Cell<bool>>,
    reload: &Rc<dyn Fn()>,
) -> gtk::Box {
    let card = pages::card();
    let cur = s.current.unwrap_or_default();
    if several || !s.description.is_empty() {
        let title = if s.rank() == 1 && several {
            format!("{} (main screen)", s.label())
        } else {
            s.label()
        };
        card.append(
            &gtk::Label::builder()
                .label(title)
                .xalign(0.0)
                .css_classes(["heading"])
                .build(),
        );
    }

    let res_items: Vec<((u32, u32), String)> = s
        .resolutions()
        .iter()
        .map(|m| {
            let mut l = m.resolution();
            if m.preferred {
                l.push_str(" (recommended)");
            }
            ((m.width, m.height), l)
        })
        .collect();
    let resolution = Choice::new(&res_items, Some((cur.width, cur.height)));
    card.append(&row("Resolution", None, &resolution.dropdown));

    let rate_items: Vec<(u32, String)> = s.refresh_rates().iter().map(|m| (m.refresh_mhz, m.refresh())).collect();
    let refresh = Choice::new(&rate_items, Some(cur.refresh_mhz));
    if rate_items.len() > 1 {
        card.append(&row("Refresh rate", Some("Higher is smoother."), &refresh.dropdown));
    }

    let mut scales: Vec<u32> = SCALES.to_vec();
    let now = s.scale_percent();
    if !scales.contains(&now) {
        scales.push(now);
        scales.sort_unstable();
    }
    let scale_items: Vec<(u32, String)> = scales.iter().map(|&p| (p, scale_label(p))).collect();
    let scale = Choice::new(&scale_items, Some(now));
    card.append(&row(
        "Scale",
        Some("Makes text, apps and everything else bigger or smaller."),
        &scale.dropdown,
    ));

    let name = s.name.clone();
    let apply: Rc<dyn Fn(Change)> = Rc::new({
        let (card, status, reload) = (card.clone(), status.clone(), reload.clone());
        move |change| {
            card.set_sensitive(false);
            widgets::show_status(&status, "");
            let (card, status, reload, name) = (card.clone(), status.clone(), reload.clone(), name.clone());
            let target = name.clone();
            bg::run(
                move || mados_display::change(Some(&target), &change),
                move |res| {
                    card.set_sensitive(true);
                    match res {
                        Ok(before) => keep_or_undo(&card, before, status, reload),
                        Err(e) => {
                            widgets::show_status(&status, &format!("Could not change the screen: {e}."));
                            reload();
                        }
                    }
                },
            );
        }
    });

    let resolution = Rc::new(resolution);
    {
        let (apply, syncing, r) = (apply.clone(), syncing.clone(), resolution.clone());
        resolution.dropdown.connect_selected_notify(move |_| {
            if let (false, Some((width, height))) = (syncing.get(), r.selected()) {
                apply(Change::Resolution { width, height });
            }
        });
    }
    let refresh = Rc::new(refresh);
    {
        let (apply, syncing, r) = (apply.clone(), syncing.clone(), refresh.clone());
        refresh.dropdown.connect_selected_notify(move |_| {
            if let (false, Some(refresh_mhz)) = (syncing.get(), r.selected()) {
                apply(Change::Refresh { refresh_mhz });
            }
        });
    }
    let scale = Rc::new(scale);
    {
        let (apply, syncing, sc) = (apply.clone(), syncing.clone(), scale.clone());
        scale.dropdown.connect_selected_notify(move |_| {
            if let (false, Some(percent)) = (syncing.get(), sc.selected()) {
                apply(Change::Scale { percent });
            }
        });
    }
    card
}

/// Asks whether to keep the new settings, counting down; anything but
/// "Keep Changes" goes back to `before`.
fn keep_or_undo(parent: &gtk::Box, before: Snapshot, status: gtk::Label, reload: Rc<dyn Fn()>) {
    let window = gtk::Window::builder()
        .title("Keep these display settings?")
        .modal(true)
        .resizable(false)
        .default_width(420)
        .build();
    if let Some(p) = parent.root().and_downcast::<gtk::Window>() {
        window.set_transient_for(Some(&p));
    }
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(20)
        .margin_bottom(20)
        .margin_start(20)
        .margin_end(20)
        .build();
    body.append(
        &gtk::Label::builder()
            .label("Keep these display settings?")
            .xalign(0.0)
            .css_classes(["title-3"])
            .build(),
    );
    let countdown = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    body.append(&countdown);
    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::End)
        .build();
    let back = gtk::Button::with_label("Go Back");
    let keep = gtk::Button::builder()
        .label("Keep Changes")
        .css_classes(["suggested-action"])
        .build();
    buttons.append(&back);
    buttons.append(&keep);
    body.append(&buttons);
    window.set_child(Some(&body));

    let left = Rc::new(Cell::new(KEEP_SECONDS));
    let show = {
        let (countdown, left) = (countdown.clone(), left.clone());
        move || {
            countdown.set_label(&format!(
                "Going back to the previous settings in {} seconds.",
                left.get()
            ))
        }
    };
    show();

    // Decided once: keep, or go back (button, timeout or closing the window).
    let decided = Rc::new(Cell::new(false));
    let timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let finish: Rc<dyn Fn(bool)> = Rc::new({
        let (window, decided, timer) = (window.clone(), decided.clone(), timer.clone());
        move |keep: bool| {
            if decided.replace(true) {
                return;
            }
            if let Some(id) = timer.borrow_mut().take() {
                id.remove();
            }
            window.close();
            if keep {
                widgets::show_status(&status, "");
                reload();
                return;
            }
            let (status, reload, before) = (status.clone(), reload.clone(), before.clone());
            bg::run(
                move || mados_display::restore(&before),
                move |res| {
                    let msg = match res {
                        Ok(()) => "The previous display settings are back.".to_string(),
                        Err(e) => format!("Could not go back to the previous display settings: {e}."),
                    };
                    widgets::show_status(&status, &msg);
                    reload();
                },
            );
        }
    });
    {
        let f = finish.clone();
        keep.connect_clicked(move |_| f(true));
    }
    {
        let f = finish.clone();
        back.connect_clicked(move |_| f(false));
    }
    {
        let f = finish.clone();
        window.connect_close_request(move |_| {
            f(false);
            glib::Propagation::Proceed
        });
    }
    let id = glib::timeout_add_local(Duration::from_secs(1), {
        let (left, finish, timer) = (left.clone(), finish.clone(), timer.clone());
        move || {
            left.set(left.get().saturating_sub(1));
            show();
            if left.get() == 0 {
                timer.borrow_mut().take();
                finish(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        }
    });
    *timer.borrow_mut() = Some(id);
    window.present();
    back.grab_focus();
}
