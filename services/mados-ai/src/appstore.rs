//! Finding an app in the app store's source, Flathub (ADR-007, ADR-015).
//!
//! `flatpak search` answers from Flathub's catalogue on this computer (it
//! refreshes the catalogue when it is over a day old), so what the user types
//! is not sent anywhere.

use mados_core::apps::name_match;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const FLATPAK: &str = "/usr/bin/flatpak";
/// The Flatpak remote `mados-flathub.service` adds.
pub const REMOTE: &str = "flathub";
/// The first search may have to download the catalogue.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreApp {
    /// Flatpak application id, checked with [`valid_app_id`].
    pub id: String,
    pub name: String,
    pub summary: String,
}

/// A Flatpak application id: three or more dot-separated names of letters,
/// digits, `_` and `-`, so it can never be read as an option or a path.
pub fn valid_app_id(id: &str) -> bool {
    id.len() <= 255
        && id.split('.').count() >= 3
        && id.split('.').all(|p| {
            p.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// Add-ons in the catalogue: themes and plug-ins are not apps to open.
fn is_add_on(id: &str) -> bool {
    let id = id.to_lowercase();
    ["org.gtk.gtk3theme.", "org.kde.kstyle.", "org.kde.platformtheme."]
        .iter()
        .any(|p| id.starts_with(p))
        || [".plugin.", ".plugins.", ".utility.", ".extension.", ".addon."]
            .iter()
            .any(|p| id.contains(p))
}

/// Reads `flatpak search --columns=application,name,description,remotes`
/// (tab-separated, best match first).
pub fn parse_search(output: &str) -> Vec<StoreApp> {
    output
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t').map(str::trim);
            let (id, name, summary, remotes) = (cols.next()?, cols.next()?, cols.next()?, cols.next()?);
            let ours = remotes.split(',').any(|r| r == REMOTE);
            (ours && valid_app_id(id) && !is_add_on(id) && !name.is_empty()).then(|| StoreApp {
                id: id.into(),
                name: name.into(),
                summary: summary.into(),
            })
        })
        .collect()
}

/// The apps `query` most likely means, at most three. One result means it
/// is clear which app it is.
pub fn best(apps: &[StoreApp], query: &str) -> Vec<StoreApp> {
    let mut ranked: Vec<(u32, &StoreApp)> = apps
        .iter()
        .map(|a| (name_match(&a.id, &a.name, query).unwrap_or(9), a))
        .collect();
    // Shorter names first within a rank ("Google Chrome" before "Google
    // Chrome (unstable)"); otherwise keep the catalogue's order.
    ranked.sort_by_key(|(r, a)| (*r, if *r < 9 { a.name.chars().count() } else { 0 }));
    let exact: Vec<StoreApp> = ranked
        .iter()
        .filter(|(r, _)| *r == 0)
        .map(|(_, a)| (*a).clone())
        .collect();
    match exact.len() {
        1 => exact,
        _ => ranked.into_iter().take(3).map(|(_, a)| a.clone()).collect(),
    }
}

/// Searches the catalogue; blocks (run it on a worker thread).
pub fn search(text: &str) -> Result<Vec<StoreApp>, String> {
    const UNAVAILABLE: &str = "The app store is not available right now";
    let mut child = Command::new(FLATPAK)
        .args([
            "search",
            "--system",
            "--columns=application,name,description,remotes",
            "--",
        ])
        .arg(text)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{UNAVAILABLE} ({e})."))?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(4 << 20).read_to_end(&mut out);
        }
        String::from_utf8_lossy(&out).into_owned()
    });
    let deadline = Instant::now() + SEARCH_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The app store took too long to answer. Check the internet connection.".into());
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("{UNAVAILABLE}. Check the internet connection."));
    }
    Ok(parse_search(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real `flatpak search` output (flatpak 1.18.6, Fedora 44 Kinoite).
    const STEAM: &str = "net.blumia.pineapple-steam-recording-exporter\tPineapple Steam Recording Exporter\tExport Steam game recordings to MP4 videos\tflathub
com.valvesoftware.SteamLink\tSteam Link\tStream games from another computer with Steam\tflathub
com.valvesoftware.Steam\tSteam\tLauncher for the Steam software distribution service\tflathub
com.valvesoftware.Steam.Utility.thcrap_steam_proton_wrapper\tthcrap-steam-proton-wrapper\tA wrapper\tflathub
";
    const CHROME: &str = "com.google.ChromeDev\tGoogle Chrome (unstable)\tThe browser built to be yours\tflathub
com.google.Chrome\tGoogle Chrome\tThe browser built to be yours\tflathub
org.chromium.Chromium\tChromium Web Browser\tThe web browser from Chromium project\tflathub
org.gtk.Gtk3theme.CrosAdapta\tCrosAdapta\tChrome OS GTK theme\tflathub
com.ktechpit.orion\tOrion Torrent\tBitTorrent client and video player\tflathub
";

    fn ids(out: &str, query: &str) -> Vec<String> {
        best(&parse_search(out), query).into_iter().map(|a| a.id).collect()
    }

    #[test]
    fn picks_the_app_people_mean() {
        assert_eq!(ids(STEAM, "steam"), ["com.valvesoftware.Steam"]);
        assert_eq!(
            ids(CHROME, "chrome"),
            ["com.google.Chrome", "com.google.ChromeDev", "org.chromium.Chromium"]
        );
        assert_eq!(ids(CHROME, "google chrome"), ["com.google.Chrome"]);
        let two = "org.kde.kalk\tCalculator\tA\tflathub\norg.gnome.Calculator\tCalculator\tB\tflathub\n";
        assert_eq!(ids(two, "calculator").len(), 2, "two apps of that name: ask");
    }

    #[test]
    fn ignores_what_is_not_an_app_from_flathub() {
        assert!(parse_search("No matches found\n").is_empty());
        assert!(parse_search("").is_empty());
        let other = "org.a.App\tApp\tx\tsomewhere\n--from\tApp\tx\tflathub\norg.a.B\tB\tx\tother,flathub\n";
        assert_eq!(
            parse_search(other).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["org.a.B"]
        );
    }

    #[test]
    fn app_ids() {
        for ok in ["com.valvesoftware.Steam", "org.x._a-b", "io.github.a.b_c"] {
            assert!(valid_app_id(ok), "{ok}");
        }
        for bad in [
            "",
            "steam",
            "a.b",
            "--user.a.b",
            "org..x",
            "org.a/b.c",
            "org.a.b c",
            "org.a.$(x)",
            "org.a.1b",
        ] {
            assert!(!valid_app_id(bad), "{bad}");
        }
    }
}
