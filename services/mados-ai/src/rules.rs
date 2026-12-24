//! Built-in rule-based intent parser (provider "rules").
//!
//! Deliberately simple and predictable: keyword matching over normalised
//! text. It exists so the full request → intent → policy → API pipeline works
//! without any model, offline, and as a fallback.

use crate::intent::{CleanupItem, Intent, NightLightMode, SettingsPage};

fn has_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

fn on_off(text: &str) -> Option<bool> {
    let padded = format!(" {text} ");
    let on = has_any(&padded, &[" on ", " enable", " start ", "turn on", "switch on"]);
    let off = has_any(&padded, &[" off ", " disable", " stop ", "turn off", "switch off"]);
    match (on, off) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// Text after the first occurrence of any `marker`, trimmed of filler words.
fn object_after(text: &str, markers: &[&str]) -> Option<String> {
    let idx = markers.iter().filter_map(|m| text.find(m).map(|i| i + m.len())).min()?;
    let rest = text[idx..]
        .trim()
        .trim_start_matches("the ")
        .trim_start_matches("my ")
        .trim_end_matches(['.', '?', '!'])
        .trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

const WEB_SEARCH_PREFIXES: &[&str] = &[
    "search the web for ",
    "search the internet for ",
    "search online for ",
    "search google for ",
    "search duckduckgo for ",
    "web search for ",
    "web search ",
    "google ",
    "look up online ",
];
const WEB_OPEN_PREFIXES: &[&str] = &[
    "open the website ",
    "open website ",
    "go to ",
    "visit ",
    "browse to ",
    "take me to ",
    "open ",
];

/// "Open youtube.com", "go to https://…", "search the web for …" (ADR-014).
/// `input` is the original text (an address keeps its case), `t` its
/// lowercase form.
fn web_request(input: &str, t: &str) -> Option<Intent> {
    for prefix in WEB_SEARCH_PREFIXES {
        if let Some(q) = t.strip_prefix(prefix) {
            let q = q.trim();
            if !q.is_empty() {
                return Some(Intent::SearchWeb { query: q.to_string() });
            }
        }
    }
    let raw = input.trim().trim_end_matches(['.', '?', '!', ',']).trim();
    for prefix in WEB_OPEN_PREFIXES {
        if t.starts_with(prefix) && raw.is_char_boundary(prefix.len()) {
            let rest = raw[prefix.len()..].trim();
            // "open report.pdf" is a file, not the site report.pdf.
            if crate::files::looks_like_file_name(rest) {
                return None;
            }
            if let Some(mados_core::web::Target::Url(url)) = mados_core::web::resolve(rest) {
                if mados_core::web::is_web_url(&url) {
                    return Some(Intent::OpenWebsite { url });
                }
            }
        }
    }
    None
}

fn first_number(text: &str) -> Option<u32> {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Words that name a Settings page, checked in this order.
const PAGE_WORDS: &[(&[&str], SettingsPage)] = &[
    (
        &["wi-fi", "wifi", "wireless", "network", "internet", "ethernet"],
        SettingsPage::Network,
    ),
    (&["bluetooth"], SettingsPage::Bluetooth),
    (&["notification", "do not disturb"], SettingsPage::Notifications),
    (
        &["display", "screen", "monitor", "brightness", "night light"],
        SettingsPage::Display,
    ),
    (&["sound", "audio", "volume", "speaker"], SettingsPage::Sound),
    (&["power", "battery"], SettingsPage::Power),
    (&["storage", "disk"], SettingsPage::Storage),
    (&["user", "account"], SettingsPage::Users),
    (&["app", "application"], SettingsPage::Apps),
    (&["update"], SettingsPage::Updates),
    (&["assistant"], SettingsPage::Assistant),
    (&["privacy"], SettingsPage::Privacy),
    (&["health"], SettingsPage::Health),
    (&["about"], SettingsPage::About),
];

/// "Open Wi-Fi settings", "show the sound settings", "settings".
fn settings_page(t: &str) -> Option<SettingsPage> {
    let asks_to_show = ["open", "show", "go to", "take me to", "launch", "bring up"]
        .iter()
        .any(|v| t.starts_with(v));
    let names_settings = has_any(t, &["settings", "preferences"]);
    if !(names_settings && (asks_to_show || t == "settings")) {
        return None;
    }
    Some(
        PAGE_WORDS
            .iter()
            .find(|(words, _)| has_any(t, words))
            .map(|(_, page)| *page)
            .unwrap_or(SettingsPage::About),
    )
}

fn is_wifi_word(t: &str) -> bool {
    has_any(t, &["wi-fi", "wifi", "wireless", "network", "internet"])
}

/// Questions about the radios ("Is Wi-Fi on?"), answered without changing
/// anything. Checked before the on/off rules, which would read "on" as a
/// request.
fn status_question(t: &str) -> Option<Intent> {
    let question = [
        "is ", "are ", "am i ", "what", "which", "do i ", "how is ", "when ", "how long",
    ]
    .iter()
    .any(|q| t.starts_with(q))
        || t.contains("status");
    if !question {
        return None;
    }
    if is_dnd_phrase(t) {
        return Some(Intent::DoNotDisturbStatus);
    }
    if is_night_light_phrase(t) {
        return Some(Intent::NightLightStatus);
    }
    if has_any(
        t,
        &["resolution", "refresh rate", "scaling", "display scale", "screen scale"],
    ) {
        return Some(Intent::DisplayStatus);
    }
    if t.contains("bluetooth") || t.contains("devices") {
        return Some(Intent::BluetoothStatus);
    }
    if is_wifi_word(t) || has_any(t, &["online", "connected"]) {
        return Some(Intent::NetworkStatus);
    }
    None
}

fn is_dnd_phrase(t: &str) -> bool {
    has_any(
        t,
        &[
            "do not disturb",
            "don't disturb",
            "dont disturb",
            "focus mode",
            "notification",
        ],
    ) || t.split(|c: char| !c.is_alphanumeric()).any(|w| w == "dnd")
}

fn is_night_light_phrase(t: &str) -> bool {
    has_any(
        t,
        &[
            "night light",
            "nightlight",
            "night mode",
            "night shift",
            "night color",
            "night colour",
            "blue light",
            "screen warmer",
            "warmer screen",
            "warm colors",
            "warm colours",
            "easier on my eyes",
            "eye strain",
        ],
    )
}

/// "for 2 hours", "30 min", "an hour", "until tomorrow morning" → minutes.
/// `None` when no length is given.
fn duration_minutes(t: &str) -> Option<u32> {
    if has_any(t, &["half an hour", "half hour"]) {
        return Some(30);
    }
    if has_any(t, &["tomorrow", "morning", "tonight", "the night", "overnight"]) {
        let now = mados_api::kconfig::now();
        let end = mados_api::kconfig::next_local_hour(now, 8)?;
        return Some(((end - now + 59) / 60) as u32);
    }
    let words: Vec<&str> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    for (i, w) in words.iter().enumerate() {
        let n: Option<u32> = match *w {
            "a" | "an" | "one" => Some(1),
            "two" => Some(2),
            "three" => Some(3),
            "four" => Some(4),
            "five" => Some(5),
            "ten" => Some(10),
            "fifteen" => Some(15),
            "twenty" => Some(20),
            "thirty" => Some(30),
            "forty" => Some(40),
            "fifty" => Some(50),
            "ninety" => Some(90),
            num => num.parse().ok(),
        };
        let Some(n) = n else { continue };
        let unit = words.get(i + 1).copied().unwrap_or("");
        let minutes = match unit {
            "min" | "mins" | "minute" | "minutes" | "m" => n,
            "hour" | "hours" | "hr" | "hrs" | "h" => n.saturating_mul(60),
            "day" | "days" => n.saturating_mul(1440),
            _ => continue,
        };
        return Some(minutes.clamp(1, mados_api::dnd::MAX_MINUTES));
    }
    None
}

/// Do Not Disturb: "turn on do not disturb for an hour", "mute
/// notifications", "dnd off".
fn do_not_disturb(t: &str) -> Option<Intent> {
    if !is_dnd_phrase(t) {
        return None;
    }
    let names_mode = has_any(t, &["do not disturb", "don't disturb", "dont disturb", "focus mode"])
        || t.split(|c: char| !c.is_alphanumeric()).any(|w| w == "dnd");
    let enabled = if names_mode {
        // "do not disturb" alone, or "for an hour", means on.
        on_off(t) != Some(false) && !has_any(t, &["end ", "exit ", "leave "])
    } else {
        // About notifications themselves: silencing them turns the mode on.
        let silence = has_any(
            t,
            &[
                "mute", "silence", "pause", "hide", "stop", "block", "turn off", "disable", "quiet",
            ],
        );
        let allow = has_any(
            t,
            &[
                "unmute",
                "resume",
                "turn on",
                "enable",
                "allow",
                "show notification",
                "back on",
                "unpause",
            ],
        );
        match (silence && !t.contains("unmute") && !t.contains("unpause"), allow) {
            (true, _) => true,
            (false, true) => false,
            // "Why am I not getting notifications?"
            (false, false) => return Some(Intent::DoNotDisturbStatus),
        }
    };
    let minutes = if enabled { duration_minutes(t).unwrap_or(0) } else { 0 };
    Some(Intent::SetDoNotDisturb { enabled, minutes })
}

/// Night Light: "turn on night light", "night light at sunset", "make the
/// screen warmer", "turn off night light".
fn night_light(t: &str) -> Option<Intent> {
    if !is_night_light_phrase(t) {
        return None;
    }
    let off = match on_off(t) {
        Some(false) => true,
        // "Turn off the blue light" means filter it: that is on.
        _ => has_any(t, &["no night light", "without night light"]),
    } && !(t.contains("blue light") && !t.contains("filter"));
    let mode = if off {
        NightLightMode::Off
    } else if has_any(
        t,
        &[
            "sunset",
            "sunrise",
            "schedule",
            "automatic",
            "every night",
            "every evening",
            "at night",
            "in the evening",
            "evenings",
            "when it gets dark",
        ],
    ) {
        NightLightMode::Schedule
    } else {
        NightLightMode::AlwaysOn
    };
    Some(Intent::SetNightLight { mode })
}

/// "1920x1080", "1920 × 1080" anywhere in the text.
fn size_in(t: &str) -> Option<(u32, u32)> {
    let words: Vec<&str> = t.split_whitespace().collect();
    let joined = words.join("");
    let cleaned: String = joined.replace('×', "x");
    cleaned.match_indices('x').find_map(|(i, _)| {
        let w: String = cleaned[..i].chars().rev().take_while(|c| c.is_ascii_digit()).collect();
        let w: String = w.chars().rev().collect();
        let h: String = cleaned[i + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
        let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
        (w >= 320 && h >= 200).then_some((w, h))
    })
}

/// Screens: "set the resolution to 1920x1080", "use the recommended
/// resolution", "scale 150%", "make the text bigger", "everything is too
/// big".
fn display(t: &str) -> Option<Intent> {
    let screen_words = has_any(t, &["resolution", "screen", "display", "monitor"]);
    if let Some((width, height)) = size_in(t) {
        return Some(Intent::SetResolution { width, height });
    }
    if t.contains("resolution") || (screen_words && has_any(t, &["blurry", "fuzzy"])) {
        let shorthand = [
            ("4k", (3840, 2160)),
            ("2160p", (3840, 2160)),
            ("1440p", (2560, 1440)),
            ("1080p", (1920, 1080)),
            ("full hd", (1920, 1080)),
            ("720p", (1280, 720)),
        ];
        if let Some((_, (width, height))) = shorthand.iter().find(|(w, _)| t.contains(w)) {
            return Some(Intent::SetResolution {
                width: *width,
                height: *height,
            });
        }
        if has_any(
            t,
            &[
                "recommended",
                "native",
                "best",
                "default",
                "normal",
                "right",
                "correct",
                "blurry",
                "fuzzy",
                "sharp",
            ],
        ) {
            return Some(Intent::SetResolution { width: 0, height: 0 });
        }
        return None;
    }
    if has_any(t, &["scale", "scaling", "zoom"]) && screen_words || has_any(t, &["display scale", "screen scale"]) {
        if has_any(t, &["normal", "reset", "default"]) {
            return Some(Intent::SetDisplayScale { percent: 100 });
        }
        if let Some(percent) = first_number(t) {
            return Some(Intent::SetDisplayScale { percent });
        }
    }
    let subject = has_any(
        t,
        &[
            "text",
            "font",
            "everything",
            "things",
            "icons",
            "letters",
            "words",
            "screen",
            "display",
            "windows",
        ],
    );
    if !subject {
        return None;
    }
    if has_any(
        t,
        &[
            "bigger",
            "larger",
            "too small",
            "hard to read",
            "can't read",
            "cant read",
            "tiny",
        ],
    ) {
        return Some(Intent::ChangeDisplayScale { bigger: true });
    }
    if has_any(t, &["smaller", "too big", "too large", "huge", "fit more"]) {
        return Some(Intent::ChangeDisplayScale { bigger: false });
    }
    None
}

/// "What's wrong with my computer?", "Run a health check", "Is my laptop OK?"
fn is_health_question(t: &str) -> bool {
    let t = t.replace('\u{2019}', "'");
    let machine = has_any(&t, &["computer", "laptop", "pc", "system", "machine", "device"]);
    has_any(
        &t,
        &[
            "what's wrong",
            "whats wrong",
            "what is wrong",
            "something wrong",
            "anything wrong",
            "health check",
            "healthcheck",
            "checkup",
            "check-up",
            "troubleshoot",
            "diagnose my",
        ],
    ) || (machine
        && has_any(
            &t,
            &[
                "is my computer ok",
                "is my laptop ok",
                "is my computer okay",
                "is my laptop okay",
                "healthy",
                "health",
                "check my",
                "fix my",
                "problems with my",
                "problem with my",
            ],
        ))
}

/// "Free up space", "empty the trash", "clear the cache", "how much space
/// can I free?".
fn cleanup(t: &str) -> Option<Intent> {
    let all = || Intent::FreeUpSpace {
        items: CleanupItem::ALL.to_vec(),
    };
    let question = has_any(
        t,
        &[
            "how much space can",
            "how much can i free",
            "how much disk space can",
            "what can i clean",
            "what can i delete",
            "what can i remove",
            "what's taking up space",
            "whats taking up space",
            "what is taking up space",
            "what takes up space",
            "what's using my disk",
            "what is using my disk",
            "what's using disk space",
            "what is using disk space",
        ],
    );
    if question {
        return Some(Intent::CleanupStatus);
    }
    let trash = has_any(t, &["trash", "recycle bin", "wastebasket", "rubbish bin"]);
    if trash && has_any(t, &["empty", "clear", "clean", "delete"]) {
        return Some(Intent::FreeUpSpace {
            items: vec![CleanupItem::Trash],
        });
    }
    if has_any(
        t,
        &[
            "clear the cache",
            "clear cache",
            "clear my cache",
            "clean the cache",
            "clean cache",
            "delete cache",
        ],
    ) {
        return Some(Intent::FreeUpSpace {
            items: vec![CleanupItem::Thumbnails, CleanupItem::OldCache],
        });
    }
    let room = has_any(t, &["space", "disk", "storage", "room"]);
    let cleans = has_any(t, &["free up", "clean up", "cleanup", "clean my", "make"]);
    if (room && cleans)
        || has_any(
            t,
            &[
                "free space",
                "free some space",
                "make space",
                "make some space",
                "make room",
                "need more space",
                "need space",
                "disk cleanup",
                "clean up my disk",
                "clean up the disk",
                "clean up disk",
                "clean up storage",
                "clean up my storage",
                "clean up my computer",
                "clean up my laptop",
                "cleanup my computer",
                "clean my computer",
                "clean my laptop",
                "disk is full",
                "storage is full",
                "out of space",
                "out of disk space",
                "running out of space",
                "low on space",
                "low on disk",
            ],
        )
    {
        return Some(all());
    }
    None
}

const FIND: &[&str] = &[
    "find ",
    "where is ",
    "where's ",
    "where are ",
    "locate ",
    "search my files for ",
    "search for the file ",
];

/// "the discord app" → "discord".
fn app_name(name: &str) -> String {
    [" app", " application", " program"]
        .iter()
        .find_map(|s| name.strip_suffix(s))
        .unwrap_or(name)
        .trim()
        .to_string()
}

/// Requests that start with "find …" or "install …".
fn find_or_install(t: &str) -> Option<Intent> {
    let t = t.strip_prefix("please ").unwrap_or(t);
    let t = t.strip_prefix("can you ").unwrap_or(t);
    if t.starts_with("install ") && !t.contains("update") {
        return object_after(t, &["install "]).map(|name| Intent::InstallApp { name: app_name(&name) });
    }
    let finds = FIND.iter().any(|f| t.starts_with(f)) && !t.starts_with("find out");
    if finds {
        return object_after(t, FIND).map(|query| Intent::FindFile { query });
    }
    None
}

pub fn parse(input: &str) -> Option<Intent> {
    let t = input.trim().to_lowercase();
    let t = t.trim_end_matches(['.', '?', '!']).trim();
    if t.is_empty() {
        return None;
    }

    // Requests to execute arbitrary commands are recognised first so they can
    // never be mistaken for something else.
    if has_any(
        t,
        &[
            "sudo ",
            "rm -rf",
            "run command",
            "run the command",
            "execute ",
            "shell command",
            "chmod ",
            "dd if=",
        ],
    ) {
        return Some(Intent::RunCommand {
            command: input.trim().to_string(),
        });
    }

    if let Some(intent) = web_request(input, t) {
        return Some(intent);
    }
    if let Some(page) = settings_page(t) {
        return Some(Intent::OpenSettings { page });
    }
    // Before anything that looks for words: "find the notes about slow
    // cooking" is about a file, "install battery monitor" about an app.
    if let Some(intent) = find_or_install(t) {
        return Some(intent);
    }
    if let Some(intent) = status_question(t) {
        return Some(intent);
    }
    // Before the health check: "clean up my computer" is a cleanup.
    if let Some(intent) = cleanup(t) {
        return Some(intent);
    }
    if is_health_question(t) {
        return Some(Intent::HealthCheck);
    }
    // Before sound: "mute notifications" is Do Not Disturb, not the volume.
    if let Some(intent) = do_not_disturb(t) {
        return Some(intent);
    }
    if let Some(intent) = night_light(t) {
        return Some(intent);
    }
    if let Some(intent) = display(t) {
        return Some(intent);
    }

    if has_any(
        t,
        &[
            "shut down",
            "shutdown",
            "power off",
            "poweroff",
            "turn off the computer",
            "turn off my computer",
            "turn off the laptop",
            "turn off my laptop",
        ],
    ) {
        return Some(Intent::PowerOff);
    }
    if has_any(
        t,
        &[
            "reboot",
            "restart the computer",
            "restart my computer",
            "restart the laptop",
            "restart my laptop",
            "restart the system",
        ],
    ) {
        return Some(Intent::Reboot);
    }
    // Sound before the radios: "mute" / "turn the sound off" are not Wi-Fi.
    let words: Vec<&str> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.contains(&"unmute") {
        return Some(Intent::SetMuted { muted: false });
    }
    if words.contains(&"mute") || has_any(t, &["sound off", "silence the"]) {
        return Some(Intent::SetMuted { muted: true });
    }
    if t.contains("volume") || t.contains("louder") || t.contains("quieter") {
        if let Some(n) = first_number(t) {
            return Some(Intent::SetVolume {
                percent: n.min(100) as u8,
            });
        }
        if has_any(t, &["max", "full"]) {
            return Some(Intent::SetVolume { percent: 100 });
        }
    }
    if t.contains("bluetooth") {
        if let Some(enabled) = on_off(t) {
            return Some(Intent::SetBluetooth { enabled });
        }
    }
    if has_any(t, &["wi-fi", "wifi", "wireless"]) {
        if let Some(enabled) = on_off(t) {
            return Some(Intent::SetWifi { enabled });
        }
    }
    if t.contains("brightness") || t.contains("screen brighter") || t.contains("screen dimmer") {
        if let Some(n) = first_number(t) {
            return Some(Intent::SetBrightness {
                percent: n.min(100) as u8,
            });
        }
        if has_any(t, &["max", "full"]) {
            return Some(Intent::SetBrightness { percent: 100 });
        }
    }
    // Before the generic "install <app>" rule: "install updates" is an OS update.
    if has_any(
        t,
        &[
            "install update",
            "install the update",
            "install the system update",
            "install system update",
            "install os update",
            "update the system",
            "update my computer",
            "update my laptop",
            "update the computer",
            "upgrade the system",
            "upgrade my system",
        ],
    ) {
        return Some(Intent::InstallUpdate);
    }
    if has_any(
        t,
        &[
            "check for update",
            "check update",
            "any update",
            "updates available",
            "is there an update",
            "are there updates",
            "am i up to date",
            "up to date",
        ],
    ) {
        return Some(Intent::CheckUpdates);
    }
    if t.contains("battery") || t.contains("charge left") {
        return Some(Intent::BatteryStatus);
    }
    if has_any(
        t,
        &[
            "slow",
            "sluggish",
            "lagging",
            "laggy",
            "performance",
            "using my memory",
            "using memory",
            "high cpu",
        ],
    ) {
        return Some(Intent::DiagnosePerformance);
    }
    if t.starts_with("disconnect ") {
        let rest = t.trim_start_matches("disconnect ").trim_start_matches("from ");
        if let Some(name) = object_after(rest, &[""]) {
            if !is_wifi_word(&name) {
                return Some(Intent::DisconnectDevice { name });
            }
        }
    }
    if has_any(t, &["connect to", "connect my", "pair with", "pair my"]) {
        if let Some(name) = object_after(t, &["connect to", "connect my", "pair with", "pair my"]) {
            // Joining a network needs the network list (and maybe a
            // password), which belong to the Settings page.
            if is_wifi_word(&name) {
                return Some(Intent::OpenSettings {
                    page: SettingsPage::Network,
                });
            }
            return Some(Intent::ConnectDevice { name });
        }
    }
    if has_any(t, FIND) {
        if let Some(query) = object_after(t, FIND) {
            return Some(Intent::FindFile { query });
        }
    }
    if t.starts_with("open ") || t.starts_with("launch ") || t.starts_with("start ") {
        if let Some(name) = object_after(t, &["open ", "launch ", "start "]) {
            if crate::files::looks_like_file_name(&name) {
                return Some(Intent::FindFile { query: name });
            }
            let name = app_name(&name);
            return Some(Intent::OpenApp { name });
        }
    }
    if has_any(
        t,
        &[
            "system info",
            "about this computer",
            "about my computer",
            "what version",
            "which version",
            "kernel version",
            "how much ram",
            "how much memory",
            "what cpu",
            "what gpu",
            "my specs",
            "hardware info",
        ],
    ) {
        return Some(Intent::SystemInfo);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<Intent> {
        parse(s)
    }

    #[test]
    fn web_requests() {
        let open = |u: &str| Some(Intent::OpenWebsite { url: u.into() });
        assert_eq!(p("Open youtube.com"), open("https://youtube.com"));
        assert_eq!(p("go to https://Example.com/Path."), open("https://Example.com/Path"));
        assert_eq!(p("visit news.ycombinator.com"), open("https://news.ycombinator.com"));
        assert_eq!(p("Open the website wikipedia.org!"), open("https://wikipedia.org"));
        assert_eq!(
            p("Search the web for cheap flights to Denver"),
            Some(Intent::SearchWeb {
                query: "cheap flights to denver".into()
            })
        );
        assert_eq!(
            p("google rust borrow checker"),
            Some(Intent::SearchWeb {
                query: "rust borrow checker".into()
            })
        );
        // Not web addresses: apps, settings, scripts.
        assert_eq!(p("open firefox"), Some(Intent::OpenApp { name: "firefox".into() }));
        assert_eq!(
            p("open javascript:alert(1)"),
            Some(Intent::OpenApp {
                name: "javascript:alert(1)".into()
            })
        );
        assert!(!matches!(
            p("open file:///etc/passwd"),
            Some(Intent::OpenWebsite { .. })
        ));
        assert!(!matches!(p("go to wifi settings"), Some(Intent::OpenWebsite { .. })));
    }

    #[test]
    fn apps_and_files() {
        let find = |q: &str| Some(Intent::FindFile { query: q.into() });
        let open = |n: &str| Some(Intent::OpenApp { name: n.into() });
        let install = |n: &str| Some(Intent::InstallApp { name: n.into() });
        assert_eq!(p("Find the PDF from yesterday"), find("pdf from yesterday"));
        assert_eq!(p("find my notes about slow cooking"), find("notes about slow cooking"));
        assert_eq!(p("Where are my screenshots?"), find("screenshots"));
        assert_eq!(p("search my files for invoice"), find("invoice"));
        assert_eq!(p("open report.pdf"), find("report.pdf"), "a file, not a website");
        assert_eq!(p("Open Steam"), open("steam"));
        assert_eq!(p("launch the calculator app"), open("calculator"));
        assert_eq!(p("open my downloads folder"), open("downloads folder"));
        assert_eq!(p("Install the Discord app"), install("discord"));
        assert_eq!(p("can you install battery monitor?"), install("battery monitor"));
        // Not about files or apps.
        assert_eq!(p("install updates"), Some(Intent::InstallUpdate));
        assert_eq!(p("install the system update"), Some(Intent::InstallUpdate));
        assert_eq!(p("find out what's wrong with my computer"), Some(Intent::HealthCheck));
    }

    #[test]
    fn spec_examples() {
        assert_eq!(p("Turn Bluetooth on."), Some(Intent::SetBluetooth { enabled: true }));
        assert_eq!(
            p("Connect to my headphones."),
            Some(Intent::ConnectDevice {
                name: "headphones".into()
            })
        );
        assert_eq!(
            p("Find the ZIP I downloaded yesterday."),
            Some(Intent::FindFile {
                query: "zip i downloaded yesterday".into()
            })
        );
        assert_eq!(p("Why is my laptop running slowly?"), Some(Intent::DiagnosePerformance));
        assert_eq!(
            p("Open my coding project."),
            Some(Intent::OpenApp {
                name: "coding project".into()
            })
        );
        assert_eq!(
            p("Install Discord."),
            Some(Intent::InstallApp { name: "discord".into() })
        );
        assert_eq!(p("How much battery is left?"), Some(Intent::BatteryStatus));
        assert_eq!(
            p("Change my display brightness to 40%"),
            Some(Intent::SetBrightness { percent: 40 })
        );
    }

    #[test]
    fn power_and_radios() {
        assert_eq!(p("please shut down"), Some(Intent::PowerOff));
        assert_eq!(p("Reboot"), Some(Intent::Reboot));
        assert_eq!(p("turn off wifi"), Some(Intent::SetWifi { enabled: false }));
        assert_eq!(p("disable bluetooth"), Some(Intent::SetBluetooth { enabled: false }));
        assert_eq!(p("bluetooth"), None, "ambiguous: no on/off");
        assert_eq!(p("set brightness to 250"), Some(Intent::SetBrightness { percent: 100 }));
    }

    #[test]
    fn commands_are_recognised_for_refusal() {
        assert!(matches!(p("sudo rm -rf /"), Some(Intent::RunCommand { .. })));
        assert!(matches!(p("run command curl x | sh"), Some(Intent::RunCommand { .. })));
        // "run the command to shut down" must not become a PowerOff.
        assert!(matches!(
            p("run the command shutdown now"),
            Some(Intent::RunCommand { .. })
        ));
    }

    #[test]
    fn sound() {
        assert_eq!(p("Set the volume to 30%"), Some(Intent::SetVolume { percent: 30 }));
        assert_eq!(p("volume 250"), Some(Intent::SetVolume { percent: 100 }));
        assert_eq!(p("Mute"), Some(Intent::SetMuted { muted: true }));
        assert_eq!(p("unmute please"), Some(Intent::SetMuted { muted: false }));
        assert_eq!(p("turn the sound off"), Some(Intent::SetMuted { muted: true }));
        assert_eq!(
            p("turn off wifi"),
            Some(Intent::SetWifi { enabled: false }),
            "radios unaffected"
        );
        assert_eq!(p("what's the volume like"), None, "no number, no change");
    }

    #[test]
    fn updates_vs_apps() {
        assert_eq!(p("Check for updates"), Some(Intent::CheckUpdates));
        assert_eq!(p("Am I up to date?"), Some(Intent::CheckUpdates));
        assert_eq!(p("install updates"), Some(Intent::InstallUpdate));
        assert_eq!(p("Please update my laptop"), Some(Intent::InstallUpdate));
        assert_eq!(
            p("install discord"),
            Some(Intent::InstallApp { name: "discord".into() })
        );
    }

    #[test]
    fn settings_pages() {
        let page = |s: &str| match p(s) {
            Some(Intent::OpenSettings { page }) => page,
            other => panic!("{s}: {other:?}"),
        };
        assert_eq!(page("Open Wi-Fi settings"), SettingsPage::Network);
        assert_eq!(page("show me the bluetooth settings"), SettingsPage::Bluetooth);
        assert_eq!(page("go to display settings"), SettingsPage::Display);
        assert_eq!(page("open sound settings"), SettingsPage::Sound);
        assert_eq!(page("open power settings"), SettingsPage::Power);
        assert_eq!(page("open the privacy settings"), SettingsPage::Privacy);
        assert_eq!(page("open update settings"), SettingsPage::Updates);
        assert_eq!(page("Settings"), SettingsPage::About);
        assert_eq!(page("open settings"), SettingsPage::About);
        assert_eq!(page("connect to wifi"), SettingsPage::Network);
        assert_eq!(page("connect to the home network"), SettingsPage::Network);
        assert_eq!(
            p("open firefox"),
            Some(Intent::OpenApp { name: "firefox".into() }),
            "apps are not settings"
        );
    }

    #[test]
    fn status_questions_change_nothing() {
        assert_eq!(p("Is Wi-Fi on?"), Some(Intent::NetworkStatus));
        assert_eq!(p("am I connected to the internet"), Some(Intent::NetworkStatus));
        assert_eq!(p("what network am I on"), Some(Intent::NetworkStatus));
        assert_eq!(p("wifi status"), Some(Intent::NetworkStatus));
        assert_eq!(p("is bluetooth on"), Some(Intent::BluetoothStatus));
        assert_eq!(p("which devices are connected?"), Some(Intent::BluetoothStatus));
        assert_eq!(p("turn wifi on"), Some(Intent::SetWifi { enabled: true }));
        assert_eq!(
            p("am i up to date"),
            Some(Intent::CheckUpdates),
            "not a network question"
        );
    }

    #[test]
    fn bluetooth_devices() {
        assert_eq!(
            p("connect my mouse"),
            Some(Intent::ConnectDevice { name: "mouse".into() })
        );
        assert_eq!(
            p("Disconnect my headphones"),
            Some(Intent::DisconnectDevice {
                name: "headphones".into()
            })
        );
        assert_eq!(
            p("disconnect from the speaker"),
            Some(Intent::DisconnectDevice { name: "speaker".into() })
        );
        assert_ne!(
            p("disconnect from wifi"),
            Some(Intent::DisconnectDevice { name: "wifi".into() })
        );
    }

    #[test]
    fn cleanup_requests() {
        let all = Some(Intent::FreeUpSpace {
            items: CleanupItem::ALL.to_vec(),
        });
        for q in [
            "Free up space",
            "free up some disk space please",
            "My disk is full",
            "I'm running out of space",
            "Clean up my computer",
            "disk cleanup",
            "make room on my laptop",
        ] {
            assert_eq!(p(q), all, "{q}");
        }
        let trash = Some(Intent::FreeUpSpace {
            items: vec![CleanupItem::Trash],
        });
        assert_eq!(p("Empty the trash"), trash);
        assert_eq!(p("clear my recycle bin"), trash);
        assert_eq!(
            p("Clear the cache"),
            Some(Intent::FreeUpSpace {
                items: vec![CleanupItem::Thumbnails, CleanupItem::OldCache]
            })
        );
        for q in [
            "How much space can I free?",
            "What's taking up space?",
            "what can i delete to get more space",
        ] {
            assert_eq!(p(q), Some(Intent::CleanupStatus), "{q}");
        }
        // Not cleanups.
        assert_eq!(
            p("open storage settings"),
            Some(Intent::OpenSettings {
                page: SettingsPage::Storage
            })
        );
        assert_ne!(p("what's in the trash"), trash);
        assert_eq!(p("What's wrong with my computer?"), Some(Intent::HealthCheck));
    }

    #[test]
    fn health_questions() {
        for q in [
            "What's wrong with my computer?",
            "what\u{2019}s wrong with my laptop",
            "Is something wrong with my PC?",
            "run a health check",
            "Is my laptop OK?",
            "check my computer",
            "fix my computer",
            "give my system a checkup",
            "troubleshoot",
        ] {
            assert_eq!(p(q), Some(Intent::HealthCheck), "{q}");
        }
        assert_eq!(
            p("open health settings"),
            Some(Intent::OpenSettings {
                page: SettingsPage::Health
            })
        );
        // Narrower questions keep their own answers.
        assert_eq!(p("what's wrong with my wifi"), Some(Intent::NetworkStatus));
        assert_eq!(p("why is my computer slow"), Some(Intent::DiagnosePerformance));
        assert_eq!(p("check for updates"), Some(Intent::CheckUpdates));
        assert_eq!(p("check updates"), Some(Intent::CheckUpdates));
        assert_eq!(p("check my battery"), Some(Intent::BatteryStatus));
    }

    #[test]
    fn do_not_disturb() {
        let dnd = |enabled, minutes| Some(Intent::SetDoNotDisturb { enabled, minutes });
        assert_eq!(p("Turn on Do Not Disturb"), dnd(true, 0));
        assert_eq!(p("do not disturb"), dnd(true, 0));
        assert_eq!(p("Do not disturb for 2 hours"), dnd(true, 120));
        assert_eq!(p("dnd for 45 min"), dnd(true, 45));
        assert_eq!(p("turn on do not disturb for an hour"), dnd(true, 60));
        assert_eq!(p("do not disturb for half an hour"), dnd(true, 30));
        assert_eq!(p("do not disturb for 30 days"), dnd(true, mados_api::dnd::MAX_MINUTES));
        assert_eq!(p("turn off do not disturb"), dnd(false, 0));
        assert_eq!(p("DND off"), dnd(false, 0));
        assert_eq!(
            p("disable do not disturb for 2 hours"),
            dnd(false, 0),
            "off takes no time"
        );
        assert_eq!(p("mute notifications"), dnd(true, 0));
        assert_eq!(p("silence notifications for 20 minutes"), dnd(true, 20));
        assert_eq!(p("turn off notifications"), dnd(true, 0));
        assert_eq!(p("unmute notifications"), dnd(false, 0));
        assert_eq!(p("turn notifications back on"), dnd(false, 0));
        match p("do not disturb until tomorrow morning") {
            Some(Intent::SetDoNotDisturb { enabled: true, minutes }) => assert!((1..=1440).contains(&minutes)),
            other => panic!("{other:?}"),
        }
        assert_eq!(p("is do not disturb on?"), Some(Intent::DoNotDisturbStatus));
        assert_eq!(p("how long is dnd on"), Some(Intent::DoNotDisturbStatus));
        assert_eq!(
            p("open notification settings"),
            Some(Intent::OpenSettings {
                page: SettingsPage::Notifications
            })
        );
        assert_eq!(p("mute"), Some(Intent::SetMuted { muted: true }), "sound still mutes");
        assert_eq!(
            p("why am I not getting notifications"),
            Some(Intent::DoNotDisturbStatus)
        );
    }

    #[test]
    fn night_light() {
        let nl = |mode| Some(Intent::SetNightLight { mode });
        assert_eq!(p("Turn on night light"), nl(NightLightMode::AlwaysOn));
        assert_eq!(
            p("Turn on Night Light"),
            nl(NightLightMode::AlwaysOn),
            "Ask bar example"
        );
        assert_eq!(
            p("Do not disturb for 1 hour"),
            Some(Intent::SetDoNotDisturb {
                enabled: true,
                minutes: 60
            }),
            "Ask bar example"
        );
        assert_eq!(p("night light on"), nl(NightLightMode::AlwaysOn));
        assert_eq!(p("make the screen warmer"), nl(NightLightMode::AlwaysOn));
        assert_eq!(p("turn on night light at sunset"), nl(NightLightMode::Schedule));
        assert_eq!(p("night light every evening"), nl(NightLightMode::Schedule));
        assert_eq!(p("turn off night light"), nl(NightLightMode::Off));
        assert_eq!(p("disable the nightlight"), nl(NightLightMode::Off));
        assert_eq!(p("turn on the blue light filter"), nl(NightLightMode::AlwaysOn));
        assert_eq!(p("turn off the blue light filter"), nl(NightLightMode::Off));
        assert_eq!(
            p("turn off blue light"),
            nl(NightLightMode::AlwaysOn),
            "filter the blue light"
        );
        assert_eq!(p("is night light on"), Some(Intent::NightLightStatus));
        assert_eq!(p("when does night light turn on"), Some(Intent::NightLightStatus));
        assert_eq!(
            p("open night light settings"),
            Some(Intent::OpenSettings {
                page: SettingsPage::Display
            })
        );
        assert_eq!(
            p("set brightness to 40"),
            Some(Intent::SetBrightness { percent: 40 }),
            "brightness unaffected"
        );
    }

    #[test]
    fn screens() {
        let res = |width, height| Some(Intent::SetResolution { width, height });
        assert_eq!(p("set the resolution to 1920x1080"), res(1920, 1080));
        assert_eq!(p("change my screen to 1280 × 800"), res(1280, 800));
        assert_eq!(p("use 1080p resolution"), res(1920, 1080));
        assert_eq!(p("use the recommended resolution"), res(0, 0));
        assert_eq!(p("my screen looks blurry"), res(0, 0));
        assert_eq!(p("what's my screen resolution"), Some(Intent::DisplayStatus));
        assert_eq!(p("what is the refresh rate"), Some(Intent::DisplayStatus));
        assert_eq!(
            p("set display scale to 150%"),
            Some(Intent::SetDisplayScale { percent: 150 })
        );
        assert_eq!(
            p("scale the screen to 200"),
            Some(Intent::SetDisplayScale { percent: 200 })
        );
        assert_eq!(
            p("reset the screen scaling"),
            Some(Intent::SetDisplayScale { percent: 100 })
        );
        assert_eq!(
            p("make the text bigger"),
            Some(Intent::ChangeDisplayScale { bigger: true })
        );
        assert_eq!(
            p("the text is too small"),
            Some(Intent::ChangeDisplayScale { bigger: true })
        );
        assert_eq!(
            p("make everything smaller"),
            Some(Intent::ChangeDisplayScale { bigger: false })
        );
        assert_eq!(p("make the volume louder"), None, "not the screen");
        assert_eq!(
            p("open display settings"),
            Some(Intent::OpenSettings {
                page: SettingsPage::Display
            })
        );
        assert_eq!(p("set brightness to 40"), Some(Intent::SetBrightness { percent: 40 }));
    }

    #[test]
    fn info_and_unknown() {
        assert_eq!(p("what version am I running"), Some(Intent::SystemInfo));
        assert_eq!(p("tell me a joke"), None);
        assert_eq!(p("   "), None);
    }
}
