//! Serves mock NetworkManager, BlueZ, AccountsService, logind, UPower,
//! power profiles, systemd, PowerDevil, KWin Night Light and Plasma's
//! notification server on the bus
//! in $DBUS_SYSTEM_BUS_ADDRESS, for developing Settings without a full system:
//!
//!   addr=$(dbus-daemon --session --print-address=1 --fork)
//!   DBUS_SYSTEM_BUS_ADDRESS=$addr cargo run -p mados-api --example mock-system-services &
//!   DBUS_SYSTEM_BUS_ADDRESS=$addr cargo run -p mados-settings -- --page=network
//!
//! MOCK_DENY=1 makes every mock refuse changes, like polkit would.
//! MOCK_NO_BATTERY=1 serves a desktop virtual machine instead of a laptop.
//! MOCK_FAILED_UNITS=cups.service=CUPS Scheduler,… makes systemd report
//! failed units (Health check); restarting one clears it unless its name
//! contains "broken".
//! MOCK_NIGHT_LIGHT_UNAVAILABLE=1 serves a display that can't change colours
//! (a VM). The mock KWin and Plasma read Night Light and Do Not Disturb from
//! $XDG_CONFIG_HOME (or ~/.config) when the settings change signal arrives.

#[path = "../tests/common/mod.rs"]
mod common;

fn main() {
    let address = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").expect("set DBUS_SYSTEM_BUS_ADDRESS to a private bus");
    let deny = std::env::var_os("MOCK_DENY").is_some();
    let battery = std::env::var_os("MOCK_NO_BATTERY").is_none();
    zbus::block_on(async {
        let _nm = common::mock_nm::serve(&address, deny).await;
        let _bt = common::mock_bluez::serve(&address, deny).await;
        let _acc = common::mock_accounts::serve(&address).await;
        let _logind = common::mock_logind::serve(&address, deny).await;
        // PowerDevil lives on the session bus; set DBUS_SESSION_BUS_ADDRESS
        // to the same private bus for Settings to reach it.
        let _power = common::mock_power::serve(&address, battery, deny).await;
        let config_dir = mados_api::kconfig::user_config("").expect("HOME or XDG_CONFIG_HOME");
        let colours = std::env::var_os("MOCK_NIGHT_LIGHT_UNAVAILABLE").is_none();
        let _kde = common::mock_kde::serve(&address, config_dir, colours).await;
        eprintln!("mock system services serving on {address}");
        std::future::pending::<()>().await;
    });
}
