//! MadOS Settings.
//!
//! A native GTK 4 application. It reads unprivileged information directly
//! (via mados-core) and performs system changes only through the MadOS system
//! API on D-Bus (mados-daemon, mados-ai). It never runs privileged commands.

mod bg;
mod bluetooth;
mod brain;
mod health;
mod night_light;
mod notifications;
mod pages;
mod sound;
mod storage;
mod widgets;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use mados_core::Product;
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::path::PathBuf;

pub const APP_ID: &str = "org.mados.Settings";
pub const KDE_SETTINGS: &str = "/usr/bin/systemsettings";

pub fn kde_settings_available() -> bool {
    std::path::Path::new(KDE_SETTINGS).exists()
}

/// Installed logo, or the repository copy when running from a checkout.
pub fn logo_path() -> Option<PathBuf> {
    let installed = PathBuf::from("/usr/share/mados/logo.svg");
    if installed.exists() {
        return Some(installed);
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../product/assets/logo.svg");
    dev.exists().then_some(dev)
}

fn css(product: &Product) -> String {
    format!(
        r#"
        .page {{ padding: 24px 32px; }}
        .card {{ padding: 16px; border-radius: 12px; background-color: alpha(currentColor, 0.05); }}
        .title-1 {{ font-size: 1.6em; font-weight: 700; }}
        .heading {{ font-weight: 700; }}
        .dim-label {{ opacity: 0.7; }}
        stacksidebar row:selected {{ background-color: {accent}; color: white; }}
        button.suggested-action {{ background: {accent}; color: white; }}
        button.suggested-action:disabled {{ opacity: 0.45; }}
        .linked > button.toggle:checked {{ background: {accent}; color: white; }}
        levelbar block.filled {{ background-color: {accent}; }}
        .health-headline {{ font-size: 1.3em; font-weight: 700; }}
        .sev-problem {{ color: #e01b24; }}
        .sev-warning {{ color: #c88800; }}
        .sev-info {{ color: {accent}; }}
        .sev-ok {{ color: #26a269; }}
        "#,
        accent = product.branding.accent
    )
}

thread_local! {
    /// Page stack of the open window, so a request for a page reaches it.
    static STACK: RefCell<glib::WeakRef<gtk::Stack>> = RefCell::default();
}

/// Shows the window, building it on first use, at `page` when given.
/// Unknown page names keep the current page.
fn present(app: &gtk::Application, page: Option<&str>) {
    let stack = STACK.with(|s| s.borrow().upgrade()).unwrap_or_else(|| build(app));
    if let Some(page) = page.filter(|p| stack.child_by_name(p).is_some()) {
        stack.set_visible_child_name(page);
    }
    if let Some(window) = stack.root().and_downcast::<gtk::Window>() {
        window.present();
    }
}

fn build(app: &gtk::Application) -> gtk::Stack {
    let product = Product::load();
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css(&product));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .hexpand(true)
        .build();
    let add = |name: &str, title: &str, w: gtk::Widget| {
        stack.add_titled(&w, Some(name), title);
    };
    // Order follows docs/architecture/overview.md (Settings categories).
    add("about", "About", pages::about(&product));
    add("health", "Health check", health::page());
    add("network", "Network & Wi-Fi", pages::network());
    add("bluetooth", "Bluetooth", bluetooth::page());
    add("display", "Display", pages::display());
    add("sound", "Sound", sound::page());
    add("notifications", "Notifications", notifications::page());
    add("power", "Power", pages::power());
    add("storage", "Storage", storage::page());
    add("users", "Users", pages::users());
    add("apps", "Applications", pages::applications());
    add("updates", "Updates", pages::updates());
    add("assistant", "Assistant", pages::assistant());
    add("privacy", "Privacy", pages::privacy());

    let sidebar = gtk::StackSidebar::builder().stack(&stack).width_request(200).build();
    let layout = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    layout.append(&sidebar);
    layout.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    layout.append(&stack);

    // The application holds the window; `present` finds it through the stack.
    let _window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(format!("{} Settings", product.product.name))
        .default_width(960)
        .default_height(640)
        .child(&layout)
        .build();
    STACK.with(|s| s.replace(stack.downgrade()));
    stack
}

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(APP_ID).build();
    app.add_main_option(
        "page",
        glib::Char::from(b'\0'),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        "Show this page (about, health, network, bluetooth, display, sound, notifications, …)",
        Some("NAME"),
    );
    app.add_main_option(
        "check-sound",
        glib::Char::from(b'\0'),
        glib::OptionFlags::HIDDEN,
        glib::OptionArg::None,
        "Exercise the sound page's calls and print ok or what failed (smoke tests)",
        None,
    );
    // `show-page` is also how the assistant opens a page: it calls
    // org.freedesktop.Application.ActivateAction on org.mados.Settings,
    // which D-Bus activation starts when it is not running.
    let show_page = gio::ActionEntry::builder("show-page")
        .parameter_type(Some(glib::VariantTy::STRING))
        .activate(|app: &gtk::Application, _, param| present(app, param.and_then(|p| p.str())))
        .build();
    app.add_action_entries([show_page]);
    // `--page=NAME` (e.g. from the About launcher) or `MADOS_SETTINGS_PAGE`
    // goes through the same action, so it also reaches a window that is
    // already open in another process.
    app.connect_handle_local_options(|app, options| {
        if options.contains("check-sound") {
            println!("{}", sound::self_check());
            return ControlFlow::Break(glib::ExitCode::SUCCESS);
        }
        let page = options
            .lookup::<String>("page")
            .ok()
            .flatten()
            .or_else(|| std::env::var("MADOS_SETTINGS_PAGE").ok());
        if let Some(page) = page {
            if app.register(gio::Cancellable::NONE).is_ok() {
                app.activate_action("show-page", Some(&page.to_variant()));
                if app.is_remote() {
                    return ControlFlow::Break(glib::ExitCode::SUCCESS);
                }
            }
        }
        ControlFlow::Continue(())
    });
    app.connect_activate(|app| present(app, None));
    app.run()
}
