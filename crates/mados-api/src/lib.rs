//! MadOS system API contracts.
//!
//! GUI applications and the assistant talk to the system **only** through
//! these D-Bus interfaces. They never run privileged commands themselves.
//!
//! * `org.mados.System1` (system bus, `mados-daemon`): system information,
//!   update status, power actions. Privileged methods are authorized with
//!   polkit against the *calling* process.
//! * `org.mados.Assistant1` (session bus, `mados-ai`): natural-language
//!   requests → structured intents → policy → confirmation → execution.
//!
//! Complex results are JSON strings with an explicit `schema` field, so the
//! wire format can evolve without breaking D-Bus signatures.

use serde::{Deserialize, Serialize};
use zbus::proxy;

pub mod accounts;
pub mod bluetooth;
pub mod cleanup;
pub mod display;
pub mod dnd;
pub mod health;
pub mod kconfig;
pub mod network;
pub mod night_light;
pub mod power;

pub use mados_core::names;

/// Client proxy for `org.mados.System1`.
#[proxy(
    interface = "org.mados.System1",
    default_service = "org.mados.System1",
    default_path = "/org/mados/System1"
)]
pub trait System {
    /// JSON-encoded [`mados_core::SystemInfo`] (session fields empty: the
    /// daemon has no session; clients fill them from their environment).
    fn get_system_info(&self) -> zbus::Result<String>;

    /// JSON-encoded [`UpdateStatus`].
    fn get_update_status(&self) -> zbus::Result<String>;

    /// Asks the update source whether a newer image exists, then returns the
    /// JSON [`UpdateStatus`] (`cached_update` set when one is available).
    /// polkit `org.mados.system.updates.check`.
    fn check_for_update(&self) -> zbus::Result<String>;

    /// Starts downloading and staging the update as a new deployment for the
    /// next boot (never reboots). Completion: `UpdateJobFinished("update", …)`.
    /// polkit `org.mados.system.updates.apply`.
    fn start_update(&self) -> zbus::Result<()>;

    /// Makes the rollback deployment the default for the next boot.
    /// Completion: `UpdateJobFinished("rollback", …)`.
    /// polkit `org.mados.system.updates.apply`.
    fn start_rollback(&self) -> zbus::Result<()>;

    /// Emitted when a job started by StartUpdate/StartRollback ends.
    #[zbus(signal)]
    fn update_job_finished(&self, operation: &str, success: bool, message: &str) -> zbus::Result<()>;

    /// True while an update or rollback job runs.
    #[zbus(property)]
    fn busy(&self) -> zbus::Result<bool>;

    /// What the system items of "Free up space" would free: JSON
    /// [`cleanup::Report`] (old system logs, crash reports, unused Flatpak
    /// runtimes; `kept` names the previous system version). Read-only.
    fn get_cleanup_status(&self) -> zbus::Result<String>;

    /// Cleans the named system items ([`cleanup::Item`] wire names) and
    /// returns JSON [`cleanup::Outcome`]. polkit `org.mados.system.cleanup`.
    fn free_up_space(&self, items: &[&str]) -> zbus::Result<String>;

    /// Power off via logind. Requires polkit `org.mados.system.power`.
    fn power_off(&self) -> zbus::Result<()>;

    /// Reboot via logind. Requires polkit `org.mados.system.power`.
    fn reboot(&self) -> zbus::Result<()>;

    /// Product version (e.g. `0.1.0-dev`).
    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;

    /// API level, incremented when methods are added.
    #[zbus(property)]
    fn api_level(&self) -> zbus::Result<u32>;
}

/// Client proxy for `org.mados.Assistant1`.
#[proxy(
    interface = "org.mados.Assistant1",
    default_service = "org.mados.Assistant1",
    default_path = "/org/mados/Assistant1"
)]
pub trait Assistant {
    /// Interpret a request. Returns JSON [`AssistantReply`].
    fn ask(&self, text: &str) -> zbus::Result<String>;

    /// Confirm a pending request by id. Returns JSON [`AssistantReply`].
    fn confirm(&self, request_id: &str) -> zbus::Result<String>;

    /// Cancel a pending request.
    fn cancel(&self, request_id: &str) -> zbus::Result<()>;

    /// Name of the active language provider (e.g. `rules`).
    #[zbus(property)]
    fn provider(&self) -> zbus::Result<String>;

    /// True when requests are processed on this device only.
    #[zbus(property)]
    fn local(&self) -> zbus::Result<bool>;

    /// State of the opt-in AI brain. Returns JSON [`BrainStatus`].
    fn get_brain_status(&self) -> zbus::Result<String>;

    /// Checks an Anthropic API key with Anthropic and stores it in the user's
    /// keyring. Returns JSON [`BrainStatus`]; fails with a readable message.
    fn save_api_key(&self, key: &str) -> zbus::Result<String>;

    /// Removes the key from the keyring and turns the brain off.
    fn forget_api_key(&self) -> zbus::Result<String>;

    /// Turns the brain on (needs a saved key) or off. Returns JSON [`BrainStatus`].
    fn set_brain_enabled(&self, enabled: bool) -> zbus::Result<String>;

    /// Answers a question about a web page the user is looking at, from the
    /// page's text (ADR-014). Needs the AI brain; changes nothing. Returns
    /// JSON [`PageAnswer`].
    fn ask_about_page(&self, question: &str, url: &str, title: &str, text: &str) -> zbus::Result<String>;
}

/// Longest page text `AskAboutPage` accepts, in characters; the browser cuts
/// longer pages (most articles fit).
pub const PAGE_TEXT_MAX: usize = 60_000;
/// Longest question `AskAboutPage` accepts, in characters.
pub const PAGE_QUESTION_MAX: usize = 2_000;

/// Outcome of `AskAboutPage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PageAnswerStatus {
    /// `answer` holds Claude's answer (plain text).
    Answered,
    /// The AI brain is off: nothing was sent anywhere.
    BrainOff,
    /// Claude could not answer; `message` says why.
    Error,
}

/// Answer to a question about a web page (wire format, schema 1).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct PageAnswer {
    pub schema: u32,
    pub status: PageAnswerStatus,
    /// Plain text, never markup; empty unless `Answered`.
    #[serde(default)]
    pub answer: String,
    /// Readable explanation for `BrainOff` and `Error`.
    #[serde(default)]
    pub message: String,
}

/// State of the assistant's opt-in AI brain (Claude).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct BrainStatus {
    pub schema: u32,
    /// True when requests are interpreted by Claude (they leave the device).
    pub enabled: bool,
    /// Whether an API key is stored in the keyring; `None` when the keyring
    /// could not be asked.
    pub key_saved: Option<bool>,
    /// Model the brain uses.
    pub model: String,
    /// Why the brain last could not answer, or the keyring problem.
    pub problem: Option<String>,
}

/// Deployment state reported by bootc (subset we display).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Deployment {
    pub image: Option<String>,
    pub version: Option<String>,
    pub timestamp: Option<String>,
    pub digest: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct UpdateStatus {
    pub schema: u32,
    /// False when the system is not bootc-managed or bootc is unavailable.
    pub available: bool,
    pub booted: Option<Deployment>,
    pub staged: Option<Deployment>,
    pub rollback: Option<Deployment>,
    /// Newer image found by the last update check, if any.
    #[serde(default)]
    pub cached_update: Option<Deployment>,
    /// Human-readable reason when `available` is false.
    pub message: Option<String>,
}

/// Outcome of an assistant request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    /// Executed; `message` holds the answer.
    Done,
    /// Recognised and permitted, but needs explicit user confirmation.
    NeedsConfirmation,
    /// Recognised but not implemented in this build.
    Unsupported,
    /// Not understood.
    NotUnderstood,
    /// Refused by policy.
    Denied,
    /// Execution failed.
    Error,
    /// Cancelled by the user.
    Cancelled,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct AssistantReply {
    pub schema: u32,
    pub status: ReplyStatus,
    /// Stable capability id, e.g. `power.reboot`.
    pub capability: Option<String>,
    /// Present when `status == NeedsConfirmation`.
    pub request_id: Option<String>,
    pub message: String,
    /// Follow-up actions the assistant offers with an answer (the health
    /// check's fixes). Each is already a pending request of the caller, run
    /// with `Confirm(request_id)` after the client asks `question`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ReplyAction>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReplyAction {
    /// Button label, e.g. "Turn Wi-Fi on".
    pub label: String,
    pub request_id: String,
    /// Question to ask before confirming; None for actions that change
    /// nothing (opening a Settings page).
    pub question: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_status_wire_names() {
        let r = AssistantReply {
            schema: 1,
            status: ReplyStatus::NeedsConfirmation,
            capability: Some("power.reboot".into()),
            request_id: Some("1".into()),
            message: "Reboot now?".into(),
            actions: vec![],
        };
        let j = serde_json::to_string(&r).unwrap();
        assert!(j.contains("\"needs_confirmation\""), "{j}");
        assert_eq!(serde_json::from_str::<AssistantReply>(&j).unwrap(), r);
        assert!(!j.contains("actions"), "older clients see the same reply: {j}");
    }
}
