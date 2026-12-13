//! Language providers turn free text into a structured [`Intent`].
//!
//! Providers are interchangeable (rules, local model, cloud model). They are
//! *interpreters only*: their output passes through strict deserialization
//! ([`Intent::from_provider_json`]) and the policy in [`crate::policy`]; a
//! provider can never cause execution directly.
//!
//! `rules` (offline, the default) and the opt-in `claude` brain
//! ([`crate::brain`]) exist. Credentials come from the user's keyring at
//! runtime and are never stored in this repository or in plain-text config.

use crate::intent::Intent;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    /// True when requests are interpreted on this device (nothing is sent
    /// over the network). Shown to the user in Settings → Privacy.
    fn is_local(&self) -> bool;
    /// `Ok(None)`: no action matches. `Err`: the provider could not answer
    /// (offline, rejected key…); the assistant then falls back to the rules.
    fn interpret(&self, text: &str) -> Result<Option<Intent>, String>;
}

pub struct RulesProvider;

impl Provider for RulesProvider {
    fn name(&self) -> &str {
        "rules"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn interpret(&self, text: &str) -> Result<Option<Intent>, String> {
        Ok(crate::rules::parse(text))
    }
}

/// `~/.config/mados/assistant.toml`
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Config {
    #[serde(default)]
    pub provider: Option<String>,
}

impl Config {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Writes the file, replacing it atomically.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = toml::to_string(self).map_err(std::io::Error::other)?;
        let text = format!(
            "# Assistant settings, written by the assistant (Settings → Assistant).\n\
# provider: \"rules\" (offline, default) or \"claude\" (opt-in AI brain;\n\
# the API key is kept in your keyring, never here).\n{body}"
        );
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    pub fn default_path() -> Option<std::path::PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))?;
        Some(base.join("mados/assistant.toml"))
    }
}

/// Builds the configured provider. Unknown or unavailable providers fall back
/// to `rules` and say so, rather than failing.
pub fn from_config(cfg: &Config) -> (Arc<dyn Provider>, Option<String>) {
    match cfg.provider.as_deref() {
        None | Some("rules") => (Arc::new(RulesProvider), None),
        Some("claude") => (Arc::new(claude_from_keyring()), None),
        Some(other) => (
            Arc::new(RulesProvider),
            Some(format!(
                "provider {other:?} is not available in this build; using \"rules\""
            )),
        ),
    }
}

/// The AI brain, reading its key from the user's keyring when first needed.
pub fn claude_from_keyring() -> crate::brain::ClaudeProvider {
    crate::brain::ClaudeProvider::new(Box::new(|| {
        crate::keyring::Keyring::session()
            .and_then(|k| k.load())
            .map_err(|e| e.to_string())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mados/assistant.toml");
        assert_eq!(Config::load(&path).provider, None);
        Config {
            provider: Some("claude".into()),
        }
        .save(&path)
        .unwrap();
        assert_eq!(Config::load(&path).provider.as_deref(), Some("claude"));
        let (p, warning) = from_config(&Config::load(&path));
        assert_eq!((p.name(), p.is_local(), warning), ("claude", false, None));
        let (p, warning) = from_config(&Config {
            provider: Some("gpt".into()),
        });
        assert_eq!(p.name(), "rules");
        assert!(warning.is_some());
    }
}
