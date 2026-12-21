//! `org.mados.Assistant1` D-Bus interface (session bus).

use crate::assistant::Assistant;
use crate::brain::{self, ClaudeProvider, KeyCheck};
use crate::keyring::Keyring;
use crate::ops::SystemOps;
use crate::provider::{Config, Provider, RulesProvider};
use mados_api::{AssistantReply, BrainStatus, PageAnswer, PageAnswerStatus, ReplyStatus};
use mados_core::{log_info, log_notice};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{fdo, interface};

/// Opens the user's keyring (a fresh session-bus connection each time).
pub type KeyringFactory = Arc<dyn Fn() -> Result<Keyring, String> + Send + Sync>;

pub struct AssistantService<O: SystemOps + 'static> {
    pub inner: Arc<Assistant<O>>,
    /// `~/.config/mados/assistant.toml`, where the brain setting is kept.
    pub config_path: Option<PathBuf>,
    /// Anthropic API base URL ([`brain::API_BASE`]; a local mock in tests).
    pub api_base: String,
    pub keyring: KeyringFactory,
    /// Brain for questions about web pages, kept so the keyring is read
    /// once; dropped when the key changes.
    page_brain: Mutex<Option<Arc<ClaudeProvider>>>,
}

impl<O: SystemOps + 'static> AssistantService<O> {
    pub fn new(inner: Arc<Assistant<O>>, config_path: Option<PathBuf>) -> Self {
        Self {
            inner,
            config_path,
            api_base: brain::API_BASE.to_string(),
            keyring: Arc::new(|| Keyring::session().map_err(|e| e.to_string())),
            page_brain: Mutex::new(None),
        }
    }

    /// The brain provider, reading its key from the keyring when first needed.
    pub fn claude(&self) -> ClaudeProvider {
        let keyring = self.keyring.clone();
        ClaudeProvider::with_base(
            &self.api_base,
            Box::new(move || keyring()?.load().map_err(|e| e.to_string())),
        )
    }

    fn status_now(inner: &Assistant<O>, keyring: &KeyringFactory) -> BrainStatus {
        let key = keyring().and_then(|k| k.has_key().map_err(|e| e.to_string()));
        let (key_saved, keyring_problem) = match key {
            Ok(saved) => (Some(saved), None),
            Err(e) => (None, Some(format!("can't use the keyring: {e}"))),
        };
        BrainStatus {
            schema: 1,
            enabled: inner.provider_name() == "claude",
            key_saved,
            model: brain::MODEL.to_string(),
            problem: inner.last_problem().or(keyring_problem),
        }
    }

    async fn status(&self) -> BrainStatus {
        let (inner, keyring) = (self.inner.clone(), self.keyring.clone());
        blocking::unblock(move || Self::status_now(&inner, &keyring)).await
    }

    async fn switch(&self, enabled: bool, emitter: &SignalEmitter<'_>) -> fdo::Result<()> {
        let provider: Arc<dyn Provider> = if enabled {
            Arc::new(self.claude())
        } else {
            Arc::new(RulesProvider)
        };
        if let Some(path) = &self.config_path {
            let cfg = Config {
                provider: Some(provider.name().to_string()),
            };
            cfg.save(path)
                .map_err(|e| fdo::Error::Failed(format!("Could not save the setting: {e}")))?;
        }
        self.inner.set_provider(provider);
        let _ = self.provider_changed(emitter).await;
        let _ = self.local_changed(emitter).await;
        Ok(())
    }
}

fn sender(hdr: &Header<'_>) -> fdo::Result<String> {
    hdr.sender()
        .map(|s| s.to_string())
        .ok_or_else(|| fdo::Error::AccessDenied("no sender".into()))
}

fn json(r: &AssistantReply) -> fdo::Result<String> {
    serde_json::to_string(r).map_err(|e| fdo::Error::Failed(e.to_string()))
}

fn status_json(s: &BrainStatus) -> fdo::Result<String> {
    serde_json::to_string(s).map_err(|e| fdo::Error::Failed(e.to_string()))
}

#[interface(name = "org.mados.Assistant1")]
impl<O: SystemOps + 'static> AssistantService<O> {
    async fn ask(&self, text: String, #[zbus(header)] hdr: Header<'_>) -> fdo::Result<String> {
        json(&self.inner.ask(&sender(&hdr)?, &text).await)
    }

    async fn confirm(&self, request_id: String, #[zbus(header)] hdr: Header<'_>) -> fdo::Result<String> {
        json(&self.inner.confirm(&sender(&hdr)?, &request_id).await)
    }

    async fn cancel(&self, request_id: String, #[zbus(header)] hdr: Header<'_>) -> fdo::Result<()> {
        self.inner.cancel(&sender(&hdr)?, &request_id);
        Ok(())
    }

    #[zbus(property)]
    fn provider(&self) -> String {
        self.inner.provider_name()
    }

    /// True when requests are processed on this device only.
    #[zbus(property)]
    fn local(&self) -> bool {
        self.inner.provider_is_local()
    }

    async fn get_brain_status(&self) -> fdo::Result<String> {
        status_json(&self.status().await)
    }

    /// Checks the key with Anthropic, then stores it in the keyring. The key
    /// is never logged; on failure the message says why in plain words.
    async fn save_api_key(&self, key: String) -> fdo::Result<String> {
        let key = key.trim().to_string();
        brain::validate_key(&key).map_err(fdo::Error::InvalidArgs)?;
        let base = self.api_base.clone();
        let keyring = self.keyring.clone();
        let saved = blocking::unblock(move || -> Result<Option<String>, String> {
            let note = match brain::check_key(&brain::agent(), &base, &key) {
                KeyCheck::Accepted => None,
                KeyCheck::Rejected(why) => return Err(why),
                KeyCheck::Unknown(why) => Some(format!("The key is saved but could not be checked now: {why}.")),
            };
            keyring()?
                .store(&key)
                .map_err(|e| format!("Could not save the key in your keyring: {e}."))?;
            Ok(note)
        })
        .await
        .map_err(fdo::Error::Failed)?;
        log_notice!("Anthropic API key saved in the keyring");
        *self.page_brain.lock().unwrap() = None;
        if self.inner.provider_name() == "claude" {
            // Pick up the new key on the next request.
            self.inner.set_provider(Arc::new(self.claude()));
        }
        let mut status = self.status().await;
        if saved.is_some() {
            status.problem = saved;
        }
        status_json(&status)
    }

    async fn forget_api_key(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) -> fdo::Result<String> {
        self.switch(false, &emitter).await?;
        let keyring = self.keyring.clone();
        blocking::unblock(move || keyring()?.delete().map_err(|e| e.to_string()))
            .await
            .map_err(|e| fdo::Error::Failed(format!("Could not remove the key: {e}.")))?;
        log_notice!("Anthropic API key removed from the keyring");
        *self.page_brain.lock().unwrap() = None;
        status_json(&self.status().await)
    }

    async fn set_brain_enabled(
        &self,
        enabled: bool,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<String> {
        if enabled {
            let status = self.status().await;
            match status.key_saved {
                Some(true) => {}
                Some(false) => return Err(fdo::Error::Failed("Save an Anthropic API key first.".into())),
                None => {
                    return Err(fdo::Error::Failed(
                        status.problem.unwrap_or_else(|| "The keyring is not available.".into()),
                    ))
                }
            }
        }
        self.switch(enabled, &emitter).await?;
        log_info!("AI brain turned {}", if enabled { "on" } else { "off" });
        status_json(&self.status().await)
    }

    /// A question about the web page the user is reading (ADR-014). Only
    /// with the AI brain on; the answer is text to show, never an action.
    async fn ask_about_page(&self, question: String, url: String, title: String, text: String) -> fdo::Result<String> {
        let answer = |status, answer: String, message: String| PageAnswer {
            schema: 1,
            status,
            answer,
            message,
        };
        let question = question.trim().to_string();
        if question.is_empty() || question.chars().count() > mados_api::PAGE_QUESTION_MAX {
            return Err(fdo::Error::InvalidArgs("The question is empty or too long.".into()));
        }
        if !mados_core::web::is_web_url(&url) {
            return Err(fdo::Error::InvalidArgs("Only web pages can be asked about.".into()));
        }
        let reply = if self.inner.provider_name() != "claude" {
            answer(
                PageAnswerStatus::BrainOff,
                String::new(),
                "Questions about pages need the AI brain. Turn it on in Settings → Assistant. Nothing was sent.".into(),
            )
        } else {
            let brain = self
                .page_brain
                .lock()
                .unwrap()
                .get_or_insert_with(|| Arc::new(self.claude()))
                .clone();
            let title: String = title.chars().take(500).collect();
            let text: String = text.chars().take(mados_api::PAGE_TEXT_MAX).collect();
            let result = blocking::unblock(move || brain.ask_about_page(&question, &url, &title, &text)).await;
            match result {
                Ok(a) => {
                    log_info!("answered a question about a web page");
                    answer(PageAnswerStatus::Answered, a, String::new())
                }
                Err(e) => {
                    log_notice!("could not answer a question about a web page: {e}");
                    answer(
                        PageAnswerStatus::Error,
                        String::new(),
                        format!("Claude could not answer: {e}."),
                    )
                }
            }
        };
        serde_json::to_string(&reply).map_err(|e| fdo::Error::Failed(e.to_string()))
    }
}

/// Human-readable rendering of a reply for CLI use.
pub fn render(r: &AssistantReply) -> String {
    let tag = match r.status {
        ReplyStatus::Done => "",
        ReplyStatus::NeedsConfirmation => "[confirm] ",
        ReplyStatus::Unsupported => "[unavailable] ",
        ReplyStatus::NotUnderstood => "[?] ",
        ReplyStatus::Denied => "[denied] ",
        ReplyStatus::Error => "[error] ",
        ReplyStatus::Cancelled => "[cancelled] ",
    };
    format!("{tag}{}", r.message)
}
