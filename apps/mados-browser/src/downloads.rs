//! Downloads: saved to the Downloads folder under a name that never
//! replaces an existing file, listed in the window's Downloads menu.

use crate::filenames;
use gtk::prelude::*;
use gtk::{gio, glib};
use mados_core::{log_info, log_warn};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
    Cancelled,
}

pub struct Item {
    pub download: webkit6::Download,
    pub name: RefCell<String>,
    pub path: RefCell<Option<PathBuf>>,
    pub state: Cell<State>,
}

#[derive(Default)]
pub struct Downloads {
    items: RefCell<Vec<Rc<Item>>>,
    /// Called on every change (windows refresh their Downloads menu).
    listeners: RefCell<Vec<Box<dyn Fn()>>>,
}

/// The user's Downloads folder (XDG), created when missing.
pub fn downloads_dir() -> PathBuf {
    let dir =
        glib::user_special_dir(glib::UserDirectory::Downloads).unwrap_or_else(|| glib::home_dir().join("Downloads"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// "3.4 MB".
pub fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b < 1024.0 {
        format!("{bytes} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", b / (1024.0 * 1024.0 * 1024.0))
    }
}

impl Downloads {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    pub fn items(&self) -> Vec<Rc<Item>> {
        self.items.borrow().clone()
    }

    pub fn running(&self) -> usize {
        self.items
            .borrow()
            .iter()
            .filter(|i| i.state.get() == State::Running)
            .count()
    }

    pub fn on_change(&self, f: impl Fn() + 'static) {
        self.listeners.borrow_mut().push(Box::new(f));
    }

    fn changed(&self) {
        for f in self.listeners.borrow().iter() {
            f();
        }
    }

    /// Removes finished, failed and cancelled downloads from the list.
    pub fn clear_finished(&self) {
        self.items.borrow_mut().retain(|i| i.state.get() == State::Running);
        self.changed();
    }

    pub fn attach(self: &Rc<Self>, session: &webkit6::NetworkSession) {
        let me = Rc::downgrade(self);
        session.connect_download_started(move |_, download| {
            if let Some(me) = me.upgrade() {
                me.track(download);
            }
        });
    }

    fn track(self: &Rc<Self>, download: &webkit6::Download) {
        download.set_allow_overwrite(false);
        let item = Rc::new(Item {
            download: download.clone(),
            name: RefCell::new("download".into()),
            path: RefCell::new(None),
            state: Cell::new(State::Running),
        });
        let it = item.clone();
        download.connect_decide_destination(move |d, suggested| {
            let dest = filenames::unique_destination(&downloads_dir(), suggested, |p| p.exists());
            *it.name.borrow_mut() = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            d.set_destination(&dest.to_string_lossy());
            *it.path.borrow_mut() = Some(dest);
            true
        });
        let me = Rc::downgrade(self);
        let it = item.clone();
        download.connect_finished(move |_| {
            if it.state.get() == State::Running {
                it.state.set(State::Done);
                log_info!("download finished");
            }
            if let Some(me) = me.upgrade() {
                me.changed();
            }
        });
        let me = Rc::downgrade(self);
        let it = item.clone();
        download.connect_failed(move |_, e| {
            let cancelled = e.matches(webkit6::DownloadError::CancelledByUser);
            it.state.set(if cancelled { State::Cancelled } else { State::Failed });
            if !cancelled {
                log_warn!("download failed: {e}");
            }
            if let Some(me) = me.upgrade() {
                me.changed();
            }
        });
        let me = Rc::downgrade(self);
        let last = Cell::new(0.0f64);
        download.connect_received_data(move |d, _| {
            // Refresh at most every 2 %.
            let p = d.estimated_progress();
            if p - last.get() >= 0.02 {
                last.set(p);
                if let Some(me) = me.upgrade() {
                    me.changed();
                }
            }
        });
        self.items.borrow_mut().insert(0, item);
        self.changed();
    }
}

/// One row of the Downloads menu.
pub fn row(item: &Rc<Item>, parent: &gtk::Window) -> gtk::Box {
    let d = &item.download;
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .css_classes(["download-row"])
        .build();
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let name = gtk::Label::builder()
        .label(item.name.borrow().as_str())
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .max_width_chars(32)
        .build();
    top.append(&name);
    let received = d.received_data_length();
    let total = d.response().map(|r| r.content_length()).unwrap_or(0);
    let status = match item.state.get() {
        State::Running if total > 0 => format!("{} of {}", human_size(received), human_size(total)),
        State::Running => human_size(received),
        State::Done => format!("Done · {}", human_size(received)),
        State::Failed => "Failed".into(),
        State::Cancelled => "Cancelled".into(),
    };
    let status = gtk::Label::builder()
        .label(status)
        .xalign(0.0)
        .css_classes(["dim-label", "caption"])
        .build();
    match item.state.get() {
        State::Running => {
            let cancel = gtk::Button::builder()
                .icon_name("process-stop-symbolic")
                .tooltip_text("Cancel download")
                .css_classes(["flat"])
                .build();
            let dl = d.clone();
            cancel.connect_clicked(move |_| dl.cancel());
            top.append(&cancel);
        }
        State::Done => {
            if let Some(path) = item.path.borrow().clone() {
                let open = gtk::Button::builder()
                    .icon_name("document-open-symbolic")
                    .tooltip_text("Open")
                    .css_classes(["flat"])
                    .build();
                let (p, w) = (path.clone(), parent.clone());
                open.connect_clicked(move |_| {
                    gtk::FileLauncher::new(Some(&gio::File::for_path(&p))).launch(
                        Some(&w),
                        None::<&gio::Cancellable>,
                        |_| {},
                    );
                });
                let folder = gtk::Button::builder()
                    .icon_name("folder-open-symbolic")
                    .tooltip_text("Show in folder")
                    .css_classes(["flat"])
                    .build();
                let w = parent.clone();
                folder.connect_clicked(move |_| {
                    gtk::FileLauncher::new(Some(&gio::File::for_path(&path))).open_containing_folder(
                        Some(&w),
                        None::<&gio::Cancellable>,
                        |_| {},
                    );
                });
                top.append(&open);
                top.append(&folder);
            }
        }
        State::Failed | State::Cancelled => {}
    }
    row.append(&top);
    if item.state.get() == State::Running {
        let bar = gtk::ProgressBar::builder().fraction(d.estimated_progress()).build();
        row.append(&bar);
    }
    row.append(&status);
    row
}

#[cfg(test)]
mod tests {
    use super::human_size;

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2 KB");
        assert_eq!(human_size(3 * 1024 * 1024 + 400_000), "3.4 MB");
        assert_eq!(human_size(5 * 1024 * 1024 * 1024), "5.00 GB");
    }
}
