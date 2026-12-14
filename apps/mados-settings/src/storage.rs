//! Storage page: how full the disks are, and "Free up space".
//!
//! The cleanup uses `mados_api::cleanup`, like the assistant: it looks first
//! and shows how much each item would free, deletes only what is ticked and
//! asks before deleting. The user's trash and caches are cleaned here, as the
//! user; old system logs, crash reports and unused runtimes go through
//! org.mados.System1.FreeUpSpace, which asks for an administrator password
//! (polkit). The previous system version is never cleaned.

use crate::health::split_question;
use crate::{bg, widgets};
use gtk::prelude::*;
use mados_api::cleanup::{self, Item, Outcome, Report, UserDirs};
use mados_core::sysinfo::{self, format_bytes, SessionEnv, StorageInfo};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::SystemTime;

fn scan() -> Report {
    let system = bg::system_bus().ok();
    let user = match UserDirs::from_env() {
        Some(d) => cleanup::scan_user(&d, SystemTime::now()),
        None => Item::USER
            .into_iter()
            .map(|i| cleanup::Entry::failed(i, "HOME is not set"))
            .collect(),
    };
    let sys = match &system {
        Some(c) => zbus::block_on(cleanup::system_report(c.inner())),
        None => Err("the system bus is not available".into()),
    };
    cleanup::combine(user, sys)
}

fn clean(items: Vec<Item>) -> Outcome {
    let system = bg::system_bus().ok();
    let now = SystemTime::now();
    let mut out = match UserDirs::from_env() {
        Some(d) => cleanup::clean_user(&d, &items, now),
        None => Outcome::default(),
    };
    out.merge(zbus::block_on(cleanup::clean_system(
        system.as_ref().map(|c| c.inner()),
        &items,
    )));
    out
}

fn disk_card(s: &StorageInfo) -> gtk::Box {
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
    card
}

struct Cleanup {
    disks: gtk::Box,
    headline: gtk::Label,
    again: gtk::Button,
    rows: gtk::Box,
    free: gtk::Button,
    status: gtk::Label,
    kept: gtk::Label,
    report: RefCell<Report>,
    checks: RefCell<Vec<(Item, gtk::CheckButton)>>,
}

impl Cleanup {
    fn refresh(self: &Rc<Self>) {
        self.again.set_sensitive(false);
        self.free.set_sensitive(false);
        self.headline.set_label("Looking for files that are safe to delete…");
        let disks = self.disks.clone();
        bg::run(
            || sysinfo::collect(&SessionEnv::default()).storage,
            move |entries| {
                while let Some(c) = disks.first_child() {
                    disks.remove(&c);
                }
                if entries.is_empty() {
                    disks.append(&gtk::Label::new(Some("Storage information is unavailable.")));
                }
                for s in &entries {
                    disks.append(&disk_card(s));
                }
            },
        );
        let page = self.clone();
        bg::run(scan, move |r| page.show(r));
    }

    fn selected(&self) -> Vec<Item> {
        self.checks
            .borrow()
            .iter()
            .filter(|(_, c)| c.is_active() && c.is_sensitive())
            .map(|(i, _)| *i)
            .collect()
    }

    /// Button label and sensitivity follow the ticked items.
    fn update_button(&self) {
        let items = self.selected();
        let bytes = self.report.borrow().total(&items);
        if items.is_empty() {
            self.free.set_label("Free Up Space");
            self.free.set_sensitive(false);
        } else {
            self.free.set_label(&format!("Free Up {}", format_bytes(bytes)));
            self.free.set_sensitive(true);
        }
    }

    fn show(self: &Rc<Self>, r: Report) {
        self.again.set_sensitive(true);
        let cleanable = r.cleanable();
        self.headline.set_label(&if cleanable.is_empty() {
            "Nothing to clean up right now.".to_string()
        } else {
            format!("You can safely free {}.", format_bytes(r.total(&cleanable)))
        });
        while let Some(c) = self.rows.first_child() {
            self.rows.remove(&c);
        }
        let mut checks = Vec::new();
        for e in &r.entries {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(12)
                .build();
            let check = gtk::CheckButton::builder()
                .active(cleanable.contains(&e.item))
                .sensitive(cleanable.contains(&e.item))
                .valign(gtk::Align::Start)
                .build();
            row.append(&check);
            let text = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();
            text.append(
                &gtk::Label::builder()
                    .label(e.item.title())
                    .xalign(0.0)
                    .css_classes(["heading"])
                    .build(),
            );
            let mut about = e.item.description();
            if !e.names.is_empty() {
                about.push_str(&format!(" ({})", e.names.join(", ")));
            }
            if e.item.is_system() && cleanable.contains(&e.item) {
                about.push_str(" Needs an administrator password.");
            }
            text.append(
                &gtk::Label::builder()
                    .label(about)
                    .xalign(0.0)
                    .wrap(true)
                    .css_classes(["dim-label"])
                    .build(),
            );
            row.append(&text);
            row.append(
                &gtk::Label::builder()
                    .label(e.describe())
                    .valign(gtk::Align::Start)
                    .css_classes(if cleanable.contains(&e.item) {
                        vec!["heading"]
                    } else {
                        vec!["dim-label"]
                    })
                    .build(),
            );
            let page = self.clone();
            check.connect_toggled(move |_| page.update_button());
            // Clicking the words ticks the box too.
            let click = gtk::GestureClick::new();
            let c = check.clone();
            click.connect_released(move |_, _, _, _| {
                if c.is_sensitive() {
                    c.set_active(!c.is_active());
                }
            });
            text.add_controller(click);
            self.rows.append(&row);
            checks.push((e.item, check));
        }
        *self.checks.borrow_mut() = checks;
        widgets::show_status(&self.kept, &r.kept.join(" "));
        *self.report.borrow_mut() = r;
        self.update_button();
    }

    fn free_up(self: &Rc<Self>) {
        let items = self.selected();
        let Some(question) = self.report.borrow().question(&items) else {
            return;
        };
        let (message, detail) = split_question(&question);
        let page = self.clone();
        let label = self.free.label().map(|l| l.to_string()).unwrap_or_default();
        widgets::confirm(
            &self.free,
            message,
            detail,
            &label.replace("Free Up", "Free up"),
            move || {
                page.free.set_sensitive(false);
                page.again.set_sensitive(false);
                widgets::show_status(&page.status, "Cleaning up…");
                let (page, items) = (page.clone(), items.clone());
                bg::run(
                    move || clean(items),
                    move |out| {
                        widgets::show_status(&page.status, &out.message());
                        page.refresh();
                    },
                );
            },
        );
    }
}

pub fn page() -> gtk::Widget {
    let (root, content) = widgets::page("Storage", Some("Space on the system and data filesystems."));
    let disks = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&disks);

    content.append(&crate::pages::section_label("Free up space"));
    let card = crate::pages::card();
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let headline = gtk::Label::builder()
        .label("Looking for files that are safe to delete…")
        .xalign(0.0)
        .wrap(true)
        .hexpand(true)
        .css_classes(["health-headline"])
        .build();
    top.append(&headline);
    let again = gtk::Button::builder()
        .label("Look Again")
        .valign(gtk::Align::Center)
        .build();
    top.append(&again);
    card.append(&top);
    let intro = widgets::status_label();
    intro.set_label(
        "Only files that are safe to delete are listed. Your documents, photos and apps are never touched, \
         and nothing is deleted until you agree.",
    );
    card.append(&intro);
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 14);
    rows.set_margin_top(6);
    card.append(&rows);
    // The last cleanup's result, above the button.
    let status = widgets::status_label();
    status.set_margin_top(6);
    status.set_visible(false);
    card.append(&status);
    let free = gtk::Button::builder()
        .label("Free Up Space")
        .sensitive(false)
        .halign(gtk::Align::End)
        .margin_top(6)
        .css_classes(["suggested-action"])
        .build();
    card.append(&free);
    content.append(&card);
    let kept = widgets::status_label();
    kept.set_visible(false);
    content.append(&kept);

    let page = Rc::new(Cleanup {
        disks,
        headline,
        again: again.clone(),
        rows,
        free: free.clone(),
        status,
        kept,
        report: RefCell::default(),
        checks: RefCell::default(),
    });
    {
        let page = page.clone();
        again.connect_clicked(move |_| {
            widgets::show_status(&page.status, "");
            page.refresh();
        });
    }
    {
        let page = page.clone();
        free.connect_clicked(move |_| page.free_up());
    }
    // Look whenever the page is shown, so sizes are never stale.
    {
        let page = page.clone();
        root.connect_map(move |_| page.refresh());
    }
    root.upcast()
}
