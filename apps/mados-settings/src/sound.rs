//! Sound page: choose the output and input device, and set each device's
//! volume and mute. Everything goes through `mados-audio` as the user, against
//! the user's own sound server (PipeWire); nothing here needs privileges.
//!
//! The page follows the server: a watcher thread reports device and volume
//! changes made anywhere (a headset plugged in, volume keys), and the page
//! updates its rows in place, or rebuilds them when devices come or go.

use crate::bg;
use crate::widgets;
use gtk::glib;
use gtk::prelude::*;
use mados_audio::{AudioError, AudioStatus, Device, DeviceKind};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Wait after the last slider movement before changing the volume.
const VOLUME_DEBOUNCE: Duration = Duration::from_millis(150);
/// Server events come in bursts; read the state once they settle.
const CHANGE_SETTLE: Duration = Duration::from_millis(200);
/// A slider the user moved this recently is not moved by server echoes.
const USER_HOLD: Duration = Duration::from_millis(1500);
/// Wait before connecting the watcher again after the server went away.
const WATCH_RETRY: Duration = Duration::from_secs(3);

pub fn page() -> gtk::Widget {
    let (root, content) = widgets::page(
        "Sound",
        Some("Choose where sound plays and which microphone records, and set each device's volume."),
    );
    let page = SoundPage::new(&content);
    page.load();
    page.watch();
    root.upcast()
}

struct Section {
    kind: DeviceKind,
    list: gtk::Box,
}

/// The widgets of one device row, for updating in place.
struct Row {
    kind: DeviceKind,
    name: String,
    scale: gtk::Scale,
    percent: gtk::Label,
    mute: gtk::Switch,
    /// When the user last moved this row's slider.
    touched: Rc<Cell<Option<Instant>>>,
}

/// What the rows were built from: devices, their order and the defaults.
/// When it is unchanged, a refresh only updates volume and mute.
type Shape = Vec<(DeviceKind, String, String, bool)>;

fn shape(st: &AudioStatus) -> Shape {
    [DeviceKind::Output, DeviceKind::Input]
        .into_iter()
        .flat_map(|k| {
            st.devices(k)
                .iter()
                .map(move |d| (k, d.name.clone(), d.description.clone(), d.is_default))
        })
        .collect()
}

struct SoundPage {
    output: Section,
    input: Section,
    status: gtk::Label,
    rows: RefCell<Vec<Row>>,
    shape: RefCell<Option<Shape>>,
    /// Set while the page writes values into its own widgets, so their
    /// handlers do not send them back to the server.
    syncing: Cell<bool>,
    /// A load is running; a request in the meantime runs once it ends.
    loading: Cell<bool>,
    reload: Cell<bool>,
}

impl SoundPage {
    fn new(content: &gtk::Box) -> Rc<Self> {
        let section = |kind: DeviceKind, title: &str| {
            content.append(
                &gtk::Label::builder()
                    .label(title)
                    .xalign(0.0)
                    .css_classes(["heading"])
                    .build(),
            );
            let list = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .css_classes(["card"])
                .build();
            content.append(&list);
            Section { kind, list }
        };
        let output = section(DeviceKind::Output, "Output");
        let input = section(DeviceKind::Input, "Input");
        let status = widgets::status_label();
        content.append(&status);
        content.append(
            &gtk::Label::builder()
                .label("Device profiles and the volume of each app are in KDE System Settings.")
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
                .arg("kcm_pulseaudio")
                .spawn();
        });
        buttons.append(&kde);
        content.append(&buttons);

        let page = Rc::new(Self {
            output,
            input,
            status,
            rows: RefCell::default(),
            shape: RefCell::default(),
            syncing: Cell::new(false),
            loading: Cell::new(false),
            reload: Cell::new(false),
        });
        {
            let page = page.clone();
            refresh.connect_clicked(move |_| page.load());
        }
        page
    }

    /// Follows the sound server from a worker thread for the app's lifetime.
    fn watch(self: &Rc<Self>) {
        let (tx, rx) = async_channel::unbounded::<()>();
        std::thread::spawn(move || loop {
            let t = tx.clone();
            let _ = mados_audio::watch(move || {
                let _ = t.send_blocking(());
            });
            // Disconnected (or no server): show that, then try again.
            if tx.send_blocking(()).is_err() {
                return;
            }
            std::thread::sleep(WATCH_RETRY);
        });
        let page = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while rx.recv().await.is_ok() {
                glib::timeout_future(CHANGE_SETTLE).await;
                while rx.try_recv().is_ok() {}
                match page.upgrade() {
                    Some(p) => p.load(),
                    None => return,
                }
            }
        });
    }

    fn load(self: &Rc<Self>) {
        if self.loading.replace(true) {
            self.reload.set(true);
            return;
        }
        let page = self.clone();
        bg::run(mados_audio::status, move |r| {
            page.loading.set(false);
            if page.reload.replace(false) {
                page.load();
                return;
            }
            match r {
                Ok(st) => {
                    let new = shape(&st);
                    if page.shape.borrow().as_ref() == Some(&new) {
                        page.update(&st);
                    } else {
                        page.rows.borrow_mut().clear();
                        page.show(&page.output, &st);
                        page.show(&page.input, &st);
                        page.shape.replace(Some(new));
                    }
                    page.status.set_label(&format!("Sound server: {}", st.server));
                }
                Err(e) => {
                    page.rows.borrow_mut().clear();
                    page.shape.replace(None);
                    for s in [&page.output, &page.input] {
                        clear(&s.list);
                        s.list.append(&note("Sound is unavailable."));
                    }
                    page.status.set_label(&e.to_string());
                }
            }
        });
    }

    /// Same devices and defaults: write volume and mute into the rows.
    fn update(&self, st: &AudioStatus) {
        self.syncing.set(true);
        for row in self.rows.borrow().iter() {
            let Some(d) = st.find(row.kind, &row.name) else {
                continue;
            };
            let held = row.touched.get().is_some_and(|t| t.elapsed() < USER_HOLD);
            if !held {
                let v = d.volume_percent.min(100);
                row.scale.set_value(f64::from(v));
                row.percent.set_label(&format!("{v}%"));
            }
            if row.mute.is_sensitive() {
                row.mute.set_active(d.muted);
                row.mute.set_state(d.muted);
            }
        }
        self.syncing.set(false);
    }

    fn show(self: &Rc<Self>, section: &Section, st: &AudioStatus) {
        clear(&section.list);
        // A stable order, so a device does not jump when it becomes the default.
        let mut devices = st.devices(section.kind).to_vec();
        devices.sort_by(|a, b| (&a.description, &a.name).cmp(&(&b.description, &b.name)));
        if devices.is_empty() {
            section.list.append(&note(match section.kind {
                DeviceKind::Output => "No output device found.",
                DeviceKind::Input => "No microphone or other input found.",
            }));
            return;
        }
        // Rows share a group, which makes them radio buttons; the group's
        // first member is never shown, so a lone device is a radio button too.
        let group = gtk::CheckButton::new();
        for (i, d) in devices.iter().enumerate() {
            if i > 0 {
                section.list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            section.list.append(&self.row(section, d, &group));
        }
    }

    /// One device: a radio button to make it the default, its volume and mute.
    fn row(self: &Rc<Self>, section: &Section, d: &Device, group: &gtk::CheckButton) -> gtk::Box {
        let kind = section.kind;
        let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let radio = gtk::CheckButton::builder()
            .label(&d.description)
            .active(d.is_default)
            .tooltip_text(match kind {
                DeviceKind::Output => "Play sound here",
                DeviceKind::Input => "Record from this device",
            })
            .build();
        radio.set_group(Some(group));
        row.append(&radio);

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        controls.set_margin_start(28);
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        scale.set_hexpand(true);
        scale.set_value(f64::from(d.volume_percent.min(100)));
        scale.update_property(&[gtk::accessible::Property::Label(&format!(
            "Volume of {}",
            d.description
        ))]);
        controls.append(&scale);
        // Own label rather than the scale's value, which the knob covers at 100.
        let percent = gtk::Label::builder()
            .label(format!("{}%", d.volume_percent.min(100)))
            .width_chars(4)
            .xalign(1.0)
            .css_classes(["dim-label"])
            .build();
        controls.append(&percent);
        controls.append(&gtk::Label::new(Some("Mute")));
        let mute = gtk::Switch::builder()
            .valign(gtk::Align::Center)
            .active(d.muted)
            .build();
        mute.update_property(&[gtk::accessible::Property::Label(&format!("Mute {}", d.description))]);
        controls.append(&mute);
        row.append(&controls);
        let touched: Rc<Cell<Option<Instant>>> = Rc::default();

        // Handlers are connected after the initial values are set.
        {
            let (page, name, list) = (self.clone(), d.name.clone(), section.list.clone());
            radio.connect_toggled(move |r| {
                if !r.is_active() || page.syncing.get() {
                    return;
                }
                list.set_sensitive(false);
                let name = name.clone();
                let (page, list) = (page.clone(), list.clone());
                bg::run(
                    move || mados_audio::set_default_device(kind, &name),
                    move |r| {
                        list.set_sensitive(true);
                        page.report(r, "Could not change the device");
                        page.load();
                    },
                );
            });
        }
        {
            let (page, name, label, touched) = (self.clone(), d.name.clone(), percent.clone(), touched.clone());
            let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
            scale.connect_value_changed(move |sc| {
                if page.syncing.get() {
                    return;
                }
                touched.set(Some(Instant::now()));
                if let Some(id) = pending.borrow_mut().take() {
                    id.remove();
                }
                let percent = sc.value().round().clamp(0.0, 100.0) as u32;
                label.set_label(&format!("{percent}%"));
                let (page, name, pending_inner) = (page.clone(), name.clone(), pending.clone());
                let id = glib::timeout_add_local_once(VOLUME_DEBOUNCE, move || {
                    pending_inner.borrow_mut().take();
                    let page = page.clone();
                    bg::run(
                        move || mados_audio::set_device_volume(kind, &name, percent),
                        move |r| page.report(r, "Could not change the volume"),
                    );
                });
                *pending.borrow_mut() = Some(id);
            });
        }
        {
            let (page, name) = (self.clone(), d.name.clone());
            mute.connect_state_set(move |sw, want| {
                if page.syncing.get() {
                    return glib::Propagation::Proceed;
                }
                sw.set_sensitive(false);
                let (page, sw, name) = (page.clone(), sw.clone(), name.clone());
                bg::run(
                    move || mados_audio::set_device_muted(kind, &name, want),
                    move |r| {
                        sw.set_sensitive(true);
                        let ok = r.is_ok();
                        page.report(r, "Could not change mute");
                        if ok {
                            sw.set_state(want);
                        } else {
                            page.load();
                        }
                    },
                );
                glib::Propagation::Stop
            });
        }
        self.rows.borrow_mut().push(Row {
            kind,
            name: d.name.clone(),
            scale,
            percent,
            mute,
            touched,
        });
        row
    }

    /// Shows a failed change; a device that went away refreshes the list.
    fn report(self: &Rc<Self>, r: Result<(), AudioError>, what: &str) {
        match r {
            Ok(()) => {}
            Err(e @ AudioError::UnknownDevice) => {
                self.status.set_label(&format!("{what}: {e}"));
                self.load();
            }
            Err(e) => self.status.set_label(&format!("{what}: {e}")),
        }
    }
}

fn clear(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn note(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build()
}

fn self_check_error(step: &str, e: &AudioError) -> String {
    let what = match e {
        AudioError::NoServer => "no-server",
        AudioError::Timeout => "timeout",
        AudioError::NoOutput => "no-output",
        AudioError::NoInput => "no-input",
        AudioError::UnknownDevice => "unknown-device",
        AudioError::Refused => "refused",
        AudioError::Other(_) => "error",
    };
    format!("{step}-{what}")
}

/// `--check-sound`, for the dev session check: makes the calls this page makes
/// against the user's sound server. Lists outputs and inputs, chooses the
/// default of each (the current one, so nothing changes for the user), and
/// changes an input's volume and mute, then puts them back. Returns "ok",
/// "no-output", "no-input", "change-not-seen" or `<step>-<error>`.
pub fn self_check() -> String {
    let run = || -> Result<String, String> {
        let st = mados_audio::status().map_err(|e| self_check_error("status", &e))?;
        let Some(output) = st.default_output().cloned() else {
            return Ok("no-output".into());
        };
        let Some(input) = st.default_input().cloned() else {
            return Ok("no-input".into());
        };
        let step = |name: &'static str, r: Result<(), AudioError>| r.map_err(|e| self_check_error(name, &e));
        step(
            "output",
            mados_audio::set_default_device(DeviceKind::Output, &output.name),
        )?;
        step("input", mados_audio::set_default_device(DeviceKind::Input, &input.name))?;
        let before = input.volume_percent.min(100);
        let probe = if before == 50 { 49 } else { 50 };
        step(
            "volume",
            mados_audio::set_device_volume(DeviceKind::Input, &input.name, probe),
        )?;
        step(
            "mute",
            mados_audio::set_device_muted(DeviceKind::Input, &input.name, !input.muted),
        )?;
        let seen = mados_audio::status()
            .map_err(|e| self_check_error("status", &e))?
            .find(DeviceKind::Input, &input.name)
            .map(|d| (d.volume_percent, d.muted));
        step(
            "restore",
            mados_audio::set_device_volume(DeviceKind::Input, &input.name, before),
        )?;
        step(
            "restore",
            mados_audio::set_device_muted(DeviceKind::Input, &input.name, input.muted),
        )?;
        if seen != Some((probe, !input.muted)) {
            return Ok("change-not-seen".into());
        }
        Ok("ok".into())
    };
    run().unwrap_or_else(|e| e)
}
