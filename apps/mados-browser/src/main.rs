//! The MadOS web browser (ADR-014).
//!
//! Pages are shown by WebKitGTK (the engine of GNOME Web, shared with
//! Safari), each site in its own sandboxed web process. MadOS owns
//! everything around the page: tabs, the address bar, privacy defaults (ad
//! and tracker blocking, no third-party cookies), downloads, permissions,
//! private windows, and "Ask about this page", which goes through the
//! assistant's opt-in AI brain.
//!
//! One process per session (GApplication `org.mados.Browser`): opening a
//! link from another app, or the assistant's `open-url` / `search` actions
//! (D-Bus activation), opens a tab in the running browser.

mod ai;
mod blocklist;
mod downloads;
mod filenames;
mod profile;
mod selftest;
mod shared;
mod style;
mod tab;
mod window;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use mados_core::{log_notice, names, web, Product};
use shared::Shared;
use std::cell::RefCell;
use std::rc::Rc;
use window::Window;

thread_local! {
    /// The normal (persistent) profile, shared by all normal windows.
    static NORMAL: RefCell<Option<Rc<Shared>>> = const { RefCell::new(None) };
}

fn normal_shared() -> Rc<Shared> {
    NORMAL.with(|n| n.borrow_mut().get_or_insert_with(|| Shared::new(false)).clone())
}

/// A new window with `urls`, or (`restore`, normal windows) the last
/// session's tabs, or the new-tab page.
fn new_window(app: &gtk::Application, private: bool, urls: &[String], restore: bool) -> Rc<Window> {
    let shared = if private { Shared::new(true) } else { normal_shared() };
    let win = Window::new(app, shared.clone());
    let session = if urls.is_empty() && restore && !private && shared.profile.borrow().settings.restore_tabs {
        shared.profile.borrow().load_session()
    } else {
        None
    };
    if let Some(s) = session {
        let tabs: Vec<Rc<tab::Tab>> = s.tabs.iter().map(|u| win.open_tab(Some(u), true)).collect();
        if let Some(t) = tabs.get(s.active) {
            win.select(t);
        }
    } else if urls.is_empty() {
        win.open_tab(None, false);
    } else {
        for u in urls {
            win.open_tab(Some(u), false);
        }
    }
    win.present();
    win
}

/// Opens addresses in the last normal window (or a new one).
fn open(app: &gtk::Application, urls: &[String], private: bool, force_new: bool) {
    if private {
        new_window(app, true, urls, false);
        return;
    }
    let existing = if force_new { None } else { window::last_normal_window() };
    match existing {
        Some(win) => {
            for u in urls {
                win.open_tab(Some(u), false);
            }
            if urls.is_empty() {
                win.open_tab(None, false);
            }
            win.present();
        }
        None => {
            new_window(app, false, urls, window::windows().is_empty());
        }
    }
}

/// An address given on the command line (from another app or a launcher):
/// a web address, a local file, or words to search for.
fn command_line_target(arg: &str, cwd: Option<&std::path::Path>) -> Option<String> {
    if arg.starts_with("file://") {
        return Some(arg.to_string());
    }
    let path = std::path::Path::new(arg);
    let path = match (path.is_absolute(), cwd) {
        (true, _) => Some(path.to_path_buf()),
        (false, Some(c)) if c.join(path).exists() => Some(c.join(path)),
        _ => None,
    };
    if let Some(p) = path.filter(|p| p.is_file()) {
        return Some(gio::File::for_path(p).uri().to_string());
    }
    web::resolve(arg).map(|t| t.to_url())
}

fn startup(app: &gtk::Application) {
    let product = Product::load();
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&style::css(&product));
    if let Some(d) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&d, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(true);
    }
    gtk::Window::set_default_icon_name("org.mados.Browser");

    let new_win = gio::ActionEntry::builder("new-window")
        .activate(|app: &gtk::Application, _, _| open(app, &[], false, true))
        .build();
    let new_private = gio::ActionEntry::builder("new-private-window")
        .activate(|app: &gtk::Application, _, _| open(app, &[], true, false))
        .build();
    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &gtk::Application, _, _| {
            for w in window::windows() {
                w.window.close();
            }
            app.quit();
        })
        .build();
    // The assistant's way in (org.freedesktop.Application.ActivateAction):
    // only web addresses and search words, never other schemes.
    let open_url = gio::ActionEntry::builder("open-url")
        .parameter_type(Some(glib::VariantTy::STRING))
        .activate(|app: &gtk::Application, _, p| {
            let url = p.and_then(|p| p.str()).unwrap_or_default().to_string();
            if web::is_web_url(&url) && url.len() <= 4096 {
                open(app, &[url], false, false);
            } else {
                log_notice!("refused to open an address that is not a web page");
            }
        })
        .build();
    let search = gio::ActionEntry::builder("search")
        .parameter_type(Some(glib::VariantTy::STRING))
        .activate(|app: &gtk::Application, _, p| {
            let q = p.and_then(|p| p.str()).unwrap_or_default().trim().to_string();
            if !q.is_empty() && q.len() <= web::MAX_INPUT {
                open(app, &[web::search_url(&q)], false, false);
            }
        })
        .build();
    let restore = normal_shared().profile.borrow().settings.restore_tabs;
    let restore_tabs = gio::ActionEntry::builder("restore-tabs")
        .state(restore.to_variant())
        .activate(|_: &gtk::Application, a, _| {
            let on = !a.state().and_then(|s| s.get::<bool>()).unwrap_or(true);
            a.set_state(&on.to_variant());
            let shared = normal_shared();
            shared.profile.borrow_mut().settings.restore_tabs = on;
            shared.profile.borrow_mut().mark_dirty();
            shared.save_now();
        })
        .build();
    app.add_action_entries([new_win, new_private, quit, open_url, search, restore_tabs]);

    let accels: &[(&str, &[&str])] = &[
        ("win.new-tab", &["<Control>t"]),
        ("win.close-tab", &["<Control>w", "<Control>F4"]),
        ("win.reopen-tab", &["<Control><Shift>t"]),
        ("win.focus-address", &["<Control>l", "<Alt>d", "F6"]),
        ("win.reload", &["<Control>r", "F5"]),
        ("win.reload-hard", &["<Control><Shift>r", "<Shift>F5"]),
        ("win.back", &["<Alt>Left"]),
        ("win.forward", &["<Alt>Right"]),
        ("win.find", &["<Control>f"]),
        ("win.zoom-in", &["<Control>plus", "<Control>equal", "<Control>KP_Add"]),
        ("win.zoom-out", &["<Control>minus", "<Control>KP_Subtract"]),
        ("win.zoom-reset", &["<Control>0", "<Control>KP_0"]),
        ("win.next-tab", &["<Control>Tab", "<Control>Page_Down"]),
        (
            "win.prev-tab",
            &[
                "<Control><Shift>Tab",
                "<Control><Shift>ISO_Left_Tab",
                "<Control>Page_Up",
            ],
        ),
        ("win.bookmark", &["<Control>d"]),
        ("win.ask-page", &["<Control>j"]),
        ("win.print", &["<Control>p"]),
        ("win.fullscreen", &["F11"]),
        ("win.devtools", &["F12", "<Control><Shift>i"]),
        ("app.new-window", &["<Control>n"]),
        ("app.new-private-window", &["<Control><Shift>n"]),
        ("app.quit", &["<Control>q"]),
    ];
    for (action, keys) in accels {
        app.set_accels_for_action(action, keys);
    }
    for n in 1..=9 {
        app.set_accels_for_action(
            &format!("win.select-tab({n})"),
            &[&format!("<Control>{n}"), &format!("<Alt>{n}")],
        );
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-test") {
        return selftest::run();
    }
    let app = gtk::Application::builder()
        .application_id(names::BROWSER_APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    app.connect_startup(startup);
    app.connect_activate(|app| open(app, &[], false, false));
    app.connect_command_line(|app, cmd| {
        let mut private = false;
        let mut force_new = false;
        let mut urls = Vec::new();
        let cwd = cmd.cwd();
        for a in cmd.arguments().iter().skip(1) {
            let a = a.to_string_lossy();
            match a.as_ref() {
                "--private" | "--private-window" | "--incognito" => private = true,
                "--new-window" => force_new = true,
                s if s.starts_with("--") => {}
                s => urls.extend(command_line_target(s, cwd.as_deref())),
            }
        }
        open(app, &urls, private, force_new);
        glib::ExitCode::SUCCESS
    });
    let code = app.run();
    NORMAL.with(|n| {
        if let Some(s) = n.borrow().as_ref() {
            s.save_now();
        }
    });
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("page.html");
        std::fs::write(&file, "<p>hi</p>").unwrap();
        assert_eq!(
            command_line_target("example.com", None).as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            command_line_target("page.html", Some(dir.path())).as_deref(),
            Some(gio::File::for_path(&file).uri().as_str())
        );
        assert!(command_line_target(file.to_str().unwrap(), None)
            .unwrap()
            .starts_with("file://"));
        assert_eq!(
            command_line_target("file:///tmp/x.html", None).as_deref(),
            Some("file:///tmp/x.html")
        );
        assert!(command_line_target("hello world", None)
            .unwrap()
            .starts_with(web::SEARCH_URL));
        assert!(command_line_target("javascript:alert(1)", None)
            .unwrap()
            .starts_with(web::SEARCH_URL));
    }
}
