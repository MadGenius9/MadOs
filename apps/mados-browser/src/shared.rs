//! What all windows of one profile share: the WebKit network session
//! (cookies, cache, site data), the content blocker, page settings, the
//! browser's own records and the downloads list. Normal windows share one;
//! every private window gets its own, kept in memory only.

use crate::blocklist;
use crate::downloads::Downloads;
use crate::profile::Profile;
use gtk::glib;
use mados_core::log_warn;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

pub struct Shared {
    pub private: bool,
    pub profile: RefCell<Profile>,
    pub session: webkit6::NetworkSession,
    pub content: webkit6::UserContentManager,
    pub settings: webkit6::Settings,
    pub downloads: Rc<Downloads>,
    filter_store: Option<webkit6::UserContentFilterStore>,
    /// Pending "save the profile soon" timer.
    save_pending: RefCell<Option<glib::SourceId>>,
}

/// `~/.local/share/mados/browser`.
pub fn data_dir() -> PathBuf {
    glib::user_data_dir().join("mados/browser")
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("mados/browser")
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn page_settings() -> webkit6::Settings {
    let s = webkit6::Settings::new();
    // Developer tools (F12), smooth scrolling, touchpad back/forward swipes.
    s.set_enable_developer_extras(true);
    s.set_enable_smooth_scrolling(true);
    s.set_enable_back_forward_navigation_gestures(true);
    // Pop-ups only from a click, never from a script on its own.
    s.set_javascript_can_open_windows_automatically(false);
    s.set_enable_fullscreen(true);
    s.set_enable_media_stream(true);
    s.set_enable_webrtc(true);
    s
}

impl Shared {
    /// The normal profile (persistent) or a private one.
    pub fn new(private: bool) -> Rc<Self> {
        let (profile, session) = if private {
            (Profile::private(), webkit6::NetworkSession::new_ephemeral())
        } else {
            let data = data_dir();
            let web = data.join("web");
            let cache = cache_dir();
            let session = webkit6::NetworkSession::new(web.to_str(), cache.to_str());
            if let Some(cookies) = session.cookie_manager() {
                cookies.set_persistent_storage(
                    &web.join("cookies.sqlite").to_string_lossy(),
                    webkit6::CookiePersistentStorage::Sqlite,
                );
            }
            (Profile::open(&data), session)
        };
        // Intelligent Tracking Prevention and no third-party cookies: sites
        // cannot follow the user from site to site through embedded content.
        session.set_itp_enabled(true);
        if let Some(cookies) = session.cookie_manager() {
            cookies.set_accept_policy(webkit6::CookieAcceptPolicy::NoThirdParty);
        }
        if let Some(data) = session.website_data_manager() {
            data.set_favicons_enabled(true);
        }
        let filter_store = (!private).then(|| {
            let dir = cache_dir().join("filters");
            let _ = std::fs::create_dir_all(&dir);
            webkit6::UserContentFilterStore::new(&dir.to_string_lossy())
        });
        let downloads = Downloads::new();
        downloads.attach(&session);
        let shared = Rc::new(Self {
            private,
            profile: RefCell::new(profile),
            session,
            content: webkit6::UserContentManager::new(),
            settings: page_settings(),
            downloads,
            filter_store,
            save_pending: RefCell::new(None),
        });
        shared.apply_blocking();
        shared
    }

    /// (Re)builds the tracker blocker from the list and the user's exceptions.
    pub fn apply_blocking(self: &Rc<Self>) {
        self.content.remove_all_filters();
        let (enabled, allowed) = {
            let p = self.profile.borrow();
            (p.settings.block_trackers, p.settings.allowed_sites.clone())
        };
        if !enabled {
            return;
        }
        let rules = glib::Bytes::from_owned(blocklist::rules_json(&allowed).into_bytes());
        let content = self.content.clone();
        let done = move |r: Result<webkit6::UserContentFilter, glib::Error>| match r {
            Ok(filter) => content.add_filter(&filter),
            Err(e) => log_warn!("tracker blocking unavailable: {e}"),
        };
        match &self.filter_store {
            Some(store) => store.save(blocklist::FILTER_ID, &rules, None::<&gtk::gio::Cancellable>, done),
            // Private windows: compiled into a throwaway store.
            None => {
                let dir = std::env::temp_dir().join(format!("mados-browser-filters-{}", std::process::id()));
                let _ = std::fs::create_dir_all(&dir);
                webkit6::UserContentFilterStore::new(&dir.to_string_lossy()).save(
                    blocklist::FILTER_ID,
                    &rules,
                    None::<&gtk::gio::Cancellable>,
                    done,
                );
            }
        }
    }

    /// A new page view of this profile.
    pub fn web_view(&self, related: Option<&webkit6::WebView>) -> webkit6::WebView {
        let b = webkit6::WebView::builder()
            .network_session(&self.session)
            .user_content_manager(&self.content)
            .settings(&self.settings);
        match related {
            Some(r) => b.related_view(r).build(),
            None => b.build(),
        }
    }

    /// Saves the profile a moment later (many changes arrive together).
    pub fn save_soon(self: &Rc<Self>) {
        if self.private || self.save_pending.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_seconds_local_once(2, move || {
            if let Some(me) = me.upgrade() {
                me.save_pending.borrow_mut().take();
                me.save_now();
            }
        });
        *self.save_pending.borrow_mut() = Some(id);
    }

    pub fn save_now(&self) {
        if let Err(e) = self.profile.borrow_mut().save() {
            log_warn!("could not save browser history and bookmarks: {e}");
        }
    }

    /// Forgets history and every site's cookies, cache and storage.
    pub fn clear_browsing_data(self: &Rc<Self>, done: impl FnOnce(Result<(), String>) + 'static) {
        self.profile.borrow_mut().clear_history();
        self.save_now();
        let Some(data) = self.session.website_data_manager() else {
            done(Err("site data is not available".into()));
            return;
        };
        let (tx, rx) = async_channel::bounded(1);
        data.clear(
            webkit6::WebsiteDataTypes::ALL,
            glib::TimeSpan::from_seconds(0),
            None::<&gtk::gio::Cancellable>,
            move |r| {
                let _ = tx.send_blocking(r.map_err(|e| e.to_string()));
            },
        );
        glib::spawn_future_local(async move {
            done(rx.recv().await.unwrap_or_else(|_| Err("cancelled".into())));
        });
    }
}
