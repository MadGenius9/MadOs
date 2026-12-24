//! KDE's settings files (KConfig): reading, editing in place, and telling the
//! running desktop that a file changed.
//!
//! KDE programs keep the user's settings in INI-like files under
//! `~/.config` (`powerdevilrc`, `plasmanotifyrc`, `kwinrc`, …). Programs that
//! watch a file with `KConfigWatcher` (KWin, the Plasma notification applet)
//! re-read it when KConfig broadcasts `org.kde.kconfig.notify.ConfigChanged`
//! on the session bus; [`notify_changed`] sends that same signal, so a change
//! written here applies at once, exactly as if KDE's own settings had saved it.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use zbus::Connection;

/// `$XDG_CONFIG_HOME/<name>`, or `~/.config/<name>`.
pub fn user_config(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(name))
}

/// Minimal reader/writer for KDE's INI dialect (KConfig): groups such as
/// `[AC][Display]`, `key=value` entries, comments. Edits keep every other
/// line of the file as it was.
#[derive(Debug, Default)]
pub(crate) struct KConfig {
    lines: Vec<String>,
}

/// `[AC][Display]` -> `["AC", "Display"]`; `None` for non-group lines.
pub(crate) fn group_of(line: &str) -> Option<Vec<String>> {
    let mut rest = line.trim();
    if !rest.starts_with('[') {
        return None;
    }
    let mut parts = Vec::new();
    while let Some(r) = rest.strip_prefix('[') {
        let end = r.find(']')?;
        let part = &r[..end];
        // `[$i]` and other `$` markers are options, not part of the name.
        if !part.starts_with('$') {
            parts.push(part.to_string());
        }
        rest = &r[end + 1..];
    }
    rest.trim().is_empty().then_some(parts)
}

/// Key of an entry line, without option markers such as `[$e]`.
pub(crate) fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, _) = t.split_once('=')?;
    let k = k.trim_end();
    Some(k.split_once("[$").map_or(k, |(base, _)| base))
}

pub(crate) fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

impl KConfig {
    pub(crate) fn parse(text: &str) -> Self {
        Self {
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    /// The file's contents; a missing file is an empty configuration.
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(t) => Ok(Self::parse(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Like [`KConfig::read`], but an unreadable file also reads as empty
    /// (KDE then uses its defaults too).
    pub(crate) fn read_or_default(path: &Path) -> Self {
        Self::read(path).unwrap_or_default()
    }

    fn matches(found: &[String], group: &[&str]) -> bool {
        found.len() == group.len() && found.iter().zip(group).all(|(a, b)| a == b)
    }

    /// Value of `key` in `group`; the last entry wins, as in KConfig.
    pub(crate) fn get(&self, group: &[&str], key: &str) -> Option<String> {
        let mut current: Vec<String> = Vec::new();
        let mut value = None;
        for line in &self.lines {
            if let Some(g) = group_of(line) {
                current = g;
            } else if Self::matches(&current, group) && key_of(line) == Some(key) {
                value = line.split_once('=').map(|(_, v)| v.trim().to_string());
            }
        }
        value
    }

    pub(crate) fn set(&mut self, group: &[&str], key: &str, value: &str) {
        let entry = format!("{key}={value}");
        let mut current: Vec<String> = Vec::new();
        let mut existing = None;
        let mut group_end = None;
        for (i, line) in self.lines.iter().enumerate() {
            let header = group_of(line);
            let is_header = header.is_some();
            if let Some(g) = header {
                current = g;
            }
            if !Self::matches(&current, group) {
                continue;
            }
            if !is_header && key_of(line) == Some(key) {
                existing = Some(i);
            }
            // New entries go after the group's last non-blank line.
            if is_header || !line.trim().is_empty() {
                group_end = Some(i + 1);
            }
        }
        if let Some(i) = existing {
            self.lines[i] = entry;
        } else if let Some(i) = group_end {
            self.lines.insert(i, entry);
        } else {
            if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                self.lines.push(String::new());
            }
            self.lines
                .push(group.iter().map(|g| format!("[{g}]")).collect::<String>());
            self.lines.push(entry);
        }
    }

    /// Removes every entry of `key` in `group`; KDE then uses its default.
    pub(crate) fn remove(&mut self, group: &[&str], key: &str) {
        let mut current: Vec<String> = Vec::new();
        self.lines.retain(|line| {
            if let Some(g) = group_of(line) {
                current = g;
                return true;
            }
            !(Self::matches(&current, group) && key_of(line) == Some(key))
        });
    }

    /// Writes the file in one step (a temporary file renamed over it), so a
    /// program reading it never sees half of it.
    pub(crate) fn write(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("mados-tmp");
        fs::write(&tmp, self.to_string())?;
        fs::rename(&tmp, path)
    }
}

impl std::fmt::Display for KConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for line in &self.lines {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

/// Object path KConfig uses for a file's change signal: `/` + the file name,
/// with every character D-Bus does not allow in a path replaced by `_`.
pub fn notify_path(file_name: &str) -> String {
    let sanitized: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '/' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("/{sanitized}")
}

/// Tells programs watching `file_name` (a file in `~/.config`, e.g.
/// `kwinrc`) that `keys` of `group` changed, as KConfig does when a KDE
/// program saves with the `Notify` flag. Programs re-read the file.
pub async fn notify_changed(session: &Connection, file_name: &str, group: &str, keys: &[&str]) -> zbus::Result<()> {
    let mut changes: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
    changes.insert(group.to_string(), keys.iter().map(|k| k.as_bytes().to_vec()).collect());
    session
        .emit_signal(
            None::<()>,
            notify_path(file_name).as_str(),
            "org.kde.kconfig.notify",
            "ConfigChanged",
            &(changes,),
        )
        .await
}

// ---------------------------------------------------------------- Date and time

/// Broken-down local time of a Unix time (`localtime_r`).
fn local_tm(epoch: i64) -> Option<libc::tm> {
    let t = libc::time_t::try_from(epoch).ok()?;
    // SAFETY: an all-zero `tm` is a valid value; `localtime_r` fills it in
    // and only reads `t`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::localtime_r(&t, &mut tm) };
    (!r.is_null()).then_some(tm)
}

/// The local date and time of a Unix time as KConfig writes a `QDateTime`
/// in local time: `year,month,day,hour,minute,second`.
pub fn format_datetime(epoch: i64) -> Option<String> {
    let tm = local_tm(epoch)?;
    Some(format!(
        "{},{},{},{},{},{}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

/// Reads a `QDateTime` as KConfig writes it (local time, or with a seventh
/// item naming the time zone, of which UTC is understood). `None` for an
/// empty or invalid value, which KDE reads as "no date".
pub fn parse_datetime(value: &str) -> Option<i64> {
    let items: Vec<&str> = value.split(',').map(str::trim).collect();
    if !(6..=7).contains(&items.len()) {
        return None;
    }
    let num = |i: usize| items[i].parse::<f64>().ok().filter(|v| v.is_finite());
    let int = |i: usize| num(i).map(|v| v as i32);
    let (year, month, day, hour, minute) = (int(0)?, int(1)?, int(2)?, int(3)?, int(4)?);
    let second = num(5)?.floor() as i32;
    let valid = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && (0..24).contains(&hour)
        && (0..60).contains(&minute)
        && (0..62).contains(&second);
    if !valid {
        return None;
    }
    // SAFETY: an all-zero `tm` is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    tm.tm_hour = hour;
    tm.tm_min = minute;
    tm.tm_sec = second;
    tm.tm_isdst = -1;
    let utc = matches!(items.get(6).copied(), Some("UTC" | "Z" | "UTC+00:00"));
    // SAFETY: `tm` is a valid, initialised value; both functions only
    // normalise it and return the time.
    let t = unsafe {
        if utc {
            libc::timegm(&mut tm)
        } else {
            libc::mktime(&mut tm)
        }
    };
    (t != -1).then_some(t as i64)
}

/// Seconds since the Unix epoch, now.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The next time the local clock shows `hour`:00 after `epoch` (e.g. 8 for
/// "tomorrow morning" when asked in the evening).
pub fn next_local_hour(epoch: i64, hour: i32) -> Option<i64> {
    let mut tm = local_tm(epoch)?;
    tm.tm_hour = hour;
    tm.tm_min = 0;
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    // SAFETY: `tm` is a valid value from `localtime_r`.
    let mut t = unsafe { libc::mktime(&mut tm) } as i64;
    if t <= epoch {
        tm.tm_mday += 1;
        tm.tm_hour = hour;
        tm.tm_isdst = -1;
        // SAFETY: as above; mktime normalises the day of the month.
        t = unsafe { libc::mktime(&mut tm) } as i64;
    }
    (t > epoch).then_some(t)
}

/// Local midnight at the start of the day `days` after `epoch`'s day
/// (negative = before).
pub fn local_midnight(epoch: i64, days: i32) -> Option<i64> {
    let mut tm = local_tm(epoch)?;
    tm.tm_mday += days;
    start_of_day(tm)
}

/// Local midnight at the start of the month `months` after `epoch`'s month.
pub fn local_month_start(epoch: i64, months: i32) -> Option<i64> {
    let mut tm = local_tm(epoch)?;
    tm.tm_mday = 1;
    tm.tm_mon += months;
    start_of_day(tm)
}

fn start_of_day(mut tm: libc::tm) -> Option<i64> {
    (tm.tm_hour, tm.tm_min, tm.tm_sec, tm.tm_isdst) = (0, 0, 0, -1);
    // SAFETY: `tm` is a valid value; mktime normalises the day and month.
    let t = unsafe { libc::mktime(&mut tm) };
    (t != -1).then_some(t as i64)
}

/// Days since Monday on `epoch`'s local day (0 = Monday).
pub fn local_weekday(epoch: i64) -> Option<i32> {
    local_tm(epoch).map(|tm| (tm.tm_wday + 6) % 7)
}

/// "14:05" in local time.
pub fn format_clock(epoch: i64) -> String {
    local_tm(epoch)
        .map(|tm| format!("{:02}:{:02}", tm.tm_hour, tm.tm_min))
        .unwrap_or_default()
}

/// Whether `epoch` falls on the same local calendar day as `reference`.
pub fn same_local_day(epoch: i64, reference: i64) -> bool {
    match (local_tm(epoch), local_tm(reference)) {
        (Some(a), Some(b)) => a.tm_year == b.tm_year && a.tm_yday == b.tm_yday,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kconfig_groups_keys_and_edits() {
        let text = "# comment\n[General]\nfoo=1\n\n[AC][Display]\nDimDisplayWhenIdle[$e]=false\nTurnOffDisplayIdleTimeoutSec=60\n\n[AC]\nicon=x\n";
        let mut c = KConfig::parse(text);
        assert_eq!(
            c.get(&["AC", "Display"], "DimDisplayWhenIdle").as_deref(),
            Some("false")
        );
        assert_eq!(c.get(&["AC"], "icon").as_deref(), Some("x"));
        assert_eq!(c.get(&["AC"], "TurnOffDisplayIdleTimeoutSec"), None, "other group");
        c.set(&["AC", "Display"], "TurnOffDisplayIdleTimeoutSec", "120");
        c.set(&["AC", "Display"], "DimDisplayIdleTimeoutSec", "30");
        c.set(&["Battery", "SuspendAndShutdown"], "AutoSuspendAction", "0");
        assert_eq!(
            c.to_string(),
            "# comment\n[General]\nfoo=1\n\n[AC][Display]\nDimDisplayWhenIdle[$e]=false\nTurnOffDisplayIdleTimeoutSec=120\nDimDisplayIdleTimeoutSec=30\n\n[AC]\nicon=x\n\n[Battery][SuspendAndShutdown]\nAutoSuspendAction=0\n"
        );
        assert_eq!(group_of("[AC][Display][$i]"), Some(vec!["AC".into(), "Display".into()]));
        assert_eq!(group_of("[broken"), None);
        assert_eq!(key_of("  # x=1"), None);
    }

    #[test]
    fn kconfig_empty_group_and_empty_file() {
        let mut c = KConfig::parse("[AC][Display]\n[Other]\nx=1\n");
        c.set(&["AC", "Display"], "k", "v");
        assert_eq!(c.to_string(), "[AC][Display]\nk=v\n[Other]\nx=1\n");
        let mut e = KConfig::parse("");
        e.set(&["AC", "Display"], "k", "v");
        assert_eq!(e.to_string(), "[AC][Display]\nk=v\n");
        e.set(&["Other"], "k", "w");
        e.remove(&["AC", "Display"], "k");
        assert_eq!(
            e.to_string(),
            "[AC][Display]\n\n[Other]\nk=w\n",
            "only that group's key"
        );
    }

    #[test]
    fn write_replaces_in_one_step() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("sub/kwinrc");
        assert_eq!(KConfig::read(&path).unwrap().to_string(), "", "missing = empty");
        let mut c = KConfig::default();
        c.set(&["NightColor"], "Active", "true");
        c.write(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "[NightColor]\nActive=true\n");
        assert!(!path.with_extension("mados-tmp").exists());
    }

    #[test]
    fn notify_paths_match_kconfig() {
        assert_eq!(notify_path("kwinrc"), "/kwinrc");
        assert_eq!(
            notify_path("plasma-org.kde.plasma.desktop-appletsrc"),
            "/plasma_org_kde_plasma_desktop_appletsrc"
        );
    }

    #[test]
    fn datetimes_round_trip_in_local_time() {
        let t = 1_800_000_000; // 2027-01-15
        let s = format_datetime(t).unwrap();
        assert_eq!(s.split(',').count(), 6, "{s}");
        assert_eq!(parse_datetime(&s), Some(t));
        // Fractional seconds as KConfig writes them, and a UTC zone.
        assert_eq!(
            parse_datetime("2027,1,15,8,0,0.5,UTC"),
            Some(1_800_000_000 - 1_800_000_000 % 86400 + 8 * 3600)
        );
        assert_eq!(parse_datetime(""), None);
        assert_eq!(parse_datetime("2027,13,1,0,0,0"), None);
        assert_eq!(parse_datetime("2027,1,1"), None);
        assert_eq!(parse_datetime("a,b,c,d,e,f"), None);
    }

    #[test]
    fn day_week_and_month_starts() {
        let t = 1_800_000_000; // Friday 2027-01-15
        let today = local_midnight(t, 0).unwrap();
        assert!(today <= t && same_local_day(today, t));
        assert_eq!(format_clock(today), "00:00");
        assert!(!same_local_day(local_midnight(t, -1).unwrap(), t));
        assert_eq!(local_weekday(parse_datetime("2027,1,15,12,0,0").unwrap()), Some(4));
        assert_eq!(local_month_start(t, 0), parse_datetime("2027,1,1,0,0,0"));
        assert_eq!(local_month_start(t, -1), parse_datetime("2026,12,1,0,0,0"));
    }

    #[test]
    fn next_hour_is_in_the_future() {
        let t = 1_800_000_000;
        let next = next_local_hour(t, 8).unwrap();
        assert!(next > t && next - t <= 25 * 3600, "{next}");
        assert_eq!(format_clock(next), "08:00");
        assert!(same_local_day(t, t + 1));
    }
}
