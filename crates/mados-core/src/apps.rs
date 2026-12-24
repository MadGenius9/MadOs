//! Installed applications, from freedesktop desktop entries.
//!
//! Sources: the system (`/usr/share/applications`, part of the OS image),
//! system-wide Flatpaks (`/var/lib/flatpak/exports/share/applications`) and
//! per-user Flatpaks (`~/.local/share/flatpak/exports/share/applications`).
//! Entries with `NoDisplay=true`, `Hidden=true` or a non-Application type are
//! not apps a user launches and are skipped.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppSource {
    /// Part of the OS image.
    System,
    /// Flatpak installed for all users.
    FlatpakSystem,
    /// Flatpak installed for the current user.
    FlatpakUser,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AppEntry {
    /// Desktop file id without `.desktop`, e.g. `org.mozilla.firefox`.
    pub id: String,
    pub name: String,
    pub source: AppSource,
    /// What kind of app it is, e.g. "Web Browser".
    #[serde(default)]
    pub generic_name: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// The parts of a desktop entry a person knows an app by.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesktopEntry {
    pub name: String,
    pub generic_name: Option<String>,
    pub keywords: Vec<String>,
}

/// Parses the `[Desktop Entry]` group; `None` unless this is a visible
/// application.
pub fn parse_desktop_entry(text: &str) -> Option<DesktopEntry> {
    let mut in_entry = false;
    let mut name = None;
    let mut generic_name = None;
    let mut keywords = Vec::new();
    let mut is_app = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        match (k.trim(), v.trim()) {
            ("Type", t) => is_app = t == "Application",
            ("NoDisplay", "true") | ("Hidden", "true") => return None,
            ("Name", n) if name.is_none() => name = Some(n.to_string()),
            ("GenericName", n) if !n.is_empty() => generic_name = Some(n.to_string()),
            ("Keywords", k) => {
                keywords = k
                    .split(';')
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            _ => {}
        }
    }
    let name = name.filter(|n| is_app && !n.is_empty())?;
    Some(DesktopEntry {
        name,
        generic_name,
        keywords,
    })
}

fn scan(dir: &Path, source: AppSource, out: &mut Vec<AppEntry>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.filter_map(|e| e.ok()) {
        let path = e.path();
        let Some(id) = path
            .file_name()
            .and_then(|f| f.to_str())
            .and_then(|f| f.strip_suffix(".desktop"))
        else {
            continue;
        };
        if let Some(entry) = std::fs::read_to_string(&path)
            .ok()
            .as_deref()
            .and_then(parse_desktop_entry)
        {
            out.push(AppEntry {
                id: id.to_string(),
                name: entry.name,
                source,
                generic_name: entry.generic_name,
                keywords: entry.keywords,
            });
        }
    }
}

/// Installed apps under `root` (normally `/`) and the user's `home`.
/// A Flatpak overrides a system entry with the same id; user overrides system.
pub fn installed(root: &Path, home: Option<&Path>) -> Vec<AppEntry> {
    let mut all = Vec::new();
    scan(&root.join("usr/share/applications"), AppSource::System, &mut all);
    scan(
        &root.join("var/lib/flatpak/exports/share/applications"),
        AppSource::FlatpakSystem,
        &mut all,
    );
    if let Some(h) = home {
        scan(
            &h.join(".local/share/flatpak/exports/share/applications"),
            AppSource::FlatpakUser,
            &mut all,
        );
    }
    // Later sources win for the same id.
    let mut by_id: std::collections::BTreeMap<String, AppEntry> = Default::default();
    for app in all {
        by_id.insert(app.id.clone(), app);
    }
    let mut apps: Vec<AppEntry> = by_id.into_values().collect();
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
    apps
}

/// Lowercase words of `text` ("OBS Studio" → obs, studio).
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// How well an app called `name` with desktop or Flatpak id `id` fits what
/// the user typed: 0 = exactly its name or id, higher = looser; `None` = no.
pub fn name_match(id: &str, name: &str, query: &str) -> Option<u32> {
    let (q, n) = (words(query), words(name));
    if q.is_empty() {
        return None;
    }
    if id.eq_ignore_ascii_case(query.trim()) || q == n {
        return Some(0);
    }
    // org.videolan.VLC is what "vlc" means, whatever its display name.
    if id.rsplit('.').next().is_some_and(|last| words(last) == q) {
        return Some(1);
    }
    if q.iter().all(|w| n.contains(w)) {
        return Some(3);
    }
    let (q, n) = (q.concat(), n.concat());
    (q.chars().count() >= 3 && n.starts_with(&q)).then_some(5)
}

/// The installed apps `query` may mean: only the best-fitting ones, by name,
/// then by what kind of app it is ("text editor") or its keywords ("files").
/// When several fit equally well and one is the system's own, that one wins.
pub fn find<'a>(apps: &'a [AppEntry], query: &str) -> Vec<&'a AppEntry> {
    let q = words(query);
    let fit = |a: &AppEntry| {
        name_match(&a.id, &a.name, query)
            .or_else(|| a.generic_name.as_deref().filter(|g| words(g) == q).map(|_| 4))
            .or_else(|| a.keywords.iter().any(|k| words(k) == q).then_some(6))
    };
    if q.is_empty() {
        return Vec::new();
    }
    let ranked: Vec<(u32, &AppEntry)> = apps.iter().filter_map(|a| Some((fit(a)?, a))).collect();
    let Some(best) = ranked.iter().map(|(r, _)| *r).min() else {
        return Vec::new();
    };
    let found: Vec<&AppEntry> = ranked.into_iter().filter(|(r, _)| *r == best).map(|(_, a)| a).collect();
    match found.iter().find(|a| a.id.starts_with("org.mados.")) {
        Some(own) if best > 1 => vec![own],
        _ => found,
    }
}

/// The running user's home directory, if known.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_parsing() {
        assert_eq!(
            parse_desktop_entry(
                "[Desktop Entry]\nType=Application\nName=Files\nName[de]=Dateien\nGenericName=File Manager\nKeywords=files;Explorer;\n"
            ),
            Some(DesktopEntry {
                name: "Files".into(),
                generic_name: Some("File Manager".into()),
                keywords: vec!["files".into(), "Explorer".into()],
            })
        );
        assert_eq!(
            parse_desktop_entry("[Desktop Entry]\nType=Application\nName=X\nNoDisplay=true\n"),
            None
        );
        assert_eq!(parse_desktop_entry("[Desktop Entry]\nType=Link\nName=Web\n"), None);
        assert_eq!(
            parse_desktop_entry(
                "[Desktop Action new]\nName=New Window\n[Desktop Entry]\nName=Browser\nType=Application\n"
            )
            .map(|e| e.name),
            Some("Browser".into()),
            "names in other groups are ignored"
        );
    }

    #[test]
    fn finds_apps_the_way_people_name_them() {
        let app = |id: &str, name: &str, generic: &str, keywords: &[&str]| AppEntry {
            id: id.into(),
            name: name.into(),
            source: AppSource::System,
            generic_name: (!generic.is_empty()).then(|| generic.into()),
            keywords: keywords.iter().map(|k| k.to_string()).collect(),
        };
        let apps = [
            app("org.kde.dolphin", "Dolphin", "File Manager", &["files", "Explorer"]),
            app("org.kde.konsole", "Konsole", "Terminal", &["command prompt"]),
            app("org.mozilla.firefox", "Firefox", "Web Browser", &["browser"]),
            app("org.mados.Browser", "Own Browser", "Web Browser", &[]),
            app("org.videolan.VLC", "VLC media player", "", &[]),
            app("com.valvesoftware.Steam", "Steam", "", &[]),
            app("com.valvesoftware.SteamLink", "Steam Link", "", &[]),
            app("org.kde.a", "Text Editor A", "Text Editor", &[]),
            app("org.kde.b", "Writer B", "Text Editor", &[]),
        ];
        let ids = |q: &str| find(&apps, q).iter().map(|a| a.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids("Steam"), ["com.valvesoftware.Steam"], "exact name beats Steam Link");
        assert_eq!(ids("steam link"), ["com.valvesoftware.SteamLink"]);
        assert_eq!(ids("vlc"), ["org.videolan.VLC"]);
        assert_eq!(ids("fire"), ["org.mozilla.firefox"]);
        assert_eq!(ids("files"), ["org.kde.dolphin"]);
        assert_eq!(ids("terminal"), ["org.kde.konsole"]);
        assert_eq!(ids("command prompt"), ["org.kde.konsole"]);
        assert_eq!(ids("web browser"), ["org.mados.Browser"], "a tie goes to our own");
        assert_eq!(ids("browser"), ["org.mados.Browser"]);
        assert_eq!(ids("org.mozilla.firefox"), ["org.mozilla.firefox"]);
        for none in ["", "  ", "st", "discord", "../../etc/passwd"] {
            assert!(ids(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn sources_and_overrides() {
        let d = tempfile::tempdir().unwrap();
        let w = |rel: &str, body: &str| {
            let p = d.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        let app = |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\n");
        w("root/usr/share/applications/org.kde.konsole.desktop", &app("Konsole"));
        w(
            "root/usr/share/applications/org.mozilla.firefox.desktop",
            &app("Firefox (system)"),
        );
        w(
            "root/usr/share/applications/hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=H\nNoDisplay=true\n",
        );
        w(
            "root/var/lib/flatpak/exports/share/applications/org.mozilla.firefox.desktop",
            &app("Firefox"),
        );
        w(
            "home/.local/share/flatpak/exports/share/applications/com.example.Notes.desktop",
            &app("notes"),
        );
        let apps = installed(&d.path().join("root"), Some(&d.path().join("home")));
        let got: Vec<(&str, AppSource)> = apps.iter().map(|a| (a.name.as_str(), a.source)).collect();
        assert_eq!(
            got,
            [
                ("Firefox", AppSource::FlatpakSystem),
                ("Konsole", AppSource::System),
                ("notes", AppSource::FlatpakUser)
            ]
        );
        assert!(installed(Path::new("/nonexistent"), None).is_empty());
    }
}
