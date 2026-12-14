//! Free up space: find what can be deleted safely, say how much it frees,
//! and delete only what the user agreed to.
//!
//! Shared by Settings → Storage and the assistant (mados-ai), like the
//! health check. Everything that can be cleaned is a closed set of [`Item`]s,
//! never a path or a command:
//!
//! | Item | What | Who deletes it |
//! |---|---|---|
//! | trash | the user's trash (`$XDG_DATA_HOME/Trash`) | the user's own process |
//! | thumbnails | picture previews (`$XDG_CACHE_HOME/thumbnails`), made again when needed | the user's own process |
//! | old_cache | app cache files not used for [`CACHE_AGE_DAYS`] days (`$XDG_CACHE_HOME`, Flatpak apps' `~/.var/app/*/cache`) | the user's own process |
//! | system_logs | archived system journal files older than [`LOG_AGE_DAYS`] days | mados-daemon, `journalctl --vacuum-time` |
//! | crash_reports | saved crash dumps (`/var/lib/systemd/coredump`) | mados-daemon |
//! | unused_runtimes | Flatpak runtimes no installed app needs | mados-daemon, `flatpak uninstall --unused` |
//!
//! The previous system version (the bootc rollback deployment) is never
//! cleaned: it is what makes undoing an update possible. The report says so
//! in [`Report::kept`].
//!
//! User items need no privileges. System items go through
//! `org.mados.System1.FreeUpSpace`, which authorizes the caller with polkit
//! (`org.mados.system.cleanup`, administrator).

use mados_core::sysinfo::format_bytes;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use zbus::Connection;

pub const CLEANUP_SCHEMA: u32 = 1;
/// App cache files untouched (neither read nor changed) for this long are old.
pub const CACHE_AGE_DAYS: u64 = 30;
/// System logs from the last two weeks are kept for troubleshooting.
pub const LOG_AGE_DAYS: u64 = 14;

/// Something that can be cleaned. Closed set: never a path or a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    Trash,
    Thumbnails,
    OldCache,
    SystemLogs,
    CrashReports,
    UnusedRuntimes,
}

impl Item {
    pub const ALL: [Item; 6] = [
        Item::Trash,
        Item::Thumbnails,
        Item::OldCache,
        Item::SystemLogs,
        Item::CrashReports,
        Item::UnusedRuntimes,
    ];
    pub const USER: [Item; 3] = [Item::Trash, Item::Thumbnails, Item::OldCache];
    pub const SYSTEM: [Item; 3] = [Item::SystemLogs, Item::CrashReports, Item::UnusedRuntimes];

    /// Wire name (`org.mados.System1.FreeUpSpace` arguments, intents).
    pub fn id(self) -> &'static str {
        match self {
            Item::Trash => "trash",
            Item::Thumbnails => "thumbnails",
            Item::OldCache => "old_cache",
            Item::SystemLogs => "system_logs",
            Item::CrashReports => "crash_reports",
            Item::UnusedRuntimes => "unused_runtimes",
        }
    }

    pub fn from_id(id: &str) -> Option<Item> {
        Item::ALL.into_iter().find(|i| i.id() == id)
    }

    /// Cleaned by mados-daemon (administrator) rather than as the user.
    pub fn is_system(self) -> bool {
        Item::SYSTEM.contains(&self)
    }

    pub fn title(self) -> &'static str {
        match self {
            Item::Trash => "Trash",
            Item::Thumbnails => "Picture previews",
            Item::OldCache => "Old app cache files",
            Item::SystemLogs => "Old system logs",
            Item::CrashReports => "Crash reports",
            Item::UnusedRuntimes => "Unused app runtimes",
        }
    }

    /// What it is and why deleting it is safe, in plain English.
    pub fn description(self) -> String {
        match self {
            Item::Trash => "Files you deleted. Emptying the trash removes them for good.".into(),
            Item::Thumbnails => {
                "Small previews of your pictures and videos. They are made again when you open a folder.".into()
            }
            Item::OldCache => format!(
                "Temporary files apps saved to work faster but haven't used in {CACHE_AGE_DAYS} days. Apps make them again if needed."
            ),
            Item::SystemLogs => format!(
                "System logs older than {} weeks. The last {} weeks are kept for troubleshooting.",
                LOG_AGE_DAYS / 7,
                LOG_AGE_DAYS / 7
            ),
            Item::CrashReports => "Memory dumps saved when an app crashed. Only useful for reporting a bug.".into(),
            Item::UnusedRuntimes => {
                "Shared parts of Flatpak apps that no installed app needs any more, for example after removing an app."
                    .into()
            }
        }
    }

    /// Verb phrase for a question: "empty the trash".
    pub fn action(self) -> &'static str {
        match self {
            Item::Trash => "empty the trash",
            Item::Thumbnails => "delete picture previews",
            Item::OldCache => "delete old app cache files",
            Item::SystemLogs => "delete old system logs",
            Item::CrashReports => "delete crash reports",
            Item::UnusedRuntimes => "remove unused app runtimes",
        }
    }
}

/// How much one item would free.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Entry {
    pub item: Item,
    /// Disk space it uses (allocated blocks), in bytes.
    pub bytes: u64,
    /// Files (or runtimes) it holds.
    pub count: u64,
    /// Names worth showing (unused runtimes), at most a few.
    #[serde(default)]
    pub names: Vec<String>,
    /// Why it could not be looked at; then `bytes` is 0.
    #[serde(default)]
    pub problem: Option<String>,
}

impl Entry {
    pub fn new(item: Item) -> Self {
        Self {
            item,
            bytes: 0,
            count: 0,
            names: Vec::new(),
            problem: None,
        }
    }

    pub fn failed(item: Item, problem: impl Into<String>) -> Self {
        Self {
            problem: Some(problem.into()),
            ..Self::new(item)
        }
    }

    /// "1.2 GiB, 340 files" / "Nothing to clean" / the problem.
    pub fn describe(&self) -> String {
        if let Some(p) = &self.problem {
            return format!("Couldn't check: {p}");
        }
        if self.count == 0 {
            return "Nothing to clean".into();
        }
        let what = match self.item {
            Item::UnusedRuntimes => plural(self.count, "runtime", "runtimes"),
            Item::SystemLogs => plural(self.count, "log file", "log files"),
            Item::CrashReports => plural(self.count, "report", "reports"),
            _ => plural(self.count, "file", "files"),
        };
        format!("{} · {what}", format_bytes(self.bytes))
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What can be cleaned now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Report {
    pub schema: u32,
    /// In [`Item::ALL`] order.
    pub entries: Vec<Entry>,
    /// Things deliberately kept, in plain English ("The previous system
    /// version … is kept so you can undo an update.").
    #[serde(default)]
    pub kept: Vec<String>,
}

impl Report {
    pub fn entry(&self, item: Item) -> Option<&Entry> {
        self.entries.iter().find(|e| e.item == item)
    }

    /// Items with something to clean.
    pub fn cleanable(&self) -> Vec<Item> {
        self.entries
            .iter()
            .filter(|e| e.problem.is_none() && e.count > 0)
            .map(|e| e.item)
            .collect()
    }

    pub fn total(&self, items: &[Item]) -> u64 {
        self.entries
            .iter()
            .filter(|e| items.contains(&e.item))
            .map(|e| e.bytes)
            .sum()
    }

    /// The assistant's answer to "how much space can I free?".
    pub fn summary(&self) -> String {
        let items = self.cleanable();
        let mut lines = if items.is_empty() {
            vec!["There's nothing to clean up right now: the trash is empty and there are no old caches, logs or unused runtimes.".to_string()]
        } else {
            // One sentence: the Ask bar shows a few lines.
            let parts: Vec<String> = self
                .entries
                .iter()
                .filter(|e| items.contains(&e.item))
                .map(|e| format!("{} ({})", e.item.title().to_lowercase(), format_bytes(e.bytes)))
                .collect();
            vec![format!(
                "I can safely free {}: {}.",
                format_bytes(self.total(&items)),
                join_and(&parts)
            )]
        };
        let unknown: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.problem.is_some())
            .map(|e| e.item.title())
            .collect();
        if !unknown.is_empty() {
            lines.push(format!("I couldn't check: {}.", unknown.join(", ")));
        }
        lines.extend(self.kept.iter().cloned());
        lines.join(" ")
    }

    /// Question asked before cleaning `items`, or None when they hold nothing.
    pub fn question(&self, items: &[Item]) -> Option<String> {
        let chosen: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| items.contains(&e.item) && e.problem.is_none() && e.count > 0)
            .collect();
        if chosen.is_empty() {
            return None;
        }
        let total: u64 = chosen.iter().map(|e| e.bytes).sum();
        let actions: Vec<String> = chosen
            .iter()
            .map(|e| format!("{} ({})", e.item.action(), format_bytes(e.bytes)))
            .collect();
        let mut q = format!("Free up {}? This will {}.", format_bytes(total), join_and(&actions));
        if chosen.iter().any(|e| e.item == Item::Trash) {
            q.push_str(" Files in the trash can't be brought back.");
        }
        if chosen.iter().any(|e| e.item.is_system()) {
            q.push_str(" Cleaning system files needs an administrator password.");
        }
        q.push_str(" Your documents and apps are not touched.");
        Some(q)
    }
}

pub fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a cleanup did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Outcome {
    pub schema: u32,
    /// Bytes freed per item.
    pub freed: Vec<(Item, u64)>,
    /// Items that failed (or were refused), with the reason.
    pub failed: Vec<(Item, String)>,
}

impl Outcome {
    pub fn total(&self) -> u64 {
        self.freed.iter().map(|(_, b)| b).sum()
    }

    pub fn merge(&mut self, other: Outcome) {
        self.freed.extend(other.freed);
        self.failed.extend(other.failed);
    }

    /// "Freed 1.2 GiB." plus what failed.
    pub fn message(&self) -> String {
        let mut s = if self.freed.is_empty() {
            String::new()
        } else {
            let done: Vec<String> = self.freed.iter().map(|(i, _)| i.title().to_lowercase()).collect();
            format!("Freed {} ({}).", format_bytes(self.total()), join_and(&done))
        };
        for (item, why) in &self.failed {
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&format!("{} not cleaned: {why}", item.title()));
            if !s.ends_with('.') {
                s.push('.');
            }
        }
        if s.is_empty() {
            s = "Nothing needed cleaning.".into();
        }
        s
    }
}

// ------------------------------------------------------------ user side

/// The user's folders that hold cleanable files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDirs {
    /// `$XDG_DATA_HOME/Trash`
    pub trash: PathBuf,
    /// `$XDG_CACHE_HOME`
    pub cache: PathBuf,
    /// `~/.var/app` (Flatpak apps' own folders)
    pub flatpak_apps: PathBuf,
}

impl UserDirs {
    /// Default XDG locations under `home`.
    pub fn under(home: &Path) -> Self {
        Self {
            trash: home.join(".local/share/Trash"),
            cache: home.join(".cache"),
            flatpak_apps: home.join(".var/app"),
        }
    }

    /// From `HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME`.
    pub fn from_env() -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
        let abs = |var: &str| std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute());
        let mut d = Self::under(&home);
        if let Some(data) = abs("XDG_DATA_HOME") {
            d.trash = data.join("Trash");
        }
        if let Some(cache) = abs("XDG_CACHE_HOME") {
            d.cache = cache;
        }
        Some(d)
    }

    fn thumbnails(&self) -> PathBuf {
        self.cache.join("thumbnails")
    }

    /// Trash subfolders whose contents are deleted (the folders stay).
    fn trash_parts(&self) -> [PathBuf; 3] {
        ["files", "info", "expunged"].map(|p| self.trash.join(p))
    }

    /// Cache folders searched for old files: `$XDG_CACHE_HOME` (without the
    /// previews, cleaned on their own) and each Flatpak app's cache.
    fn cache_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.cache.clone()];
        if let Ok(rd) = std::fs::read_dir(&self.flatpak_apps) {
            let mut apps: Vec<PathBuf> = rd
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path().join("cache"))
                .collect();
            apps.sort();
            roots.extend(apps);
        }
        roots
    }
}

/// Disk space a file takes (allocated blocks, so sparse files count right).
pub fn disk_usage(m: &std::fs::Metadata) -> u64 {
    m.blocks().saturating_mul(512)
}

/// Calls `f` for every entry below `dir`, children first, never following
/// symbolic links. Unreadable folders are skipped.
fn walk(dir: &Path, f: &mut dyn FnMut(&Path, &std::fs::Metadata)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.filter_map(|e| e.ok()) {
        let path = e.path();
        // DirEntry::metadata does not follow symlinks.
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&path, f);
        }
        f(&path, &m);
    }
}

/// (bytes, files) of everything below `dir`.
fn tree_size(dir: &Path) -> (u64, u64) {
    let (mut bytes, mut files) = (0, 0);
    walk(dir, &mut |_, m| {
        bytes += disk_usage(m);
        if !m.is_dir() {
            files += 1;
        }
    });
    (bytes, files)
}

/// Deletes everything below `dir` (not `dir` itself); returns bytes freed.
fn empty_dir(dir: &Path) -> Result<u64, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.to_string()),
    };
    let mut freed = 0;
    let mut first_error = None;
    for e in rd.filter_map(|e| e.ok()) {
        let path = e.path();
        let Ok(m) = e.metadata() else { continue };
        let size = if m.is_dir() {
            tree_size(&path).0 + disk_usage(&m)
        } else {
            disk_usage(&m)
        };
        // remove_dir_all removes symlinks inside without following them.
        let r = if m.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match r {
            Ok(()) => freed += size,
            Err(e) => {
                first_error.get_or_insert(format!("{}: {e}", path.display()));
            }
        }
    }
    match first_error {
        Some(e) if freed == 0 => Err(e),
        _ => Ok(freed),
    }
}

fn older_than(m: &std::fs::Metadata, now: SystemTime, days: u64) -> bool {
    let limit = now
        .checked_sub(Duration::from_secs(days * 86_400))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let time = |secs: i64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64);
    // Both: a file read recently (relatime keeps atime within a day) is in use.
    time(m.mtime()) < limit && time(m.atime()) < limit
}

/// Old regular files in the cache folders (symlinks, sockets and the
/// previews folder are left alone).
fn old_cache_files(dirs: &UserDirs, now: SystemTime, mut f: impl FnMut(&Path, &std::fs::Metadata)) {
    let thumbnails = dirs.thumbnails();
    for root in dirs.cache_roots() {
        walk(&root, &mut |p, m| {
            if m.is_file() && !p.starts_with(&thumbnails) && older_than(m, now, CACHE_AGE_DAYS) {
                f(p, m);
            }
        });
    }
}

/// How much each user item would free.
pub fn scan_user(dirs: &UserDirs, now: SystemTime) -> Vec<Entry> {
    Item::USER
        .into_iter()
        .map(|item| {
            let mut e = Entry::new(item);
            match item {
                Item::Trash => {
                    // What the user sees in files/; the bookkeeping in info/
                    // and expunged/ goes with it. The empty folders stay, so
                    // they are not counted.
                    e.count = std::fs::read_dir(dirs.trash.join("files"))
                        .map(|r| r.count() as u64)
                        .unwrap_or(0);
                    if e.count > 0 {
                        e.bytes = dirs.trash_parts().iter().map(|p| tree_size(p).0).sum::<u64>()
                            + std::fs::symlink_metadata(dirs.trash.join("directorysizes"))
                                .map(|m| disk_usage(&m))
                                .unwrap_or(0);
                    }
                }
                Item::Thumbnails => (e.bytes, e.count) = tree_size(&dirs.thumbnails()),
                Item::OldCache => old_cache_files(dirs, now, |_, m| {
                    e.bytes += disk_usage(m);
                    e.count += 1;
                }),
                _ => unreachable!("user items only"),
            }
            e
        })
        .collect()
}

/// Cleans the user items among `items`; system items are ignored here.
pub fn clean_user(dirs: &UserDirs, items: &[Item], now: SystemTime) -> Outcome {
    let mut out = Outcome {
        schema: CLEANUP_SCHEMA,
        ..Default::default()
    };
    for item in Item::USER.into_iter().filter(|i| items.contains(i)) {
        let r = match item {
            Item::Trash => {
                let mut freed = 0;
                let mut err = None;
                for part in dirs.trash_parts() {
                    match empty_dir(&part) {
                        Ok(b) => freed += b,
                        Err(e) => err = Some(e),
                    }
                }
                // KDE's cache of folder sizes in the trash; it is rebuilt.
                let sizes = dirs.trash.join("directorysizes");
                if let Ok(m) = std::fs::symlink_metadata(&sizes) {
                    if std::fs::remove_file(&sizes).is_ok() {
                        freed += disk_usage(&m);
                    }
                }
                match err {
                    Some(e) if freed == 0 => Err(e),
                    _ => Ok(freed),
                }
            }
            Item::Thumbnails => empty_dir(&dirs.thumbnails()),
            Item::OldCache => {
                let mut old = Vec::new();
                old_cache_files(dirs, now, |p, m| old.push((p.to_path_buf(), disk_usage(m))));
                Ok(old
                    .into_iter()
                    .filter(|(p, _)| std::fs::remove_file(p).is_ok())
                    .map(|(_, b)| b)
                    .sum())
            }
            _ => unreachable!("user items only"),
        };
        match r {
            Ok(b) => out.freed.push((item, b)),
            Err(e) => out.failed.push((item, e)),
        }
    }
    out
}

// ------------------------------------------------------- system side

fn describe(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("NotAuthorized") => {
            "not authorized (an administrator password is needed)".into()
        }
        zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("Busy") => "another cleanup is running".into(),
        zbus::Error::MethodError(name, _, _)
            if name.as_str().ends_with("ServiceUnknown") || name.as_str().ends_with("UnknownMethod") =>
        {
            "the system service is not available".into()
        }
        zbus::Error::FDO(f) if matches!(**f, zbus::fdo::Error::ServiceUnknown(_)) => {
            "the system service is not available".into()
        }
        zbus::Error::MethodError(_, Some(msg), _) => msg.clone(),
        other => other.to_string(),
    }
}

/// The system items' report from mados-daemon.
pub async fn system_report(bus: &Connection) -> Result<Report, String> {
    let json = crate::SystemProxy::new(bus)
        .await
        .map_err(|e| describe(&e))?
        .get_cleanup_status()
        .await
        .map_err(|e| describe(&e))?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Combines the user scan with the daemon's report (or why it failed).
pub fn combine(user: Vec<Entry>, system: Result<Report, String>) -> Report {
    let (mut entries, kept) = match system {
        Ok(r) => {
            let mut e = user;
            e.extend(r.entries.into_iter().filter(|e| e.item.is_system()));
            (e, r.kept)
        }
        Err(why) => {
            let mut e = user;
            e.extend(Item::SYSTEM.into_iter().map(|i| Entry::failed(i, why.clone())));
            (e, Vec::new())
        }
    };
    entries.sort_by_key(|e| e.item);
    Report {
        schema: CLEANUP_SCHEMA,
        entries,
        kept,
    }
}

/// Everything: the user's items here, the system's through mados-daemon.
pub async fn scan(system: Option<&Connection>, dirs: &UserDirs, now: SystemTime) -> Report {
    let user = scan_user(dirs, now);
    let system = match system {
        Some(bus) => system_report(bus).await,
        None => Err("the system bus is not available".into()),
    };
    combine(user, system)
}

/// Cleans the system items among `items` through mados-daemon, which asks
/// for an administrator password with polkit.
pub async fn clean_system(system: Option<&Connection>, items: &[Item]) -> Outcome {
    let sys: Vec<Item> = Item::SYSTEM.into_iter().filter(|i| items.contains(i)).collect();
    let mut out = Outcome {
        schema: CLEANUP_SCHEMA,
        ..Default::default()
    };
    if sys.is_empty() {
        return out;
    }
    let ids: Vec<&str> = sys.iter().map(|i| i.id()).collect();
    let result = async {
        let bus = system.ok_or_else(|| "the system bus is not available".to_string())?;
        let json = crate::SystemProxy::new(bus)
            .await
            .map_err(|e| describe(&e))?
            .free_up_space(&ids)
            .await
            .map_err(|e| describe(&e))?;
        serde_json::from_str::<Outcome>(&json).map_err(|e| e.to_string())
    }
    .await;
    match result {
        Ok(o) => out.merge(o),
        Err(why) => out.failed.extend(sys.into_iter().map(|i| (i, why.clone()))),
    }
    out
}

/// Cleans `items`: the user's here, then the system's through mados-daemon.
pub async fn clean(system: Option<&Connection>, dirs: &UserDirs, items: &[Item], now: SystemTime) -> Outcome {
    let mut out = clean_user(dirs, items, now);
    out.merge(clean_system(system, items).await);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const DAY: u64 = 86_400;

    fn touch(path: &Path, bytes: usize, age_days: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; bytes]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_days * DAY);
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_times(fs::FileTimes::new().set_accessed(t).set_modified(t))
            .unwrap();
    }

    fn home() -> (tempfile::TempDir, UserDirs) {
        let d = tempfile::tempdir().unwrap();
        let dirs = UserDirs::under(d.path());
        (d, dirs)
    }

    #[test]
    fn wire_names_round_trip() {
        for i in Item::ALL {
            assert_eq!(Item::from_id(i.id()), Some(i));
            assert_eq!(serde_json::to_value(i).unwrap(), i.id());
        }
        assert_eq!(Item::from_id("/etc"), None);
        assert!(Item::SYSTEM.iter().all(|i| i.is_system()));
        assert!(Item::USER.iter().all(|i| !i.is_system()));
    }

    #[test]
    fn scans_and_empties_the_trash() {
        let (_d, dirs) = home();
        touch(&dirs.trash.join("files/report.pdf"), 5000, 0);
        touch(&dirs.trash.join("files/old folder/a.txt"), 100, 0);
        touch(&dirs.trash.join("info/report.pdf.trashinfo"), 50, 0);
        touch(&dirs.trash.join("directorysizes"), 10, 0);
        let r = scan_user(&dirs, SystemTime::now());
        let t = &r[0];
        assert_eq!((t.item, t.count), (Item::Trash, 2), "{t:?}");
        assert!(t.bytes >= 5000, "{t:?}");
        let out = clean_user(&dirs, &[Item::Trash], SystemTime::now());
        assert!(out.failed.is_empty(), "{out:?}");
        assert_eq!(out.freed[0].0, Item::Trash);
        assert!(out.freed[0].1 >= 5000);
        assert_eq!(fs::read_dir(dirs.trash.join("files")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(dirs.trash.join("info")).unwrap().count(), 0);
        assert!(dirs.trash.join("files").is_dir(), "the trash folders stay");
        let again = scan_user(&dirs, SystemTime::now());
        assert_eq!(
            (again[0].count, again[0].bytes),
            (0, 0),
            "empty folders are nothing to clean"
        );
        fs::create_dir_all(dirs.thumbnails().join("normal")).unwrap();
        let report = combine(scan_user(&dirs, SystemTime::now()), Err("x".into()));
        assert!(report.cleanable().is_empty(), "{report:?}");
    }

    #[test]
    fn never_follows_symlinks_out_of_the_trash() {
        let (d, dirs) = home();
        let precious = d.path().join("Documents/precious.txt");
        touch(&precious, 100, 0);
        fs::create_dir_all(dirs.trash.join("files")).unwrap();
        std::os::unix::fs::symlink(d.path().join("Documents"), dirs.trash.join("files/link")).unwrap();
        touch(&dirs.thumbnails().join("x.png"), 10, 0);
        std::os::unix::fs::symlink(d.path().join("Documents"), dirs.thumbnails().join("large")).unwrap();
        let out = clean_user(&dirs, &[Item::Trash, Item::Thumbnails], SystemTime::now());
        assert!(out.failed.is_empty(), "{out:?}");
        assert!(precious.exists(), "the link went, its target stayed");
        assert!(!dirs.trash.join("files/link").exists());
    }

    #[test]
    fn old_cache_keeps_recent_files_and_previews() {
        let (_d, dirs) = home();
        touch(&dirs.cache.join("app/old.bin"), 4096, 40);
        touch(&dirs.cache.join("app/new.bin"), 4096, 2);
        touch(&dirs.thumbnails().join("normal/old.png"), 4096, 90);
        touch(&dirs.flatpak_apps.join("org.example.App/cache/old"), 4096, 31);
        touch(&dirs.flatpak_apps.join("org.example.App/data/old"), 4096, 300);
        let now = SystemTime::now();
        let r = scan_user(&dirs, now);
        let cache = r.iter().find(|e| e.item == Item::OldCache).unwrap();
        assert_eq!(cache.count, 2, "{cache:?}");
        let thumbs = r.iter().find(|e| e.item == Item::Thumbnails).unwrap();
        assert_eq!(thumbs.count, 1);
        let out = clean_user(&dirs, &[Item::OldCache], now);
        assert_eq!(out.freed[0].0, Item::OldCache);
        assert!(!dirs.cache.join("app/old.bin").exists());
        assert!(dirs.cache.join("app/new.bin").exists(), "recent cache stays");
        assert!(
            dirs.thumbnails().join("normal/old.png").exists(),
            "previews only on request"
        );
        assert!(
            dirs.flatpak_apps.join("org.example.App/data/old").exists(),
            "app data is never cache"
        );
        assert!(!dirs.flatpak_apps.join("org.example.App/cache/old").exists());
    }

    #[test]
    fn a_recently_read_file_is_not_old() {
        let (_d, dirs) = home();
        let p = dirs.cache.join("app/read-today");
        touch(&p, 10, 60);
        let f = fs::File::options().write(true).open(&p).unwrap();
        f.set_times(fs::FileTimes::new().set_accessed(SystemTime::now()))
            .unwrap();
        let r = scan_user(&dirs, SystemTime::now());
        assert_eq!(r.iter().find(|e| e.item == Item::OldCache).unwrap().count, 0);
    }

    #[test]
    fn missing_folders_are_empty_not_errors() {
        let (_d, dirs) = home();
        let r = scan_user(&dirs, SystemTime::now());
        assert!(r.iter().all(|e| e.bytes == 0 && e.problem.is_none()), "{r:?}");
        let out = clean_user(&dirs, &Item::USER, SystemTime::now());
        assert!(out.failed.is_empty(), "{out:?}");
        assert_eq!(
            out.message(),
            "Freed 0 B (trash, picture previews and old app cache files)."
        );
    }

    fn entry(item: Item, bytes: u64, count: u64) -> Entry {
        Entry {
            bytes,
            count,
            ..Entry::new(item)
        }
    }

    #[test]
    fn report_text() {
        let r = combine(
            vec![
                entry(Item::Trash, 3 << 20, 4),
                entry(Item::Thumbnails, 0, 0),
                entry(Item::OldCache, 1 << 20, 9),
            ],
            Ok(Report {
                schema: 1,
                entries: vec![
                    entry(Item::SystemLogs, 2 << 20, 2),
                    entry(Item::CrashReports, 0, 0),
                    Entry {
                        names: vec!["org.freedesktop.Platform 23.08".into()],
                        ..entry(Item::UnusedRuntimes, 0, 0)
                    },
                    // A daemon never reports user items; ignore them if it did.
                    entry(Item::Trash, 1, 1),
                ],
                kept: vec!["The previous system version is kept so you can undo an update.".into()],
            }),
        );
        assert_eq!(r.entries.len(), 6);
        assert_eq!(r.cleanable(), [Item::Trash, Item::OldCache, Item::SystemLogs]);
        let s = r.summary();
        assert!(
            s.starts_with(
                "I can safely free 6.0 MiB: trash (3.0 MiB), old app cache files (1.0 MiB) and old system logs (2.0 MiB)."
            ),
            "{s}"
        );
        assert!(s.ends_with("undo an update."), "{s}");
        let q = r.question(&r.cleanable()).unwrap();
        assert_eq!(
            q,
            "Free up 6.0 MiB? This will empty the trash (3.0 MiB), delete old app cache files (1.0 MiB) and \
             delete old system logs (2.0 MiB). Files in the trash can't be brought back. Cleaning system files \
             needs an administrator password. Your documents and apps are not touched."
        );
        assert_eq!(
            r.question(&[Item::OldCache]).unwrap(),
            "Free up 1.0 MiB? This will delete old app cache files (1.0 MiB). Your documents and apps are not touched."
        );
        assert_eq!(r.question(&[Item::Thumbnails, Item::CrashReports]), None);
    }

    #[test]
    fn unreachable_daemon_marks_system_items() {
        let r = combine(
            vec![entry(Item::Trash, 0, 0)],
            Err("the system service is not available".into()),
        );
        assert_eq!(r.cleanable(), Vec::<Item>::new());
        assert_eq!(
            r.entry(Item::SystemLogs).unwrap().describe(),
            "Couldn't check: the system service is not available"
        );
        let s = r.summary();
        assert!(s.starts_with("There's nothing to clean up"), "{s}");
        assert!(
            s.contains("I couldn't check: Old system logs, Crash reports, Unused app runtimes."),
            "{s}"
        );
    }

    #[test]
    fn outcome_message() {
        let o = Outcome {
            schema: 1,
            freed: vec![(Item::Trash, 3 << 20), (Item::OldCache, 1 << 20)],
            failed: vec![(
                Item::SystemLogs,
                "not authorized (an administrator password is needed)".into(),
            )],
        };
        assert_eq!(
            o.message(),
            "Freed 4.0 MiB (trash and old app cache files). Old system logs not cleaned: not authorized (an \
             administrator password is needed)."
        );
        assert_eq!(Outcome::default().message(), "Nothing needed cleaning.");
    }

    #[test]
    fn user_dirs_follow_xdg() {
        let d = UserDirs::under(Path::new("/home/a"));
        assert_eq!(d.trash, Path::new("/home/a/.local/share/Trash"));
        assert_eq!(d.thumbnails(), Path::new("/home/a/.cache/thumbnails"));
    }
}
