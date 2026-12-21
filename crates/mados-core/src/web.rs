//! What the browser's address bar (and the assistant's "open a website")
//! does with typed text: a web address to open, or words to search for.
//!
//! Shared by `mados-browser` and `mados-ai` so both agree on what counts as a
//! web address. Only `http`, `https` and the browser's own blank page are
//! ever opened from typed text; `javascript:`, `data:`, `file:` and other
//! schemes are searched for instead, so a pasted line cannot run code in a
//! page or read local files.

/// Search engine used for typed searches (ADR-014): no account, no search
/// history kept by the engine.
pub const SEARCH_URL: &str = "https://duckduckgo.com/?q=";
/// Human name of [`SEARCH_URL`], for hints such as "Search DuckDuckGo".
pub const SEARCH_ENGINE: &str = "DuckDuckGo";
/// Longest typed text that is resolved (longer text is cut).
pub const MAX_INPUT: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A web address to open, normalised (scheme added).
    Url(String),
    /// Words to search for with [`SEARCH_URL`].
    Search(String),
}

impl Target {
    /// The address the browser loads for this target.
    pub fn to_url(&self) -> String {
        match self {
            Target::Url(u) => u.clone(),
            Target::Search(q) => search_url(q),
        }
    }
}

/// The search-results address for `query`.
pub fn search_url(query: &str) -> String {
    format!("{SEARCH_URL}{}", encode_query(query.trim()))
}

/// Percent-encodes a query string value (spaces as `+`).
pub fn encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// True for an absolute `http://` or `https://` address with a host.
pub fn is_web_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    match rest {
        Some(r) => {
            let host = host_part(r);
            !host.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        }
        None => false,
    }
}

/// `host[:port]` of an address without its scheme (no user info).
fn host_part(rest: &str) -> &str {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    // user:password@host is never typed on purpose and hides the real host.
    if authority.contains('@') {
        return "";
    }
    authority
}

fn valid_port(p: &str) -> bool {
    !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()) && p.parse::<u32>().is_ok_and(|n| n <= 65535)
}

fn is_ipv4(h: &str) -> bool {
    let parts: Vec<&str> = h.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

/// Whether `authority` (`host[:port]`) looks like something a person types
/// to reach a website: a domain with a real-looking top-level name, an IPv4
/// address, or `localhost`.
fn looks_like_host(authority: &str) -> bool {
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if port.is_some_and(|p| !valid_port(p)) {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") || is_ipv4(host) {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    let tld = labels[labels.len() - 1];
    labels.iter().all(label_ok) && tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic)
}

/// Decides what typed text means. `None` for empty text.
///
/// * `https://…`, `http://…` → that address.
/// * `example.com`, `example.com/path`, `localhost:8080`, `192.168.1.1` →
///   that address (https, except plain http for `localhost` and IP
///   addresses, which rarely have certificates).
/// * `about:blank` → itself.
/// * anything else (several words, other schemes) → a search.
pub fn resolve(input: &str) -> Option<Target> {
    let text: String = input.trim().chars().take(MAX_INPUT).collect();
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("about:blank") {
        return Some(Target::Url("about:blank".into()));
    }
    if text.chars().any(char::is_whitespace) {
        return Some(Target::Search(text));
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(if is_web_url(&text) {
            Target::Url(text)
        } else {
            Target::Search(text)
        });
    }
    // Any other scheme ("javascript:", "data:", "file:") is searched for.
    if let Some((scheme, _)) = text.split_once(':') {
        let rest = &text[scheme.len() + 1..];
        let port_like = rest.chars().take_while(char::is_ascii_digit).count() > 0;
        if !port_like && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
            return Some(Target::Search(text));
        }
    }
    let authority = host_part(&text);
    if !authority.is_empty() && looks_like_host(authority) {
        let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
        let scheme = if host.eq_ignore_ascii_case("localhost") || is_ipv4(host) {
            "http"
        } else {
            "https"
        };
        return Some(Target::Url(format!("{scheme}://{text}")));
    }
    Some(Target::Search(text))
}

/// Short form of an address for display: host without `www.`.
pub fn display_host(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = host_part(rest);
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.is_empty() {
        url.to_string()
    } else {
        host.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Option<Target> {
        Some(Target::Url(s.into()))
    }
    fn search(s: &str) -> Option<Target> {
        Some(Target::Search(s.into()))
    }

    #[test]
    fn addresses() {
        assert_eq!(resolve("example.com"), url("https://example.com"));
        assert_eq!(
            resolve("  news.ycombinator.com/item?id=1 "),
            url("https://news.ycombinator.com/item?id=1")
        );
        assert_eq!(resolve("https://example.com/a b"), search("https://example.com/a b"));
        assert_eq!(resolve("http://example.com"), url("http://example.com"));
        assert_eq!(resolve("HTTPS://Example.com"), url("HTTPS://Example.com"));
        assert_eq!(resolve("localhost:8080"), url("http://localhost:8080"));
        assert_eq!(resolve("localhost"), url("http://localhost"));
        assert_eq!(resolve("192.168.1.1"), url("http://192.168.1.1"));
        assert_eq!(resolve("example.com:8443/x"), url("https://example.com:8443/x"));
        assert_eq!(resolve("bücher.de"), url("https://bücher.de"));
        assert_eq!(resolve("about:blank"), url("about:blank"));
    }

    #[test]
    fn searches() {
        assert_eq!(resolve(""), None);
        assert_eq!(resolve("   "), None);
        assert_eq!(resolve("weather tomorrow"), search("weather tomorrow"));
        assert_eq!(resolve("rust"), search("rust"));
        assert_eq!(resolve("3.14"), search("3.14"));
        assert_eq!(resolve("example.com:99999"), search("example.com:99999"));
        assert_eq!(resolve("-bad.com"), search("-bad.com"));
        assert_eq!(resolve("1.2.3.999"), search("1.2.3.999"));
    }

    #[test]
    fn dangerous_schemes_are_searched_not_opened() {
        for s in [
            "javascript:alert(1)",
            "data:text/html,<script>x</script>",
            "file:///etc/passwd",
            "about:config",
            "chrome://settings",
            "http://user:pw@evil.example",
            "https://",
        ] {
            assert!(matches!(resolve(s), Some(Target::Search(_))), "{s}");
        }
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("https://a@b.com"));
        assert!(!is_web_url("https://exa mple.com"));
        assert!(is_web_url("https://example.com/path?q=1"));
    }

    #[test]
    fn search_urls() {
        assert_eq!(search_url("a b&c"), "https://duckduckgo.com/?q=a+b%26c");
        assert_eq!(search_url("é"), "https://duckduckgo.com/?q=%C3%A9");
        assert_eq!(Target::Search("x".into()).to_url(), "https://duckduckgo.com/?q=x");
        let long = "a".repeat(5000);
        assert_eq!(resolve(&long), search(&"a".repeat(MAX_INPUT)));
    }

    #[test]
    fn hosts_for_display() {
        assert_eq!(display_host("https://www.example.com/x"), "example.com");
        assert_eq!(display_host("http://localhost:8080/"), "localhost:8080");
        assert_eq!(display_host("about:blank"), "about:blank");
    }
}
