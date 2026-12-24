//! Mock user session: systemd's `StartTransientUnit`, the file manager and
//! the notification server, with the real names, paths and signatures.

use std::sync::{Arc, Mutex};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue};

type Shared<T> = Arc<Mutex<Vec<T>>>;

#[derive(Debug, Clone)]
pub struct Unit {
    pub name: String,
    pub argv: Vec<String>,
    pub flags: Vec<String>,
    job: OwnedObjectPath,
}

struct Systemd {
    units: Shared<Unit>,
    running: Shared<String>,
    jobs: u32,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.systemd1")]
enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    UnitExists(String),
}

type Aux = Vec<(String, Vec<(String, OwnedValue)>)>;

#[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
impl Systemd {
    fn subscribe(&self) {}

    fn start_transient_unit(
        &mut self,
        name: String,
        mode: String,
        properties: Vec<(String, OwnedValue)>,
        _aux: Aux,
    ) -> Result<OwnedObjectPath, Error> {
        assert_eq!(mode, "fail");
        if self.running.lock().unwrap().contains(&name) {
            return Err(Error::UnitExists(name));
        }
        let exec = properties.into_iter().find(|(k, _)| k == "ExecStartEx").unwrap().1;
        assert_eq!(exec.value_signature().to_string(), "a(sasas)");
        let mut exec: Vec<(String, Vec<String>, Vec<String>)> = exec.try_into().unwrap();
        let (path, argv, flags) = exec.pop().unwrap();
        assert_eq!(path, argv[0]);
        self.jobs += 1;
        let job: OwnedObjectPath = ObjectPath::try_from(format!("/org/freedesktop/systemd1/job/{}", self.jobs))
            .unwrap()
            .into();
        self.running.lock().unwrap().push(name.clone());
        self.units.lock().unwrap().push(Unit {
            name,
            argv,
            flags,
            job: job.clone(),
        });
        Ok(job)
    }

    #[zbus(signal)]
    async fn job_removed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        job: OwnedObjectPath,
        unit: &str,
        result: &str,
    ) -> zbus::Result<()>;
}

struct FileManager(Shared<(String, String)>);

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_folders(&self, uris: Vec<String>, _startup_id: String) {
        self.0.lock().unwrap().push(("ShowFolders".into(), uris.concat()));
    }
    fn show_items(&self, uris: Vec<String>, _startup_id: String) {
        self.0.lock().unwrap().push(("ShowItems".into(), uris.concat()));
    }
}

struct Notifications(Shared<String>);

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _app: String,
        _replaces: u32,
        _icon: String,
        summary: String,
        _body: String,
        _actions: Vec<String>,
        _hints: std::collections::HashMap<String, OwnedValue>,
        _timeout: i32,
    ) -> u32 {
        self.0.lock().unwrap().push(summary);
        1
    }
}

pub struct Desktop {
    /// Started units.
    pub units: Shared<Unit>,
    /// File manager calls: method and address.
    pub shown: Shared<(String, String)>,
    /// Notification titles.
    pub notes: Shared<String>,
    running: Shared<String>,
    conn: zbus::Connection,
}

impl Desktop {
    /// Ends a unit's job; it fails when its name contains "broken".
    pub async fn finish(&self, unit: &Unit) {
        self.running.lock().unwrap().retain(|n| *n != unit.name);
        let result = if unit.name.contains("broken") { "failed" } else { "done" };
        let emitter = SignalEmitter::new(&self.conn, "/org/freedesktop/systemd1").unwrap();
        Systemd::job_removed(&emitter, 1, unit.job.clone(), &unit.name, result)
            .await
            .unwrap();
    }
}

pub async fn serve(address: &str) -> Desktop {
    let (units, shown, notes, running) = (
        Shared::default(),
        Shared::default(),
        Shared::default(),
        Shared::default(),
    );
    let systemd = Systemd {
        units: Arc::clone(&units),
        running: Arc::clone(&running),
        jobs: 0,
    };
    let conn = zbus::connection::Builder::address(address)
        .unwrap()
        .serve_at("/org/freedesktop/systemd1", systemd)
        .unwrap()
        .serve_at("/org/freedesktop/FileManager1", FileManager(Arc::clone(&shown)))
        .unwrap()
        .serve_at("/org/freedesktop/Notifications", Notifications(Arc::clone(&notes)))
        .unwrap()
        .name("org.freedesktop.systemd1")
        .unwrap()
        .name("org.freedesktop.FileManager1")
        .unwrap()
        .name("org.freedesktop.Notifications")
        .unwrap()
        .build()
        .await
        .unwrap();
    Desktop {
        units,
        shown,
        notes,
        running,
        conn,
    }
}
