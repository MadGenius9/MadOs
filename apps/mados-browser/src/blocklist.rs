//! Built-in ad and tracker blocking (ADR-014).
//!
//! A short list of well-known advertising and tracking servers, written for
//! MadOS (no third-party filter list is bundled). It is compiled into a
//! WebKit content blocker: requests to these servers made *by other sites*
//! are blocked; visiting one of them directly still works. Sites the user
//! allows (Menu → "Allow ads and trackers on this site") are exempt.
//!
//! WebKit's Intelligent Tracking Prevention and the third-party cookie
//! block (see `shared.rs`) work on top of this list.

use serde_json::{json, Value};

/// Identifier of the compiled filter in WebKit's filter store. Bumped when
/// the list changes so an old compiled copy is not reused.
pub const FILTER_ID: &str = "mados-trackers-1";

/// Servers whose third-party requests are blocked (with their subdomains).
pub const TRACKER_DOMAINS: &[&str] = &[
    // Advertising
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "googletagservices.com",
    "adservice.google.com",
    "2mdn.net",
    "amazon-adsystem.com",
    "adnxs.com",
    "criteo.com",
    "criteo.net",
    "taboola.com",
    "outbrain.com",
    "rubiconproject.com",
    "pubmatic.com",
    "openx.net",
    "casalemedia.com",
    "indexww.com",
    "adsrvr.org",
    "moatads.com",
    "adsafeprotected.com",
    "doubleverify.com",
    "serving-sys.com",
    "smartadserver.com",
    "adform.net",
    "teads.tv",
    "media.net",
    "yieldmo.com",
    "sharethrough.com",
    "33across.com",
    "bidswitch.net",
    "contextweb.com",
    "lijit.com",
    "sovrn.com",
    "mathtag.com",
    "ads-twitter.com",
    "ads.linkedin.com",
    "bat.bing.com",
    "zedo.com",
    // Tracking and data brokers
    "google-analytics.com",
    "googletagmanager.com",
    "scorecardresearch.com",
    "quantserve.com",
    "hotjar.com",
    "hotjar.io",
    "chartbeat.com",
    "chartbeat.net",
    "demdex.net",
    "everesttech.net",
    "krxd.net",
    "bluekai.com",
    "exelator.com",
    "agkn.com",
    "rlcdn.com",
    "tapad.com",
    "crwdcntrl.net",
    "analytics.tiktok.com",
    "mixpanel.com",
    "bam.nr-data.net",
];

/// Tracking addresses on servers that also serve useful content (blocked
/// only at these paths): `(host, path prefix)`.
pub const TRACKER_PATHS: &[(&str, &str)] = &[("facebook.com", "/tr"), ("www.facebook.com", "/tr")];

/// Regex for "this host or a subdomain of it" in WebKit's url-filter syntax.
fn host_filter(host: &str, path: &str) -> String {
    let escaped = host.replace('.', "\\.");
    let path = path.replace('.', "\\.");
    format!("^https?://([^/]+\\.)?{escaped}[:/]{}", path.trim_start_matches('/'))
}

/// The WebKit content-blocker rules (JSON), with blocking turned off on the
/// `allowed_sites` (host names the user allowed).
pub fn rules_json(allowed_sites: &[String]) -> String {
    let unless: Vec<String> = allowed_sites
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .map(|h| format!("*{h}"))
        .collect();
    let rule = |filter: String| -> Value {
        let mut trigger = json!({"url-filter": filter, "load-type": ["third-party"]});
        if !unless.is_empty() {
            trigger["unless-domain"] = json!(unless);
        }
        json!({"trigger": trigger, "action": {"type": "block"}})
    };
    let mut rules: Vec<Value> = TRACKER_DOMAINS.iter().map(|d| rule(host_filter(d, ""))).collect();
    rules.extend(TRACKER_PATHS.iter().map(|(h, p)| rule(host_filter(h, p))));
    Value::Array(rules).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_valid_and_scoped() {
        let rules: Vec<Value> = serde_json::from_str(&rules_json(&[])).unwrap();
        assert_eq!(rules.len(), TRACKER_DOMAINS.len() + TRACKER_PATHS.len());
        for r in &rules {
            assert_eq!(r["action"]["type"], "block");
            assert_eq!(r["trigger"]["load-type"], json!(["third-party"]));
            assert!(r["trigger"].get("unless-domain").is_none());
        }
        assert_eq!(
            rules[0]["trigger"]["url-filter"],
            "^https?://([^/]+\\.)?doubleclick\\.net[:/]"
        );
        assert!(rules
            .iter()
            .any(|r| r["trigger"]["url-filter"] == "^https?://([^/]+\\.)?facebook\\.com[:/]tr"));
    }

    #[test]
    fn allowed_sites_are_exempt_and_sanitised() {
        let rules: Vec<Value> =
            serde_json::from_str(&rules_json(&["News.example.com".into(), "bad\"site".into(), "".into()])).unwrap();
        assert_eq!(rules[0]["trigger"]["unless-domain"], json!(["*news.example.com"]));
    }

    #[test]
    fn no_duplicates() {
        let mut d = TRACKER_DOMAINS.to_vec();
        d.sort();
        d.dedup();
        assert_eq!(d.len(), TRACKER_DOMAINS.len());
    }
}
