//! `mados-browser --self-test`: proves in a running session that the engine
//! works (VM smoke test, `browser_engine` in the session check): a page is
//! loaded in a private view, its script runs in the sandboxed web process,
//! and the tracker blocker compiles. Prints `ok` or what failed.

use crate::blocklist;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use webkit6::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(90);
const PAGE: &str = "<!DOCTYPE html><html><head><title>loading</title></head>\
<body><p>self test</p><script>document.title = 'ready-' + (40 + 2);</script></body></html>";

pub fn run() -> glib::ExitCode {
    let app = gtk::Application::builder()
        .application_id("org.mados.Browser.SelfTest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let result: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let r = result.clone();
    app.connect_activate(move |app| {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .default_width(400)
            .default_height(300)
            .title("Browser self test")
            .build();
        let session = webkit6::NetworkSession::new_ephemeral();
        let view = webkit6::WebView::builder().network_session(&session).build();
        window.set_child(Some(&view));
        window.present();

        let finish = {
            let r = r.clone();
            let app = app.clone();
            let window = window.clone();
            Rc::new(move |outcome: String| {
                if r.borrow().is_none() {
                    *r.borrow_mut() = Some(outcome);
                    window.close();
                    app.quit();
                }
            })
        };
        let f = finish.clone();
        glib::timeout_add_local_once(TIMEOUT, move || f("failed: timed out".into()));

        // 1. The tracker blocker compiles.
        let dir = std::env::temp_dir().join(format!("mados-browser-selftest-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let store = webkit6::UserContentFilterStore::new(&dir.to_string_lossy());
        let rules = glib::Bytes::from_owned(blocklist::rules_json(&[]).into_bytes());
        let f = finish.clone();
        let v = view.clone();
        store.save(blocklist::FILTER_ID, &rules, None::<&gio::Cancellable>, move |res| {
            let _ = std::fs::remove_dir_all(&dir);
            if let Err(e) = res {
                f(format!("failed: tracker blocker: {e}"));
                return;
            }
            // 2. A page loads and its script runs.
            let f2 = f.clone();
            v.connect_load_changed(move |v, event| {
                if event != webkit6::LoadEvent::Finished {
                    return;
                }
                let f3 = f2.clone();
                v.evaluate_javascript(
                    "document.title",
                    None,
                    None,
                    None::<&gio::Cancellable>,
                    move |res| match res {
                        Ok(t) if t.to_str() == "ready-42" => f3("ok".into()),
                        Ok(t) => f3(format!(
                            "failed: page script did not run (title {:?})",
                            t.to_str().to_string()
                        )),
                        Err(e) => f3(format!("failed: script: {e}")),
                    },
                );
            });
            let f2 = f.clone();
            v.connect_load_failed(move |_, _, _, e| {
                f2(format!("failed: load: {e}"));
                true
            });
            let f2 = f.clone();
            v.connect_web_process_terminated(move |_, reason| f2(format!("failed: web process ended ({reason:?})")));
            v.load_html(PAGE, Some("https://selftest.invalid/"));
        });
    });
    app.run_with_args(&["mados-browser"]);
    let outcome = result.borrow().clone().unwrap_or_else(|| "failed: no result".into());
    println!("{outcome}");
    if outcome == "ok" {
        glib::ExitCode::SUCCESS
    } else {
        glib::ExitCode::FAILURE
    }
}
