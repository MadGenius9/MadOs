//! Capability registry and policy.
//!
//! Every intent maps to exactly one capability with a fixed risk level.
//! Policy (0.1):
//!
//! * `ReadOnly`: executed immediately.
//! * `Settings`: requires explicit user confirmation.
//! * `Privileged`: requires explicit user confirmation, and is then
//!   authorized again by polkit inside mados-daemon against the user's
//!   identity. The assistant holds no privileges.
//! * `Forbidden`: always denied.
//!
//! Capabilities not yet implemented report `Unsupported` honestly.

use crate::intent::Intent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    ReadOnly,
    Settings,
    Privileged,
    Forbidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capability {
    pub id: &'static str,
    pub risk: Risk,
    pub implemented: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Execute,
    Confirm,
    Unsupported,
    Deny,
}

pub fn capability(intent: &Intent) -> Capability {
    use Risk::*;
    let (id, risk, implemented) = match intent {
        Intent::SystemInfo => ("system.info", ReadOnly, true),
        Intent::BatteryStatus => ("power.battery", ReadOnly, true),
        Intent::DiagnosePerformance => ("system.diagnose", ReadOnly, true),
        // Reads only; the fixes it offers are separate intents with their own rows.
        Intent::HealthCheck => ("system.health", ReadOnly, true),
        Intent::NetworkStatus => ("network.status", ReadOnly, true),
        Intent::BluetoothStatus => ("bluetooth.status", ReadOnly, true),
        Intent::PowerOff => ("power.off", Privileged, true),
        Intent::Reboot => ("power.reboot", Privileged, true),
        Intent::SetWifi { .. } => ("network.wifi.set", Settings, true),
        Intent::SetBluetooth { .. } => ("bluetooth.set", Settings, true),
        Intent::SetBrightness { .. } => ("display.brightness.set", Settings, true),
        Intent::SetVolume { .. } => ("sound.volume.set", Settings, true),
        Intent::SetMuted { .. } => ("sound.mute.set", Settings, true),
        Intent::DoNotDisturbStatus => ("notifications.dnd.status", ReadOnly, true),
        // The user's own notification setting (Plasma's Do Not Disturb).
        Intent::SetDoNotDisturb { .. } => ("notifications.dnd.set", Settings, true),
        Intent::NightLightStatus => ("display.night_light.status", ReadOnly, true),
        // The user's own compositor setting (KWin's Night Light).
        Intent::SetNightLight { .. } => ("display.night_light.set", Settings, true),
        Intent::DisplayStatus => ("display.status", ReadOnly, true),
        // The user's own screens, through the compositor (KWin). After the
        // confirmation the change is kept only if the user keeps it; it goes
        // back by itself otherwise.
        Intent::SetDisplayScale { .. } | Intent::ChangeDisplayScale { .. } => ("display.scale.set", Settings, true),
        Intent::SetResolution { .. } => ("display.resolution.set", Settings, true),
        // Fetches metadata only; authorized by polkit updates.check.
        Intent::CheckUpdates => ("updates.check", ReadOnly, true),
        // Admin authentication again in mados-daemon (polkit updates.apply).
        Intent::InstallUpdate => ("updates.install", Privileged, true),
        // Sizes only; the cleanup it offers is FreeUpSpace below.
        Intent::CleanupStatus => ("storage.cleanup.status", ReadOnly, true),
        // Deletes files: always confirmed with the amounts; system items are
        // authorized again by mados-daemon (polkit org.mados.system.cleanup).
        Intent::FreeUpSpace { .. } => ("storage.cleanup", Privileged, true),
        // Confirmation, then systemd's own polkit check (administrator for
        // system services); only currently failed units.
        Intent::RestartService { .. } => ("system.service.restart", Privileged, true),
        Intent::ConnectDevice { .. } => ("bluetooth.connect", Settings, true),
        Intent::DisconnectDevice { .. } => ("bluetooth.disconnect", Settings, true),
        // Shows a window and changes nothing, like the user clicking the
        // launcher; the page itself asks before any change.
        Intent::OpenSettings { .. } => ("settings.open", ReadOnly, true),
        Intent::FindFile { .. } => ("files.search", ReadOnly, true),
        // Shows a page in the browser, like the user typing the address; the
        // system does not change (ADR-014).
        Intent::OpenWebsite { .. } => ("web.open", ReadOnly, true),
        Intent::SearchWeb { .. } => ("web.search", ReadOnly, true),
        // Shows a window, like the user clicking the app or file. Programs
        // among the user's files are never opened (ADR-015).
        Intent::OpenApp { .. } => ("apps.open", ReadOnly, true),
        Intent::OpenFile { .. } => ("files.open", ReadOnly, true),
        Intent::ShowInFolder { .. } => ("files.show", ReadOnly, true),
        // Looked up first, then asked with the app's full name and id;
        // Flatpak's own polkit rules authorize the install again.
        Intent::InstallApp { .. } | Intent::InstallStoreApp { .. } => ("apps.install", Privileged, true),
        Intent::RunCommand { .. } => ("system.command", Forbidden, false),
    };
    Capability { id, risk, implemented }
}

pub fn decide(intent: &Intent) -> Decision {
    let cap = capability(intent);
    match (cap.risk, cap.implemented) {
        (Risk::Forbidden, _) => Decision::Deny,
        (_, false) => Decision::Unsupported,
        (Risk::ReadOnly, true) => Decision::Execute,
        (Risk::Settings | Risk::Privileged, true) => Decision::Confirm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::SettingsPage;

    #[test]
    fn policy_table() {
        assert_eq!(decide(&Intent::BatteryStatus), Decision::Execute);
        assert_eq!(decide(&Intent::Reboot), Decision::Confirm);
        assert_eq!(decide(&Intent::SetBluetooth { enabled: true }), Decision::Confirm);
        assert_eq!(decide(&Intent::InstallApp { name: "x".into() }), Decision::Confirm);
        assert_eq!(
            decide(&Intent::InstallStoreApp {
                id: "org.x.Y".into(),
                name: "Y".into()
            }),
            Decision::Confirm
        );
        assert_eq!(decide(&Intent::OpenApp { name: "x".into() }), Decision::Execute);
        assert_eq!(decide(&Intent::FindFile { query: "x".into() }), Decision::Execute);
        assert_eq!(decide(&Intent::RunCommand { command: "ls".into() }), Decision::Deny);
        assert_eq!(decide(&Intent::InstallUpdate), Decision::Confirm);
        assert_eq!(decide(&Intent::NetworkStatus), Decision::Execute);
        assert_eq!(decide(&Intent::HealthCheck), Decision::Execute);
        assert_eq!(decide(&Intent::CleanupStatus), Decision::Execute);
        assert_eq!(
            decide(&Intent::FreeUpSpace {
                items: vec![crate::intent::CleanupItem::Trash]
            }),
            Decision::Confirm
        );
        assert_eq!(decide(&Intent::DoNotDisturbStatus), Decision::Execute);
        assert_eq!(decide(&Intent::NightLightStatus), Decision::Execute);
        assert_eq!(decide(&Intent::DisplayStatus), Decision::Execute);
        assert_eq!(decide(&Intent::SetDisplayScale { percent: 150 }), Decision::Confirm);
        assert_eq!(decide(&Intent::ChangeDisplayScale { bigger: true }), Decision::Confirm);
        assert_eq!(
            decide(&Intent::SetResolution {
                width: 1920,
                height: 1080
            }),
            Decision::Confirm
        );
        assert_eq!(
            decide(&Intent::SetDoNotDisturb {
                enabled: true,
                minutes: 60
            }),
            Decision::Confirm
        );
        assert_eq!(
            decide(&Intent::SetNightLight {
                mode: crate::intent::NightLightMode::AlwaysOn
            }),
            Decision::Confirm
        );
        assert_eq!(
            decide(&Intent::RestartService {
                unit: "cups.service".into(),
                user: false
            }),
            Decision::Confirm
        );
        assert_eq!(decide(&Intent::ConnectDevice { name: "x".into() }), Decision::Confirm);
        assert_eq!(
            decide(&Intent::DisconnectDevice { name: "x".into() }),
            Decision::Confirm
        );
        assert_eq!(
            decide(&Intent::OpenSettings {
                page: SettingsPage::Network
            }),
            Decision::Execute
        );
    }

    #[test]
    fn nothing_privileged_executes_without_confirmation() {
        let all = [
            Intent::SystemInfo,
            Intent::BatteryStatus,
            Intent::DiagnosePerformance,
            Intent::HealthCheck,
            Intent::NetworkStatus,
            Intent::BluetoothStatus,
            Intent::RestartService {
                unit: "x.service".into(),
                user: true,
            },
            Intent::PowerOff,
            Intent::Reboot,
            Intent::SetWifi { enabled: true },
            Intent::SetBluetooth { enabled: true },
            Intent::SetBrightness { percent: 50 },
            Intent::SetVolume { percent: 10 },
            Intent::SetMuted { muted: true },
            Intent::DoNotDisturbStatus,
            Intent::SetDoNotDisturb {
                enabled: false,
                minutes: 0,
            },
            Intent::NightLightStatus,
            Intent::SetNightLight {
                mode: crate::intent::NightLightMode::Off,
            },
            Intent::DisplayStatus,
            Intent::SetDisplayScale { percent: 200 },
            Intent::ChangeDisplayScale { bigger: false },
            Intent::SetResolution { width: 0, height: 0 },
            Intent::CheckUpdates,
            Intent::InstallUpdate,
            Intent::CleanupStatus,
            Intent::FreeUpSpace {
                items: mados_api::cleanup::Item::ALL.to_vec(),
            },
            Intent::ConnectDevice { name: "x".into() },
            Intent::DisconnectDevice { name: "x".into() },
            Intent::OpenSettings {
                page: SettingsPage::Privacy,
            },
            Intent::FindFile { query: "x".into() },
            Intent::OpenApp { name: "x".into() },
            Intent::InstallApp { name: "x".into() },
            Intent::OpenFile { path: "/x".into() },
            Intent::ShowInFolder { path: "/x".into() },
            Intent::InstallStoreApp {
                id: "org.x.Y".into(),
                name: "Y".into(),
            },
            Intent::RunCommand { command: "x".into() },
        ];
        for i in &all {
            if decide(i) == Decision::Execute {
                assert_eq!(capability(i).risk, Risk::ReadOnly, "{i:?}");
            }
        }
    }
}
