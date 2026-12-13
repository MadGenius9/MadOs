//! The user's keyring, through the freedesktop Secret Service API
//! (`org.freedesktop.secrets` on the session bus; KWallet serves it on the
//! Plasma desktop). Holds the Anthropic API key for the opt-in AI brain, so
//! the key is never written to a plain-text file.
//!
//! Only one item is ever touched: the one with [`ATTRIBUTES`]. Secrets travel
//! over the session bus with the "plain" algorithm (the bus is local to the
//! user's session); they are never logged.

use std::collections::HashMap;
use zbus::blocking::Connection;
use zbus::proxy;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
/// Names that start KDE's Secret Service provider (ksecretd).
const KDE_ACTIVATABLE: [&str; 1] = ["org.kde.secretservicecompat"];

/// Attributes that identify the API key item.
pub const ATTRIBUTES: [(&str, &str); 2] = [("xdg:schema", "org.mados.Assistant.ApiKey"), ("provider", "anthropic")];

/// The item's label as shown in the keyring app (KWallet Manager).
pub const LABEL: &str = "Assistant: Anthropic API key";

type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

#[proxy(
    interface = "org.freedesktop.Secret.Service",
    default_service = "org.freedesktop.secrets",
    default_path = "/org/freedesktop/secrets"
)]
trait SecretService {
    fn open_session(&self, algorithm: &str, input: &Value<'_>) -> zbus::Result<(OwnedValue, OwnedObjectPath)>;
    fn search_items(
        &self,
        attributes: HashMap<&str, &str>,
    ) -> zbus::Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>;
    fn unlock(
        &self,
        objects: &[zbus::zvariant::ObjectPath<'_>],
    ) -> zbus::Result<(Vec<OwnedObjectPath>, OwnedObjectPath)>;
    fn read_alias(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
    fn create_collection(
        &self,
        properties: HashMap<&str, Value<'_>>,
        alias: &str,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
}

#[proxy(
    interface = "org.freedesktop.Secret.Collection",
    default_service = "org.freedesktop.secrets"
)]
trait Collection {
    fn create_item(
        &self,
        properties: HashMap<&str, Value<'_>>,
        secret: &(zbus::zvariant::ObjectPath<'_>, Vec<u8>, Vec<u8>, &str),
        replace: bool,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
}

#[proxy(
    interface = "org.freedesktop.Secret.Item",
    default_service = "org.freedesktop.secrets"
)]
trait Item {
    fn get_secret(&self, session: &zbus::zvariant::ObjectPath<'_>) -> zbus::Result<Secret>;
    fn delete(&self) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.Secret.Prompt",
    default_service = "org.freedesktop.secrets"
)]
trait Prompt {
    fn prompt(&self, window_id: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    fn completed(&self, dismissed: bool, result: Value<'_>) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.Secret.Session",
    default_service = "org.freedesktop.secrets"
)]
trait Session {
    fn close(&self) -> zbus::Result<()>;
}

/// Why the keyring could not be used, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringError(pub String);

impl std::fmt::Display for KeyringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err(what: &str, e: zbus::Error) -> KeyringError {
    match &e {
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => {
            KeyringError("no keyring is running in this session".into())
        }
        _ => KeyringError(format!("{what}: {e}")),
    }
}

/// A Secret Service client on one session-bus connection.
pub struct Keyring {
    conn: Connection,
}

impl Keyring {
    pub fn session() -> Result<Self, KeyringError> {
        Connection::session()
            .map(|conn| Self { conn })
            .map_err(|e| err("session bus", e))
    }

    pub fn with_connection(conn: Connection) -> Self {
        Self { conn }
    }

    fn service(&self) -> Result<SecretServiceProxyBlocking<'_>, KeyringError> {
        self.start();
        SecretServiceProxyBlocking::new(&self.conn).map_err(|e| err("keyring", e))
    }

    /// `org.freedesktop.secrets` is not D-Bus activatable on Plasma: KDE's
    /// ksecretd provides it once started through its own name. Start it if
    /// nobody owns the name yet.
    fn start(&self) {
        let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&self.conn) else {
            return;
        };
        let name = zbus::names::BusName::try_from(SERVICE).expect("valid name");
        if dbus.name_has_owner(name.clone()).unwrap_or(true) {
            return;
        }
        for activatable in KDE_ACTIVATABLE {
            let Ok(n) = zbus::names::WellKnownName::try_from(activatable) else {
                continue;
            };
            if dbus.start_service_by_name(n, 0).is_ok() && dbus.name_has_owner(name.clone()).unwrap_or(false) {
                return;
            }
        }
    }

    /// The default collection, created (with the keyring's own prompt, e.g.
    /// KWallet's "new wallet" dialog) when the user has none yet.
    fn default_collection(&self) -> Result<OwnedObjectPath, KeyringError> {
        let service = self.service()?;
        let collection = service
            .read_alias("default")
            .map_err(|e| err("finding the default keyring", e))?;
        if collection.as_str() != "/" {
            return Ok(collection);
        }
        let mut props: HashMap<&str, Value<'_>> = HashMap::new();
        props.insert(
            "org.freedesktop.Secret.Collection.Label",
            Value::from("Default keyring"),
        );
        let (created, prompt) = service
            .create_collection(props, "default")
            .map_err(|e| err("creating a keyring", e))?;
        if created.as_str() != "/" {
            return Ok(created);
        }
        if !self.run_prompt(&prompt)? {
            return Err(KeyringError("creating a keyring was cancelled".into()));
        }
        let collection = service
            .read_alias("default")
            .map_err(|e| err("finding the default keyring", e))?;
        if collection.as_str() == "/" {
            return Err(KeyringError("the keyring has no default collection".into()));
        }
        Ok(collection)
    }

    fn attributes() -> HashMap<&'static str, &'static str> {
        ATTRIBUTES.into_iter().collect()
    }

    /// Paths of the stored key items: (unlocked, locked).
    fn find(&self) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), KeyringError> {
        self.service()?
            .search_items(Self::attributes())
            .map_err(|e| err("searching the keyring", e))
    }

    /// True when a key is stored. Never prompts and never reads the secret.
    pub fn has_key(&self) -> Result<bool, KeyringError> {
        let (unlocked, locked) = self.find()?;
        Ok(!unlocked.is_empty() || !locked.is_empty())
    }

    /// Runs a Secret Service prompt (e.g. KWallet's unlock dialog) and waits
    /// for the user. Returns false when the user dismissed it.
    fn run_prompt(&self, path: &OwnedObjectPath) -> Result<bool, KeyringError> {
        if path.as_str() == "/" {
            return Ok(true);
        }
        let prompt = PromptProxyBlocking::builder(&self.conn)
            .path(path.clone())
            .and_then(|b| b.build())
            .map_err(|e| err("keyring prompt", e))?;
        let mut completed = prompt.receive_completed().map_err(|e| err("keyring prompt", e))?;
        prompt.prompt("").map_err(|e| err("keyring prompt", e))?;
        let signal = completed
            .next()
            .ok_or_else(|| KeyringError("the keyring prompt went away".into()))?;
        let args = signal.args().map_err(|e| err("keyring prompt", e))?;
        Ok(!args.dismissed)
    }

    fn unlock(&self, objects: &[OwnedObjectPath]) -> Result<(), KeyringError> {
        if objects.is_empty() {
            return Ok(());
        }
        let refs: Vec<_> = objects.iter().map(|p| p.as_ref()).collect();
        let (_, prompt) = self
            .service()?
            .unlock(&refs)
            .map_err(|e| err("unlocking the keyring", e))?;
        if self.run_prompt(&prompt)? {
            Ok(())
        } else {
            Err(KeyringError("the keyring stayed locked".into()))
        }
    }

    fn open_session(&self) -> Result<OwnedObjectPath, KeyringError> {
        let (_, session) = self
            .service()?
            .open_session("plain", &Value::from(""))
            .map_err(|e| err("opening a keyring session", e))?;
        Ok(session)
    }

    fn close_session(&self, session: OwnedObjectPath) {
        if let Ok(p) = SessionProxyBlocking::builder(&self.conn)
            .path(session)
            .and_then(|b| b.build())
        {
            let _ = p.close();
        }
    }

    /// Reads the stored key. May show the keyring's unlock prompt.
    pub fn load(&self) -> Result<Option<String>, KeyringError> {
        let (unlocked, locked) = self.find()?;
        self.unlock(&locked)?;
        let Some(item) = unlocked.into_iter().chain(locked).next() else {
            return Ok(None);
        };
        let session = self.open_session()?;
        let secret = ItemProxyBlocking::builder(&self.conn)
            .path(item)
            .and_then(|b| b.build())
            .and_then(|p| p.get_secret(&session.as_ref()))
            .map_err(|e| err("reading the key", e));
        self.close_session(session);
        let (_, _, value, _) = secret?;
        String::from_utf8(value)
            .map(Some)
            .map_err(|_| KeyringError("the stored key is not text".into()))
    }

    /// Stores (or replaces) the key in the default collection.
    pub fn store(&self, key: &str) -> Result<(), KeyringError> {
        let collection = self.default_collection()?;
        self.unlock(std::slice::from_ref(&collection))?;
        let session = self.open_session()?;
        let mut props: HashMap<&str, Value<'_>> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(LABEL));
        props.insert(
            "org.freedesktop.Secret.Item.Attributes",
            Value::from(Self::attributes()),
        );
        let secret = (session.as_ref(), Vec::new(), key.as_bytes().to_vec(), "text/plain");
        let created = CollectionProxyBlocking::builder(&self.conn)
            .path(collection)
            .and_then(|b| b.build())
            .and_then(|c| c.create_item(props, &secret, true))
            .map_err(|e| err("saving the key", e));
        self.close_session(session);
        let (_, prompt) = created?;
        if self.run_prompt(&prompt)? {
            Ok(())
        } else {
            Err(KeyringError("saving the key was cancelled".into()))
        }
    }

    /// Deletes every stored copy of the key.
    pub fn delete(&self) -> Result<(), KeyringError> {
        let (unlocked, locked) = self.find()?;
        self.unlock(&locked)?;
        for item in unlocked.into_iter().chain(locked) {
            let prompt = ItemProxyBlocking::builder(&self.conn)
                .path(item)
                .and_then(|b| b.build())
                .and_then(|p| p.delete())
                .map_err(|e| err("removing the key", e))?;
            if !self.run_prompt(&prompt)? {
                return Err(KeyringError("removing the key was cancelled".into()));
            }
        }
        Ok(())
    }
}

/// Bus name and root path of the Secret Service, for tests and mocks.
pub const BUS_NAME: &str = SERVICE;
pub const ROOT_PATH: &str = ROOT;
