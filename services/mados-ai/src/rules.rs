//! Built-in rule-based intent parser (provider "rules").
//!
//! Deliberately simple and predictable: keyword matching over normalised
//! text. It exists so the full request → intent → policy → API pipeline works
//! without any model, offline, and as a fallback.

use crate::intent::{Intent, SettingsPage};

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
    (&["display", "screen", "monitor", "brightness"], SettingsPage::Display),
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
    let question = ["is ", "are ", "am i ", "what", "which", "do i ", "how is "]
        .iter()
        .any(|q| t.starts_with(q))
        || t.contains("status");
    if !question {
        return None;
    }
    if t.contains("bluetooth") || t.contains("devices") {
        return Some(Intent::BluetoothStatus);
    }
    if is_wifi_word(t) || has_any(t, &["online", "connected"]) {
        return Some(Intent::NetworkStatus);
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

    if let Some(page) = settings_page(t) {
        return Some(Intent::OpenSettings { page });
    }
    if let Some(intent) = status_question(t) {
        return Some(intent);
    }
    if is_health_question(t) {
        return Some(Intent::HealthCheck);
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
    if has_any(t, &["find ", "where is ", "where's ", "locate "]) {
        if let Some(query) = object_after(t, &["find ", "where is ", "where's ", "locate "]) {
            return Some(Intent::FindFile { query });
        }
    }
    if t.starts_with("install ") {
        if let Some(name) = object_after(t, &["install "]) {
            return Some(Intent::InstallApp { name });
        }
    }
    if t.starts_with("open ") || t.starts_with("launch ") || t.starts_with("start ") {
        if let Some(name) = object_after(t, &["open ", "launch ", "start "]) {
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
    fn info_and_unknown() {
        assert_eq!(p("what version am I running"), Some(Intent::SystemInfo));
        assert_eq!(p("tell me a joke"), None);
        assert_eq!(p("   "), None);
    }
}
