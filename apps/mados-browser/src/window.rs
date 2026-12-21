//! A browser window: tabs, the header bar (Ask, Downloads, menu), the
//! "Ask about this page" panel and the window's keyboard actions.

use crate::ai::AiPanel;
use crate::downloads;
use crate::shared::Shared;
use crate::tab::Tab;
use gtk::prelude::*;
use gtk::{gio, glib};
use mados_core::web;
use std::cell::RefCell;
use std::rc::Rc;
use webkit6::prelude::*;

/// Closed tabs remembered for Ctrl+Shift+T.
const CLOSED_MAX: usize = 25;

/// A window action's handler.
type Handler = Box<dyn Fn(&Rc<Window>)>;

thread_local! {
    /// Open windows, most recently focused last.
    static WINDOWS: RefCell<Vec<Rc<Window>>> = const { RefCell::new(Vec::new()) };
}

pub fn windows() -> Vec<Rc<Window>> {
    WINDOWS.with(|w| w.borrow().clone())
}

/// The window to open new tabs in: the last focused normal one.
pub fn last_normal_window() -> Option<Rc<Window>> {
    windows().into_iter().rev().find(|w| !w.shared.private)
}

pub struct Window {
    pub window: gtk::ApplicationWindow,
    pub shared: Rc<Shared>,
    notebook: gtk::Notebook,
    header: gtk::HeaderBar,
    tabs: RefCell<Vec<Rc<Tab>>>,
    closed: RefCell<Vec<String>>,
    ai: RefCell<Option<Rc<AiPanel>>>,
    ai_revealer: gtk::Revealer,
    ai_toggle: gtk::ToggleButton,
    downloads_button: gtk::MenuButton,
    downloads_list: gtk::Box,
}

impl Window {
    pub fn new(app: &gtk::Application, shared: Rc<Shared>) -> Rc<Self> {
        let product = mados_core::Product::load();
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .default_width(1280)
            .default_height(820)
            .title(format!("{} Browser", product.product.name))
            .icon_name("org.mados.Browser")
            .build();
        let header = gtk::HeaderBar::new();
        if shared.private {
            window.add_css_class("private");
            header.pack_start(
                &gtk::Label::builder()
                    .label("Private")
                    .css_classes(["private-badge"])
                    .build(),
            );
        }
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Menu")
            .menu_model(&menu())
            .build();
        let downloads_list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let downloads_button = gtk::MenuButton::builder()
            .icon_name("folder-download-symbolic")
            .tooltip_text("Downloads")
            .popover(&gtk::Popover::builder().child(&downloads_list).build())
            .visible(false)
            .build();
        let ai_toggle = gtk::ToggleButton::builder()
            .label("✦ Ask")
            .tooltip_text("Ask about this page (Ctrl+J)")
            .css_classes(["ai-toggle"])
            .build();
        header.pack_end(&menu_button);
        header.pack_end(&downloads_button);
        header.pack_end(&ai_toggle);
        window.set_titlebar(Some(&header));

        let notebook = gtk::Notebook::builder()
            .scrollable(true)
            .show_border(false)
            .hexpand(true)
            .css_classes(["browser-tabs"])
            .build();
        let new_tab = gtk::Button::builder()
            .icon_name("tab-new-symbolic")
            .tooltip_text("New tab (Ctrl+T)")
            .css_classes(["flat"])
            .action_name("win.new-tab")
            .build();
        notebook.set_action_widget(&new_tab, gtk::PackType::End);
        let ai_revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideLeft)
            .reveal_child(false)
            .visible(false)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.append(&notebook);
        body.append(&ai_revealer);
        window.set_child(Some(&body));

        let win = Rc::new(Self {
            window,
            shared,
            notebook,
            header,
            tabs: RefCell::new(Vec::new()),
            closed: RefCell::new(Vec::new()),
            ai: RefCell::new(None),
            ai_revealer,
            ai_toggle,
            downloads_button,
            downloads_list,
        });
        let panel = AiPanel::new(&win);
        win.ai_revealer.set_child(Some(&panel.root));
        *win.ai.borrow_mut() = Some(panel);

        let w = Rc::downgrade(&win);
        win.ai_toggle.connect_toggled(move |b| {
            if let Some(win) = w.upgrade() {
                win.show_ai(b.is_active());
            }
        });
        let w = Rc::downgrade(&win);
        win.notebook.connect_switch_page(move |_, page, _| {
            let Some(win) = w.upgrade() else { return };
            let tab = win.tabs.borrow().iter().find(|t| t.page == *page).cloned();
            if let Some(tab) = tab {
                win.window.set_title(Some(&win.window_title(&tab)));
                win.update_actions(&tab);
                if let Some(ai) = win.ai.borrow().as_ref() {
                    ai.tab_switched();
                }
                win.session_changed();
            }
        });
        let w = Rc::downgrade(&win);
        win.notebook.connect_page_reordered(move |_, _, _| {
            if let Some(win) = w.upgrade() {
                win.sync_order();
                win.session_changed();
            }
        });
        let w = Rc::downgrade(&win);
        win.shared.downloads.on_change(move || {
            if let Some(win) = w.upgrade() {
                win.refresh_downloads();
            }
        });
        let w = Rc::downgrade(&win);
        win.window.connect_is_active_notify(move |window| {
            if window.is_active() {
                if let Some(win) = w.upgrade() {
                    // Most recently focused last.
                    WINDOWS.with(|all| {
                        let mut all = all.borrow_mut();
                        all.retain(|x| !Rc::ptr_eq(x, &win));
                        all.push(win.clone());
                    });
                }
            }
        });
        let w = Rc::downgrade(&win);
        win.window.connect_close_request(move |_| {
            if let Some(win) = w.upgrade() {
                win.closing();
            }
            glib::Propagation::Proceed
        });
        win.add_actions();
        WINDOWS.with(|all| all.borrow_mut().push(win.clone()));
        win
    }

    fn window_title(&self, tab: &Tab) -> String {
        let name = mados_core::Product::load().product.name;
        let private = if self.shared.private { " (Private)" } else { "" };
        if tab.is_start() {
            format!("{name} Browser{private}")
        } else {
            format!("{} – {name} Browser{private}", tab.page_title())
        }
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn current_tab(&self) -> Option<Rc<Tab>> {
        let page = self.notebook.nth_page(self.notebook.current_page())?;
        self.tabs.borrow().iter().find(|t| t.page == page).cloned()
    }

    pub fn select(&self, tab: &Tab) {
        if let Some(n) = self.notebook.page_num(&tab.page) {
            self.notebook.set_current_page(Some(n));
        }
    }

    /// Keeps `tabs` in the notebook's order after a drag.
    fn sync_order(&self) {
        let mut tabs = self.tabs.borrow_mut();
        tabs.sort_by_key(|t| self.notebook.page_num(&t.page).unwrap_or(u32::MAX));
    }

    fn insert(self: &Rc<Self>, tab: Rc<Tab>, after: Option<&Rc<Tab>>, select: bool) {
        let pos = after.and_then(|a| self.notebook.page_num(&a.page)).map(|n| n + 1);
        let n = self.notebook.insert_page(&tab.page, Some(&tab.label), pos);
        self.notebook.set_tab_reorderable(&tab.page, true);
        self.tabs.borrow_mut().push(tab);
        self.sync_order();
        if select {
            self.notebook.set_current_page(Some(n));
        }
    }

    /// A new tab with `url` (None: the new-tab page).
    pub fn open_tab(self: &Rc<Self>, url: Option<&str>, background: bool) -> Rc<Tab> {
        let view = self.shared.web_view(None);
        let tab = Tab::new(self, view);
        let after = if background { self.current_tab() } else { None };
        self.insert(tab.clone(), after.as_ref(), !background);
        match url {
            Some(u) => tab.load(u),
            None => tab.focus_address(),
        }
        self.session_changed();
        tab
    }

    /// A page asked for a new window: it becomes a tab next to its opener.
    pub fn adopt_view(self: &Rc<Self>, view: webkit6::WebView, opener: &Rc<Tab>) {
        let tab = Tab::new(self, view.clone());
        self.insert(tab.clone(), Some(opener), false);
        let w = Rc::downgrade(self);
        let t = Rc::downgrade(&tab);
        view.connect_ready_to_show(move |_| {
            if let (Some(win), Some(tab)) = (w.upgrade(), t.upgrade()) {
                if let Some(n) = win.notebook.page_num(&tab.page) {
                    win.notebook.set_current_page(Some(n));
                }
            }
        });
    }

    pub fn close_tab(self: &Rc<Self>, tab: &Rc<Tab>) {
        let uri = tab.uri();
        if crate::profile::rememberable(&uri) {
            let mut closed = self.closed.borrow_mut();
            closed.push(uri);
            if closed.len() > CLOSED_MAX {
                closed.remove(0);
            }
        }
        if let Some(n) = self.notebook.page_num(&tab.page) {
            self.notebook.remove_page(Some(n));
        }
        self.tabs.borrow_mut().retain(|t| !Rc::ptr_eq(t, tab));
        tab.dispose();
        if self.tabs.borrow().is_empty() {
            self.window.close();
        } else {
            self.session_changed();
        }
    }

    pub fn tab_changed(&self, tab: &Rc<Tab>) {
        if self.current_tab().is_some_and(|c| Rc::ptr_eq(&c, tab)) {
            self.window.set_title(Some(&self.window_title(tab)));
            self.update_actions(tab);
            if let Some(ai) = self.ai.borrow().as_ref() {
                ai.tab_switched();
            }
        }
    }

    /// Hides tabs, toolbars and the header for fullscreen video.
    pub fn set_chrome_visible(&self, visible: bool) {
        self.header.set_visible(visible);
        self.notebook.set_show_tabs(visible);
        for t in self.tabs.borrow().iter() {
            if let Some(toolbar) = t.page.first_child() {
                toolbar.set_visible(visible);
            }
        }
        let ai = visible && self.ai_toggle.is_active();
        self.ai_revealer.set_visible(ai);
        self.ai_revealer.set_reveal_child(ai);
    }

    fn show_ai(&self, show: bool) {
        // Hidden, not only folded: a folded revealer still takes the panel's width.
        self.ai_revealer.set_visible(show);
        self.ai_revealer.set_reveal_child(show);
        if show {
            if let Some(ai) = self.ai.borrow().as_ref() {
                ai.opened();
            }
        }
    }

    pub fn toggle_ai(&self) {
        self.ai_toggle.set_active(!self.ai_toggle.is_active());
    }

    /// Saves the open tabs (normal windows only) for the next start.
    pub fn session_changed(&self) {
        if self.shared.private {
            return;
        }
        save_session(&windows());
    }

    fn closing(self: &Rc<Self>) {
        for t in self.tabs.borrow_mut().drain(..) {
            t.dispose();
        }
        WINDOWS.with(|all| all.borrow_mut().retain(|x| !Rc::ptr_eq(x, self)));
        // The last normal window keeps its tabs as the session to restore.
        let others: Vec<Rc<Window>> = windows().into_iter().filter(|w| !w.shared.private).collect();
        if !self.shared.private && !others.is_empty() {
            save_session(&others);
        }
        self.shared.save_now();
    }

    fn refresh_downloads(&self) {
        while let Some(c) = self.downloads_list.first_child() {
            self.downloads_list.remove(&c);
        }
        let items = self.shared.downloads.items();
        for item in items.iter().take(20) {
            self.downloads_list
                .append(&downloads::row(item, self.window.upcast_ref()));
        }
        if !items.is_empty() {
            let clear = gtk::Button::builder().label("Clear list").css_classes(["flat"]).build();
            let shared = self.shared.clone();
            clear.connect_clicked(move |_| shared.downloads.clear_finished());
            self.downloads_list.append(&clear);
        }
        self.downloads_button.set_visible(!items.is_empty());
        let running = self.shared.downloads.running();
        self.downloads_button.set_tooltip_text(Some(&if running > 0 {
            format!("Downloads ({running} in progress)")
        } else {
            "Downloads".into()
        }));
    }

    fn update_actions(&self, tab: &Tab) {
        let host = web::display_host(&tab.uri());
        let allowed = self.shared.profile.borrow().site_allowed(&host);
        if let Some(a) = self.window.lookup_action("allow-site") {
            if let Ok(a) = a.downcast::<gio::SimpleAction>() {
                a.set_state(&allowed.to_variant());
                a.set_enabled(!tab.is_start() && mados_core::web::is_web_url(&tab.uri()));
            }
        }
    }

    fn add_actions(self: &Rc<Self>) {
        let simple = |name: &str, f: Handler| {
            let a = gio::SimpleAction::new(name, None);
            let w = Rc::downgrade(self);
            a.connect_activate(move |_, _| {
                if let Some(win) = w.upgrade() {
                    f(&win);
                }
            });
            self.window.add_action(&a);
        };
        let on_tab = |f: fn(&Rc<Tab>)| -> Handler {
            Box::new(move |win: &Rc<Window>| {
                if let Some(t) = win.current_tab() {
                    f(&t);
                }
            })
        };
        simple(
            "new-tab",
            Box::new(|w| {
                w.open_tab(None, false);
            }),
        );
        simple("close-tab", on_tab(|t| t.close()));
        simple(
            "reopen-tab",
            Box::new(|w| {
                let last = w.closed.borrow_mut().pop();
                if let Some(u) = last {
                    w.open_tab(Some(&u), false);
                }
            }),
        );
        simple("focus-address", on_tab(|t| t.focus_address()));
        simple("reload", on_tab(|t| t.view.reload()));
        simple("reload-hard", on_tab(|t| t.view.reload_bypass_cache()));
        simple("stop", on_tab(|t| t.view.stop_loading()));
        simple("back", on_tab(|t| t.view.go_back()));
        simple("forward", on_tab(|t| t.view.go_forward()));
        simple("find", on_tab(|t| t.show_find()));
        simple("zoom-in", on_tab(|t| t.zoom(1)));
        simple("zoom-out", on_tab(|t| t.zoom(-1)));
        simple("zoom-reset", on_tab(|t| t.zoom(0)));
        simple("bookmark", on_tab(|t| t.toggle_bookmark()));
        simple("ask-page", Box::new(|w| w.toggle_ai()));
        simple(
            "devtools",
            on_tab(|t| {
                if let Some(i) = t.view.inspector() {
                    i.show();
                }
            }),
        );
        simple(
            "print",
            Box::new(|w| {
                if let Some(t) = w.current_tab() {
                    webkit6::PrintOperation::new(&t.view).run_dialog(Some(&w.window));
                }
            }),
        );
        simple(
            "fullscreen",
            Box::new(|w| {
                if w.window.is_fullscreen() {
                    w.window.unfullscreen();
                } else {
                    w.window.fullscreen();
                }
            }),
        );
        simple("next-tab", Box::new(|w| w.cycle(1)));
        simple("prev-tab", Box::new(|w| w.cycle(-1)));
        simple("clear-data", Box::new(|w| w.confirm_clear_data()));
        let select = gio::SimpleAction::new("select-tab", Some(glib::VariantTy::INT32));
        let w = Rc::downgrade(self);
        select.connect_activate(move |_, p| {
            let (Some(win), Some(n)) = (w.upgrade(), p.and_then(|p| p.get::<i32>())) else {
                return;
            };
            let count = win.notebook.n_pages() as i32;
            // 9 = the last tab, like other browsers.
            let idx = if n >= 9 { count - 1 } else { (n - 1).min(count - 1) };
            win.notebook.set_current_page(Some(idx.max(0) as u32));
        });
        self.window.add_action(&select);

        let blocking = self.shared.profile.borrow().settings.block_trackers;
        let block = gio::SimpleAction::new_stateful("block-trackers", None, &blocking.to_variant());
        let w = Rc::downgrade(self);
        block.connect_activate(move |a, _| {
            let Some(win) = w.upgrade() else { return };
            let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(true);
            a.set_state(&on.to_variant());
            win.shared.profile.borrow_mut().settings.block_trackers = on;
            win.shared.profile.borrow_mut().mark_dirty();
            win.shared.save_soon();
            win.shared.apply_blocking();
            if let Some(t) = win.current_tab() {
                t.view.reload();
            }
        });
        self.window.add_action(&block);
        let allow = gio::SimpleAction::new_stateful("allow-site", None, &false.to_variant());
        let w = Rc::downgrade(self);
        allow.connect_activate(move |a, _| {
            let Some(win) = w.upgrade() else { return };
            let Some(t) = win.current_tab() else { return };
            let host = web::display_host(&t.uri());
            let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            a.set_state(&on.to_variant());
            win.shared.profile.borrow_mut().set_site_allowed(&host, on);
            win.shared.save_soon();
            win.shared.apply_blocking();
            t.view.reload();
        });
        self.window.add_action(&allow);
    }

    fn cycle(&self, step: i32) {
        let n = self.notebook.n_pages() as i32;
        if n == 0 {
            return;
        }
        let cur = self.notebook.current_page().map_or(0, |c| c as i32);
        self.notebook
            .set_current_page(Some(((cur + step).rem_euclid(n)) as u32));
    }

    fn confirm_clear_data(self: &Rc<Self>) {
        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message("Clear browsing data?")
            .detail("This forgets your history and signs you out of websites: cookies, cached files and site storage are deleted. Bookmarks and downloaded files are kept.")
            .buttons(["Cancel", "Clear"])
            .cancel_button(0)
            .default_button(0)
            .build();
        let w = Rc::downgrade(self);
        dialog.choose(Some(&self.window), None::<&gio::Cancellable>, move |r| {
            if r != Ok(1) {
                return;
            }
            let Some(win) = w.upgrade() else { return };
            let ww = Rc::downgrade(&win);
            win.shared.clear_browsing_data(move |r| {
                if let Some(win) = ww.upgrade() {
                    let msg = match r {
                        Ok(()) => "Browsing data cleared.".to_string(),
                        Err(e) => format!("History cleared, but site data could not be deleted: {e}."),
                    };
                    gtk::AlertDialog::builder().message(msg).build().show(Some(&win.window));
                }
            });
        });
    }
}

fn save_session(windows: &[Rc<Window>]) {
    let mut tabs = Vec::new();
    let mut active = 0;
    let normal: Vec<&Rc<Window>> = windows.iter().filter(|w| !w.shared.private).collect();
    for (i, w) in normal.iter().enumerate() {
        let current = w.current_tab();
        for t in w.tabs.borrow().iter() {
            let uri = t.uri();
            if crate::profile::rememberable(&uri) {
                // The last focused window's current tab is reselected.
                if i + 1 == normal.len() && current.as_ref().is_some_and(|c| Rc::ptr_eq(c, t)) {
                    active = tabs.len();
                }
                tabs.push(uri);
            }
        }
    }
    if let Some(w) = normal.first() {
        if let Err(e) = w.shared.profile.borrow().save_session(&tabs, active) {
            mados_core::log_warn!("could not save the open tabs: {e}");
        }
    }
}

fn menu() -> gio::Menu {
    let m = gio::Menu::new();
    let new = gio::Menu::new();
    new.append(Some("New tab"), Some("win.new-tab"));
    new.append(Some("New window"), Some("app.new-window"));
    new.append(Some("New private window"), Some("app.new-private-window"));
    new.append(Some("Reopen closed tab"), Some("win.reopen-tab"));
    m.append_section(None, &new);
    let page = gio::Menu::new();
    page.append(Some("Find in page…"), Some("win.find"));
    page.append(Some("Ask about this page"), Some("win.ask-page"));
    page.append(Some("Print…"), Some("win.print"));
    let zoom = gio::Menu::new();
    zoom.append(Some("Zoom in"), Some("win.zoom-in"));
    zoom.append(Some("Zoom out"), Some("win.zoom-out"));
    zoom.append(Some("Actual size"), Some("win.zoom-reset"));
    page.append_submenu(Some("Zoom"), &zoom);
    page.append(Some("Full screen"), Some("win.fullscreen"));
    m.append_section(None, &page);
    let privacy = gio::Menu::new();
    privacy.append(Some("Block ads and trackers"), Some("win.block-trackers"));
    privacy.append(Some("Allow ads and trackers on this site"), Some("win.allow-site"));
    privacy.append(Some("Reopen my tabs at start"), Some("app.restore-tabs"));
    privacy.append(Some("Clear browsing data…"), Some("win.clear-data"));
    m.append_section(None, &privacy);
    let more = gio::Menu::new();
    more.append(Some("Developer tools"), Some("win.devtools"));
    more.append(Some("Quit"), Some("app.quit"));
    m.append_section(None, &more);
    m
}
