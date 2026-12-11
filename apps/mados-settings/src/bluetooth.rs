//! Bluetooth page: adapter power, paired devices (connect, disconnect,
//! forget) and nearby devices (search, pair).
//!
//! Like Wi-Fi with NetworkManager, the page talks to BlueZ directly through
//! `mados_api::bluetooth`; BlueZ's D-Bus policy decides what the user may do.
//! For pairings started here the page serves its own BlueZ agent, so PIN
//! codes and passkeys are asked in this window. Pairings started elsewhere
//! keep going to the desktop's default agent.

use crate::{bg, widgets};
use gtk::glib;
use gtk::prelude::*;
use mados_api::bluetooth::{self, BluetoothStatus, BtDevice, PairingAnswer, PairingPrompt, PairingRequest};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How long a search runs, and how often the list is refreshed meanwhile.
const SEARCH_SECONDS: u32 = 30;
const SEARCH_REFRESH_SECONDS: u32 = 2;

fn status() -> zbus::Result<BluetoothStatus> {
    let conn = bg::system_bus()?;
    zbus::block_on(bluetooth::status(conn.inner()))
}

/// What became of a request to pair.
enum PairResult {
    /// Paired and connected.
    Connected,
    /// Paired, but connecting failed (some devices, e.g. phones, offer
    /// nothing to connect to).
    PairedOnly(String),
    Failed(zbus::Error),
}

/// Pairs (asking through `agent_tx`), then connects. Runs on a worker thread.
fn pair_and_connect(adapter: &str, device: &str, agent_tx: async_channel::Sender<PairingPrompt>) -> PairResult {
    let conn = match bg::system_bus() {
        Ok(c) => c,
        Err(e) => return PairResult::Failed(e),
    };
    let conn = conn.inner();
    let agent = bluetooth::Agent::new(move |prompt| {
        let _ = agent_tx.try_send(prompt);
    });
    if let Err(e) = zbus::block_on(bluetooth::register_agent(conn, agent)) {
        return PairResult::Failed(e);
    }
    // A running search slows pairing down on many adapters.
    let _ = zbus::block_on(bluetooth::stop_discovery(conn, adapter));
    match zbus::block_on(bluetooth::pair(conn, device)) {
        Ok(()) => {}
        Err(e) if bluez_error(&e) == Some("AlreadyExists") => {}
        Err(e) => return PairResult::Failed(e),
    }
    match zbus::block_on(bluetooth::connect(conn, device)) {
        Ok(()) => PairResult::Connected,
        Err(e) => PairResult::PairedOnly(bg::describe(&e)),
    }
}

/// The `org.bluez.Error.*` suffix of a BlueZ error, if it is one.
fn bluez_error(e: &zbus::Error) -> Option<&str> {
    match e {
        zbus::Error::MethodError(name, _, _) => name.as_str().strip_prefix("org.bluez.Error."),
        _ => None,
    }
}

/// A sentence for a failed pairing.
fn pairing_failure(e: &zbus::Error) -> String {
    match bluez_error(e) {
        Some("AuthenticationCanceled" | "AuthenticationRejected") => "Pairing was canceled.".into(),
        Some("AuthenticationFailed") => "Pairing failed. Check the code and try again.".into(),
        Some("AuthenticationTimeout" | "ConnectionAttemptFailed" | "Failed") => {
            "The device did not answer. Make sure it is switched on, close by and in pairing mode.".into()
        }
        Some("InProgress") => "The device is already pairing.".into(),
        Some("NotReady") => "Bluetooth is off.".into(),
        _ => bg::describe(e),
    }
}

fn device_icon(d: &BtDevice) -> String {
    match d.icon.as_deref() {
        Some(i) if !i.is_empty() => format!("{i}-symbolic"),
        _ => "bluetooth-active-symbolic".into(),
    }
}

fn signal(rssi: Option<i16>) -> Option<&'static str> {
    Some(match rssi? {
        -60.. => "Strong signal",
        -75.. => "Good signal",
        _ => "Weak signal",
    })
}

struct Page {
    switch: gtk::Switch,
    note: gtk::Label,
    status: gtk::Label,
    cancel: gtk::Button,
    paired_card: gtk::Box,
    paired_list: gtk::ListBox,
    nearby_card: gtk::Box,
    nearby_note: gtk::Label,
    nearby_list: gtk::ListBox,
    search: gtk::Button,
    /// Set while the switch follows BlueZ, so that is not taken as a request.
    syncing: Cell<bool>,
    /// A change is running; device buttons are off meanwhile.
    busy: Cell<bool>,
    adapter: RefCell<Option<bluetooth::Adapter>>,
    /// Seconds left of a search this page started; 0 when none runs.
    search_left: Cell<u32>,
    /// The device being paired (path, name).
    pairing: RefCell<Option<(String, String)>>,
    /// The open pairing dialog and the prompt it answers.
    dialog: RefCell<Option<gtk::Window>>,
    prompt: Rc<RefCell<Option<PairingPrompt>>>,
    agent_tx: async_channel::Sender<PairingPrompt>,
}

fn list() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

fn card() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["card"])
        .visible(false)
        .build()
}

fn heading(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["heading"])
        .build()
}

pub fn page() -> gtk::Widget {
    let (root, content) = widgets::page("Bluetooth", None);

    let power = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .css_classes(["card"])
        .build();
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&heading("Bluetooth"));
    let note = widgets::status_label();
    text.append(&note);
    power.append(&text);
    let switch = gtk::Switch::builder()
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    power.append(&switch);
    content.append(&power);

    let status_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .visible(false)
        .build();
    let status = widgets::status_label();
    status.set_hexpand(true);
    status_row.append(&status);
    {
        let row = status_row.clone();
        status.connect_label_notify(move |l| row.set_visible(!l.label().is_empty()));
    }
    let cancel = gtk::Button::builder()
        .label("Cancel")
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    status_row.append(&cancel);
    // Under the switch, so progress and Cancel stay in view above long lists.
    content.append(&status_row);

    let paired_card = card();
    paired_card.append(&heading("My devices"));
    let paired_list = list();
    paired_card.append(&paired_list);
    content.append(&paired_card);

    let nearby_card = card();
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    header.append(&heading("Nearby devices"));
    let search = gtk::Button::with_label("Search");
    header.append(&search);
    nearby_card.append(&header);
    let nearby_note = widgets::status_label();
    nearby_card.append(&nearby_note);
    let nearby_list = list();
    nearby_card.append(&nearby_list);
    content.append(&nearby_card);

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

    let (agent_tx, agent_rx) = async_channel::unbounded();
    let page = Rc::new(Page {
        switch,
        note,
        status,
        cancel,
        paired_card,
        paired_list,
        nearby_card,
        nearby_note,
        nearby_list,
        search,
        syncing: Cell::new(false),
        busy: Cell::new(false),
        adapter: RefCell::new(None),
        search_left: Cell::new(0),
        pairing: RefCell::new(None),
        dialog: RefCell::new(None),
        prompt: Rc::new(RefCell::new(None)),
        agent_tx,
    });

    {
        let weak = Rc::downgrade(&page);
        glib::spawn_future_local(async move {
            while let Ok(prompt) = agent_rx.recv().await {
                match weak.upgrade() {
                    Some(page) => page.on_prompt(prompt),
                    None => break,
                }
            }
        });
    }
    {
        let weak = Rc::downgrade(&page);
        page.switch.connect_state_set(move |_, want| match weak.upgrade() {
            Some(page) if !page.syncing.get() => {
                page.set_powered(want);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
    {
        let weak = Rc::downgrade(&page);
        page.search.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                if page.search_left.get() > 0 {
                    page.stop_search();
                } else {
                    page.start_search();
                }
            }
        });
    }
    {
        let weak = Rc::downgrade(&page);
        page.cancel.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.cancel_pairing();
            }
        });
    }
    {
        let weak = Rc::downgrade(&page);
        refresh.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.load();
            }
        });
    }
    page.load();
    // The page lives as long as its widgets.
    let keep = RefCell::new(Some(page));
    root.connect_destroy(move |_| drop(keep.take()));
    root.upcast()
}

impl Page {
    fn load(self: &Rc<Self>) {
        let page = self.clone();
        bg::run(status, move |r| page.show(r));
    }

    fn show(self: &Rc<Self>, r: zbus::Result<BluetoothStatus>) {
        let s = match r {
            Ok(s) => s,
            Err(e) => {
                self.adapter.replace(None);
                self.switch.set_sensitive(false);
                self.note.set_label("Bluetooth service unavailable.");
                self.status.set_label(&format!("BlueZ: {}", bg::describe(&e)));
                self.paired_card.set_visible(false);
                self.nearby_card.set_visible(false);
                return;
            }
        };
        let Some(a) = s.adapter.clone() else {
            self.adapter.replace(None);
            self.switch.set_sensitive(false);
            self.note.set_label("No Bluetooth adapter detected.");
            self.paired_card.set_visible(false);
            self.nearby_card.set_visible(false);
            return;
        };
        self.syncing.set(true);
        self.switch.set_active(a.powered);
        self.switch.set_state(a.powered);
        self.syncing.set(false);
        self.switch.set_sensitive(!self.busy.get());
        let name = if a.name.is_empty() { "This computer" } else { &a.name };
        self.note.set_label(&if a.powered {
            format!("On. This computer’s Bluetooth name is “{name}”.")
        } else {
            "Off. Turn it on to use or pair devices.".to_string()
        });
        self.adapter.replace(Some(a.clone()));
        if !a.powered {
            self.search_left.set(0);
        }

        self.paired_list.remove_all();
        self.paired_card.set_visible(a.powered);
        if s.devices.is_empty() {
            self.paired_list.append(&placeholder("No paired devices."));
        }
        for d in &s.devices {
            self.paired_list.append(&self.paired_row(d));
        }

        self.nearby_list.remove_all();
        self.nearby_card.set_visible(a.powered);
        self.nearby_list.set_visible(!s.nearby.is_empty());
        for d in &s.nearby {
            self.nearby_list.append(&self.nearby_row(d));
        }
        let searching = self.search_left.get() > 0;
        self.search.set_label(if searching { "Stop" } else { "Search" });
        let hint = match (searching, s.nearby.is_empty()) {
            (true, _) => "Searching… Put the device in pairing mode.",
            (false, true) => "Put the device in pairing mode, then press Search.",
            (false, false) => "",
        };
        self.nearby_note.set_label(hint);
        self.nearby_note.set_visible(!hint.is_empty());
        self.set_busy(self.busy.get());
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.paired_list.set_sensitive(!busy);
        self.nearby_list.set_sensitive(!busy);
        self.search.set_sensitive(!busy);
        self.switch.set_sensitive(!busy && self.adapter.borrow().is_some());
    }

    fn adapter_path(&self) -> Option<String> {
        self.adapter.borrow().as_ref().map(|a| a.path.clone())
    }

    fn set_powered(self: &Rc<Self>, want: bool) {
        self.switch.set_sensitive(false);
        self.status.set_label(if want {
            "Turning Bluetooth on…"
        } else {
            "Turning Bluetooth off…"
        });
        let page = self.clone();
        bg::run(
            move || -> zbus::Result<bool> {
                let conn = bg::system_bus()?;
                zbus::block_on(bluetooth::set_powered(conn.inner(), want))
            },
            move |r| {
                match r {
                    Ok(_) => page.status.set_label(""),
                    Err(e) => page
                        .status
                        .set_label(&format!("Could not change Bluetooth: {}", bg::describe(&e))),
                }
                // Show BlueZ's actual state either way.
                page.load();
            },
        );
    }

    // ------------------------------------------------------------ search

    fn start_search(self: &Rc<Self>) {
        let Some(adapter) = self.adapter_path() else { return };
        self.search.set_sensitive(false);
        let page = self.clone();
        bg::run(
            move || -> zbus::Result<()> {
                let conn = bg::system_bus()?;
                zbus::block_on(bluetooth::start_discovery(conn.inner(), &adapter))
            },
            move |r| {
                page.search.set_sensitive(!page.busy.get());
                if let Err(e) = r {
                    page.nearby_note
                        .set_label(&format!("Could not search: {}", bg::describe(&e)));
                    page.nearby_note.set_visible(true);
                    return;
                }
                page.search_left.set(SEARCH_SECONDS);
                page.load();
                let weak = Rc::downgrade(&page);
                glib::timeout_add_seconds_local(SEARCH_REFRESH_SECONDS, move || {
                    let Some(page) = weak.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    let left = page.search_left.get().saturating_sub(SEARCH_REFRESH_SECONDS);
                    if page.search_left.get() == 0 {
                        // Stopped meanwhile (Stop, pairing, Bluetooth off).
                        return glib::ControlFlow::Break;
                    }
                    if left == 0 {
                        page.stop_search();
                        return glib::ControlFlow::Break;
                    }
                    page.search_left.set(left);
                    if !page.busy.get() {
                        page.load();
                    }
                    glib::ControlFlow::Continue
                });
            },
        );
    }

    fn stop_search(self: &Rc<Self>) {
        self.search_left.set(0);
        let Some(adapter) = self.adapter_path() else { return };
        let page = self.clone();
        bg::run(
            move || -> zbus::Result<()> {
                let conn = bg::system_bus()?;
                zbus::block_on(bluetooth::stop_discovery(conn.inner(), &adapter))
            },
            move |_| page.load(),
        );
    }

    // ------------------------------------------------------------ rows

    fn row(d: &BtDevice, detail: &str) -> gtk::Box {
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        row.append(&gtk::Image::from_icon_name(&device_icon(d)));
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        text.append(&gtk::Label::builder().label(&d.name).xalign(0.0).build());
        text.append(
            &gtk::Label::builder()
                .label(detail)
                .xalign(0.0)
                .css_classes(["dim-label"])
                .build(),
        );
        row.append(&text);
        row
    }

    fn paired_row(self: &Rc<Self>, d: &BtDevice) -> gtk::Box {
        let state = if d.connected { "Connected" } else { "Not connected" };
        let row = Self::row(d, &format!("{state} · {}", d.address));
        let toggle = gtk::Button::builder()
            .label(if d.connected { "Disconnect" } else { "Connect" })
            .valign(gtk::Align::Center)
            .build();
        {
            let (page, d) = (self.clone(), d.clone());
            toggle.connect_clicked(move |_| page.toggle_connection(d.clone()));
        }
        row.append(&toggle);
        let forget = gtk::Button::builder()
            .label("Forget")
            .valign(gtk::Align::Center)
            .build();
        {
            let (page, d) = (self.clone(), d.clone());
            forget.connect_clicked(move |b| {
                let (page, d2) = (page.clone(), d.clone());
                widgets::confirm(
                    b,
                    &format!("Forget “{}”?", d.name),
                    "It is disconnected and must be paired again before it can be used.",
                    "Forget",
                    move || page.forget(d2.clone()),
                );
            });
        }
        row.append(&forget);
        row
    }

    fn nearby_row(self: &Rc<Self>, d: &BtDevice) -> gtk::Box {
        let mut detail = vec![d.address.clone()];
        if let Some(s) = signal(d.rssi) {
            detail.insert(0, s.to_string());
        }
        let row = Self::row(d, &detail.join(" · "));
        let pair = gtk::Button::builder().label("Pair").valign(gtk::Align::Center).build();
        let (page, d) = (self.clone(), d.clone());
        pair.connect_clicked(move |_| page.pair(d.clone()));
        row.append(&pair);
        row
    }

    // ------------------------------------------------------------ actions

    /// Runs a device change on a worker thread and shows its outcome.
    fn change(
        self: &Rc<Self>,
        doing: String,
        work: impl FnOnce() -> zbus::Result<()> + Send + 'static,
        done: String,
        failed: String,
    ) {
        self.set_busy(true);
        self.status.set_label(&doing);
        let page = self.clone();
        bg::run(work, move |r| {
            page.set_busy(false);
            match r {
                Ok(()) => page.status.set_label(&done),
                Err(e) => page.status.set_label(&format!("{failed}: {}", bg::describe(&e))),
            }
            page.load();
        });
    }

    fn toggle_connection(self: &Rc<Self>, d: BtDevice) {
        let path = d.path.clone();
        if d.connected {
            self.change(
                format!("Disconnecting “{}”…", d.name),
                move || zbus::block_on(bluetooth::disconnect(bg::system_bus()?.inner(), &path)),
                format!("Disconnected “{}”.", d.name),
                format!("Could not disconnect “{}”", d.name),
            );
        } else {
            self.change(
                format!("Connecting to “{}”…", d.name),
                move || zbus::block_on(bluetooth::connect(bg::system_bus()?.inner(), &path)),
                format!("Connected to “{}”.", d.name),
                format!("Could not connect to “{}”", d.name),
            );
        }
    }

    fn forget(self: &Rc<Self>, d: BtDevice) {
        let Some(adapter) = self.adapter_path() else { return };
        let path = d.path.clone();
        self.change(
            format!("Forgetting “{}”…", d.name),
            move || zbus::block_on(bluetooth::forget(bg::system_bus()?.inner(), &adapter, &path)),
            format!("Forgot “{}”.", d.name),
            format!("Could not forget “{}”", d.name),
        );
    }

    fn pair(self: &Rc<Self>, d: BtDevice) {
        let Some(adapter) = self.adapter_path() else { return };
        self.search_left.set(0);
        self.set_busy(true);
        self.pairing.replace(Some((d.path.clone(), d.name.clone())));
        self.status.set_label(&format!("Pairing with “{}”…", d.name));
        self.cancel.set_visible(true);
        let page = self.clone();
        let tx = self.agent_tx.clone();
        let path = d.path.clone();
        bg::run(
            move || pair_and_connect(&adapter, &path, tx),
            move |r| {
                page.pairing.replace(None);
                page.close_dialog();
                page.cancel.set_visible(false);
                page.set_busy(false);
                page.status.set_label(&match r {
                    PairResult::Connected => format!("Paired and connected “{}”.", d.name),
                    PairResult::PairedOnly(why) => format!("Paired with “{}”. It did not connect: {why}", d.name),
                    PairResult::Failed(e)
                        if matches!(
                            bluez_error(&e),
                            Some("AuthenticationCanceled" | "AuthenticationRejected")
                        ) =>
                    {
                        format!("Pairing with “{}” was canceled.", d.name)
                    }
                    PairResult::Failed(e) => format!("Could not pair with “{}”. {}", d.name, pairing_failure(&e)),
                });
                page.load();
            },
        );
    }

    fn cancel_pairing(self: &Rc<Self>) {
        let Some((path, _)) = self.pairing.borrow().clone() else {
            return;
        };
        // An open question is answered "no"; BlueZ then ends the pairing.
        drop(self.prompt.borrow_mut().take());
        self.close_dialog();
        bg::run(
            move || -> zbus::Result<()> { zbus::block_on(bluetooth::cancel_pairing(bg::system_bus()?.inner(), &path)) },
            |_| {},
        );
    }

    // ------------------------------------------------------------ agent

    fn on_prompt(self: &Rc<Self>, prompt: PairingPrompt) {
        let current = self.pairing.borrow().clone();
        if prompt.request == PairingRequest::Cancel {
            drop(self.prompt.borrow_mut().take());
            self.close_dialog();
            return;
        }
        // Only the pairing the user started here is answered; anything else
        // is refused (dropping the prompt answers "canceled").
        let Some((_, name)) = current.filter(|(p, _)| *p == prompt.device) else {
            return;
        };
        match prompt.request.clone() {
            // The user pressed Pair for this device; nothing more to check.
            PairingRequest::Authorize => prompt.answer(PairingAnswer::Accept),
            PairingRequest::Confirm(key) => self.ask(
                prompt,
                "Confirm the code",
                &format!("Check that “{name}” shows this code:"),
                Some(&bluetooth::format_passkey(key)),
                None,
            ),
            PairingRequest::PinCode => self.ask(
                prompt,
                "Enter the PIN code",
                &format!(
                    "Enter the PIN code for “{name}”. If the device shows none, see its manual; it is often 0000."
                ),
                None,
                Some(false),
            ),
            PairingRequest::Passkey => self.ask(
                prompt,
                "Enter the passkey",
                &format!("Enter the 6-digit passkey that “{name}” shows."),
                None,
                Some(true),
            ),
            PairingRequest::DisplayPinCode(pin) => self.show_code(&name, &pin, None),
            PairingRequest::DisplayPasskey { passkey, entered } => {
                self.show_code(&name, &bluetooth::format_passkey(passkey), Some(entered))
            }
            PairingRequest::Cancel => {}
        }
    }

    fn close_dialog(&self) {
        // Not borrowed while closing: the window's close handler looks too.
        let window = self.dialog.borrow_mut().take();
        if let Some(w) = window {
            w.close();
        }
    }

    fn dialog(self: &Rc<Self>, title: &str) -> (gtk::Window, gtk::Box) {
        self.close_dialog();
        let window = gtk::Window::builder()
            .title(title)
            .modal(true)
            .resizable(false)
            .default_width(380)
            .build();
        if let Some(parent) = self.status.root().and_downcast::<gtk::Window>() {
            window.set_transient_for(Some(&parent));
        }
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.add_css_class("page");
        window.set_child(Some(&body));
        self.dialog.replace(Some(window.clone()));
        (window, body)
    }

    fn big_code(code: &str) -> gtk::Label {
        gtk::Label::builder().label(code).css_classes(["title-1"]).build()
    }

    fn dialog_buttons(body: &gtk::Box, action: Option<&str>) -> (gtk::Button, Option<gtk::Button>) {
        let buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::End)
            .build();
        let cancel = gtk::Button::with_label("Cancel");
        buttons.append(&cancel);
        let ok = action.map(|label| {
            let b = gtk::Button::builder()
                .label(label)
                .css_classes(["suggested-action"])
                .build();
            buttons.append(&b);
            b
        });
        body.append(&buttons);
        (cancel, ok)
    }

    /// Asks a question that BlueZ waits for. `entry`: None for a code to
    /// confirm, Some(numeric) for a PIN code (false) or passkey (true).
    fn ask(self: &Rc<Self>, prompt: PairingPrompt, title: &str, text: &str, code: Option<&str>, entry: Option<bool>) {
        let (window, body) = self.dialog(title);
        self.prompt.replace(Some(prompt));
        body.append(
            &gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .wrap(true)
                .max_width_chars(44)
                .build(),
        );
        if let Some(code) = code {
            body.append(&Self::big_code(code));
        }
        let field = entry.map(|numeric| {
            let e = gtk::Entry::builder()
                .activates_default(true)
                .max_length(if numeric { 6 } else { 16 })
                .input_purpose(if numeric {
                    gtk::InputPurpose::Digits
                } else {
                    gtk::InputPurpose::FreeForm
                })
                .build();
            body.append(&e);
            (e, numeric)
        });
        let problem = widgets::status_label();
        body.append(&problem);
        let (cancel, ok) = Self::dialog_buttons(&body, Some(if code.is_some() { "Confirm" } else { "Pair" }));
        let ok = ok.expect("action button");
        window.set_default_widget(Some(&ok));
        {
            let page = self.clone();
            cancel.connect_clicked(move |_| page.cancel_pairing());
        }
        {
            // Closing the window answers "no", like Cancel.
            let prompt = self.prompt.clone();
            window.connect_close_request(move |_| {
                drop(prompt.borrow_mut().take());
                glib::Propagation::Proceed
            });
        }
        {
            let (page, field) = (self.clone(), field.clone());
            ok.connect_clicked(move |_| {
                let answer = match &field {
                    None => Ok(PairingAnswer::Accept),
                    Some((e, true)) => bluetooth::parse_passkey(&e.text()).map(PairingAnswer::Passkey),
                    Some((e, false)) => bluetooth::parse_pin_code(&e.text()).map(PairingAnswer::PinCode),
                };
                match answer {
                    Ok(a) => {
                        let prompt = page.prompt.borrow_mut().take();
                        if let Some(p) = prompt {
                            p.answer(a);
                        }
                        page.close_dialog();
                    }
                    Err(m) => problem.set_label(m),
                }
            });
        }
        window.present();
        match field {
            Some((e, _)) => e.grab_focus(),
            None => ok.grab_focus(),
        };
    }

    /// Shows a code to type on the device. BlueZ repeats a passkey as keys
    /// are pressed (`entered`); the open dialog is updated then.
    fn show_code(self: &Rc<Self>, name: &str, code: &str, entered: Option<u16>) {
        let progress = entered.map(|n| format!("{n} of {} digits typed", code.chars().count()));
        if let (Some(p), Some(w)) = (&progress, self.dialog.borrow().as_ref()) {
            if let Some(label) = find_named(w.upcast_ref(), "progress").and_downcast::<gtk::Label>() {
                label.set_label(p);
                return;
            }
        }
        let (window, body) = self.dialog("Type the code");
        body.append(
            &gtk::Label::builder()
                .label(format!("Type this code on “{name}”, then press Enter on it:"))
                .xalign(0.0)
                .wrap(true)
                .max_width_chars(44)
                .build(),
        );
        body.append(&Self::big_code(code));
        let progress_label = widgets::status_label();
        progress_label.set_widget_name("progress");
        progress_label.set_halign(gtk::Align::Center);
        progress_label.set_label(progress.as_deref().unwrap_or(""));
        body.append(&progress_label);
        let (cancel, _) = Self::dialog_buttons(&body, None);
        {
            let page = self.clone();
            cancel.connect_clicked(move |_| page.cancel_pairing());
        }
        {
            let weak = Rc::downgrade(self);
            window.connect_close_request(move |w| {
                if let Some(page) = weak.upgrade() {
                    // Closed by the user, not by the pairing ending.
                    if page.dialog.borrow().as_ref() == Some(w) {
                        page.dialog.replace(None);
                        page.cancel_pairing();
                    }
                }
                glib::Propagation::Proceed
            });
        }
        window.present();
    }
}

fn placeholder(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .css_classes(["dim-label"])
        .build()
}

fn find_named(w: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if w.widget_name() == name {
        return Some(w.clone());
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(found) = find_named(&c, name) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bluez(name: &str) -> zbus::Error {
        zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(format!("org.bluez.Error.{name}")).unwrap(),
            Some("x".into()),
            zbus::message::Message::method_call("/", "X")
                .unwrap()
                .build(&())
                .unwrap(),
        )
    }

    #[test]
    fn pairing_failures_read_well() {
        assert_eq!(
            pairing_failure(&bluez("AuthenticationCanceled")),
            "Pairing was canceled."
        );
        assert!(pairing_failure(&bluez("AuthenticationFailed")).contains("Check the code"));
        assert!(pairing_failure(&bluez("AuthenticationTimeout")).contains("pairing mode"));
        assert_eq!(bluez_error(&bluez("AlreadyExists")), Some("AlreadyExists"));
        assert_eq!(bluez_error(&zbus::Error::Failure("x".into())), None);
    }

    #[test]
    fn signal_and_icons() {
        assert_eq!(signal(Some(-48)), Some("Strong signal"));
        assert_eq!(signal(Some(-70)), Some("Good signal"));
        assert_eq!(signal(Some(-90)), Some("Weak signal"));
        assert_eq!(signal(None), None);
        let mut d = BtDevice {
            icon: Some("input-mouse".into()),
            ..Default::default()
        };
        assert_eq!(device_icon(&d), "input-mouse-symbolic");
        d.icon = None;
        assert_eq!(device_icon(&d), "bluetooth-active-symbolic");
    }
}
