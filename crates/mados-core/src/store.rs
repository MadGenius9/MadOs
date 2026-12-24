//! The app store: KDE Discover with Flathub (ADR-007).
//!
//! MadOS does not ship its own store. Discover browses and installs Flatpak
//! apps from Flathub, which `mados-flathub.service` adds as a system remote.
//! Apps open the store with one of the fixed [`StoreView`]s below, never with
//! text from the user. (The assistant can install a Flathub app the user
//! names, see `mados-ai`'s `appstore` and ADR-015.)

/// KDE Discover from the base image.
pub const DISCOVER: &str = "/usr/bin/plasma-discover";
/// Flathub's application id for Steam.
pub const STEAM_APP_ID: &str = "com.valvesoftware.Steam";

/// Where the store opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreView {
    /// Discover's start page.
    Home,
    /// The Games category (Discover matches its untranslated name).
    Games,
    /// Steam's page, with its Install button.
    Steam,
}

impl StoreView {
    /// Arguments for [`DISCOVER`].
    pub fn args(self) -> &'static [&'static str] {
        match self {
            StoreView::Home => &[],
            StoreView::Games => &["--category", "Games"],
            StoreView::Steam => &["--application", "appstream://com.valvesoftware.Steam"],
        }
    }

    /// Starts Discover on this view. Errors if Discover is missing or cannot start.
    pub fn open(self) -> std::io::Result<()> {
        std::process::Command::new(DISCOVER)
            .args(self.args())
            .spawn()
            .map(|_| ())
    }
}

/// Whether Discover is installed.
pub fn available() -> bool {
    std::path::Path::new(DISCOVER).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_have_fixed_arguments() {
        assert!(StoreView::Home.args().is_empty());
        assert_eq!(StoreView::Games.args(), ["--category", "Games"]);
        assert_eq!(
            StoreView::Steam.args(),
            ["--application", &format!("appstream://{STEAM_APP_ID}")]
        );
    }
}
