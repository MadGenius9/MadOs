//! The assistant pipeline: text → provider → intent → policy → (confirm) → ops.

use crate::appstore::StoreApp;
use crate::files::Found;
use crate::intent::{CleanupItem, Intent, NightLightMode, SettingsPage};
use crate::ops::{DisplayRequest, Power, SystemOps, Undo, WebTarget};
use crate::policy::{self, Decision};
use crate::provider::Provider;
use mados_api::health::Fix;
use mados_api::{AssistantReply, ReplyAction, ReplyStatus};
use mados_core::apps::{name_match, AppEntry};
use mados_core::{log_info, log_notice, log_warn};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Pending confirmations expire after this long.
pub const CONFIRM_TTL: Duration = Duration::from_secs(120);

/// A cleanup ready to be confirmed.
struct CleanupOffer {
    question: String,
    bytes: u64,
    /// FreeUpSpace narrowed to the items that hold something.
    intent: Intent,
}

struct Pending {
    intent: Intent,
    owner: String,
    created: Instant,
}

/// A display change waiting to be kept. Without "keep" it goes back by
/// itself after [`mados_display::KEEP_SECONDS`].
struct Keep {
    owner: String,
    /// Taken when the change goes back.
    undo: Option<Undo>,
}

type Keeps = Arc<Mutex<HashMap<String, Keep>>>;

pub struct Assistant<O: SystemOps> {
    provider: RwLock<Arc<dyn Provider>>,
    /// Why the provider last failed to answer (the rules answered instead).
    last_problem: Mutex<Option<String>>,
    ops: O,
    pending: Mutex<HashMap<String, Pending>>,
    keeps: Keeps,
    /// How long a display change waits to be kept.
    keep_for: Duration,
    next_id: AtomicU64,
}

fn reply(
    status: ReplyStatus,
    capability: Option<&str>,
    request_id: Option<String>,
    message: impl Into<String>,
) -> AssistantReply {
    AssistantReply {
        schema: 1,
        status,
        capability: capability.map(str::to_string),
        request_id,
        message: message.into(),
        actions: Vec::new(),
    }
}

/// The intent that carries out a health check fix. Fixes are a closed set
/// and map onto intents that already exist, so they go through the same
/// policy and confirmation as a typed request.
pub fn fix_intent(fix: &Fix) -> Option<Intent> {
    Some(match fix {
        Fix::OpenSettings { page } => Intent::OpenSettings {
            page: SettingsPage::ALL.into_iter().find(|p| p.id() == page)?,
        },
        Fix::TurnWifiOn => Intent::SetWifi { enabled: true },
        Fix::Restart => Intent::Reboot,
        Fix::FreeUpSpace => Intent::FreeUpSpace {
            items: CleanupItem::ALL.to_vec(),
        },
        Fix::RestartService { unit, user } => Intent::RestartService {
            unit: unit.clone(),
            user: *user,
        },
    })
}

/// Question shown to the user before a state-changing action.
pub fn confirmation_prompt(intent: &Intent) -> String {
    match intent {
        Intent::PowerOff => "Shut down the computer now? Unsaved work may be lost.".into(),
        Intent::Reboot => "Restart the computer now? Unsaved work may be lost.".into(),
        Intent::SetWifi { enabled } => format!("Turn Wi-Fi {}?", if *enabled { "on" } else { "off" }),
        Intent::SetBluetooth { enabled } => format!("Turn Bluetooth {}?", if *enabled { "on" } else { "off" }),
        Intent::SetBrightness { percent } => format!("Set display brightness to {percent}%?"),
        Intent::SetVolume { percent } => format!("Set the volume to {percent}%?"),
        Intent::SetMuted { muted: true } => "Mute the sound?".into(),
        Intent::SetMuted { muted: false } => "Unmute the sound?".into(),
        Intent::SetDoNotDisturb { enabled: false, .. } => "Turn Do Not Disturb off? Notifications will pop up again.".into(),
        Intent::SetDoNotDisturb { enabled: true, minutes } => {
            let how_long = match *minutes {
                0 => "until you turn it off".to_string(),
                m => {
                    let now = mados_api::kconfig::now();
                    let end = mados_api::dnd::DndLength::Minutes(m).end(now);
                    format!("for {} (until {})", mados_api::dnd::minutes_phrase(m), mados_api::dnd::when(end, now))
                }
            };
            format!("Turn on Do Not Disturb {how_long}? Notifications won't pop up or make sounds; you'll still find them in the notification history.")
        }
        Intent::SetNightLight { mode } => match mode {
            NightLightMode::Off => "Turn Night Light off?".into(),
            NightLightMode::AlwaysOn => "Turn Night Light on now? The screen gets warmer colours, which are easier on the eyes at night.".into(),
            NightLightMode::Schedule => "Turn on Night Light from sunset to sunrise? The screen gets warmer colours in the evening.".into(),
        },
        Intent::ConnectDevice { name } => format!("Connect the Bluetooth device \"{name}\"?"),
        Intent::DisconnectDevice { name } => format!("Disconnect the Bluetooth device \"{name}\"?"),
        Intent::RestartService { unit, user } => Fix::RestartService {
            unit: unit.clone(),
            user: *user,
        }
        .question()
        .unwrap_or_default(),
        // Normally replaced by the question with the amounts (offer_cleanup).
        Intent::FreeUpSpace { items } => {
            let actions: Vec<String> = items.iter().map(|i| i.action().to_string()).collect();
            format!(
                "Free up space? This will {}. Your documents and apps are not touched.",
                mados_api::cleanup::join_and(&actions)
            )
        }
        Intent::SetDisplayScale { percent } => format!(
            "Change the screen's scale to {percent}%? Text, apps and everything else change size. You can go back afterwards."
        ),
        Intent::ChangeDisplayScale { bigger: true } => {
            "Make text and everything else on the screen bigger? You can go back afterwards.".into()
        }
        Intent::ChangeDisplayScale { bigger: false } => {
            "Make text and everything else on the screen smaller? You can go back afterwards.".into()
        }
        Intent::SetResolution { width: 0, height: 0 } => {
            "Switch the screen to its recommended resolution? You can go back afterwards.".into()
        }
        Intent::SetResolution { width, height } => format!(
            "Change the screen resolution to {width} × {height}? You can go back afterwards."
        ),
        Intent::InstallUpdate => {
            "Download and install the system update? It takes effect after a restart; the current version is kept for rollback.".into()
        }
        other => format!("Perform {}?", policy::capability(other).id),
    }
}

/// Most actions offered with one answer (they are buttons in the Ask bar).
const MAX_OFFERS: usize = 3;

fn install_question(app: &StoreApp) -> String {
    let about = match app.summary.trim_end_matches('.') {
        "" => String::new(),
        s => format!(" \"{s}\""),
    };
    format!(
        "Install {} from Flathub?{about} ({}). Apps on Flathub come from many different makers.",
        app.name, app.id
    )
}

impl<O: SystemOps> Assistant<O> {
    pub fn new(provider: Arc<dyn Provider>, ops: O) -> Self {
        Self {
            provider: RwLock::new(provider),
            last_problem: Mutex::new(None),
            ops,
            pending: Mutex::new(HashMap::new()),
            keeps: Arc::default(),
            keep_for: Duration::from_secs(mados_display::KEEP_SECONDS),
            next_id: AtomicU64::new(1),
        }
    }

    /// Shorter keep time, for tests.
    pub fn with_keep_time(mut self, keep_for: Duration) -> Self {
        self.keep_for = keep_for;
        self
    }

    fn provider(&self) -> Arc<dyn Provider> {
        self.provider.read().unwrap().clone()
    }

    pub fn provider_name(&self) -> String {
        self.provider().name().to_string()
    }

    pub fn provider_is_local(&self) -> bool {
        self.provider().is_local()
    }

    /// Switches the language provider (the AI brain on or off).
    pub fn set_provider(&self, provider: Arc<dyn Provider>) {
        log_info!("language provider: {}", provider.name());
        *self.provider.write().unwrap() = provider;
        *self.last_problem.lock().unwrap() = None;
    }

    /// Why the provider last could not answer, if it failed since it was set.
    pub fn last_problem(&self) -> Option<String> {
        self.last_problem.lock().unwrap().clone()
    }

    /// Text → intent. A provider that cannot answer (offline, key rejected)
    /// falls back to the offline rules; so does one that finds no action,
    /// since the rules may still know the phrase. Returns the intent and,
    /// when the provider failed, why.
    async fn interpret(&self, text: &str) -> (Option<Intent>, Option<String>) {
        let provider = self.provider();
        let result = if provider.is_local() {
            provider.interpret(text)
        } else {
            // Network round trip: keep it off the D-Bus executor.
            let text = text.to_string();
            let p = provider.clone();
            blocking::unblock(move || p.interpret(&text)).await
        };
        match result {
            Ok(Some(intent)) => {
                if !provider.is_local() {
                    *self.last_problem.lock().unwrap() = None;
                }
                (Some(intent), None)
            }
            Ok(None) => (crate::rules::parse(text), None),
            Err(problem) => {
                log_warn!(
                    "provider {} could not answer: {problem}; using the offline rules",
                    provider.name()
                );
                *self.last_problem.lock().unwrap() = Some(problem.clone());
                (crate::rules::parse(text), Some(problem))
            }
        }
    }

    /// Handles a request from `owner` (the caller's unique bus name).
    pub async fn ask(&self, owner: &str, text: &str) -> AssistantReply {
        if text.len() > 2000 {
            return reply(ReplyStatus::NotUnderstood, None, None, "That request is too long.");
        }
        let (intent, problem) = self.interpret(text).await;
        let Some(intent) = intent else {
            let message = match problem {
                Some(p) => format!(
                    "The AI brain is not available ({p}), and the offline assistant didn't understand. Try \"How much battery is left?\" or \"Turn Bluetooth on\"."
                ),
                None => "Sorry, I didn't understand. Try \"How much battery is left?\" or \"Turn Bluetooth on\".".into(),
            };
            return reply(ReplyStatus::NotUnderstood, None, None, message);
        };
        if let Err(e) = intent.validate() {
            return reply(ReplyStatus::NotUnderstood, None, None, format!("Invalid request: {e}"));
        }
        let cap = policy::capability(&intent);
        match policy::decide(&intent) {
            Decision::Deny => {
                log_notice!("denied capability {} (forbidden)", cap.id);
                reply(
                    ReplyStatus::Denied,
                    Some(cap.id),
                    None,
                    "I can't run commands. The assistant can only use specific, permission-checked system actions.",
                )
            }
            Decision::Unsupported => reply(
                ReplyStatus::Unsupported,
                Some(cap.id),
                None,
                "This action is not available in this development build yet.",
            ),
            Decision::Execute if intent == Intent::HealthCheck => self.health(owner).await,
            Decision::Execute if intent == Intent::CleanupStatus => self.cleanup_status(owner).await,
            Decision::Confirm if matches!(intent, Intent::FreeUpSpace { .. }) => {
                self.offer_cleanup(owner, &intent).await
            }
            // Looks it up first, then asks about the app it found.
            Decision::Confirm if matches!(intent, Intent::InstallApp { .. }) => self.execute(owner, &intent).await,
            Decision::Execute => self.execute(owner, &intent).await,
            Decision::Confirm => {
                let prompt = confirmation_prompt(&intent);
                let id = self.hold(owner, intent);
                reply(ReplyStatus::NeedsConfirmation, Some(cap.id), Some(id), prompt)
            }
        }
    }

    /// Keeps `intent` as a pending request of `owner`; returns its id.
    fn hold(&self, owner: &str, intent: Intent) -> String {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|_, p| p.created.elapsed() < CONFIRM_TTL);
        pending.insert(
            id.clone(),
            Pending {
                intent,
                owner: owner.to_string(),
                created: Instant::now(),
            },
        );
        id
    }

    /// Runs the health check and offers each finding's fix as an action: a
    /// pending request of the caller, confirmed like any other.
    async fn health(&self, owner: &str) -> AssistantReply {
        let cap = policy::capability(&Intent::HealthCheck);
        let report = match self.ops.health().await {
            Ok(r) => r,
            Err(e) => return reply(ReplyStatus::Error, Some(cap.id), None, e),
        };
        let mut r = reply(ReplyStatus::Done, Some(cap.id), None, report.summary());
        let mut offered: Vec<Intent> = Vec::new();
        for fix in report.findings.iter().filter_map(|f| f.fix.as_ref()) {
            let Some(mut intent) = fix_intent(fix) else { continue };
            // One button per distinct action; only what policy allows.
            let mut question = match policy::decide(&intent) {
                _ if offered.contains(&intent) || intent.validate().is_err() => continue,
                Decision::Execute => None,
                Decision::Confirm => Some(confirmation_prompt(&intent)),
                Decision::Unsupported | Decision::Deny => continue,
            };
            offered.push(intent.clone());
            let mut label = match &intent {
                Intent::RestartService { unit, .. } => format!("Start {} again", unit.trim_end_matches(".service")),
                _ => fix.label(),
            };
            // Low disk space: offer exactly what can be freed, with the amounts.
            if let Intent::FreeUpSpace { items } = &intent {
                let Ok(Some(offer)) = self.cleanup_offer(items).await else {
                    continue;
                };
                label = format!("Free up {}", mados_core::sysinfo::format_bytes(offer.bytes));
                question = Some(offer.question);
                intent = offer.intent;
            }
            r.actions.push(ReplyAction {
                label,
                request_id: self.hold(owner, intent),
                question,
            });
        }
        r
    }

    /// What cleaning `items` would free now: None when they hold nothing.
    async fn cleanup_offer(&self, items: &[CleanupItem]) -> Result<Option<CleanupOffer>, String> {
        let report = self.ops.cleanup_report().await?;
        let chosen: Vec<CleanupItem> = report.cleanable().into_iter().filter(|i| items.contains(i)).collect();
        Ok(report.question(&chosen).map(|question| CleanupOffer {
            question,
            bytes: report.total(&chosen),
            intent: Intent::FreeUpSpace { items: chosen },
        }))
    }

    /// "How much space can I free?": the sizes, with the cleanup offered.
    async fn cleanup_status(&self, owner: &str) -> AssistantReply {
        let cap = policy::capability(&Intent::CleanupStatus);
        let report = match self.ops.cleanup_report().await {
            Ok(r) => r,
            Err(e) => return reply(ReplyStatus::Error, Some(cap.id), None, e),
        };
        let mut r = reply(ReplyStatus::Done, Some(cap.id), None, report.summary());
        let items = report.cleanable();
        if let Some(question) = report.question(&items) {
            r.actions.push(ReplyAction {
                label: format!("Free up {}", mados_core::sysinfo::format_bytes(report.total(&items))),
                request_id: self.hold(owner, Intent::FreeUpSpace { items }),
                question: Some(question),
            });
        }
        r
    }

    /// "Free up space": looks first, then asks with the amounts. Only the
    /// items that hold something are kept in the pending request.
    async fn offer_cleanup(&self, owner: &str, intent: &Intent) -> AssistantReply {
        let cap = policy::capability(intent);
        let Intent::FreeUpSpace { items } = intent else {
            return reply(ReplyStatus::Error, Some(cap.id), None, "not a cleanup");
        };
        match self.cleanup_offer(items).await {
            Err(e) => reply(ReplyStatus::Error, Some(cap.id), None, e),
            Ok(None) => {
                let msg = if items.as_slice() == [CleanupItem::Trash] {
                    "The trash is already empty."
                } else {
                    "There's nothing to clean up right now: no trash, old caches, old logs or unused runtimes."
                };
                reply(ReplyStatus::Done, Some(cap.id), None, msg)
            }
            Ok(Some(offer)) => {
                let id = self.hold(owner, offer.intent);
                reply(ReplyStatus::NeedsConfirmation, Some(cap.id), Some(id), offer.question)
            }
        }
    }

    /// A follow-up the user may choose; `question` is asked first, if any.
    fn offer(&self, owner: &str, label: String, intent: Intent, question: Option<String>) -> ReplyAction {
        ReplyAction {
            label,
            request_id: self.hold(owner, intent),
            question,
        }
    }

    /// "Open Steam", "open my downloads".
    async fn open_app(&self, owner: &str, name: &str) -> AssistantReply {
        let cap = Some("apps.open");
        let result = |r: Result<String, String>| match r {
            Ok(m) => reply(ReplyStatus::Done, cap, None, m),
            Err(m) => reply(ReplyStatus::Error, cap, None, m),
        };
        if let Some(folder) = self.ops.user_folder(name).await {
            return result(self.ops.open_file(&folder.to_string_lossy()).await);
        }
        let mut apps = self.ops.find_apps(name).await;
        if apps.len() == 1 {
            return result(self.ops.launch_app(apps.remove(0)).await);
        }
        if !apps.is_empty() {
            apps.truncate(MAX_OFFERS);
            let names: Vec<String> = apps.iter().map(|a| a.name.clone()).collect();
            let mut r = reply(
                ReplyStatus::Done,
                cap,
                None,
                format!("Several apps fit \"{name}\": {}. Which one?", names.join(", ")),
            );
            for a in apps {
                r.actions
                    .push(self.offer(owner, format!("Open {}", a.name), Intent::OpenApp { name: a.id }, None));
            }
            return r;
        }
        // Not an app: maybe one of the user's files ("open my tax return").
        let mut r = match self.ops.find_files(name).await {
            Ok((list, files)) if !files.found.is_empty() => {
                let mut r = reply(
                    ReplyStatus::Done,
                    cap,
                    None,
                    format!("No installed app is called \"{name}\", but there are files. {list}"),
                );
                r.actions = self.file_offers(owner, &files.found);
                r.actions.truncate(MAX_OFFERS - 1);
                r
            }
            _ => reply(
                ReplyStatus::Done,
                cap,
                None,
                format!("No installed app or file is called \"{name}\"."),
            ),
        };
        r.actions.push(self.offer(
            owner,
            "Look in the app store".into(),
            Intent::InstallApp { name: name.into() },
            None,
        ));
        r
    }

    /// Buttons for found files. Programs are only shown in their folder.
    fn file_offers(&self, owner: &str, found: &[Found]) -> Vec<ReplyAction> {
        let mut offers = Vec::new();
        for f in found.iter().take(MAX_OFFERS) {
            // A name that is not valid text can't be named in a request.
            let Some(path) = f.path.to_str().map(str::to_string) else {
                continue;
            };
            if f.program {
                let label = match found.len() {
                    1 => "Show in folder".into(),
                    _ => format!("Show {}", f.name()),
                };
                offers.push(self.offer(owner, label, Intent::ShowInFolder { path }, None));
                continue;
            }
            let label = match found.len() {
                1 => "Open".into(),
                _ => format!("Open {}", f.name()),
            };
            offers.push(self.offer(owner, label, Intent::OpenFile { path: path.clone() }, None));
            if found.len() == 1 {
                offers.push(self.offer(owner, "Show in folder".into(), Intent::ShowInFolder { path }, None));
            }
        }
        offers
    }

    /// "Find the PDF from yesterday".
    async fn find_files(&self, owner: &str, query: &str) -> AssistantReply {
        let cap = Some("files.search");
        match self.ops.find_files(query).await {
            Err(e) => reply(ReplyStatus::Error, cap, None, e),
            Ok((_, files)) if files.found.is_empty() => reply(
                ReplyStatus::Done,
                cap,
                None,
                format!(
                    "I found nothing for \"{query}\" in your home folder{}. I look at names, types and dates, not inside files.",
                    if files.partial { " (it is very large, so I didn't look everywhere)" } else { "" }
                ),
            ),
            Ok((list, files)) => {
                let mut r = reply(ReplyStatus::Done, cap, None, list);
                r.actions = self.file_offers(owner, &files.found);
                r
            }
        }
    }

    /// "Install Discord": finds the app first, then asks about that app.
    async fn offer_install(&self, owner: &str, name: &str) -> AssistantReply {
        let cap = Some("apps.install");
        let installed = |app: AppEntry| {
            let mut r = reply(
                ReplyStatus::Done,
                cap,
                None,
                format!("{} is already installed.", app.name),
            );
            r.actions.push(self.offer(
                owner,
                format!("Open {}", app.name),
                Intent::OpenApp { name: app.id },
                None,
            ));
            r
        };
        let here = self.ops.find_apps(name).await;
        if let Some(app) = here.into_iter().find(|a| name_match(&a.id, &a.name, name) == Some(0)) {
            return installed(app);
        }
        let mut found = match self.ops.search_store(name).await {
            Ok(f) => f,
            Err(e) => return reply(ReplyStatus::Error, cap, None, e),
        };
        if found.len() == 1 {
            let app = found.remove(0);
            if let Some(here) = self.ops.find_apps(&app.id).await.into_iter().find(|a| a.id == app.id) {
                return installed(here);
            }
            let question = install_question(&app);
            let id = self.hold(
                owner,
                Intent::InstallStoreApp {
                    id: app.id,
                    name: app.name,
                },
            );
            return reply(ReplyStatus::NeedsConfirmation, cap, Some(id), question);
        }
        if found.is_empty() {
            return reply(
                ReplyStatus::Done,
                cap,
                None,
                format!("The app store has nothing called \"{name}\"."),
            );
        }
        let list: Vec<String> = found.iter().map(|a| format!("• {}: {}", a.name, a.summary)).collect();
        let mut r = reply(
            ReplyStatus::Done,
            cap,
            None,
            format!(
                "The app store has these for \"{name}\". Which one?\n{}",
                list.join("\n")
            ),
        );
        for app in found.into_iter().take(MAX_OFFERS) {
            let question = install_question(&app);
            r.actions.push(self.offer(
                owner,
                format!("Install {}", app.name),
                Intent::InstallStoreApp {
                    id: app.id,
                    name: app.name,
                },
                Some(question),
            ));
        }
        r
    }

    /// Makes a display change, then asks to keep it. Unless the caller keeps
    /// it within `keep_for`, it goes back by itself: a resolution the screen
    /// cannot show must never leave the user stuck.
    async fn change_display(&self, owner: &str, cap: &str, request: DisplayRequest) -> AssistantReply {
        let (now, undo) = match self.ops.change_display(request).await {
            Ok(r) => r,
            Err(e) => return reply(ReplyStatus::Error, Some(cap), None, e),
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        self.keeps.lock().unwrap().insert(
            id.clone(),
            Keep {
                owner: owner.to_string(),
                undo: Some(undo),
            },
        );
        let (keeps, timer_id, wait) = (self.keeps.clone(), id.clone(), self.keep_for);
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            let undo = keeps.lock().unwrap().get_mut(&timer_id).and_then(|k| k.undo.take());
            if let Some(undo) = undo {
                match undo() {
                    Ok(()) => log_info!("display change not kept; went back"),
                    Err(e) => log_warn!("display change not kept; going back failed: {e}"),
                }
            }
        });
        let secs = self.keep_for.as_secs().max(1);
        reply(
            ReplyStatus::NeedsConfirmation,
            Some(cap),
            Some(id),
            format!("{now} Keep it? Confirm to keep it, or it goes back in {secs} seconds."),
        )
    }

    /// Keeps a display change (`Some` when `request_id` is one of the
    /// caller's display changes).
    fn keep(&self, owner: &str, request_id: &str) -> Option<AssistantReply> {
        let mut keeps = self.keeps.lock().unwrap();
        if keeps.get(request_id)?.owner != owner {
            return None;
        }
        let k = keeps.remove(request_id)?;
        Some(if k.undo.is_some() {
            log_info!("user kept the display change");
            reply(ReplyStatus::Done, Some("display.keep"), None, "Kept.")
        } else {
            reply(
                ReplyStatus::Error,
                Some("display.keep"),
                None,
                "Too late: the screen already went back to how it was.",
            )
        })
    }

    /// Confirms a pending request. Only the caller that created it may confirm.
    pub async fn confirm(&self, owner: &str, request_id: &str) -> AssistantReply {
        if let Some(r) = self.keep(owner, request_id) {
            return r;
        }
        let intent = {
            let mut pending = self.pending.lock().unwrap();
            match pending.get(request_id) {
                Some(p) if p.owner != owner => None,
                Some(p) if p.created.elapsed() >= CONFIRM_TTL => {
                    pending.remove(request_id);
                    None
                }
                Some(_) => pending.remove(request_id).map(|p| p.intent),
                None => None,
            }
        };
        match intent {
            Some(intent) => {
                log_info!("user confirmed {}", policy::capability(&intent).id);
                self.execute(owner, &intent).await
            }
            None => reply(
                ReplyStatus::Error,
                None,
                None,
                "That request has expired or does not exist.",
            ),
        }
    }

    pub fn cancel(&self, owner: &str, request_id: &str) -> bool {
        {
            let mut keeps = self.keeps.lock().unwrap();
            if keeps.get(request_id).is_some_and(|k| k.owner == owner) {
                // "Go back" now; off the caller's thread, like the timer.
                if let Some(undo) = keeps.remove(request_id).and_then(|k| k.undo) {
                    std::thread::spawn(move || {
                        if let Err(e) = undo() {
                            log_warn!("going back from a display change failed: {e}");
                        }
                    });
                }
                return true;
            }
        }
        let mut pending = self.pending.lock().unwrap();
        if pending.get(request_id).is_some_and(|p| p.owner == owner) {
            pending.remove(request_id);
            true
        } else {
            false
        }
    }

    async fn execute(&self, owner: &str, intent: &Intent) -> AssistantReply {
        let cap = policy::capability(intent);
        let display = match intent {
            Intent::SetDisplayScale { percent } => Some(DisplayRequest::Scale(*percent)),
            Intent::ChangeDisplayScale { bigger } => Some(DisplayRequest::Step(*bigger)),
            Intent::SetResolution { width, height } => Some(DisplayRequest::Resolution(*width, *height)),
            _ => None,
        };
        if let Some(request) = display {
            return self.change_display(owner, cap.id, request).await;
        }
        match intent {
            Intent::OpenApp { name } => return self.open_app(owner, name).await,
            Intent::FindFile { query } => return self.find_files(owner, query).await,
            Intent::InstallApp { name } => return self.offer_install(owner, name).await,
            _ => {}
        }
        let result = match intent {
            Intent::SystemInfo => self.ops.system_info().await,
            Intent::BatteryStatus => self.ops.battery().await,
            Intent::DiagnosePerformance => self.ops.diagnose().await,
            Intent::RestartService { unit, user } => self.ops.restart_service(unit, *user).await,
            Intent::NetworkStatus => self.ops.network_status().await,
            Intent::BluetoothStatus => self.ops.bluetooth_status().await,
            Intent::ConnectDevice { name } => self.ops.connect_device(name).await,
            Intent::DisconnectDevice { name } => self.ops.disconnect_device(name).await,
            Intent::OpenSettings { page } => self.ops.open_settings(*page).await,
            Intent::OpenWebsite { url } => self.ops.open_web(WebTarget::Url(url.clone())).await,
            Intent::SearchWeb { query } => self.ops.open_web(WebTarget::Search(query.clone())).await,
            Intent::PowerOff => self.ops.power(Power::Off).await,
            Intent::Reboot => self.ops.power(Power::Reboot).await,
            Intent::SetWifi { enabled } => self.ops.set_wifi(*enabled).await,
            Intent::SetBluetooth { enabled } => self.ops.set_bluetooth(*enabled).await,
            Intent::SetBrightness { percent } => self.ops.set_brightness(*percent).await,
            Intent::SetVolume { percent } => self.ops.set_volume(*percent).await,
            Intent::SetMuted { muted } => self.ops.set_muted(*muted).await,
            Intent::CheckUpdates => self.ops.check_updates().await,
            Intent::InstallUpdate => self.ops.install_update().await,
            Intent::DoNotDisturbStatus => self.ops.dnd_status().await,
            Intent::SetDoNotDisturb { enabled, minutes } => self.ops.set_dnd(*enabled, *minutes).await,
            Intent::NightLightStatus => self.ops.night_light_status().await,
            Intent::SetNightLight { mode } => self.ops.set_night_light(*mode).await,
            Intent::FreeUpSpace { items } => self.ops.free_up_space(items.clone()).await,
            Intent::DisplayStatus => self.ops.display_status().await,
            Intent::OpenFile { path } => self.ops.open_file(path).await,
            Intent::ShowInFolder { path } => self.ops.show_in_folder(path).await,
            Intent::InstallStoreApp { id, name } => {
                let app = StoreApp {
                    id: id.clone(),
                    name: name.clone(),
                    summary: String::new(),
                };
                self.ops.install_app(app).await
            }
            // Policy never routes these here; fail closed if it ever does.
            _ => Err("not executable".into()),
        };
        match result {
            Ok(msg) => reply(ReplyStatus::Done, Some(cap.id), None, msg),
            Err(msg) => reply(ReplyStatus::Error, Some(cap.id), None, msg),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ops::{BoxFuture, OpResult};
    use crate::provider::RulesProvider;
    use mados_api::health::{Finding, HealthReport, Severity};

    /// Records the operations it is asked to perform.
    #[derive(Default, Clone)]
    pub(crate) struct FakeOps(pub(crate) Arc<Mutex<Vec<String>>>);

    impl FakeOps {
        fn log(&self, s: &str) -> BoxFuture<'_, OpResult> {
            self.0.lock().unwrap().push(s.to_string());
            let s = s.to_string();
            Box::pin(async move { Ok(format!("did {s}")) })
        }
    }

    impl SystemOps for FakeOps {
        fn system_info(&self) -> BoxFuture<'_, OpResult> {
            self.log("info")
        }
        fn battery(&self) -> BoxFuture<'_, OpResult> {
            self.log("battery")
        }
        fn diagnose(&self) -> BoxFuture<'_, OpResult> {
            self.log("diagnose")
        }
        fn health(&self) -> BoxFuture<'_, Result<HealthReport, String>> {
            self.0.lock().unwrap().push("health".into());
            let finding = |id: &str, fix: Option<Fix>| Finding {
                id: id.into(),
                severity: Severity::Problem,
                title: format!("{id}."),
                detail: "Detail.".into(),
                fix,
            };
            let report = HealthReport {
                schema: 1,
                findings: vec![
                    finding("offline", Some(Fix::TurnWifiOn)),
                    finding("disk", Some(Fix::FreeUpSpace)),
                    finding("storage-page", Some(Fix::OpenSettings { page: "storage".into() })),
                    finding(
                        "unit",
                        Some(Fix::RestartService {
                            unit: "cups.service".into(),
                            user: false,
                        }),
                    ),
                    finding(
                        "bad-unit",
                        Some(Fix::RestartService {
                            unit: "x;y".into(),
                            user: false,
                        }),
                    ),
                    finding("unknown-page", Some(Fix::OpenSettings { page: "nowhere".into() })),
                    finding("memory", None),
                    finding("offline-again", Some(Fix::TurnWifiOn)),
                ],
                checked: vec!["storage".into()],
                skipped: vec![],
            };
            Box::pin(async move { Ok(report) })
        }
        fn restart_service<'a>(&'a self, unit: &'a str, user: bool) -> BoxFuture<'a, OpResult> {
            self.log(&format!("restart {unit} user={user}"))
        }
        fn power(&self, a: Power) -> BoxFuture<'_, OpResult> {
            self.log(if a == Power::Off { "off" } else { "reboot" })
        }
        fn set_wifi(&self, _: bool) -> BoxFuture<'_, OpResult> {
            self.log("wifi")
        }
        fn set_bluetooth(&self, e: bool) -> BoxFuture<'_, OpResult> {
            self.log(if e { "bt-on" } else { "bt-off" })
        }
        fn set_brightness(&self, _: u8) -> BoxFuture<'_, OpResult> {
            self.log("brightness")
        }
        fn check_updates(&self) -> BoxFuture<'_, OpResult> {
            self.log("check-updates")
        }
        fn set_volume(&self, p: u8) -> BoxFuture<'_, OpResult> {
            self.log(&format!("volume {p}"))
        }
        fn set_muted(&self, _: bool) -> BoxFuture<'_, OpResult> {
            self.log("mute")
        }
        fn install_update(&self) -> BoxFuture<'_, OpResult> {
            self.log("install-update")
        }
        fn network_status(&self) -> BoxFuture<'_, OpResult> {
            self.log("network-status")
        }
        fn bluetooth_status(&self) -> BoxFuture<'_, OpResult> {
            self.log("bluetooth-status")
        }
        fn connect_device<'a>(&'a self, name: &'a str) -> BoxFuture<'a, OpResult> {
            self.log(&format!("connect {name}"))
        }
        fn disconnect_device<'a>(&'a self, name: &'a str) -> BoxFuture<'a, OpResult> {
            self.log(&format!("disconnect {name}"))
        }
        fn open_settings(&self, page: crate::intent::SettingsPage) -> BoxFuture<'_, OpResult> {
            self.log(&format!("settings {}", page.id()))
        }
        fn open_web(&self, target: WebTarget) -> BoxFuture<'_, OpResult> {
            self.log(&format!("web {target:?}"))
        }
        fn dnd_status(&self) -> BoxFuture<'_, OpResult> {
            self.log("dnd-status")
        }
        fn set_dnd(&self, enabled: bool, minutes: u32) -> BoxFuture<'_, OpResult> {
            self.log(&format!("dnd {enabled} {minutes}"))
        }
        fn night_light_status(&self) -> BoxFuture<'_, OpResult> {
            self.log("night-light-status")
        }
        fn set_night_light(&self, mode: NightLightMode) -> BoxFuture<'_, OpResult> {
            self.log(&format!("night-light {mode:?}"))
        }
        fn cleanup_report(&self) -> BoxFuture<'_, Result<mados_api::cleanup::Report, String>> {
            use mados_api::cleanup::{Entry, Report};
            self.0.lock().unwrap().push("cleanup-report".into());
            let sized = |item, bytes, count| Entry {
                bytes,
                count,
                ..Entry::new(item)
            };
            let empty = self.0.lock().unwrap().iter().any(|c| c.starts_with("free "));
            let mb = if empty { 0 } else { 1 << 20 };
            let report = Report {
                schema: 1,
                entries: vec![
                    sized(CleanupItem::Trash, 3 * mb, if empty { 0 } else { 4 }),
                    sized(CleanupItem::Thumbnails, 0, 0),
                    sized(CleanupItem::OldCache, mb, if empty { 0 } else { 2 }),
                    sized(CleanupItem::SystemLogs, 2 * mb, if empty { 0 } else { 1 }),
                    sized(CleanupItem::CrashReports, 0, 0),
                    Entry::failed(CleanupItem::UnusedRuntimes, "flatpak timed out"),
                ],
                kept: vec!["The previous system version is kept so you can undo an update.".into()],
            };
            Box::pin(async move { Ok(report) })
        }
        fn free_up_space(&self, items: Vec<CleanupItem>) -> BoxFuture<'_, OpResult> {
            let ids: Vec<&str> = items.iter().map(|i| i.id()).collect();
            self.log(&format!("free {}", ids.join(",")))
        }
        fn find_apps(&self, name: &str) -> BoxFuture<'_, Vec<AppEntry>> {
            let app = |id: &str, name: &str, kind: &str| AppEntry {
                id: id.into(),
                name: name.into(),
                source: mados_core::apps::AppSource::System,
                generic_name: Some(kind.into()),
                keywords: vec![],
            };
            let all = [
                app("com.valvesoftware.Steam", "Steam", "Games"),
                app("org.x.Kate", "Kate", "Text Editor"),
                app("org.x.Write", "KWrite", "Text Editor"),
            ];
            let found = mados_core::apps::find(&all, name).into_iter().cloned().collect();
            Box::pin(async move { found })
        }
        fn launch_app(&self, app: AppEntry) -> BoxFuture<'_, OpResult> {
            self.log(&format!("launch {}", app.id))
        }
        fn user_folder(&self, name: &str) -> BoxFuture<'_, Option<std::path::PathBuf>> {
            let p = (name == "downloads").then(|| "/home/x/Downloads".into());
            Box::pin(async move { p })
        }
        fn find_files(&self, query: &str) -> BoxFuture<'_, Result<(String, crate::files::Results), String>> {
            let file = |name: &str, program| Found {
                path: format!("/home/x/{name}").into(),
                modified: 0,
                is_dir: false,
                program,
            };
            let found = match query {
                "taxes" => vec![file("taxes.pdf", false)],
                "setup" => vec![file("setup.exe", true), file("setup.txt", false)],
                _ => vec![],
            };
            let r = crate::files::Results { found, partial: false };
            Box::pin(async move { Ok(("the list".to_string(), r)) })
        }
        fn open_file(&self, path: &str) -> BoxFuture<'_, OpResult> {
            self.log(&format!("open {path}"))
        }
        fn show_in_folder(&self, path: &str) -> BoxFuture<'_, OpResult> {
            self.log(&format!("show {path}"))
        }
        fn search_store(&self, name: &str) -> BoxFuture<'_, Result<Vec<StoreApp>, String>> {
            let app = |id: &str, name: &str| StoreApp {
                id: id.into(),
                name: name.into(),
                summary: "Does things.".into(),
            };
            let r = match name {
                "discord" => Ok(vec![app("com.discordapp.Discord", "Discord")]),
                "valve steam" => Ok(vec![app("com.valvesoftware.Steam", "Steam")]),
                "chat" => Ok(vec![app("org.x.ChatA", "Chat A"), app("org.x.ChatB", "Chat B")]),
                "offline" => Err("The app store is not available right now.".to_string()),
                _ => Ok(vec![]),
            };
            Box::pin(async move { r })
        }
        fn install_app(&self, app: StoreApp) -> BoxFuture<'_, OpResult> {
            self.log(&format!("install {}", app.id))
        }
        fn display_status(&self) -> BoxFuture<'_, OpResult> {
            self.log("display-status")
        }
        fn change_display(&self, request: DisplayRequest) -> BoxFuture<'_, Result<(String, Undo), String>> {
            self.0.lock().unwrap().push(format!("display {request:?}"));
            let log = self.0.clone();
            let undo: Undo = Box::new(move || {
                log.lock().unwrap().push("display undo".into());
                Ok(())
            });
            Box::pin(async move { Ok(("The screen's scale is now 125%.".to_string(), undo)) })
        }
    }

    fn assistant() -> (Assistant<FakeOps>, FakeOps) {
        let ops = FakeOps::default();
        (Assistant::new(Arc::new(RulesProvider), ops.clone()), ops)
    }

    fn calls(ops: &FakeOps) -> Vec<String> {
        ops.0.lock().unwrap().clone()
    }

    #[test]
    fn read_only_executes_immediately() {
        let (a, ops) = assistant();
        let r = zbus::block_on(a.ask(":1.1", "how much battery is left?"));
        assert_eq!(r.status, ReplyStatus::Done);
        assert_eq!(calls(&ops), vec!["battery"]);
    }

    #[test]
    fn state_change_requires_confirmation_from_same_caller() {
        let (a, ops) = assistant();
        let r = zbus::block_on(a.ask(":1.1", "Turn Bluetooth on"));
        assert_eq!(r.status, ReplyStatus::NeedsConfirmation);
        assert!(calls(&ops).is_empty(), "nothing may run before confirmation");
        let id = r.request_id.unwrap();

        let stolen = zbus::block_on(a.confirm(":1.99", &id));
        assert_eq!(stolen.status, ReplyStatus::Error);
        assert!(calls(&ops).is_empty(), "another caller cannot confirm");

        let ok = zbus::block_on(a.confirm(":1.1", &id));
        assert_eq!(ok.status, ReplyStatus::Done);
        assert_eq!(calls(&ops), vec!["bt-on"]);

        let replay = zbus::block_on(a.confirm(":1.1", &id));
        assert_eq!(replay.status, ReplyStatus::Error, "confirmation is single-use");
        assert_eq!(calls(&ops).len(), 1);
    }

    #[test]
    fn os_update_needs_confirmation_check_does_not() {
        let (a, ops) = assistant();
        assert_eq!(
            zbus::block_on(a.ask(":1.1", "check for updates")).status,
            ReplyStatus::Done
        );
        let r = zbus::block_on(a.ask(":1.1", "install updates"));
        assert_eq!(r.status, ReplyStatus::NeedsConfirmation);
        assert_eq!(calls(&ops), vec!["check-updates"]);
        zbus::block_on(a.confirm(":1.1", &r.request_id.unwrap()));
        assert_eq!(calls(&ops), vec!["check-updates", "install-update"]);
    }

    #[test]
    fn device_actions_need_confirmation_questions_do_not() {
        let (a, ops) = assistant();
        assert_eq!(zbus::block_on(a.ask(":1.1", "is wifi on?")).status, ReplyStatus::Done);
        assert_eq!(
            zbus::block_on(a.ask(":1.1", "is bluetooth on?")).status,
            ReplyStatus::Done
        );
        let open = zbus::block_on(a.ask(":1.1", "open bluetooth settings"));
        assert_eq!(open.status, ReplyStatus::Done);
        assert_eq!(
            calls(&ops),
            vec!["network-status", "bluetooth-status", "settings bluetooth"]
        );

        for (text, call) in [
            ("connect to my headphones", "connect headphones"),
            ("disconnect the mouse", "disconnect mouse"),
        ] {
            let r = zbus::block_on(a.ask(":1.1", text));
            assert_eq!(r.status, ReplyStatus::NeedsConfirmation, "{text}");
            assert!(r.message.contains('?'), "{}", r.message);
            assert!(
                !calls(&ops).contains(&call.to_string()),
                "nothing runs before confirmation"
            );
            zbus::block_on(a.confirm(":1.1", &r.request_id.unwrap()));
            assert_eq!(calls(&ops).last().unwrap(), call);
        }
    }

    /// Asks `text`, confirms it, and returns the keep-or-undo reply.
    fn change_screen(a: &Assistant<FakeOps>, ops: &FakeOps, text: &str, call: &str) -> AssistantReply {
        let r = zbus::block_on(a.ask(":1.1", text));
        assert_eq!(r.status, ReplyStatus::NeedsConfirmation, "{text}");
        assert!(r.message.contains("You can go back"), "{}", r.message);
        assert!(calls(ops).is_empty(), "nothing runs before confirmation");
        let r = zbus::block_on(a.confirm(":1.1", &r.request_id.unwrap()));
        assert_eq!(calls(ops), [call]);
        assert_eq!(r.status, ReplyStatus::NeedsConfirmation, "then asks to keep it");
        assert!(r.message.contains("Keep it?"), "{}", r.message);
        r
    }

    #[test]
    fn display_changes_are_kept_only_when_kept() {
        let (a, ops) = assistant();
        assert_eq!(
            zbus::block_on(a.ask(":1.1", "what's my screen resolution")).status,
            ReplyStatus::Done
        );
        assert_eq!(calls(&ops), ["display-status"]);
        ops.0.lock().unwrap().clear();

        // Kept: nothing goes back.
        let a = a.with_keep_time(Duration::from_millis(200));
        let r = change_screen(&a, &ops, "make the text bigger", "display Step(true)");
        let keep_id = r.request_id.unwrap();
        assert_eq!(
            zbus::block_on(a.confirm(":1.2", &keep_id)).status,
            ReplyStatus::Error,
            "only the caller keeps it"
        );
        let kept = zbus::block_on(a.confirm(":1.1", &keep_id));
        assert_eq!((kept.status, kept.message.as_str()), (ReplyStatus::Done, "Kept."));
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(calls(&ops), ["display Step(true)"]);

        // Not kept in time: goes back by itself; keeping later is too late.
        ops.0.lock().unwrap().clear();
        let r = change_screen(&a, &ops, "use the recommended resolution", "display Resolution(0, 0)");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(calls(&ops), ["display Resolution(0, 0)", "display undo"]);
        let late = zbus::block_on(a.confirm(":1.1", &r.request_id.unwrap()));
        assert!(late.message.contains("Too late"), "{}", late.message);

        // Cancel goes back at once.
        ops.0.lock().unwrap().clear();
        let r = change_screen(&a, &ops, "set display scale to 150%", "display Scale(150)");
        assert!(a.cancel(":1.1", &r.request_id.unwrap()));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(calls(&ops), ["display Scale(150)", "display undo"]);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(calls(&ops).len(), 2, "the timer does not go back twice");

        let r = zbus::block_on(a.ask(":1.1", "set display scale to 900%"));
        assert_eq!(r.status, ReplyStatus::NotUnderstood, "{}", r.message);
    }

    #[test]
    fn quiet_and_night_light_ask_first_questions_do_not() {
        let (a, ops) = assistant();
        for (q, call) in [
            ("is do not disturb on?", "dnd-status"),
            ("is night light on", "night-light-status"),
        ] {
            assert_eq!(zbus::block_on(a.ask(":1.1", q)).status, ReplyStatus::Done, "{q}");
            assert_eq!(calls(&ops).last().unwrap(), call);
        }
        for (text, question, call) in [
            (
                "Turn on do not disturb for 2 hours",
                "for 2 hours (until ",
                "dnd true 120",
            ),
            ("do not disturb", "until you turn it off", "dnd true 0"),
            ("turn off do not disturb", "Turn Do Not Disturb off?", "dnd false 0"),
            ("turn on night light", "now?", "night-light AlwaysOn"),
            ("turn night light off", "Turn Night Light off?", "night-light Off"),
        ] {
            let r = zbus::block_on(a.ask(":1.1", text));
            assert_eq!(r.status, ReplyStatus::NeedsConfirmation, "{text}");
            assert!(r.message.contains(question), "{text}: {}", r.message);
            assert_ne!(calls(&ops).last().unwrap(), call, "nothing runs before confirmation");
            let done = zbus::block_on(a.confirm(":1.1", &r.request_id.unwrap()));
            assert_eq!(done.status, ReplyStatus::Done);
            assert_eq!(calls(&ops).last().unwrap(), call);
        }
    }

    #[test]
    fn health_check_offers_fixes_that_still_ask_first() {
        let (a, ops) = assistant();
        let r = zbus::block_on(a.ask(":1.1", "What's wrong with my computer?"));
        assert_eq!(r.status, ReplyStatus::Done);
        assert_eq!(r.capability.as_deref(), Some("system.health"));
        assert!(r.message.starts_with("Found 8 problems."), "{}", r.message);
        assert_eq!(
            calls(&ops),
            vec!["health", "cleanup-report"],
            "nothing but the checks ran"
        );

        // Invalid or unknown fixes and repeats are not offered.
        let labels: Vec<&str> = r.actions.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Turn Wi-Fi on",
                "Free up 6.0 MiB",
                "Open Storage settings",
                "Start cups again"
            ]
        );
        let (wifi, space, storage, unit) = (&r.actions[0], &r.actions[1], &r.actions[2], &r.actions[3]);
        assert_eq!(wifi.question.as_deref(), Some("Turn Wi-Fi on?"));
        let q = space.question.as_deref().unwrap();
        assert!(
            q.starts_with("Free up 6.0 MiB? This will empty the trash (3.0 MiB)"),
            "{q}"
        );
        assert_eq!(storage.question, None, "opening a page changes nothing");
        assert!(unit.question.as_deref().unwrap().contains("administrator"));

        // Actions belong to the caller that asked, like any confirmation.
        let stolen = zbus::block_on(a.confirm(":1.99", &wifi.request_id));
        assert_eq!(stolen.status, ReplyStatus::Error);
        assert_eq!(calls(&ops).len(), 2);

        for (action, call) in [
            (wifi, "wifi"),
            // Only what holds something; never the runtimes it couldn't check.
            (space, "free trash,old_cache,system_logs"),
            (storage, "settings storage"),
            (unit, "restart cups.service user=false"),
        ] {
            let done = zbus::block_on(a.confirm(":1.1", &action.request_id));
            assert_eq!(done.status, ReplyStatus::Done, "{call}");
            assert_eq!(calls(&ops).last().unwrap(), call);
        }
        // Single use.
        let again = zbus::block_on(a.confirm(":1.1", &wifi.request_id));
        assert_eq!(again.status, ReplyStatus::Error);
    }

    #[test]
    fn cleanup_looks_first_then_asks_with_the_amounts() {
        let (a, ops) = assistant();
        let r = zbus::block_on(a.ask(":1.1", "How much space can I free?"));
        assert_eq!(r.status, ReplyStatus::Done);
        assert_eq!(r.capability.as_deref(), Some("storage.cleanup.status"));
        assert!(r.message.starts_with("I can safely free 6.0 MiB:"), "{}", r.message);
        assert!(
            r.message.contains("I couldn't check: Unused app runtimes."),
            "{}",
            r.message
        );
        assert!(r.message.contains("undo an update"), "{}", r.message);
        assert_eq!(r.actions.len(), 1);
        assert_eq!(r.actions[0].label, "Free up 6.0 MiB");
        assert!(r.actions[0]
            .question
            .as_deref()
            .unwrap()
            .contains("administrator password"));
        assert_eq!(calls(&ops), ["cleanup-report"], "only looked");

        let trash = zbus::block_on(a.ask(":1.1", "empty the trash"));
        assert_eq!(trash.status, ReplyStatus::NeedsConfirmation);
        assert_eq!(
            trash.message,
            "Free up 3.0 MiB? This will empty the trash (3.0 MiB). Files in the trash can't be brought back. \
             Your documents and apps are not touched."
        );
        assert!(
            !calls(&ops).iter().any(|c| c.starts_with("free")),
            "nothing deleted before confirming"
        );
        let done = zbus::block_on(a.confirm(":1.1", &trash.request_id.unwrap()));
        assert_eq!(done.status, ReplyStatus::Done);
        assert_eq!(calls(&ops).last().unwrap(), "free trash");

        // Afterwards there is nothing left (the fake empties after a cleanup).
        let again = zbus::block_on(a.ask(":1.1", "empty the trash"));
        assert_eq!(
            (again.status, again.message.as_str()),
            (ReplyStatus::Done, "The trash is already empty.")
        );
        let all = zbus::block_on(a.ask(":1.1", "free up space"));
        assert_eq!(all.status, ReplyStatus::Done);
        assert!(
            all.message.starts_with("There's nothing to clean up"),
            "{}",
            all.message
        );
        let status = zbus::block_on(a.ask(":1.1", "what's taking up space"));
        assert!(status.actions.is_empty());
    }

    #[test]
    fn fixes_map_onto_existing_intents() {
        assert_eq!(fix_intent(&Fix::Restart), Some(Intent::Reboot));
        assert_eq!(fix_intent(&Fix::TurnWifiOn), Some(Intent::SetWifi { enabled: true }));
        assert_eq!(
            fix_intent(&Fix::OpenSettings { page: "updates".into() }),
            Some(Intent::OpenSettings {
                page: SettingsPage::Updates
            })
        );
        for page in mados_api::health::FIX_PAGES {
            assert!(fix_intent(&Fix::OpenSettings { page: page.into() }).is_some(), "{page}");
        }
        assert_eq!(fix_intent(&Fix::OpenSettings { page: "x".into() }), None);
    }

    #[test]
    fn restart_service_is_validated() {
        let bad = Intent::RestartService {
            unit: "../../x".into(),
            user: true,
        };
        assert!(bad.validate().is_err());
        assert!(
            Intent::from_provider_json(r#"{"intent":"restart_service","unit":"cups.service","user":false}"#).is_ok()
        );
        assert!(
            Intent::from_provider_json(r#"{"intent":"restart_service","unit":"cups.mount","user":false}"#).is_err()
        );
    }

    #[test]
    fn cancel_discards() {
        let (a, ops) = assistant();
        let r = zbus::block_on(a.ask(":1.1", "reboot"));
        let id = r.request_id.unwrap();
        assert!(!a.cancel(":1.2", &id));
        assert!(a.cancel(":1.1", &id));
        assert_eq!(zbus::block_on(a.confirm(":1.1", &id)).status, ReplyStatus::Error);
        assert!(calls(&ops).is_empty());
    }

    fn labels(r: &AssistantReply) -> Vec<&str> {
        r.actions.iter().map(|a| a.label.as_str()).collect()
    }

    #[test]
    fn opens_apps_and_folders() {
        let (a, ops) = assistant();
        let ask = |t: &str| zbus::block_on(a.ask(":1.1", t));
        assert_eq!(ask("open steam").status, ReplyStatus::Done);
        assert_eq!(ask("open my downloads").status, ReplyStatus::Done);
        assert_eq!(
            calls(&ops),
            ["launch com.valvesoftware.Steam", "open /home/x/Downloads"]
        );

        // Several fit: the user picks, nothing starts before.
        let r = ask("open the text editor");
        assert_eq!(labels(&r), ["Open Kate", "Open KWrite"]);
        assert!(r.message.contains("Kate, KWrite"), "{}", r.message);
        assert_eq!(calls(&ops).len(), 2);
        zbus::block_on(a.confirm(":1.1", &r.actions[1].request_id));
        assert_eq!(calls(&ops).last().unwrap(), "launch org.x.Write");

        // Not installed: files by that name, and the app store.
        let r = ask("open taxes");
        assert_eq!(labels(&r), ["Open", "Show in folder", "Look in the app store"]);
        let r = ask("open discord");
        assert_eq!(labels(&r), ["Look in the app store"]);
        let n = calls(&ops).len();
        let look = zbus::block_on(a.confirm(":1.1", &r.actions[0].request_id));
        assert_eq!(look.status, ReplyStatus::NeedsConfirmation, "looking installs nothing");
        assert_eq!(calls(&ops).len(), n);
    }

    #[test]
    fn found_files_open_only_when_chosen_and_programs_never() {
        let (a, ops) = assistant();
        let r = zbus::block_on(a.ask(":1.1", "find taxes"));
        assert_eq!((r.status, r.message.as_str()), (ReplyStatus::Done, "the list"));
        assert!(calls(&ops).is_empty());
        let stolen = zbus::block_on(a.confirm(":1.9", &r.actions[0].request_id));
        assert_eq!(stolen.status, ReplyStatus::Error);
        zbus::block_on(a.confirm(":1.1", &r.actions[0].request_id));
        zbus::block_on(a.confirm(":1.1", &r.actions[1].request_id));
        assert_eq!(calls(&ops), ["open /home/x/taxes.pdf", "show /home/x/taxes.pdf"]);

        let r = zbus::block_on(a.ask(":1.1", "find setup"));
        assert_eq!(labels(&r), ["Show setup.exe", "Open setup.txt"]);
        let none = zbus::block_on(a.ask(":1.1", "find unicorns"));
        assert!(none.message.contains("nothing for \"unicorns\""), "{}", none.message);
        assert!(none.actions.is_empty());
    }

    #[test]
    fn installs_ask_about_the_exact_app_first() {
        let (a, ops) = assistant();
        let ask = |t: &str| zbus::block_on(a.ask(":1.1", t));
        let r = ask("Install Discord");
        assert_eq!(r.status, ReplyStatus::NeedsConfirmation);
        assert!(
            r.message
                .starts_with("Install Discord from Flathub? \"Does things\" (com.discordapp.Discord)."),
            "{}",
            r.message
        );
        assert!(calls(&ops).is_empty(), "nothing installs before confirmation");
        zbus::block_on(a.confirm(":1.1", &r.request_id.unwrap()));
        assert_eq!(calls(&ops), ["install com.discordapp.Discord"]);

        let r = ask("install chat");
        assert_eq!(labels(&r), ["Install Chat A", "Install Chat B"]);
        assert!(
            r.actions.iter().all(|a| a.question.is_some()),
            "each still asks before installing"
        );
        for already in ["install steam", "install valve steam"] {
            let r = ask(already);
            assert_eq!(r.message, "Steam is already installed.");
            assert_eq!(labels(&r), ["Open Steam"]);
        }
        assert!(ask("install unicorns").message.contains("nothing called"));
        assert_eq!(ask("install offline").status, ReplyStatus::Error);
        assert_eq!(calls(&ops).len(), 1);
    }

    #[test]
    fn a_model_cannot_name_a_path_or_app_id() {
        for json in [
            r#"{"intent":"open_file","path":"/home/x/a.pdf"}"#,
            r#"{"intent":"show_in_folder","path":"/home/x/a.pdf"}"#,
            r#"{"intent":"install_store_app","id":"org.x.Y","name":"Y"}"#,
        ] {
            assert!(Intent::from_provider_json(json).is_err(), "{json}");
        }
    }

    #[test]
    fn commands_denied_and_unknown_reported() {
        let (a, ops) = assistant();
        assert_eq!(
            zbus::block_on(a.ask(":1.1", "sudo rm -rf /")).status,
            ReplyStatus::Denied
        );
        assert_eq!(
            zbus::block_on(a.ask(":1.1", "sing a song")).status,
            ReplyStatus::NotUnderstood
        );
        assert!(calls(&ops).is_empty());
    }

    #[test]
    fn provider_json_is_strict() {
        assert_eq!(Intent::from_provider_json(r#"{"intent":"reboot"}"#), Ok(Intent::Reboot));
        assert!(Intent::from_provider_json(r#"{"intent":"shell","cmd":"ls"}"#).is_err());
        assert!(Intent::from_provider_json(r#"{"intent":"reboot","now":true}"#).is_err());
        assert!(Intent::from_provider_json(r#"{"intent":"set_brightness","percent":101}"#).is_err());
        assert!(Intent::from_provider_json(r#"{"intent":"install_app","name":"a\u0000b"}"#).is_err());
        assert_eq!(
            Intent::from_provider_json(r#"{"intent":"open_settings","page":"network"}"#),
            Ok(Intent::OpenSettings {
                page: crate::intent::SettingsPage::Network
            })
        );
        assert!(
            Intent::from_provider_json(r#"{"intent":"open_settings","page":"../../etc"}"#).is_err(),
            "pages are a closed set"
        );
        assert!(Intent::from_provider_json(r#"{"intent":"open_settings"}"#).is_err());
        assert_eq!(
            Intent::from_provider_json(r#"{"intent":"set_do_not_disturb","enabled":true,"minutes":90}"#),
            Ok(Intent::SetDoNotDisturb {
                enabled: true,
                minutes: 90
            })
        );
        assert!(
            Intent::from_provider_json(r#"{"intent":"set_do_not_disturb","enabled":false,"minutes":5}"#).is_err(),
            "off takes no duration"
        );
        assert!(
            Intent::from_provider_json(r#"{"intent":"set_do_not_disturb","enabled":true,"minutes":99999}"#).is_err()
        );
        assert!(Intent::from_provider_json(r#"{"intent":"set_do_not_disturb","enabled":true}"#).is_err());
        assert_eq!(
            Intent::from_provider_json(r#"{"intent":"set_night_light","mode":"schedule"}"#),
            Ok(Intent::SetNightLight {
                mode: NightLightMode::Schedule
            })
        );
        assert!(Intent::from_provider_json(r#"{"intent":"set_night_light","mode":"blue"}"#).is_err());
    }

    #[test]
    fn settings_page_names_match_the_app() {
        use crate::intent::SettingsPage;
        let app = include_str!("../../../apps/mados-settings/src/main.rs");
        for page in SettingsPage::ALL {
            let wire = serde_json::to_value(page).unwrap();
            assert_eq!(wire, page.id(), "serialized name is the page name");
            assert!(
                app.contains(&format!("add(\"{}\", \"{}\"", page.id(), page.title())),
                "mados-settings has no page {} titled {}",
                page.id(),
                page.title()
            );
        }
    }
}
