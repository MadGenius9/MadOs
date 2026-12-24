//! Ask bar: a small window for the assistant, opened from anywhere with
//! Meta+Space (ADR-008).
//!
//! The shortcut is a KDE global shortcut declared by the bar's kglobalaccel
//! desktop file (`X-KDE-Shortcuts`, staged by scripts/stage-system.py); the
//! bar itself only talks to `org.mados.Assistant1` over the session bus, like
//! the Assistant page of Settings. It runs no commands: every state change is
//! a request to the assistant, which asks for confirmation first.
//!
//! One instance per session (GApplication `org.mados.Ask`): pressing the
//! shortcut while the bar is focused closes it, otherwise it is brought to
//! the front. The bar closes on Escape and when it loses focus (unless a
//! request is still running), and cancels a confirmation it leaves pending.

use gtk::prelude::*;
use gtk::{gdk, glib};
use mados_api::{AssistantProxyBlocking, AssistantReply, ReplyAction, ReplyStatus};
use mados_core::{names, Product};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

/// Examples shown under an empty bar; all handled by the rule-based provider.
const SUGGESTIONS: &[&str] = &[
    "Free up space",
    "Find the files I changed today",
    "Do not disturb for 1 hour",
    "What's wrong with my computer?",
];
/// mados-ai refuses longer requests.
const MAX_CHARS: i32 = 2000;

/// How a reply is presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Done: the answer.
    Answer,
    /// Needs the user's confirmation before anything changes.
    Confirm,
    /// Not understood, not available yet, or cancelled.
    Note,
    /// Refused, failed, or the assistant is unreachable.
    Problem,
}

impl Tone {
    fn css_class(self) -> &'static str {
        match self {
            Tone::Answer => "answer",
            Tone::Confirm => "confirm",
            Tone::Note => "note",
            Tone::Problem => "problem",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub tone: Tone,
    pub message: String,
    /// The request to confirm or cancel, for [`Tone::Confirm`].
    pub request_id: Option<String>,
    /// Offered follow-ups (health check fixes), shown as buttons.
    pub actions: Vec<ReplyAction>,
}

/// Maps an assistant reply (or a failure to reach the assistant) to what the bar shows.
pub fn shown(reply: Result<AssistantReply, String>) -> Shown {
    let mut actions = Vec::new();
    let (tone, message, request_id) = match reply {
        Err(e) => (Tone::Problem, format!("The assistant is not available: {e}"), None),
        Ok(r) => match r.status {
            ReplyStatus::Done => {
                actions = r.actions;
                (Tone::Answer, r.message, None)
            }
            ReplyStatus::NeedsConfirmation => match r.request_id {
                Some(id) => (Tone::Confirm, r.message, Some(id)),
                // Never offer a Confirm button that cannot confirm anything.
                None => (Tone::Problem, format!("{} (cannot be confirmed here)", r.message), None),
            },
            ReplyStatus::Unsupported | ReplyStatus::NotUnderstood | ReplyStatus::Cancelled => {
                (Tone::Note, r.message, None)
            }
            ReplyStatus::Denied | ReplyStatus::Error => (Tone::Problem, r.message, None),
        },
    };
    Shown {
        tone,
        message,
        request_id,
        actions,
    }
}

/// One-line privacy note from the assistant's own properties (never assumed).
pub fn privacy_note(props: Result<(String, bool), String>) -> String {
    match props {
        Ok((provider, true)) => format!("Answered on this device ({provider}). Changes always ask first."),
        Ok((provider, false)) => format!("Uses an online service ({provider}). Changes always ask first."),
        Err(_) => "The assistant is not running.".into(),
    }
}

/// Short sentence for a D-Bus failure.
fn describe(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => {
            "it is not installed or not running.".into()
        }
        zbus::Error::InputOutput(_) => "the session bus is not available.".into(),
        other => other.to_string(),
    }
}

/// One session-bus connection for the bar's lifetime, so the assistant sees
/// the same caller for Ask and Confirm (confirmations are bound to it).
fn session_bus() -> zbus::Result<zbus::blocking::Connection> {
    static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();
    if let Some(c) = CONN.get() {
        return Ok(c.clone());
    }
    let c = zbus::blocking::Connection::session()?;
    Ok(CONN.get_or_init(|| c).clone())
}

fn assistant_call(
    f: impl FnOnce(&AssistantProxyBlocking<'static>) -> zbus::Result<String>,
) -> Result<AssistantReply, String> {
    let run = || -> zbus::Result<AssistantReply> {
        let proxy = AssistantProxyBlocking::new(&session_bus()?)?;
        let json = f(&proxy)?;
        serde_json::from_str(&json).map_err(|e| zbus::Error::Failure(e.to_string()))
    };
    run().map_err(|e| describe(&e))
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

fn css(product: &Product) -> String {
    let (accent, accent2) = (&product.branding.accent, &product.branding.accent_secondary);
    let t = &product.theme;
    let (surface, text, dim, glow, font) = (&t.surface, &t.text, &t.text_dim, &t.glow, &t.ui_font);
    format!(
        "window.ask-window {{ background: transparent; }}
         .ask-card {{ background: alpha({surface}, 0.96); color: {text}; border-radius: 18px;
                      border: 1px solid alpha({accent}, 0.7); padding: 18px 20px; font-family: \"{font}\";
                      box-shadow: 0 12px 40px alpha(black, 0.45), 0 0 24px alpha({glow}, 0.22); }}
         .ask-card entry {{ font-size: 1.45em; min-height: 46px; background: alpha(white, 0.06);
                            color: {text}; border-radius: 12px; border: 1px solid alpha(white, 0.08);
                            padding: 0 12px; box-shadow: none; caret-color: {accent2}; }}
         .ask-card entry selection {{ background: alpha({accent}, 0.55); color: white; }}
         .ask-card entry:focus-within {{ border-color: {accent}; outline-color: alpha({accent}, 0.6); }}
         .ask-mark {{ color: {accent2}; font-size: 1.6em; font-weight: 800; }}
         .reply {{ border-radius: 12px; padding: 12px 14px; background: alpha(white, 0.05);
                   border-left: 4px solid alpha(white, 0.3); }}
         .reply.answer {{ border-left-color: {accent2}; }}
         .reply.confirm {{ border-left-color: {accent}; }}
         .reply.note {{ border-left-color: alpha(white, 0.45); }}
         .reply.problem {{ border-left-color: #ff6b6b; }}
         .chip {{ border-radius: 999px; padding: 4px 12px; background: alpha(white, 0.07);
                  color: {text}; border: none; box-shadow: none; }}
         .chip:hover {{ background: alpha({accent}, 0.35); }}
         button.confirm-btn {{ background: {accent}; color: white; border-radius: 10px; border: none; }}
         button.action-btn {{ border-radius: 10px; background: alpha({accent}, 0.28); color: {text};
                              border: 1px solid alpha({accent}, 0.6); }}
         button.action-btn:hover {{ background: alpha({accent}, 0.5); }}
         button.cancel-btn {{ border-radius: 10px; background: alpha(white, 0.08); color: {text}; border: none; }}
         .hint {{ color: {dim}; font-size: 0.85em; }}"
    )
}

struct Ui {
    entry: gtk::Entry,
    spinner: gtk::Spinner,
    /// Suggestions or the reply, at a fixed height so the bar never resizes.
    area: gtk::Stack,
    reply: gtk::Label,
    confirm_row: gtk::Box,
    /// Buttons for the actions offered with the last answer.
    actions_row: gtk::Box,
    hint: gtk::Label,
    /// Request waiting for Confirm / Cancel.
    pending: RefCell<Option<String>>,
    /// Requests offered as action buttons, not chosen yet.
    offered: RefCell<Vec<String>>,
    /// A request is running: keep the bar open even without focus (a polkit
    /// prompt may have taken it).
    busy: Cell<bool>,
}

impl Ui {
    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.spinner.set_spinning(busy);
        self.spinner.set_visible(busy);
        self.entry.set_sensitive(!busy);
        self.confirm_row.set_sensitive(!busy);
    }

    fn show(self: &Rc<Self>, s: Shown) {
        self.set_busy(false);
        self.area.set_visible_child_name("reply");
        for t in [Tone::Answer, Tone::Confirm, Tone::Note, Tone::Problem] {
            self.reply.remove_css_class(t.css_class());
        }
        self.reply.add_css_class(s.tone.css_class());
        self.reply.set_label(&s.message);
        self.confirm_row.set_visible(s.request_id.is_some());
        *self.pending.borrow_mut() = s.request_id;
        self.show_actions(s.actions);
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }

    fn show_actions(self: &Rc<Self>, actions: Vec<ReplyAction>) {
        while let Some(c) = self.actions_row.first_child() {
            self.actions_row.remove(&c);
        }
        *self.offered.borrow_mut() = actions.iter().map(|a| a.request_id.clone()).collect();
        for a in actions {
            // File and app names can be long; the window must keep its width.
            let label = gtk::Label::builder()
                .label(&a.label)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .max_width_chars(26)
                .tooltip_text(&a.label)
                .build();
            let b = gtk::Button::builder().child(&label).css_classes(["action-btn"]).build();
            let ui = self.clone();
            b.connect_clicked(move |_| ui.choose(&a));
            self.actions_row.append(&b);
        }
        let any = self.actions_row.first_child().is_some();
        self.actions_row.set_visible(any);
        self.hint.set_visible(!any);
    }

    /// An offered action was clicked: ask its question first, or run it when
    /// it changes nothing. The other offers are withdrawn.
    fn choose(self: &Rc<Self>, a: &ReplyAction) {
        let others: Vec<String> = self
            .offered
            .take()
            .into_iter()
            .filter(|id| *id != a.request_id)
            .collect();
        cancel_requests(&others);
        match &a.question {
            Some(q) => self.show(Shown {
                tone: Tone::Confirm,
                message: q.clone(),
                request_id: Some(a.request_id.clone()),
                actions: Vec::new(),
            }),
            None => {
                *self.pending.borrow_mut() = Some(a.request_id.clone());
                self.confirm();
            }
        }
    }

    fn ask(self: &Rc<Self>, text: String) {
        if text.trim().is_empty() || self.busy.get() {
            return;
        }
        self.cancel_pending();
        self.set_busy(true);
        let ui = self.clone();
        bg(move || assistant_call(|p| p.ask(&text)), move |r| ui.show(shown(r)));
    }

    fn confirm(self: &Rc<Self>) {
        let Some(id) = self.pending.borrow_mut().take() else {
            return;
        };
        self.set_busy(true);
        let ui = self.clone();
        bg(move || assistant_call(|p| p.confirm(&id)), move |r| ui.show(shown(r)));
    }

    /// Cancels a pending confirmation and offered actions (quick local
    /// calls; also used on close).
    fn cancel_pending(&self) {
        let mut ids = self.offered.take();
        ids.extend(self.pending.borrow_mut().take());
        cancel_requests(&ids);
        self.confirm_row.set_visible(false);
    }
}

fn cancel_requests(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    if let Ok(p) = session_bus().and_then(|c| AssistantProxyBlocking::new(&c)) {
        for id in ids {
            let _ = p.cancel(id);
        }
    }
}

fn build(app: &gtk::Application) {
    let product = Product::load();
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css(&product));
    if let Some(d) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    // The theme is dark (ADR-012): dark variants of the underlying GTK theme.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(true);
    }

    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["ask-card"])
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    top.append(&gtk::Label::builder().label("✦").css_classes(["ask-mark"]).build());
    let entry = gtk::Entry::builder()
        .placeholder_text(format!("Ask {} anything…", product.product.name))
        .max_length(MAX_CHARS)
        .hexpand(true)
        .build();
    top.append(&entry);
    let spinner = gtk::Spinner::builder().visible(false).build();
    top.append(&spinner);
    card.append(&top);

    let suggestions = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .valign(gtk::Align::Start)
        .build();
    for s in SUGGESTIONS {
        suggestions.append(&gtk::Button::builder().label(*s).css_classes(["chip"]).build());
    }
    let reply = gtk::Label::builder()
        .xalign(0.0)
        .yalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .css_classes(["reply"])
        .build();
    let area = gtk::Stack::builder().height_request(120).build();
    area.add_named(&suggestions, Some("suggestions"));
    area.add_named(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&reply)
            .build(),
        Some("reply"),
    );
    card.append(&area);

    let confirm_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::End)
        .visible(false)
        .build();
    let cancel = gtk::Button::builder()
        .label("Cancel")
        .css_classes(["cancel-btn"])
        .build();
    let yes = gtk::Button::builder()
        .label("Confirm")
        .css_classes(["confirm-btn"])
        .build();
    confirm_row.append(&cancel);
    confirm_row.append(&yes);
    let actions_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .hexpand(true)
        .visible(false)
        .build();

    let hint = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["hint"])
        .label("Enter to ask · Esc to close")
        .build();
    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bottom.set_height_request(38);
    bottom.append(&hint);
    bottom.append(&actions_row);
    bottom.append(&confirm_row);
    card.append(&bottom);

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(format!("Ask {}", product.product.name))
        .decorated(false)
        .resizable(false)
        .default_width(720)
        .css_classes(["ask-window"])
        .child(&card)
        .build();

    let ui = Rc::new(Ui {
        entry: entry.clone(),
        spinner,
        area,
        reply,
        confirm_row,
        actions_row,
        hint: hint.clone(),
        pending: RefCell::default(),
        offered: RefCell::default(),
        busy: Cell::new(false),
    });

    {
        let ui = ui.clone();
        entry.connect_activate(move |e| ui.ask(e.text().to_string()));
    }
    let mut child = suggestions.first_child();
    while let Some(w) = child {
        child = w.next_sibling();
        if let Ok(b) = w.downcast::<gtk::Button>() {
            let ui = ui.clone();
            b.connect_clicked(move |b| {
                let text = b.label().map(|l| l.to_string()).unwrap_or_default();
                ui.entry.set_text(&text);
                ui.ask(text);
            });
        }
    }
    {
        let ui = ui.clone();
        yes.connect_clicked(move |_| ui.confirm());
    }
    {
        let ui = ui.clone();
        cancel.connect_clicked(move |_| {
            ui.cancel_pending();
            ui.show(Shown {
                tone: Tone::Note,
                message: "Cancelled. Nothing was changed.".into(),
                request_id: None,
                actions: Vec::new(),
            });
        });
    }

    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let w = window.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                w.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    window.add_controller(keys);

    // Close when focus moves elsewhere, like a launcher; not while a request
    // runs (its polkit prompt takes the focus) and not before the bar was
    // ever focused.
    let was_active = Rc::new(Cell::new(false));
    {
        let ui = ui.clone();
        window.connect_is_active_notify(move |w| {
            if w.is_active() {
                was_active.set(true);
            } else if was_active.get() && !ui.busy.get() {
                w.close();
            }
        });
    }
    {
        let ui = ui.clone();
        window.connect_close_request(move |_| {
            ui.cancel_pending();
            glib::Propagation::Proceed
        });
    }

    bg(
        || {
            (|| -> zbus::Result<(String, bool)> {
                let p = AssistantProxyBlocking::new(&session_bus()?)?;
                Ok((p.provider()?, p.local()?))
            })()
            .map_err(|e| e.to_string())
        },
        move |props| hint.set_label(&format!("Enter to ask · Esc to close · {}", privacy_note(props))),
    );

    window.present();
    entry.grab_focus();
}

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(names::ASK_APP_ID).build();
    // Launching again (the shortcut) toggles a running bar.
    app.connect_activate(|app| match app.active_window() {
        Some(w) if w.is_active() => w.close(),
        Some(w) => w.present(),
        None => build(app),
    });
    app.run_with_args(&std::env::args().take(1).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: ReplyStatus, id: Option<&str>, msg: &str) -> Result<AssistantReply, String> {
        Ok(AssistantReply {
            schema: 1,
            status,
            capability: None,
            request_id: id.map(Into::into),
            message: msg.into(),
            actions: vec![],
        })
    }

    #[test]
    fn replies_map_to_tones() {
        let s = shown(reply(ReplyStatus::Done, None, "87% left"));
        assert_eq!(
            (s.tone, s.message.as_str(), s.request_id),
            (Tone::Answer, "87% left", None)
        );

        let s = shown(reply(ReplyStatus::NeedsConfirmation, Some("7"), "Turn Bluetooth on?"));
        assert_eq!(s.tone, Tone::Confirm);
        assert_eq!(s.request_id.as_deref(), Some("7"));

        for st in [
            ReplyStatus::Unsupported,
            ReplyStatus::NotUnderstood,
            ReplyStatus::Cancelled,
        ] {
            assert_eq!(shown(reply(st, None, "x")).tone, Tone::Note, "{st:?}");
        }
        for st in [ReplyStatus::Denied, ReplyStatus::Error] {
            assert_eq!(shown(reply(st, None, "x")).tone, Tone::Problem, "{st:?}");
        }
    }

    #[test]
    fn answers_carry_their_offered_actions() {
        let action = ReplyAction {
            label: "Turn Wi-Fi on".into(),
            request_id: "9".into(),
            question: Some("Turn Wi-Fi on?".into()),
        };
        let mut r = reply(ReplyStatus::Done, None, "Found 1 problem.").unwrap();
        r.actions = vec![action.clone()];
        assert_eq!(shown(Ok(r.clone())).actions, vec![action]);
        // Only answers offer actions.
        r.status = ReplyStatus::Error;
        assert!(shown(Ok(r)).actions.is_empty());
    }

    #[test]
    fn nothing_to_confirm_without_a_request_id() {
        let s = shown(reply(ReplyStatus::NeedsConfirmation, None, "Reboot?"));
        assert_eq!(s.tone, Tone::Problem);
        assert!(s.request_id.is_none());
    }

    #[test]
    fn unreachable_assistant_is_a_problem() {
        let s = shown(Err("it is not installed or not running.".into()));
        assert_eq!(s.tone, Tone::Problem);
        assert!(s.message.starts_with("The assistant is not available"), "{}", s.message);
        assert!(s.request_id.is_none());
    }

    #[test]
    fn privacy_note_comes_from_the_assistant() {
        assert!(privacy_note(Ok(("rules".into(), true))).contains("on this device (rules)"));
        assert!(privacy_note(Ok(("cloud".into(), false))).contains("online service (cloud)"));
        assert_eq!(privacy_note(Err("x".into())), "The assistant is not running.");
    }
}
