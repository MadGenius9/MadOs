//! The browser's own records: history, bookmarks, open tabs and settings,
//! kept as JSON files (each with a `schema` field) in
//! `~/.local/share/mados/browser/`. A private window uses a profile without
//! a directory: nothing it does is written anywhere.
//!
//! Cookies, caches and site storage are WebKit's own and live next to these
//! files (`web/`); this module never reads them.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SCHEMA: u32 = 1;
/// History beyond this many addresses forgets the least recently visited.
pub const HISTORY_MAX: usize = 10_000;
const HISTORY_FILE: &str = "history.json";
const BOOKMARKS_FILE: &str = "bookmarks.json";
const SESSION_FILE: &str = "session.json";
const SETTINGS_FILE: &str = "settings.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix seconds.
    pub last_visit: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
    pub added: u64,
}

/// The browser's settings (Menu → settings switches).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema: u32,
    /// Block known ad and tracker servers (crate::blocklist).
    pub block_trackers: bool,
    /// Sites (host names) where blocking is turned off by the user.
    pub allowed_sites: Vec<String>,
    /// Reopen the last session's tabs at start.
    pub restore_tabs: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            block_trackers: true,
            allowed_sites: Vec::new(),
            restore_tabs: true,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct HistoryFile {
    schema: u32,
    entries: Vec<HistoryEntry>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BookmarksFile {
    schema: u32,
    bookmarks: Vec<Bookmark>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub schema: u32,
    pub tabs: Vec<String>,
    pub active: usize,
}

/// One row of the address bar's suggestions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub bookmarked: bool,
}

#[derive(Debug, Default)]
pub struct Profile {
    /// None: a private profile, kept in memory only.
    dir: Option<PathBuf>,
    history: Vec<HistoryEntry>,
    bookmarks: Vec<Bookmark>,
    pub settings: Settings,
    dirty: bool,
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Writes atomically (temporary file + rename) with owner-only permissions.
fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(serde_json::to_string(value)?.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Only web pages are remembered (not local files, not error pages).
pub fn rememberable(url: &str) -> bool {
    mados_core::web::is_web_url(url) && url.len() <= 4096
}

impl Profile {
    /// Loads the profile in `dir` (created when missing).
    pub fn open(dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(dir);
        let history: HistoryFile = read_json(&dir.join(HISTORY_FILE));
        let bookmarks: BookmarksFile = read_json(&dir.join(BOOKMARKS_FILE));
        let mut settings: Settings = read_json(&dir.join(SETTINGS_FILE));
        settings.schema = SCHEMA;
        Self {
            dir: Some(dir.to_path_buf()),
            history: history.entries,
            bookmarks: bookmarks.bookmarks,
            settings,
            dirty: false,
        }
    }

    /// A private profile: starts empty, never written.
    pub fn private() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn is_private(&self) -> bool {
        self.dir.is_none()
    }

    pub fn record_visit(&mut self, url: &str, title: &str, now: u64) {
        if !rememberable(url) {
            return;
        }
        match self.history.iter_mut().find(|e| e.url == url) {
            Some(e) => {
                e.visits = e.visits.saturating_add(1);
                e.last_visit = now;
                if !title.is_empty() {
                    e.title = title.to_string();
                }
            }
            None => self.history.push(HistoryEntry {
                url: url.to_string(),
                title: title.to_string(),
                visits: 1,
                last_visit: now,
            }),
        }
        if self.history.len() > HISTORY_MAX {
            self.history.sort_by_key(|e| std::cmp::Reverse(e.last_visit));
            self.history.truncate(HISTORY_MAX);
        }
        self.dirty = true;
    }

    /// A page's title arrived after its visit was recorded.
    pub fn set_title(&mut self, url: &str, title: &str) {
        if title.is_empty() {
            return;
        }
        if let Some(e) = self.history.iter_mut().find(|e| e.url == url) {
            if e.title != title {
                e.title = title.to_string();
                self.dirty = true;
            }
        }
    }

    #[cfg(test)]
    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.dirty = true;
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// Adds or removes a bookmark; returns whether `url` is bookmarked now.
    pub fn toggle_bookmark(&mut self, url: &str, title: &str, now: u64) -> bool {
        self.dirty = true;
        if let Some(i) = self.bookmarks.iter().position(|b| b.url == url) {
            self.bookmarks.remove(i);
            return false;
        }
        if !rememberable(url) {
            return false;
        }
        self.bookmarks.push(Bookmark {
            url: url.to_string(),
            title: if title.is_empty() {
                mados_core::web::display_host(url)
            } else {
                title.to_string()
            },
            added: now,
        });
        true
    }

    /// Turns tracker blocking off (`allowed = true`) or back on for `host`.
    pub fn set_site_allowed(&mut self, host: &str, allowed: bool) {
        let host = host.trim().to_ascii_lowercase();
        if host.is_empty() {
            return;
        }
        self.settings.allowed_sites.retain(|h| *h != host);
        if allowed {
            self.settings.allowed_sites.push(host);
        }
        self.dirty = true;
    }

    pub fn site_allowed(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        self.settings
            .allowed_sites
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// "Frecency": visits, weighted towards recent ones.
    fn score(e: &HistoryEntry, now: u64) -> f64 {
        let days = now.saturating_sub(e.last_visit) as f64 / 86_400.0;
        let recency = if days < 1.0 {
            4.0
        } else if days < 7.0 {
            2.0
        } else if days < 30.0 {
            1.0
        } else {
            0.4
        };
        f64::from(e.visits.min(1000)) * recency
    }

    /// Bookmarks and history matching every word of `query` (in the address
    /// or the title), best first; bookmarks before history.
    pub fn suggestions(&self, query: &str, now: u64, limit: usize) -> Vec<Suggestion> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let hit = |url: &str, title: &str| {
            let (u, t) = (url.to_lowercase(), title.to_lowercase());
            words.iter().all(|w| u.contains(w.as_str()) || t.contains(w.as_str()))
        };
        let mut out: Vec<(f64, Suggestion)> = Vec::new();
        for b in self.bookmarks.iter().filter(|b| hit(&b.url, &b.title)) {
            let visits = self
                .history
                .iter()
                .find(|e| e.url == b.url)
                .map_or(0.0, |e| Self::score(e, now));
            out.push((
                1_000_000.0 + visits,
                Suggestion {
                    url: b.url.clone(),
                    title: b.title.clone(),
                    bookmarked: true,
                },
            ));
        }
        for e in self.history.iter().filter(|e| hit(&e.url, &e.title)) {
            if self.is_bookmarked(&e.url) {
                continue;
            }
            // Addresses that start with what was typed come first.
            let host = mados_core::web::display_host(&e.url);
            let prefix = if host.starts_with(&words[0]) { 10_000.0 } else { 0.0 };
            out.push((
                prefix + Self::score(e, now),
                Suggestion {
                    url: e.url.clone(),
                    title: e.title.clone(),
                    bookmarked: false,
                },
            ));
        }
        out.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.into_iter().take(limit).map(|(_, s)| s).collect()
    }

    /// Most visited pages for the new-tab page, one per site.
    pub fn top_sites(&self, now: u64, limit: usize) -> Vec<Suggestion> {
        let mut entries: Vec<&HistoryEntry> = self.history.iter().collect();
        entries.sort_by(|a, b| Self::score(b, now).total_cmp(&Self::score(a, now)));
        let mut hosts = Vec::new();
        let mut out = Vec::new();
        for e in entries {
            let host = mados_core::web::display_host(&e.url);
            if hosts.contains(&host) {
                continue;
            }
            hosts.push(host);
            out.push(Suggestion {
                url: e.url.clone(),
                title: e.title.clone(),
                bookmarked: self.is_bookmarked(&e.url),
            });
            if out.len() == limit {
                break;
            }
        }
        out
    }

    /// Writes history, bookmarks and settings when something changed.
    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        std::fs::create_dir_all(dir)?;
        write_json(
            &dir.join(HISTORY_FILE),
            &HistoryFile {
                schema: SCHEMA,
                entries: self.history.clone(),
            },
        )?;
        write_json(
            &dir.join(BOOKMARKS_FILE),
            &BookmarksFile {
                schema: SCHEMA,
                bookmarks: self.bookmarks.clone(),
            },
        )?;
        write_json(&dir.join(SETTINGS_FILE), &self.settings)?;
        self.dirty = false;
        Ok(())
    }

    pub fn load_session(&self) -> Option<Session> {
        let dir = self.dir.as_ref()?;
        let s: Session = read_json(&dir.join(SESSION_FILE));
        let tabs: Vec<String> = s.tabs.into_iter().filter(|u| rememberable(u)).take(100).collect();
        if tabs.is_empty() {
            return None;
        }
        let active = s.active.min(tabs.len() - 1);
        Some(Session {
            schema: SCHEMA,
            tabs,
            active,
        })
    }

    pub fn save_session(&self, tabs: &[String], active: usize) -> std::io::Result<()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        std::fs::create_dir_all(dir)?;
        let tabs: Vec<String> = tabs.iter().filter(|u| rememberable(u)).cloned().collect();
        write_json(
            &dir.join(SESSION_FILE),
            &Session {
                schema: SCHEMA,
                active: active.min(tabs.len().saturating_sub(1)),
                tabs,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;

    #[test]
    fn history_bookmarks_and_suggestions() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = Profile::open(dir.path());
        let now = 100 * DAY;
        p.record_visit("https://example.com/", "Example Domain", now);
        p.record_visit("https://example.com/", "", now);
        p.record_visit("https://news.example.org/rust", "Rust news", now - 40 * DAY);
        p.record_visit("https://docs.rs/serde", "serde - Rust", now);
        p.record_visit("file:///etc/passwd", "secret", now);
        p.record_visit("about:blank", "", now);
        assert_eq!(p.history().len(), 3);
        assert_eq!(p.history()[0].visits, 2);
        assert_eq!(p.history()[0].title, "Example Domain");

        assert!(p.toggle_bookmark("https://docs.rs/serde", "serde - Rust", now));
        assert!(p.is_bookmarked("https://docs.rs/serde"));
        assert!(
            !p.toggle_bookmark("file:///x", "x", now),
            "local files are not bookmarked"
        );

        let s = p.suggestions("rust", now, 5);
        assert_eq!(s.len(), 2);
        assert!(s[0].bookmarked, "bookmarks first: {s:?}");
        assert_eq!(s[1].url, "https://news.example.org/rust");
        assert_eq!(p.suggestions("exa", now, 5)[0].url, "https://example.com/");
        assert_eq!(p.suggestions("example domain", now, 5).len(), 1);
        assert!(p.suggestions("", now, 5).is_empty());

        let top = p.top_sites(now, 8);
        assert_eq!(top[0].url, "https://example.com/");

        // Saved and loaded again; the session keeps only web pages.
        p.save().unwrap();
        p.save_session(
            &[
                "https://example.com/".into(),
                "file:///etc/passwd".into(),
                "https://docs.rs/serde".into(),
            ],
            2,
        )
        .unwrap();
        let q = Profile::open(dir.path());
        assert_eq!(q.history().len(), 3);
        assert_eq!(q.bookmarks().len(), 1);
        let s = q.load_session().unwrap();
        assert_eq!(s.tabs, vec!["https://example.com/", "https://docs.rs/serde"]);
        assert_eq!(s.active, 1);
        let mode = std::fs::metadata(dir.path().join(HISTORY_FILE)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);

        // Toggling removes; clearing history keeps bookmarks.
        let mut q = q;
        assert!(!q.toggle_bookmark("https://docs.rs/serde", "", now));
        q.clear_history();
        assert!(q.history().is_empty());
    }

    #[test]
    fn private_profiles_write_nothing() {
        let mut p = Profile::private();
        p.record_visit("https://example.com/", "x", 1);
        p.toggle_bookmark("https://example.com/", "x", 1);
        assert!(p.save().is_ok());
        assert!(p.save_session(&["https://example.com/".into()], 0).is_ok());
        assert_eq!(p.load_session(), None);
        assert!(p.is_private());
    }

    #[test]
    fn history_is_capped() {
        let mut p = Profile::private();
        for i in 0..(HISTORY_MAX + 10) {
            p.record_visit(&format!("https://example.com/{i}"), "", i as u64);
        }
        assert_eq!(p.history().len(), HISTORY_MAX);
        assert!(
            p.history().iter().all(|e| e.last_visit >= 10),
            "the oldest are forgotten"
        );
    }

    #[test]
    fn site_exceptions() {
        let mut p = Profile::private();
        p.set_site_allowed("News.Example.com", true);
        assert!(p.site_allowed("news.example.com"));
        assert!(p.site_allowed("www.news.example.com"));
        assert!(!p.site_allowed("example.com"));
        assert!(!p.site_allowed("badnews.example.com"));
        p.set_site_allowed("news.example.com", false);
        assert!(!p.site_allowed("news.example.com"));
    }

    #[test]
    fn broken_files_start_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(HISTORY_FILE), "{not json").unwrap();
        let p = Profile::open(dir.path());
        assert!(p.history().is_empty());
        assert!(p.settings.block_trackers);
    }
}
