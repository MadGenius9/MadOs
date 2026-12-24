//! Starting apps, files and installs through the user's service manager
//! (ADR-015).
//!
//! The assistant starts nothing itself: it asks the user's systemd for a
//! transient unit, the way Plasma starts apps. Each unit runs one of three
//! fixed programs with fixed arguments and one checked value: the id of an
//! installed app, the address of a file found in the home folder, or a
//! Flathub app id. So apps don't inherit the assistant's restrictions
//! (`NoNewPrivileges` would break `sudo` in a terminal) and don't stop when it does.

use crate::appstore::{valid_app_id, FLATPAK, REMOTE};
use futures_util::StreamExt;
use std::sync::atomic::{AtomicU64, Ordering};
use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::Connection;

/// Starts an installed app by its desktop file id, as KDE's launcher does.
pub const KSTART: &str = "/usr/bin/kstart";
/// Opens a file with the user's default app for its type.
pub const KDE_OPEN: &str = "/usr/bin/kde-open";

/// `(path, argv, flags)` of `ExecStartEx`.
type Exec<'a> = (&'a str, Vec<&'a str>, Vec<&'a str>);

async fn manager(session: &Connection) -> zbus::Result<zbus::Proxy<'static>> {
    zbus::Proxy::new(
        session,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await
}

async fn start_unit(
    manager: &zbus::Proxy<'_>,
    unit: &str,
    description: &str,
    argv: &[&str],
    app: bool,
) -> zbus::Result<OwnedObjectPath> {
    // "no-env-expand": a "$" in a file name stays a "$".
    let exec: Vec<Exec> = vec![(argv[0], argv.to_vec(), vec!["no-env-expand"])];
    let mut props: Vec<(&str, Value)> = vec![
        ("Description", description.into()),
        ("ExecStartEx", exec.into()),
        ("CollectMode", "inactive-or-failed".into()),
    ];
    if app {
        // The launcher hands over to the app and exits; the unit lives as
        // long as anything it started.
        props.push(("Type", "exec".into()));
        props.push(("ExitType", "cgroup".into()));
        props.push(("Slice", "app.slice".into()));
    } else {
        // The job ends when the program does.
        props.push(("Type", "oneshot".into()));
    }
    let aux: Vec<(&str, Vec<(&str, Value)>)> = Vec::new();
    manager.call("StartTransientUnit", &(unit, "fail", props, aux)).await
}

fn describe(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(_, Some(msg), _) => msg.clone(),
        other => other.to_string(),
    }
}

async fn start_app(session: &Connection, description: &str, argv: &[&str]) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let unit = format!(
        "app-mados-launch-{}-{}.service",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let m = manager(session).await.map_err(|e| describe(&e))?;
    start_unit(&m, &unit, description, argv, true)
        .await
        .map(|_| ())
        .map_err(|e| describe(&e))
}

/// Starts the installed app with desktop file id `id` (from
/// `mados_core::apps::installed`).
pub async fn app(session: &Connection, id: &str) -> Result<(), String> {
    if id.is_empty() || id.starts_with('-') || id.contains(['/', '\0']) {
        return Err("invalid app".into());
    }
    start_app(session, id, &[KSTART, "--application", id]).await
}

/// Opens a `file://` address in the user's default app.
pub async fn file(session: &Connection, uri: &str) -> Result<(), String> {
    if !uri.starts_with("file:///") {
        return Err("invalid file".into());
    }
    start_app(session, "Open a file", &[KDE_OPEN, uri]).await
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstallError {
    /// This app is being installed right now.
    AlreadyRunning,
    Refused(String),
}

/// Starts installing `id` from Flathub for all users. Flatpak's own polkit
/// rules decide whether the user may. Returns a future that ends with
/// whether the install worked.
pub async fn install(
    session: &Connection,
    id: &str,
) -> Result<impl std::future::Future<Output = bool> + Send + 'static, InstallError> {
    if !valid_app_id(id) {
        return Err(InstallError::Refused("invalid app".into()));
    }
    let refused = |e: zbus::Error| match &e {
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.systemd1.UnitExists" => {
            InstallError::AlreadyRunning
        }
        e => InstallError::Refused(describe(e)),
    };
    let m = manager(session).await.map_err(refused)?;
    // Listen before starting, so the end cannot be missed.
    let _ = m.call::<_, _, ()>("Subscribe", &()).await;
    let mut removed = m.receive_signal("JobRemoved").await.map_err(refused)?;
    let argv = [FLATPAK, "install", "--system", "--assumeyes", "--app", REMOTE, id];
    // One unit name per app, so it cannot be installed twice at once.
    let unit = format!("mados-install-{id}.service");
    let job = start_unit(&m, &unit, &format!("Install {id}"), &argv, false)
        .await
        .map_err(refused)?;
    Ok(async move {
        while let Some(msg) = removed.next().await {
            if let Ok((_, path, _, result)) = msg.body().deserialize::<(u32, OwnedObjectPath, String, String)>() {
                if path == job {
                    return result == "done";
                }
            }
        }
        false
    })
}

/// Shows a desktop notification (kept in the history when nobody looks).
pub async fn notify(session: &Connection, summary: &str, body: &str) -> zbus::Result<()> {
    let app = mados_core::Product::load().display_name();
    let hints: std::collections::HashMap<&str, Value> = Default::default();
    session
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                app.as_str(),
                0u32,
                "system-software-install",
                summary,
                body,
                Vec::<&str>::new(),
                hints,
                -1i32,
            ),
        )
        .await
        .map(|_| ())
}
