//! Stable technical identifiers.
//!
//! These are API identifiers, not branding: they use the codename and are kept
//! stable so that renaming the product (product/product.toml) never breaks the
//! system API. See docs/architecture/overview.md ("Naming").

/// Directory holding installed MadOS data files.
pub const DATA_DIR: &str = "/usr/lib/mados";
/// Installed product metadata.
pub const PRODUCT_FILE: &str = "/usr/lib/mados/product.toml";
/// Installed build metadata (written at image build time).
pub const BUILD_INFO_FILE: &str = "/usr/lib/mados/build-info.json";

/// System-bus service exposing controlled system operations.
pub const SYSTEM_BUS_NAME: &str = "org.mados.System1";
pub const SYSTEM_OBJECT_PATH: &str = "/org/mados/System1";
pub const SYSTEM_INTERFACE: &str = "org.mados.System1";

/// Session-bus service for the assistant.
pub const ASSISTANT_BUS_NAME: &str = "org.mados.Assistant1";
pub const ASSISTANT_OBJECT_PATH: &str = "/org/mados/Assistant1";

/// Application id (and session-bus name) of the Ask bar, `mados-ask`.
pub const ASK_APP_ID: &str = "org.mados.Ask";
/// Application id (and session-bus name) of the web browser,
/// `mados-browser` (ADR-014). Its GApplication actions `open-url` and
/// `search` (string parameter) are how the assistant opens pages.
pub const BROWSER_APP_ID: &str = "org.mados.Browser";
pub const BROWSER_OBJECT_PATH: &str = "/org/mados/Browser";

/// Default global shortcut that opens the Ask bar (KDE key-sequence syntax,
/// `X-KDE-Shortcuts` in its kglobalaccel desktop file).
pub const ASK_SHORTCUT: &str = "Meta+Space";

/// Plasma packages of the desktop look (ADR-012), as scripts/theme.py stages
/// them: the Ask button widget and the live wallpaper.
pub const THEME_ASK_APPLET: &str = "org.mados.askbutton";
pub const THEME_WALLPAPER_PLUGIN: &str = "org.mados.lightning";
pub const THEME_LOOK_AND_FEEL: &str = "org.mados.desktop";

/// polkit action ids (see system/usr/share/polkit-1/actions/org.mados.system.policy).
pub const ACTION_POWER: &str = "org.mados.system.power";
/// Check the update source for a newer image (network fetch of metadata).
pub const ACTION_UPDATES_CHECK: &str = "org.mados.system.updates.check";
/// Stage an update or switch to the rollback deployment (admin auth).
pub const ACTION_UPDATES_APPLY: &str = "org.mados.system.updates.apply";
/// Clean old system logs, crash reports and unused Flatpak runtimes (admin auth).
pub const ACTION_CLEANUP: &str = "org.mados.system.cleanup";
