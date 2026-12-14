//! Health check page: "What's wrong with my computer?"
//!
//! Runs `mados_api::health::check` (read-only) and lists its findings in
//! plain English, each with its fix as a button. Fixes that change something
//! ask first, then go to the owning service: NetworkManager (Wi-Fi),
//! org.mados.System1 (restart), systemd (start a failed service again, with
//! systemd's own polkit check for system services). Opening a page needs no
//! question; it only switches the page. "Free up space" opens Storage, which
//! shows what can be cleaned and asks with the amounts.

use crate::{bg, widgets};
use gtk::glib;
use gtk::prelude::*;
use mados_api::health::{self, Finding, Fix, HealthReport, Severity};
use mados_api::SystemProxyBlocking;
use std::path::Path;
use std::rc::Rc;

fn run_check() -> HealthReport {
    let system = bg::system_bus().ok();
    let session = bg::session_bus().ok();
    zbus::block_on(health::check(
        system.as_ref().map(|c| c.inner()),
        session.as_ref().map(|c| c.inner()),
        Path::new("/"),
    ))
}

/// Carries out a fix that changes something (after the user confirmed).
fn apply(fix: &Fix) -> Result<String, String> {
    match fix {
        Fix::OpenSettings { .. } | Fix::FreeUpSpace => Ok(String::new()),
        Fix::TurnWifiOn => {
            let conn = bg::system_bus().map_err(|e| bg::describe(&e))?;
            zbus::block_on(mados_api::network::set_wifi_enabled(conn.inner(), true)).map_err(|e| bg::describe(&e))?;
            Ok("Wi-Fi is on.".into())
        }
        Fix::Restart => {
            SystemProxyBlocking::new(&bg::system_bus().map_err(|e| bg::describe(&e))?)
                .and_then(|p| p.reboot())
                .map_err(|e| bg::describe(&e))?;
            Ok("Restarting…".into())
        }
        Fix::RestartService { unit, user } => {
            let conn = if *user { bg::session_bus() } else { bg::system_bus() }.map_err(|e| bg::describe(&e))?;
            zbus::block_on(health::restart_failed_unit(conn.inner(), unit))
                .map(|()| format!("\"{unit}\" started again without errors."))
                .map_err(|e| format!("Could not start \"{unit}\" again. {e}"))
        }
    }
}

/// "Do this? More words." → ("Do this?", "More words.") for a dialog.
pub fn split_question(q: &str) -> (&str, &str) {
    match q.find("? ") {
        Some(i) => (&q[..=i], q[i + 2..].trim()),
        None => (q, ""),
    }
}

pub fn severity_icon(s: Severity) -> (&'static str, &'static str) {
    match s {
        Severity::Problem => ("dialog-error-symbolic", "sev-problem"),
        Severity::Warning => ("dialog-warning-symbolic", "sev-warning"),
        Severity::Info => ("dialog-information-symbolic", "sev-info"),
    }
}

/// "Checked storage, memory and network. Couldn't check updates (reason)."
pub fn coverage(r: &HealthReport) -> String {
    let mut s = String::new();
    if !r.checked.is_empty() {
        s.push_str(&format!("Checked: {}.", r.checked.join(", ")));
    }
    if !r.skipped.is_empty() {
        let skipped: Vec<String> = r.skipped.iter().map(|(a, why)| format!("{a} ({why})")).collect();
        s.push_str(&format!(" Couldn't check: {}.", skipped.join(", ")));
    }
    s.trim().to_string()
}

struct Page {
    icon: gtk::Image,
    headline: gtk::Label,
    when: gtk::Label,
    again: gtk::Button,
    list: gtk::Box,
    coverage: gtk::Label,
    status: gtk::Label,
}

impl Page {
    /// The result of the last fix; hidden when empty so it takes no room.
    fn set_status(&self, text: &str) {
        self.status.set_label(text);
        self.status.set_visible(!text.is_empty());
    }

    fn refresh(self: &Rc<Self>) {
        self.again.set_sensitive(false);
        self.when.set_label("Checking…");
        let page = self.clone();
        bg::run(run_check, move |r| page.show(&r));
    }

    fn show(self: &Rc<Self>, r: &HealthReport) {
        self.again.set_sensitive(true);
        let worst = r.findings.first().map(|f| f.severity);
        let (icon, class) = match worst {
            Some(Severity::Problem | Severity::Warning) => severity_icon(worst.unwrap()),
            _ => ("emblem-ok-symbolic", "sev-ok"),
        };
        self.icon.set_icon_name(Some(icon));
        for c in ["sev-problem", "sev-warning", "sev-info", "sev-ok"] {
            self.icon.remove_css_class(c);
        }
        self.icon.add_css_class(class);
        self.headline.set_label(&r.headline());
        let time = glib::DateTime::now_local()
            .ok()
            .and_then(|t| t.format("%H:%M").ok())
            .map(|t| format!("Checked at {t}."))
            .unwrap_or_default();
        self.when.set_label(&time);
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        for f in &r.findings {
            self.list.append(&self.row(f));
        }
        self.coverage.set_label(&coverage(r));
    }

    fn row(self: &Rc<Self>, f: &Finding) -> gtk::Box {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(14)
            .css_classes(["card"])
            .build();
        let (icon, class) = severity_icon(f.severity);
        row.append(
            &gtk::Image::builder()
                .icon_name(icon)
                .pixel_size(24)
                .valign(gtk::Align::Start)
                .css_classes([class])
                .build(),
        );
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .build();
        text.append(
            &gtk::Label::builder()
                .label(&f.title)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["heading"])
                .build(),
        );
        text.append(
            &gtk::Label::builder()
                .label(&f.detail)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label"])
                .build(),
        );
        row.append(&text);
        if let Some(fix) = &f.fix {
            let b = gtk::Button::builder()
                .label(fix.label())
                .valign(gtk::Align::Center)
                .build();
            if f.severity == Severity::Problem {
                b.add_css_class("suggested-action");
            }
            let (page, fix) = (self.clone(), fix.clone());
            b.connect_clicked(move |b| page.fix(b, &fix));
            row.append(&b);
        }
        row
    }

    fn fix(self: &Rc<Self>, button: &gtk::Button, fix: &Fix) {
        let page = match fix {
            Fix::OpenSettings { page } => Some(page.as_str()),
            Fix::FreeUpSpace => Some("storage"),
            _ => None,
        };
        if let Some(page) = page {
            if let Some(stack) = button.ancestor(gtk::Stack::static_type()).and_downcast::<gtk::Stack>() {
                if stack.child_by_name(page).is_some() {
                    stack.set_visible_child_name(page);
                }
            }
            return;
        }
        let Some(question) = fix.question() else { return };
        let (page, fix, button) = (self.clone(), fix.clone(), button.clone());
        let (message, detail) = split_question(&question);
        widgets::confirm(&button.clone(), message, detail, &fix.label(), move || {
            button.set_sensitive(false);
            page.set_status("Working…");
            let (page, fix) = (page.clone(), fix.clone());
            bg::run(
                move || apply(&fix),
                move |result| {
                    let text = match result {
                        Ok(m) => m,
                        Err(e) => e,
                    };
                    page.set_status(&text);
                    page.refresh();
                },
            );
        });
    }
}

pub fn page() -> gtk::Widget {
    let (root, content) = widgets::page(
        "Health check",
        Some(
            "Looks for common problems: disk space, memory, battery, network, updates and services that \
             stopped. Where a safe fix exists, it is one click away, and it always asks before changing anything.",
        ),
    );

    let summary = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(16)
        .css_classes(["card"])
        .build();
    let icon = gtk::Image::builder()
        .icon_name("content-loading-symbolic")
        .pixel_size(40)
        .build();
    summary.append(&icon);
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    let headline = gtk::Label::builder()
        .label("Checking…")
        .xalign(0.0)
        .wrap(true)
        .css_classes(["health-headline"])
        .build();
    let when = widgets::status_label();
    text.append(&headline);
    text.append(&when);
    summary.append(&text);
    let again = gtk::Button::builder()
        .label("Check Again")
        .valign(gtk::Align::Center)
        .build();
    summary.append(&again);
    content.append(&summary);

    let status = widgets::status_label();
    status.set_visible(false);
    content.append(&status);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.append(&list);
    let coverage = widgets::status_label();
    coverage.set_margin_top(8);
    content.append(&coverage);

    let page = Rc::new(Page {
        icon,
        headline,
        when,
        again: again.clone(),
        list,
        coverage,
        status,
    });
    {
        let page = page.clone();
        again.connect_clicked(move |_| {
            page.set_status("");
            page.refresh();
        });
    }
    // Check whenever the page is shown, so it is never stale.
    {
        let page = page.clone();
        root.connect_map(move |_| page.refresh());
    }
    root.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_lists_what_was_and_was_not_checked() {
        let r = HealthReport {
            schema: 1,
            findings: vec![],
            checked: vec!["storage".into(), "memory".into()],
            skipped: vec![("updates".into(), "the service is not running".into())],
        };
        assert_eq!(
            coverage(&r),
            "Checked: storage, memory. Couldn't check: updates (the service is not running)."
        );
        assert_eq!(coverage(&HealthReport::default()), "");
    }

    #[test]
    fn questions_split_into_message_and_detail() {
        assert_eq!(
            split_question("Restart now? Unsaved work may be lost."),
            ("Restart now?", "Unsaved work may be lost.")
        );
        assert_eq!(split_question("Turn Wi-Fi on?"), ("Turn Wi-Fi on?", ""));
    }

    #[test]
    fn every_severity_has_an_icon() {
        for s in [Severity::Problem, Severity::Warning, Severity::Info] {
            assert!(severity_icon(s).0.ends_with("-symbolic"));
        }
    }
}
