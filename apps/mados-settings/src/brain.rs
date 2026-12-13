//! Assistant page: the opt-in AI brain (Claude). Settings only shows the
//! state and passes the user's choices to the assistant over D-Bus; the
//! assistant checks the key, keeps it in the user's keyring and switches
//! providers. The key is never shown again once saved.

use crate::bg;
use gtk::prelude::*;
use mados_api::{AssistantProxyBlocking, BrainStatus};
use std::cell::Cell;
use std::rc::Rc;

/// Where people get an API key.
pub const KEYS_URL: &str = "https://console.anthropic.com/settings/keys";

fn call(f: impl FnOnce(&AssistantProxyBlocking<'static>) -> zbus::Result<String>) -> Result<BrainStatus, String> {
    let run = || -> zbus::Result<String> {
        let proxy = AssistantProxyBlocking::new(&bg::session_bus()?)?;
        f(&proxy)
    };
    match run() {
        Ok(json) => serde_json::from_str(&json).map_err(|e| e.to_string()),
        // The assistant's refusals carry a readable sentence.
        Err(zbus::Error::MethodError(name, Some(msg), _))
            if name.as_str().starts_with("org.freedesktop.DBus.Error.Failed")
                || name.as_str().starts_with("org.freedesktop.DBus.Error.InvalidArgs") =>
        {
            Err(msg)
        }
        Err(zbus::Error::FDO(e)) => Err(match *e {
            zbus::fdo::Error::Failed(m) | zbus::fdo::Error::InvalidArgs(m) => m,
            other => other.to_string(),
        }),
        Err(e) => Err(format!("The assistant is not available: {}", bg::describe(&e))),
    }
}

/// One line on the key and the last problem.
pub fn describe(s: &BrainStatus) -> String {
    let key = match s.key_saved {
        Some(true) => "An API key is saved in your keyring.".to_string(),
        Some(false) => "No API key saved yet.".to_string(),
        None => String::new(),
    };
    let state = if s.enabled {
        format!(" Requests are understood by Claude ({}).", s.model)
    } else {
        " The AI brain is off; requests are understood on this device.".to_string()
    };
    let problem = s
        .problem
        .as_deref()
        .map(|p| format!("\nLast problem: {p}"))
        .unwrap_or_default();
    format!("{}{state}{problem}", key.trim_start()).trim().to_string()
}

struct View {
    switch: gtk::Switch,
    forget: gtk::Button,
    status: gtk::Label,
    /// Set while the switch shows the assistant's state, so programmatic
    /// changes are not taken as the user's choice.
    updating: Cell<bool>,
}

impl View {
    fn apply(&self, s: &BrainStatus) {
        self.updating.set(true);
        self.switch.set_active(s.enabled);
        self.updating.set(false);
        self.switch.set_sensitive(s.enabled || s.key_saved == Some(true));
        self.forget.set_sensitive(s.key_saved == Some(true));
    }
}

pub fn section(content: &gtk::Box) {
    content.append(
        &gtk::Label::builder()
            .label("AI brain")
            .xalign(0.0)
            .margin_top(12)
            .css_classes(["heading"])
            .build(),
    );
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .css_classes(["card"])
        .build();
    content.append(&card);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(
        &gtk::Label::builder()
            .label("Understand everyday sentences with Claude")
            .xalign(0.0)
            .build(),
    );
    text.append(
        &gtk::Label::builder()
            .label(
                "Off by default. When on, the text you type in the assistant is sent to Anthropic, whose Claude \
                 model works out which action you mean, so you can say things your own way. Only that text is \
                 sent. Every change still asks you first, and the assistant still cannot run commands. Anthropic \
                 bills your API account for each request. Without internet, the assistant answers on this device.",
            )
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    top.append(&text);
    let switch = gtk::Switch::builder()
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    top.append(&switch);
    card.append(&top);

    let key_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let entry = gtk::PasswordEntry::builder()
        .placeholder_text("Anthropic API key (sk-ant-…)")
        .show_peek_icon(true)
        .hexpand(true)
        .build();
    let save = gtk::Button::builder().label("Save key").sensitive(false).build();
    let forget = gtk::Button::builder().label("Remove key").sensitive(false).build();
    key_row.append(&entry);
    key_row.append(&save);
    key_row.append(&forget);
    card.append(&key_row);
    card.append(
        &gtk::Label::builder()
            .label(format!(
                "Create a key at <a href=\"{KEYS_URL}\">console.anthropic.com</a>. It is kept in your keyring \
                 (KWallet), never in a settings file."
            ))
            .use_markup(true)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let status = crate::widgets::status_label();
    status.set_selectable(true);
    card.append(&status);

    let view = Rc::new(View {
        switch: switch.clone(),
        forget: forget.clone(),
        status: status.clone(),
        updating: Cell::new(false),
    });
    let show = {
        let view = view.clone();
        move |r: Result<BrainStatus, String>| match r {
            Ok(s) => {
                view.apply(&s);
                view.status.set_label(&describe(&s));
            }
            Err(e) => {
                view.status.set_label(&e);
                // Show the real state again (e.g. the switch flips back).
                let view = view.clone();
                bg::run(
                    || call(|p| p.get_brain_status()),
                    move |r| {
                        if let Ok(s) = r {
                            view.apply(&s);
                        }
                    },
                );
            }
        }
    };

    {
        let save = save.clone();
        entry.connect_changed(move |e| save.set_sensitive(!e.text().trim().is_empty()));
    }
    let submit = {
        let (entry, status, show) = (entry.clone(), status.clone(), show.clone());
        move || {
            let key = entry.text().trim().to_string();
            if key.is_empty() {
                return;
            }
            status.set_label("Checking the key with Anthropic…");
            let (entry, show) = (entry.clone(), show.clone());
            bg::run(
                move || call(|p| p.save_api_key(&key)),
                move |r| {
                    if r.is_ok() {
                        entry.set_text("");
                    }
                    show(r);
                },
            );
        }
    };
    {
        let submit = submit.clone();
        entry.connect_activate(move |_| submit());
    }
    save.connect_clicked(move |_| submit());
    {
        let show = show.clone();
        let status = status.clone();
        forget.connect_clicked(move |b| {
            let show = show.clone();
            let status = status.clone();
            crate::widgets::confirm(
                b,
                "Remove the API key?",
                "The key is deleted from your keyring and the AI brain is turned off.",
                "Remove",
                move || {
                    status.set_label("Removing the key…");
                    let show = show.clone();
                    bg::run(|| call(|p| p.forget_api_key()), show);
                },
            );
        });
    }
    {
        let show = show.clone();
        let status = status.clone();
        switch.connect_active_notify(move |sw| {
            if view.updating.get() {
                return;
            }
            let on = sw.is_active();
            status.set_label(if on {
                "Turning the AI brain on…"
            } else {
                "Turning the AI brain off…"
            });
            let show = show.clone();
            bg::run(move || call(|p| p.set_brain_enabled(on)), show);
        });
    }
    bg::run(|| call(|p| p.get_brain_status()), show);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let mut s = BrainStatus {
            schema: 1,
            enabled: false,
            key_saved: Some(false),
            model: "claude-opus-5-5".into(),
            problem: None,
        };
        assert_eq!(
            describe(&s),
            "No API key saved yet. The AI brain is off; requests are understood on this device."
        );
        s.key_saved = Some(true);
        s.enabled = true;
        s.problem = Some("can't reach Anthropic, maybe there is no internet connection".into());
        assert_eq!(
            describe(&s),
            "An API key is saved in your keyring. Requests are understood by Claude (claude-opus-5-5).\n\
             Last problem: can't reach Anthropic, maybe there is no internet connection"
        );
    }
}
