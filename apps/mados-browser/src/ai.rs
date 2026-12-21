//! "Ask about this page" (ADR-014): a side panel that sends the page's text
//! and the user's question to the assistant (`org.mados.Assistant1.
//! AskAboutPage`), which answers with the opt-in AI brain.
//!
//! Nothing is sent until the user asks, the panel says where the text goes,
//! private windows never send anything, and answers are shown as plain text
//! (never as markup or a web page). The browser has no API key of its own:
//! the assistant holds it, in the user's keyring.

use crate::window::Window;
use gtk::glib;
use gtk::prelude::*;
use mados_api::{AssistantProxyBlocking, BrainStatus, PageAnswer, PageAnswerStatus};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

/// One-tap questions.
const QUICK: &[(&str, &str)] = &[
    ("Summarize", "Summarize this page in a few short bullet points."),
    ("Key facts", "What are the key facts and numbers on this page?"),
    ("Explain simply", "Explain what this page says in simple words."),
    (
        "Can I trust it?",
        "Does this page look trustworthy? Point out anything suspicious, such as scams, pressure tactics or requests for personal data.",
    ),
];

pub struct AiPanel {
    pub root: gtk::Box,
    note: gtk::Label,
    settings_button: gtk::Button,
    entry: gtk::Entry,
    chips: gtk::FlowBox,
    answers: gtk::Box,
    scroller: gtk::ScrolledWindow,
    spinner: gtk::Spinner,
    busy: Cell<bool>,
    win: Weak<Window>,
}

/// What the panel shows about the AI brain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Ready,
    Off(String),
    Private,
}

pub fn availability(private: bool, status: Result<BrainStatus, String>) -> Availability {
    if private {
        return Availability::Private;
    }
    match status {
        Ok(s) if s.enabled => Availability::Ready,
        Ok(_) => Availability::Off("Turn on the AI brain in Settings → Assistant to ask questions about pages.".into()),
        Err(e) => Availability::Off(format!("The assistant is not available: {e}")),
    }
}

/// How an answer is shown: (text, css class).
pub fn shown(answer: Result<PageAnswer, String>) -> (String, &'static str) {
    match answer {
        Ok(a) if a.status == PageAnswerStatus::Answered => (a.answer, ""),
        Ok(a) if a.status == PageAnswerStatus::BrainOff => (a.message, "note"),
        Ok(a) => (a.message, "problem"),
        Err(e) => (format!("The assistant is not available: {e}"), "problem"),
    }
}

fn session_bus() -> zbus::Result<zbus::blocking::Connection> {
    static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();
    if let Some(c) = CONN.get() {
        return Ok(c.clone());
    }
    let c = zbus::blocking::Connection::session()?;
    Ok(CONN.get_or_init(|| c).clone())
}

fn describe(e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => {
            "it is not installed or not running".into()
        }
        zbus::Error::MethodError(_, Some(m), _) => m,
        zbus::Error::FDO(e) => e.to_string(),
        other => other.to_string(),
    }
}

fn brain_status() -> Result<BrainStatus, String> {
    let p = AssistantProxyBlocking::new(&session_bus().map_err(describe)?).map_err(describe)?;
    let json = p.get_brain_status().map_err(describe)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

fn ask_page(question: &str, url: &str, title: &str, text: &str) -> Result<PageAnswer, String> {
    let p = AssistantProxyBlocking::new(&session_bus().map_err(describe)?).map_err(describe)?;
    let json = p.ask_about_page(question, url, title, text).map_err(describe)?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Opens Settings → Assistant (D-Bus activation; no program is started here).
fn open_assistant_settings() {
    std::thread::spawn(|| {
        let Ok(conn) = session_bus() else { return };
        let platform: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
        let _ = conn.call_method(
            Some("org.mados.Settings"),
            "/org/mados/Settings",
            Some("org.freedesktop.Application"),
            "ActivateAction",
            &("show-page", vec![zbus::zvariant::Value::from("assistant")], platform),
        );
    });
}

/// Runs `work` on a worker thread and `done` with its result on the UI thread.
fn bg<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    glib::spawn_future_local(async move {
        if let Ok(v) = rx.recv().await {
            done(v);
        }
    });
}

impl AiPanel {
    pub fn new(win: &Rc<Window>) -> Rc<Self> {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .width_request(360)
            .css_classes(["ai-panel"])
            .build();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        head.append(
            &gtk::Label::builder()
                .use_markup(true)
                .label("Ask about this page")
                .xalign(0.0)
                .hexpand(true)
                .css_classes(["ai-title"])
                .build(),
        );
        let spinner = gtk::Spinner::builder().visible(false).build();
        head.append(&spinner);
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close (Ctrl+J)")
            .css_classes(["flat"])
            .action_name("win.ask-page")
            .build();
        head.append(&close);
        root.append(&head);
        let note = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["ai-note"])
            .build();
        root.append(&note);
        let settings_button = gtk::Button::builder()
            .label("Open Settings → Assistant")
            .css_classes(["accent"])
            .halign(gtk::Align::Start)
            .visible(false)
            .build();
        settings_button.connect_clicked(|_| open_assistant_settings());
        root.append(&settings_button);
        let chips = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(2)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        root.append(&chips);
        let answers = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&answers)
            .build();
        root.append(&scroller);
        let entry = gtk::Entry::builder()
            .placeholder_text("Ask a question about this page")
            .max_length(mados_api::PAGE_QUESTION_MAX as i32)
            .build();
        root.append(&entry);

        let panel = Rc::new(Self {
            root,
            note,
            settings_button,
            entry,
            chips,
            answers,
            scroller,
            spinner,
            busy: Cell::new(false),
            win: Rc::downgrade(win),
        });
        for (label, question) in QUICK {
            let b = gtk::Button::builder().label(*label).css_classes(["chip"]).build();
            let p = Rc::downgrade(&panel);
            let q = question.to_string();
            b.connect_clicked(move |_| {
                if let Some(p) = p.upgrade() {
                    p.ask(&q, label_for(&q));
                }
            });
            panel.chips.insert(&b, -1);
        }
        let p = Rc::downgrade(&panel);
        panel.entry.connect_activate(move |e| {
            if let Some(p) = p.upgrade() {
                let q = e.text().to_string();
                if !q.trim().is_empty() {
                    e.set_text("");
                    p.ask(&q, &q);
                }
            }
        });
        panel
    }

    /// The panel was opened: show where questions go, focus the question box.
    pub fn opened(self: &Rc<Self>) {
        self.refresh();
        self.entry.grab_focus();
    }

    pub fn tab_switched(&self) {
        // Answers belong to the page they were asked about.
        while let Some(c) = self.answers.first_child() {
            self.answers.remove(&c);
        }
    }

    fn refresh(self: &Rc<Self>) {
        let private = self.win.upgrade().is_some_and(|w| w.shared.private);
        if private {
            self.show_availability(Availability::Private);
            return;
        }
        let p = Rc::downgrade(self);
        bg(brain_status, move |s| {
            if let Some(p) = p.upgrade() {
                p.show_availability(availability(false, s));
            }
        });
    }

    fn show_availability(&self, a: Availability) {
        let (text, ready, settings) = match a {
            Availability::Ready => (
                "When you ask, this page's text and your question go to Claude (Anthropic) through the assistant. Answers can be wrong.".to_string(),
                true,
                false,
            ),
            Availability::Off(why) => (why, false, true),
            Availability::Private => (
                "Not available in private windows: nothing from this window is sent anywhere.".to_string(),
                false,
                false,
            ),
        };
        self.note.set_label(&text);
        self.settings_button.set_visible(settings);
        self.chips.set_sensitive(ready && !self.busy.get());
        self.entry.set_sensitive(ready && !self.busy.get());
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.spinner.set_visible(busy);
        self.spinner.set_spinning(busy);
        self.chips.set_sensitive(!busy);
        self.entry.set_sensitive(!busy);
    }

    fn add(&self, text: &str, class: &str) {
        let label = gtk::Label::builder()
            .label(text)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .selectable(true)
            .build();
        if class == "ai-question" {
            label.add_css_class("ai-question");
        } else {
            label.add_css_class("ai-answer");
            if !class.is_empty() {
                label.add_css_class(class);
            }
        }
        self.answers.append(&label);
        let adj = self.scroller.vadjustment();
        glib::idle_add_local_once(move || adj.set_value(adj.upper()));
    }

    fn ask(self: &Rc<Self>, question: &str, shown_question: &str) {
        if self.busy.get() {
            return;
        }
        let Some(win) = self.win.upgrade() else { return };
        if win.shared.private {
            self.show_availability(Availability::Private);
            return;
        }
        let Some(tab) = win.current_tab() else { return };
        let url = tab.uri();
        if tab.is_start() || !mados_core::web::is_web_url(&url) {
            self.add("Open a web page first, then ask about it.", "note");
            return;
        }
        self.add(shown_question, "ai-question");
        self.set_busy(true);
        let title = tab.page_title();
        let question = question.to_string();
        let p = Rc::downgrade(self);
        tab.page_text(move |text| {
            let Some(p) = p.upgrade() else { return };
            let text = match text {
                Ok(t) if !t.trim().is_empty() => t,
                Ok(_) => {
                    p.set_busy(false);
                    p.add("This page has no text to read.", "note");
                    return;
                }
                Err(e) => {
                    p.set_busy(false);
                    p.add(&format!("Could not read the page: {e}"), "problem");
                    return;
                }
            };
            let text: String = text.chars().take(mados_api::PAGE_TEXT_MAX).collect();
            let pp = Rc::downgrade(&p);
            bg(
                move || ask_page(&question, &url, &title, &text),
                move |r| {
                    if let Some(p) = pp.upgrade() {
                        p.set_busy(false);
                        let (text, class) = shown(r);
                        p.add(&text, class);
                        p.refresh();
                    }
                },
            );
        });
    }
}

/// The chip label shown as the question for a one-tap question.
fn label_for(question: &str) -> &str {
    QUICK
        .iter()
        .find(|(_, q)| *q == question)
        .map(|(l, _)| *l)
        .unwrap_or(question)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(enabled: bool) -> BrainStatus {
        BrainStatus {
            schema: 1,
            enabled,
            key_saved: Some(enabled),
            model: "m".into(),
            problem: None,
        }
    }

    #[test]
    fn availability_follows_the_brain_and_private_windows() {
        assert_eq!(availability(false, Ok(status(true))), Availability::Ready);
        assert!(matches!(availability(false, Ok(status(false))), Availability::Off(m) if m.contains("Settings")));
        assert_eq!(availability(true, Ok(status(true))), Availability::Private);
        assert!(matches!(availability(false, Err("x".into())), Availability::Off(m) if m.contains("not available")));
    }

    #[test]
    fn answers_are_shown_by_status() {
        let a = |status, answer: &str, message: &str| {
            Ok(PageAnswer {
                schema: 1,
                status,
                answer: answer.into(),
                message: message.into(),
            })
        };
        assert_eq!(
            shown(a(PageAnswerStatus::Answered, "It says hi.", "")),
            ("It says hi.".into(), "")
        );
        assert_eq!(
            shown(a(PageAnswerStatus::BrainOff, "", "Turn it on")),
            ("Turn it on".into(), "note")
        );
        assert_eq!(
            shown(a(PageAnswerStatus::Error, "", "Failed")),
            ("Failed".into(), "problem")
        );
        assert_eq!(shown(Err("down".into())).1, "problem");
        assert_eq!(label_for(QUICK[0].1), "Summarize");
        assert_eq!(label_for("other"), "other");
    }
}
