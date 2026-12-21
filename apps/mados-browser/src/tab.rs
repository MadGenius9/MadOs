//! One browser tab: its toolbar (back, forward, reload, address bar,
//! bookmark star), the page itself (a WebKit view) or the new-tab page, and
//! the find and permission bars.

use crate::shared::{now, Shared};
use crate::window::Window;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use mados_core::web::{self, Target};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use webkit6::prelude::*;

/// Zoom steps (Ctrl+plus / Ctrl+minus).
const ZOOM_STEPS: &[f64] = &[0.3, 0.5, 0.67, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];
const SUGGESTIONS: usize = 6;

pub struct Tab {
    pub page: gtk::Box,
    pub view: webkit6::WebView,
    pub label: gtk::Box,
    title: gtk::Label,
    icon: gtk::Image,
    spinner: gtk::Spinner,
    audio: gtk::Button,
    stack: gtk::Stack,
    start: gtk::ScrolledWindow,
    pub entry: gtk::Entry,
    back: gtk::Button,
    forward: gtk::Button,
    reload: gtk::Button,
    star: gtk::Button,
    progress: gtk::ProgressBar,
    suggest: gtk::Popover,
    suggest_list: gtk::ListBox,
    suggest_urls: RefCell<Vec<String>>,
    find_bar: gtk::Revealer,
    find_entry: gtk::SearchEntry,
    find_count: gtk::Label,
    perm_bar: gtk::Revealer,
    perm_label: gtk::Label,
    perm_pending: RefCell<Option<webkit6::PermissionRequest>>,
    shared: Rc<Shared>,
    win: Weak<Window>,
    /// The user is typing in the address bar: page changes don't replace it.
    editing: Cell<bool>,
    /// The suggestions were opened by typing (not by focusing).
    typed: Cell<bool>,
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build()
}

/// Escapes text for the error pages.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// A simple page in the browser's look for load errors.
pub fn error_page(heading: &str, detail: &str, url: &str) -> String {
    let product = mados_core::Product::load();
    let t = &product.theme;
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><title>{h}</title>
<style>
html,body{{margin:0;height:100%;background:{bg};color:{text};font-family:"{font}",sans-serif}}
main{{max-width:620px;margin:12vh auto;padding:0 24px}}
h1{{font-size:28px;margin:0 0 12px}} p{{color:{dim};line-height:1.5}}
.url{{font-family:"{mono}",monospace;color:{accent2};word-break:break-all}}
.bolt{{width:44px;height:6px;border-radius:3px;background:linear-gradient(90deg,{accent},{glow});margin-bottom:24px}}
</style></head><body><main><div class="bolt"></div><h1>{h}</h1><p>{d}</p><p class="url">{u}</p></main></body></html>"#,
        h = esc(heading),
        d = esc(detail),
        u = esc(url),
        bg = t.surface,
        text = t.text,
        dim = t.text_dim,
        font = t.ui_font,
        mono = t.mono_font,
        accent = product.branding.accent,
        accent2 = product.branding.accent_secondary,
        glow = t.glow,
    )
}

/// What the address bar shows for a page address.
fn shown_address(uri: &str) -> String {
    if uri == "about:blank" {
        String::new()
    } else {
        uri.to_string()
    }
}

impl Tab {
    pub fn new(win: &Rc<Window>, view: webkit6::WebView) -> Rc<Self> {
        let shared = win.shared.clone();
        view.set_vexpand(true);
        view.set_hexpand(true);

        // Toolbar.
        let back = icon_button("go-previous-symbolic", "Back (Alt+Left)");
        let forward = icon_button("go-next-symbolic", "Forward (Alt+Right)");
        let reload = icon_button("view-refresh-symbolic", "Reload (Ctrl+R)");
        back.set_action_name(Some("win.back"));
        forward.set_action_name(Some("win.forward"));
        back.set_sensitive(false);
        forward.set_sensitive(false);
        let entry = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text(format!("Search {} or type an address", web::SEARCH_ENGINE))
            .css_classes(["address"])
            .input_purpose(gtk::InputPurpose::Url)
            .build();
        entry.set_primary_icon_name(Some("system-search-symbolic"));
        let star = icon_button("non-starred-symbolic", "Bookmark this page (Ctrl+D)");
        star.set_action_name(Some("win.bookmark"));
        let toolbar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .css_classes(["toolbar"])
            .build();
        for w in [
            back.upcast_ref::<gtk::Widget>(),
            forward.upcast_ref(),
            reload.upcast_ref(),
        ] {
            toolbar.append(w);
        }
        toolbar.append(&entry);
        toolbar.append(&star);
        let progress = gtk::ProgressBar::builder()
            .css_classes(["page-progress"])
            .visible(false)
            .build();

        // Address suggestions.
        let suggest_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .build();
        let suggest = gtk::Popover::builder()
            .has_arrow(false)
            .autohide(false)
            .can_focus(false)
            .position(gtk::PositionType::Bottom)
            .css_classes(["suggestions"])
            .halign(gtk::Align::Start)
            .child(&suggest_list)
            .build();
        suggest.set_parent(&entry);

        // Find bar.
        let find_entry = gtk::SearchEntry::builder()
            .placeholder_text("Find in page")
            .width_chars(28)
            .build();
        let find_count = gtk::Label::builder().css_classes(["dim-label"]).build();
        let find_prev = icon_button("go-up-symbolic", "Previous match (Shift+Enter)");
        let find_next = icon_button("go-down-symbolic", "Next match (Enter)");
        let find_close = icon_button("window-close-symbolic", "Close (Escape)");
        let find_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .css_classes(["bar"])
            .build();
        for w in [
            find_entry.upcast_ref::<gtk::Widget>(),
            find_prev.upcast_ref(),
            find_next.upcast_ref(),
            find_count.upcast_ref(),
        ] {
            find_box.append(w);
        }
        let spacer = gtk::Box::builder().hexpand(true).build();
        find_box.append(&spacer);
        find_box.append(&find_close);
        let find_bar = gtk::Revealer::builder().child(&find_box).reveal_child(false).build();

        // Permission bar.
        let perm_label = gtk::Label::builder().xalign(0.0).hexpand(true).wrap(true).build();
        let perm_deny = gtk::Button::with_label("Block");
        let perm_allow = gtk::Button::builder().label("Allow").css_classes(["accent"]).build();
        let perm_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .css_classes(["bar", "permission"])
            .build();
        perm_box.append(&perm_label);
        perm_box.append(&perm_deny);
        perm_box.append(&perm_allow);
        let perm_bar = gtk::Revealer::builder().child(&perm_box).reveal_child(false).build();

        // Page or new-tab page.
        let start = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .css_classes(["startpage"])
            .vexpand(true)
            .build();
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .vexpand(true)
            .build();
        stack.add_named(&start, Some("start"));
        stack.add_named(&view, Some("web"));

        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&toolbar);
        page.append(&progress);
        page.append(&find_bar);
        page.append(&perm_bar);
        page.append(&stack);

        // Tab label: icon or spinner, title, audio, close.
        let icon = gtk::Image::from_icon_name("applications-internet-symbolic");
        icon.set_pixel_size(16);
        let spinner = gtk::Spinner::builder().visible(false).build();
        let title = gtk::Label::builder()
            .label("New tab")
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .width_chars(14)
            .max_width_chars(22)
            .xalign(0.0)
            .css_classes(["tab-title"])
            .build();
        let audio = gtk::Button::builder()
            .icon_name("audio-volume-high-symbolic")
            .tooltip_text("Mute tab")
            .css_classes(["flat", "tab-close"])
            .visible(false)
            .build();
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close tab (Ctrl+W)")
            .css_classes(["flat", "tab-close"])
            .build();
        let label = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        label.append(&icon);
        label.append(&spinner);
        label.append(&title);
        label.append(&audio);
        label.append(&close);

        let tab = Rc::new(Self {
            page,
            view,
            label,
            title,
            icon,
            spinner,
            audio,
            stack,
            start,
            entry,
            back,
            forward,
            reload,
            star,
            progress,
            suggest,
            suggest_list,
            suggest_urls: RefCell::new(Vec::new()),
            find_bar,
            find_entry,
            find_count,
            perm_bar,
            perm_label,
            perm_pending: RefCell::new(None),
            shared,
            win: Rc::downgrade(win),
            editing: Cell::new(false),
            typed: Cell::new(false),
        });

        let w = Rc::downgrade(&tab);
        close.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.close();
            }
        });
        // Middle click on a tab closes it.
        let middle = gtk::GestureClick::builder().button(2).build();
        let w = Rc::downgrade(&tab);
        middle.connect_released(move |_, _, _, _| {
            if let Some(t) = w.upgrade() {
                t.close();
            }
        });
        tab.label.add_controller(middle);
        let w = Rc::downgrade(&tab);
        tab.audio.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.view.set_is_muted(!t.view.is_muted());
            }
        });
        let w = Rc::downgrade(&tab);
        tab.reload.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                if t.view.is_loading() {
                    t.view.stop_loading();
                } else {
                    t.view.reload();
                }
            }
        });

        tab.connect_address_bar();
        tab.connect_find_bar(&find_prev, &find_next, &find_close);
        tab.connect_permission_bar(&perm_allow, &perm_deny);
        tab.connect_view();
        tab.show_start();
        tab
    }

    fn window(&self) -> Option<Rc<Window>> {
        self.win.upgrade()
    }

    pub fn close(self: &Rc<Self>) {
        if let Some(w) = self.window() {
            w.close_tab(self);
        }
    }

    /// Called when the tab is removed for good.
    pub fn dispose(&self) {
        self.deny_pending();
        self.suggest.unparent();
        self.view.try_close();
    }

    pub fn uri(&self) -> String {
        self.view.uri().map(|u| u.to_string()).unwrap_or_default()
    }

    pub fn page_title(&self) -> String {
        self.view
            .title()
            .map(|t| t.to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                let u = self.uri();
                if u.is_empty() || u == "about:blank" {
                    "New tab".into()
                } else {
                    web::display_host(&u)
                }
            })
    }

    pub fn is_start(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("start")
    }

    // ------------------------------------------------------------ navigation

    /// Opens what was typed: an address or a search.
    pub fn go(&self, text: &str) {
        if let Some(target) = web::resolve(text) {
            self.load(&target.to_url());
        }
    }

    pub fn load(&self, url: &str) {
        self.suggest.popdown();
        self.editing.set(false);
        self.stack.set_visible_child_name("web");
        self.view.load_uri(url);
        self.view.grab_focus();
    }

    pub fn focus_address(&self) {
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }

    pub fn zoom(&self, step: i32) {
        if step == 0 {
            self.view.set_zoom_level(1.0);
            return;
        }
        let z = self.view.zoom_level();
        let next = if step > 0 {
            ZOOM_STEPS.iter().copied().find(|s| *s > z + 0.001)
        } else {
            ZOOM_STEPS.iter().rev().copied().find(|s| *s < z - 0.001)
        };
        if let Some(n) = next {
            self.view.set_zoom_level(n);
        }
    }

    pub fn show_find(&self) {
        self.find_bar.set_reveal_child(true);
        self.find_entry.grab_focus();
        self.find_entry.select_region(0, -1);
    }

    fn hide_find(&self) {
        self.find_bar.set_reveal_child(false);
        if let Some(fc) = self.view.find_controller() {
            fc.search_finish();
        }
        self.find_count.set_label("");
        self.view.grab_focus();
    }

    /// The new-tab page: search box, bookmarks and most visited sites.
    pub fn show_start(self: &Rc<Self>) {
        let product = mados_core::Product::load();
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .margin_top(72)
            .margin_bottom(32)
            .margin_start(24)
            .margin_end(24)
            .width_request(560)
            .build();
        // Pango markup has no classes: the second word is coloured directly.
        let title = gtk::Label::builder().css_classes(["start-title"]).build();
        title.set_markup(&format!(
            "{} <span foreground=\"{}\">Browser</span>",
            glib::markup_escape_text(&product.product.name),
            glib::markup_escape_text(&product.theme.glow)
        ));
        column.append(&title);
        let search = gtk::Entry::builder()
            .placeholder_text(format!("Search {} or type an address", web::SEARCH_ENGINE))
            .css_classes(["start-search"])
            .hexpand(true)
            .build();
        search.set_primary_icon_name(Some("system-search-symbolic"));
        let w = Rc::downgrade(self);
        search.connect_activate(move |e| {
            if let Some(t) = w.upgrade() {
                t.go(&e.text());
            }
        });
        column.append(&search);

        let tiles = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .min_children_per_line(2)
            .column_spacing(10)
            .row_spacing(10)
            .homogeneous(true)
            .build();
        let (bookmarks, top) = {
            let p = self.shared.profile.borrow();
            let b: Vec<(String, String)> = p
                .bookmarks()
                .iter()
                .rev()
                .take(8)
                .map(|b| (b.url.clone(), b.title.clone()))
                .collect();
            let t: Vec<(String, String)> = p
                .top_sites(now(), 8)
                .into_iter()
                .filter(|s| !s.bookmarked)
                .map(|s| (s.url, s.title))
                .collect();
            (b, t)
        };
        let mut shown = 0;
        for (url, title) in bookmarks.into_iter().chain(top).take(8) {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
            card.append(
                &gtk::Label::builder()
                    .label(web::display_host(&url))
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["tile-host"])
                    .build(),
            );
            card.append(
                &gtk::Label::builder()
                    .label(if title.is_empty() { url.clone() } else { title })
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["tile-title"])
                    .build(),
            );
            let b = gtk::Button::builder()
                .child(&card)
                .css_classes(["tile"])
                .tooltip_text(&url)
                .build();
            let w = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(t) = w.upgrade() {
                    t.load(&url);
                }
            });
            tiles.insert(&b, -1);
            shown += 1;
        }
        if shown > 0 {
            column.append(&tiles);
        }
        let note = if self.shared.private {
            "Private window: history, cookies and site data are forgotten when it closes. Downloads are kept."
                .to_string()
        } else {
            "Ads and trackers blocked · third-party cookies off · ✦ Ask about any page with Ctrl+J".to_string()
        };
        column.append(
            &gtk::Label::builder()
                .label(note)
                .wrap(true)
                .justify(gtk::Justification::Center)
                .css_classes(["start-note"])
                .build(),
        );
        self.start.set_child(Some(&column));
        self.stack.set_visible_child_name("start");
        self.entry.set_text("");
        self.update_security();
        self.update_star();
        self.title.set_label("New tab");
        let s = search.clone();
        glib::idle_add_local_once(move || {
            s.grab_focus();
        });
    }

    // ------------------------------------------------------------ address bar

    fn connect_address_bar(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.entry.connect_activate(move |e| {
            let Some(t) = w.upgrade() else { return };
            let urls = t.suggest_urls.borrow().clone();
            let chosen = t
                .suggest_list
                .selected_row()
                .filter(|_| t.suggest.is_visible())
                .and_then(|r| urls.get(r.index() as usize).cloned());
            match chosen {
                Some(url) => t.load(&url),
                None => t.go(&e.text()),
            }
        });
        let w = Rc::downgrade(self);
        self.entry.connect_changed(move |e| {
            let Some(t) = w.upgrade() else { return };
            if t.editing.get() && t.typed.get() {
                t.update_suggestions(&e.text());
            }
        });
        let w = Rc::downgrade(self);
        self.suggest_list.connect_row_activated(move |_, row| {
            let Some(t) = w.upgrade() else { return };
            let url = t.suggest_urls.borrow().get(row.index() as usize).cloned();
            if let Some(url) = url {
                t.load(&url);
            }
        });
        // Keys: arrows move through the suggestions, Escape gives up.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(t) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Down | gdk::Key::Up if t.suggest.is_visible() => {
                    let n = t.suggest_urls.borrow().len() as i32;
                    let cur = t.suggest_list.selected_row().map_or(-1, |r| r.index());
                    let next = if key == gdk::Key::Down {
                        (cur + 1).min(n - 1)
                    } else {
                        (cur - 1).max(0)
                    };
                    if let Some(r) = t.suggest_list.row_at_index(next) {
                        t.suggest_list.select_row(Some(&r));
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Escape => {
                    t.suggest.popdown();
                    t.typed.set(false);
                    t.entry.set_text(&shown_address(&t.uri()));
                    t.view.grab_focus();
                    glib::Propagation::Stop
                }
                _ => {
                    t.typed.set(true);
                    glib::Propagation::Proceed
                }
            }
        });
        self.entry.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let w = Rc::downgrade(self);
        focus.connect_enter(move |_| {
            if let Some(t) = w.upgrade() {
                t.editing.set(true);
                let e = t.entry.clone();
                glib::idle_add_local_once(move || e.select_region(0, -1));
            }
        });
        let w = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(t) = w.upgrade() {
                t.editing.set(false);
                t.typed.set(false);
                t.suggest.popdown();
                if !t.is_start() {
                    t.entry.set_text(&shown_address(&t.uri()));
                }
            }
        });
        self.entry.add_controller(focus);
    }

    fn update_suggestions(&self, text: &str) {
        while let Some(c) = self.suggest_list.first_child() {
            self.suggest_list.remove(&c);
        }
        let mut urls = Vec::new();
        let Some(target) = web::resolve(text) else {
            self.suggest.popdown();
            self.suggest_urls.borrow_mut().clear();
            return;
        };
        let first = match &target {
            Target::Url(u) => (format!("Go to {}", web::display_host(u)), u.clone()),
            Target::Search(q) => (format!("Search {} for “{q}”", web::SEARCH_ENGINE), target.to_url()),
        };
        let rows: Vec<(String, String, &str)> = std::iter::once((first.0, first.1.clone(), "system-search-symbolic"))
            .chain(
                self.shared
                    .profile
                    .borrow()
                    .suggestions(text, now(), SUGGESTIONS)
                    .into_iter()
                    .filter(|s| s.url != first.1)
                    .map(|s| {
                        let icon = if s.bookmarked {
                            "starred-symbolic"
                        } else {
                            "document-open-recent-symbolic"
                        };
                        (
                            if s.title.is_empty() {
                                web::display_host(&s.url)
                            } else {
                                s.title
                            },
                            s.url,
                            icon,
                        )
                    }),
            )
            .collect();
        for (i, (title, url, icon)) in rows.into_iter().enumerate() {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            b.append(&gtk::Image::from_icon_name(icon));
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
            texts.append(
                &gtk::Label::builder()
                    .label(&title)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .max_width_chars(70)
                    .build(),
            );
            if i > 0 {
                texts.append(
                    &gtk::Label::builder()
                        .label(&url)
                        .xalign(0.0)
                        .ellipsize(gtk::pango::EllipsizeMode::Middle)
                        .max_width_chars(70)
                        .css_classes(["suggest-url"])
                        .build(),
                );
            }
            b.append(&texts);
            self.suggest_list.append(&b);
            urls.push(url);
        }
        *self.suggest_urls.borrow_mut() = urls;
        if let Some(r) = self.suggest_list.row_at_index(0) {
            self.suggest_list.select_row(Some(&r));
        }
        self.suggest.set_size_request(self.entry.width().max(320), -1);
        if self.suggest.is_visible() {
            // Fewer rows than before: shrink to fit.
            self.suggest.present();
        } else {
            self.suggest.popup();
        }
    }

    fn update_security(&self) {
        let uri = self.uri();
        for c in ["secure", "insecure"] {
            self.entry.remove_css_class(c);
        }
        let lower = uri.to_ascii_lowercase();
        let (icon, class, tip): (&[&str], Option<&str>, &str) = if self.is_start() || uri.is_empty() {
            (&["system-search-symbolic"], None, "")
        } else if lower.starts_with("https://") {
            match self.view.tls_info() {
                Some((_, flags)) if flags.is_empty() => (
                    &[
                        "channel-secure-symbolic",
                        "security-high-symbolic",
                        "changes-prevent-symbolic",
                    ],
                    Some("secure"),
                    "Secure connection",
                ),
                _ => (
                    &[
                        "channel-insecure-symbolic",
                        "security-low-symbolic",
                        "dialog-warning-symbolic",
                    ],
                    Some("insecure"),
                    "Connection not verified",
                ),
            }
        } else if lower.starts_with("http://") {
            (
                &[
                    "channel-insecure-symbolic",
                    "security-low-symbolic",
                    "dialog-warning-symbolic",
                ],
                Some("insecure"),
                "Not secure: this page is not encrypted",
            )
        } else {
            (&["text-html-symbolic"], None, "")
        };
        let gicon = gio::ThemedIcon::from_names(icon);
        self.entry.set_primary_icon_gicon(Some(&gicon));
        self.entry
            .set_primary_icon_tooltip_text(Some(tip).filter(|t| !t.is_empty()));
        if let Some(c) = class {
            self.entry.add_css_class(c);
        }
    }

    pub fn update_star(&self) {
        let marked = self.shared.profile.borrow().is_bookmarked(&self.uri());
        self.star.set_icon_name(if marked {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        });
        self.star.set_tooltip_text(Some(if marked {
            "Remove bookmark (Ctrl+D)"
        } else {
            "Bookmark this page (Ctrl+D)"
        }));
        self.star.set_sensitive(!self.is_start());
    }

    pub fn toggle_bookmark(&self) {
        if self.is_start() {
            return;
        }
        self.shared
            .profile
            .borrow_mut()
            .toggle_bookmark(&self.uri(), &self.page_title(), now());
        self.shared.save_soon();
        self.update_star();
    }

    // ------------------------------------------------------------ find bar

    fn connect_find_bar(self: &Rc<Self>, prev: &gtk::Button, next: &gtk::Button, close: &gtk::Button) {
        let opts = (webkit6::FindOptions::CASE_INSENSITIVE | webkit6::FindOptions::WRAP_AROUND).bits();
        let w = Rc::downgrade(self);
        self.find_entry.connect_search_changed(move |e| {
            let Some(t) = w.upgrade() else { return };
            let Some(fc) = t.view.find_controller() else { return };
            let text = e.text();
            if text.is_empty() {
                fc.search_finish();
                t.find_count.set_label("");
            } else {
                fc.count_matches(&text, opts, 1000);
                fc.search(&text, opts, 1000);
            }
        });
        if let Some(fc) = self.view.find_controller() {
            let w = Rc::downgrade(self);
            fc.connect_counted_matches(move |_, n| {
                if let Some(t) = w.upgrade() {
                    t.find_count.set_label(&match n {
                        0 => "No matches".to_string(),
                        1 => "1 match".to_string(),
                        n if n >= 1000 => "1000+ matches".to_string(),
                        n => format!("{n} matches"),
                    });
                }
            });
            let w = Rc::downgrade(self);
            fc.connect_failed_to_find_text(move |_| {
                if let Some(t) = w.upgrade() {
                    t.find_count.set_label("No matches");
                }
            });
        }
        let w = Rc::downgrade(self);
        self.find_entry.connect_activate(move |_| {
            if let Some(fc) = w.upgrade().and_then(|t| t.view.find_controller()) {
                fc.search_next();
            }
        });
        let w = Rc::downgrade(self);
        next.connect_clicked(move |_| {
            if let Some(fc) = w.upgrade().and_then(|t| t.view.find_controller()) {
                fc.search_next();
            }
        });
        let w = Rc::downgrade(self);
        prev.connect_clicked(move |_| {
            if let Some(fc) = w.upgrade().and_then(|t| t.view.find_controller()) {
                fc.search_previous();
            }
        });
        let w = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.hide_find();
            }
        });
        let w = Rc::downgrade(self);
        self.find_entry.connect_stop_search(move |_| {
            if let Some(t) = w.upgrade() {
                t.hide_find();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            if (key == gdk::Key::Return || key == gdk::Key::KP_Enter) && state.contains(gdk::ModifierType::SHIFT_MASK) {
                if let Some(fc) = w.upgrade().and_then(|t| t.view.find_controller()) {
                    fc.search_previous();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.find_entry.add_controller(keys);
    }

    // ------------------------------------------------------------ permissions

    fn connect_permission_bar(self: &Rc<Self>, allow: &gtk::Button, deny: &gtk::Button) {
        let w = Rc::downgrade(self);
        allow.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                if let Some(r) = t.perm_pending.borrow_mut().take() {
                    r.allow();
                }
                t.perm_bar.set_reveal_child(false);
            }
        });
        let w = Rc::downgrade(self);
        deny.connect_clicked(move |_| {
            if let Some(t) = w.upgrade() {
                t.deny_pending();
            }
        });
    }

    fn deny_pending(&self) {
        if let Some(r) = self.perm_pending.borrow_mut().take() {
            r.deny();
        }
        self.perm_bar.set_reveal_child(false);
    }

    /// Asks the user, in a bar above the page, about a site's request.
    fn ask_permission(&self, request: &webkit6::PermissionRequest) -> bool {
        let what = if let Some(m) = request.downcast_ref::<webkit6::UserMediaPermissionRequest>() {
            match (m.is_for_video_device(), m.is_for_audio_device()) {
                (true, true) => "use your camera and microphone",
                (true, false) => "use your camera",
                (false, true) => "use your microphone",
                (false, false) => "share your screen",
            }
        } else if request.is::<webkit6::GeolocationPermissionRequest>() {
            "know your location"
        } else if request.is::<webkit6::NotificationPermissionRequest>() {
            "show notifications"
        } else if request.is::<webkit6::ClipboardPermissionRequest>() {
            "read your clipboard"
        } else if request.is::<webkit6::PointerLockPermissionRequest>() {
            "hide and lock your mouse pointer (press Escape to get it back)"
        } else if request.is::<webkit6::WebsiteDataAccessPermissionRequest>() {
            "use its cookies inside another site"
        } else {
            // Device names (without a camera or microphone request) and
            // protected media keys: refused without asking.
            request.deny();
            return true;
        };
        self.deny_pending();
        let host = web::display_host(&self.uri());
        self.perm_label.set_label(&format!("{host} wants to {what}."));
        *self.perm_pending.borrow_mut() = Some(request.clone());
        self.perm_bar.set_reveal_child(true);
        true
    }

    // ------------------------------------------------------------ the page

    fn connect_view(self: &Rc<Self>) {
        let view = &self.view;
        let w = Rc::downgrade(self);
        view.connect_load_changed(move |v, event| {
            let Some(t) = w.upgrade() else { return };
            match event {
                webkit6::LoadEvent::Started => {
                    t.deny_pending();
                    t.stack.set_visible_child_name("web");
                    t.spinner.set_visible(true);
                    t.spinner.set_spinning(true);
                    t.icon.set_visible(false);
                    t.reload.set_icon_name("process-stop-symbolic");
                    t.reload.set_tooltip_text(Some("Stop (Escape)"));
                }
                webkit6::LoadEvent::Committed => {
                    t.update_security();
                    t.update_star();
                }
                webkit6::LoadEvent::Finished => {
                    t.spinner.set_spinning(false);
                    t.spinner.set_visible(false);
                    t.icon.set_visible(true);
                    t.reload.set_icon_name("view-refresh-symbolic");
                    t.reload.set_tooltip_text(Some("Reload (Ctrl+R)"));
                    let uri = t.uri();
                    let title = v.title().map(|s| s.to_string()).unwrap_or_default();
                    t.shared.profile.borrow_mut().record_visit(&uri, &title, now());
                    t.shared.save_soon();
                    if let Some(win) = t.window() {
                        win.session_changed();
                    }
                }
                _ => {}
            }
        });
        let w = Rc::downgrade(self);
        view.connect_title_notify(move |v| {
            let Some(t) = w.upgrade() else { return };
            let title = t.page_title();
            t.title.set_label(&title);
            t.label.set_tooltip_text(Some(&title));
            if let Some(real) = v.title().filter(|s| !s.is_empty()) {
                t.shared.profile.borrow_mut().set_title(&t.uri(), &real);
            }
            if let Some(win) = t.window() {
                win.tab_changed(&t);
            }
        });
        let w = Rc::downgrade(self);
        view.connect_uri_notify(move |v| {
            let Some(t) = w.upgrade() else { return };
            if !t.editing.get() {
                t.entry.set_text(&shown_address(&t.uri()));
            }
            t.back.set_sensitive(v.can_go_back());
            t.forward.set_sensitive(v.can_go_forward());
            t.update_star();
            if let Some(win) = t.window() {
                win.tab_changed(&t);
            }
        });
        let w = Rc::downgrade(self);
        view.connect_favicon_notify(move |v| {
            if let Some(t) = w.upgrade() {
                match v.favicon() {
                    Some(tex) => t.icon.set_paintable(Some(&tex)),
                    None => t.icon.set_icon_name(Some("applications-internet-symbolic")),
                }
            }
        });
        let w = Rc::downgrade(self);
        view.connect_estimated_load_progress_notify(move |v| {
            if let Some(t) = w.upgrade() {
                let p = v.estimated_load_progress();
                t.progress.set_fraction(p);
                t.progress.set_visible(v.is_loading() && p < 1.0);
            }
        });
        let w = Rc::downgrade(self);
        view.connect_is_playing_audio_notify(move |v| {
            if let Some(t) = w.upgrade() {
                t.audio.set_visible(v.is_playing_audio() || v.is_muted());
            }
        });
        let w = Rc::downgrade(self);
        view.connect_is_muted_notify(move |v| {
            if let Some(t) = w.upgrade() {
                let muted = v.is_muted();
                t.audio.set_icon_name(if muted {
                    "audio-volume-muted-symbolic"
                } else {
                    "audio-volume-high-symbolic"
                });
                t.audio
                    .set_tooltip_text(Some(if muted { "Unmute tab" } else { "Mute tab" }));
                t.audio.set_visible(v.is_playing_audio() || muted);
            }
        });
        let w = Rc::downgrade(self);
        view.connect_permission_request(move |_, request| w.upgrade().is_some_and(|t| t.ask_permission(request)));

        // Links opened with the middle button or Ctrl go to a new tab;
        // files the browser cannot show are downloaded.
        let w = Rc::downgrade(self);
        view.connect_decide_policy(move |_, decision, kind| {
            let Some(t) = w.upgrade() else { return false };
            match kind {
                webkit6::PolicyDecisionType::NavigationAction => {
                    let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
                        return false;
                    };
                    let Some(mut action) = nav.navigation_action() else {
                        return false;
                    };
                    let ctrl = action.modifiers() & gdk::ModifierType::CONTROL_MASK.bits() != 0;
                    let middle = action.mouse_button() == 2;
                    if (ctrl || middle) && action.navigation_type() == webkit6::NavigationType::LinkClicked {
                        if let Some(uri) = action.request().and_then(|r| r.uri()) {
                            if let Some(win) = t.window() {
                                win.open_tab(Some(&uri), true);
                            }
                            decision.ignore();
                            return true;
                        }
                    }
                    false
                }
                webkit6::PolicyDecisionType::Response => {
                    let Some(r) = decision.downcast_ref::<webkit6::ResponsePolicyDecision>() else {
                        return false;
                    };
                    if r.is_main_frame_main_resource() && !r.is_mime_type_supported() {
                        decision.download();
                        return true;
                    }
                    false
                }
                _ => false,
            }
        });
        // Pages opening a window (a link with target=_blank, window.open after a click).
        let w = Rc::downgrade(self);
        view.connect_create(move |v, _| {
            let Some(t) = w.upgrade() else {
                return gtk::Widget::from(webkit6::WebView::new());
            };
            let Some(win) = t.window() else {
                return gtk::Widget::from(webkit6::WebView::new());
            };
            let child = win.shared.web_view(Some(v));
            win.adopt_view(child.clone(), &t);
            child.upcast()
        });
        let w = Rc::downgrade(self);
        view.connect_close(move |_| {
            if let Some(t) = w.upgrade() {
                t.close();
            }
        });
        let w = Rc::downgrade(self);
        view.connect_load_failed(move |v, _, uri, error| {
            let Some(t) = w.upgrade() else { return false };
            // Stopped by the user, or a download took over: nothing to show.
            if error.matches(webkit6::NetworkError::Cancelled)
                || error.matches(webkit6::PolicyError::FrameLoadInterruptedByPolicyChange)
            {
                return false;
            }
            let detail = if error.matches(webkit6::NetworkError::UnknownProtocol) {
                "The browser can't open this kind of address.".to_string()
            } else {
                format!(
                    "{}. Check the address and your internet connection, then try again.",
                    error.message().trim_end_matches('.')
                )
            };
            v.load_alternate_html(&error_page("This page can't be reached", &detail, uri), uri, None);
            t.spinner.set_visible(false);
            true
        });
        view.connect_load_failed_with_tls_errors(move |v, uri, _, _| {
            v.load_alternate_html(
                &error_page(
                    "This connection is not secure",
                    "The site's certificate is not valid, so someone could be reading or changing what you send. The page was not opened.",
                    uri,
                ),
                uri,
                None,
            );
            true
        });
        let w = Rc::downgrade(self);
        view.connect_web_process_terminated(move |v, reason| {
            let Some(t) = w.upgrade() else { return };
            let uri = t.uri();
            let why = match reason {
                webkit6::WebProcessTerminationReason::ExceededMemoryLimit => "It used too much memory.",
                _ => "Something went wrong while showing it.",
            };
            v.load_alternate_html(
                &error_page(
                    "This page stopped working",
                    &format!("{why} Reload to try again."),
                    &uri,
                ),
                &uri,
                None,
            );
        });
        // Fullscreen video: hide the browser's own bars (WebKit fullscreens the window).
        let w = Rc::downgrade(self);
        view.connect_enter_fullscreen(move |_| {
            if let Some(win) = w.upgrade().and_then(|t| t.window()) {
                win.set_chrome_visible(false);
            }
            false
        });
        let w = Rc::downgrade(self);
        view.connect_leave_fullscreen(move |_| {
            if let Some(win) = w.upgrade().and_then(|t| t.window()) {
                win.set_chrome_visible(true);
            }
            false
        });
        // Mouse back/forward buttons.
        let mouse = gtk::GestureClick::builder().button(0).build();
        mouse.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(self);
        mouse.connect_pressed(move |g, _, _, _| {
            let Some(t) = w.upgrade() else { return };
            match g.current_button() {
                8 => t.view.go_back(),
                9 => t.view.go_forward(),
                _ => {}
            }
        });
        view.add_controller(mouse);
    }

    /// Text, address and title of the page, for "Ask about this page".
    pub fn page_text(&self, done: impl FnOnce(Result<String, String>) + 'static) {
        // An isolated script world: the page's own scripts can't see or
        // replace this code.
        self.view.evaluate_javascript(
            "(document.body ? document.body.innerText : '').slice(0, 200000)",
            Some("mados-browser-ask"),
            None,
            None::<&gio::Cancellable>,
            move |r| {
                done(match r {
                    Ok(v) if v.is_string() => Ok(v.to_str().to_string()),
                    Ok(_) => Ok(String::new()),
                    Err(e) => Err(e.to_string()),
                })
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_pages_escape_what_they_show() {
        let html = error_page(
            "Oops <b>",
            "detail \"quoted\"",
            "https://x.example/<script>alert(1)</script>",
        );
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("Oops &lt;b&gt;"));
        assert!(html.contains("&quot;quoted&quot;"));
    }

    #[test]
    fn blank_pages_show_an_empty_address_bar() {
        assert_eq!(shown_address("about:blank"), "");
        assert_eq!(shown_address("https://example.com/"), "https://example.com/");
    }
}
