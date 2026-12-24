//! Finding the user's files by name, type and date (ADR-015).
//!
//! Looks at names, folders and modification times under the home folder and
//! nothing else: file contents are never read, hidden files and folders are
//! skipped, links are not followed, and what is found is only shown to the
//! user (it never reaches the AI brain).

use mados_api::kconfig;
use std::collections::VecDeque;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DOCUMENTS: &[&str] = &["pdf", "doc", "docx", "odt", "rtf", "txt", "md", "tex", "pages", "epub"];
const PICTURES: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "avif", "bmp", "tif", "tiff", "svg", "raw", "cr2", "nef", "dng",
    "xcf", "kra", "psd",
];
const VIDEOS: &[&str] = &["mp4", "mkv", "webm", "mov", "avi", "m4v", "mpg", "mpeg", "wmv"];
const MUSIC: &[&str] = &["mp3", "flac", "ogg", "opus", "wav", "m4a", "aac", "wma"];
const ARCHIVES: &[&str] = &["zip", "tar", "gz", "tgz", "xz", "bz2", "zst", "7z", "rar"];
const SPREADSHEETS: &[&str] = &["xls", "xlsx", "ods", "csv"];
const PRESENTATIONS: &[&str] = &["ppt", "pptx", "odp", "key"];
const TYPES: &[&[&str]] = &[
    DOCUMENTS,
    PICTURES,
    VIDEOS,
    MUSIC,
    ARCHIVES,
    SPREADSHEETS,
    PRESENTATIONS,
];

/// Files that run something when opened. They are only ever shown in their
/// folder, never opened from here.
const PROGRAMS: &[&str] = &[
    "desktop",
    "sh",
    "bash",
    "zsh",
    "fish",
    "csh",
    "py",
    "pyw",
    "pl",
    "rb",
    "js",
    "run",
    "bin",
    "appimage",
    "exe",
    "msi",
    "bat",
    "cmd",
    "com",
    "scr",
    "vbs",
    "ps1",
    "lnk",
    "jar",
    "rpm",
    "deb",
    "flatpak",
    "flatpakref",
    "flatpakrepo",
];

/// Words that say nothing about the file.
const FILLER: &[&str] = &[
    "a", "an", "the", "my", "me", "i", "all", "any", "some", "that", "which", "this", "of", "from", "in", "on", "at",
    "for", "with", "to", "was", "were", "is", "are", "it", "file", "files", "called", "named", "made", "created",
    "saved", "edited", "changed", "worked", "wrote", "took", "got", "latest", "newest", "last", "recent", "most",
    "one", "ones", "please",
];

const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// What to look for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// Lowercase words the name (or its folders) must contain.
    pub words: Vec<String>,
    /// Allowed file name extensions; empty = any.
    pub types: Vec<&'static str>,
    pub folders_only: bool,
    /// Changed in this half-open range of Unix times.
    pub when: Option<(i64, i64)>,
    /// Only in the Downloads folder.
    pub downloads: bool,
}

impl Query {
    fn is_empty(&self) -> bool {
        self.words.is_empty() && self.types.is_empty() && !self.folders_only && self.when.is_none() && !self.downloads
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub modified: i64,
    pub is_dir: bool,
    /// Runs something when opened ([`is_program`]).
    pub program: bool,
}

impl Found {
    pub fn name(&self) -> String {
        shown_name(&self.path)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    /// Best matches first, then newest.
    pub found: Vec<Found>,
    /// Stopped early (a very large home folder), so there may be more.
    pub partial: bool,
}

/// A file name for display: control characters could fake extra lines, and
/// text-direction overrides could hide the real file type.
pub fn shown_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .chars()
        .map(|c| match c {
            c if c.is_control() => '\u{FFFD}',
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '\u{FFFD}',
            c => c,
        })
        .collect()
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// True for "report.pdf": a file name rather than a web address.
pub fn looks_like_file_name(text: &str) -> bool {
    !text.contains(['/', ':']) && {
        let ext = extension(Path::new(text));
        TYPES.iter().any(|t| t.contains(&ext.as_str()))
    }
}

/// Whether opening `path` would run it: marked executable, or a type that
/// runs something.
pub fn is_program(path: &Path, meta: &std::fs::Metadata) -> bool {
    meta.is_file() && (meta.permissions().mode() & 0o111 != 0 || PROGRAMS.contains(&extension(path).as_str()))
}

/// The types a word stands for ("pictures", "pdf", "docx").
fn types_of(word: &str) -> Option<Vec<&'static str>> {
    let list = match word.strip_suffix('s').unwrap_or(word) {
        "document" | "doc" => DOCUMENTS,
        "picture" | "photo" | "image" | "screenshot" => PICTURES,
        "video" | "movie" | "film" | "recording" => VIDEOS,
        "music" | "song" | "track" => MUSIC,
        "archive" => ARCHIVES,
        "spreadsheet" => SPREADSHEETS,
        "presentation" | "slide" => PRESENTATIONS,
        ext => {
            let known = TYPES.iter().flat_map(|t| t.iter()).find(|e| **e == ext);
            return known.map(|e| vec![*e]);
        }
    };
    Some(list.to_vec())
}

/// Reads "the PDF I downloaded yesterday". With `literal`, words that name a
/// type are looked for in the name instead ("video notes").
pub fn parse_query(text: &str, now: i64, literal: bool) -> Query {
    let mut q = Query::default();
    let text = text.to_lowercase();
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || ",;:!?\"'()/\\".contains(c))
        .map(|t| t.trim_matches('.'))
        .filter(|t| !t.is_empty())
        .collect();
    let day = |from: i32, to: i32| Some((kconfig::local_midnight(now, from)?, kconfig::local_midnight(now, to)?));
    let month = |m: i32| {
        Some((
            kconfig::local_month_start(now, m)?,
            kconfig::local_month_start(now, m + 1)?,
        ))
    };
    let weekday = kconfig::local_weekday(now).unwrap_or(0);
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        let next = tokens.get(i + 1).copied().unwrap_or("");
        i += 1;
        let mut two = || i += 1;
        match (t, next) {
            ("today", _) => q.when = day(0, 1),
            ("yesterday", _) => q.when = day(-1, 0),
            ("this", "week") => {
                two();
                q.when = day(-weekday, 1);
            }
            ("last" | "past", "week") => {
                two();
                q.when = day(-weekday - 7, -weekday);
            }
            ("this", "month") => {
                two();
                q.when = month(0);
            }
            ("last" | "past", "month") => {
                two();
                q.when = month(-1);
            }
            ("downloaded" | "download" | "downloads", _) => q.downloads = true,
            ("folder" | "folders" | "directory", _) if !literal => q.folders_only = true,
            _ if FILLER.contains(&t) => {}
            _ => {
                if let Some(d) = WEEKDAYS.iter().position(|w| *w == t && !literal) {
                    // The most recent one before today.
                    let back = (weekday - d as i32 + 6).rem_euclid(7) + 1;
                    q.when = day(-back, -back + 1);
                    continue;
                }
                match types_of(t).filter(|_| !literal) {
                    Some(types) => {
                        q.types.extend(types);
                        // Screenshots are pictures with a telling name.
                        if t.starts_with("screenshot") {
                            q.words.push("screenshot".into());
                        }
                    }
                    None => q.words.push(t.to_string()),
                }
            }
        }
    }
    q
}

/// Whether `text` contains `word`, or its singular ("invoices" → invoice).
fn has_word(text: &str, word: &str) -> bool {
    text.contains(word) || (word.len() > 3 && word.strip_suffix('s').is_some_and(|w| text.contains(w)))
}

/// Limits that keep a search quick in a very large home folder.
pub struct Limits {
    pub time: Duration,
    pub entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(5),
            entries: 500_000,
        }
    }
}

/// Folders full of files nobody looks for by hand.
const SKIP_DIRS: &[&str] = &["node_modules", "__pycache__", "lost+found"];

fn walk(home: &Path, q: &Query, limits: &Limits) -> Results {
    let start = Instant::now();
    let root = if q.downloads {
        user_dir(home, "DOWNLOAD")
    } else {
        home.to_path_buf()
    };
    // (words found in the name itself, file)
    let mut hits: Vec<(usize, Found)> = Vec::new();
    let mut partial = false;
    let mut seen = 0usize;
    // Breadth first, so what is near the top is found even when stopped early.
    let mut todo = VecDeque::from([root]);
    'walk: while let Some(dir) = todo.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.filter_map(|e| e.ok()) {
            seen += 1;
            if seen > limits.entries || start.elapsed() > limits.time {
                partial = true;
                break 'walk;
            }
            let file_name = e.file_name();
            // The entry's own type: links are neither followed nor listed.
            let Ok(kind) = e.file_type() else { continue };
            if file_name.as_bytes().starts_with(b".") || !(kind.is_dir() || kind.is_file()) {
                continue;
            }
            let path = e.path();
            let name = file_name.to_string_lossy().to_lowercase();
            if kind.is_dir() && !SKIP_DIRS.contains(&name.as_str()) {
                todo.push_back(path.clone());
            }
            let wanted = if kind.is_dir() {
                q.folders_only || (q.types.is_empty() && !q.words.is_empty())
            } else {
                !q.folders_only && (q.types.is_empty() || q.types.contains(&extension(&path).as_str()))
            };
            if !wanted {
                continue;
            }
            let in_name = q.words.iter().filter(|w| has_word(&name, w)).count();
            if in_name < q.words.len() {
                let rel = path
                    .strip_prefix(home)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .to_lowercase();
                if in_name == 0 || !q.words.iter().all(|w| has_word(&rel, w)) {
                    continue;
                }
            }
            let Ok(meta) = e.metadata() else { continue };
            let modified = std::os::unix::fs::MetadataExt::mtime(&meta);
            if q.when.is_some_and(|(from, to)| modified < from || modified >= to) {
                continue;
            }
            hits.push((
                in_name,
                Found {
                    program: is_program(&path, &meta),
                    path,
                    modified,
                    is_dir: kind.is_dir(),
                },
            ));
        }
    }
    hits.sort_by(|(na, a), (nb, b)| nb.cmp(na).then(b.modified.cmp(&a.modified)).then(a.path.cmp(&b.path)));
    Results {
        found: hits.into_iter().map(|(_, f)| f).collect(),
        partial,
    }
}

/// Finds files under `home` that fit `text`. `Err` when it says nothing to
/// look for.
pub fn search(home: &Path, text: &str, now: i64, limits: &Limits) -> Result<Results, String> {
    let q = parse_query(text, now, false);
    if q.is_empty() {
        return Err(
            "What should I look for? Give me part of the name, a type or a day, like \"the PDF from yesterday\"."
                .into(),
        );
    }
    let first = walk(home, &q, limits);
    let literal = parse_query(text, now, true);
    if !first.found.is_empty() || first.partial || literal == q {
        return Ok(first);
    }
    Ok(walk(home, &literal, limits))
}

/// One of the user's standard folders (`XDG_<key>_DIR` in
/// `~/.config/user-dirs.dirs`; its name depends on the language).
fn user_dir(home: &Path, key: &str) -> PathBuf {
    let default = match key {
        "DOWNLOAD" => "Downloads",
        "DOCUMENTS" => "Documents",
        "PICTURES" => "Pictures",
        "MUSIC" => "Music",
        "VIDEOS" => "Videos",
        _ => "Desktop",
    };
    let wanted = format!("XDG_{key}_DIR=");
    std::fs::read_to_string(home.join(".config/user-dirs.dirs"))
        .ok()
        .and_then(|text| {
            let value = text.lines().find_map(|l| l.trim().strip_prefix(&wanted))?;
            let value = value.trim().trim_matches('"');
            Some(match value.strip_prefix("$HOME/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(value),
            })
        })
        // Only folders inside home are searched and opened.
        .filter(|p| p.starts_with(home) && p.as_path() != home)
        .unwrap_or_else(|| home.join(default))
}

/// The standard folder `name` means ("downloads", "my documents folder").
pub fn standard_folder(home: &Path, name: &str) -> Option<PathBuf> {
    let name = name.trim().to_lowercase();
    let name = name.strip_suffix(" folder").unwrap_or(&name);
    let key = match name.strip_prefix("my ").unwrap_or(name) {
        "download" | "downloads" => "DOWNLOAD",
        "document" | "documents" => "DOCUMENTS",
        "picture" | "pictures" | "photos" => "PICTURES",
        "music" => "MUSIC",
        "video" | "videos" => "VIDEOS",
        "desktop" => "DESKTOP",
        "home" => return Some(home.to_path_buf()),
        _ => return None,
    };
    Some(user_dir(home, key)).filter(|p| p.is_dir())
}

/// Checks a file again right before it is opened or shown: it must still
/// exist and really be inside the home folder (no link leading out).
pub fn check(home: &Path, path: &Path) -> Result<(PathBuf, std::fs::Metadata), String> {
    let gone = |_| format!("\"{}\" is not there any more.", shown_name(path));
    let real = path.canonicalize().map_err(gone)?;
    let home = home.canonicalize().map_err(gone)?;
    if !real.starts_with(&home) {
        return Err("That file is outside your home folder.".into());
    }
    let meta = real.metadata().map_err(gone)?;
    if !(meta.is_file() || meta.is_dir()) {
        return Err("That is not a file or folder.".into());
    }
    Ok((real, meta))
}

/// `file://` address of an absolute path.
pub fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.as_os_str().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(*b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// "today 14:05", "yesterday 14:05" or "3 Dec 2026".
pub fn when(t: i64, now: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if kconfig::same_local_day(t, now) {
        return format!("today {}", kconfig::format_clock(t));
    }
    if kconfig::local_midnight(now, -1).is_some_and(|y| kconfig::same_local_day(t, y)) {
        return format!("yesterday {}", kconfig::format_clock(t));
    }
    let date = kconfig::format_datetime(t).unwrap_or_default();
    let mut parts = date.split(',');
    let (year, month, day) = (parts.next(), parts.next(), parts.next());
    let month = month
        .and_then(|m| m.parse::<usize>().ok())
        .and_then(|m| MONTHS.get(m.wrapping_sub(1)));
    match (year, month, day) {
        (Some(y), Some(m), Some(d)) => format!("{d} {m} {y}"),
        _ => String::new(),
    }
}

/// The folder a file is in, as people say it: "Documents/Taxes".
fn place(home: &Path, path: &Path) -> String {
    match path.parent().and_then(|p| p.strip_prefix(home).ok()) {
        Some(rel) if rel.as_os_str().is_empty() => "Home".into(),
        Some(rel) => rel
            .components()
            .map(|c| shown_name(Path::new(c.as_os_str())))
            .collect::<Vec<_>>()
            .join("/"),
        None => String::new(),
    }
}

/// How many files an answer lists.
const LISTED: usize = 5;

/// The answer listing `r`.
pub fn describe(home: &Path, r: &Results, now: i64) -> String {
    let lines: Vec<String> = r
        .found
        .iter()
        .take(LISTED)
        .map(|f| {
            let kind = if f.is_dir { "folder, " } else { "" };
            format!(
                "• {} ({kind}{}, {})",
                f.name(),
                place(home, &f.path),
                when(f.modified, now)
            )
        })
        .collect();
    let n = r.found.len();
    let head = match n {
        1 => "Found it:".to_string(),
        n if n <= LISTED => format!("Found {n}:"),
        n => format!("Found {n}. The {LISTED} best matches:"),
    };
    let mut msg = format!("{head}\n{}", lines.join("\n"));
    if r.partial {
        msg.push_str("\nYour home folder is very large, so I didn't look everywhere.");
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const NOW: i64 = 1_800_000_000; // Friday 2027-01-15

    fn q(text: &str) -> Query {
        parse_query(text, NOW, false)
    }

    fn touch(home: &Path, rel: &str, modified: i64) {
        let p = home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let f = fs::File::create(&p).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(modified as u64))
            .unwrap();
    }

    fn names(home: &Path, text: &str) -> Vec<String> {
        search(home, text, NOW, &Limits::default())
            .unwrap()
            .found
            .iter()
            .map(Found::name)
            .collect()
    }

    #[test]
    fn reads_queries() {
        let z = q("zip i downloaded yesterday");
        assert_eq!((z.types.as_slice(), z.downloads), (&["zip"][..], true));
        assert!(z.words.is_empty(), "{z:?}");
        let (from, to) = z.when.unwrap();
        assert!(from < to && to <= NOW);

        assert_eq!(q("the invoice from my dentist").words, ["invoice", "dentist"]);
        assert_eq!(q("report.pdf").words, ["report.pdf"]);
        assert_eq!(q("photos").types, PICTURES);
        assert_eq!(q("screenshots from today").words, ["screenshot"]);
        assert!(q("holiday folder").folders_only);
        assert!(q("the latest file").is_empty(), "nothing to go by");

        let start = |text: &str| q(text).when.unwrap().0;
        let day = |d| kconfig::local_midnight(NOW, d).unwrap();
        // Whatever the time zone, NOW's weekday comes from the same clock.
        let monday = -kconfig::local_weekday(NOW).unwrap();
        assert_eq!(start("notes this week"), day(monday));
        assert_eq!(q("notes last week").when, Some((day(monday - 7), day(monday))));
        assert_eq!(
            start("notes from last month"),
            kconfig::local_month_start(NOW, -1).unwrap()
        );
        for (i, name) in WEEKDAYS.iter().enumerate() {
            let (from, _) = q(name).when.unwrap();
            assert_eq!(kconfig::local_weekday(from + 43200), Some(i as i32), "{name}");
            assert!(from < day(0) && from >= day(-7), "{name}");
        }
    }

    #[test]
    fn finds_by_name_type_and_day() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let yesterday = kconfig::local_midnight(NOW, -1).unwrap() + 3600;
        touch(home, "Downloads/album.zip", yesterday);
        touch(home, "Downloads/old.zip", yesterday - 5 * 86400);
        touch(home, "Documents/Taxes/2025.pdf", 1000);
        touch(home, "Documents/Taxes 2025.pdf", 900);
        touch(home, "Documents/Dentist Invoice.pdf", NOW - 10);
        touch(home, "Documents/video notes.txt", NOW - 10);
        touch(home, ".config/secret invoice.pdf", NOW);
        touch(home, "code/node_modules/invoice.pdf", NOW);
        std::os::unix::fs::symlink("/etc", home.join("etc-link")).unwrap();

        assert_eq!(names(home, "zip i downloaded yesterday"), ["album.zip"]);
        assert_eq!(names(home, "my downloads"), ["album.zip", "old.zip"], "newest first");
        assert_eq!(
            names(home, "invoices"),
            ["Dentist Invoice.pdf"],
            "not hidden, not node_modules"
        );
        assert_eq!(
            names(home, "taxes 2025"),
            ["Taxes 2025.pdf", "2025.pdf"],
            "name before folder"
        );
        assert_eq!(names(home, "taxes folder"), ["Taxes"]);
        assert_eq!(
            names(home, "video notes"),
            ["video notes.txt"],
            "a type word in the name"
        );
        assert!(names(home, "passwd").is_empty(), "links are not followed");
        assert!(names(home, "etc-link").is_empty());
        assert!(names(home, "zzz").is_empty());
        assert!(search(home, "my file", NOW, &Limits::default()).is_err());

        let few = Limits {
            entries: 1,
            ..Limits::default()
        };
        assert!(search(home, "invoice", NOW, &few).unwrap().partial);
    }

    #[test]
    fn standard_folders_follow_the_language() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        fs::create_dir_all(home.join("Téléchargements")).unwrap();
        fs::create_dir_all(home.join("Music")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(
            home.join(".config/user-dirs.dirs"),
            "# x\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\nXDG_MUSIC_DIR=\"/etc\"\n",
        )
        .unwrap();
        assert_eq!(
            standard_folder(home, "Downloads folder"),
            Some(home.join("Téléchargements"))
        );
        assert_eq!(
            standard_folder(home, "music"),
            Some(home.join("Music")),
            "stays in home"
        );
        assert_eq!(standard_folder(home, "videos"), None, "does not exist");
        assert_eq!(standard_folder(home, "steam"), None);
        touch(home, "Téléchargements/a.pdf", 5);
        assert_eq!(names(home, "pdf i downloaded"), ["a.pdf"]);
    }

    #[test]
    fn programs_and_outside_files_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        touch(&home, "notes.txt", 5);
        touch(&home, "Setup.EXE", 5);
        touch(&home, "app.desktop", 5);
        touch(&home, "tool", 5);
        fs::set_permissions(home.join("tool"), fs::Permissions::from_mode(0o755)).unwrap();
        for (name, program) in [
            ("notes.txt", false),
            ("Setup.EXE", true),
            ("app.desktop", true),
            ("tool", true),
        ] {
            let (p, m) = check(&home, &home.join(name)).unwrap();
            assert_eq!(is_program(&p, &m), program, "{name}");
        }
        std::os::unix::fs::symlink("/etc/passwd", home.join("link.txt")).unwrap();
        assert!(check(&home, &home.join("link.txt")).unwrap_err().contains("outside"));
        assert!(check(&home, &home.join("../../etc/passwd")).is_err());
        assert!(check(&home, &home.join("gone.txt")).unwrap_err().contains("not there"));
    }

    #[test]
    fn shows_names_safely() {
        assert_eq!(shown_name(Path::new("/h/a\nb.txt")), "a\u{FFFD}b.txt");
        assert_eq!(shown_name(Path::new("/h/x\u{202E}fdp.exe")), "x\u{FFFD}fdp.exe");
        assert_eq!(file_uri(Path::new("/h/a b#1%é")), "file:///h/a%20b%231%25%C3%A9");
        assert!(looks_like_file_name("report.pdf"));
        assert!(!looks_like_file_name("youtube.com"));
        assert!(!looks_like_file_name("example.com/report.pdf"));
    }

    #[test]
    fn answers_list_the_best() {
        let home = Path::new("/home/x");
        let f = |rel: &str, modified, is_dir| Found {
            path: home.join(rel),
            modified,
            is_dir,
            program: false,
        };
        let mut r = Results {
            found: vec![f("a.pdf", NOW, false)],
            partial: false,
        };
        let text = describe(home, &r, NOW);
        assert_eq!(
            text,
            format!("Found it:\n• a.pdf (Home, today {})", kconfig::format_clock(NOW))
        );
        r.found = (0..7)
            .map(|i| f(&format!("Documents/Taxes/{i}"), 1_700_000_000, i == 0))
            .collect();
        r.partial = true;
        let text = describe(home, &r, NOW);
        assert!(
            text.starts_with("Found 7. The 5 best matches:\n• 0 (folder, Documents/Taxes, 1"),
            "{text}"
        );
        assert!(text.contains("Nov 2023)"), "{text}");
        assert_eq!(text.matches('•').count(), 5);
        assert!(text.ends_with("didn't look everywhere."));
    }
}
