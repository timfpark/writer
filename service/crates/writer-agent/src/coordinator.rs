//! [`AgentCoordinator`] orchestration engine (ADR 0013 and ADR 0014):
//! GPU preemption, quietness gates, dual-layer passage anchoring, chapter-settled
//! living artifacts, A/B trials, and direct [`WorkspaceStore`] / [`AgentStore`]
//! persistence.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast, mpsc, oneshot, watch};
use writer_agent_contract::{
    AbChoice, AbChoiceResolution, AbSlot, AbTrialConfigureError, AbTrialConfigureRequest,
    AbTrialService, AgentFuture, AgentServiceError, AssembledReading, BATTERY_DUTY_BUDGET,
    BATTERY_DUTY_WINDOW, ChatTurnRequest, CloudConsentSnapshot, CloudConsentUpdate,
    CloudConsentUpdateError, ContextDocument, ConversationEngine, CoordinatorError, DocumentInput,
    DocumentReviewDoneStatus, DocumentReviewEvent, DocumentReviewPassageInput,
    DocumentReviewStream, FindingContext, FixedMemoryMonitor, FixedPowerMonitor, HistoryMessage,
    HistoryRole, HostMemoryMonitor, InstalledModel, LiveFindingAnchor, LiveReviewFinding,
    LivingArtifactInput, ModeReadiness, ModelChatRequest, ModelMode, ModelProvider, ModelSettings,
    ModelSettingsUpdate, ModelStreamEvent, ModelStructuredRequest, ModelUpdateError,
    PairWriterAbTrialSnapshot, PairWriterIssue, PairWriterModelsSnapshot, PairWriterModes,
    PairWriterPromptsSnapshot, PairWriterRuntime, PairWriterRuntimes, PairWriterStatus, PauseState,
    PendingAbComparison, PendingAbComparisonRecord, PendingReviewAbComparison,
    PendingReviewAbComparisonRecord, PowerMonitor, PowerPolicyStatus, PowerSource, PromptMode,
    PromptSettings, PromptSettingsUpdate, PromptUpdateError, ReadSource, ReadSourceKind,
    ReadingScope, ReplyError, ReplyErrorKind, ReplyMetrics, ReviewAbChoiceResolution, ReviewEngine,
    ReviewPassageInput, ReviewRequest, RuntimeReadiness, SampleDecision, ScriptedChatHint,
    ScriptedStructuredHint, StartDocumentReviewRequest, StartThreadTurnRequest, ThreadTurnEvent,
    ThreadTurnStarted, ThreadTurnStream, UnconfiguredProvider, WorkspaceAgentEvent,
    WorkspaceEventStream, available_model_memory_gb, build_models_snapshot, lookup_cloud_model,
    model_matches, normalize_requested_model,
};
use writer_domain::{
    AbTrialConfig, AbTrialEndedReason, AbTrialMode, AbVariant, AgentSettings, ArtifactEntry,
    ArtifactKind, ArtifactSlice, AuditErrorCode, AuditOutcome, AuditRecord, BackgroundAgent,
    BlockKind, CURRENT_CLOUD_DISCLOSURE_VERSION, CloudConsent, Conflict, Dismissal, Finding,
    FindingCategory as DomainFindingCategory, FindingFallbackPrompts, FindingId, FindingPassage,
    FindingWithAudit, FindingsUpdate, Item, ItemId, ItemKind, Markdown, ModelLocality,
    NewAbOutcome, NewTurn, PageQuery, ReadSource as DomainReadSource,
    ReadSourceKind as DomainReadSourceKind, ReadingScope as DomainReadingScope,
    ReplyMetrics as DomainReplyMetrics, ReviewedPassageHash, SnapshotId, ThreadId, TriggerKind,
    Turn, TurnAddedDocument, TurnCompletion, TurnId, TurnInitiator, TurnSelection, TurnStatus,
    WhatItRead, WorkspaceItem, book_root_map, daily_writer_run_id, resolve_book_root_id,
    utc_rfc3339_now,
};
use writer_kit::sha256_hex;
use writer_storage::{AgentStore, StoreError, WorkspaceStore};

use crate::ab::{
    build_trial_view, end_ab_trial_if_baseline_changed, evaluate_trial_sampling, random_bool,
    random_uuid_v4, validate_and_build_ab_trial,
};
use crate::artifacts::{
    ResolvedContinuityCandidate, anchor_quote_in_blocks, compute_entry_id, continuity_finding_id,
    continuity_schema, deduplicate_continuity_candidates, format_story_notes_for_prompt,
    format_timeline_for_prompt, living_artifacts_for_chat, merge_book_artifacts,
    parse_continuity_response, parse_story_notes_response, parse_timeline_response,
    story_notes_schema, timeline_schema,
};
use crate::diff::compute_revival_diff;
use crate::prompt::PromptRegistry;
use crate::quietness::{
    CHAPTER_MIN_WORDS, CapCandidate, MAX_FINDINGS_PER_CHAPTER, MAX_PAUSE_FINDINGS_PER_SCENE,
    apply_scene_density_caps, detect_document_shape, pause_quietness_skip_reason,
};
use crate::reading::{assemble_reading, count_words, format_words};
use crate::review::{
    DocumentBlock, deterministic_uuid_v5, parse_structured_findings, pause_findings_schema,
    resolve_quote_in_text, split_document_blocks,
};

/// Default AC settle idle window after substantive edits before chapter-settled
/// extraction runs (5 minutes, per ADR 0011 and ADR 0013).
pub const DEFAULT_CHAPTER_SETTLE_DELAY: Duration = Duration::from_secs(300);

/// Maximum number of queued chapter-settled / continuity jobs held at once.
const MAX_CHAPTER_QUEUE: usize = 64;

/// Marks an expired A/B trial inactive in persisted settings when its count or
/// period boundary is crossed at turn or review time.
async fn expire_ab_trial_in_store(
    agent_store: &Arc<dyn AgentStore>,
    trial_id: String,
    reason: AbTrialEndedReason,
    ended_at: String,
) {
    let Ok(mut settings) = agent_store.get_settings().await else {
        return;
    };
    if let Some(ref mut trial) = settings.active_ab_trial
        && trial.trial_id == trial_id
        && trial.active
    {
        trial.active = false;
        trial.ended_reason = Some(reason);
        trial.ended_at = Some(ended_at);
        let _ = agent_store.replace_settings(settings).await;
    }
}

fn map_store_to_service_err(err: StoreError) -> AgentServiceError {
    match err {
        StoreError::NotFound => AgentServiceError::NotFound,
        _ => AgentServiceError::Internal,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ModeLocalities {
    conversation: ModelLocality,
    pause_review: ModelLocality,
    review: ModelLocality,
}

impl ModeLocalities {
    fn for_mode(&self, mode: ModelMode) -> ModelLocality {
        match mode {
            ModelMode::Conversation => self.conversation,
            ModelMode::PauseReview => self.pause_review,
            ModelMode::Review => self.review,
        }
    }

    fn set_mode(&mut self, mode: ModelMode, locality: ModelLocality) {
        match mode {
            ModelMode::Conversation => self.conversation = locality,
            ModelMode::PauseReview => self.pause_review = locality,
            ModelMode::Review => self.review = locality,
        }
    }
}

/// Side-by-side local/cloud provider routing and server-side fail-closed cloud
/// consent enforcement (ADR 0017).
#[derive(Clone)]
struct ProviderRouter {
    local: Arc<dyn ModelProvider>,
    cloud: Option<Arc<dyn ModelProvider>>,
    cloud_consent: Arc<std::sync::RwLock<CloudConsent>>,
    known_cloud_models: Arc<std::sync::RwLock<HashSet<String>>>,
    mode_localities: Arc<std::sync::RwLock<ModeLocalities>>,
}

struct ResolvedProviderCall {
    provider: Arc<dyn ModelProvider>,
    locality: ModelLocality,
    provider_label: String,
    sku: Option<String>,
}

const CONSENT_REQUIRED_DETAIL: &str = "Cloud model consent is required before sending manuscript text to a cloud model. Open Model settings to review terms and grant consent.";

impl ProviderRouter {
    fn new(local: Arc<dyn ModelProvider>, cloud: Option<Arc<dyn ModelProvider>>) -> Self {
        Self {
            local,
            cloud,
            cloud_consent: Arc::new(std::sync::RwLock::new(CloudConsent::default())),
            known_cloud_models: Arc::new(std::sync::RwLock::new(HashSet::new())),
            mode_localities: Arc::new(std::sync::RwLock::new(ModeLocalities::default())),
        }
    }

    fn consent(&self) -> CloudConsent {
        self.cloud_consent
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn has_active_consent(&self) -> bool {
        self.consent().is_active()
    }

    fn set_consent(&self, consent: CloudConsent) {
        let mut guard = self
            .cloud_consent
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = consent;
    }

    fn remember_cloud_models(&self, models: &[InstalledModel]) {
        let mut guard = self
            .known_cloud_models
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for m in models {
            if m.locality == ModelLocality::Cloud {
                guard.insert(m.name.clone());
            }
        }
    }

    fn remember_cloud_model_name(&self, model: &str) {
        let trimmed = model.trim();
        if !trimmed.is_empty() {
            self.known_cloud_models
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(trimmed.to_owned());
        }
    }

    fn remember_trial_cloud_models(&self, trial: &AbTrialConfig) {
        if trial.baseline_locality == Some(ModelLocality::Cloud) {
            self.remember_cloud_model_name(&trial.baseline.model);
        }
        if trial.challenger_locality == Some(ModelLocality::Cloud) {
            self.remember_cloud_model_name(&trial.challenger.model);
        }
    }

    fn is_cloud_model_name(&self, model: &str) -> bool {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return false;
        }
        if lookup_cloud_model(trimmed).is_some() {
            return true;
        }
        self.known_cloud_models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(trimmed)
    }

    fn is_cloud_variant(&self, model: &str, locality_hint: Option<ModelLocality>) -> bool {
        match locality_hint {
            Some(ModelLocality::Cloud) => true,
            Some(ModelLocality::Local) => false,
            None => self.is_cloud_model_name(model),
        }
    }

    fn mode_locality(&self, mode: ModelMode, model: Option<&str>) -> ModelLocality {
        let recorded = self
            .mode_localities
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .for_mode(mode);
        if recorded == ModelLocality::Cloud || model.is_some_and(|m| self.is_cloud_model_name(m)) {
            ModelLocality::Cloud
        } else {
            ModelLocality::Local
        }
    }

    fn set_mode_localities(&self, localities: ModeLocalities) {
        let mut guard = self
            .mode_localities
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = localities;
    }

    fn metadata_for(&self, locality: ModelLocality, model: &str) -> (String, Option<String>) {
        match locality {
            ModelLocality::Cloud => {
                if let Some(meta) = lookup_cloud_model(model) {
                    (meta.provider.to_owned(), Some(meta.sku.to_owned()))
                } else {
                    ("proxy".to_owned(), None)
                }
            }
            ModelLocality::Local => (
                self.local.provider_name().unwrap_or("ollama").to_owned(),
                None,
            ),
        }
    }

    /// Resolves the concrete [`ModelProvider`] and disclosure metadata for a
    /// model call, failing closed with `ConsentRequired` (zero outbound proxy
    /// traffic) whenever a cloud model is targeted without active consent.
    fn resolve_for_call(
        &self,
        mode: Option<ModelMode>,
        model: Option<&str>,
    ) -> Result<ResolvedProviderCall, ReplyError> {
        self.resolve_for_call_with_hint(mode, model, None)
    }

    fn resolve_for_call_with_hint(
        &self,
        mode: Option<ModelMode>,
        model: Option<&str>,
        locality_hint: Option<ModelLocality>,
    ) -> Result<ResolvedProviderCall, ReplyError> {
        let locality = match (mode, locality_hint) {
            (_, Some(hint)) => hint,
            (Some(m), None) => self.mode_locality(m, model),
            (None, None) => {
                if model.is_some_and(|name| self.is_cloud_model_name(name)) {
                    ModelLocality::Cloud
                } else {
                    ModelLocality::Local
                }
            }
        };

        if locality == ModelLocality::Cloud {
            if !self.has_active_consent() {
                return Err(ReplyError {
                    kind: ReplyErrorKind::ConsentRequired,
                    detail: CONSENT_REQUIRED_DETAIL.to_owned(),
                });
            }
            let Some(cloud) = &self.cloud else {
                return Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "Local cloud proxy is not configured. Set WRITER_PROXY_URL and WRITER_PROXY_API_KEY and run proxy/start, or switch this mode to a local model."
                        .to_owned(),
                });
            };
            let (provider_label, sku) =
                self.metadata_for(ModelLocality::Cloud, model.unwrap_or_default());
            Ok(ResolvedProviderCall {
                provider: Arc::clone(cloud),
                locality: ModelLocality::Cloud,
                provider_label,
                sku,
            })
        } else {
            let (provider_label, sku) =
                self.metadata_for(ModelLocality::Local, model.unwrap_or_default());
            Ok(ResolvedProviderCall {
                provider: Arc::clone(&self.local),
                locality: ModelLocality::Local,
                provider_label,
                sku,
            })
        }
    }

    async fn status_for(&self, active: &ModelSettings) -> PairWriterStatus {
        let local_fut = self.local.status_for(active);
        let cloud_fut = async {
            match &self.cloud {
                Some(cloud) => Some(cloud.status_for(active).await),
                None => None,
            }
        };
        let (local_status, cloud_status) = tokio::join!(local_fut, cloud_fut);
        let consent = self.consent();
        let consent_active = consent.is_active();
        let proxy_readiness = match &cloud_status {
            Some(cs) => cs.runtimes.proxy.clone(),
            None => RuntimeReadiness::not_configured(
                "Local cloud proxy is not configured. Set WRITER_PROXY_URL and WRITER_PROXY_API_KEY and run proxy/start to use cloud models.",
            ),
        };
        let ollama_readiness = local_status.runtimes.ollama.clone();

        let pick_mode = |mode: ModelMode,
                         active_model: Option<&str>,
                         local_mode: ModeReadiness,
                         cloud_mode: Option<ModeReadiness>|
         -> ModeReadiness {
            let locality = self.mode_locality(mode, active_model);
            if locality == ModelLocality::Local {
                return local_mode;
            }
            let (provider_label, sku) =
                self.metadata_for(ModelLocality::Cloud, active_model.unwrap_or_default());
            if !consent_active {
                return ModeReadiness {
                    ready: false,
                    model: active_model.map(str::to_owned),
                    locality: ModelLocality::Cloud,
                    provider: Some(provider_label),
                    sku,
                    issue: Some(PairWriterIssue::NotConfigured),
                    detail: Some(CONSENT_REQUIRED_DETAIL.to_owned()),
                };
            }
            match cloud_mode {
                Some(cm) => cm,
                None => ModeReadiness {
                    ready: false,
                    model: active_model.map(str::to_owned),
                    locality: ModelLocality::Cloud,
                    provider: Some(provider_label),
                    sku,
                    issue: Some(PairWriterIssue::NotConfigured),
                    detail: Some(
                        "Local cloud proxy is not configured. Set WRITER_PROXY_URL and WRITER_PROXY_API_KEY and run proxy/start, or switch this mode to a local model."
                            .to_owned(),
                    ),
                },
            }
        };

        let conversation = pick_mode(
            ModelMode::Conversation,
            active.conversation.as_deref(),
            local_status.modes.conversation,
            cloud_status.as_ref().map(|s| s.modes.conversation.clone()),
        );
        let pause_review = pick_mode(
            ModelMode::PauseReview,
            active.pause_review.as_deref(),
            local_status.modes.pause_review,
            cloud_status.as_ref().map(|s| s.modes.pause_review.clone()),
        );
        let review = pick_mode(
            ModelMode::Review,
            active.review.as_deref(),
            local_status.modes.review,
            cloud_status.as_ref().map(|s| s.modes.review.clone()),
        );

        PairWriterStatus {
            ready: conversation.ready,
            provider: conversation.provider.clone().or(local_status.provider),
            model: conversation.model.clone(),
            issue: conversation.issue,
            detail: conversation.detail.clone(),
            modes: PairWriterModes {
                conversation,
                pause_review,
                review,
            },
            runtimes: PairWriterRuntimes {
                ollama: ollama_readiness,
                proxy: proxy_readiness,
            },
            cloud_consent: CloudConsentSnapshot::from_consent(&consent),
            paused: false,
            resume_anyway: false,
            power: local_status.power,
        }
    }

    async fn list_all_installed_models(
        &self,
    ) -> (Option<Vec<InstalledModel>>, Option<Vec<InstalledModel>>) {
        let local_fut = self.local.list_installed_models();
        let cloud_fut = async {
            match &self.cloud {
                Some(cloud) => cloud.list_installed_models().await.ok(),
                None => None,
            }
        };
        let (local_res, cloud_opt) = tokio::join!(local_fut, cloud_fut);
        if let Some(ref cloud_models) = cloud_opt {
            self.remember_cloud_models(cloud_models);
        }
        (local_res.ok(), cloud_opt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancelMode {
    Running,
    Stop,
    Delete,
}

struct ActiveTurn {
    thread_id: ThreadId,
    uses_local: bool,
    uses_cloud: bool,
    cancel_tx: watch::Sender<CancelMode>,
    done: Arc<Notify>,
}

struct ActiveTurnGuard {
    slot: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    done: Arc<Notify>,
    chapter_notify: Arc<Notify>,
    permit: Option<OwnedSemaphorePermit>,
    released: bool,
}

impl ActiveTurnGuard {
    fn release_now(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = None;
        }
        self.permit.take();
        self.done.notify_waiters();
        self.chapter_notify.notify_one();
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewCancelReason {
    Running,
    PreemptedByChat,
    Paused,
    ConsentWithdrawn,
    EditedInside,
    Deleted,
}

struct ActiveReview {
    id: u64,
    document_id: ItemId,
    uses_local: bool,
    uses_cloud: bool,
    required_block_hashes: HashMap<String, usize>,
    cancel_tx: watch::Sender<ReviewCancelReason>,
    done: Arc<Notify>,
}

struct ActiveReviewGuard {
    id: u64,
    slot: Arc<std::sync::Mutex<Option<ActiveReview>>>,
    done: Arc<Notify>,
    released: bool,
}

impl ActiveReviewGuard {
    fn release_now(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.as_ref().is_some_and(|active| active.id == self.id) {
                *guard = None;
            }
        }
        self.done.notify_waiters();
    }
}

impl Drop for ActiveReviewGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

struct ReviewRateGuard {
    rate_state: Arc<std::sync::Mutex<ReviewRateState>>,
    document_id: ItemId,
    started: Instant,
    on_battery: bool,
    recorded: bool,
}

impl ReviewRateGuard {
    fn record_now(&mut self) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        let mut rate = self
            .rate_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rate.record_review(
            self.document_id.clone(),
            Instant::now(),
            self.started.elapsed(),
            self.on_battery,
        );
    }
}

impl Drop for ReviewRateGuard {
    fn drop(&mut self) {
        self.record_now();
    }
}

/// Rolling period limits: at most 12 reviews per document per 60 s window and
/// ADR 0011/0013's 10% GPU duty cycle (60 s per 10-minute rolling window) on battery.
const DOC_REVIEW_PERIOD: Duration = Duration::from_secs(60);
const MAX_REVIEWS_PER_DOC_PER_PERIOD: usize = 12;

#[derive(Default)]
struct ReviewRateState {
    battery_gpu_spans: Vec<(Instant, Duration)>,
    doc_reviews: HashMap<ItemId, Vec<Instant>>,
}

impl ReviewRateState {
    fn prune(&mut self, now: Instant) {
        self.battery_gpu_spans
            .retain(|(at, _)| now.saturating_duration_since(*at) < BATTERY_DUTY_WINDOW);
        for timestamps in self.doc_reviews.values_mut() {
            timestamps.retain(|at| now.saturating_duration_since(*at) < DOC_REVIEW_PERIOD);
        }
        self.doc_reviews.retain(|_, v| !v.is_empty());
    }

    fn is_battery_duty_limited(&mut self, now: Instant) -> bool {
        self.prune(now);
        let used: Duration = self.battery_gpu_spans.iter().map(|(_, d)| *d).sum();
        used >= BATTERY_DUTY_BUDGET
    }

    fn is_doc_rate_limited(&mut self, doc_id: &ItemId, now: Instant) -> bool {
        self.prune(now);
        self.doc_reviews
            .get(doc_id)
            .is_some_and(|ts| ts.len() >= MAX_REVIEWS_PER_DOC_PER_PERIOD)
    }

    fn record_review(
        &mut self,
        doc_id: ItemId,
        now: Instant,
        duration: Duration,
        on_battery: bool,
    ) {
        self.prune(now);
        self.doc_reviews.entry(doc_id).or_default().push(now);
        if on_battery {
            self.battery_gpu_spans.push((now, duration));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChapterCancelReason {
    Running,
    PreemptedByChat,
    Paused,
    ConsentWithdrawn,
    NewerEdit,
    Moved,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ChapterJob {
    SettleChapter {
        document_id: ItemId,
        expected_revision: Option<String>,
        force_immediate: bool,
    },
    RecheckContinuity {
        document_id: ItemId,
        trigger: TriggerKind,
        force_immediate: bool,
    },
}

impl ChapterJob {
    fn document_id(&self) -> &ItemId {
        match self {
            Self::SettleChapter { document_id, .. }
            | Self::RecheckContinuity { document_id, .. } => document_id,
        }
    }

    fn force_immediate(&self) -> bool {
        match self {
            Self::SettleChapter {
                force_immediate, ..
            }
            | Self::RecheckContinuity {
                force_immediate, ..
            } => *force_immediate,
        }
    }
}

struct ActiveChapterJob {
    document_id: ItemId,
    uses_local: bool,
    uses_cloud: bool,
    cancel_tx: watch::Sender<ChapterCancelReason>,
    handle: Option<tokio::task::AbortHandle>,
}

struct ChapterQueueState {
    queue: VecDeque<ChapterJob>,
    active: Option<ActiveChapterJob>,
    debounce_timers: HashMap<ItemId, tokio::task::AbortHandle>,
    settle_delay: Duration,
    worker_started: bool,
}

impl ChapterQueueState {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            active: None,
            debounce_timers: HashMap::new(),
            settle_delay: DEFAULT_CHAPTER_SETTLE_DELAY,
            worker_started: false,
        }
    }

    fn enqueue(&mut self, job: ChapterJob) {
        // Deduplicate queued jobs for the same document, upgrading to SettleChapter
        // or force_immediate when a stronger request arrives.
        if let Some(pos) = self
            .queue
            .iter()
            .position(|existing| existing.document_id() == job.document_id())
        {
            let existing = self.queue.remove(pos).expect("valid index");
            let merged = match (existing, job) {
                (
                    ChapterJob::SettleChapter {
                        document_id,
                        force_immediate: f1,
                        ..
                    },
                    ChapterJob::SettleChapter {
                        expected_revision,
                        force_immediate: f2,
                        ..
                    },
                ) => ChapterJob::SettleChapter {
                    document_id,
                    expected_revision,
                    force_immediate: f1 || f2,
                },
                (
                    ChapterJob::SettleChapter {
                        document_id,
                        expected_revision,
                        force_immediate: f1,
                    },
                    ChapterJob::RecheckContinuity {
                        force_immediate: f2,
                        ..
                    },
                ) => ChapterJob::SettleChapter {
                    document_id,
                    expected_revision,
                    force_immediate: f1 || f2,
                },
                (_, newer) => newer,
            };
            if merged.force_immediate() {
                self.queue.push_front(merged);
            } else {
                self.queue.push_back(merged);
            }
            return;
        }
        while self.queue.len() >= MAX_CHAPTER_QUEUE {
            self.queue.pop_back();
        }
        if job.force_immediate() {
            self.queue.push_front(job);
        } else {
            self.queue.push_back(job);
        }
    }
}

/// Application-level pair-writing engine (ADR 0013): owns prompt registry,
/// reading assembly, single GPU permit, chat preemption, Pause, OS power
/// policy, per-mode [`ModelSettings`], quietness gates, density caps,
/// chapter-settled artifact & continuity jobs, and workspace event broadcast.
pub struct AgentCoordinator {
    workspace_store: Arc<dyn WorkspaceStore>,
    agent_store: Arc<dyn AgentStore>,
    provider: Arc<dyn ModelProvider>,
    router: ProviderRouter,
    prompts: Arc<PromptRegistry>,
    power_monitor: Arc<dyn PowerMonitor>,
    memory_monitor: Arc<dyn HostMemoryMonitor>,
    default_models: ModelSettings,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    default_prompts: PromptSettings,
    prompt_settings: Arc<std::sync::RwLock<PromptSettings>>,
    ab_trial: Arc<std::sync::RwLock<Option<AbTrialConfig>>>,
    pending_comparisons: Arc<std::sync::Mutex<HashMap<ThreadId, PendingAbComparisonRecord>>>,
    pending_review_comparisons:
        Arc<std::sync::Mutex<HashMap<ItemId, PendingReviewAbComparisonRecord>>>,
    settings_lock: Arc<tokio::sync::Mutex<()>>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    active_review: Arc<std::sync::Mutex<Option<ActiveReview>>>,
    chapter_queue: Arc<std::sync::Mutex<ChapterQueueState>>,
    chapter_notify: Arc<Notify>,
    doc_deletion_seq: Arc<std::sync::Mutex<HashMap<ItemId, u64>>>,
    next_review_id: AtomicU64,
    pause_state: Arc<std::sync::RwLock<PauseState>>,
    rate_state: Arc<std::sync::Mutex<ReviewRateState>>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    shutdown_tx: watch::Sender<bool>,
}

impl AgentCoordinator {
    pub fn new(
        workspace_store: Arc<dyn WorkspaceStore>,
        agent_store: Arc<dyn AgentStore>,
        provider: Arc<dyn ModelProvider>,
        prompts: PromptRegistry,
    ) -> Self {
        Self::new_with_power(
            workspace_store,
            agent_store,
            provider,
            prompts,
            Arc::new(FixedPowerMonitor::ac()),
        )
    }

    pub fn new_with_power(
        workspace_store: Arc<dyn WorkspaceStore>,
        agent_store: Arc<dyn AgentStore>,
        provider: Arc<dyn ModelProvider>,
        prompts: PromptRegistry,
        power_monitor: Arc<dyn PowerMonitor>,
    ) -> Self {
        Self::new_with_monitors(
            workspace_store,
            agent_store,
            provider,
            prompts,
            power_monitor,
            Arc::new(FixedMemoryMonitor::new(None)),
        )
    }

    pub fn new_with_monitors(
        workspace_store: Arc<dyn WorkspaceStore>,
        agent_store: Arc<dyn AgentStore>,
        provider: Arc<dyn ModelProvider>,
        prompts: PromptRegistry,
        power_monitor: Arc<dyn PowerMonitor>,
        memory_monitor: Arc<dyn HostMemoryMonitor>,
    ) -> Self {
        Self::new_with_cloud(
            workspace_store,
            agent_store,
            provider,
            None,
            prompts,
            power_monitor,
            memory_monitor,
        )
    }

    pub fn new_with_cloud(
        workspace_store: Arc<dyn WorkspaceStore>,
        agent_store: Arc<dyn AgentStore>,
        provider: Arc<dyn ModelProvider>,
        cloud_provider: Option<Arc<dyn ModelProvider>>,
        prompts: PromptRegistry,
        power_monitor: Arc<dyn PowerMonitor>,
        memory_monitor: Arc<dyn HostMemoryMonitor>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(64);
        let (shutdown_tx, _) = watch::channel(false);
        let default_models = provider.default_models();
        let model_settings = Arc::new(std::sync::RwLock::new(default_models.clone()));
        let default_prompts = PromptSettings::default();
        let prompt_settings = Arc::new(std::sync::RwLock::new(default_prompts.clone()));
        let router = ProviderRouter::new(Arc::clone(&provider), cloud_provider);
        Self {
            workspace_store,
            agent_store,
            provider,
            router,
            prompts: Arc::new(prompts),
            power_monitor,
            memory_monitor,
            default_models,
            model_settings,
            default_prompts,
            prompt_settings,
            ab_trial: Arc::new(std::sync::RwLock::new(None)),
            pending_comparisons: Arc::new(std::sync::Mutex::new(HashMap::new())),
            pending_review_comparisons: Arc::new(std::sync::Mutex::new(HashMap::new())),
            settings_lock: Arc::new(tokio::sync::Mutex::new(())),
            gpu_permit: Arc::new(Semaphore::new(1)),
            active_turn: Arc::new(std::sync::Mutex::new(None)),
            active_review: Arc::new(std::sync::Mutex::new(None)),
            chapter_queue: Arc::new(std::sync::Mutex::new(ChapterQueueState::new())),
            chapter_notify: Arc::new(Notify::new()),
            doc_deletion_seq: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_review_id: AtomicU64::new(1),
            pause_state: Arc::new(std::sync::RwLock::new(PauseState::default())),
            rate_state: Arc::new(std::sync::Mutex::new(ReviewRateState::default())),
            events_tx,
            shutdown_tx,
        }
    }

    pub fn unconfigured(
        workspace_store: Arc<dyn WorkspaceStore>,
        agent_store: Arc<dyn AgentStore>,
    ) -> Self {
        Self::new(
            workspace_store,
            agent_store,
            Arc::new(UnconfiguredProvider),
            PromptRegistry::embedded(),
        )
    }

    /// Returns `true` when backed by a scripted provider.
    pub fn is_scripted(&self) -> bool {
        self.provider.provider_name() == Some("scripted")
    }

    /// Initializes Pause, per-mode [`ModelSettings`], per-mode [`PromptSettings`],
    /// cloud consent, and any persisted A/B trial from `AgentStore` settings on
    /// startup (ADR 0013 / ADR 0014 / ADR 0017).
    pub fn initialize_settings(&self, settings: &AgentSettings) {
        self.initialize_pause(settings.paused);
        self.router.set_consent(settings.cloud_consent.clone());

        let resolve_mode = |override_model: &Option<String>,
                            override_locality: Option<ModelLocality>,
                            default_model: &Option<String>|
         -> (Option<String>, ModelLocality) {
            let trimmed = override_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(model) = trimmed {
                let is_cloud = override_locality == Some(ModelLocality::Cloud)
                    || lookup_cloud_model(model).is_some();
                if is_cloud {
                    return (Some(model.to_owned()), ModelLocality::Cloud);
                }
                if default_model.is_some() {
                    return (Some(model.to_owned()), ModelLocality::Local);
                }
            }
            (default_model.clone(), ModelLocality::Local)
        };

        let (conv_m, conv_l) = resolve_mode(
            &settings.conversation_model,
            settings.conversation_locality,
            &self.default_models.conversation,
        );
        let (pause_m, pause_l) = resolve_mode(
            &settings.pause_review_model,
            settings.pause_review_locality,
            &self.default_models.pause_review,
        );
        let (rev_m, rev_l) = resolve_mode(
            &settings.review_model,
            settings.review_locality,
            &self.default_models.review,
        );
        let resolved_models = ModelSettings {
            conversation: conv_m,
            pause_review: pause_m,
            review: rev_m,
        };
        let resolved_localities = ModeLocalities {
            conversation: conv_l,
            pause_review: pause_l,
            review: rev_l,
        };
        for mode in ModelMode::ALL {
            if resolved_localities.for_mode(mode) == ModelLocality::Cloud
                && let Some(model) = resolved_models.for_mode(mode)
            {
                self.router.remember_cloud_model_name(model);
            }
        }
        if let Some(ref trial) = settings.active_ab_trial {
            self.router.remember_trial_cloud_models(trial);
        }
        self.router.set_mode_localities(resolved_localities);
        {
            let mut guard = self
                .model_settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = resolved_models;
        }
        let resolved_prompts = self
            .prompts
            .resolve_persisted_settings(&self.default_prompts, settings);
        {
            let mut guard = self
                .prompt_settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = resolved_prompts;
        }
        {
            let mut guard = self
                .ab_trial
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = settings.active_ab_trial.clone();
        }
    }

    /// Initializes the in-memory Pause flag from persisted `AgentStore` settings on startup.
    pub fn initialize_pause(&self, paused: bool) {
        let mut guard = self
            .pause_state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.paused = paused;
    }

    pub fn model_settings(&self) -> ModelSettings {
        self.model_settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn default_models(&self) -> &ModelSettings {
        &self.default_models
    }

    pub fn prompt_settings(&self) -> PromptSettings {
        self.prompt_settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn default_prompts(&self) -> &PromptSettings {
        &self.default_prompts
    }

    /// Lists available prompt templates and active per-mode prompt selections.
    pub fn prompts_snapshot(&self) -> PairWriterPromptsSnapshot {
        let active = self.prompt_settings();
        self.prompts.build_snapshot(&active)
    }

    /// Builds a prompt snapshot for a candidate [`PromptSettings`] before applying it.
    pub fn prompts_snapshot_for(&self, active: &PromptSettings) -> PairWriterPromptsSnapshot {
        self.prompts.build_snapshot(active)
    }

    /// Validates a partial prompt update against the registered prompt catalog.
    pub fn validate_prompt_update(
        &self,
        update: &PromptSettingsUpdate,
    ) -> Result<PromptSettingsUpdate, PromptUpdateError> {
        self.prompts.validate_update(update)
    }

    /// Applies a validated prompt update in memory and broadcasts `promptsChanged`.
    pub fn apply_prompt_update(&self, update: &PromptSettingsUpdate) -> PromptSettings {
        let updated = {
            let mut guard = self
                .prompt_settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (mode, name) in update.iter() {
                guard.set_mode(mode, name.to_owned());
            }
            guard.clone()
        };
        let _ = self.events_tx.send(WorkspaceAgentEvent::PromptsChanged {
            conversation: updated.conversation.clone(),
            pause_review: updated.pause_review.clone(),
            review: updated.review.clone(),
        });
        updated
    }

    pub fn ab_trial_config(&self) -> Option<AbTrialConfig> {
        self.ab_trial
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Updates the in-memory A/B trial configuration and broadcasts `abTrialChanged`.
    pub fn set_ab_trial_config(&self, trial: Option<AbTrialConfig>) {
        if let Some(ref cfg) = trial {
            self.router.remember_trial_cloud_models(cfg);
        }
        let active = trial.as_ref().is_some_and(|t| t.active);
        {
            let mut guard = self
                .ab_trial
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = trial;
        }
        let _ = self
            .events_tx
            .send(WorkspaceAgentEvent::AbTrialChanged { active });
    }

    /// Validates and constructs a new A/B trial configuration against the
    /// active baseline for `request.mode`, pulled/proxy models, prompt catalog,
    /// cloud consent, and host memory.
    pub async fn validate_ab_trial_config(
        &self,
        request: &AbTrialConfigureRequest,
    ) -> Result<AbTrialConfig, AbTrialConfigureError> {
        let active_models = self.model_settings();
        let active_prompts = self.prompt_settings();
        let (baseline_mode, baseline_model, baseline_prompt) = match request.mode {
            AbTrialMode::Conversation => (
                ModelMode::Conversation,
                active_models.conversation.as_deref(),
                active_prompts.conversation.as_str(),
            ),
            AbTrialMode::PauseReview => (
                ModelMode::PauseReview,
                active_models.pause_review.as_deref(),
                active_prompts.pause_review.as_str(),
            ),
            AbTrialMode::Review => (
                ModelMode::Review,
                active_models.review.as_deref(),
                active_prompts.review.as_str(),
            ),
        };

        let baseline_locality = self.router.mode_locality(baseline_mode, baseline_model);
        let baseline_is_cloud = baseline_locality == ModelLocality::Cloud;
        let challenger_is_cloud = request
            .challenger_model
            .as_deref()
            .is_some_and(|m| self.router.is_cloud_model_name(m));
        if (baseline_is_cloud || challenger_is_cloud) && !self.router.has_active_consent() {
            return Err(AbTrialConfigureError::ConsentRequired {
                detail: CONSENT_REQUIRED_DETAIL.to_owned(),
            });
        }

        let (local_models, cloud_models) = if self.router.has_active_consent() {
            self.router.list_all_installed_models().await
        } else {
            (self.provider.list_installed_models().await.ok(), None)
        };
        let mut installed = Vec::new();
        let mut any_reachable = false;
        if let Some(local) = local_models {
            any_reachable = true;
            installed.extend(local);
        }
        if let Some(cloud) = cloud_models {
            any_reachable = true;
            installed.extend(cloud);
        }
        if !any_reachable {
            let err_detail = match self.provider.list_installed_models().await {
                Err(err) => err.detail,
                Ok(_) => "No model runtime is currently reachable.".to_owned(),
            };
            return Err(AbTrialConfigureError::Unavailable { detail: err_detail });
        }

        let machine_memory_gb = self.memory_monitor.total_memory_gb().await;
        validate_and_build_ab_trial(
            request,
            baseline_model,
            baseline_locality,
            baseline_prompt,
            self.provider.provider_name(),
            &installed,
            &self.prompts,
            machine_memory_gb,
        )
    }

    /// Returns the current A/B trial configuration enriched with cost and
    /// battery estimates plus host memory sizing.
    pub async fn ab_trial_snapshot(&self) -> PairWriterAbTrialSnapshot {
        let machine_memory_gb = self.memory_monitor.total_memory_gb().await;
        let available_gb = machine_memory_gb.map(available_model_memory_gb);
        let (local_models, cloud_models) = self.router.list_all_installed_models().await;
        let mut installed = local_models.unwrap_or_default();
        if let Some(cloud) = cloud_models {
            installed.extend(cloud);
        }
        let power = self.power_status().await;
        let trial = self
            .ab_trial_config()
            .map(|cfg| build_trial_view(cfg, &installed, machine_memory_gb, power));
        PairWriterAbTrialSnapshot {
            trial,
            machine_memory_gb,
            available_model_memory_gb: available_gb,
        }
    }

    /// Current persisted cloud consent snapshot and disclosure metadata (ADR 0017).
    pub fn cloud_consent_snapshot(&self) -> CloudConsentSnapshot {
        CloudConsentSnapshot::from_consent(&self.router.consent())
    }

    /// Grants or withdraws workspace cloud model consent (ADR 0017).
    /// Withdrawing consent persists `granted = false` + `revoked_at`, cancels
    /// any active cloud streams and background jobs, stops cloud A/B trials,
    /// reverts cloud-selected modes to local defaults, and broadcasts events.
    pub async fn update_cloud_consent(
        &self,
        update: CloudConsentUpdate,
    ) -> Result<CloudConsentSnapshot, CloudConsentUpdateError> {
        let now = utc_rfc3339_now();
        if update.granted {
            if update.disclosure_version != Some(CURRENT_CLOUD_DISCLOSURE_VERSION) {
                return Err(CloudConsentUpdateError::InvalidDisclosureVersion {
                    required: CURRENT_CLOUD_DISCLOSURE_VERSION,
                });
            }
            let consent = {
                let _guard = self.settings_lock.lock().await;
                let mut persisted = self
                    .agent_store
                    .get_settings()
                    .await
                    .map_err(|_| CloudConsentUpdateError::Internal)?;
                persisted.cloud_consent = CloudConsent {
                    granted: true,
                    disclosure_version: CURRENT_CLOUD_DISCLOSURE_VERSION,
                    granted_at: Some(now),
                    revoked_at: None,
                };
                let updated_consent = persisted.cloud_consent.clone();
                self.agent_store
                    .replace_settings(persisted)
                    .await
                    .map_err(|_| CloudConsentUpdateError::Internal)?;
                self.router.set_consent(updated_consent.clone());
                updated_consent
            };
            let snapshot = CloudConsentSnapshot::from_consent(&consent);
            let _ = self
                .events_tx
                .send(WorkspaceAgentEvent::CloudConsentChanged {
                    granted: snapshot.granted,
                    active: snapshot.active,
                    disclosure_version: snapshot.disclosure_version,
                });
            return Ok(snapshot);
        }

        // Withdrawal (granted == false):
        let (consent, reverted_models, stopped_trial, active_cloud_thread) = {
            let _guard = self.settings_lock.lock().await;
            let mut persisted = self
                .agent_store
                .get_settings()
                .await
                .map_err(|_| CloudConsentUpdateError::Internal)?;

            persisted.cloud_consent.granted = false;
            persisted.cloud_consent.revoked_at = Some(now.clone());

            // Revert every cloud-selected mode back to its local Ollama default.
            let mut current_models = self.model_settings();
            let mut localities = *self
                .router
                .mode_localities
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut reverted_modes: Vec<ModelMode> = Vec::new();
            for mode in ModelMode::ALL {
                let active_model = current_models.for_mode(mode).map(str::to_owned);
                let is_cloud = self.router.mode_locality(mode, active_model.as_deref())
                    == ModelLocality::Cloud;
                if is_cloud {
                    reverted_modes.push(mode);
                    let default_local = self.default_models.for_mode(mode).map(str::to_owned);
                    current_models.set_mode(mode, default_local);
                    localities.set_mode(mode, ModelLocality::Local);
                    match mode {
                        ModelMode::Conversation => {
                            persisted.conversation_model = None;
                            persisted.conversation_locality = None;
                        }
                        ModelMode::PauseReview => {
                            persisted.pause_review_model = None;
                            persisted.pause_review_locality = None;
                        }
                        ModelMode::Review => {
                            persisted.review_model = None;
                            persisted.review_locality = None;
                        }
                    }
                }
            }

            // Stop any active A/B trial involving a cloud variant or whose mode reverted.
            let mut stopped_trial = false;
            if let Some(ref mut trial) = persisted.active_ab_trial
                && trial.active
            {
                let trial_mode = match trial.mode {
                    AbTrialMode::Conversation => ModelMode::Conversation,
                    AbTrialMode::PauseReview => ModelMode::PauseReview,
                    AbTrialMode::Review => ModelMode::Review,
                };
                let trial_involves_cloud = self
                    .router
                    .is_cloud_variant(&trial.baseline.model, trial.baseline_locality)
                    || self
                        .router
                        .is_cloud_variant(&trial.challenger.model, trial.challenger_locality)
                    || reverted_modes.contains(&trial_mode);
                if trial_involves_cloud {
                    trial.active = false;
                    trial.ended_reason = Some(AbTrialEndedReason::Stopped);
                    trial.ended_at = Some(now);
                    stopped_trial = true;
                }
            }
            let updated_trial = persisted.active_ab_trial.clone();
            let updated_consent = persisted.cloud_consent.clone();

            self.agent_store
                .replace_settings(persisted)
                .await
                .map_err(|_| CloudConsentUpdateError::Internal)?;

            self.router.set_consent(updated_consent.clone());
            self.router.set_mode_localities(localities);
            {
                let mut guard = self
                    .model_settings
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = current_models.clone();
            }
            if stopped_trial {
                self.set_ab_trial_config(updated_trial);
            }

            // Immediately cancel active cloud review and chapter jobs, and capture
            // any active cloud chat turn so we can stop and await its cancellation.
            let review_was_cloud = reverted_modes.contains(&ModelMode::Review);
            self.cancel_active_cloud_review();
            self.cancel_cloud_chapter_jobs(review_was_cloud);

            // Discard pending blind comparisons involving cloud models.
            {
                let mut pending = self
                    .pending_comparisons
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                pending.retain(|_, rec| {
                    rec.what_it_read_a.locality != ModelLocality::Cloud
                        && rec.what_it_read_b.locality != ModelLocality::Cloud
                        && !self.router.is_cloud_model_name(&rec.baseline.model)
                        && !self.router.is_cloud_model_name(&rec.challenger.model)
                });
            }
            {
                let mut pending = self
                    .pending_review_comparisons
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                pending.retain(|_, rec| {
                    let any_cloud_finding = rec
                        .findings_a
                        .iter()
                        .chain(rec.findings_b.iter())
                        .any(|f| f.finding.what_it_read.locality == ModelLocality::Cloud);
                    !any_cloud_finding
                        && !self.router.is_cloud_model_name(&rec.baseline.model)
                        && !self.router.is_cloud_model_name(&rec.challenger.model)
                });
            }

            let active_cloud_thread = {
                let slot = self
                    .active_turn
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.as_ref()
                    .filter(|active| active.uses_cloud)
                    .map(|active| active.thread_id.clone())
            };

            (
                updated_consent,
                current_models,
                stopped_trial,
                active_cloud_thread,
            )
        };

        if let Some(thread_id) = active_cloud_thread {
            self.stop_thread_stream(&thread_id).await;
        }

        let snapshot = CloudConsentSnapshot::from_consent(&consent);
        let _ = self
            .events_tx
            .send(WorkspaceAgentEvent::CloudConsentChanged {
                granted: snapshot.granted,
                active: snapshot.active,
                disclosure_version: snapshot.disclosure_version,
            });
        let _ = self.events_tx.send(WorkspaceAgentEvent::ModelsChanged {
            conversation: reverted_models.conversation,
            pause_review: reverted_models.pause_review,
            review: reverted_models.review,
        });
        let _ = stopped_trial;
        Ok(snapshot)
    }

    fn cancel_active_cloud_review(&self) {
        let cancel_tx = {
            let guard = self
                .active_review
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .as_ref()
                .filter(|active| active.uses_cloud)
                .map(|active| active.cancel_tx.clone())
        };
        if let Some(tx) = cancel_tx {
            let _ = tx.send(ReviewCancelReason::ConsentWithdrawn);
        }
    }

    fn cancel_cloud_chapter_jobs(&self, clear_queue: bool) {
        let mut q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref active) = q.active
            && active.uses_cloud
        {
            let _ = active.cancel_tx.send(ChapterCancelReason::ConsentWithdrawn);
            if let Some(ref handle) = active.handle {
                handle.abort();
            }
        }
        // Only clear queued chapter jobs when Review mode itself was cloud;
        // local queued jobs stay intact when consent is toggled off.
        if clear_queue && !q.queue.is_empty() {
            q.queue.clear();
        }
    }

    /// Fails closed with `ConsentRequired` if the active pause-review model
    /// targets the cloud without active consent (ADR 0017).
    pub fn check_review_consent(&self) -> Result<(), ReplyError> {
        let active_model = self.model_settings().pause_review;
        let is_cloud = self
            .router
            .mode_locality(ModelMode::PauseReview, active_model.as_deref())
            == ModelLocality::Cloud;
        if is_cloud && !self.router.has_active_consent() {
            return Err(ReplyError {
                kind: ReplyErrorKind::ConsentRequired,
                detail: CONSENT_REQUIRED_DETAIL.to_owned(),
            });
        }
        Ok(())
    }

    /// Fails closed with `ConsentRequired` if the active chapter-review model
    /// targets the cloud without active consent (ADR 0017).
    pub fn check_settlement_consent(&self) -> Result<(), ReplyError> {
        let active_model = self.model_settings().review;
        let is_cloud = self
            .router
            .mode_locality(ModelMode::Review, active_model.as_deref())
            == ModelLocality::Cloud;
        if is_cloud && !self.router.has_active_consent() {
            return Err(ReplyError {
                kind: ReplyErrorKind::ConsentRequired,
                detail: CONSENT_REQUIRED_DETAIL.to_owned(),
            });
        }
        Ok(())
    }

    /// Returns the blind candidate pair awaiting a choice on `thread_id`, if any.
    pub fn pending_comparison(&self, thread_id: &ThreadId) -> Option<PendingAbComparison> {
        self.pending_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(thread_id)
            .map(PendingAbComparisonRecord::blind_view)
    }

    /// Atomically takes a pending blind comparison matching `(thread_id, turn_id)`
    /// so duplicate choice submissions cannot double-record statistics.
    pub fn take_pending_comparison(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Option<PendingAbComparisonRecord> {
        let mut map = self
            .pending_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = map
            .get(thread_id)
            .is_some_and(|record| &record.turn_id == turn_id);
        if matches { map.remove(thread_id) } else { None }
    }

    /// Restores a pending comparison if finalizing the turn in storage failed transiently.
    pub fn restore_pending_comparison(&self, record: PendingAbComparisonRecord) {
        let mut map = self
            .pending_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(record.thread_id.clone(), record);
    }

    /// Removes and returns any pending comparison for `thread_id` (used by `Stop`
    /// and thread deletion).
    pub fn cancel_pending_comparison(
        &self,
        thread_id: &ThreadId,
    ) -> Option<PendingAbComparisonRecord> {
        self.pending_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(thread_id)
    }

    /// Broadcasts a `threadActivity` workspace event (used after resolving a blind choice).
    pub fn notify_thread_activity(
        &self,
        thread_id: ThreadId,
        document_id: ItemId,
        unread: bool,
        status: TurnStatus,
    ) {
        let _ = self.events_tx.send(WorkspaceAgentEvent::ThreadActivity {
            thread_id,
            document_id,
            unread,
            status,
        });
    }

    /// Returns the blind background-review finding pair awaiting writer choice
    /// on `document_id`, if any.
    pub fn pending_review_comparison(
        &self,
        document_id: &ItemId,
    ) -> Option<PendingReviewAbComparison> {
        self.pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(document_id)
            .map(PendingReviewAbComparisonRecord::blind_view)
    }

    /// Atomically takes a pending blind review comparison matching
    /// `(document_id, comparison_id)` so duplicate choices cannot double-record.
    pub fn take_pending_review_comparison(
        &self,
        document_id: &ItemId,
        comparison_id: &str,
    ) -> Option<PendingReviewAbComparisonRecord> {
        let mut map = self
            .pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = map
            .get(document_id)
            .is_some_and(|record| record.comparison_id == comparison_id);
        if matches {
            map.remove(document_id)
        } else {
            None
        }
    }

    /// Restores a pending review comparison if persisting the winning finding
    /// set failed transiently.
    pub fn restore_pending_review_comparison(&self, record: PendingReviewAbComparisonRecord) {
        let mut map = self
            .pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(record.document_id.clone(), record);
    }

    /// Removes any pending review comparison for `document_id`.
    pub fn cancel_pending_review_comparison(
        &self,
        document_id: &ItemId,
    ) -> Option<PendingReviewAbComparisonRecord> {
        self.pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(document_id)
    }

    /// Removes any pending review comparison for `document_id` whose passage
    /// snapshot no longer matches `current_hashes`.
    fn invalidate_stale_pending_review_comparison(
        &self,
        document_id: &ItemId,
        current_hashes: &[String],
    ) {
        let mut map = self
            .pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = map
            .get(document_id)
            .is_some_and(|record| record.document_passage_hashes != current_hashes);
        if stale {
            map.remove(document_id);
        }
    }

    /// Broadcasts a `findingsUpdated` workspace event (used after activating a
    /// chosen review A/B finding set).
    pub fn notify_findings_updated(&self, document_id: ItemId, count: usize) {
        let _ = self
            .events_tx
            .send(WorkspaceAgentEvent::FindingsUpdated { document_id, count });
    }

    pub fn prompts(&self) -> &PromptRegistry {
        &self.prompts
    }

    pub fn provider(&self) -> &Arc<dyn ModelProvider> {
        &self.provider
    }

    pub fn pause_state(&self) -> PauseState {
        *self
            .pause_state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Updates global Pause and session `resumeAnyway` override, immediately
    /// cancelling any in-flight background review if Pause is engaged.
    pub fn set_pause_state(&self, paused: bool, resume_anyway: bool) -> PauseState {
        let updated = PauseState {
            paused,
            resume_anyway,
        };
        {
            let mut guard = self
                .pause_state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = updated;
        }
        if paused {
            self.cancel_active_review(ReviewCancelReason::Paused);
            self.cancel_all_chapter_jobs(ChapterCancelReason::Paused, true);
        } else {
            self.chapter_notify.notify_one();
        }
        let _ = self.events_tx.send(WorkspaceAgentEvent::PauseChanged {
            paused,
            resume_anyway,
        });
        updated
    }

    /// Subscribes to asynchronous workspace events (`GET /api/v1/pair-writer/events`).
    pub fn subscribe_events(&self) -> broadcast::Receiver<WorkspaceAgentEvent> {
        self.events_tx.subscribe()
    }

    /// Signals long-lived workspace event streams and active reviews to close
    /// cleanly during service shutdown.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.cancel_active_review(ReviewCancelReason::Paused);
        self.cancel_all_chapter_jobs(ChapterCancelReason::Paused, true);
        self.chapter_notify.notify_waiters();
    }

    /// Returns a pollable stream of asynchronous workspace events that cleans
    /// up automatically when dropped or when the service shuts down.
    pub fn event_stream(&self) -> WorkspaceEventStream {
        let mut bcast = self.events_tx.subscribe();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            if *shutdown_rx.borrow() {
                return;
            }
            loop {
                tokio::select! {
                    biased;
                    () = tx.closed() => break,
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    res = bcast.recv() => match res {
                        Ok(event) => {
                            if tx.send(event).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        });
        WorkspaceEventStream::from_receiver(rx)
    }

    /// Evaluates current OS power state against global Pause, session
    /// `resumeAnyway`, and battery duty cycle.
    pub async fn power_status(&self) -> PowerPolicyStatus {
        let pause = self.pause_state();
        let raw = self.power_monitor.read().await;
        let duty_limited = {
            let mut rate = self
                .rate_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rate.is_battery_duty_limited(Instant::now())
        };
        let mut status = raw.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited);
        if let Some(override_ms) = self.power_monitor.pause_window_override_ms() {
            status.pause_window_ms = override_ms;
        }
        status
    }

    pub async fn status(&self) -> PairWriterStatus {
        let active_models = self.model_settings();
        let mut status = self.router.status_for(&active_models).await;
        let pause = self.pause_state();
        let power = self.power_status().await;
        status.paused = pause.paused;
        status.resume_anyway = pause.resume_anyway;
        status.power = power;
        status
    }

    pub async fn list_models(&self) -> Result<Vec<String>, ReplyError> {
        let (local, cloud) = self.router.list_all_installed_models().await;
        if local.is_none() && cloud.is_none() {
            return self.provider.list_models().await;
        }
        let mut names = Vec::new();
        for model in local
            .into_iter()
            .flatten()
            .chain(cloud.into_iter().flatten())
        {
            names.push(model.name);
        }
        Ok(names)
    }

    /// Returns pulled local models and proxy-exposed cloud aliases enriched
    /// with ADR 0010 / ADR 0017 metadata, active per-mode model choices,
    /// independent Ollama and proxy readiness, cloud consent state, and host
    /// memory warnings (for local models only).
    pub async fn models_snapshot(&self) -> PairWriterModelsSnapshot {
        let active = self.model_settings();
        let (status, (local_installed, cloud_installed), machine_memory_gb) = tokio::join!(
            self.router.status_for(&active),
            self.router.list_all_installed_models(),
            self.memory_monitor.total_memory_gb(),
        );
        let installed = match (local_installed, cloud_installed) {
            (None, None) => None,
            (local, cloud) => {
                let mut combined = local.unwrap_or_default();
                if let Some(cloud_items) = cloud {
                    combined.extend(cloud_items);
                }
                Some(combined)
            }
        };
        let (runtime_issue, runtime_detail) = if installed.is_some() {
            (None, None)
        } else {
            (status.issue, status.detail)
        };
        build_models_snapshot(
            status.provider,
            &active,
            &self.default_models,
            status.modes.conversation,
            status.modes.pause_review,
            status.modes.review,
            runtime_issue,
            runtime_detail,
            status.runtimes,
            status.cloud_consent,
            installed,
            machine_memory_gb,
        )
    }

    /// Validates a runtime model update against the local provider's pulled
    /// models and (when cloud consent is active) the cloud proxy's aliases,
    /// returning normalized model names, resolved per-mode localities, and the
    /// fresh installed list.
    pub async fn validate_model_update(
        &self,
        update: &ModelSettingsUpdate,
    ) -> Result<(ModelSettingsUpdate, Vec<InstalledModel>), ModelUpdateError> {
        let (normalized, _localities, installed) =
            self.validate_model_update_with_localities(update).await?;
        Ok((normalized, installed))
    }

    async fn validate_model_update_with_localities(
        &self,
        update: &ModelSettingsUpdate,
    ) -> Result<
        (
            ModelSettingsUpdate,
            HashMap<ModelMode, ModelLocality>,
            Vec<InstalledModel>,
        ),
        ModelUpdateError,
    > {
        if update.is_empty() {
            return Err(ModelUpdateError::EmptyUpdate);
        }

        let mut normalized = ModelSettingsUpdate::default();
        for (mode, raw) in update.iter() {
            let Some(clean) = normalize_requested_model(raw) else {
                return Err(ModelUpdateError::InvalidModelName { mode });
            };
            match mode {
                ModelMode::Conversation => normalized.conversation = Some(clean),
                ModelMode::PauseReview => normalized.pause_review = Some(clean),
                ModelMode::Review => normalized.review = Some(clean),
            }
        }

        // Fail closed BEFORE any outbound proxy call if a requested model is
        // already known to be cloud and consent is not active.
        let consent_active = self.router.has_active_consent();
        for (_mode, requested) in normalized.iter() {
            if self.router.is_cloud_model_name(requested) && !consent_active {
                return Err(ModelUpdateError::ConsentRequired {
                    detail: CONSENT_REQUIRED_DETAIL.to_owned(),
                });
            }
        }

        let local_res = self.provider.list_installed_models().await;
        // Only contact the cloud proxy when consent is active; zero outbound
        // proxy traffic when consent is absent, stale, or withdrawn (ADR 0017).
        let cloud_res = if consent_active {
            match &self.router.cloud {
                Some(cloud) => Some(cloud.list_installed_models().await),
                None => None,
            }
        } else {
            None
        };
        if let Some(Ok(ref cloud_models)) = cloud_res {
            self.router.remember_cloud_models(cloud_models);
        }

        let local_models = local_res.as_ref().ok().cloned();
        let cloud_models = cloud_res.as_ref().and_then(|r| r.as_ref().ok()).cloned();

        let provider_label = self
            .provider
            .provider_name()
            .unwrap_or("the configured provider")
            .to_owned();

        let mut resolved_localities = HashMap::new();
        for (mode, requested) in normalized.iter() {
            let in_local = local_models
                .as_ref()
                .is_some_and(|list| list.iter().any(|e| model_matches(&e.name, requested)));
            let in_cloud = cloud_models
                .as_ref()
                .is_some_and(|list| list.iter().any(|e| e.name == requested));

            if in_cloud {
                resolved_localities.insert(mode, ModelLocality::Cloud);
            } else if in_local {
                resolved_localities.insert(mode, ModelLocality::Local);
            } else if self.router.is_cloud_model_name(requested) {
                if !consent_active {
                    return Err(ModelUpdateError::ConsentRequired {
                        detail: CONSENT_REQUIRED_DETAIL.to_owned(),
                    });
                }
                match &cloud_res {
                    Some(Err(err)) => {
                        return Err(ModelUpdateError::Unavailable {
                            detail: err.detail.clone(),
                        });
                    }
                    None => {
                        return Err(ModelUpdateError::Unavailable {
                            detail: "Local cloud proxy is not configured. Set WRITER_PROXY_URL and WRITER_PROXY_API_KEY and run proxy/start."
                                .to_owned(),
                        });
                    }
                    Some(Ok(_)) => {
                        return Err(ModelUpdateError::ModelNotPulled {
                            mode,
                            provider: "proxy".to_owned(),
                        });
                    }
                }
            } else if local_models.is_none() {
                let detail = match &local_res {
                    Err(err) => err.detail.clone(),
                    Ok(_) => "The model runtime is unavailable.".to_owned(),
                };
                return Err(ModelUpdateError::Unavailable { detail });
            } else {
                return Err(ModelUpdateError::ModelNotPulled {
                    mode,
                    provider: provider_label,
                });
            }
        }

        let mut combined = local_models.unwrap_or_default();
        if let Some(cloud) = cloud_models {
            combined.extend(cloud);
        }
        Ok((normalized, resolved_localities, combined))
    }

    /// Applies a previously validated model update to `Arc<RwLock<ModelSettings>>`,
    /// updates mode localities, clears cached `/api/show` thinking metadata for
    /// affected modes, and emits a `modelsChanged` workspace event (ADR 0013).
    pub fn apply_model_update(&self, update: &ModelSettingsUpdate) -> ModelSettings {
        let mut localities = HashMap::new();
        for (mode, name) in update.iter() {
            let loc = if self.router.is_cloud_model_name(name) {
                ModelLocality::Cloud
            } else {
                ModelLocality::Local
            };
            localities.insert(mode, loc);
        }
        self.apply_model_update_with_localities(update, &localities)
    }

    fn apply_model_update_with_localities(
        &self,
        update: &ModelSettingsUpdate,
        localities: &HashMap<ModelMode, ModelLocality>,
    ) -> ModelSettings {
        let mut to_clear: Vec<String> = Vec::new();
        let updated = {
            let mut guard = self
                .model_settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut loc_guard = self
                .router
                .mode_localities
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (mode, next_model) in update.iter() {
                if let Some(prev) = guard.for_mode(mode)
                    && !to_clear.iter().any(|m| m == prev)
                {
                    to_clear.push(prev.to_owned());
                }
                if !to_clear.iter().any(|m| m == next_model) {
                    to_clear.push(next_model.to_owned());
                }
                guard.set_mode(mode, Some(next_model.to_owned()));
                let loc = localities
                    .get(&mode)
                    .copied()
                    .unwrap_or(ModelLocality::Local);
                loc_guard.set_mode(mode, loc);
            }
            guard.clone()
        };

        let clear_refs: Vec<&str> = to_clear.iter().map(String::as_str).collect();
        self.provider.clear_model_metadata_cache(&clear_refs);

        let _ = self.events_tx.send(WorkspaceAgentEvent::ModelsChanged {
            conversation: updated.conversation.clone(),
            pause_review: updated.pause_review.clone(),
            review: updated.review.clone(),
        });

        updated
    }

    /// Notifies the coordinator that `document_id`'s content changed (ADR 0012):
    /// if a background review is active on `document_id` and any block under
    /// review was modified (including appending or prepending to it), cancels
    /// that review immediately; edits outside the blocks under review leave the
    /// review running.
    pub fn notify_document_updated(&self, document_id: &ItemId, new_content: &str) {
        let matches_active = {
            let guard = self
                .active_review
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .as_ref()
                .is_some_and(|active| &active.document_id == document_id)
        };
        if !matches_active {
            return;
        }

        let mut new_counts: HashMap<String, usize> = HashMap::new();
        for block in split_document_blocks(new_content) {
            *new_counts.entry(block.content_hash).or_insert(0) += 1;
        }

        let cancel_tx = {
            let guard = self
                .active_review
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(active) = guard.as_ref() else {
                return;
            };
            if &active.document_id != document_id {
                return;
            }
            let all_untouched = active
                .required_block_hashes
                .iter()
                .all(|(hash, &min_count)| new_counts.get(hash).copied().unwrap_or(0) >= min_count);
            if all_untouched {
                return;
            }
            active.cancel_tx.clone()
        };
        let _ = cancel_tx.send(ReviewCancelReason::EditedInside);
    }

    /// Cancels any active background review for `document_ids` before permanent
    /// deletion so in-flight reviews cannot resurrect findings or snapshots after
    /// `on_documents_deleted` runs (ADR 0014).
    pub async fn cancel_reviews_for_documents(&self, document_ids: &[ItemId]) {
        if document_ids.is_empty() {
            return;
        }
        {
            let mut seq = self
                .doc_deletion_seq
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for doc_id in document_ids {
                let entry = seq.entry(doc_id.clone()).or_insert(0);
                *entry = entry.wrapping_add(1);
            }
        }
        {
            let mut map = self
                .pending_review_comparisons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for doc_id in document_ids {
                map.remove(doc_id);
            }
        }
        self.cancel_chapter_jobs_for_documents(document_ids, ChapterCancelReason::Deleted);
        let done = {
            let guard = self
                .active_review
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(active) if document_ids.contains(&active.document_id) => {
                    Arc::clone(&active.done)
                }
                _ => return,
            }
        };
        let notified = done.notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let guard = self
                .active_review
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(active) if document_ids.contains(&active.document_id) => {
                    let _ = active.cancel_tx.send(ReviewCancelReason::Deleted);
                }
                _ => return,
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), notified).await;
    }

    fn cancel_active_review(&self, reason: ReviewCancelReason) {
        let cancel_tx = {
            let guard = self
                .active_review
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_ref().map(|active| active.cancel_tx.clone())
        };
        if let Some(tx) = cancel_tx {
            let _ = tx.send(reason);
        }
    }

    fn cancel_active_local_review(&self, reason: ReviewCancelReason) {
        preempt_local_review(&self.active_review, reason);
    }

    /// Starts a persisted conversation turn in `request.thread_id` (ADR 0014).
    ///
    /// Preparation and streaming run inside a spawned task owning the
    /// [`ActiveTurnGuard`], returning the SSE receiver over a oneshot so a
    /// dropped HTTP request mid-preparation can never leak the workspace-wide
    /// active-turn slot or leave an orphaned `streaming` turn behind.
    pub async fn start_thread_turn(
        &self,
        request: StartThreadTurnRequest,
    ) -> Result<ThreadTurnStream, CoordinatorError> {
        let active_conv_model = self.model_settings().conversation;
        let conv_locality = self
            .router
            .mode_locality(ModelMode::Conversation, active_conv_model.as_deref());
        // Fail closed before claiming slots or preempting reviews when a cloud
        // turn lacks active consent (ADR 0017).
        if conv_locality == ModelLocality::Cloud {
            self.router
                .resolve_for_call(Some(ModelMode::Conversation), active_conv_model.as_deref())
                .map_err(CoordinatorError::Reply)?;
        }

        let (cancel_tx, cancel_rx) = watch::channel(CancelMode::Running);
        let done = Arc::new(Notify::new());

        // Enforce one active streaming turn across the workspace at a time.
        // Preempt ONLY local background reviews/chapter jobs when this turn
        // needs the local GPU (cloud work bypasses local GPU contention).
        {
            let mut slot = self
                .active_turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.is_some() {
                return Err(CoordinatorError::StreamActive);
            }
            *slot = Some(ActiveTurn {
                thread_id: request.thread_id.clone(),
                uses_local: conv_locality == ModelLocality::Local,
                uses_cloud: conv_locality == ModelLocality::Cloud,
                cancel_tx,
                done: Arc::clone(&done),
            });
        }
        if conv_locality == ModelLocality::Local {
            self.cancel_active_local_review(ReviewCancelReason::PreemptedByChat);
            self.cancel_active_local_chapter_job(ChapterCancelReason::PreemptedByChat);
        }

        let active_guard = ActiveTurnGuard {
            slot: Arc::clone(&self.active_turn),
            done,
            chapter_notify: Arc::clone(&self.chapter_notify),
            permit: None,
            released: false,
        };
        let (ready_tx, ready_rx) = oneshot::channel();
        let router = self.router.clone();
        let prompts = Arc::clone(&self.prompts);
        let model_settings = Arc::clone(&self.model_settings);
        let prompt_settings = Arc::clone(&self.prompt_settings);
        let ab_trial = Arc::clone(&self.ab_trial);
        let pending_comparisons = Arc::clone(&self.pending_comparisons);
        let settings_lock = Arc::clone(&self.settings_lock);
        let gpu_permit = Arc::clone(&self.gpu_permit);
        let active_turn = Arc::clone(&self.active_turn);
        let active_review = Arc::clone(&self.active_review);
        let chapter_queue = Arc::clone(&self.chapter_queue);
        let events_tx = self.events_tx.clone();
        let agent_store = Arc::clone(&self.agent_store);

        tokio::spawn(async move {
            run_thread_turn_task(
                router,
                prompts,
                model_settings,
                prompt_settings,
                ab_trial,
                pending_comparisons,
                settings_lock,
                gpu_permit,
                active_turn,
                active_review,
                chapter_queue,
                events_tx,
                agent_store,
                request,
                cancel_rx,
                ready_tx,
                active_guard,
            )
            .await;
        });

        ready_rx.await.unwrap_or(Err(CoordinatorError::Internal))
    }

    /// Starts an SSE pause-triggered background review on `request.document_id`
    /// (ADR 0013 and ADR 0014). Dropping the returned [`DocumentReviewStream`]
    /// immediately cancels any in-flight provider request.
    pub fn start_document_review(
        &self,
        request: StartDocumentReviewRequest,
    ) -> DocumentReviewStream {
        let (tx, rx) = mpsc::channel(32);
        let review_id = self.next_review_id.fetch_add(1, Ordering::Relaxed);
        let start_deletion_seq = self
            .doc_deletion_seq
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&request.document_id)
            .copied()
            .unwrap_or(0);
        let router = self.router.clone();
        let prompts = Arc::clone(&self.prompts);
        let default_pause_model = self.default_models.pause_review.clone();
        let model_settings = Arc::clone(&self.model_settings);
        let prompt_settings = Arc::clone(&self.prompt_settings);
        let ab_trial = Arc::clone(&self.ab_trial);
        let pending_review_comparisons = Arc::clone(&self.pending_review_comparisons);
        let settings_lock = Arc::clone(&self.settings_lock);
        let power_monitor = Arc::clone(&self.power_monitor);
        let gpu_permit = Arc::clone(&self.gpu_permit);
        let active_turn = Arc::clone(&self.active_turn);
        let active_review = Arc::clone(&self.active_review);
        let doc_deletion_seq = Arc::clone(&self.doc_deletion_seq);
        let pause_state = Arc::clone(&self.pause_state);
        let rate_state = Arc::clone(&self.rate_state);
        let events_tx = self.events_tx.clone();
        let agent_store = Arc::clone(&self.agent_store);

        tokio::spawn(async move {
            run_document_review_task(
                review_id,
                start_deletion_seq,
                router,
                prompts,
                default_pause_model,
                model_settings,
                prompt_settings,
                ab_trial,
                pending_review_comparisons,
                settings_lock,
                power_monitor,
                gpu_permit,
                active_turn,
                active_review,
                doc_deletion_seq,
                pause_state,
                rate_state,
                events_tx,
                agent_store,
                request,
                tx,
            )
            .await;
        });

        DocumentReviewStream::from_receiver(rx)
    }

    /// Explicit writer `Stop` (`DELETE /api/v1/threads/{threadId}/stream`):
    /// cancels the active turn in `thread_id`, persists partial text as
    /// `status: "stopped"`, and releases the GPU permit before returning.
    pub async fn stop_thread_stream(&self, thread_id: &ThreadId) {
        self.cancel_active_turn(thread_id, CancelMode::Stop).await;
    }

    /// Cancels an active turn in `thread_id` before permanently deleting the
    /// thread (`DELETE /api/v1/threads/{threadId}`), without writing back to
    /// the deleted thread.
    pub async fn cancel_for_delete(&self, thread_id: &ThreadId) {
        self.cancel_pending_comparison(thread_id);
        self.cancel_active_turn(thread_id, CancelMode::Delete).await;
    }

    async fn cancel_active_turn(&self, thread_id: &ThreadId, mode: CancelMode) {
        let done = {
            let slot = self
                .active_turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(active) = slot.as_ref() else {
                return;
            };
            if &active.thread_id != thread_id {
                return;
            }
            Arc::clone(&active.done)
        };
        let notified = done.notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let slot = self
                .active_turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match slot.as_ref() {
                Some(active) if &active.thread_id == thread_id => {
                    let _ = active.cancel_tx.send(mode);
                }
                _ => return,
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), notified).await;
    }

    /// Overrides the AC chapter-settled debounce delay (default 5 minutes) for tests.
    pub fn set_chapter_settle_delay(&self, delay: Duration) {
        let mut q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.settle_delay = delay;
    }

    /// Broadcasts an `artifactsUpdated` event on `GET /api/v1/pair-writer/events`.
    pub fn notify_artifacts_updated(&self, book_root_id: ItemId) {
        let _ = self
            .events_tx
            .send(WorkspaceAgentEvent::ArtifactsUpdated { book_root_id });
    }

    /// Cancels any queued or in-flight chapter-settled jobs for documents whose
    /// book root changed so stale extractions never write under an old book.
    pub fn notify_documents_moved(&self, document_ids: &[ItemId]) {
        if document_ids.is_empty() {
            return;
        }
        self.cancel_chapter_jobs_for_documents(document_ids, ChapterCancelReason::Moved);
    }

    /// Wakes the background chapter worker immediately (for example after power
    /// state transitions from battery to AC).
    pub fn wake_chapter_worker(&self) {
        self.ensure_chapter_worker_started();
        self.chapter_notify.notify_one();
    }

    /// Starts the bounded chapter-settled background worker task with startup
    /// recovery from stored chapter content hashes (ADR 0013 / ADR 0014).
    /// Idempotent across repeated calls.
    pub fn start_chapter_worker(&self) {
        self.spawn_chapter_worker(true);
    }

    fn ensure_chapter_worker_started(&self) {
        self.spawn_chapter_worker(false);
    }

    fn spawn_chapter_worker(&self, recover_on_start: bool) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let start_worker = {
            let mut q = self
                .chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if q.worker_started {
                false
            } else {
                q.worker_started = true;
                true
            }
        };
        if !start_worker {
            return;
        }

        let router = self.router.clone();
        let prompts = Arc::clone(&self.prompts);
        let default_review_model = self.default_models.review.clone();
        let model_settings = Arc::clone(&self.model_settings);
        let prompt_settings = Arc::clone(&self.prompt_settings);
        let ab_trial = Arc::clone(&self.ab_trial);
        let pending_review_comparisons = Arc::clone(&self.pending_review_comparisons);
        let settings_lock = Arc::clone(&self.settings_lock);
        let power_monitor = Arc::clone(&self.power_monitor);
        let gpu_permit = Arc::clone(&self.gpu_permit);
        let pause_state = Arc::clone(&self.pause_state);
        let rate_state = Arc::clone(&self.rate_state);
        let workspace_store_weak: Weak<dyn WorkspaceStore> = Arc::downgrade(&self.workspace_store);
        let agent_store_weak: Weak<dyn AgentStore> = Arc::downgrade(&self.agent_store);
        let chapter_queue = Arc::clone(&self.chapter_queue);
        let chapter_notify = Arc::clone(&self.chapter_notify);
        let events_tx = self.events_tx.clone();
        let shutdown_rx = self.shutdown_tx.subscribe();

        rt.spawn(async move {
            // Startup recovery: enqueue chapters whose current revision differs
            // from their persisted StoryNotes or Timeline slice hash.
            if recover_on_start
                && let (Some(ws), Some(ag)) =
                    (workspace_store_weak.upgrade(), agent_store_weak.upgrade())
            {
                recover_changed_chapters(&ws, &ag, &chapter_queue, &chapter_notify).await;
            }

            run_chapter_worker(
                router,
                prompts,
                default_review_model,
                model_settings,
                prompt_settings,
                ab_trial,
                pending_review_comparisons,
                settings_lock,
                power_monitor,
                gpu_permit,
                pause_state,
                rate_state,
                workspace_store_weak,
                agent_store_weak,
                chapter_queue,
                chapter_notify,
                events_tx,
                shutdown_rx,
            )
            .await;
        });
    }

    /// Notifies the coordinator that `document_id` was saved with `revision`
    /// and `content`: passively detects active findings whose cited passage
    /// changed and records durable zero-prose `acted` counts, invalidates stale
    /// pending review comparisons, cancels active pause reviews touching edited
    /// blocks, cancels in-flight chapter jobs, and schedules a 5-minute AC
    /// chapter-settled timer when the document passes quietness gates.
    pub async fn notify_document_saved(
        &self,
        document_id: ItemId,
        revision: String,
        content: &str,
    ) {
        self.ensure_chapter_worker_started();
        let saved_hashes: Vec<String> = split_document_blocks(content)
            .into_iter()
            .map(|b| b.content_hash)
            .collect();

        // Passively detect any active findings whose cited passage was edited
        // or removed in the saved content and record durable zero-prose `acted`
        // counts (idempotent per findingId so live editor reports never double-count).
        if let Ok(doc_findings) = self
            .agent_store
            .list_document_findings(document_id.clone())
            .await
            && !doc_findings.items.is_empty()
        {
            let current_hashes: HashSet<&str> = saved_hashes.iter().map(String::as_str).collect();
            let prompts_snap = self.prompts_snapshot().settings;
            let fallback = FindingFallbackPrompts {
                pause_review: Some((
                    prompts_snap.pause_review.prompt,
                    prompts_snap.pause_review.digest,
                )),
                review: Some((prompts_snap.review.prompt, prompts_snap.review.digest)),
            };
            for finding in doc_findings.items {
                let primary_missing = finding
                    .passages
                    .iter()
                    .find(|p| p.document_id == document_id)
                    .or_else(|| finding.passages.first())
                    .is_some_and(|p| !current_hashes.contains(p.content_hash.as_str()));
                if primary_missing {
                    let _ = self
                        .agent_store
                        .record_finding_acted(finding.id, fallback.clone())
                        .await;
                }
            }
        }

        self.invalidate_stale_pending_review_comparison(&document_id, &saved_hashes);
        self.notify_document_updated(&document_id, content);
        self.cancel_chapter_jobs_for_documents(
            std::slice::from_ref(&document_id),
            ChapterCancelReason::NewerEdit,
        );

        let shape = detect_document_shape(content);
        if shape.word_count < CHAPTER_MIN_WORDS || shape.is_technical_nonfiction {
            return;
        }

        let delay = {
            let mut q = self
                .chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(prev) = q.debounce_timers.remove(&document_id) {
                prev.abort();
            }
            q.settle_delay
        };

        let chapter_queue = Arc::clone(&self.chapter_queue);
        let chapter_notify = Arc::clone(&self.chapter_notify);
        let doc_id_for_timer = document_id.clone();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let handle = tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(delay) => {
                    let mut q = chapter_queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    q.debounce_timers.remove(&doc_id_for_timer);
                    q.enqueue(ChapterJob::SettleChapter {
                        document_id: doc_id_for_timer,
                        expected_revision: Some(revision),
                        force_immediate: false,
                    });
                    drop(q);
                    chapter_notify.notify_one();
                }
                _ = shutdown_rx.changed() => {}
            }
        });
        let mut q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.debounce_timers.insert(document_id, handle.abort_handle());
    }

    /// Enqueues `document_id` for chapter-settled extraction and continuity
    /// checking (for example on document switch). Cancels any pending 5-minute
    /// debounce timer for that document.
    pub fn notify_chapter_settled(&self, document_id: ItemId) {
        self.ensure_chapter_worker_started();
        let mut q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = q.debounce_timers.remove(&document_id) {
            prev.abort();
        }
        q.enqueue(ChapterJob::SettleChapter {
            document_id,
            expected_revision: None,
            force_immediate: false,
        });
        drop(q);
        self.chapter_notify.notify_one();
    }

    /// Runs chapter-settled extraction + merge + continuity check (plus
    /// entity-aware sibling rechecks) synchronously to completion when invoked
    /// explicitly (e.g., tests or immediate settle checks), honoring quietness
    /// gates, Pause, and battery policy unless `force_immediate` is true.
    pub async fn settle_document_now(&self, document_id: ItemId, force_immediate: bool) -> bool {
        let (cancel_tx, cancel_rx) = watch::channel(ChapterCancelReason::Running);
        let _keep_tx = cancel_tx;
        let outcome = execute_chapter_job(
            &self.router,
            &self.prompts,
            self.default_models.review.as_deref(),
            &self.model_settings,
            &self.prompt_settings,
            &self.ab_trial,
            &self.pending_review_comparisons,
            &self.settings_lock,
            &self.power_monitor,
            &self.gpu_permit,
            &self.pause_state,
            &self.rate_state,
            &self.workspace_store,
            &self.agent_store,
            &self.chapter_queue,
            &self.chapter_notify,
            &self.events_tx,
            ChapterJob::SettleChapter {
                document_id,
                expected_revision: None,
                force_immediate,
            },
            cancel_rx,
        )
        .await;
        matches!(outcome, ChapterJobOutcome::Completed)
    }

    /// Immediately enqueues entity-aware continuity re-evaluation across
    /// chapters in `book_root_id` after a writer saves, reverts, or deletes an
    /// artifact entry (ADR 0011 / ADR 0013 / ADR 0014).
    pub async fn reevaluate_book_continuity(
        &self,
        book_root_id: ItemId,
        cited_documents: Vec<ItemId>,
    ) {
        self.ensure_chapter_worker_started();
        let Ok(items) = self.workspace_store.workspace().await else {
            return;
        };
        let roots = book_root_map(&items);
        let mut targets: Vec<ItemId> = if cited_documents.is_empty() {
            items
                .iter()
                .filter(|item| {
                    item.kind == ItemKind::Document && roots.get(&item.id) == Some(&book_root_id)
                })
                .map(|item| item.id.clone())
                .collect()
        } else {
            let mut set: BTreeSet<ItemId> = cited_documents.into_iter().collect();
            // Also include every other chapter in the same book that has a stored slice
            // so editing a single-chapter fact catches contradictions in sibling chapters too.
            for item in &items {
                if item.kind == ItemKind::Document && roots.get(&item.id) == Some(&book_root_id) {
                    set.insert(item.id.clone());
                }
            }
            set.into_iter().collect()
        };
        let doc_order: HashMap<ItemId, usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.kind == ItemKind::Document)
            .map(|(idx, item)| (item.id.clone(), idx))
            .collect();
        // Sort ascending by workspace order so `enqueue` (`push_front` for
        // `force_immediate`) places later chapters at the front of the queue:
        // when an override clears a later chapter's canonical continuity
        // finding and flags an earlier chapter instead, the later chapter
        // clears its finding before the earlier chapter runs.
        targets.sort_by(|a, b| {
            let ord_a = doc_order.get(a).copied().unwrap_or(usize::MAX);
            let ord_b = doc_order.get(b).copied().unwrap_or(usize::MAX);
            ord_a.cmp(&ord_b).then_with(|| a.cmp(b))
        });

        self.cancel_chapter_jobs_for_documents(&targets, ChapterCancelReason::NewerEdit);
        {
            let mut q = self
                .chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for doc_id in targets {
                q.enqueue(ChapterJob::RecheckContinuity {
                    document_id: doc_id,
                    trigger: TriggerKind::ArtifactEdited,
                    force_immediate: true,
                });
            }
        }
        self.chapter_notify.notify_one();
    }

    fn cancel_active_local_chapter_job(&self, reason: ChapterCancelReason) {
        preempt_local_chapter_job(&self.chapter_queue, reason);
    }

    fn cancel_all_chapter_jobs(&self, reason: ChapterCancelReason, clear_queue: bool) {
        let mut q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if clear_queue {
            q.queue.clear();
            for (_, handle) in q.debounce_timers.drain() {
                handle.abort();
            }
        }
        if let Some(active) = q.active.as_ref() {
            let _ = active.cancel_tx.send(reason);
            if let Some(ref handle) = active.handle {
                handle.abort();
            }
        }
    }

    fn cancel_chapter_jobs_for_documents(
        &self,
        document_ids: &[ItemId],
        reason: ChapterCancelReason,
    ) {
        let mut q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for doc_id in document_ids {
            if let Some(handle) = q.debounce_timers.remove(doc_id) {
                handle.abort();
            }
        }
        q.queue
            .retain(|job| !document_ids.contains(job.document_id()));
        if let Some(active) = q.active.as_ref()
            && document_ids.contains(&active.document_id)
        {
            let _ = active.cancel_tx.send(reason);
            if let Some(ref handle) = active.handle {
                handle.abort();
            }
        }
    }
}

impl Drop for AgentCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl PairWriterRuntime for AgentCoordinator {
    fn is_scripted(&self) -> bool {
        Self::is_scripted(self)
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(Self::status(self))
    }

    fn power_status(&self) -> AgentFuture<'_, PowerPolicyStatus> {
        Box::pin(Self::power_status(self))
    }

    fn pause_state(&self) -> PauseState {
        Self::pause_state(self)
    }

    fn set_pause_state(
        &self,
        paused: bool,
        resume_anyway: bool,
    ) -> AgentFuture<'_, Result<(PauseState, PowerPolicyStatus), AgentServiceError>> {
        Box::pin(async move {
            let state = {
                let _guard = self.settings_lock.lock().await;
                let mut settings = self
                    .agent_store
                    .get_settings()
                    .await
                    .map_err(map_store_to_service_err)?;
                settings.paused = paused;
                self.agent_store
                    .replace_settings(settings)
                    .await
                    .map_err(map_store_to_service_err)?;
                Self::set_pause_state(self, paused, resume_anyway)
            };
            let power = Self::power_status(self).await;
            Ok((state, power))
        })
    }

    fn model_settings(&self) -> ModelSettings {
        Self::model_settings(self)
    }

    fn models_snapshot(&self) -> AgentFuture<'_, PairWriterModelsSnapshot> {
        Box::pin(Self::models_snapshot(self))
    }

    fn update_models(
        &self,
        update: ModelSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterModelsSnapshot, ModelUpdateError>> {
        Box::pin(async move {
            let (normalized, localities, _installed) =
                self.validate_model_update_with_localities(&update).await?;
            {
                let _guard = self.settings_lock.lock().await;
                let mut persisted = self
                    .agent_store
                    .get_settings()
                    .await
                    .map_err(|_| ModelUpdateError::Internal)?;
                // Re-check consent under settings_lock in case consent was
                // withdrawn concurrently during model validation (ADR 0017).
                if localities.values().any(|&loc| loc == ModelLocality::Cloud)
                    && !persisted.cloud_consent.is_active()
                {
                    return Err(ModelUpdateError::ConsentRequired {
                        detail: CONSENT_REQUIRED_DETAIL.to_owned(),
                    });
                }
                self.default_models
                    .apply_persisted_update(&mut persisted, &normalized);
                if let Some(&loc) = localities.get(&ModelMode::Conversation) {
                    persisted.conversation_locality = if loc == ModelLocality::Cloud {
                        Some(ModelLocality::Cloud)
                    } else {
                        None
                    };
                }
                if let Some(&loc) = localities.get(&ModelMode::PauseReview) {
                    persisted.pause_review_locality = if loc == ModelLocality::Cloud {
                        Some(ModelLocality::Cloud)
                    } else {
                        None
                    };
                }
                if let Some(&loc) = localities.get(&ModelMode::Review) {
                    persisted.review_locality = if loc == ModelLocality::Cloud {
                        Some(ModelLocality::Cloud)
                    } else {
                        None
                    };
                }
                let mut next_models = Self::model_settings(self);
                if let Some(ref conv) = normalized.conversation {
                    next_models.conversation = Some(conv.clone());
                }
                if let Some(ref pause) = normalized.pause_review {
                    next_models.pause_review = Some(pause.clone());
                }
                if let Some(ref rev) = normalized.review {
                    next_models.review = Some(rev.clone());
                }
                let prompt_view = Self::prompts_snapshot(self).settings;
                let ended_trial =
                    end_ab_trial_if_baseline_changed(&mut persisted, &next_models, &prompt_view);
                let updated_trial = persisted.active_ab_trial.clone();
                self.agent_store
                    .replace_settings(persisted)
                    .await
                    .map_err(|_| ModelUpdateError::Internal)?;
                self.apply_model_update_with_localities(&normalized, &localities);
                if ended_trial {
                    self.set_ab_trial_config(updated_trial);
                }
            }
            Ok(Self::models_snapshot(self).await)
        })
    }

    fn prompts_snapshot(&self) -> PairWriterPromptsSnapshot {
        Self::prompts_snapshot(self)
    }

    fn update_prompts(
        &self,
        update: PromptSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterPromptsSnapshot, PromptUpdateError>> {
        Box::pin(async move {
            let normalized = self.validate_prompt_update(&update)?;
            {
                let _guard = self.settings_lock.lock().await;
                let mut persisted = self
                    .agent_store
                    .get_settings()
                    .await
                    .map_err(|_| PromptUpdateError::Internal)?;
                self.default_prompts
                    .apply_persisted_update(&mut persisted, &normalized);
                let active_models = Self::model_settings(self);
                let mut next_prompts = self.prompt_settings();
                if let Some(ref conv) = normalized.conversation {
                    next_prompts.conversation = conv.clone();
                }
                if let Some(ref pause) = normalized.pause_review {
                    next_prompts.pause_review = pause.clone();
                }
                if let Some(ref rev) = normalized.review {
                    next_prompts.review = rev.clone();
                }
                let next_prompt_view = self.prompts_snapshot_for(&next_prompts).settings;
                let ended_trial = end_ab_trial_if_baseline_changed(
                    &mut persisted,
                    &active_models,
                    &next_prompt_view,
                );
                let updated_trial = persisted.active_ab_trial.clone();
                self.agent_store
                    .replace_settings(persisted)
                    .await
                    .map_err(|_| PromptUpdateError::Internal)?;
                self.apply_prompt_update(&normalized);
                if ended_trial {
                    self.set_ab_trial_config(updated_trial);
                }
            }
            Ok(Self::prompts_snapshot(self))
        })
    }

    fn cloud_consent_snapshot(&self) -> CloudConsentSnapshot {
        Self::cloud_consent_snapshot(self)
    }

    fn update_cloud_consent(
        &self,
        update: CloudConsentUpdate,
    ) -> AgentFuture<'_, Result<CloudConsentSnapshot, CloudConsentUpdateError>> {
        Box::pin(Self::update_cloud_consent(self, update))
    }

    fn event_stream(&self) -> WorkspaceEventStream {
        Self::event_stream(self)
    }

    fn start_background_workers(&self) {
        self.start_chapter_worker();
    }

    fn shutdown(&self) {
        Self::shutdown(self);
    }
}

impl ConversationEngine for AgentCoordinator {
    fn start_thread_turn(
        &self,
        request: StartThreadTurnRequest,
    ) -> AgentFuture<'_, Result<ThreadTurnStream, CoordinatorError>> {
        Box::pin(Self::start_thread_turn(self, request))
    }

    fn stop_thread_stream(&self, thread_id: &ThreadId) -> AgentFuture<'_, ()> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            Self::stop_thread_stream(self, &thread_id).await;
        })
    }

    fn cancel_for_delete(&self, thread_id: &ThreadId) -> AgentFuture<'_, ()> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            Self::cancel_for_delete(self, &thread_id).await;
        })
    }

    fn notify_thread_activity(
        &self,
        thread_id: ThreadId,
        document_id: ItemId,
        unread: bool,
        status: TurnStatus,
    ) {
        Self::notify_thread_activity(self, thread_id, document_id, unread, status);
    }
}

impl ReviewEngine for AgentCoordinator {
    fn check_review_consent(&self) -> Result<(), ReplyError> {
        Self::check_review_consent(self)
    }

    fn check_settlement_consent(&self) -> Result<(), ReplyError> {
        Self::check_settlement_consent(self)
    }

    fn start_document_review(&self, request: StartDocumentReviewRequest) -> DocumentReviewStream {
        Self::start_document_review(self, request)
    }

    fn cancel_reviews_for_documents(&self, document_ids: &[ItemId]) -> AgentFuture<'_, ()> {
        let ids = document_ids.to_vec();
        Box::pin(async move {
            Self::cancel_reviews_for_documents(self, &ids).await;
        })
    }

    fn notify_document_saved(
        &self,
        document_id: ItemId,
        revision: String,
        content: String,
    ) -> AgentFuture<'_, ()> {
        Box::pin(async move {
            Self::notify_document_saved(self, document_id, revision, &content).await;
        })
    }

    fn notify_documents_moved(&self, document_ids: &[ItemId]) {
        Self::notify_documents_moved(self, document_ids);
    }

    fn notify_chapter_settled(&self, document_id: ItemId) {
        Self::notify_chapter_settled(self, document_id);
    }

    fn reevaluate_book_continuity(
        &self,
        book_root_id: ItemId,
        cited_documents: Vec<ItemId>,
    ) -> AgentFuture<'_, ()> {
        Box::pin(Self::reevaluate_book_continuity(
            self,
            book_root_id,
            cited_documents,
        ))
    }

    fn notify_findings_updated(&self, document_id: ItemId, count: usize) {
        Self::notify_findings_updated(self, document_id, count);
    }

    fn notify_artifacts_updated(&self, book_root_id: ItemId) {
        Self::notify_artifacts_updated(self, book_root_id);
    }

    fn load_book_artifacts(
        &self,
        items: Vec<WorkspaceItem>,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> AgentFuture<'_, Result<Vec<ArtifactEntry>, AgentServiceError>> {
        Box::pin(async move {
            let slices = self
                .agent_store
                .list_artifact_slices(book_root_id.clone(), kind)
                .await
                .map_err(map_store_to_service_err)?;
            let overlays = self
                .agent_store
                .list_artifact_overlays(book_root_id.clone())
                .await
                .map_err(map_store_to_service_err)?;
            if slices.is_empty() {
                return Ok(Vec::new());
            }

            let doc_order: HashMap<ItemId, usize> = items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.kind == ItemKind::Document)
                .map(|(idx, item)| (item.id.clone(), idx))
                .collect();

            let mut cited_docs: BTreeSet<ItemId> = BTreeSet::new();
            let mut slice_revs: HashMap<ItemId, BTreeSet<String>> = HashMap::new();
            for s in &slices {
                cited_docs.insert(s.document_id.clone());
                slice_revs
                    .entry(s.document_id.clone())
                    .or_default()
                    .insert(s.content_hash.clone());
            }
            let mut suppressed_docs: BTreeSet<ItemId> = BTreeSet::new();
            for sup in &overlays.suppressions {
                for c in &sup.suppressed_citations {
                    suppressed_docs.insert(c.document_id.clone());
                }
            }

            let mut doc_revisions: HashMap<ItemId, String> = HashMap::new();
            let mut doc_contents: HashMap<ItemId, String> = HashMap::new();

            for doc_id in &cited_docs {
                if let Ok(Item::Document(doc)) = self
                    .workspace_store
                    .item(doc_id.clone(), ItemKind::Document)
                    .await
                {
                    let current_rev = doc.revision.as_str().to_owned();
                    let needs_content = slice_revs
                        .get(doc_id)
                        .is_some_and(|revs| revs.iter().any(|r| r != &current_rev))
                        || suppressed_docs.contains(doc_id);
                    doc_revisions.insert(doc_id.clone(), current_rev);
                    if needs_content
                        && let Ok(content) = self.workspace_store.content(doc_id.clone()).await
                    {
                        doc_contents.insert(doc_id.clone(), content.markdown.into_string());
                    }
                }
            }
            for doc_id in suppressed_docs {
                if !doc_contents.contains_key(&doc_id)
                    && let Ok(content) = self.workspace_store.content(doc_id.clone()).await
                {
                    doc_contents.insert(doc_id, content.markdown.into_string());
                }
            }

            Ok(merge_book_artifacts(
                &book_root_id,
                &slices,
                &overlays,
                &doc_order,
                &doc_revisions,
                |id| doc_contents.get(id).cloned(),
            ))
        })
    }

    fn load_chat_living_artifacts(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Vec<LivingArtifactInput>> {
        Box::pin(async move {
            let Ok(items) = self.workspace_store.workspace().await else {
                return Vec::new();
            };
            let Some(book_root_id) = resolve_book_root_id(&items, &document_id) else {
                return Vec::new();
            };
            match <Self as ReviewEngine>::load_book_artifacts(self, items, book_root_id, None).await
            {
                Ok(entries) => living_artifacts_for_chat(&entries),
                Err(_) => Vec::new(),
            }
        })
    }
}

impl AbTrialService for AgentCoordinator {
    fn ab_trial_snapshot(&self) -> AgentFuture<'_, PairWriterAbTrialSnapshot> {
        Box::pin(Self::ab_trial_snapshot(self))
    }

    fn configure_ab_trial(
        &self,
        request: AbTrialConfigureRequest,
    ) -> AgentFuture<'_, Result<PairWriterAbTrialSnapshot, AbTrialConfigureError>> {
        Box::pin(async move {
            let trial = self.validate_ab_trial_config(&request).await?;
            {
                let _guard = self.settings_lock.lock().await;
                let mut persisted = self
                    .agent_store
                    .get_settings()
                    .await
                    .map_err(|_| AbTrialConfigureError::Internal)?;
                persisted.active_ab_trial = Some(trial.clone());
                self.agent_store
                    .replace_settings(persisted)
                    .await
                    .map_err(|_| AbTrialConfigureError::Internal)?;
                self.set_ab_trial_config(Some(trial));
            }
            Ok(Self::ab_trial_snapshot(self).await)
        })
    }

    fn end_ab_trial(&self) -> AgentFuture<'_, Result<(), AgentServiceError>> {
        Box::pin(async move {
            let _guard = self.settings_lock.lock().await;
            let mut persisted = self
                .agent_store
                .get_settings()
                .await
                .map_err(map_store_to_service_err)?;
            if let Some(ref mut trial) = persisted.active_ab_trial
                && trial.active
            {
                trial.active = false;
                trial.ended_reason = Some(AbTrialEndedReason::Stopped);
                trial.ended_at = Some(utc_rfc3339_now());
            }
            let updated_trial = persisted.active_ab_trial.clone();
            self.agent_store
                .replace_settings(persisted)
                .await
                .map_err(map_store_to_service_err)?;
            self.set_ab_trial_config(updated_trial);
            Ok(())
        })
    }

    fn pending_comparison(&self, thread_id: &ThreadId) -> Option<PendingAbComparison> {
        Self::pending_comparison(self, thread_id)
    }

    fn cancel_pending_comparison(
        &self,
        thread_id: &ThreadId,
    ) -> AgentFuture<'_, Result<bool, AgentServiceError>> {
        let thread_id = thread_id.clone();
        Box::pin(async move {
            let Some(pending) = Self::cancel_pending_comparison(self, &thread_id) else {
                return Ok(false);
            };
            let _ = self
                .agent_store
                .finish_turn(TurnCompletion {
                    thread_id: pending.thread_id,
                    turn_id: pending.turn_id,
                    assistant_reply: String::new(),
                    status: TurnStatus::Stopped,
                    error_code: None,
                    what_it_read: pending.pending_what_it_read,
                    prompt_digest: None,
                    metrics: None,
                    cost_usd: None,
                    document_snapshot_id: pending.document_snapshot_id,
                    draft_snapshot_id: pending.draft_snapshot_id,
                })
                .await;
            Ok(true)
        })
    }

    fn resolve_thread_turn_choice(
        &self,
        thread_id: ThreadId,
        turn_id: TurnId,
        choice: AbChoice,
    ) -> AgentFuture<'_, Result<AbChoiceResolution, AgentServiceError>> {
        Box::pin(async move {
            let thread = self
                .agent_store
                .get_thread(thread_id.clone())
                .await
                .map_err(map_store_to_service_err)?;

            let Some(record) = self.take_pending_comparison(&thread_id, &turn_id) else {
                return Err(AgentServiceError::NotFound);
            };

            let outcome = record.resolve_outcome(choice);
            let winning_slot = record.winning_slot(choice);

            let (
                winning_reply,
                winning_what_it_read,
                winning_prompt_digest,
                winning_metrics,
                winning_cost_usd,
            ) = match winning_slot {
                AbSlot::A => (
                    record.reply_a.clone(),
                    record.what_it_read_a.clone(),
                    record.prompt_digest_a.clone(),
                    record.metrics_a.clone(),
                    record.cost_usd_a,
                ),
                AbSlot::B => (
                    record.reply_b.clone(),
                    record.what_it_read_b.clone(),
                    record.prompt_digest_b.clone(),
                    record.metrics_b.clone(),
                    record.cost_usd_b,
                ),
            };

            let (baseline_metrics, challenger_metrics) = if record.slot_a_is_baseline {
                (&record.metrics_a, &record.metrics_b)
            } else {
                (&record.metrics_b, &record.metrics_a)
            };

            let completion = TurnCompletion {
                thread_id: thread_id.clone(),
                turn_id,
                assistant_reply: winning_reply,
                status: TurnStatus::Completed,
                error_code: None,
                what_it_read: winning_what_it_read,
                prompt_digest: winning_prompt_digest,
                metrics: winning_metrics,
                cost_usd: winning_cost_usd,
                document_snapshot_id: record.document_snapshot_id.clone(),
                draft_snapshot_id: record.draft_snapshot_id.clone(),
            };

            let finished = match self.agent_store.finish_turn(completion).await {
                Ok(turn) => turn,
                Err(err) => {
                    self.restore_pending_comparison(record);
                    return Err(map_store_to_service_err(err));
                }
            };

            let (trial_completed, trial_active) = {
                let _guard = self.settings_lock.lock().await;
                let was_active = self
                    .ab_trial_config()
                    .as_ref()
                    .is_some_and(|t| t.active && Some(&t.trial_id) == record.trial_id.as_ref());
                let outcome_input = NewAbOutcome {
                    trial_id: record.trial_id.clone(),
                    mode: AbTrialMode::Conversation,
                    baseline: record.baseline.clone(),
                    challenger: record.challenger.clone(),
                    outcome,
                    baseline_first_token_ms: baseline_metrics
                        .as_ref()
                        .and_then(|m| m.first_token_ms),
                    baseline_total_ms: baseline_metrics.as_ref().and_then(|m| m.total_ms),
                    challenger_first_token_ms: challenger_metrics
                        .as_ref()
                        .and_then(|m| m.first_token_ms),
                    challenger_total_ms: challenger_metrics.as_ref().and_then(|m| m.total_ms),
                };
                let mut stats_res = self
                    .agent_store
                    .record_ab_outcome(outcome_input.clone())
                    .await;
                if stats_res.is_err() {
                    stats_res = self.agent_store.record_ab_outcome(outcome_input).await;
                }
                if let Err(err) = stats_res {
                    tracing::warn!(
                        operation = "record_ab_outcome",
                        error = ?err,
                        "committed blind choice reply but failed to persist A/B statistics"
                    );
                    let still_active = self.ab_trial_config().as_ref().is_some_and(|t| t.active);
                    (false, still_active)
                } else {
                    match self.agent_store.get_settings().await {
                        Ok(updated_settings) => {
                            let now_active = updated_settings
                                .active_ab_trial
                                .as_ref()
                                .is_some_and(|t| t.active);
                            self.set_ab_trial_config(updated_settings.active_ab_trial);
                            (was_active && !now_active, now_active)
                        }
                        Err(err) => {
                            tracing::warn!(
                                operation = "get_settings",
                                error = ?err,
                                "recorded A/B statistics but failed to reload trial settings"
                            );
                            let still_active =
                                self.ab_trial_config().as_ref().is_some_and(|t| t.active);
                            (false, still_active)
                        }
                    }
                }
            };

            Self::notify_thread_activity(
                self,
                thread_id,
                thread.document_id,
                true,
                TurnStatus::Completed,
            );

            Ok(AbChoiceResolution {
                turn: finished,
                outcome,
                trial_completed,
                trial_active,
            })
        })
    }

    fn pending_review_comparison(&self, document_id: &ItemId) -> Option<PendingReviewAbComparison> {
        Self::pending_review_comparison(self, document_id)
    }

    fn cancel_pending_review_comparison(&self, document_id: &ItemId) -> bool {
        Self::cancel_pending_review_comparison(self, document_id).is_some()
    }

    fn resolve_document_review_choice(
        &self,
        document_id: ItemId,
        comparison_id: String,
        choice: AbChoice,
    ) -> AgentFuture<'_, Result<ReviewAbChoiceResolution, AgentServiceError>> {
        Box::pin(async move {
            let Some(record) = self.take_pending_review_comparison(&document_id, &comparison_id)
            else {
                return Err(AgentServiceError::NotFound);
            };

            let outcome = record.resolve_outcome(choice);
            let winning_slot = record.winning_slot(choice);

            let (mut chosen_findings, chosen_snapshots, chosen_hashes) = match winning_slot {
                AbSlot::A => (
                    record.findings_a.clone(),
                    record.snapshots_a.clone(),
                    record.reviewed_hashes_a.clone(),
                ),
                AbSlot::B => (
                    record.findings_b.clone(),
                    record.snapshots_b.clone(),
                    record.reviewed_hashes_b.clone(),
                ),
            };

            // Enforce single-owner continuity deduplication across sibling chapters.
            let mut displaced_siblings: Vec<(ItemId, usize)> = Vec::new();
            if record.mode == AbTrialMode::Review && !chosen_findings.is_empty() {
                let doc_order: HashMap<ItemId, usize> = self
                    .workspace_store
                    .workspace()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .enumerate()
                    .filter(|(_, item)| item.kind == ItemKind::Document)
                    .map(|(idx, item)| (item.id, idx))
                    .collect();
                let doc_rank = |id: &ItemId| -> (usize, ItemId) {
                    (doc_order.get(id).copied().unwrap_or(usize::MAX), id.clone())
                };
                let mut sibling_findings_cache: HashMap<ItemId, Vec<Finding>> = HashMap::new();
                let mut kept_chosen = Vec::with_capacity(chosen_findings.len());
                for entry in chosen_findings {
                    let mut skip = false;
                    let mut to_displace: Vec<ItemId> = Vec::new();
                    for passage in &entry.finding.passages {
                        let pid = &passage.document_id;
                        if pid == &document_id {
                            continue;
                        }
                        if !sibling_findings_cache.contains_key(pid) {
                            let list = self
                                .agent_store
                                .list_document_findings(pid.clone())
                                .await
                                .map(|df| df.items)
                                .unwrap_or_default();
                            sibling_findings_cache.insert(pid.clone(), list);
                        }
                        if sibling_findings_cache
                            .get(pid)
                            .is_some_and(|list| list.iter().any(|f| f.id == entry.finding.id))
                        {
                            if doc_rank(&document_id) > doc_rank(pid) {
                                to_displace.push(pid.clone());
                            } else {
                                skip = true;
                                break;
                            }
                        }
                    }
                    if skip {
                        continue;
                    }
                    for old_owner in to_displace {
                        if self
                            .agent_store
                            .delete_finding(entry.finding.id.clone())
                            .await
                            .is_ok()
                            && let Some(cached) = sibling_findings_cache.get_mut(&old_owner)
                        {
                            cached.retain(|f| f.id != entry.finding.id);
                            displaced_siblings.push((old_owner, cached.len()));
                        }
                    }
                    kept_chosen.push(entry);
                }
                chosen_findings = kept_chosen;
            }

            let persisted_findings = match self
                .agent_store
                .replace_document_findings(FindingsUpdate {
                    document_id: document_id.clone(),
                    replaced_agents: record.replaced_agents.clone(),
                    replaced_passage_hashes: record.replaced_passage_hashes.clone(),
                    active_passage_hashes: record.active_passage_hashes.clone(),
                    findings: chosen_findings,
                    snapshots: chosen_snapshots,
                })
                .await
            {
                Ok(items) => items,
                Err(err) => {
                    self.restore_pending_review_comparison(record);
                    return Err(map_store_to_service_err(err));
                }
            };

            for (sibling_doc_id, count) in displaced_siblings {
                Self::notify_findings_updated(self, sibling_doc_id, count);
            }

            if !chosen_hashes.is_empty() {
                let _ = self
                    .agent_store
                    .record_reviewed_hashes(
                        document_id.clone(),
                        chosen_hashes,
                        record.active_passage_hashes.clone(),
                    )
                    .await;
            }

            let (baseline_total_ms, challenger_total_ms) = if record.slot_a_is_baseline {
                (record.total_ms_a, record.total_ms_b)
            } else {
                (record.total_ms_b, record.total_ms_a)
            };

            let (trial_completed, trial_active) = {
                let _guard = self.settings_lock.lock().await;
                let was_active = self.ab_trial_config().as_ref().is_some_and(|t| {
                    t.active && record.trial_id.as_deref() == Some(t.trial_id.as_str())
                });
                let record_res = self
                    .agent_store
                    .record_ab_outcome(NewAbOutcome {
                        trial_id: record.trial_id.clone(),
                        mode: record.mode,
                        baseline: record.baseline.clone(),
                        challenger: record.challenger.clone(),
                        outcome,
                        baseline_first_token_ms: None,
                        baseline_total_ms,
                        challenger_first_token_ms: None,
                        challenger_total_ms,
                    })
                    .await;
                if let Err(ref err) = record_res {
                    tracing::error!(
                        operation = "record_ab_outcome",
                        error = ?err,
                        "activated chosen review finding set but failed to record A/B statistics"
                    );
                    let still_active = self.ab_trial_config().as_ref().is_some_and(|t| t.active);
                    (false, still_active)
                } else {
                    match self.agent_store.get_settings().await {
                        Ok(persisted) => {
                            let next_trial = persisted.active_ab_trial;
                            let is_active = next_trial.as_ref().is_some_and(|t| t.active);
                            let completed_now = was_active && !is_active;
                            self.set_ab_trial_config(next_trial);
                            (completed_now, is_active)
                        }
                        Err(err) => {
                            tracing::error!(
                                operation = "get_settings",
                                error = ?err,
                                "recorded review A/B statistics but failed to reload trial settings"
                            );
                            let still_active =
                                self.ab_trial_config().as_ref().is_some_and(|t| t.active);
                            (false, still_active)
                        }
                    }
                }
            };

            let findings_count = persisted_findings.len();
            Self::notify_findings_updated(self, document_id, findings_count);

            Ok(ReviewAbChoiceResolution {
                findings: persisted_findings,
                outcome,
                trial_completed,
                trial_active,
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChapterJobOutcome {
    Completed,
    PreemptedByChat,
    Deferred,
    Skipped,
    Cancelled,
}

async fn recover_changed_chapters(
    workspace_store: &Arc<dyn WorkspaceStore>,
    agent_store: &Arc<dyn AgentStore>,
    chapter_queue: &Arc<std::sync::Mutex<ChapterQueueState>>,
    chapter_notify: &Arc<Notify>,
) {
    let Ok(items) = workspace_store.workspace().await else {
        return;
    };
    let roots = book_root_map(&items);
    let mut slices_by_book: HashMap<ItemId, Vec<ArtifactSlice>> = HashMap::new();
    let unique_roots: BTreeSet<ItemId> = roots.values().cloned().collect();
    for root in unique_roots {
        if let Ok(slices) = agent_store.list_artifact_slices(root.clone(), None).await {
            slices_by_book.insert(root, slices);
        }
    }

    let mut recovered = 0usize;
    for item in &items {
        if item.kind != ItemKind::Document {
            continue;
        }
        let Some(book_root_id) = roots.get(&item.id) else {
            continue;
        };
        let Ok(content) = workspace_store.content(item.id.clone()).await else {
            continue;
        };
        let shape = detect_document_shape(content.markdown.as_str());
        if shape.word_count < CHAPTER_MIN_WORDS || shape.is_technical_nonfiction {
            continue;
        }
        let rev = content.revision.as_str();
        let slices = slices_by_book.get(book_root_id);
        let has_current_notes = slices.is_some_and(|list| {
            list.iter().any(|s| {
                s.document_id == item.id
                    && s.artifact_kind == ArtifactKind::StoryNotes
                    && s.content_hash == rev
            })
        });
        let has_current_timeline = slices.is_some_and(|list| {
            list.iter().any(|s| {
                s.document_id == item.id
                    && s.artifact_kind == ArtifactKind::Timeline
                    && s.content_hash == rev
            })
        });
        if !has_current_notes || !has_current_timeline {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.enqueue(ChapterJob::SettleChapter {
                document_id: item.id.clone(),
                expected_revision: Some(rev.to_owned()),
                force_immediate: false,
            });
            recovered += 1;
        }
    }
    if recovered > 0 {
        chapter_notify.notify_one();
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_chapter_worker(
    router: ProviderRouter,
    prompts: Arc<PromptRegistry>,
    default_review_model: Option<String>,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    prompt_settings: Arc<std::sync::RwLock<PromptSettings>>,
    ab_trial: Arc<std::sync::RwLock<Option<AbTrialConfig>>>,
    pending_review_comparisons: Arc<
        std::sync::Mutex<HashMap<ItemId, PendingReviewAbComparisonRecord>>,
    >,
    settings_lock: Arc<tokio::sync::Mutex<()>>,
    power_monitor: Arc<dyn PowerMonitor>,
    gpu_permit: Arc<Semaphore>,
    pause_state: Arc<std::sync::RwLock<PauseState>>,
    rate_state: Arc<std::sync::Mutex<ReviewRateState>>,
    workspace_store: Weak<dyn WorkspaceStore>,
    agent_store: Weak<dyn AgentStore>,
    chapter_queue: Arc<std::sync::Mutex<ChapterQueueState>>,
    chapter_notify: Arc<Notify>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        if *shutdown_rx.borrow() {
            return;
        }

        let next_job = {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.queue.pop_front()
        };

        let Some(job) = next_job else {
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                }
                () = chapter_notify.notified() => {}
            }
            continue;
        };

        let (Some(ws), Some(ag)) = (workspace_store.upgrade(), agent_store.upgrade()) else {
            return;
        };

        let active_review_model = model_settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .review
            .clone();
        let review_locality =
            router.mode_locality(ModelMode::Review, active_review_model.as_deref());
        // Fail closed silently for queued cloud chapter jobs when consent is absent/withdrawn.
        if review_locality == ModelLocality::Cloud && !router.has_active_consent() {
            continue;
        }

        // Check global Pause and battery deferral before spawning the job.
        let pause = *pause_state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let raw_power = power_monitor.read().await;
        let duty_limited = if review_locality == ModelLocality::Cloud {
            false
        } else {
            let mut rate = rate_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rate.is_battery_duty_limited(Instant::now())
        };
        let power = raw_power.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited);

        if pause.paused || !power.background_allowed {
            if pause.paused {
                // Global Pause drops queued background work (ADR 0013).
                continue;
            }
            // Low-battery auto-pause: keep deferred job in queue and wait for power/resume change.
            {
                let mut q = chapter_queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.enqueue(job);
            }
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => return,
                () = chapter_notify.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
            continue;
        }

        // Cloud chapter jobs use zero local GPU so they do not defer on non-low-battery AC policy.
        if review_locality == ModelLocality::Local
            && power.chapter_settled_deferred
            && !job.force_immediate()
        {
            // On battery above 20%: defer local chapter-settled jobs until AC or extended idle.
            {
                let mut q = chapter_queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.enqueue(job);
            }
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => return,
                () = chapter_notify.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(15)) => {}
            }
            continue;
        }

        let (cancel_tx, cancel_rx) = watch::channel(ChapterCancelReason::Running);
        let job_clone = job.clone();
        let r = router.clone();
        let pr = Arc::clone(&prompts);
        let drm = default_review_model.clone();
        let ms = Arc::clone(&model_settings);
        let prs = Arc::clone(&prompt_settings);
        let abt = Arc::clone(&ab_trial);
        let prc = Arc::clone(&pending_review_comparisons);
        let sl = Arc::clone(&settings_lock);
        let pm = Arc::clone(&power_monitor);
        let gp = Arc::clone(&gpu_permit);
        let ps = Arc::clone(&pause_state);
        let rs = Arc::clone(&rate_state);
        let cq = Arc::clone(&chapter_queue);
        let cn = Arc::clone(&chapter_notify);
        let etx = events_tx.clone();
        let ws_clone = Arc::clone(&ws);
        let ag_clone = Arc::clone(&ag);

        // Register active chapter job BEFORE spawning so consent withdrawal or
        // local preemption cannot miss a freshly-spawned task.
        {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.active = Some(ActiveChapterJob {
                document_id: job.document_id().clone(),
                uses_local: review_locality == ModelLocality::Local,
                uses_cloud: review_locality == ModelLocality::Cloud,
                cancel_tx: cancel_tx.clone(),
                handle: None,
            });
        }

        let task_handle = tokio::spawn(async move {
            execute_chapter_job(
                &r,
                &pr,
                drm.as_deref(),
                &ms,
                &prs,
                &abt,
                &prc,
                &sl,
                &pm,
                &gp,
                &ps,
                &rs,
                &ws_clone,
                &ag_clone,
                &cq,
                &cn,
                &etx,
                job_clone,
                cancel_rx,
            )
            .await
        });
        let abort_handle = task_handle.abort_handle();
        {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *cancel_tx.borrow() != ChapterCancelReason::Running {
                abort_handle.abort();
            } else if let Some(ref mut active) = q.active {
                active.handle = Some(abort_handle);
            }
        }

        let outcome = match task_handle.await {
            Ok(out) => out,
            Err(_) => {
                // Aborted via JoinHandle::abort — inspect the cancel reason we sent.
                match *cancel_tx.borrow() {
                    ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                    _ => ChapterJobOutcome::Cancelled,
                }
            }
        };

        {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.active = None;
            if outcome == ChapterJobOutcome::PreemptedByChat {
                // ADR 0013: preempted chapter-settled jobs re-enqueue automatically
                // once chat releases the GPU permit.
                q.enqueue(job);
            }
        }
        if outcome == ChapterJobOutcome::PreemptedByChat {
            // Wait briefly for chat turn to release the permit before looping.
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => return,
                () = chapter_notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }
}

fn chapter_cancel_outcome(reason: ChapterCancelReason) -> Option<ChapterJobOutcome> {
    match reason {
        ChapterCancelReason::Running => None,
        ChapterCancelReason::PreemptedByChat => Some(ChapterJobOutcome::PreemptedByChat),
        _ => Some(ChapterJobOutcome::Cancelled),
    }
}

fn preempt_local_review(
    active_review: &Arc<std::sync::Mutex<Option<ActiveReview>>>,
    reason: ReviewCancelReason,
) {
    let cancel_tx = {
        let guard = active_review
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|active| active.uses_local)
            .map(|active| active.cancel_tx.clone())
    };
    if let Some(tx) = cancel_tx {
        let _ = tx.send(reason);
    }
}

fn preempt_local_chapter_job(
    chapter_queue: &Arc<std::sync::Mutex<ChapterQueueState>>,
    reason: ChapterCancelReason,
) {
    let q = chapter_queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(active) = q.active.as_ref()
        && active.uses_local
    {
        let _ = active.cancel_tx.send(reason);
        if let Some(ref handle) = active.handle {
            handle.abort();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_chapter_job(
    router: &ProviderRouter,
    prompts: &Arc<PromptRegistry>,
    _default_review_model: Option<&str>,
    model_settings: &Arc<std::sync::RwLock<ModelSettings>>,
    prompt_settings: &Arc<std::sync::RwLock<PromptSettings>>,
    ab_trial: &Arc<std::sync::RwLock<Option<AbTrialConfig>>>,
    pending_review_comparisons: &Arc<
        std::sync::Mutex<HashMap<ItemId, PendingReviewAbComparisonRecord>>,
    >,
    settings_lock: &Arc<tokio::sync::Mutex<()>>,
    power_monitor: &Arc<dyn PowerMonitor>,
    gpu_permit: &Arc<Semaphore>,
    pause_state: &Arc<std::sync::RwLock<PauseState>>,
    rate_state: &Arc<std::sync::Mutex<ReviewRateState>>,
    workspace_store: &Arc<dyn WorkspaceStore>,
    agent_store: &Arc<dyn AgentStore>,
    chapter_queue: &Arc<std::sync::Mutex<ChapterQueueState>>,
    chapter_notify: &Arc<Notify>,
    events_tx: &broadcast::Sender<WorkspaceAgentEvent>,
    job: ChapterJob,
    mut cancel_rx: watch::Receiver<ChapterCancelReason>,
) -> ChapterJobOutcome {
    let doc_id = job.document_id().clone();
    let force_immediate = job.force_immediate();

    if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
        return outcome;
    }

    let review_model = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .review
        .clone();
    let resolved_review =
        match router.resolve_for_call(Some(ModelMode::Review), review_model.as_deref()) {
            Ok(res) => res,
            Err(_) => return ChapterJobOutcome::Cancelled,
        };
    let review_locality = resolved_review.locality;

    let pause = *pause_state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if pause.paused {
        return ChapterJobOutcome::Cancelled;
    }
    let raw_power = power_monitor.read().await;
    let duty_limited = if review_locality == ModelLocality::Cloud {
        false
    } else {
        let mut rate = rate_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rate.is_battery_duty_limited(Instant::now())
    };
    let power = raw_power.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited);
    if !power.background_allowed
        || (review_locality == ModelLocality::Local
            && power.chapter_settled_deferred
            && !force_immediate)
    {
        return ChapterJobOutcome::Deferred;
    }

    let Ok(mut items) = workspace_store.workspace().await else {
        return ChapterJobOutcome::Skipped;
    };
    let Some(mut book_root_id) = resolve_book_root_id(&items, &doc_id) else {
        return ChapterJobOutcome::Skipped;
    };
    let doc_title = items
        .iter()
        .find(|i| i.id == doc_id && i.kind == ItemKind::Document)
        .map(|i| i.title.as_str().to_owned())
        .unwrap_or_else(|| "Untitled".to_owned());
    let Ok(doc_content) = workspace_store.content(doc_id.clone()).await else {
        return ChapterJobOutcome::Skipped;
    };

    if let ChapterJob::SettleChapter {
        expected_revision: Some(ref expected),
        ..
    } = job
        && doc_content.revision.as_str() != expected
    {
        return ChapterJobOutcome::Skipped;
    }

    let markdown = doc_content.markdown.as_str();
    let shape = detect_document_shape(markdown);
    if shape.word_count < CHAPTER_MIN_WORDS || shape.is_technical_nonfiction {
        return ChapterJobOutcome::Skipped;
    }

    // Cloud chapter jobs bypass Ollama's local GPU permit and local battery
    // GPU duty-cycle accounting (ADR 0017).
    let mut gpu_guard = if review_locality == ModelLocality::Local {
        let permit = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                return match *cancel_rx.borrow() {
                    ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                    _ => ChapterJobOutcome::Cancelled,
                };
            }
            res = gpu_permit.clone().acquire_owned() => match res {
                Ok(permit) => permit,
                Err(_) => return ChapterJobOutcome::Cancelled,
            },
        };
        Some(permit)
    } else {
        None
    };
    let _rate_guard = ReviewRateGuard {
        rate_state: Arc::clone(rate_state),
        document_id: doc_id.clone(),
        started: Instant::now(),
        on_battery: review_locality == ModelLocality::Local && power.source == PowerSource::Battery,
        recorded: false,
    };

    let doc_revision = doc_content.revision.as_str().to_owned();

    // Load existing slices for this book so we skip unchanged chapters and track changed entities.
    let existing_slices = agent_store
        .list_artifact_slices(book_root_id.clone(), None)
        .await
        .unwrap_or_default();

    let mut changed_entity_keys: BTreeSet<String> = BTreeSet::new();
    let mut timeline_changed = false;

    if matches!(job, ChapterJob::SettleChapter { .. }) {
        let prev_notes_slice = existing_slices
            .iter()
            .find(|s| s.document_id == doc_id && s.artifact_kind == ArtifactKind::StoryNotes);
        let prev_timeline_slice = existing_slices
            .iter()
            .find(|s| s.document_id == doc_id && s.artifact_kind == ArtifactKind::Timeline);

        // 1. Extract Story notes slice if chapter revision changed.
        if prev_notes_slice.is_none_or(|s| s.content_hash != doc_revision) {
            if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
                return outcome;
            }
            let resolved_notes =
                match router.resolve_for_call(Some(ModelMode::Review), review_model.as_deref()) {
                    Ok(res) => res,
                    Err(_) => return ChapterJobOutcome::Cancelled,
                };
            let started_at = utc_rfc3339_now();
            let extract_res = run_story_notes_extraction(
                &resolved_notes.provider,
                prompts,
                review_model.clone(),
                &book_root_id,
                &doc_id,
                &doc_title,
                markdown,
                &mut cancel_rx,
            )
            .await;
            let (mut entries, model_name, prompt_version, prompt_digest, metrics) =
                match extract_res {
                    Ok(v) => v,
                    Err(outcome) => return outcome,
                };

            // Re-resolve the chapter's current book root before writing so a move
            // during extraction never writes a slice under the old book (ADR 0014).
            let Ok(latest_items) = workspace_store.workspace().await else {
                return ChapterJobOutcome::Skipped;
            };
            let Some(current_book_root) = resolve_book_root_id(&latest_items, &doc_id) else {
                return ChapterJobOutcome::Cancelled;
            };
            items = latest_items;
            if current_book_root != book_root_id {
                book_root_id = current_book_root;
                for entry in &mut entries {
                    entry.entry_id =
                        compute_entry_id(&book_root_id, ArtifactKind::StoryNotes, &entry.entry_key);
                }
            }

            let old_map: BTreeMap<&str, &BTreeMap<String, String>> = prev_notes_slice
                .into_iter()
                .flat_map(|s| s.entries.iter())
                .map(|e| (e.entry_key.as_str(), &e.fields))
                .collect();
            for entry in &entries {
                if old_map.get(entry.entry_key.as_str()) != Some(&&entry.fields) {
                    changed_entity_keys.insert(entry.entry_key.clone());
                }
            }
            for old_key in old_map.keys() {
                if !entries.iter().any(|e| e.entry_key == *old_key) {
                    changed_entity_keys.insert((*old_key).to_owned());
                }
            }

            let word_count = u32::try_from(shape.word_count).unwrap_or(u32::MAX);
            let cost_usd = metrics.as_ref().and_then(|m| m.cost_usd);
            let wir = WhatItRead {
                sources: vec![DomainReadSource {
                    kind: DomainReadSourceKind::Document,
                    document_id: Some(doc_id.clone()),
                    title: Some(doc_title.clone()),
                    scope: Some(DomainReadingScope::Whole),
                    snapshot_id: None,
                    artifact_kind: None,
                    word_count,
                    label: format!("{doc_title} · whole · {}", format_words(shape.word_count)),
                }],
                reason: "Chapter settled Story notes extraction".to_owned(),
                trigger: TriggerKind::ChapterSettled,
                model: model_name,
                prompt_version,
                total_words: word_count,
                dropped_history_turns: 0,
                locality: resolved_review.locality,
                provider: resolved_review.provider_label.clone(),
                sku: resolved_review.sku.clone(),
            };
            let audit = AuditRecord {
                what_it_read: wir.clone(),
                prompt_digest,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at,
                completed_at: Some(utc_rfc3339_now()),
                metrics: metrics.map(to_domain_metrics),
                cost_usd,
            };
            let slice = ArtifactSlice {
                book_root_id: book_root_id.clone(),
                document_id: doc_id.clone(),
                artifact_kind: ArtifactKind::StoryNotes,
                content_hash: doc_revision.clone(),
                extracted_at: String::new(),
                what_it_read: wir,
                audit,
                entries,
            };
            if agent_store.replace_artifact_slice(slice).await.is_ok() {
                let _ = events_tx.send(WorkspaceAgentEvent::ArtifactsUpdated {
                    book_root_id: book_root_id.clone(),
                });
            }
        }

        // 2. Extract Timeline slice if chapter revision changed.
        if prev_timeline_slice.is_none_or(|s| s.content_hash != doc_revision) {
            if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
                return outcome;
            }
            let resolved_tl =
                match router.resolve_for_call(Some(ModelMode::Review), review_model.as_deref()) {
                    Ok(res) => res,
                    Err(_) => return ChapterJobOutcome::Cancelled,
                };
            let started_at = utc_rfc3339_now();
            let extract_res = run_timeline_extraction(
                &resolved_tl.provider,
                prompts,
                review_model.clone(),
                &book_root_id,
                &doc_id,
                &doc_title,
                markdown,
                &mut cancel_rx,
            )
            .await;
            let (mut entries, model_name, prompt_version, prompt_digest, metrics) =
                match extract_res {
                    Ok(v) => v,
                    Err(outcome) => return outcome,
                };

            let Ok(latest_items) = workspace_store.workspace().await else {
                return ChapterJobOutcome::Skipped;
            };
            let Some(current_book_root) = resolve_book_root_id(&latest_items, &doc_id) else {
                return ChapterJobOutcome::Cancelled;
            };
            items = latest_items;
            if current_book_root != book_root_id {
                book_root_id = current_book_root;
                for entry in &mut entries {
                    entry.entry_id =
                        compute_entry_id(&book_root_id, ArtifactKind::Timeline, &entry.entry_key);
                }
            }

            let old_map: BTreeMap<&str, &BTreeMap<String, String>> = prev_timeline_slice
                .into_iter()
                .flat_map(|s| s.entries.iter())
                .map(|e| (e.entry_key.as_str(), &e.fields))
                .collect();
            for entry in &entries {
                if old_map.get(entry.entry_key.as_str()) != Some(&&entry.fields) {
                    timeline_changed = true;
                }
            }
            for old_key in old_map.keys() {
                if !entries.iter().any(|e| e.entry_key == *old_key) {
                    timeline_changed = true;
                }
            }

            let word_count = u32::try_from(shape.word_count).unwrap_or(u32::MAX);
            let cost_usd = metrics.as_ref().and_then(|m| m.cost_usd);
            let wir = WhatItRead {
                sources: vec![DomainReadSource {
                    kind: DomainReadSourceKind::Document,
                    document_id: Some(doc_id.clone()),
                    title: Some(doc_title.clone()),
                    scope: Some(DomainReadingScope::Whole),
                    snapshot_id: None,
                    artifact_kind: None,
                    word_count,
                    label: format!("{doc_title} · whole · {}", format_words(shape.word_count)),
                }],
                reason: "Chapter settled Timeline extraction".to_owned(),
                trigger: TriggerKind::ChapterSettled,
                model: model_name,
                prompt_version,
                total_words: word_count,
                dropped_history_turns: 0,
                locality: resolved_review.locality,
                provider: resolved_review.provider_label.clone(),
                sku: resolved_review.sku.clone(),
            };
            let audit = AuditRecord {
                what_it_read: wir.clone(),
                prompt_digest,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at,
                completed_at: Some(utc_rfc3339_now()),
                metrics: metrics.map(to_domain_metrics),
                cost_usd,
            };
            let slice = ArtifactSlice {
                book_root_id: book_root_id.clone(),
                document_id: doc_id.clone(),
                artifact_kind: ArtifactKind::Timeline,
                content_hash: doc_revision.clone(),
                extracted_at: String::new(),
                what_it_read: wir,
                audit,
                entries,
            };
            if agent_store.replace_artifact_slice(slice).await.is_ok() {
                let _ = events_tx.send(WorkspaceAgentEvent::ArtifactsUpdated {
                    book_root_id: book_root_id.clone(),
                });
            }
        }
    }

    // Re-resolve the chapter's current book root before merging and checking continuity.
    if let Ok(latest_items) = workspace_store.workspace().await {
        let Some(current_book_root) = resolve_book_root_id(&latest_items, &doc_id) else {
            return ChapterJobOutcome::Cancelled;
        };
        items = latest_items;
        book_root_id = current_book_root;
    }

    // 3. Reload slices + overlays for the book and merge deterministically in Rust.
    let fresh_slices = agent_store
        .list_artifact_slices(book_root_id.clone(), None)
        .await
        .unwrap_or_default();
    let overlays = agent_store
        .list_artifact_overlays(book_root_id.clone())
        .await
        .unwrap_or_default();

    let doc_order: HashMap<ItemId, usize> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.kind == ItemKind::Document)
        .map(|(idx, i)| (i.id.clone(), idx))
        .collect();
    let mut doc_revisions: HashMap<ItemId, String> = HashMap::new();
    let mut doc_contents: HashMap<ItemId, Markdown> = HashMap::new();
    doc_revisions.insert(doc_id.clone(), doc_revision.clone());
    doc_contents.insert(doc_id.clone(), doc_content.markdown.clone());

    // Preload sibling chapter revisions/contents referenced by slices for staleness & continuity snapshots.
    let mut referenced_docs: BTreeSet<ItemId> = BTreeSet::new();
    for s in &fresh_slices {
        referenced_docs.insert(s.document_id.clone());
    }
    for sup in &overlays.suppressions {
        for c in &sup.suppressed_citations {
            referenced_docs.insert(c.document_id.clone());
        }
    }
    for other_id in referenced_docs {
        if doc_contents.contains_key(&other_id) {
            continue;
        }
        if let Ok(other) = workspace_store.content(other_id.clone()).await {
            doc_revisions.insert(other_id.clone(), other.revision.as_str().to_owned());
            doc_contents.insert(other_id, other.markdown);
        }
    }

    let merged = merge_book_artifacts(
        &book_root_id,
        &fresh_slices,
        &overlays,
        &doc_order,
        &doc_revisions,
        |id| doc_contents.get(id).map(|md| md.as_str().to_owned()),
    );

    // 4. Run Continuity check on `doc_id` against merged Story notes & Timeline
    //    (or two sequential blind variants when an opt-in Review A/B trial samples this chapter).
    let trigger = match job {
        ChapterJob::RecheckContinuity { trigger, .. } => trigger,
        ChapterJob::SettleChapter { .. } => TriggerKind::ChapterSettled,
    };
    let review_prompt_name = prompt_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .review
        .clone();
    let review_prompt_tpl = prompts.resolve_continuity(&review_prompt_name);

    let sampled_review_trial: Option<AbTrialConfig> = {
        let current = ab_trial
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match current {
            Some(trial) if trial.active && trial.mode == AbTrialMode::Review => {
                let now = utc_rfc3339_now();
                let variant_prompt_matches = |v: &AbVariant| -> bool {
                    prompts.get(&v.prompt_name).is_some_and(|e| {
                        e.mode == PromptMode::Review && e.template.digest == v.prompt_digest
                    })
                };
                let baseline_model_matches = review_model.as_deref().is_some_and(|active| {
                    model_matches(active, &trial.baseline.model)
                        || model_matches(&trial.baseline.model, active)
                });
                let baseline_prompt_matches = review_prompt_tpl.name == trial.baseline.prompt_name
                    && review_prompt_tpl.digest == trial.baseline.prompt_digest;
                let decision = if !variant_prompt_matches(&trial.baseline)
                    || !variant_prompt_matches(&trial.challenger)
                {
                    SampleDecision::Expired(AbTrialEndedReason::Stopped)
                } else if !baseline_model_matches || !baseline_prompt_matches {
                    SampleDecision::Expired(AbTrialEndedReason::BaselineChanged)
                } else {
                    evaluate_trial_sampling(&trial, &now)
                };
                match decision {
                    SampleDecision::Sample => Some(trial),
                    SampleDecision::Skip => None,
                    SampleDecision::Expired(reason) => {
                        let _guard = settings_lock.lock().await;
                        let should_expire = {
                            let mut guard = ab_trial
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(ref mut cur) = *guard
                                && cur.trial_id == trial.trial_id
                                && cur.active
                            {
                                cur.active = false;
                                cur.ended_reason = Some(reason);
                                cur.ended_at = Some(now.clone());
                                true
                            } else {
                                false
                            }
                        };
                        if should_expire {
                            let _ = events_tx
                                .send(WorkspaceAgentEvent::AbTrialChanged { active: false });
                            expire_ab_trial_in_store(agent_store, trial.trial_id, reason, now)
                                .await;
                        }
                        None
                    }
                }
            }
            _ => None,
        }
    };

    let blocks = split_document_blocks(markdown);
    let active_hashes: Vec<String> = blocks.iter().map(|b| b.content_hash.clone()).collect();
    let doc_snap_id = sha256_snapshot_id(markdown.as_bytes());
    let word_count = u32::try_from(shape.word_count).unwrap_or(u32::MAX);

    let mut base_sources = vec![DomainReadSource {
        kind: DomainReadSourceKind::Document,
        document_id: Some(doc_id.clone()),
        title: Some(doc_title.clone()),
        scope: Some(DomainReadingScope::Whole),
        snapshot_id: Some(doc_snap_id.clone()),
        artifact_kind: None,
        word_count,
        label: format!("{doc_title} · whole · {}", format_words(shape.word_count)),
    }];
    let notes_text = format_story_notes_for_prompt(&merged, Some(&doc_id));
    let notes_words = count_words(&notes_text);
    if merged
        .iter()
        .any(|e| e.artifact_kind == ArtifactKind::StoryNotes)
    {
        base_sources.push(DomainReadSource {
            kind: DomainReadSourceKind::LivingArtifact,
            document_id: None,
            title: Some("Story notes".to_owned()),
            scope: None,
            snapshot_id: None,
            artifact_kind: Some(ArtifactKind::StoryNotes.as_str().to_owned()),
            word_count: u32::try_from(notes_words).unwrap_or(u32::MAX),
            label: format!("Story notes · {}", format_words(notes_words)),
        });
    }
    let tl_text = format_timeline_for_prompt(&merged, Some(&doc_id));
    let tl_words = count_words(&tl_text);
    if merged
        .iter()
        .any(|e| e.artifact_kind == ArtifactKind::Timeline)
    {
        base_sources.push(DomainReadSource {
            kind: DomainReadSourceKind::LivingArtifact,
            document_id: None,
            title: Some("Timeline".to_owned()),
            scope: None,
            snapshot_id: None,
            artifact_kind: Some(ArtifactKind::Timeline.as_str().to_owned()),
            word_count: u32::try_from(tl_words).unwrap_or(u32::MAX),
            label: format!("Timeline · {}", format_words(tl_words)),
        });
    }
    let total_words = word_count
        .saturating_add(u32::try_from(notes_words).unwrap_or(0))
        .saturating_add(u32::try_from(tl_words).unwrap_or(0));

    if let Some(trial) = sampled_review_trial {
        let base_cloud = router.is_cloud_variant(&trial.baseline.model, trial.baseline_locality);
        let chal_cloud =
            router.is_cloud_variant(&trial.challenger.model, trial.challenger_locality);
        let trial_uses_cloud = base_cloud || chal_cloud;
        let trial_uses_local = !base_cloud || !chal_cloud;

        // Tag the active chapter job with the actual localities of the sampled
        // A/B variants BEFORE resolving consent or making any provider call so
        // consent withdrawal cancels mixed local/cloud trials reliably.
        {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ref mut active) = q.active
                && active.document_id == doc_id
            {
                if trial_uses_cloud {
                    active.uses_cloud = true;
                }
                if trial_uses_local {
                    active.uses_local = true;
                }
            }
        }

        if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
            return outcome;
        }

        if gpu_guard.is_none() && trial_uses_local {
            let permit = tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    return match *cancel_rx.borrow() {
                        ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                        _ => ChapterJobOutcome::Cancelled,
                    };
                }
                res = gpu_permit.clone().acquire_owned() => match res {
                    Ok(permit) => permit,
                    Err(_) => return ChapterJobOutcome::Cancelled,
                },
            };
            gpu_guard = Some(permit);
        }

        let slot_a_is_baseline = random_bool();
        let ((variant_a, loc_a_hint), (variant_b, loc_b_hint)) = if slot_a_is_baseline {
            (
                (&trial.baseline, trial.baseline_locality),
                (&trial.challenger, trial.challenger_locality),
            )
        } else {
            (
                (&trial.challenger, trial.challenger_locality),
                (&trial.baseline, trial.baseline_locality),
            )
        };

        let ab_run_id = format!("writer-ab-{}", trial.trial_id);
        // Resolve (and recheck consent + cancellation) immediately before EACH variant call.
        if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
            return outcome;
        }
        let resolved_a =
            match router.resolve_for_call_with_hint(None, Some(&variant_a.model), loc_a_hint) {
                Ok(r) => r,
                Err(_) => return ChapterJobOutcome::Cancelled,
            };

        let start_a_ts = utc_rfc3339_now();
        let start_a = Instant::now();
        let (cands_a, model_a, pv_a, pd_a, metrics_a) = match run_continuity_check(
            &resolved_a.provider,
            prompts,
            &variant_a.prompt_name,
            Some(variant_a.model.clone()),
            Some(ab_run_id.clone()),
            &book_root_id,
            &doc_id,
            &doc_title,
            markdown,
            &merged,
            &doc_contents,
            &mut cancel_rx,
        )
        .await
        {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };
        let total_ms_a = metrics_a
            .as_ref()
            .and_then(|m| m.total_ms)
            .or_else(|| Some(u64::try_from(start_a.elapsed().as_millis()).unwrap_or(u64::MAX)));

        if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
            return outcome;
        }
        let resolved_b =
            match router.resolve_for_call_with_hint(None, Some(&variant_b.model), loc_b_hint) {
                Ok(r) => r,
                Err(_) => return ChapterJobOutcome::Cancelled,
            };

        let start_b_ts = utc_rfc3339_now();
        let start_b = Instant::now();
        let (cands_b, model_b, pv_b, pd_b, metrics_b) = match run_continuity_check(
            &resolved_b.provider,
            prompts,
            &variant_b.prompt_name,
            Some(variant_b.model.clone()),
            Some(ab_run_id),
            &book_root_id,
            &doc_id,
            &doc_title,
            markdown,
            &merged,
            &doc_contents,
            &mut cancel_rx,
        )
        .await
        {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };
        let total_ms_b = metrics_b
            .as_ref()
            .and_then(|m| m.total_ms)
            .or_else(|| Some(u64::try_from(start_b.elapsed().as_millis()).unwrap_or(u64::MAX)));

        if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
            return outcome;
        }
        if trial_uses_cloud && !router.has_active_consent() {
            return ChapterJobOutcome::Cancelled;
        }

        let (findings_a, snapshots_a) = build_continuity_findings_set(
            agent_store,
            events_tx,
            &doc_id,
            &doc_content.markdown,
            &doc_snap_id,
            &doc_order,
            &doc_contents,
            &base_sources,
            trigger,
            total_words,
            cands_a,
            model_a,
            resolved_a.locality,
            resolved_a.provider_label,
            resolved_a.sku,
            pv_a,
            pd_a,
            metrics_a,
            &start_a_ts,
            false,
        )
        .await;
        let (findings_b, snapshots_b) = build_continuity_findings_set(
            agent_store,
            events_tx,
            &doc_id,
            &doc_content.markdown,
            &doc_snap_id,
            &doc_order,
            &doc_contents,
            &base_sources,
            trigger,
            total_words,
            cands_b,
            model_b,
            resolved_b.locality,
            resolved_b.provider_label,
            resolved_b.sku,
            pv_b,
            pd_b,
            metrics_b,
            &start_b_ts,
            false,
        )
        .await;

        let comparison_id = random_uuid_v4();
        let record = PendingReviewAbComparisonRecord {
            comparison_id: comparison_id.clone(),
            trial_id: Some(trial.trial_id),
            document_id: doc_id.clone(),
            mode: AbTrialMode::Review,
            slot_a_is_baseline,
            baseline: trial.baseline,
            challenger: trial.challenger,
            findings_a,
            findings_b,
            snapshots_a,
            snapshots_b,
            replaced_agents: vec![BackgroundAgent::Continuity],
            replaced_passage_hashes: None,
            active_passage_hashes: Some(active_hashes.clone()),
            document_passage_hashes: active_hashes,
            reviewed_hashes_a: Vec::new(),
            reviewed_hashes_b: Vec::new(),
            total_ms_a,
            total_ms_b,
        };
        {
            let mut map = pending_review_comparisons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(doc_id.clone(), record);
        }
        let _ = events_tx.send(WorkspaceAgentEvent::ReviewAbReady {
            document_id: doc_id.clone(),
            comparison_id,
            mode: AbTrialMode::Review,
        });
    } else {
        if let Some(outcome) = chapter_cancel_outcome(*cancel_rx.borrow_and_update()) {
            return outcome;
        }
        let resolved_cont =
            match router.resolve_for_call(Some(ModelMode::Review), review_model.as_deref()) {
                Ok(res) => res,
                Err(_) => return ChapterJobOutcome::Cancelled,
            };
        let continuity_started = utc_rfc3339_now();
        let cont_res = run_continuity_check(
            &resolved_cont.provider,
            prompts,
            &review_prompt_name,
            review_model,
            Some(daily_writer_run_id()),
            &book_root_id,
            &doc_id,
            &doc_title,
            markdown,
            &merged,
            &doc_contents,
            &mut cancel_rx,
        )
        .await;
        let (candidates, model_name, prompt_version, prompt_digest, metrics) = match cont_res {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };

        let (findings_with_audit, snapshots_to_persist) = build_continuity_findings_set(
            agent_store,
            events_tx,
            &doc_id,
            &doc_content.markdown,
            &doc_snap_id,
            &doc_order,
            &doc_contents,
            &base_sources,
            trigger,
            total_words,
            candidates,
            model_name,
            resolved_cont.locality,
            resolved_cont.provider_label,
            resolved_cont.sku,
            prompt_version,
            prompt_digest,
            metrics,
            &continuity_started,
            true,
        )
        .await;

        if let Ok(updated) = agent_store
            .replace_document_findings(FindingsUpdate {
                document_id: doc_id.clone(),
                replaced_agents: vec![BackgroundAgent::Continuity],
                replaced_passage_hashes: None,
                active_passage_hashes: Some(active_hashes.clone()),
                findings: findings_with_audit,
                snapshots: snapshots_to_persist,
            })
            .await
        {
            {
                let mut map = pending_review_comparisons
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let superseded = map.get(&doc_id).is_some_and(|record| {
                    record.mode == AbTrialMode::Review
                        || record.document_passage_hashes != active_hashes
                });
                if superseded {
                    map.remove(&doc_id);
                }
            }
            let _ = events_tx.send(WorkspaceAgentEvent::FindingsUpdated {
                document_id: doc_id.clone(),
                count: updated.len(),
            });
        }
    }

    drop(gpu_guard);

    // 6. Entity-aware sibling chapter rechecks: if this settle changed facts for
    //    any entity E (or timeline entries), enqueue incremental Continuity checks
    //    on sibling chapters in the same book that reference E or timeline events
    //    (ADR 0010 / ADR 0013).
    if !changed_entity_keys.is_empty() || timeline_changed {
        let mut sibling_docs: BTreeSet<ItemId> = BTreeSet::new();
        for slice in &fresh_slices {
            if slice.document_id == doc_id {
                continue;
            }
            let entity_match = slice
                .entries
                .iter()
                .any(|e| changed_entity_keys.contains(&e.entry_key));
            let timeline_match = timeline_changed
                && slice.artifact_kind == ArtifactKind::Timeline
                && !slice.entries.is_empty();
            if entity_match || timeline_match {
                sibling_docs.insert(slice.document_id.clone());
            }
        }
        if !sibling_docs.is_empty() {
            let mut q = chapter_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for sib in sibling_docs {
                q.enqueue(ChapterJob::RecheckContinuity {
                    document_id: sib,
                    trigger: TriggerKind::ChapterSettled,
                    force_immediate: false,
                });
            }
            drop(q);
            chapter_notify.notify_one();
        }
    }

    ChapterJobOutcome::Completed
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
async fn run_story_notes_extraction(
    provider: &Arc<dyn ModelProvider>,
    prompts: &Arc<PromptRegistry>,
    model: Option<String>,
    book_root_id: &ItemId,
    document_id: &ItemId,
    title: &str,
    markdown: &str,
    cancel_rx: &mut watch::Receiver<ChapterCancelReason>,
) -> Result<
    (
        Vec<writer_domain::ArtifactSliceEntry>,
        String,
        Option<String>,
        Option<String>,
        Option<ReplyMetrics>,
    ),
    ChapterJobOutcome,
> {
    let tpl = prompts.story_notes();
    let messages = tpl.render_chapter_extraction(document_id.as_str(), title, markdown);
    let num_ctx = context_for_words(count_words(markdown), 4_000);
    let req = ModelStructuredRequest {
        model,
        messages,
        schema: story_notes_schema(),
        num_ctx,
        num_predict: 4_000,
        think_override: None,
        run_id: Some(daily_writer_run_id()),
        scripted_hint: Some(ScriptedStructuredHint::StoryNotes {
            book_root_id: book_root_id.clone(),
            document_id: document_id.clone(),
            markdown: markdown.to_owned(),
        }),
    };
    let completion = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            return Err(match *cancel_rx.borrow() {
                ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                _ => ChapterJobOutcome::Cancelled,
            });
        }
        res = provider.complete_structured(req) => match res {
            Ok(c) => c,
            Err(_) => return Err(ChapterJobOutcome::Skipped),
        },
    };
    let Ok(entries) =
        parse_story_notes_response(&completion.content, book_root_id, document_id, markdown)
    else {
        return Err(ChapterJobOutcome::Skipped);
    };
    Ok((
        entries,
        completion.model,
        Some(tpl.version()),
        Some(tpl.full_digest.clone()),
        completion.metrics,
    ))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
async fn run_timeline_extraction(
    provider: &Arc<dyn ModelProvider>,
    prompts: &Arc<PromptRegistry>,
    model: Option<String>,
    book_root_id: &ItemId,
    document_id: &ItemId,
    title: &str,
    markdown: &str,
    cancel_rx: &mut watch::Receiver<ChapterCancelReason>,
) -> Result<
    (
        Vec<writer_domain::ArtifactSliceEntry>,
        String,
        Option<String>,
        Option<String>,
        Option<ReplyMetrics>,
    ),
    ChapterJobOutcome,
> {
    let tpl = prompts.timeline();
    let messages = tpl.render_chapter_extraction(document_id.as_str(), title, markdown);
    let num_ctx = context_for_words(count_words(markdown), 4_000);
    let req = ModelStructuredRequest {
        model,
        messages,
        schema: timeline_schema(),
        num_ctx,
        num_predict: 4_000,
        think_override: None,
        run_id: Some(daily_writer_run_id()),
        scripted_hint: Some(ScriptedStructuredHint::Timeline {
            book_root_id: book_root_id.clone(),
            document_id: document_id.clone(),
            markdown: markdown.to_owned(),
        }),
    };
    let completion = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            return Err(match *cancel_rx.borrow() {
                ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                _ => ChapterJobOutcome::Cancelled,
            });
        }
        res = provider.complete_structured(req) => match res {
            Ok(c) => c,
            Err(_) => return Err(ChapterJobOutcome::Skipped),
        },
    };
    let Ok(entries) =
        parse_timeline_response(&completion.content, book_root_id, document_id, markdown)
    else {
        return Err(ChapterJobOutcome::Skipped);
    };
    Ok((
        entries,
        completion.model,
        Some(tpl.version()),
        Some(tpl.full_digest.clone()),
        completion.metrics,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn build_continuity_findings_set(
    agent_store: &Arc<dyn AgentStore>,
    events_tx: &broadcast::Sender<WorkspaceAgentEvent>,
    doc_id: &ItemId,
    doc_markdown: &Markdown,
    doc_snap_id: &SnapshotId,
    doc_order: &HashMap<ItemId, usize>,
    doc_contents: &HashMap<ItemId, Markdown>,
    base_sources: &[DomainReadSource],
    trigger: TriggerKind,
    total_words: u32,
    candidates: Vec<ResolvedContinuityCandidate>,
    model_name: String,
    locality: ModelLocality,
    provider_label: String,
    sku: Option<String>,
    prompt_version: Option<String>,
    prompt_digest: Option<String>,
    metrics: Option<ReplyMetrics>,
    continuity_started: &str,
    displace_siblings: bool,
) -> (Vec<FindingWithAudit>, Vec<Markdown>) {
    let mut snapshots_to_persist = vec![doc_markdown.clone()];
    let mut findings_with_audit = Vec::new();
    let mut persisted_snapshots: HashSet<SnapshotId> = HashSet::new();
    persisted_snapshots.insert(doc_snap_id.clone());
    let cost_usd = metrics.as_ref().and_then(|m| m.cost_usd);

    let wir = WhatItRead {
        sources: base_sources.to_vec(),
        reason: if trigger == TriggerKind::ArtifactEdited {
            "Continuity re-evaluation after Story notes or Timeline edit".to_owned()
        } else {
            "Chapter settled continuity check against Story notes and Timeline".to_owned()
        },
        trigger,
        model: model_name,
        prompt_version,
        total_words,
        dropped_history_turns: 0,
        locality,
        provider: provider_label,
        sku,
    };

    let mut other_findings_cache: HashMap<ItemId, Vec<Finding>> = HashMap::new();
    let mut other_dismissals_cache: HashMap<ItemId, Vec<Dismissal>> = HashMap::new();
    let doc_rank = |id: &ItemId| -> (usize, ItemId) {
        (doc_order.get(id).copied().unwrap_or(usize::MAX), id.clone())
    };

    for cand in deduplicate_continuity_candidates(candidates) {
        let mut ordered_passages = cand.passages.clone();
        ordered_passages.sort_by_key(|(pid, _, _)| if pid == doc_id { 0usize } else { 1usize });
        if ordered_passages
            .first()
            .is_none_or(|(pid, _, _)| pid != doc_id)
        {
            continue;
        }
        let finding_id = continuity_finding_id(&ordered_passages);

        let mut skip_candidate = false;
        let mut displaced_owners: Vec<ItemId> = Vec::new();
        for (pid, _, quote) in &ordered_passages {
            if pid == doc_id {
                continue;
            }
            if !other_dismissals_cache.contains_key(pid) {
                let list = agent_store
                    .list_dismissals(pid.clone())
                    .await
                    .unwrap_or_default();
                other_dismissals_cache.insert(pid.clone(), list);
            }
            let qhash = sha256_hex(quote.as_bytes());
            if other_dismissals_cache.get(pid).is_some_and(|list| {
                list.iter()
                    .any(|d| d.agent == BackgroundAgent::Continuity && d.quote_sha256 == qhash)
            }) {
                skip_candidate = true;
                break;
            }

            if !other_findings_cache.contains_key(pid) {
                let list = agent_store
                    .list_document_findings(pid.clone())
                    .await
                    .map(|df| df.items)
                    .unwrap_or_default();
                other_findings_cache.insert(pid.clone(), list);
            }
            if other_findings_cache
                .get(pid)
                .is_some_and(|list| list.iter().any(|f| f.id == finding_id))
            {
                if doc_rank(doc_id) > doc_rank(pid) {
                    if displace_siblings {
                        displaced_owners.push(pid.clone());
                    }
                } else {
                    skip_candidate = true;
                    break;
                }
            }
        }
        if skip_candidate {
            continue;
        }
        for old_owner in displaced_owners {
            if agent_store.delete_finding(finding_id.clone()).await.is_ok()
                && let Some(cached) = other_findings_cache.get_mut(&old_owner)
            {
                cached.retain(|f| f.id != finding_id);
                let _ = events_tx.send(WorkspaceAgentEvent::FindingsUpdated {
                    document_id: old_owner,
                    count: cached.len(),
                });
            }
        }

        let mut domain_passages = Vec::with_capacity(ordered_passages.len());
        for (pid, block_hash, quote) in ordered_passages {
            let snap_id = if pid == *doc_id {
                doc_snap_id.clone()
            } else if let Some(other_md) = doc_contents.get(&pid) {
                let sid = sha256_snapshot_id(other_md.as_str().as_bytes());
                if persisted_snapshots.insert(sid.clone()) {
                    snapshots_to_persist.push(other_md.clone());
                }
                sid
            } else {
                doc_snap_id.clone()
            };
            domain_passages.push(FindingPassage {
                document_id: pid,
                content_hash: block_hash,
                block_kind: BlockKind::Paragraph,
                quote,
                snapshot_id: snap_id,
            });
        }

        let finding = Finding {
            id: finding_id,
            document_id: doc_id.clone(),
            agent: BackgroundAgent::Continuity,
            category: DomainFindingCategory::Continuity,
            confidence: 0.9,
            note: cand.note,
            passages: domain_passages,
            what_it_read: wir.clone(),
            created_at: String::new(),
        };
        let audit = AuditRecord {
            what_it_read: wir.clone(),
            prompt_digest: prompt_digest.clone(),
            outcome: AuditOutcome::Completed,
            error_code: None,
            started_at: continuity_started.to_owned(),
            completed_at: Some(utc_rfc3339_now()),
            metrics: metrics.clone().map(to_domain_metrics),
            cost_usd,
        };
        findings_with_audit.push(FindingWithAudit {
            finding,
            audit,
            acted_recorded: false,
        });
    }

    (findings_with_audit, snapshots_to_persist)
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
async fn run_continuity_check(
    provider: &Arc<dyn ModelProvider>,
    prompts: &Arc<PromptRegistry>,
    review_prompt_name: &str,
    model: Option<String>,
    run_id: Option<String>,
    book_root_id: &ItemId,
    document_id: &ItemId,
    title: &str,
    markdown: &str,
    merged: &[ArtifactEntry],
    doc_contents: &HashMap<ItemId, Markdown>,
    cancel_rx: &mut watch::Receiver<ChapterCancelReason>,
) -> Result<
    (
        Vec<ResolvedContinuityCandidate>,
        String,
        Option<String>,
        Option<String>,
        Option<ReplyMetrics>,
    ),
    ChapterJobOutcome,
> {
    let tpl = prompts.resolve_continuity(review_prompt_name);
    let notes_text = format_story_notes_for_prompt(merged, Some(document_id));
    let timeline_text = format_timeline_for_prompt(merged, Some(document_id));
    let messages = tpl.render_continuity_check(
        document_id.as_str(),
        title,
        markdown,
        &notes_text,
        &timeline_text,
    );
    let total_words =
        count_words(markdown) + count_words(&notes_text) + count_words(&timeline_text);
    let num_ctx = context_for_words(total_words, 4_000);
    let req = ModelStructuredRequest {
        model,
        messages,
        schema: continuity_schema(),
        num_ctx,
        num_predict: 4_000,
        think_override: None,
        run_id,
        scripted_hint: Some(ScriptedStructuredHint::Continuity {
            book_root_id: book_root_id.clone(),
            document_id: document_id.clone(),
            markdown: markdown.to_owned(),
            merged_entries: merged.to_vec(),
            prompt_name: Some(tpl.name.clone()),
        }),
    };
    let completion = tokio::select! {
        biased;
        _ = cancel_rx.changed() => {
            return Err(match *cancel_rx.borrow() {
                ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                _ => ChapterJobOutcome::Cancelled,
            });
        }
        res = provider.complete_structured(req) => match res {
            Ok(c) => c,
            Err(_) => return Err(ChapterJobOutcome::Skipped),
        },
    };

    let Ok(raw_findings) = parse_continuity_response(&completion.content) else {
        return Err(ChapterJobOutcome::Skipped);
    };
    let mut blocks_by_doc: HashMap<ItemId, Vec<DocumentBlock>> = HashMap::new();
    for (id, md) in doc_contents {
        blocks_by_doc.insert(id.clone(), split_document_blocks(md.as_str()));
    }

    let mut resolved = Vec::new();
    for raw in raw_findings {
        let mut passages = Vec::new();
        for p in raw.passages {
            let target_id = ItemId::parse(p.document.trim())
                .ok()
                .filter(|id| blocks_by_doc.contains_key(id));
            if let Some(tid) = target_id
                && let Some(blocks) = blocks_by_doc.get(&tid)
                && let Some((hash, quote)) = anchor_quote_in_blocks(&p.quote, blocks)
            {
                passages.push((tid, hash, quote));
                continue;
            }
            // Fallback: locate the quote in the current chapter or any loaded sibling chapter.
            if let Some(blocks) = blocks_by_doc.get(document_id)
                && let Some((hash, quote)) = anchor_quote_in_blocks(&p.quote, blocks)
            {
                passages.push((document_id.clone(), hash, quote));
                continue;
            }
            for (other_id, blocks) in &blocks_by_doc {
                if let Some((hash, quote)) = anchor_quote_in_blocks(&p.quote, blocks) {
                    passages.push((other_id.clone(), hash, quote));
                    break;
                }
            }
        }
        if !passages.is_empty() {
            resolved.push(ResolvedContinuityCandidate {
                note: raw.text,
                passages,
            });
        }
    }

    Ok((
        resolved,
        completion.model,
        Some(tpl.version()),
        Some(tpl.full_digest.clone()),
        completion.metrics,
    ))
}

/// Awaits a pre-`begin_turn` step while aborting immediately if the HTTP caller
/// drops its oneshot receiver or an explicit `Stop`/`Delete` cancellation arrives.
async fn await_pre_begin<F, T>(
    fut: F,
    ready_tx: &mut oneshot::Sender<Result<ThreadTurnStream, CoordinatorError>>,
    cancel_rx: &mut watch::Receiver<CancelMode>,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    if ready_tx.is_closed() || *cancel_rx.borrow() != CancelMode::Running {
        return None;
    }
    tokio::select! {
        biased;
        () = ready_tx.closed() => None,
        _ = cancel_rx.changed() => None,
        value = fut => Some(value),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_thread_turn_task(
    router: ProviderRouter,
    prompts: Arc<PromptRegistry>,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    prompt_settings: Arc<std::sync::RwLock<PromptSettings>>,
    ab_trial: Arc<std::sync::RwLock<Option<AbTrialConfig>>>,
    pending_comparisons: Arc<std::sync::Mutex<HashMap<ThreadId, PendingAbComparisonRecord>>>,
    settings_lock: Arc<tokio::sync::Mutex<()>>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    active_review: Arc<std::sync::Mutex<Option<ActiveReview>>>,
    chapter_queue: Arc<std::sync::Mutex<ChapterQueueState>>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    repo: Arc<dyn AgentStore>,
    request: StartThreadTurnRequest,
    mut cancel_rx: watch::Receiver<CancelMode>,
    mut ready_tx: oneshot::Sender<Result<ThreadTurnStream, CoordinatorError>>,
    mut active_guard: ActiveTurnGuard,
) {
    let Some(thread_res) = await_pre_begin(
        repo.get_thread(request.thread_id.clone()),
        &mut ready_tx,
        &mut cancel_rx,
    )
    .await
    else {
        return;
    };
    let thread = match thread_res.map_err(map_store_err) {
        Ok(thread) => thread,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    if thread.streaming {
        let _ = ready_tx.send(Err(CoordinatorError::StreamActive));
        return;
    }

    let Some(prior_res) = await_pre_begin(
        load_all_turns(repo.as_ref(), &request.thread_id),
        &mut ready_tx,
        &mut cancel_rx,
    )
    .await
    else {
        return;
    };
    let prior_turns = match prior_res {
        Ok(turns) => turns,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    if prior_turns.iter().any(|t| t.id == request.turn_id) {
        let _ = ready_tx.send(Err(CoordinatorError::DuplicateTurn));
        return;
    }
    let history = build_history(&prior_turns);

    let draft_snapshot_id = sha256_snapshot_id(request.document_content.as_str().as_bytes());
    let (continued_against_current_draft, revival_diff) =
        match thread.last_turn_draft_snapshot_id.as_ref() {
            Some(prev_draft_id) if prev_draft_id != &draft_snapshot_id => {
                let Some(prev_res) = await_pre_begin(
                    repo.get_snapshot(prev_draft_id),
                    &mut ready_tx,
                    &mut cancel_rx,
                )
                .await
                else {
                    return;
                };
                let diff = match prev_res {
                    Ok(prev_snap) => compute_revival_diff(
                        prev_snap.content.as_str(),
                        request.document_content.as_str(),
                    ),
                    Err(_) => None,
                };
                (true, diff)
            }
            _ => (false, None),
        };

    let finding = thread.pinned_finding.as_ref().map(|pf| FindingContext {
        agent: pf.agent.clone(),
        quote: pf.quote.clone(),
        note: pf.note.clone(),
    });

    let turn_req = ChatTurnRequest {
        message: request.message.clone(),
        document: DocumentInput {
            document_id: thread.document_id.as_str().to_owned(),
            title: request.document_title.as_str().to_owned(),
            content: request.document_content.as_str().to_owned(),
            scope: request.document_scope,
            cursor_offset: request.cursor_offset,
        },
        selection: request.selection.clone(),
        finding,
        artifacts: request.artifacts.clone(),
        context_documents: request
            .context_documents
            .iter()
            .map(|doc| ContextDocument {
                document_id: doc.document_id.as_str().to_owned(),
                title: doc.title.as_str().to_owned(),
                content: doc.content.as_str().to_owned(),
            })
            .collect(),
        history,
        revival_diff,
    };

    let reading = assemble_reading(&turn_req);
    let active_prompt_name = prompt_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .conversation
        .clone();
    let prompt = prompts.resolve_conversation(&active_prompt_name);
    let extra_words =
        count_words(&request.message) + reading.selection.as_deref().map_or(0, count_words);
    let num_ctx = context_for_words(reading.total_words.saturating_add(extra_words), 2_000);

    // Check whether an active opt-in Chat A/B trial samples this turn, or
    // expired by count/period/baseline/prompt change and needs to be stopped cleanly.
    let sampled_trial: Option<AbTrialConfig> = {
        let active_model = model_settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .conversation
            .clone();
        let current = ab_trial
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match current {
            Some(trial) if trial.active && trial.mode == AbTrialMode::Conversation => {
                let now = utc_rfc3339_now();
                let variant_prompt_matches_catalog = |variant: &AbVariant| -> bool {
                    prompts.get(&variant.prompt_name).is_some_and(|entry| {
                        entry.mode == PromptMode::Conversation
                            && entry.template.digest == variant.prompt_digest
                    })
                };
                let baseline_model_matches = active_model.as_deref().is_some_and(|active| {
                    model_matches(active, &trial.baseline.model)
                        || model_matches(&trial.baseline.model, active)
                });
                let baseline_prompt_matches = prompt.name == trial.baseline.prompt_name
                    && prompt.digest == trial.baseline.prompt_digest;

                let decision = if !variant_prompt_matches_catalog(&trial.baseline)
                    || !variant_prompt_matches_catalog(&trial.challenger)
                {
                    SampleDecision::Expired(AbTrialEndedReason::Stopped)
                } else if !baseline_model_matches || !baseline_prompt_matches {
                    SampleDecision::Expired(AbTrialEndedReason::BaselineChanged)
                } else {
                    evaluate_trial_sampling(&trial, &now)
                };

                match decision {
                    SampleDecision::Sample => Some(trial),
                    SampleDecision::Skip => None,
                    SampleDecision::Expired(reason) => {
                        let _guard = settings_lock.lock().await;
                        let should_expire = {
                            let mut guard = ab_trial
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(ref mut current_trial) = *guard
                                && current_trial.trial_id == trial.trial_id
                                && current_trial.active
                            {
                                current_trial.active = false;
                                current_trial.ended_reason = Some(reason);
                                current_trial.ended_at = Some(now.clone());
                                true
                            } else {
                                false
                            }
                        };
                        if should_expire {
                            let _ = events_tx
                                .send(WorkspaceAgentEvent::AbTrialChanged { active: false });
                            expire_ab_trial_in_store(&repo, trial.trial_id, reason, now).await;
                        }
                        None
                    }
                }
            }
            _ => None,
        }
    };

    let active_conversation_model = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .conversation
        .clone();
    let mode_locality = router.mode_locality(
        ModelMode::Conversation,
        active_conversation_model.as_deref(),
    );

    // Determine the actual local/cloud usage for this turn (including mixed
    // local/cloud A/B trials) and update `ActiveTurn` BEFORE checking consent
    // so consent withdrawal cancels mixed A/B turns reliably.
    let (needs_local_gpu, turn_uses_cloud) = if let Some(ref trial) = sampled_trial {
        let base_cloud = router.is_cloud_variant(&trial.baseline.model, trial.baseline_locality);
        let chal_cloud =
            router.is_cloud_variant(&trial.challenger.model, trial.challenger_locality);
        (!base_cloud || !chal_cloud, base_cloud || chal_cloud)
    } else {
        (
            mode_locality == ModelLocality::Local,
            mode_locality == ModelLocality::Cloud,
        )
    };
    {
        let mut slot = active_turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref mut active) = *slot
            && active.thread_id == request.thread_id
        {
            active.uses_local = needs_local_gpu;
            active.uses_cloud = turn_uses_cloud;
        }
    }

    if *cancel_rx.borrow_and_update() != CancelMode::Running {
        return;
    }

    // Fail closed before acquiring permits or starting turns when any cloud
    // model in this turn lacks active consent (ADR 0017).
    if let Some(ref trial) = sampled_trial {
        if let Err(err) = router.resolve_for_call_with_hint(
            None,
            Some(&trial.baseline.model),
            trial.baseline_locality,
        ) {
            let _ = ready_tx.send(Err(CoordinatorError::Reply(err)));
            return;
        }
        if let Err(err) = router.resolve_for_call_with_hint(
            None,
            Some(&trial.challenger.model),
            trial.challenger_locality,
        ) {
            let _ = ready_tx.send(Err(CoordinatorError::Reply(err)));
            return;
        }
    } else if let Err(err) = router.resolve_for_call(
        Some(ModelMode::Conversation),
        active_conversation_model.as_deref(),
    ) {
        let _ = ready_tx.send(Err(CoordinatorError::Reply(err)));
        return;
    }

    if needs_local_gpu {
        if mode_locality == ModelLocality::Cloud {
            preempt_local_review(&active_review, ReviewCancelReason::PreemptedByChat);
            preempt_local_chapter_job(&chapter_queue, ChapterCancelReason::PreemptedByChat);
        }
        let Some(permit_res) =
            await_pre_begin(gpu_permit.acquire_owned(), &mut ready_tx, &mut cancel_rx).await
        else {
            return;
        };
        let permit = match permit_res {
            Ok(permit) => permit,
            Err(_) => {
                let _ = ready_tx.send(Err(CoordinatorError::Internal));
                return;
            }
        };
        active_guard.permit = Some(permit);
    }

    // Prepare content-addressed snapshot IDs and pass their Markdown contents
    // into `begin_turn` so writing and ref-claiming happen atomically under
    // one storage lock, avoiding GC races and orphaned snapshots.
    let mut snapshots_to_persist = Vec::new();
    snapshots_to_persist.push(request.document_content.clone());
    let doc_snapshot_id = if reading.document_text == request.document_content.as_str() {
        draft_snapshot_id.clone()
    } else {
        let excerpt_md = match Markdown::parse(reading.document_text.clone()) {
            Ok(md) => md,
            Err(_) => {
                let _ = ready_tx.send(Err(CoordinatorError::Internal));
                return;
            }
        };
        let id = sha256_snapshot_id(excerpt_md.as_str().as_bytes());
        snapshots_to_persist.push(excerpt_md);
        id
    };

    let mut added_docs = Vec::with_capacity(reading.context_documents.len());
    let mut ctx_snapshot_map = std::collections::HashMap::new();
    for ctx_doc in &request.context_documents {
        if reading
            .context_documents
            .iter()
            .any(|included| included.document_id == ctx_doc.document_id.as_str())
        {
            let snap_id = sha256_snapshot_id(ctx_doc.content.as_str().as_bytes());
            let word_count =
                u32::try_from(count_words(ctx_doc.content.as_str())).unwrap_or(u32::MAX);
            snapshots_to_persist.push(ctx_doc.content.clone());
            ctx_snapshot_map.insert(ctx_doc.document_id.as_str().to_owned(), snap_id.clone());
            added_docs.push(TurnAddedDocument {
                document_id: ctx_doc.document_id.clone(),
                title: ctx_doc.title.clone(),
                snapshot_id: snap_id,
                word_count,
            });
        }
    }

    let (trigger, reason) = match request.initiator {
        TurnInitiator::Writer => (
            TriggerKind::WriterMessage,
            if continued_against_current_draft {
                "Writer follow-up message after draft edits".to_owned()
            } else {
                "Writer message in chat thread".to_owned()
            },
        ),
        TurnInitiator::FindingHandoff => (
            TriggerKind::FindingHandoff,
            "Discussion opened from a background finding".to_owned(),
        ),
    };

    let domain_sources = build_domain_sources(
        &reading.sources,
        &thread.document_id,
        &doc_snapshot_id,
        &ctx_snapshot_map,
    );

    let selection = reading
        .selection
        .as_ref()
        .map(|text| TurnSelection { text: text.clone() });

    if let Some(trial) = sampled_trial {
        run_ab_sampled_turn(
            router,
            prompts,
            pending_comparisons,
            repo,
            request,
            trial,
            reading,
            num_ctx,
            domain_sources,
            trigger,
            reason,
            continued_against_current_draft,
            selection,
            added_docs,
            doc_snapshot_id,
            draft_snapshot_id,
            snapshots_to_persist,
            cancel_rx,
            ready_tx,
            active_guard,
        )
        .await;
        return;
    }

    let messages = prompt.render_messages(&reading, &request.message);
    let resolved = match router.resolve_for_call(
        Some(ModelMode::Conversation),
        active_conversation_model.as_deref(),
    ) {
        Ok(r) => r,
        Err(err) => {
            let _ = ready_tx.send(Err(CoordinatorError::Reply(err)));
            return;
        }
    };
    let provider = resolved.provider;

    let Some(stream_res) = await_pre_begin(
        provider.stream_chat(ModelChatRequest {
            model: active_conversation_model.clone(),
            messages,
            num_ctx,
            max_completion_tokens: Some(2_000),
            run_id: Some(daily_writer_run_id()),
            scripted_hint: Some(ScriptedChatHint {
                message: request.message.clone(),
                reading: reading.clone(),
                prompt_name: Some(prompt.name.clone()),
            }),
            scripted_override: request.scripted_override,
        }),
        &mut ready_tx,
        &mut cancel_rx,
    )
    .await
    else {
        return;
    };
    let mut model_stream = match stream_res.map_err(CoordinatorError::Reply) {
        Ok(stream) => stream,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let uses_prompt = provider.uses_prompt_template();
    let prompt_version = uses_prompt.then(|| prompt.version());
    let prompt_digest = uses_prompt.then(|| prompt.full_digest.clone());
    let initial_model = match active_conversation_model {
        Some(model) => model,
        None => {
            let Some(status) =
                await_pre_begin(provider.status(), &mut ready_tx, &mut cancel_rx).await
            else {
                return;
            };
            status.model.unwrap_or_else(|| "unknown".to_owned())
        }
    };

    let what_it_read = WhatItRead {
        sources: domain_sources.clone(),
        reason,
        trigger,
        model: initial_model,
        prompt_version: prompt_version.clone(),
        total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
        dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
        locality: resolved.locality,
        provider: resolved.provider_label,
        sku: resolved.sku,
    };

    // Final check before committing the turn to storage: if the caller dropped
    // or cancelled before `begin_turn`, exit cleanly without persisting.
    if ready_tx.is_closed() || *cancel_rx.borrow() != CancelMode::Running {
        return;
    }

    let began = match repo
        .begin_turn(NewTurn {
            id: request.turn_id.clone(),
            thread_id: request.thread_id.clone(),
            initiator: request.initiator,
            user_message: request.message,
            document_title: Some(request.document_title),
            document_snapshot_id: doc_snapshot_id.clone(),
            draft_snapshot_id: draft_snapshot_id.clone(),
            continued_against_current_draft,
            selection,
            added_documents: added_docs,
            what_it_read: what_it_read.clone(),
            prompt_digest: prompt_digest.clone(),
            snapshots: snapshots_to_persist,
        })
        .await
        .map_err(map_store_err)
    {
        Ok(began) => began,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let (sse_tx, sse_rx) = mpsc::channel(64);
    let started_event = ThreadTurnEvent::Started(ThreadTurnStarted {
        turn_id: began.id.clone(),
        sequence: began.sequence,
        continued_against_current_draft,
        sources: domain_sources,
    });
    let _ = sse_tx.send(started_event).await;
    // Hand the SSE receiver back to the handler; if the client disconnected
    // while `begin_turn` ran, keep finishing the turn in the background.
    let _ = ready_tx.send(Ok(ThreadTurnStream::from_receiver(sse_rx)));

    let thread_id = request.thread_id;
    let turn_id = began.id;
    let mut reply = String::new();
    let mut final_what_it_read = what_it_read;

    // Handle any cancellation that arrived while `begin_turn` was in flight.
    let initial_cancel = *cancel_rx.borrow_and_update();
    if initial_cancel != CancelMode::Running {
        drop(model_stream);
        if initial_cancel == CancelMode::Stop
            && let Ok(finished) = repo
                .finish_turn(TurnCompletion {
                    thread_id,
                    turn_id,
                    assistant_reply: reply,
                    status: TurnStatus::Stopped,
                    error_code: None,
                    what_it_read: final_what_it_read,
                    prompt_digest,
                    metrics: None,
                    cost_usd: None,
                    document_snapshot_id: doc_snapshot_id,
                    draft_snapshot_id,
                })
                .await
        {
            let _ = sse_tx
                .send(ThreadTurnEvent::Done {
                    turn: Box::new(finished),
                    unread: false,
                })
                .await;
        }
        active_guard.release_now();
        return;
    }

    loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                let mode = if changed.is_ok() {
                    *cancel_rx.borrow()
                } else {
                    CancelMode::Delete
                };
                drop(model_stream);
                if mode == CancelMode::Stop
                    && let Ok(finished) = repo
                        .finish_turn(TurnCompletion {
                            thread_id: thread_id.clone(),
                            turn_id: turn_id.clone(),
                            assistant_reply: reply,
                            status: TurnStatus::Stopped,
                            error_code: None,
                            what_it_read: final_what_it_read,
                            prompt_digest,
                            metrics: None,
                            cost_usd: None,
                            document_snapshot_id: doc_snapshot_id,
                            draft_snapshot_id,
                        })
                        .await
                {
                    let _ = sse_tx
                        .send(ThreadTurnEvent::Done {
                            turn: Box::new(finished),
                            unread: false,
                        })
                        .await;
                }
                break;
            }
            event = model_stream.recv() => match event {
                Some(ModelStreamEvent::Delta(chunk)) => {
                    reply.push_str(&chunk);
                    // Ignore send errors: disconnecting SSE does NOT stop generation.
                    let _ = sse_tx.send(ThreadTurnEvent::Delta(chunk)).await;
                }
                Some(ModelStreamEvent::Done { model, metrics }) => {
                    final_what_it_read.model = model;
                    let cost_usd = metrics.as_ref().and_then(|m| m.cost_usd);
                    let domain_metrics = metrics.map(to_domain_metrics);
                    match repo
                        .finish_turn(TurnCompletion {
                            thread_id: thread_id.clone(),
                            turn_id: turn_id.clone(),
                            assistant_reply: reply,
                            status: TurnStatus::Completed,
                            error_code: None,
                            what_it_read: final_what_it_read,
                            prompt_digest,
                            metrics: domain_metrics,
                            cost_usd,
                            document_snapshot_id: doc_snapshot_id,
                            draft_snapshot_id,
                        })
                        .await
                    {
                        Ok(finished) => {
                            let _ = events_tx.send(WorkspaceAgentEvent::ThreadActivity {
                                thread_id: thread_id.clone(),
                                document_id: thread.document_id.clone(),
                                unread: true,
                                status: TurnStatus::Completed,
                            });
                            let _ = sse_tx
                                .send(ThreadTurnEvent::Done {
                                    turn: Box::new(finished),
                                    unread: true,
                                })
                                .await;
                        }
                        Err(_) => {
                            let _ = sse_tx
                                .send(ThreadTurnEvent::Error(ReplyError {
                                    kind: ReplyErrorKind::UpstreamFailed,
                                    detail: "The reply finished but could not be saved."
                                        .to_owned(),
                                }))
                                .await;
                        }
                    }
                    break;
                }
                Some(ModelStreamEvent::Error(err)) => {
                    let code = map_reply_error_code(err.kind);
                    let _ = repo
                        .finish_turn(TurnCompletion {
                            thread_id: thread_id.clone(),
                            turn_id: turn_id.clone(),
                            assistant_reply: reply,
                            status: TurnStatus::Failed,
                            error_code: Some(code),
                            what_it_read: final_what_it_read,
                            prompt_digest,
                            metrics: None,
                            cost_usd: None,
                            document_snapshot_id: doc_snapshot_id,
                            draft_snapshot_id,
                        })
                        .await;
                    let _ = sse_tx.send(ThreadTurnEvent::Error(err)).await;
                    break;
                }
                None => {
                    let err = ReplyError {
                        kind: ReplyErrorKind::UpstreamFailed,
                        detail: "The pair writer ended the stream before finishing."
                            .to_owned(),
                    };
                    let _ = repo
                        .finish_turn(TurnCompletion {
                            thread_id: thread_id.clone(),
                            turn_id: turn_id.clone(),
                            assistant_reply: reply,
                            status: TurnStatus::Failed,
                            error_code: Some(AuditErrorCode::UpstreamFailed),
                            what_it_read: final_what_it_read,
                            prompt_digest,
                            metrics: None,
                            cost_usd: None,
                            document_snapshot_id: doc_snapshot_id,
                            draft_snapshot_id,
                        })
                        .await;
                    let _ = sse_tx.send(ThreadTurnEvent::Error(err)).await;
                    break;
                }
            }
        }
    }

    active_guard.release_now();
}

struct AbVariantCompleted {
    reply: String,
    model: String,
    locality: ModelLocality,
    provider_label: String,
    sku: Option<String>,
    prompt_version: Option<String>,
    prompt_digest: Option<String>,
    metrics: Option<DomainReplyMetrics>,
    cost_usd: Option<f64>,
}

enum AbVariantRunResult {
    Completed(Box<AbVariantCompleted>),
    Cancelled(CancelMode),
    Failed(ReplyError),
}

#[allow(clippy::too_many_arguments)]
async fn run_one_ab_variant(
    router: &ProviderRouter,
    prompts: &Arc<PromptRegistry>,
    variant: &AbVariant,
    variant_locality: Option<ModelLocality>,
    run_id: &str,
    slot: AbSlot,
    reading: &AssembledReading,
    request_message: &str,
    num_ctx: u32,
    sse_tx: &mpsc::Sender<ThreadTurnEvent>,
    cancel_rx: &mut watch::Receiver<CancelMode>,
) -> AbVariantRunResult {
    let initial_cancel = *cancel_rx.borrow_and_update();
    if initial_cancel != CancelMode::Running {
        return AbVariantRunResult::Cancelled(initial_cancel);
    }

    let resolved =
        match router.resolve_for_call_with_hint(None, Some(&variant.model), variant_locality) {
            Ok(r) => r,
            Err(err) => return AbVariantRunResult::Failed(err),
        };
    let provider = resolved.provider;

    let tpl = prompts.resolve_conversation(&variant.prompt_name);
    let messages = tpl.render_messages(reading, request_message);
    let started = Instant::now();

    let stream_fut = provider.stream_chat(ModelChatRequest {
        model: Some(variant.model.clone()),
        messages,
        num_ctx,
        max_completion_tokens: Some(2_000),
        run_id: Some(run_id.to_owned()),
        scripted_hint: Some(ScriptedChatHint {
            message: request_message.to_owned(),
            reading: reading.clone(),
            prompt_name: Some(tpl.name.clone()),
        }),
        scripted_override: None,
    });

    let stream_res = tokio::select! {
        biased;
        changed = cancel_rx.changed() => {
            let mode = if changed.is_ok() { *cancel_rx.borrow() } else { CancelMode::Delete };
            return AbVariantRunResult::Cancelled(mode);
        }
        res = stream_fut => res,
    };

    let mut model_stream = match stream_res {
        Ok(stream) => stream,
        Err(err) => return AbVariantRunResult::Failed(err),
    };

    let mut reply = String::new();
    let mut first_token_ms: Option<u64> = None;

    loop {
        tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                let mode = if changed.is_ok() { *cancel_rx.borrow() } else { CancelMode::Delete };
                drop(model_stream);
                return AbVariantRunResult::Cancelled(mode);
            }
            event = model_stream.recv() => match event {
                Some(ModelStreamEvent::Delta(chunk)) => {
                    if first_token_ms.is_none() && !chunk.is_empty() {
                        first_token_ms = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                    }
                    reply.push_str(&chunk);
                    let _ = sse_tx.send(ThreadTurnEvent::AbDelta { slot, text: chunk }).await;
                }
                Some(ModelStreamEvent::Done { model, metrics }) => {
                    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let cost_usd = metrics.as_ref().and_then(|m| m.cost_usd);
                    let merged_metrics = match metrics {
                        Some(m) => DomainReplyMetrics {
                            first_token_ms: m.first_token_ms.or(first_token_ms).or(Some(elapsed_ms)),
                            total_ms: m.total_ms.or(Some(elapsed_ms)),
                            load_ms: m.load_ms,
                            prompt_eval_ms: m.prompt_eval_ms,
                            eval_ms: m.eval_ms,
                            prompt_tokens: m.prompt_tokens,
                            output_tokens: m.output_tokens,
                        },
                        None => DomainReplyMetrics {
                            first_token_ms: first_token_ms.or(Some(elapsed_ms)),
                            total_ms: Some(elapsed_ms),
                            load_ms: None,
                            prompt_eval_ms: None,
                            eval_ms: None,
                            prompt_tokens: None,
                            output_tokens: None,
                        },
                    };
                    let uses_prompt = provider.uses_prompt_template();
                    return AbVariantRunResult::Completed(Box::new(AbVariantCompleted {
                        reply,
                        model,
                        locality: resolved.locality,
                        provider_label: resolved.provider_label,
                        sku: resolved.sku,
                        prompt_version: uses_prompt.then(|| tpl.version()),
                        prompt_digest: uses_prompt.then(|| tpl.full_digest.clone()),
                        metrics: Some(merged_metrics),
                        cost_usd,
                    }));
                }
                Some(ModelStreamEvent::Error(err)) => {
                    return AbVariantRunResult::Failed(err);
                }
                None => {
                    return AbVariantRunResult::Failed(ReplyError {
                        kind: ReplyErrorKind::UpstreamFailed,
                        detail: "The pair writer ended the stream before finishing.".to_owned(),
                    });
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_ab_sampled_turn(
    router: ProviderRouter,
    prompts: Arc<PromptRegistry>,
    pending_comparisons: Arc<std::sync::Mutex<HashMap<ThreadId, PendingAbComparisonRecord>>>,
    repo: Arc<dyn AgentStore>,
    request: StartThreadTurnRequest,
    trial: AbTrialConfig,
    reading: AssembledReading,
    num_ctx: u32,
    domain_sources: Vec<DomainReadSource>,
    trigger: TriggerKind,
    reason: String,
    continued_against_current_draft: bool,
    selection: Option<TurnSelection>,
    added_docs: Vec<TurnAddedDocument>,
    doc_snapshot_id: SnapshotId,
    draft_snapshot_id: SnapshotId,
    snapshots_to_persist: Vec<Markdown>,
    mut cancel_rx: watch::Receiver<CancelMode>,
    ready_tx: oneshot::Sender<Result<ThreadTurnStream, CoordinatorError>>,
    mut active_guard: ActiveTurnGuard,
) {
    if ready_tx.is_closed() || *cancel_rx.borrow() != CancelMode::Running {
        return;
    }

    // Neutral placeholder WhatItRead while blind comparison is pending;
    // replaced with the chosen variant's WhatItRead when the writer chooses.
    let pending_what_it_read = WhatItRead {
        sources: domain_sources.clone(),
        reason: reason.clone(),
        trigger,
        model: "pending-ab-choice".to_owned(),
        prompt_version: None,
        total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
        dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
        locality: ModelLocality::Local,
        provider: router.local.provider_name().unwrap_or("ollama").to_owned(),
        sku: None,
    };

    let began = match repo
        .begin_turn(NewTurn {
            id: request.turn_id.clone(),
            thread_id: request.thread_id.clone(),
            initiator: request.initiator,
            user_message: request.message.clone(),
            document_title: Some(request.document_title),
            document_snapshot_id: doc_snapshot_id.clone(),
            draft_snapshot_id: draft_snapshot_id.clone(),
            continued_against_current_draft,
            selection,
            added_documents: added_docs,
            what_it_read: pending_what_it_read.clone(),
            prompt_digest: None,
            snapshots: snapshots_to_persist,
        })
        .await
        .map_err(map_store_err)
    {
        Ok(began) => began,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let (sse_tx, sse_rx) = mpsc::channel(64);
    let started_event = ThreadTurnEvent::Started(ThreadTurnStarted {
        turn_id: began.id.clone(),
        sequence: began.sequence,
        continued_against_current_draft,
        sources: domain_sources.clone(),
    });
    let _ = sse_tx.send(started_event).await;
    let _ = ready_tx.send(Ok(ThreadTurnStream::from_receiver(sse_rx)));

    let thread_id = request.thread_id;
    let turn_id = began.id;
    let ab_run_id = format!("writer-ab-{}", trial.trial_id);

    // Randomize which side is Option A vs Option B.
    let slot_a_is_baseline = random_bool();
    let ((variant_a, loc_a_hint), (variant_b, loc_b_hint)) = if slot_a_is_baseline {
        (
            (&trial.baseline, trial.baseline_locality),
            (&trial.challenger, trial.challenger_locality),
        )
    } else {
        (
            (&trial.challenger, trial.challenger_locality),
            (&trial.baseline, trial.baseline_locality),
        )
    };

    // Run Option A, then Option B sequentially.
    let res_a = run_one_ab_variant(
        &router,
        &prompts,
        variant_a,
        loc_a_hint,
        &ab_run_id,
        AbSlot::A,
        &reading,
        &request.message,
        num_ctx,
        &sse_tx,
        &mut cancel_rx,
    )
    .await;

    let (reply_a, model_a, loc_a, prov_a, sku_a, prompt_ver_a, prompt_dig_a, metrics_a, cost_usd_a) =
        match res_a {
            AbVariantRunResult::Completed(completed) => (
                completed.reply,
                completed.model,
                completed.locality,
                completed.provider_label,
                completed.sku,
                completed.prompt_version,
                completed.prompt_digest,
                completed.metrics,
                completed.cost_usd,
            ),
            AbVariantRunResult::Cancelled(mode) => {
                if mode == CancelMode::Stop
                    && let Ok(finished) = repo
                        .finish_turn(TurnCompletion {
                            thread_id,
                            turn_id,
                            assistant_reply: String::new(),
                            status: TurnStatus::Stopped,
                            error_code: None,
                            what_it_read: pending_what_it_read,
                            prompt_digest: None,
                            metrics: None,
                            cost_usd: None,
                            document_snapshot_id: doc_snapshot_id,
                            draft_snapshot_id,
                        })
                        .await
                {
                    let _ = sse_tx
                        .send(ThreadTurnEvent::Done {
                            turn: Box::new(finished),
                            unread: false,
                        })
                        .await;
                }
                active_guard.release_now();
                return;
            }
            AbVariantRunResult::Failed(err) => {
                let code = map_reply_error_code(err.kind);
                let _ = repo
                    .finish_turn(TurnCompletion {
                        thread_id,
                        turn_id,
                        assistant_reply: String::new(),
                        status: TurnStatus::Failed,
                        error_code: Some(code),
                        what_it_read: pending_what_it_read,
                        prompt_digest: None,
                        metrics: None,
                        cost_usd: None,
                        document_snapshot_id: doc_snapshot_id,
                        draft_snapshot_id,
                    })
                    .await;
                let _ = sse_tx.send(ThreadTurnEvent::Error(err)).await;
                active_guard.release_now();
                return;
            }
        };

    let res_b = run_one_ab_variant(
        &router,
        &prompts,
        variant_b,
        loc_b_hint,
        &ab_run_id,
        AbSlot::B,
        &reading,
        &request.message,
        num_ctx,
        &sse_tx,
        &mut cancel_rx,
    )
    .await;

    let (reply_b, model_b, loc_b, prov_b, sku_b, prompt_ver_b, prompt_dig_b, metrics_b, cost_usd_b) =
        match res_b {
            AbVariantRunResult::Completed(completed) => (
                completed.reply,
                completed.model,
                completed.locality,
                completed.provider_label,
                completed.sku,
                completed.prompt_version,
                completed.prompt_digest,
                completed.metrics,
                completed.cost_usd,
            ),
            AbVariantRunResult::Cancelled(mode) => {
                if mode == CancelMode::Stop
                    && let Ok(finished) = repo
                        .finish_turn(TurnCompletion {
                            thread_id,
                            turn_id,
                            assistant_reply: String::new(),
                            status: TurnStatus::Stopped,
                            error_code: None,
                            what_it_read: pending_what_it_read,
                            prompt_digest: None,
                            metrics: None,
                            cost_usd: None,
                            document_snapshot_id: doc_snapshot_id,
                            draft_snapshot_id,
                        })
                        .await
                {
                    let _ = sse_tx
                        .send(ThreadTurnEvent::Done {
                            turn: Box::new(finished),
                            unread: false,
                        })
                        .await;
                }
                active_guard.release_now();
                return;
            }
            AbVariantRunResult::Failed(err) => {
                let code = map_reply_error_code(err.kind);
                let _ = repo
                    .finish_turn(TurnCompletion {
                        thread_id,
                        turn_id,
                        assistant_reply: String::new(),
                        status: TurnStatus::Failed,
                        error_code: Some(code),
                        what_it_read: pending_what_it_read,
                        prompt_digest: None,
                        metrics: None,
                        cost_usd: None,
                        document_snapshot_id: doc_snapshot_id,
                        draft_snapshot_id,
                    })
                    .await;
                let _ = sse_tx.send(ThreadTurnEvent::Error(err)).await;
                active_guard.release_now();
                return;
            }
        };

    let what_it_read_a = WhatItRead {
        sources: domain_sources.clone(),
        reason: reason.clone(),
        trigger,
        model: model_a,
        prompt_version: prompt_ver_a,
        total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
        dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
        locality: loc_a,
        provider: prov_a,
        sku: sku_a,
    };
    let what_it_read_b = WhatItRead {
        sources: domain_sources,
        reason,
        trigger,
        model: model_b,
        prompt_version: prompt_ver_b,
        total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
        dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
        locality: loc_b,
        provider: prov_b,
        sku: sku_b,
    };

    let any_cloud_variant = loc_a == ModelLocality::Cloud || loc_b == ModelLocality::Cloud;
    let final_cancel = *cancel_rx.borrow_and_update();
    if final_cancel != CancelMode::Running || (any_cloud_variant && !router.has_active_consent()) {
        if (final_cancel == CancelMode::Stop || any_cloud_variant)
            && let Ok(finished) = repo
                .finish_turn(TurnCompletion {
                    thread_id,
                    turn_id,
                    assistant_reply: String::new(),
                    status: TurnStatus::Stopped,
                    error_code: None,
                    what_it_read: pending_what_it_read,
                    prompt_digest: None,
                    metrics: None,
                    cost_usd: None,
                    document_snapshot_id: doc_snapshot_id,
                    draft_snapshot_id,
                })
                .await
        {
            let _ = sse_tx
                .send(ThreadTurnEvent::Done {
                    turn: Box::new(finished),
                    unread: false,
                })
                .await;
        }
        active_guard.release_now();
        return;
    }

    let record = PendingAbComparisonRecord {
        comparison_id: random_uuid_v4(),
        trial_id: Some(trial.trial_id),
        thread_id: thread_id.clone(),
        turn_id,
        slot_a_is_baseline,
        baseline: trial.baseline,
        challenger: trial.challenger,
        reply_a,
        reply_b,
        pending_what_it_read,
        what_it_read_a,
        what_it_read_b,
        prompt_digest_a: prompt_dig_a,
        prompt_digest_b: prompt_dig_b,
        metrics_a,
        metrics_b,
        cost_usd_a,
        cost_usd_b,
        document_snapshot_id: doc_snapshot_id,
        draft_snapshot_id,
    };
    let blind_view = record.blind_view();
    {
        let mut map = pending_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(thread_id, record);
    }
    let _ = sse_tx.send(ThreadTurnEvent::AbReady(blind_view)).await;
    active_guard.release_now();
}

#[allow(clippy::too_many_arguments)]
async fn run_document_review_task(
    review_id: u64,
    start_deletion_seq: u64,
    router: ProviderRouter,
    prompts: Arc<PromptRegistry>,
    default_pause_model: Option<String>,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    prompt_settings: Arc<std::sync::RwLock<PromptSettings>>,
    ab_trial: Arc<std::sync::RwLock<Option<AbTrialConfig>>>,
    pending_review_comparisons: Arc<
        std::sync::Mutex<HashMap<ItemId, PendingReviewAbComparisonRecord>>,
    >,
    settings_lock: Arc<tokio::sync::Mutex<()>>,
    power_monitor: Arc<dyn PowerMonitor>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    active_review: Arc<std::sync::Mutex<Option<ActiveReview>>>,
    doc_deletion_seq: Arc<std::sync::Mutex<HashMap<ItemId, u64>>>,
    pause_state: Arc<std::sync::RwLock<PauseState>>,
    rate_state: Arc<std::sync::Mutex<ReviewRateState>>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    repo: Arc<dyn AgentStore>,
    request: StartDocumentReviewRequest,
    tx: mpsc::Sender<DocumentReviewEvent>,
) {
    let is_doc_deleted = || {
        doc_deletion_seq
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&request.document_id)
            .copied()
            .unwrap_or(0)
            != start_deletion_seq
    };
    let send_done = |tx: &mpsc::Sender<DocumentReviewEvent>,
                     status: DocumentReviewDoneStatus,
                     findings_count: usize| {
        let tx = tx.clone();
        async move {
            let _ = tx
                .send(DocumentReviewEvent::Done {
                    status,
                    findings_count,
                })
                .await;
        }
    };

    let active_pause_model = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pause_review
        .clone();
    let review_locality =
        router.mode_locality(ModelMode::PauseReview, active_pause_model.as_deref());
    // Fail closed with zero outbound proxy traffic when cloud consent is absent/withdrawn.
    if review_locality == ModelLocality::Cloud
        && let Err(err) =
            router.resolve_for_call(Some(ModelMode::PauseReview), active_pause_model.as_deref())
    {
        let _ = tx.send(DocumentReviewEvent::Error(err)).await;
        return;
    }

    // 1. Check Pause & OS power / low-battery auto-pause before any model work.
    let pause = *pause_state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let raw_power = power_monitor.read().await;
    let duty_limited = if review_locality == ModelLocality::Cloud {
        false
    } else {
        let mut rate = rate_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rate.is_battery_duty_limited(Instant::now())
    };
    let policy = raw_power.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited);
    if !policy.background_allowed {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            "skipping pause review: paused or low-battery auto-pause active"
        );
        send_done(&tx, DocumentReviewDoneStatus::Paused, 0).await;
        return;
    }

    // 2. Stop local review while a local chat reply streams (ADR 0012 / ADR 0013).
    //    Cloud reviews do not contend with local Ollama's GPU permit (ADR 0017).
    let local_chat_streaming = review_locality == ModelLocality::Local
        && active_turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|t| t.uses_local);
    if local_chat_streaming {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            "preempting pause review: local chat reply is streaming"
        );
        send_done(&tx, DocumentReviewDoneStatus::Preempted, 0).await;
        return;
    }

    // 3. Enforce local battery 10% GPU duty-cycle cap (local only) and per-document period cap.
    if review_locality == ModelLocality::Local && policy.duty_cycle_limited {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            "skipping pause review: battery duty-cycle cap reached"
        );
        send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
        return;
    }
    let doc_rate_limited = rate_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_doc_rate_limited(&request.document_id, Instant::now());
    if doc_rate_limited {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            "skipping pause review: per-document period cap reached"
        );
        send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
        return;
    }

    // 4. Zero-cost structural quietness gates before any model call.
    let shape = detect_document_shape(request.content.as_str());
    let requested_agents: Vec<BackgroundAgent> = match request.agents.as_ref() {
        Some(list) if !list.is_empty() => list.clone(),
        _ => BackgroundAgent::PAUSE_AGENTS.to_vec(),
    };
    let active_agents: Vec<BackgroundAgent> = requested_agents
        .into_iter()
        .filter(|agent| pause_quietness_skip_reason(&shape, *agent, true).is_none())
        .collect();
    if active_agents.is_empty() {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            word_count = shape.word_count,
            technical_nonfiction = shape.is_technical_nonfiction,
            "skipping pause review: quietness gate silenced all agents"
        );
        send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
        return;
    }

    // 5. Build target passages (explicitly submitted or derived from document blocks).
    let doc_blocks = split_document_blocks(request.content.as_str());
    let scene_for_passage =
        |content_hash: &str, quote: Option<&str>, passage_index: Option<u32>| -> usize {
            if let Some(block) = doc_blocks.iter().find(|b| b.content_hash == content_hash) {
                return block.scene_index;
            }
            if let Some(q) = quote.filter(|q| !q.is_empty())
                && let Some(block) = doc_blocks.iter().find(|b| b.plain_text.contains(q))
            {
                return block.scene_index;
            }
            if let Some(idx) = passage_index {
                return doc_blocks
                    .iter()
                    .rev()
                    .find(|b| b.index <= idx)
                    .map_or(0, |b| b.scene_index);
            }
            0
        };
    let passages: Vec<DocumentReviewPassageInput> = if request.passages.is_empty() {
        doc_blocks
            .iter()
            .map(|b| DocumentReviewPassageInput {
                passage_id: format!("block-{}", b.index),
                index: b.index,
                block_kind: b.block_kind,
                text: b.plain_text.clone(),
                content_hash: b.content_hash.clone(),
            })
            .collect()
    } else {
        request.passages.clone()
    };
    if passages.is_empty() {
        send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
        return;
    }

    let doc_passage_hashes: Vec<String> =
        doc_blocks.iter().map(|b| b.content_hash.clone()).collect();
    {
        let mut map = pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = map
            .get(&request.document_id)
            .is_some_and(|record| record.document_passage_hashes != doc_passage_hashes);
        if stale {
            map.remove(&request.document_id);
        }
    }

    let active_passage_hashes: Vec<String> = match request.active_passage_hashes.clone() {
        Some(hashes) if !hashes.is_empty() => hashes,
        _ => {
            let mut hashes: Vec<String> =
                doc_blocks.iter().map(|b| b.content_hash.clone()).collect();
            for p in &passages {
                if !hashes.contains(&p.content_hash) {
                    hashes.push(p.content_hash.clone());
                }
            }
            hashes
        }
    };

    // 6. Check opt-in PauseReview A/B trial sampling and skip unchanged
    //    passages whose (documentId, passageContentHash, agent, promptVersion)
    //    is already persisted (ADR 0013 / ADR 0014) — zero model calls.
    let pause_prompt_name = prompt_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pause_review
        .clone();
    let prompt_template = prompts.resolve_pause_review(&pause_prompt_name);
    let prompt_version = prompt_template.version();
    let active_models_now = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let sampled_pause_trial: Option<AbTrialConfig> = {
        let current = ab_trial
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match current {
            Some(trial) if trial.active && trial.mode == AbTrialMode::PauseReview => {
                let now = utc_rfc3339_now();
                let variant_prompt_matches = |v: &AbVariant| -> bool {
                    prompts.get(&v.prompt_name).is_some_and(|e| {
                        e.mode == PromptMode::PauseReview && e.template.digest == v.prompt_digest
                    })
                };
                let baseline_model_matches =
                    active_models_now
                        .pause_review
                        .as_deref()
                        .is_some_and(|active| {
                            model_matches(active, &trial.baseline.model)
                                || model_matches(&trial.baseline.model, active)
                        });
                let baseline_prompt_matches = prompt_template.name == trial.baseline.prompt_name
                    && prompt_template.digest == trial.baseline.prompt_digest;
                let decision = if !variant_prompt_matches(&trial.baseline)
                    || !variant_prompt_matches(&trial.challenger)
                {
                    SampleDecision::Expired(AbTrialEndedReason::Stopped)
                } else if !baseline_model_matches || !baseline_prompt_matches {
                    SampleDecision::Expired(AbTrialEndedReason::BaselineChanged)
                } else {
                    evaluate_trial_sampling(&trial, &now)
                };
                match decision {
                    SampleDecision::Sample => Some(trial),
                    SampleDecision::Skip => None,
                    SampleDecision::Expired(reason) => {
                        let _guard = settings_lock.lock().await;
                        let should_expire = {
                            let mut guard = ab_trial
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(ref mut cur) = *guard
                                && cur.trial_id == trial.trial_id
                                && cur.active
                            {
                                cur.active = false;
                                cur.ended_reason = Some(reason);
                                cur.ended_at = Some(now.clone());
                                true
                            } else {
                                false
                            }
                        };
                        if should_expire {
                            let _ = events_tx
                                .send(WorkspaceAgentEvent::AbTrialChanged { active: false });
                            expire_ab_trial_in_store(&repo, trial.trial_id, reason, now).await;
                        }
                        None
                    }
                }
            }
            _ => None,
        }
    };

    let (unreviewed_passages, unreviewed_agents) = if sampled_pause_trial.is_some() {
        // Sampled A/B pause reviews run both candidate variants on the submitted
        // passages even if the baseline prompt previously cached reviewed hashes.
        (passages.clone(), active_agents.clone())
    } else {
        let existing_reviewed = match repo.reviewed_hashes(request.document_id.clone()).await {
            Ok(list) => list,
            Err(_) => {
                let _ = tx
                    .send(DocumentReviewEvent::Error(ReplyError {
                        kind: ReplyErrorKind::UpstreamFailed,
                        detail: "Could not read reviewed passage hashes.".to_owned(),
                    }))
                    .await;
                return;
            }
        };
        let reviewed_set: HashSet<(&str, BackgroundAgent, &str)> = existing_reviewed
            .iter()
            .map(|h| {
                (
                    h.passage_content_hash.as_str(),
                    h.agent,
                    h.prompt_version.as_str(),
                )
            })
            .collect();

        let unreviewed_p: Vec<DocumentReviewPassageInput> = passages
            .iter()
            .filter(|p| {
                active_agents.iter().any(|agent| {
                    !reviewed_set.contains(&(
                        p.content_hash.as_str(),
                        *agent,
                        prompt_version.as_str(),
                    ))
                })
            })
            .cloned()
            .collect();

        if unreviewed_p.is_empty() {
            tracing::debug!(
                document_id = request.document_id.as_str(),
                "skipping pause review: all requested passages already reviewed"
            );
            send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
            return;
        }

        let unreviewed_a: Vec<BackgroundAgent> = active_agents
            .iter()
            .copied()
            .filter(|agent| {
                unreviewed_p.iter().any(|p| {
                    !reviewed_set.contains(&(
                        p.content_hash.as_str(),
                        *agent,
                        prompt_version.as_str(),
                    ))
                })
            })
            .collect();
        (unreviewed_p, unreviewed_a)
    };

    // 7. Register active review for preemption / Pause / edit-inside / delete
    //    cancellation and acquire the single GPU execution permit.
    let (needs_local_gpu, review_uses_cloud) = if let Some(ref trial) = sampled_pause_trial {
        let base_cloud = router.is_cloud_variant(&trial.baseline.model, trial.baseline_locality);
        let chal_cloud =
            router.is_cloud_variant(&trial.challenger.model, trial.challenger_locality);
        (!base_cloud || !chal_cloud, base_cloud || chal_cloud)
    } else {
        (
            review_locality == ModelLocality::Local,
            review_locality == ModelLocality::Cloud,
        )
    };

    let required_block_hashes = reviewed_block_requirements(&doc_blocks, &unreviewed_passages);
    let (cancel_tx, mut cancel_rx) = watch::channel(ReviewCancelReason::Running);
    let review_done = Arc::new(Notify::new());
    {
        let mut slot = active_review
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = slot.take() {
            let _ = prev.cancel_tx.send(ReviewCancelReason::PreemptedByChat);
        }
        *slot = Some(ActiveReview {
            id: review_id,
            document_id: request.document_id.clone(),
            uses_local: needs_local_gpu,
            uses_cloud: review_uses_cloud,
            required_block_hashes,
            cancel_tx,
            done: Arc::clone(&review_done),
        });
    }
    let mut review_guard = ActiveReviewGuard {
        id: review_id,
        slot: Arc::clone(&active_review),
        done: review_done,
        released: false,
    };

    // Re-check delete, consent, local chat turn, and Pause after registration
    // to close any check-then-register race.
    if is_doc_deleted() {
        send_done(&tx, DocumentReviewDoneStatus::Preempted, 0).await;
        return;
    }
    if review_uses_cloud && !router.has_active_consent() {
        let _ = tx
            .send(DocumentReviewEvent::Error(ReplyError {
                kind: ReplyErrorKind::ConsentRequired,
                detail: CONSENT_REQUIRED_DETAIL.to_owned(),
            }))
            .await;
        return;
    }
    let local_chat_active_now = needs_local_gpu
        && active_turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|t| t.uses_local);
    if local_chat_active_now {
        send_done(&tx, DocumentReviewDoneStatus::Preempted, 0).await;
        return;
    }
    let paused_now = pause_state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .paused;
    if paused_now {
        send_done(&tx, DocumentReviewDoneStatus::Paused, 0).await;
        return;
    }

    let permit = if needs_local_gpu {
        let acquired = tokio::select! {
            biased;
            () = tx.closed() => return,
            _ = cancel_rx.changed() => {
                let status = cancel_to_done_status(*cancel_rx.borrow());
                send_done(&tx, status, 0).await;
                return;
            }
            res = gpu_permit.acquire_owned() => match res {
                Ok(permit) => permit,
                Err(_) => {
                    send_done(&tx, DocumentReviewDoneStatus::Preempted, 0).await;
                    return;
                }
            }
        };
        Some(acquired)
    } else {
        None
    };

    // 8. Run provider (local or cloud) under cancellation.
    //    Only local reviews charge Ollama's 10% battery GPU duty-cycle budget.
    let on_battery = needs_local_gpu && raw_power.source == PowerSource::Battery;
    let snapshot_id = sha256_snapshot_id(request.content.as_str().as_bytes());
    let doc_words = u32::try_from(count_words(request.content.as_str())).unwrap_or(u32::MAX);
    let scope_phrase = if unreviewed_passages.len() == 1 {
        "1 changed paragraph".to_owned()
    } else {
        format!("{} changed paragraphs", unreviewed_passages.len())
    };
    let default_p_model = default_pause_model
        .as_deref()
        .unwrap_or("scripted-pair-writer");

    let mut rate_guard = ReviewRateGuard {
        rate_state: Arc::clone(&rate_state),
        document_id: request.document_id.clone(),
        started: Instant::now(),
        on_battery,
        recorded: false,
    };

    if let Some(trial) = sampled_pause_trial {
        let slot_a_is_baseline = random_bool();
        let ((variant_a, loc_a_hint), (variant_b, loc_b_hint)) = if slot_a_is_baseline {
            (
                (&trial.baseline, trial.baseline_locality),
                (&trial.challenger, trial.challenger_locality),
            )
        } else {
            (
                (&trial.challenger, trial.challenger_locality),
                (&trial.baseline, trial.baseline_locality),
            )
        };
        let ab_run_id = format!("writer-ab-{}", trial.trial_id);

        let start_a = Instant::now();
        let pass_a = run_one_pause_review_pass(
            &router,
            &prompts,
            None,
            Some(variant_a.model.clone()),
            loc_a_hint,
            default_p_model,
            &variant_a.prompt_name,
            Some(ab_run_id.clone()),
            &request,
            &passages,
            &unreviewed_passages,
            &unreviewed_agents,
            &doc_blocks,
            &snapshot_id,
            doc_words,
            &scope_phrase,
            &tx,
            &mut cancel_rx,
        )
        .await;
        let (cands_a, metrics_a, _model_a, pv_a) = match pass_a {
            PausePassOutcome::Completed(res) => res,
            PausePassOutcome::Cancelled(status) => {
                send_done(&tx, status, 0).await;
                return;
            }
            PausePassOutcome::ClientClosed => return,
            PausePassOutcome::Failed(err) => {
                let _ = tx.send(DocumentReviewEvent::Error(err)).await;
                return;
            }
        };
        let total_ms_a = metrics_a
            .as_ref()
            .and_then(|m| m.total_ms)
            .or_else(|| Some(u64::try_from(start_a.elapsed().as_millis()).unwrap_or(u64::MAX)));

        let start_b = Instant::now();
        let pass_b = run_one_pause_review_pass(
            &router,
            &prompts,
            None,
            Some(variant_b.model.clone()),
            loc_b_hint,
            default_p_model,
            &variant_b.prompt_name,
            Some(ab_run_id),
            &request,
            &passages,
            &unreviewed_passages,
            &unreviewed_agents,
            &doc_blocks,
            &snapshot_id,
            doc_words,
            &scope_phrase,
            &tx,
            &mut cancel_rx,
        )
        .await;
        let (cands_b, metrics_b, _model_b, pv_b) = match pass_b {
            PausePassOutcome::Completed(res) => res,
            PausePassOutcome::Cancelled(status) => {
                send_done(&tx, status, 0).await;
                return;
            }
            PausePassOutcome::ClientClosed => return,
            PausePassOutcome::Failed(err) => {
                let _ = tx.send(DocumentReviewEvent::Error(err)).await;
                return;
            }
        };
        let total_ms_b = metrics_b
            .as_ref()
            .and_then(|m| m.total_ms)
            .or_else(|| Some(u64::try_from(start_b.elapsed().as_millis()).unwrap_or(u64::MAX)));

        let cancel_now = *cancel_rx.borrow_and_update();
        if cancel_now != ReviewCancelReason::Running || is_doc_deleted() {
            send_done(&tx, cancel_to_done_status(cancel_now), 0).await;
            return;
        }
        if review_uses_cloud && !router.has_active_consent() {
            send_done(&tx, DocumentReviewDoneStatus::Paused, 0).await;
            return;
        }

        let dismissals = tokio::select! {
            biased;
            () = tx.closed() => return,
            _ = cancel_rx.changed() => {
                let status = cancel_to_done_status(*cancel_rx.borrow());
                send_done(&tx, status, 0).await;
                return;
            }
            res = repo.list_dismissals(request.document_id.clone()) => res.unwrap_or_default(),
        };
        let dismissed_set: HashSet<(BackgroundAgent, String)> = dismissals
            .into_iter()
            .map(|d| (d.agent, d.quote_sha256))
            .collect();

        let existing_findings = tokio::select! {
            biased;
            () = tx.closed() => return,
            _ = cancel_rx.changed() => {
                let status = cancel_to_done_status(*cancel_rx.borrow());
                send_done(&tx, status, 0).await;
                return;
            }
            res = repo.list_document_findings(request.document_id.clone()) => {
                res.map(|d| d.items).unwrap_or_default()
            }
        };
        let replaced_hashes: Vec<String> = unreviewed_passages
            .iter()
            .map(|p| p.content_hash.clone())
            .collect();
        let mut existing_per_scene: HashMap<usize, usize> = HashMap::new();
        let mut surviving_existing = 0usize;
        for f in &existing_findings {
            let primary_passage = f.passages.first();
            let primary_hash = primary_passage
                .map(|p| p.content_hash.as_str())
                .unwrap_or_default();
            let primary_quote = primary_passage.map(|p| p.quote.as_str());
            let survives = active_passage_hashes.iter().any(|h| h == primary_hash)
                && !(unreviewed_agents.contains(&f.agent)
                    && replaced_hashes.iter().any(|h| h == primary_hash));
            if survives {
                surviving_existing += 1;
                let scene_idx = scene_for_passage(primary_hash, primary_quote, None);
                *existing_per_scene.entry(scene_idx).or_insert(0) += 1;
            }
        }
        let remaining_chapter_budget = MAX_FINDINGS_PER_CHAPTER.saturating_sub(surviving_existing);
        let pairs_a: Vec<(LiveReviewFinding, AuditRecord)> = apply_scene_density_caps(
            cands_a,
            &dismissed_set,
            MAX_PAUSE_FINDINGS_PER_SCENE,
            remaining_chapter_budget,
            &existing_per_scene,
        );
        let pairs_b: Vec<(LiveReviewFinding, AuditRecord)> = apply_scene_density_caps(
            cands_b,
            &dismissed_set,
            MAX_PAUSE_FINDINGS_PER_SCENE,
            remaining_chapter_budget,
            &existing_per_scene,
        );

        let cancel_now = *cancel_rx.borrow();
        if cancel_now != ReviewCancelReason::Running || is_doc_deleted() {
            send_done(&tx, cancel_to_done_status(cancel_now), 0).await;
            return;
        }
        if tx.is_closed() {
            return;
        }

        let findings_a: Vec<FindingWithAudit> = pairs_a
            .into_iter()
            .map(|(live, audit)| FindingWithAudit {
                finding: live.finding,
                audit,
                acted_recorded: false,
            })
            .collect();
        let findings_b: Vec<FindingWithAudit> = pairs_b
            .into_iter()
            .map(|(live, audit)| FindingWithAudit {
                finding: live.finding,
                audit,
                acted_recorded: false,
            })
            .collect();
        let snapshots_a = if findings_a.is_empty() {
            Vec::new()
        } else {
            vec![request.content.clone()]
        };
        let snapshots_b = if findings_b.is_empty() {
            Vec::new()
        } else {
            vec![request.content.clone()]
        };

        let now_ts = utc_rfc3339_now();
        let make_hashes = |pv: &str| -> Vec<ReviewedPassageHash> {
            let mut out = Vec::with_capacity(unreviewed_passages.len() * unreviewed_agents.len());
            for p in &unreviewed_passages {
                for agent in &unreviewed_agents {
                    out.push(ReviewedPassageHash {
                        document_id: request.document_id.clone(),
                        passage_content_hash: p.content_hash.clone(),
                        agent: *agent,
                        prompt_version: pv.to_owned(),
                        reviewed_at: now_ts.clone(),
                    });
                }
            }
            out
        };

        let reviewed_hashes_a = make_hashes(&pv_a);
        let reviewed_hashes_b = make_hashes(&pv_b);
        let comparison_id = random_uuid_v4();
        let record = PendingReviewAbComparisonRecord {
            comparison_id: comparison_id.clone(),
            trial_id: Some(trial.trial_id),
            document_id: request.document_id.clone(),
            mode: AbTrialMode::PauseReview,
            slot_a_is_baseline,
            baseline: trial.baseline,
            challenger: trial.challenger,
            findings_a,
            findings_b,
            snapshots_a,
            snapshots_b,
            replaced_agents: unreviewed_agents,
            replaced_passage_hashes: Some(replaced_hashes),
            active_passage_hashes: Some(active_passage_hashes),
            document_passage_hashes: doc_passage_hashes,
            reviewed_hashes_a,
            reviewed_hashes_b,
            total_ms_a,
            total_ms_b,
        };
        let blind_view = record.blind_view();
        let final_cancel = *cancel_rx.borrow_and_update();
        if final_cancel != ReviewCancelReason::Running || is_doc_deleted() {
            send_done(&tx, cancel_to_done_status(final_cancel), 0).await;
            return;
        }
        if review_uses_cloud && !router.has_active_consent() {
            send_done(&tx, DocumentReviewDoneStatus::Paused, 0).await;
            return;
        }
        {
            let mut map = pending_review_comparisons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(request.document_id.clone(), record);
        }

        rate_guard.record_now();
        drop(permit);
        review_guard.release_now();

        let _ = events_tx.send(WorkspaceAgentEvent::ReviewAbReady {
            document_id: request.document_id.clone(),
            comparison_id,
            mode: AbTrialMode::PauseReview,
        });
        let _ = tx
            .send(DocumentReviewEvent::AbReady(Box::new(blind_view)))
            .await;
        send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
        return;
    }

    let (candidates, metrics, model_name, _pv) = match run_one_pause_review_pass(
        &router,
        &prompts,
        Some(ModelMode::PauseReview),
        active_models_now.pause_review.clone(),
        None,
        default_p_model,
        &pause_prompt_name,
        Some(daily_writer_run_id()),
        &request,
        &passages,
        &unreviewed_passages,
        &unreviewed_agents,
        &doc_blocks,
        &snapshot_id,
        doc_words,
        &scope_phrase,
        &tx,
        &mut cancel_rx,
    )
    .await
    {
        PausePassOutcome::Completed(res) => res,
        PausePassOutcome::Cancelled(status) => {
            send_done(&tx, status, 0).await;
            return;
        }
        PausePassOutcome::ClientClosed => return,
        PausePassOutcome::Failed(err) => {
            let _ = tx.send(DocumentReviewEvent::Error(err)).await;
            return;
        }
    };

    // Cancellation check before reading persistence state for capping.
    let cancel_now = *cancel_rx.borrow();
    if cancel_now != ReviewCancelReason::Running || is_doc_deleted() {
        send_done(&tx, cancel_to_done_status(cancel_now), 0).await;
        return;
    }

    // 9. Apply persisted dismissals and ADR 0011/0013 density caps (3/scene, 6/chapter).
    let dismissals = tokio::select! {
        biased;
        () = tx.closed() => return,
        _ = cancel_rx.changed() => {
            let status = cancel_to_done_status(*cancel_rx.borrow());
            send_done(&tx, status, 0).await;
            return;
        }
        res = repo.list_dismissals(request.document_id.clone()) => res.unwrap_or_default(),
    };
    let dismissed_set: HashSet<(BackgroundAgent, String)> = dismissals
        .into_iter()
        .map(|d| (d.agent, d.quote_sha256))
        .collect();

    let existing_findings = tokio::select! {
        biased;
        () = tx.closed() => return,
        _ = cancel_rx.changed() => {
            let status = cancel_to_done_status(*cancel_rx.borrow());
            send_done(&tx, status, 0).await;
            return;
        }
        res = repo.list_document_findings(request.document_id.clone()) => {
            res.map(|d| d.items).unwrap_or_default()
        }
    };
    let replaced_hashes: Vec<String> = unreviewed_passages
        .iter()
        .map(|p| p.content_hash.clone())
        .collect();
    let mut existing_per_scene: HashMap<usize, usize> = HashMap::new();
    let mut surviving_existing = 0usize;
    for f in &existing_findings {
        let primary_passage = f.passages.first();
        let primary_hash = primary_passage
            .map(|p| p.content_hash.as_str())
            .unwrap_or_default();
        let primary_quote = primary_passage.map(|p| p.quote.as_str());
        let survives = active_passage_hashes.iter().any(|h| h == primary_hash)
            && !(unreviewed_agents.contains(&f.agent)
                && replaced_hashes.iter().any(|h| h == primary_hash));
        if survives {
            surviving_existing += 1;
            let scene_idx = scene_for_passage(primary_hash, primary_quote, None);
            *existing_per_scene.entry(scene_idx).or_insert(0) += 1;
        }
    }
    let remaining_chapter_budget = MAX_FINDINGS_PER_CHAPTER.saturating_sub(surviving_existing);
    let final_pairs: Vec<(LiveReviewFinding, AuditRecord)> = apply_scene_density_caps(
        candidates,
        &dismissed_set,
        MAX_PAUSE_FINDINGS_PER_SCENE,
        remaining_chapter_budget,
        &existing_per_scene,
    );

    // Final cancellation & document-deletion check immediately before committing
    // findings or snapshots to storage.
    let cancel_now = *cancel_rx.borrow();
    if cancel_now != ReviewCancelReason::Running || is_doc_deleted() {
        send_done(&tx, cancel_to_done_status(cancel_now), 0).await;
        return;
    }
    if tx.is_closed() {
        return;
    }

    // 10. Persist findings (pruning superseded snapshots) and record reviewed hashes.
    let findings_with_audit: Vec<FindingWithAudit> = final_pairs
        .iter()
        .map(|(live, audit)| FindingWithAudit {
            finding: live.finding.clone(),
            audit: audit.clone(),
            acted_recorded: false,
        })
        .collect();
    let snapshots = if findings_with_audit.is_empty() {
        Vec::new()
    } else {
        vec![request.content.clone()]
    };

    if repo
        .replace_document_findings(FindingsUpdate {
            document_id: request.document_id.clone(),
            replaced_agents: unreviewed_agents.clone(),
            replaced_passage_hashes: Some(replaced_hashes),
            active_passage_hashes: Some(active_passage_hashes.clone()),
            findings: findings_with_audit,
            snapshots,
        })
        .await
        .is_err()
    {
        let _ = tx
            .send(DocumentReviewEvent::Error(ReplyError {
                kind: ReplyErrorKind::UpstreamFailed,
                detail: "Findings finished but could not be saved.".to_owned(),
            }))
            .await;
        return;
    }

    {
        let mut map = pending_review_comparisons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let superseded = map.get(&request.document_id).is_some_and(|record| {
            record.mode == AbTrialMode::PauseReview
                || record.document_passage_hashes != doc_passage_hashes
        });
        if superseded {
            map.remove(&request.document_id);
        }
    }

    if *cancel_rx.borrow() == ReviewCancelReason::Running && !is_doc_deleted() {
        let now_ts = utc_rfc3339_now();
        let mut hashes_to_record =
            Vec::with_capacity(unreviewed_passages.len() * unreviewed_agents.len());
        for p in &unreviewed_passages {
            for agent in &unreviewed_agents {
                hashes_to_record.push(ReviewedPassageHash {
                    document_id: request.document_id.clone(),
                    passage_content_hash: p.content_hash.clone(),
                    agent: *agent,
                    prompt_version: prompt_version.clone(),
                    reviewed_at: now_ts.clone(),
                });
            }
        }
        let _ = repo
            .record_reviewed_hashes(
                request.document_id.clone(),
                hashes_to_record,
                Some(active_passage_hashes),
            )
            .await;
    }

    // Record GPU time now and release both the GPU permit and active-review slot
    // before streaming SSE events so slow clients do not block subsequent work or
    // document deletion.
    rate_guard.record_now();
    drop(permit);
    review_guard.release_now();

    let cancel_after = *cancel_rx.borrow();
    if cancel_after != ReviewCancelReason::Running || is_doc_deleted() {
        send_done(&tx, cancel_to_done_status(cancel_after), 0).await;
        return;
    }

    // 11. Stream findings over SSE and notify workspace subscribers.
    let count = final_pairs.len();
    for (live, _) in final_pairs {
        if tx
            .send(DocumentReviewEvent::Finding(Box::new(live)))
            .await
            .is_err()
        {
            return;
        }
    }

    tracing::info!(
        document_id = request.document_id.as_str(),
        model = model_name.as_str(),
        findings_count = count,
        total_ms = metrics.and_then(|m| m.total_ms),
        "completed pause background review"
    );

    let _ = events_tx.send(WorkspaceAgentEvent::FindingsUpdated {
        document_id: request.document_id,
        count,
    });
    send_done(&tx, DocumentReviewDoneStatus::Completed, count).await;
}

type PauseFindingCandidate = CapCandidate<(LiveReviewFinding, AuditRecord)>;

enum PausePassOutcome {
    Completed(
        (
            Vec<PauseFindingCandidate>,
            Option<ReplyMetrics>,
            String,
            String,
        ),
    ),
    Cancelled(DocumentReviewDoneStatus),
    ClientClosed,
    Failed(ReplyError),
}

#[allow(clippy::too_many_arguments)]
async fn run_one_pause_review_pass(
    router: &ProviderRouter,
    prompts: &Arc<PromptRegistry>,
    mode: Option<ModelMode>,
    target_model: Option<String>,
    locality_hint: Option<ModelLocality>,
    _default_pause_model: &str,
    prompt_name: &str,
    run_id: Option<String>,
    request: &StartDocumentReviewRequest,
    passages: &[DocumentReviewPassageInput],
    unreviewed_passages: &[DocumentReviewPassageInput],
    unreviewed_agents: &[BackgroundAgent],
    doc_blocks: &[DocumentBlock],
    snapshot_id: &SnapshotId,
    doc_words: u32,
    scope_phrase: &str,
    tx: &mpsc::Sender<DocumentReviewEvent>,
    cancel_rx: &mut watch::Receiver<ReviewCancelReason>,
) -> PausePassOutcome {
    let initial_cancel = *cancel_rx.borrow_and_update();
    if initial_cancel != ReviewCancelReason::Running {
        return PausePassOutcome::Cancelled(cancel_to_done_status(initial_cancel));
    }

    let mut resolved =
        match router.resolve_for_call_with_hint(mode, target_model.as_deref(), locality_hint) {
            Ok(r) => r,
            Err(err) => return PausePassOutcome::Failed(err),
        };

    let prompt_template = prompts.resolve_pause_review(prompt_name);
    let prompt_version = prompt_template.version();
    let prompt_digest = Some(prompt_template.full_digest.clone());
    let started_at = utc_rfc3339_now();

    let scene_for_passage =
        |content_hash: &str, quote: Option<&str>, passage_index: Option<u32>| -> usize {
            if let Some(block) = doc_blocks.iter().find(|b| b.content_hash == content_hash) {
                return block.scene_index;
            }
            if let Some(q) = quote.filter(|q| !q.is_empty())
                && let Some(block) = doc_blocks.iter().find(|b| b.plain_text.contains(q))
            {
                return block.scene_index;
            }
            if let Some(idx) = passage_index {
                return doc_blocks
                    .iter()
                    .rev()
                    .find(|b| b.index <= idx)
                    .map_or(0, |b| b.scene_index);
            }
            0
        };

    // Schema-constrained structured JSON via `ModelProvider::complete_structured`.
    let changed_texts: Vec<&str> = unreviewed_passages
        .iter()
        .map(|p| p.text.as_str())
        .collect();
    let messages = prompt_template.render_pause_review(
        request.document_id.as_str(),
        request.title.as_str(),
        request.content.as_str(),
        &changed_texts,
    );
    let schema = pause_findings_schema(&BackgroundAgent::PAUSE_AGENTS);
    let num_ctx = context_for_words(doc_words as usize, 2_048);
    let scripted_hint = ScriptedStructuredHint::PauseReview {
        request: ReviewRequest {
            document_id: request.document_id.as_str().to_owned(),
            title: request.title.as_str().to_owned(),
            passages: unreviewed_passages
                .iter()
                .map(|p| ReviewPassageInput {
                    passage_id: p.passage_id.clone(),
                    index: p.index,
                    text: p.text.clone(),
                    content_hash: p.content_hash.clone(),
                })
                .collect(),
            document_word_count: Some(doc_words),
        },
        prompt_name: Some(prompt_template.name.clone()),
    };

    let mut last_err: Option<ReplyError> = None;
    let mut parsed_result = None;
    let mut final_model = String::new();
    let mut final_metrics: Option<ReplyMetrics> = None;

    for attempt in 0..2 {
        let cancel_before = *cancel_rx.borrow_and_update();
        if cancel_before != ReviewCancelReason::Running {
            return PausePassOutcome::Cancelled(cancel_to_done_status(cancel_before));
        }
        // Recheck consent right before every outbound call (including retries).
        resolved =
            match router.resolve_for_call_with_hint(mode, target_model.as_deref(), locality_hint) {
                Ok(r) => r,
                Err(err) => return PausePassOutcome::Failed(err),
            };
        let fut = resolved
            .provider
            .complete_structured(ModelStructuredRequest {
                model: target_model.clone(),
                messages: messages.clone(),
                schema: schema.clone(),
                num_ctx,
                num_predict: if resolved.locality == ModelLocality::Cloud {
                    4_000
                } else {
                    2_048
                },
                think_override: None,
                run_id: run_id.clone(),
                scripted_hint: Some(scripted_hint.clone()),
            });
        let completion = tokio::select! {
            biased;
            () = tx.closed() => return PausePassOutcome::ClientClosed,
            _ = cancel_rx.changed() => {
                return PausePassOutcome::Cancelled(cancel_to_done_status(*cancel_rx.borrow()));
            }
            res = fut => match res {
                Ok(c) => c,
                Err(err) => return PausePassOutcome::Failed(err),
            }
        };
        final_model = completion.model;
        final_metrics = completion.metrics;
        match parse_structured_findings(&completion.content, unreviewed_agents) {
            Ok(parsed) => {
                parsed_result = Some(parsed);
                break;
            }
            Err(_) if attempt == 0 => {
                tracing::debug!(
                    document_id = request.document_id.as_str(),
                    "retrying pause review after malformed JSON response"
                );
            }
            Err(_) => {
                last_err = Some(ReplyError {
                    kind: ReplyErrorKind::UpstreamFailed,
                    detail: "The pair writer returned malformed findings JSON.".to_owned(),
                });
            }
        }
    }

    let Some(parsed_findings) = parsed_result else {
        return PausePassOutcome::Failed(last_err.unwrap_or_else(|| ReplyError {
            kind: ReplyErrorKind::UpstreamFailed,
            detail: "The pair writer returned malformed findings JSON.".to_owned(),
        }));
    };

    let completed_at = utc_rfc3339_now();
    let cost_usd = final_metrics.as_ref().and_then(|m| m.cost_usd);
    let domain_metrics = final_metrics.clone().map(to_domain_metrics);
    let mut built = Vec::new();
    for (idx, item) in parsed_findings.into_iter().enumerate() {
        let Some(resolved_anchor) = anchor_parsed_finding(
            &request.document_id,
            &item.quotes,
            unreviewed_passages,
            passages,
            doc_blocks,
        ) else {
            continue;
        };
        let confidence = (0.95 - (idx as f64) * 0.05).clamp(0.5, 0.99);
        let quote = resolved_anchor.quote.clone();
        let quote_sha = sha256_hex(quote.as_bytes());
        let passage_key = resolved_anchor
            .passage_id
            .clone()
            .unwrap_or_else(|| resolved_anchor.content_hash.clone());
        let fid = FindingId::parse(&deterministic_uuid_v5(
            item.agent.as_str(),
            &passage_key,
            &quote,
        ))
        .expect("valid deterministic uuid");

        let what_it_read = WhatItRead {
            sources: vec![DomainReadSource {
                kind: DomainReadSourceKind::Document,
                document_id: Some(request.document_id.clone()),
                title: Some(request.title.as_str().to_owned()),
                scope: Some(DomainReadingScope::Whole),
                snapshot_id: Some(snapshot_id.clone()),
                artifact_kind: None,
                word_count: doc_words,
                label: format!(
                    "{} · {} · {}",
                    request.title.as_str(),
                    scope_phrase,
                    format_words(doc_words as usize)
                ),
            }],
            reason: format!("Pause review by {} on {}", item.agent.label(), scope_phrase),
            trigger: TriggerKind::TypingPause,
            model: final_model.clone(),
            prompt_version: Some(prompt_version.clone()),
            total_words: doc_words,
            dropped_history_turns: 0,
            locality: resolved.locality,
            provider: resolved.provider_label.clone(),
            sku: resolved.sku.clone(),
        };
        let finding = Finding {
            id: fid,
            document_id: request.document_id.clone(),
            agent: item.agent,
            category: item.agent.category(),
            confidence,
            note: item.text,
            passages: vec![FindingPassage {
                document_id: request.document_id.clone(),
                content_hash: resolved_anchor.content_hash.clone(),
                block_kind: resolved_anchor.block_kind,
                quote: quote.clone(),
                snapshot_id: snapshot_id.clone(),
            }],
            what_it_read: what_it_read.clone(),
            created_at: completed_at.clone(),
        };
        let audit = AuditRecord {
            what_it_read,
            prompt_digest: prompt_digest.clone(),
            outcome: AuditOutcome::Completed,
            error_code: None,
            started_at: started_at.clone(),
            completed_at: Some(completed_at.clone()),
            metrics: domain_metrics.clone(),
            cost_usd,
        };
        let live = LiveReviewFinding {
            finding,
            anchor: LiveFindingAnchor {
                document_id: request.document_id.clone(),
                passage_id: resolved_anchor.passage_id,
                block_kind: resolved_anchor.block_kind,
                content_hash: resolved_anchor.content_hash,
                start_offset: resolved_anchor.start_offset,
                end_offset: resolved_anchor.end_offset,
                quote,
                snapshot_id: snapshot_id.clone(),
            },
        };
        let scene_index = scene_for_passage(
            &live.anchor.content_hash,
            Some(&live.anchor.quote),
            Some(resolved_anchor.passage_index),
        );
        built.push(CapCandidate {
            agent: item.agent,
            quote_sha256: quote_sha,
            passage_key,
            scene_index,
            passage_index: resolved_anchor.passage_index,
            start_offset: live.anchor.start_offset,
            end_offset: live.anchor.end_offset,
            confidence,
            item: (live, audit),
        });
    }

    PausePassOutcome::Completed((built, final_metrics, final_model, prompt_version))
}

fn reviewed_block_requirements(
    doc_blocks: &[DocumentBlock],
    passages: &[DocumentReviewPassageInput],
) -> HashMap<String, usize> {
    let mut doc_counts: HashMap<&str, usize> = HashMap::new();
    for block in doc_blocks {
        *doc_counts.entry(block.content_hash.as_str()).or_insert(0) += 1;
    }

    let mut required: HashMap<String, usize> = HashMap::new();
    for passage in passages {
        let p_blocks = split_document_blocks(&passage.text);
        for pb in p_blocks {
            if let Some(&count) = doc_counts.get(pb.content_hash.as_str()) {
                required.insert(pb.content_hash, count);
                continue;
            }
            let mut matched_container = false;
            for block in doc_blocks {
                if block.plain_text.contains(pb.plain_text.as_str()) {
                    let count = doc_counts
                        .get(block.content_hash.as_str())
                        .copied()
                        .unwrap_or(1);
                    required.insert(block.content_hash.clone(), count);
                    matched_container = true;
                }
            }
            if !matched_container {
                required.insert(pb.content_hash, 1);
            }
        }
    }
    required
}

fn cancel_to_done_status(reason: ReviewCancelReason) -> DocumentReviewDoneStatus {
    match reason {
        ReviewCancelReason::Paused | ReviewCancelReason::ConsentWithdrawn => {
            DocumentReviewDoneStatus::Paused
        }
        ReviewCancelReason::PreemptedByChat
        | ReviewCancelReason::EditedInside
        | ReviewCancelReason::Deleted
        | ReviewCancelReason::Running => DocumentReviewDoneStatus::Preempted,
    }
}

struct ResolvedQuoteAnchor {
    passage_id: Option<String>,
    passage_index: u32,
    block_kind: BlockKind,
    content_hash: String,
    start_offset: u32,
    end_offset: u32,
    quote: String,
}

fn anchor_parsed_finding(
    _document_id: &ItemId,
    quotes: &[(String, String)],
    unreviewed_passages: &[DocumentReviewPassageInput],
    passages: &[DocumentReviewPassageInput],
    doc_blocks: &[crate::review::DocumentBlock],
) -> Option<ResolvedQuoteAnchor> {
    for (_, raw_quote) in quotes {
        // Prefer unreviewed passages first so findings for newly edited blocks
        // anchor to those blocks before falling back to earlier passages.
        for p in unreviewed_passages.iter().chain(passages.iter()) {
            if let Some((start_offset, end_offset, exact)) =
                resolve_quote_in_text(&p.text, raw_quote)
            {
                return Some(ResolvedQuoteAnchor {
                    passage_id: Some(p.passage_id.clone()),
                    passage_index: p.index,
                    block_kind: p.block_kind,
                    content_hash: p.content_hash.clone(),
                    start_offset,
                    end_offset,
                    quote: exact,
                });
            }
        }
        // Fall back to surrounding blocks in the full scene.
        for block in doc_blocks {
            if let Some((start_offset, end_offset, exact)) =
                resolve_quote_in_text(&block.plain_text, raw_quote)
            {
                return Some(ResolvedQuoteAnchor {
                    passage_id: None,
                    passage_index: block.index,
                    block_kind: block.block_kind,
                    content_hash: block.content_hash.clone(),
                    start_offset,
                    end_offset,
                    quote: exact,
                });
            }
        }
    }
    None
}

fn map_store_err(err: StoreError) -> CoordinatorError {
    match err {
        StoreError::NotFound => CoordinatorError::NotFound,
        StoreError::Conflict(Conflict::StreamActive) => CoordinatorError::StreamActive,
        StoreError::Conflict(Conflict::DuplicateTurn) => CoordinatorError::DuplicateTurn,
        _ => CoordinatorError::Internal,
    }
}

fn map_reply_error_code(kind: ReplyErrorKind) -> AuditErrorCode {
    match kind {
        ReplyErrorKind::ConsentRequired => AuditErrorCode::ConsentRequired,
        ReplyErrorKind::BudgetExceeded => AuditErrorCode::BudgetExceeded,
        ReplyErrorKind::Unavailable => AuditErrorCode::Unavailable,
        ReplyErrorKind::UpstreamFailed => AuditErrorCode::UpstreamFailed,
        ReplyErrorKind::UpstreamTimeout => AuditErrorCode::UpstreamTimeout,
    }
}

fn to_domain_metrics(m: ReplyMetrics) -> DomainReplyMetrics {
    DomainReplyMetrics {
        first_token_ms: m.first_token_ms,
        total_ms: m.total_ms,
        load_ms: m.load_ms,
        prompt_eval_ms: m.prompt_eval_ms,
        eval_ms: m.eval_ms,
        prompt_tokens: m.prompt_tokens,
        output_tokens: m.output_tokens,
    }
}

async fn load_all_turns(
    repo: &dyn AgentStore,
    thread_id: &ThreadId,
) -> Result<Vec<Turn>, CoordinatorError> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page = repo
            .list_turns(
                thread_id.clone(),
                PageQuery {
                    cursor,
                    limit: Some(100),
                },
            )
            .await
            .map_err(map_store_err)?;
        all.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(all)
}

fn build_history(turns: &[Turn]) -> Vec<HistoryMessage> {
    let mut history = Vec::with_capacity(turns.len() * 2);
    for turn in turns {
        if !turn.user_message.trim().is_empty() {
            history.push(HistoryMessage {
                role: HistoryRole::Writer,
                text: turn.user_message.clone(),
            });
        }
        if !turn.assistant_reply.trim().is_empty() {
            history.push(HistoryMessage {
                role: HistoryRole::Assistant,
                text: turn.assistant_reply.clone(),
            });
        }
    }
    history
}

fn build_domain_sources(
    sources: &[ReadSource],
    primary_doc_id: &ItemId,
    primary_doc_snapshot_id: &SnapshotId,
    ctx_snapshots: &std::collections::HashMap<String, SnapshotId>,
) -> Vec<DomainReadSource> {
    sources
        .iter()
        .map(|src| {
            let kind = match src.kind {
                ReadSourceKind::Document => DomainReadSourceKind::Document,
                ReadSourceKind::Selection => DomainReadSourceKind::Selection,
                ReadSourceKind::Finding => DomainReadSourceKind::Finding,
                ReadSourceKind::ContextDocument => DomainReadSourceKind::ContextDocument,
                ReadSourceKind::LivingArtifact => DomainReadSourceKind::LivingArtifact,
                ReadSourceKind::History => DomainReadSourceKind::History,
                ReadSourceKind::Diff => DomainReadSourceKind::Diff,
            };
            let document_id = src
                .document_id
                .as_deref()
                .and_then(|raw| ItemId::parse(raw).ok());
            let scope = src.scope.map(|s| match s {
                ReadingScope::Whole => DomainReadingScope::Whole,
                ReadingScope::AroundSelection => DomainReadingScope::AroundSelection,
                ReadingScope::AroundCursor => DomainReadingScope::AroundCursor,
            });
            let snapshot_id = match src.kind {
                ReadSourceKind::Document => Some(primary_doc_snapshot_id.clone()),
                ReadSourceKind::ContextDocument => src
                    .document_id
                    .as_deref()
                    .and_then(|id| ctx_snapshots.get(id).cloned()),
                _ => None,
            };
            let document_id = if src.kind == ReadSourceKind::Document && document_id.is_none() {
                Some(primary_doc_id.clone())
            } else {
                document_id
            };
            DomainReadSource {
                kind,
                document_id,
                title: src.title.clone(),
                scope,
                snapshot_id,
                artifact_kind: src.artifact_kind.clone(),
                word_count: src.word_count,
                label: src.label.clone(),
            }
        })
        .collect()
}

fn sha256_snapshot_id(bytes: &[u8]) -> SnapshotId {
    SnapshotId::parse(&sha256_hex(bytes))
        .expect("SHA-256 hex digest is 64 lowercase hex characters")
}

/// Picks a context window matching ADR 0010's quantized tiers (`8192`,
/// `16384`, `32768`) so small turn-to-turn history growth avoids KV-cache
/// reallocation.
pub(crate) fn context_for_words(words: usize, num_predict: u32) -> u32 {
    const CONTEXT_SIZES: [u32; 3] = [8_192, 16_384, 32_768];
    const PROMPT_OVERHEAD_TOKENS: usize = 1_500;
    let estimated_words_tokens = words.saturating_mul(3) / 2;
    let needed = estimated_words_tokens
        .saturating_add(PROMPT_OVERHEAD_TOKENS)
        .saturating_add(num_predict as usize);
    for size in CONTEXT_SIZES {
        if (size as usize) >= needed {
            return size;
        }
    }
    *CONTEXT_SIZES.last().expect("non-empty CONTEXT_SIZES")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use writer_agent_contract::{
        ModeReadiness, ModelReplyStream, PairWriterModes, RawPowerReading, StructuredCompletion,
    };
    use writer_domain::{Thread, Title};
    use writer_storage::Operation;
    use writer_storage::test_support::{FakeAgentStore, FakeWorkspaceStore};

    /// Provider whose `stream_chat` blocks on a gate until notified, so tests
    /// can drop `start_thread_turn` mid-preparation.
    struct BlockingProvider {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        should_block: AtomicBool,
    }

    impl ModelProvider for BlockingProvider {
        fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
            Box::pin(async {
                let mode = ModeReadiness {
                    ready: true,
                    model: Some("blocking-test".to_owned()),
                    locality: ModelLocality::Local,
                    provider: Some("blocking".to_owned()),
                    sku: None,
                    issue: None,
                    detail: None,
                };
                PairWriterStatus {
                    ready: true,
                    provider: Some("blocking".to_owned()),
                    model: Some("blocking-test".to_owned()),
                    issue: None,
                    detail: None,
                    modes: PairWriterModes {
                        conversation: mode.clone(),
                        pause_review: mode.clone(),
                        review: mode,
                    },
                    runtimes: PairWriterRuntimes::unconfigured(),
                    cloud_consent: CloudConsentSnapshot::ungranted(),
                    paused: false,
                    resume_anyway: false,
                    power: RawPowerReading::default().evaluate_policy(false, false, false),
                }
            })
        }

        fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
            Box::pin(async { Ok(vec!["blocking-test".to_owned()]) })
        }

        fn complete_structured(
            &self,
            _request: ModelStructuredRequest,
        ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
            Box::pin(async {
                Ok(StructuredCompletion {
                    content: "{\"findings\":[]}".to_owned(),
                    model: "blocking-test".to_owned(),
                    metrics: None,
                })
            })
        }

        fn stream_chat(
            &self,
            _request: ModelChatRequest,
        ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
            let entered = Arc::clone(&self.entered);
            let release = Arc::clone(&self.release);
            let block = self.should_block.swap(false, Ordering::SeqCst);
            Box::pin(async move {
                if block {
                    entered.notify_one();
                    release.notified().await;
                }
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let _ = tx.send(ModelStreamEvent::Delta("Ok.".to_owned())).await;
                    let _ = tx
                        .send(ModelStreamEvent::Done {
                            model: "blocking-test".to_owned(),
                            metrics: None,
                        })
                        .await;
                });
                Ok(ModelReplyStream::from_receiver(rx))
            })
        }
    }

    #[tokio::test]
    async fn dropping_start_thread_turn_mid_preparation_releases_active_slot() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let provider = Arc::new(BlockingProvider {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            should_block: AtomicBool::new(true),
        });
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let thread_id = ThreadId::parse("b0000000-0000-4000-8000-000000000001").unwrap();
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000001").unwrap();
        agent_store.seed_thread(Thread {
            id: thread_id.clone(),
            document_id: doc_id,
            document_title: Title::parse("Lock").unwrap(),
            document_deleted: false,
            finding_id: None,
            pinned_finding: None,
            title: Title::parse("Lock chat").unwrap(),
            unread: false,
            streaming: false,
            last_turn_document_snapshot_id: None,
            last_turn_draft_snapshot_id: None,
            turn_count: 0,
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            last_activity_at: "2026-12-01T00:00:00Z".to_owned(),
        });
        let coordinator = Arc::new(AgentCoordinator::new(
            ws_store,
            agent_store.clone(),
            provider,
            PromptRegistry::embedded(),
        ));

        let make_req = |turn_n: u32| StartThreadTurnRequest {
            thread_id: thread_id.clone(),
            turn_id: TurnId::parse(&format!("c0000000-0000-4000-8000-{turn_n:012x}")).unwrap(),
            initiator: TurnInitiator::Writer,
            message: "Tighten this paragraph.".to_owned(),
            document_title: Title::parse("Lock").unwrap(),
            document_content: Markdown::parse("The sluice gate groaned.\n").unwrap(),
            document_scope: None,
            cursor_offset: None,
            selection: None,
            artifacts: vec![],
            context_documents: vec![],
            scripted_override: None,
        };

        // Start a turn that blocks inside `provider.stream_chat`, then drop its future.
        let coord_clone = Arc::clone(&coordinator);
        let req1 = make_req(1);
        let handle = tokio::spawn(async move { coord_clone.start_thread_turn(req1).await });
        entered.notified().await;
        handle.abort();
        let _ = handle.await;

        // Wait briefly for the spawned task to observe `ready_tx.closed()` and drop its guard.
        let mut started = None;
        for _ in 0..50 {
            match coordinator.start_thread_turn(make_req(2)).await {
                Ok(stream) => {
                    started = Some(stream);
                    break;
                }
                Err(CoordinatorError::StreamActive) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(other) => panic!("unexpected error after dropped preparation: {other:?}"),
            }
        }
        let mut stream = started.expect("second turn should succeed once dropped future cleans up");
        let mut saw_done = false;
        while let Some(ev) = stream.recv().await {
            if matches!(ev, ThreadTurnEvent::Done { .. }) {
                saw_done = true;
            }
        }
        assert!(saw_done);
        assert_eq!(agent_store.turns(&thread_id).len(), 1);
        assert!(!agent_store.thread(&thread_id).unwrap().streaming);
    }

    struct GatedReviewProvider {
        entered: Option<Arc<Notify>>,
        release: Option<Arc<Notify>>,
        response_json: String,
    }

    impl ModelProvider for GatedReviewProvider {
        fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
            Box::pin(async {
                let mode = ModeReadiness {
                    ready: true,
                    model: Some("gated-review".to_owned()),
                    locality: ModelLocality::Local,
                    provider: Some("gated".to_owned()),
                    sku: None,
                    issue: None,
                    detail: None,
                };
                PairWriterStatus {
                    ready: true,
                    provider: Some("gated".to_owned()),
                    model: Some("gated-review".to_owned()),
                    issue: None,
                    detail: None,
                    modes: PairWriterModes {
                        conversation: mode.clone(),
                        pause_review: mode.clone(),
                        review: mode,
                    },
                    runtimes: PairWriterRuntimes::unconfigured(),
                    cloud_consent: CloudConsentSnapshot::ungranted(),
                    paused: false,
                    resume_anyway: false,
                    power: RawPowerReading::default().evaluate_policy(false, false, false),
                }
            })
        }

        fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
            Box::pin(async { Ok(vec!["gated-review".to_owned()]) })
        }

        fn complete_structured(
            &self,
            _request: ModelStructuredRequest,
        ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let content = self.response_json.clone();
            Box::pin(async move {
                if let Some(notify) = entered {
                    notify.notify_one();
                }
                if let Some(gate) = release {
                    gate.notified().await;
                }
                Ok(StructuredCompletion {
                    content,
                    model: "gated-review".to_owned(),
                    metrics: None,
                })
            })
        }

        fn stream_chat(
            &self,
            _request: ModelChatRequest,
        ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
            Box::pin(async {
                Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "unused".to_owned(),
                })
            })
        }
    }

    fn long_synthetic_prose() -> String {
        let p = "Mara climbed the slate stairwell with a very bright brass lantern in her left hand while salt fog curled beneath the timber beams of the watchtower and the iron bell struck nine across the harbor channel below the stone seawall.";
        format!("{p}\n\n{p}\n\n{p}\n\n{p}\n\n{p}\n")
    }

    #[tokio::test]
    async fn cancelled_battery_review_records_gpu_duty_span() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let provider = Arc::new(GatedReviewProvider {
            entered: Some(Arc::clone(&entered)),
            release: Some(Arc::clone(&release)),
            response_json: "{\"findings\":[]}".to_owned(),
        });
        let battery = Arc::new(FixedPowerMonitor::new(RawPowerReading {
            source: PowerSource::Battery,
            battery_percent: Some(65),
            low_power_mode: false,
        }));
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let coordinator = AgentCoordinator::new_with_power(
            ws_store,
            agent_store,
            provider,
            PromptRegistry::embedded(),
            battery,
        );
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000010").unwrap();

        let mut stream = coordinator.start_document_review(StartDocumentReviewRequest {
            document_id: doc_id.clone(),
            title: Title::parse("Harbor").unwrap(),
            content: Markdown::parse(long_synthetic_prose()).unwrap(),
            passages: vec![],
            active_passage_hashes: None,
            agents: None,
        });
        entered.notified().await;
        coordinator.set_pause_state(true, false);

        let mut done_status = None;
        while let Some(ev) = stream.recv().await {
            if let DocumentReviewEvent::Done { status, .. } = ev {
                done_status = Some(status);
            }
        }
        assert_eq!(done_status, Some(DocumentReviewDoneStatus::Paused));

        let rate = coordinator.rate_state.lock().unwrap();
        assert_eq!(rate.battery_gpu_spans.len(), 1);
        assert_eq!(rate.doc_reviews.get(&doc_id).map(Vec::len), Some(1));
    }

    #[tokio::test]
    async fn cancellation_during_dismissals_lookup_skips_persisting_findings() {
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000011").unwrap();
        let dismissals_entered = Arc::new(Notify::new());
        let dismissals_release = Arc::new(Notify::new());

        let provider = Arc::new(GatedReviewProvider {
            entered: None,
            release: None,
            response_json: serde_json::json!({
                "findings": [{
                    "kind": "weak-prose",
                    "text": "Tighten the intensifier.",
                    "passages": [{
                        "document": doc_id.as_str(),
                        "quote": "a very bright brass lantern"
                    }]
                }]
            })
            .to_string(),
        });
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let hook_entered = Arc::clone(&dismissals_entered);
        let hook_release = Arc::clone(&dismissals_release);
        agent_store.set_hook(
            Operation::ListDismissals,
            Arc::new(move || {
                let entered = Arc::clone(&hook_entered);
                let release = Arc::clone(&hook_release);
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(())
                })
            }),
        );
        let coordinator = AgentCoordinator::new(
            ws_store,
            agent_store.clone(),
            provider,
            PromptRegistry::embedded(),
        );

        let mut stream = coordinator.start_document_review(StartDocumentReviewRequest {
            document_id: doc_id,
            title: Title::parse("Harbor").unwrap(),
            content: Markdown::parse(long_synthetic_prose()).unwrap(),
            passages: vec![],
            active_passage_hashes: None,
            agents: None,
        });
        dismissals_entered.notified().await;
        coordinator.set_pause_state(true, false);
        dismissals_release.notify_one();

        let mut saw_finding = false;
        let mut done_status = None;
        while let Some(ev) = stream.recv().await {
            match ev {
                DocumentReviewEvent::Finding(_) => saw_finding = true,
                DocumentReviewEvent::AbReady(_) => panic!("unexpected abReady event"),
                DocumentReviewEvent::Done { status, .. } => done_status = Some(status),
                DocumentReviewEvent::Error(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(!saw_finding);
        assert_eq!(done_status, Some(DocumentReviewDoneStatus::Paused));
        assert_eq!(
            agent_store.call_count(Operation::ReplaceDocumentFindings),
            0
        );
    }

    #[tokio::test]
    async fn asterisk_scene_break_separates_scene_caps_for_existing_and_new_findings() {
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000012").unwrap();
        let p0 = "Mara stood on the cold stone pier holding a very bright brass lantern while the winter tide slapped against the mossy pilings below the granite seawall and the harbor bell rang nine across the dark channel.";
        let filler = "Salt fog drifted along the empty ferry slip while wooden dories knocked softly against the granite steps and the lighthouse beam swept across the outer breakwater toward the dark buoys beyond the harbor mouth.";
        let p1 = "Down by the quay she kept a very loud whistle tucked in her wool coat while salt spray drifted over the mooring lines and empty fish crates leaned beneath the brick arches waiting for dawn.";
        let p2 = "Far along the outer jetty the wind tore at the canvas tarps while a very steep swell rolled past the red marker buoy and rattled the iron chains anchored into wet mortar.";
        let content =
            format!("{p0}\n\n{filler}\n\n{filler}\n\n***\n\n## Second Scene\n\n> {p1}\n\n- {p2}\n");

        let provider = Arc::new(GatedReviewProvider {
            entered: None,
            release: None,
            response_json: serde_json::json!({
                "findings": [
                    {
                        "kind": "weak-prose",
                        "text": "Tighten the opening intensifier.",
                        "passages": [{ "document": doc_id.as_str(), "quote": "a very bright brass lantern" }]
                    },
                    {
                        "kind": "clarity",
                        "text": "Clarify the whistle image.",
                        "passages": [{ "document": doc_id.as_str(), "quote": "a very loud whistle" }]
                    },
                    {
                        "kind": "repetition",
                        "text": "Vary the phrasing on the swell.",
                        "passages": [{ "document": doc_id.as_str(), "quote": "a very steep swell" }]
                    }
                ]
            })
            .to_string(),
        });
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());

        let snap = sha256_snapshot_id(content.as_bytes());
        let make_existing = |id: &str, text: &str, kind: BlockKind, quote: &str| {
            let wir = WhatItRead {
                sources: vec![],
                reason: "seed".to_owned(),
                trigger: TriggerKind::TypingPause,
                model: "test".to_owned(),
                prompt_version: None,
                total_words: 100,
                dropped_history_turns: 0,
                locality: ModelLocality::Local,
                provider: "ollama".to_owned(),
                sku: None,
            };
            FindingWithAudit {
                finding: Finding {
                    id: FindingId::parse(id).unwrap(),
                    document_id: doc_id.clone(),
                    agent: BackgroundAgent::OpenQuestions,
                    category: BackgroundAgent::OpenQuestions.category(),
                    confidence: 0.9,
                    note: "Existing scene-2 finding.".to_owned(),
                    passages: vec![FindingPassage {
                        document_id: doc_id.clone(),
                        content_hash: sha256_hex(text.as_bytes()),
                        block_kind: kind,
                        quote: quote.to_owned(),
                        snapshot_id: snap.clone(),
                    }],
                    what_it_read: wir.clone(),
                    created_at: "2026-12-01T00:00:00Z".to_owned(),
                },
                audit: AuditRecord {
                    what_it_read: wir,
                    prompt_digest: None,
                    outcome: AuditOutcome::Completed,
                    error_code: None,
                    started_at: "2026-12-01T00:00:00Z".to_owned(),
                    completed_at: Some("2026-12-01T00:00:01Z".to_owned()),
                    metrics: None,
                    cost_usd: None,
                },
                acted_recorded: false,
            }
        };

        agent_store.seed_findings(
            doc_id.clone(),
            vec![
                make_existing(
                    "f0000000-0000-4000-8000-000000000101",
                    "Second Scene",
                    BlockKind::Heading,
                    "Second Scene",
                ),
                make_existing(
                    "f0000000-0000-4000-8000-000000000102",
                    p1,
                    BlockKind::Other,
                    "salt spray drifted",
                ),
                make_existing(
                    "f0000000-0000-4000-8000-000000000103",
                    p2,
                    BlockKind::Other,
                    "outer jetty",
                ),
            ],
        );

        let coordinator =
            AgentCoordinator::new(ws_store, agent_store, provider, PromptRegistry::embedded());

        let mut stream = coordinator.start_document_review(StartDocumentReviewRequest {
            document_id: doc_id,
            title: Title::parse("Harbor").unwrap(),
            content: Markdown::parse(content).unwrap(),
            passages: vec![DocumentReviewPassageInput {
                passage_id: "p-0".to_owned(),
                index: 0,
                block_kind: BlockKind::Paragraph,
                text: p0.to_owned(),
                content_hash: sha256_hex(p0.as_bytes()),
            }],
            active_passage_hashes: Some(vec![
                sha256_hex(p0.as_bytes()),
                sha256_hex(b"Second Scene"),
                sha256_hex(p1.as_bytes()),
                sha256_hex(p2.as_bytes()),
            ]),
            agents: Some(vec![BackgroundAgent::WeakProse]),
        });

        let mut quotes = Vec::new();
        while let Some(ev) = stream.recv().await {
            if let DocumentReviewEvent::Finding(live) = ev {
                quotes.push(live.anchor.quote);
            }
        }
        assert_eq!(quotes, vec!["a very bright brass lantern"]);
    }

    #[tokio::test]
    async fn pause_review_and_continuity_apply_selected_prompts_at_runtime() {
        let dir = std::env::temp_dir().join(format!("writer-prompt-test-{}", random_uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("conversation-grounded.txt"),
            "[system]\nBase conv.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("pause-custom.txt"),
            "[system]\nCUSTOM-PAUSE-PROMPT-MARKER\n[user]\n{{documents}}\n{{changed_paragraph}}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("continuity-custom.txt"),
            "[system]\nCUSTOM-CONTINUITY-PROMPT-MARKER\n[user]\n{{document}}\n{{story_notes}}\n{{timeline}}\n",
        )
        .unwrap();
        let prompts = PromptRegistry::from_dir(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        struct RecordingStructuredProvider {
            seen_systems: Arc<std::sync::Mutex<Vec<String>>>,
        }
        impl ModelProvider for RecordingStructuredProvider {
            fn provider_name(&self) -> Option<&'static str> {
                Some("recording")
            }
            fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
                Box::pin(async {
                    let mode = ModeReadiness {
                        ready: true,
                        model: Some("rec-model".to_owned()),
                        locality: ModelLocality::Local,
                        provider: Some("recording".to_owned()),
                        sku: None,
                        issue: None,
                        detail: None,
                    };
                    PairWriterStatus {
                        ready: true,
                        provider: Some("recording".to_owned()),
                        model: Some("rec-model".to_owned()),
                        issue: None,
                        detail: None,
                        modes: PairWriterModes {
                            conversation: mode.clone(),
                            pause_review: mode.clone(),
                            review: mode,
                        },
                        runtimes: PairWriterRuntimes::unconfigured(),
                        cloud_consent: CloudConsentSnapshot::ungranted(),
                        paused: false,
                        resume_anyway: false,
                        power: RawPowerReading::default().evaluate_policy(false, false, false),
                    }
                })
            }
            fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
                Box::pin(async { Ok(vec!["rec-model".to_owned()]) })
            }
            fn stream_chat(
                &self,
                _request: ModelChatRequest,
            ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
                Box::pin(async {
                    Err(ReplyError {
                        kind: ReplyErrorKind::Unavailable,
                        detail: String::new(),
                    })
                })
            }
            fn complete_structured(
                &self,
                request: ModelStructuredRequest,
            ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
                let seen = Arc::clone(&self.seen_systems);
                Box::pin(async move {
                    if let Some(sys) = request.messages.first() {
                        seen.lock().unwrap().push(sys.content.clone());
                    }
                    Ok(StructuredCompletion {
                        model: "rec-model".to_owned(),
                        content: "{\"findings\":[]}".to_owned(),
                        metrics: None,
                    })
                })
            }
        }

        let seen_systems = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider: Arc<dyn ModelProvider> = Arc::new(RecordingStructuredProvider {
            seen_systems: Arc::clone(&seen_systems),
        });
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let coordinator = AgentCoordinator::new(
            ws_store,
            agent_store.clone(),
            Arc::clone(&provider),
            prompts.clone(),
        );
        let update = PromptSettingsUpdate {
            conversation: None,
            pause_review: Some("pause-custom".to_owned()),
            review: Some("continuity-custom".to_owned()),
        };
        let validated = coordinator.validate_prompt_update(&update).unwrap();
        coordinator.apply_prompt_update(&validated);

        // 1. Pause review uses the selected pause-custom prompt.
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000019").unwrap();
        let mut stream = coordinator.start_document_review(StartDocumentReviewRequest {
            document_id: doc_id.clone(),
            title: Title::parse("Harbor").unwrap(),
            content: Markdown::parse(long_synthetic_prose()).unwrap(),
            passages: vec![],
            active_passage_hashes: None,
            agents: Some(vec![BackgroundAgent::WeakProse]),
        });
        while stream.recv().await.is_some() {}
        assert!(
            seen_systems
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains("CUSTOM-PAUSE-PROMPT-MARKER")),
            "pause review should render the active pause_review prompt"
        );
        assert!(
            agent_store
                .reviewed_hashes_for(&doc_id)
                .iter()
                .any(|h| h.prompt_version.starts_with("pause-custom@")),
            "reviewed hashes should record the active pause_review prompt version"
        );

        // 2. Continuity check uses the selected continuity-custom prompt.
        let (_cancel_tx, mut cancel_rx) = watch::channel(ChapterCancelReason::Running);
        let prompts_arc = Arc::new(prompts);
        let (_, _, prompt_version, prompt_digest, _) = run_continuity_check(
            &provider,
            &prompts_arc,
            &coordinator.prompt_settings().review,
            Some("rec-model".to_owned()),
            None,
            &doc_id,
            &doc_id,
            "Harbor",
            &long_synthetic_prose(),
            &[],
            &HashMap::new(),
            &mut cancel_rx,
        )
        .await
        .unwrap();
        assert!(
            seen_systems
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains("CUSTOM-CONTINUITY-PROMPT-MARKER")),
            "continuity check should render the active review prompt"
        );
        assert!(
            prompt_version
                .as_deref()
                .is_some_and(|v| v.starts_with("continuity-custom@"))
        );
        assert_eq!(
            prompt_digest.as_deref(),
            Some(
                prompts_arc
                    .resolve_continuity("continuity-custom")
                    .full_digest
                    .as_str()
            )
        );
    }

    #[tokio::test]
    async fn cloud_routing_enforces_consent_decouples_gpu_and_revocation_cancels_and_reverts() {
        use std::sync::atomic::AtomicUsize;
        use writer_agent_contract::{CloudConsentUpdateError, RuntimeStatus, enrich_cloud_model};
        use writer_domain::{NewThread, TurnId};

        struct FakeCloudProvider {
            chat_calls: Arc<AtomicUsize>,
            structured_calls: Arc<AtomicUsize>,
            hold_stream: Arc<AtomicBool>,
            stream_started: Arc<Notify>,
            stream_dropped: Arc<Notify>,
        }

        impl ModelProvider for FakeCloudProvider {
            fn provider_name(&self) -> Option<&'static str> {
                Some("proxy")
            }

            fn locality(&self) -> ModelLocality {
                ModelLocality::Cloud
            }

            fn runtime_readiness(&self) -> AgentFuture<'_, RuntimeReadiness> {
                Box::pin(async { RuntimeReadiness::ready() })
            }

            fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
                let models = ModelSettings::default();
                Box::pin(async move { self.status_for(&models).await })
            }

            fn status_for<'a>(
                &'a self,
                models: &'a ModelSettings,
            ) -> AgentFuture<'a, PairWriterStatus> {
                let models = models.clone();
                Box::pin(async move {
                    let mode_for = |m: Option<String>| ModeReadiness {
                        ready: m.is_some(),
                        model: m,
                        locality: ModelLocality::Cloud,
                        provider: Some("OpenAI".to_owned()),
                        sku: Some("DataZoneStandard".to_owned()),
                        issue: None,
                        detail: None,
                    };
                    let conv = mode_for(models.conversation);
                    let pause = mode_for(models.pause_review);
                    let rev = mode_for(models.review);
                    PairWriterStatus {
                        ready: conv.ready,
                        provider: Some("proxy".to_owned()),
                        model: conv.model.clone(),
                        issue: None,
                        detail: None,
                        modes: PairWriterModes {
                            conversation: conv,
                            pause_review: pause,
                            review: rev,
                        },
                        runtimes: PairWriterRuntimes {
                            ollama: RuntimeReadiness::not_configured("n/a"),
                            proxy: RuntimeReadiness::ready(),
                        },
                        cloud_consent: CloudConsentSnapshot::ungranted(),
                        paused: false,
                        resume_anyway: false,
                        power: RawPowerReading::default().evaluate_policy(false, false, false),
                    }
                })
            }

            fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
                Box::pin(async {
                    Ok(vec![
                        "foundry-gpt-6-luna".to_owned(),
                        "foundry-gpt-5.5".to_owned(),
                    ])
                })
            }

            fn list_installed_models(
                &self,
            ) -> AgentFuture<'_, Result<Vec<InstalledModel>, ReplyError>> {
                Box::pin(async {
                    Ok(vec![
                        enrich_cloud_model("foundry-gpt-6-luna"),
                        enrich_cloud_model("foundry-gpt-5.5"),
                    ])
                })
            }

            fn stream_chat(
                &self,
                request: ModelChatRequest,
            ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
                self.chat_calls.fetch_add(1, Ordering::SeqCst);
                let hold = self.hold_stream.load(Ordering::SeqCst);
                let started = Arc::clone(&self.stream_started);
                let dropped = Arc::clone(&self.stream_dropped);
                let model = request
                    .model
                    .unwrap_or_else(|| "foundry-gpt-6-luna".to_owned());
                Box::pin(async move {
                    let (tx, rx) = mpsc::channel(8);
                    tokio::spawn(async move {
                        let _ = tx
                            .send(ModelStreamEvent::Delta("Cloud advice.".to_owned()))
                            .await;
                        started.notify_one();
                        if hold {
                            tx.closed().await;
                            dropped.notify_one();
                            return;
                        }
                        let _ = tx
                            .send(ModelStreamEvent::Done {
                                model,
                                metrics: Some(ReplyMetrics {
                                    first_token_ms: Some(120),
                                    total_ms: Some(250),
                                    load_ms: None,
                                    prompt_eval_ms: None,
                                    eval_ms: None,
                                    prompt_tokens: Some(300),
                                    output_tokens: Some(40),
                                    cost_usd: Some(0.000055),
                                }),
                            })
                            .await;
                    });
                    Ok(ModelReplyStream::from_receiver(rx))
                })
            }

            fn complete_structured(
                &self,
                _request: ModelStructuredRequest,
            ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
                self.structured_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    Ok(StructuredCompletion {
                        content: "{\"findings\":[]}".to_owned(),
                        model: "foundry-gpt-6-luna".to_owned(),
                        metrics: None,
                    })
                })
            }
        }

        let local_provider: Arc<dyn ModelProvider> = Arc::new(GatedReviewProvider {
            entered: None,
            release: None,
            response_json: "{\"findings\":[]}".to_owned(),
        });
        let cloud_chat_calls = Arc::new(AtomicUsize::new(0));
        let cloud_struct_calls = Arc::new(AtomicUsize::new(0));
        let hold_stream = Arc::new(AtomicBool::new(false));
        let stream_started = Arc::new(Notify::new());
        let stream_dropped = Arc::new(Notify::new());
        let cloud_provider: Arc<dyn ModelProvider> = Arc::new(FakeCloudProvider {
            chat_calls: Arc::clone(&cloud_chat_calls),
            structured_calls: Arc::clone(&cloud_struct_calls),
            hold_stream: Arc::clone(&hold_stream),
            stream_started: Arc::clone(&stream_started),
            stream_dropped: Arc::clone(&stream_dropped),
        });

        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let coordinator = AgentCoordinator::new_with_cloud(
            ws_store,
            agent_store.clone(),
            local_provider,
            Some(cloud_provider),
            PromptRegistry::embedded(),
            Arc::new(FixedPowerMonitor::ac()),
            Arc::new(FixedMemoryMonitor::new(Some(8))),
        );

        // 1. Independent runtime readiness reports proxy ready while consent starts ungranted.
        let status = coordinator.status().await;
        assert_eq!(status.runtimes.proxy.status, RuntimeStatus::Ready);
        assert!(!status.cloud_consent.granted);
        assert!(!status.cloud_consent.active);

        // 2. Selecting a cloud model without consent fails closed with ConsentRequired.
        let err = <AgentCoordinator as PairWriterRuntime>::update_models(
            &coordinator,
            ModelSettingsUpdate {
                conversation: Some("foundry-gpt-6-luna".to_owned()),
                pause_review: None,
                review: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ModelUpdateError::ConsentRequired { .. }));

        // 3. Granting with stale disclosureVersion fails with InvalidDisclosureVersion.
        let stale = coordinator
            .update_cloud_consent(CloudConsentUpdate {
                granted: true,
                disclosure_version: Some(0),
            })
            .await
            .unwrap_err();
        assert_eq!(
            stale,
            CloudConsentUpdateError::InvalidDisclosureVersion {
                required: CURRENT_CLOUD_DISCLOSURE_VERSION
            }
        );

        // 4. Granting with current version succeeds and unlocks cloud selection.
        let granted = coordinator
            .update_cloud_consent(CloudConsentUpdate {
                granted: true,
                disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
            })
            .await
            .unwrap();
        assert!(granted.granted);
        assert!(granted.active);

        let snap = <AgentCoordinator as PairWriterRuntime>::update_models(
            &coordinator,
            ModelSettingsUpdate {
                conversation: Some("foundry-gpt-6-luna".to_owned()),
                pause_review: None,
                review: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            snap.settings.conversation.model.as_deref(),
            Some("foundry-gpt-6-luna")
        );
        assert_eq!(snap.settings.conversation.locality, ModelLocality::Cloud);
        assert!(
            snap.settings.conversation.memory_warning.is_none(),
            "cloud model must never emit local RAM warning even on an 8 GB machine"
        );

        // 5. Hold the local GPU permit exclusively to prove a cloud turn does NOT block on it!
        let _held_local_gpu = coordinator
            .gpu_permit
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000076").unwrap();
        let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000076").unwrap();
        agent_store
            .create_thread(NewThread {
                id: tid.clone(),
                document_id: doc_id.clone(),
                document_title: Title::parse("Harbor").unwrap(),
                finding_id: None,
                pinned_finding: None,
                title: Title::parse("Cloud turn").unwrap(),
            })
            .await
            .unwrap();
        let mut stream = tokio::time::timeout(
            Duration::from_secs(2),
            coordinator.start_thread_turn(StartThreadTurnRequest {
                thread_id: tid.clone(),
                turn_id: TurnId::parse("c0000000-0000-4000-8000-000000000001").unwrap(),
                initiator: TurnInitiator::Writer,
                message: "Check cadence.".to_owned(),
                document_title: Title::parse("Harbor").unwrap(),
                document_content: Markdown::parse("The tide rose slowly.\n").unwrap(),
                document_scope: None,
                cursor_offset: None,
                selection: None,
                artifacts: vec![],
                context_documents: vec![],
                scripted_override: None,
            }),
        )
        .await
        .expect("cloud turn must not block on held local gpu_permit")
        .unwrap();
        while stream.recv().await.is_some() {}
        assert_eq!(cloud_chat_calls.load(Ordering::SeqCst), 1);

        let audits = agent_store.thread_audit(tid.clone()).await.unwrap();
        assert_eq!(audits[0].audit.what_it_read.locality, ModelLocality::Cloud);
        assert_eq!(audits[0].audit.what_it_read.provider, "OpenAI");
        assert_eq!(
            audits[0].audit.what_it_read.sku.as_deref(),
            Some("DataZoneStandard")
        );
        assert_eq!(audits[0].audit.cost_usd, Some(0.000055));

        // 6. Start a long cloud stream, then withdraw consent: stream cancels,
        //    conversation mode reverts to local default, and events are emitted.
        hold_stream.store(true, Ordering::SeqCst);
        let mut events_rx = coordinator.subscribe_events();
        let mut held_stream = coordinator
            .start_thread_turn(StartThreadTurnRequest {
                thread_id: tid.clone(),
                turn_id: TurnId::parse("c0000000-0000-4000-8000-000000000002").unwrap(),
                initiator: TurnInitiator::Writer,
                message: "Hold open.".to_owned(),
                document_title: Title::parse("Harbor").unwrap(),
                document_content: Markdown::parse("The tide rose slowly.\n").unwrap(),
                document_scope: None,
                cursor_offset: None,
                selection: None,
                artifacts: vec![],
                context_documents: vec![],
                scripted_override: None,
            })
            .await
            .unwrap();
        // Receive Started and first Delta so we know the cloud stream is in flight.
        assert!(matches!(
            held_stream.recv().await,
            Some(ThreadTurnEvent::Started(_))
        ));
        assert!(matches!(
            held_stream.recv().await,
            Some(ThreadTurnEvent::Delta(_))
        ));

        let revoked = coordinator
            .update_cloud_consent(CloudConsentUpdate {
                granted: false,
                disclosure_version: None,
            })
            .await
            .unwrap();
        assert!(!revoked.granted);
        assert!(!revoked.active);
        assert!(revoked.revoked_at.is_some());

        tokio::time::timeout(Duration::from_secs(2), stream_dropped.notified())
            .await
            .expect("revoking consent must cancel in-flight cloud stream immediately");
        while held_stream.recv().await.is_some() {}

        // Mode reverted to local default (None for GatedReviewProvider).
        assert_eq!(
            coordinator.model_settings().conversation,
            coordinator.default_models().conversation
        );

        let mut saw_consent_event = false;
        let mut saw_models_event = false;
        while let Ok(ev) = events_rx.try_recv() {
            match ev {
                WorkspaceAgentEvent::CloudConsentChanged { granted: false, .. } => {
                    saw_consent_event = true;
                }
                WorkspaceAgentEvent::ModelsChanged { .. } => {
                    saw_models_event = true;
                }
                _ => {}
            }
        }
        assert!(saw_consent_event);
        assert!(saw_models_event);

        // 7. Re-initializing from persisted settings with a cloud model but
        //    revoked consent fails closed on chat, review, and settlement with
        //    zero outbound cloud calls.
        let calls_before = cloud_chat_calls.load(Ordering::SeqCst);
        let stale_settings = AgentSettings {
            conversation_model: Some("foundry-gpt-6-luna".to_owned()),
            pause_review_model: Some("foundry-gpt-6-luna".to_owned()),
            review_model: Some("foundry-gpt-5.5".to_owned()),
            conversation_locality: Some(ModelLocality::Cloud),
            pause_review_locality: Some(ModelLocality::Cloud),
            review_locality: Some(ModelLocality::Cloud),
            cloud_consent: CloudConsent {
                granted: true,
                disclosure_version: 0, // stale version
                granted_at: Some("2026-12-01T00:00:00Z".to_owned()),
                revoked_at: None,
            },
            ..AgentSettings::default()
        };
        coordinator.initialize_settings(&stale_settings);

        let chat_err = coordinator
            .start_thread_turn(StartThreadTurnRequest {
                thread_id: tid,
                turn_id: TurnId::parse("c0000000-0000-4000-8000-000000000003").unwrap(),
                initiator: TurnInitiator::Writer,
                message: "Must fail closed.".to_owned(),
                document_title: Title::parse("Harbor").unwrap(),
                document_content: Markdown::parse("The tide rose slowly.\n").unwrap(),
                document_scope: None,
                cursor_offset: None,
                selection: None,
                artifacts: vec![],
                context_documents: vec![],
                scripted_override: None,
            })
            .await
            .err()
            .expect("stale consent must reject chat");
        assert!(matches!(
            chat_err,
            CoordinatorError::Reply(ReplyError {
                kind: ReplyErrorKind::ConsentRequired,
                ..
            })
        ));
        assert_eq!(
            coordinator.check_review_consent().unwrap_err().kind,
            ReplyErrorKind::ConsentRequired
        );
        assert_eq!(
            coordinator.check_settlement_consent().unwrap_err().kind,
            ReplyErrorKind::ConsentRequired
        );
        assert_eq!(cloud_chat_calls.load(Ordering::SeqCst), calls_before);
        assert_eq!(cloud_struct_calls.load(Ordering::SeqCst), 0);
    }

    /// Configurable fake provider for mixed local/cloud A/B, preemption, queue,
    /// and restart regression tests.
    struct TestDualProvider {
        name: &'static str,
        locality: ModelLocality,
        models: Vec<InstalledModel>,
        chat_calls: Arc<std::sync::atomic::AtomicUsize>,
        structured_calls: Arc<std::sync::atomic::AtomicUsize>,
        gate_next_structured: Arc<AtomicBool>,
        structured_entered: Arc<Notify>,
        structured_release: Arc<Notify>,
        structured_cancelled: Arc<Notify>,
        gate_next_chat: Arc<AtomicBool>,
        chat_entered: Arc<Notify>,
        chat_release: Arc<Notify>,
        chat_dropped: Arc<Notify>,
    }

    impl TestDualProvider {
        fn new(name: &'static str, locality: ModelLocality, models: Vec<InstalledModel>) -> Self {
            Self {
                name,
                locality,
                models,
                chat_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                structured_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                gate_next_structured: Arc::new(AtomicBool::new(false)),
                structured_entered: Arc::new(Notify::new()),
                structured_release: Arc::new(Notify::new()),
                structured_cancelled: Arc::new(Notify::new()),
                gate_next_chat: Arc::new(AtomicBool::new(false)),
                chat_entered: Arc::new(Notify::new()),
                chat_release: Arc::new(Notify::new()),
                chat_dropped: Arc::new(Notify::new()),
            }
        }
    }

    struct NotifyOnDrop(Arc<Notify>);
    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    impl ModelProvider for TestDualProvider {
        fn provider_name(&self) -> Option<&'static str> {
            Some(self.name)
        }

        fn default_models(&self) -> ModelSettings {
            let m = self.models.first().map(|m| m.name.clone());
            ModelSettings {
                conversation: m.clone(),
                pause_review: m.clone(),
                review: m,
            }
        }

        fn locality(&self) -> ModelLocality {
            self.locality
        }

        fn runtime_readiness(&self) -> AgentFuture<'_, RuntimeReadiness> {
            Box::pin(async { RuntimeReadiness::ready() })
        }

        fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
            let default_model = self.models.first().map(|m| m.name.clone());
            let settings = ModelSettings {
                conversation: default_model.clone(),
                pause_review: default_model.clone(),
                review: default_model,
            };
            Box::pin(async move { self.status_for(&settings).await })
        }

        fn status_for<'a>(
            &'a self,
            models: &'a ModelSettings,
        ) -> AgentFuture<'a, PairWriterStatus> {
            let models = models.clone();
            let locality = self.locality;
            let provider = self.name.to_owned();
            Box::pin(async move {
                let mode_for = |m: Option<String>| ModeReadiness {
                    ready: m.is_some(),
                    model: m,
                    locality,
                    provider: Some(provider.clone()),
                    sku: None,
                    issue: None,
                    detail: None,
                };
                let conv = mode_for(models.conversation);
                let pause = mode_for(models.pause_review);
                let rev = mode_for(models.review);
                PairWriterStatus {
                    ready: conv.ready,
                    provider: Some(provider),
                    model: conv.model.clone(),
                    issue: None,
                    detail: None,
                    modes: PairWriterModes {
                        conversation: conv,
                        pause_review: pause,
                        review: rev,
                    },
                    runtimes: PairWriterRuntimes {
                        ollama: RuntimeReadiness::ready(),
                        proxy: RuntimeReadiness::ready(),
                    },
                    cloud_consent: CloudConsentSnapshot::ungranted(),
                    paused: false,
                    resume_anyway: false,
                    power: RawPowerReading::default().evaluate_policy(false, false, false),
                }
            })
        }

        fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
            let names: Vec<String> = self.models.iter().map(|m| m.name.clone()).collect();
            Box::pin(async move { Ok(names) })
        }

        fn list_installed_models(
            &self,
        ) -> AgentFuture<'_, Result<Vec<InstalledModel>, ReplyError>> {
            let models = self.models.clone();
            Box::pin(async move { Ok(models) })
        }

        fn stream_chat(
            &self,
            request: ModelChatRequest,
        ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
            self.chat_calls.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate_next_chat.swap(false, Ordering::SeqCst);
            let entered = Arc::clone(&self.chat_entered);
            let release = Arc::clone(&self.chat_release);
            let dropped = Arc::clone(&self.chat_dropped);
            let model = request
                .model
                .or_else(|| self.models.first().map(|m| m.name.clone()))
                .unwrap_or_else(|| "test-model".to_owned());
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(8);
                tokio::spawn(async move {
                    let _ = tx.send(ModelStreamEvent::Delta("Note.".to_owned())).await;
                    if gate {
                        entered.notify_one();
                        tokio::select! {
                            () = tx.closed() => {
                                dropped.notify_one();
                                return;
                            }
                            () = release.notified() => {}
                        }
                    }
                    let _ = tx
                        .send(ModelStreamEvent::Done {
                            model,
                            metrics: None,
                        })
                        .await;
                });
                Ok(ModelReplyStream::from_receiver(rx))
            })
        }

        fn complete_structured(
            &self,
            request: ModelStructuredRequest,
        ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
            self.structured_calls.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate_next_structured.swap(false, Ordering::SeqCst);
            let entered = Arc::clone(&self.structured_entered);
            let release = Arc::clone(&self.structured_release);
            let cancelled = Arc::clone(&self.structured_cancelled);
            let model = request
                .model
                .or_else(|| self.models.first().map(|m| m.name.clone()))
                .unwrap_or_else(|| "test-model".to_owned());
            let content = match request.scripted_hint {
                Some(ScriptedStructuredHint::StoryNotes { .. }) => "{\"entries\":[]}".to_owned(),
                Some(ScriptedStructuredHint::Timeline { .. }) => "{\"events\":[]}".to_owned(),
                _ => "{\"findings\":[]}".to_owned(),
            };
            Box::pin(async move {
                if gate {
                    let cancel_guard = NotifyOnDrop(cancelled);
                    entered.notify_one();
                    release.notified().await;
                    std::mem::forget(cancel_guard);
                }
                Ok(StructuredCompletion {
                    content,
                    model,
                    metrics: None,
                })
            })
        }
    }

    fn local_installed_model(name: &str) -> InstalledModel {
        InstalledModel {
            name: name.to_owned(),
            size_bytes: Some(8_000_000_000),
            family: Some("test".to_owned()),
            parameter_size: Some("12B".to_owned()),
            quantization: Some("Q4_K_M".to_owned()),
            locality: ModelLocality::Local,
            provider: Some("ollama".to_owned()),
            tier: None,
            sku: None,
            data_boundary: None,
            pricing: None,
            recommended: false,
            note: None,
        }
    }

    fn test_what_it_read() -> WhatItRead {
        WhatItRead {
            sources: vec![],
            reason: "test".to_owned(),
            trigger: TriggerKind::ChapterSettled,
            model: "local-base:latest".to_owned(),
            prompt_version: None,
            total_words: 100,
            dropped_history_turns: 0,
            locality: ModelLocality::Local,
            provider: "ollama".to_owned(),
            sku: None,
        }
    }

    fn long_chapter_prose() -> String {
        let sentence = "Clara crossed the quiet harbor jetty beneath the lantern beam while the tide turned toward the northern breakwater. ";
        sentence.repeat(30)
    }

    #[tokio::test]
    async fn mixed_ab_consent_withdrawal_cancels_active_work_and_prevents_proxy_calls() {
        use writer_agent_contract::{AbTrialService, enrich_cloud_model};
        use writer_domain::{Language, NewThread, Placement, TurnId};

        let local = Arc::new(TestDualProvider::new(
            "ollama",
            ModelLocality::Local,
            vec![local_installed_model("local-base:latest")],
        ));
        let cloud = Arc::new(TestDualProvider::new(
            "proxy",
            ModelLocality::Cloud,
            vec![enrich_cloud_model("foundry-gpt-6-luna")],
        ));
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000076").unwrap();
        let chapter_md = Markdown::parse(long_chapter_prose()).unwrap();
        ws_store
            .seed_document(
                doc_id.clone(),
                Title::parse("Harbor").unwrap(),
                Placement {
                    parent_id: None,
                    before_id: None,
                },
                chapter_md.clone(),
                Language::En,
            )
            .unwrap();
        let doc_rev = ws_store.content(doc_id.clone()).await.unwrap().revision;
        // Pre-seed StoryNotes and Timeline slices for the current revision so
        // chapter settlement jumps directly to the A/B continuity check.
        for kind in [ArtifactKind::StoryNotes, ArtifactKind::Timeline] {
            agent_store.seed_artifact_slice(ArtifactSlice {
                book_root_id: doc_id.clone(),
                document_id: doc_id.clone(),
                artifact_kind: kind,
                content_hash: doc_rev.as_str().to_owned(),
                extracted_at: "2026-12-10T00:00:00Z".to_owned(),
                what_it_read: test_what_it_read(),
                audit: AuditRecord {
                    what_it_read: test_what_it_read(),
                    prompt_digest: None,
                    outcome: AuditOutcome::Completed,
                    error_code: None,
                    started_at: "2026-12-10T00:00:00Z".to_owned(),
                    completed_at: Some("2026-12-10T00:00:00Z".to_owned()),
                    metrics: None,
                    cost_usd: None,
                },
                entries: vec![],
            });
        }

        let coordinator = Arc::new(AgentCoordinator::new_with_cloud(
            ws_store.clone(),
            agent_store.clone(),
            local.clone(),
            Some(cloud.clone()),
            PromptRegistry::embedded(),
            Arc::new(FixedPowerMonitor::ac()),
            Arc::new(FixedMemoryMonitor::new(Some(32))),
        ));
        coordinator.start_chapter_worker();

        // 1. Chapter review A/B (local baseline + cloud challenger): verify BOTH
        //    slot orders — local-first must never invoke the proxy for variant B
        //    after consent withdrawal; cloud-first must cancel the in-flight proxy call.
        let mut saw_chapter_local_first = false;
        let mut saw_chapter_cloud_first = false;
        for _ in 0..32 {
            if saw_chapter_local_first && saw_chapter_cloud_first {
                break;
            }
            coordinator
                .update_cloud_consent(CloudConsentUpdate {
                    granted: true,
                    disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
                })
                .await
                .unwrap();
            <AgentCoordinator as AbTrialService>::configure_ab_trial(
                &coordinator,
                AbTrialConfigureRequest {
                    mode: AbTrialMode::Review,
                    challenger_model: Some("foundry-gpt-6-luna".to_owned()),
                    challenger_prompt: None,
                    sampling_percent: 100,
                    max_samples: Some(5),
                    duration_hours: None,
                    ends_at: None,
                },
            )
            .await
            .unwrap();

            local.structured_calls.store(0, Ordering::SeqCst);
            cloud.structured_calls.store(0, Ordering::SeqCst);
            local.gate_next_structured.store(true, Ordering::SeqCst);
            cloud.gate_next_structured.store(true, Ordering::SeqCst);

            let local_entered = local.structured_entered.notified();
            let cloud_entered = cloud.structured_entered.notified();
            let local_cancelled = local.structured_cancelled.notified();
            let cloud_cancelled = cloud.structured_cancelled.notified();
            tokio::pin!(
                local_entered,
                cloud_entered,
                local_cancelled,
                cloud_cancelled
            );

            coordinator.notify_chapter_settled(doc_id.clone());

            let first_was_local = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::select! {
                    () = &mut local_entered => true,
                    () = &mut cloud_entered => false,
                }
            })
            .await
            .expect("variant A must start");

            coordinator
                .update_cloud_consent(CloudConsentUpdate {
                    granted: false,
                    disclosure_version: None,
                })
                .await
                .unwrap();

            if first_was_local {
                saw_chapter_local_first = true;
                tokio::time::timeout(Duration::from_secs(2), local_cancelled)
                    .await
                    .expect("mixed chapter A/B job must be cancelled on consent withdrawal");
                tokio::time::sleep(Duration::from_millis(30)).await;
                assert_eq!(
                    cloud.structured_calls.load(Ordering::SeqCst),
                    0,
                    "variant B must make zero proxy calls after consent withdrawal"
                );
            } else {
                saw_chapter_cloud_first = true;
                tokio::time::timeout(Duration::from_secs(2), cloud_cancelled)
                    .await
                    .expect("in-flight cloud variant A must be cancelled on consent withdrawal");
                tokio::time::sleep(Duration::from_millis(30)).await;
                assert_eq!(
                    local.structured_calls.load(Ordering::SeqCst),
                    0,
                    "variant B must not run after cloud variant A was cancelled"
                );
            }
            local.gate_next_structured.store(false, Ordering::SeqCst);
            cloud.gate_next_structured.store(false, Ordering::SeqCst);
        }
        assert!(
            saw_chapter_local_first && saw_chapter_cloud_first,
            "expected to observe both local-first and cloud-first chapter A/B orders"
        );

        // 2. Pause review A/B (local baseline + cloud challenger): verify BOTH orders.
        let mut saw_pause_local_first = false;
        let mut saw_pause_cloud_first = false;
        for _ in 0..32 {
            if saw_pause_local_first && saw_pause_cloud_first {
                break;
            }
            coordinator
                .update_cloud_consent(CloudConsentUpdate {
                    granted: true,
                    disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
                })
                .await
                .unwrap();
            <AgentCoordinator as AbTrialService>::configure_ab_trial(
                &coordinator,
                AbTrialConfigureRequest {
                    mode: AbTrialMode::PauseReview,
                    challenger_model: Some("foundry-gpt-6-luna".to_owned()),
                    challenger_prompt: None,
                    sampling_percent: 100,
                    max_samples: Some(5),
                    duration_hours: None,
                    ends_at: None,
                },
            )
            .await
            .unwrap();

            local.structured_calls.store(0, Ordering::SeqCst);
            cloud.structured_calls.store(0, Ordering::SeqCst);
            local.gate_next_structured.store(true, Ordering::SeqCst);
            cloud.gate_next_structured.store(true, Ordering::SeqCst);

            let local_entered = local.structured_entered.notified();
            let cloud_entered = cloud.structured_entered.notified();
            let local_cancelled = local.structured_cancelled.notified();
            let cloud_cancelled = cloud.structured_cancelled.notified();
            tokio::pin!(
                local_entered,
                cloud_entered,
                local_cancelled,
                cloud_cancelled
            );

            let mut review_stream = coordinator.start_document_review(StartDocumentReviewRequest {
                document_id: doc_id.clone(),
                title: Title::parse("Harbor").unwrap(),
                content: chapter_md.clone(),
                passages: vec![],
                active_passage_hashes: None,
                agents: Some(vec![BackgroundAgent::WeakProse]),
            });

            let first_was_local = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::select! {
                    () = &mut local_entered => true,
                    () = &mut cloud_entered => false,
                }
            })
            .await
            .expect("pause review variant A must start");

            coordinator
                .update_cloud_consent(CloudConsentUpdate {
                    granted: false,
                    disclosure_version: None,
                })
                .await
                .unwrap();

            if first_was_local {
                saw_pause_local_first = true;
                tokio::time::timeout(Duration::from_secs(2), local_cancelled)
                    .await
                    .expect("mixed pause review A/B must cancel on consent withdrawal");
                while review_stream.recv().await.is_some() {}
                assert_eq!(
                    cloud.structured_calls.load(Ordering::SeqCst),
                    0,
                    "cloud pause review variant B must make zero proxy calls after withdrawal"
                );
            } else {
                saw_pause_cloud_first = true;
                tokio::time::timeout(Duration::from_secs(2), cloud_cancelled)
                    .await
                    .expect("in-flight cloud pause review variant A must cancel on withdrawal");
                while review_stream.recv().await.is_some() {}
                assert_eq!(local.structured_calls.load(Ordering::SeqCst), 0);
            }
            local.gate_next_structured.store(false, Ordering::SeqCst);
            cloud.gate_next_structured.store(false, Ordering::SeqCst);
        }
        assert!(
            saw_pause_local_first && saw_pause_cloud_first,
            "expected to observe both local-first and cloud-first pause A/B orders"
        );

        // 3. Chat A/B (local baseline + cloud challenger): verify BOTH orders.
        let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000076").unwrap();
        agent_store
            .create_thread(NewThread {
                id: tid.clone(),
                document_id: doc_id.clone(),
                document_title: Title::parse("Harbor").unwrap(),
                finding_id: None,
                pinned_finding: None,
                title: Title::parse("Mixed A/B").unwrap(),
            })
            .await
            .unwrap();

        let mut saw_chat_local_first = false;
        let mut saw_chat_cloud_first = false;
        for idx in 0u32..32 {
            if saw_chat_local_first && saw_chat_cloud_first {
                break;
            }
            coordinator
                .update_cloud_consent(CloudConsentUpdate {
                    granted: true,
                    disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
                })
                .await
                .unwrap();
            <AgentCoordinator as AbTrialService>::configure_ab_trial(
                &coordinator,
                AbTrialConfigureRequest {
                    mode: AbTrialMode::Conversation,
                    challenger_model: Some("foundry-gpt-6-luna".to_owned()),
                    challenger_prompt: None,
                    sampling_percent: 100,
                    max_samples: Some(5),
                    duration_hours: None,
                    ends_at: None,
                },
            )
            .await
            .unwrap();

            local.chat_calls.store(0, Ordering::SeqCst);
            cloud.chat_calls.store(0, Ordering::SeqCst);
            local.gate_next_chat.store(true, Ordering::SeqCst);
            cloud.gate_next_chat.store(true, Ordering::SeqCst);

            let local_entered = local.chat_entered.notified();
            let cloud_entered = cloud.chat_entered.notified();
            let local_dropped = local.chat_dropped.notified();
            let cloud_dropped = cloud.chat_dropped.notified();
            tokio::pin!(local_entered, cloud_entered, local_dropped, cloud_dropped);

            let mut turn_stream = coordinator
                .start_thread_turn(StartThreadTurnRequest {
                    thread_id: tid.clone(),
                    turn_id: TurnId::parse(&format!(
                        "c0000000-0000-4000-8000-0000000076{:02}",
                        idx + 1
                    ))
                    .unwrap(),
                    initiator: TurnInitiator::Writer,
                    message: "Tighten the opening.".to_owned(),
                    document_title: Title::parse("Harbor").unwrap(),
                    document_content: Markdown::parse("The lantern swung in the gale.\n").unwrap(),
                    document_scope: None,
                    cursor_offset: None,
                    selection: None,
                    artifacts: vec![],
                    context_documents: vec![],
                    scripted_override: None,
                })
                .await
                .unwrap();

            let first_was_local = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::select! {
                    () = &mut local_entered => true,
                    () = &mut cloud_entered => false,
                }
            })
            .await
            .expect("chat A/B variant A must start");

            coordinator
                .update_cloud_consent(CloudConsentUpdate {
                    granted: false,
                    disclosure_version: None,
                })
                .await
                .unwrap();

            if first_was_local {
                saw_chat_local_first = true;
                tokio::time::timeout(Duration::from_secs(2), local_dropped)
                    .await
                    .expect("mixed chat A/B turn must stop on consent withdrawal");
                while turn_stream.recv().await.is_some() {}
                assert_eq!(
                    cloud.chat_calls.load(Ordering::SeqCst),
                    0,
                    "cloud chat variant B must make zero proxy calls after withdrawal"
                );
            } else {
                saw_chat_cloud_first = true;
                tokio::time::timeout(Duration::from_secs(2), cloud_dropped)
                    .await
                    .expect("in-flight cloud chat variant A must stop on consent withdrawal");
                while turn_stream.recv().await.is_some() {}
                assert_eq!(local.chat_calls.load(Ordering::SeqCst), 0);
            }
            local.gate_next_chat.store(false, Ordering::SeqCst);
            cloud.gate_next_chat.store(false, Ordering::SeqCst);
        }
        assert!(
            saw_chat_local_first && saw_chat_cloud_first,
            "expected to observe both local-first and cloud-first chat A/B orders"
        );
        coordinator.shutdown();
    }

    #[tokio::test]
    async fn local_chat_does_not_preempt_cloud_pause_review_or_cloud_chapter_job() {
        use writer_agent_contract::enrich_cloud_model;
        use writer_domain::{Language, NewThread, Placement, TurnId};

        let local = Arc::new(TestDualProvider::new(
            "ollama",
            ModelLocality::Local,
            vec![local_installed_model("local-chat:latest")],
        ));
        let cloud = Arc::new(TestDualProvider::new(
            "proxy",
            ModelLocality::Cloud,
            vec![enrich_cloud_model("foundry-gpt-6-luna")],
        ));
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000077").unwrap();
        let chapter_md = Markdown::parse(long_chapter_prose()).unwrap();
        ws_store
            .seed_document(
                doc_id.clone(),
                Title::parse("Harbor").unwrap(),
                Placement {
                    parent_id: None,
                    before_id: None,
                },
                chapter_md.clone(),
                Language::En,
            )
            .unwrap();
        let doc_rev = ws_store.content(doc_id.clone()).await.unwrap().revision;
        for kind in [ArtifactKind::StoryNotes, ArtifactKind::Timeline] {
            agent_store.seed_artifact_slice(ArtifactSlice {
                book_root_id: doc_id.clone(),
                document_id: doc_id.clone(),
                artifact_kind: kind,
                content_hash: doc_rev.as_str().to_owned(),
                extracted_at: "2026-12-10T00:00:00Z".to_owned(),
                what_it_read: test_what_it_read(),
                audit: AuditRecord {
                    what_it_read: test_what_it_read(),
                    prompt_digest: None,
                    outcome: AuditOutcome::Completed,
                    error_code: None,
                    started_at: "2026-12-10T00:00:00Z".to_owned(),
                    completed_at: Some("2026-12-10T00:00:00Z".to_owned()),
                    metrics: None,
                    cost_usd: None,
                },
                entries: vec![],
            });
        }

        let coordinator = Arc::new(AgentCoordinator::new_with_cloud(
            ws_store,
            agent_store.clone(),
            local.clone(),
            Some(cloud.clone()),
            PromptRegistry::embedded(),
            Arc::new(FixedPowerMonitor::ac()),
            Arc::new(FixedMemoryMonitor::new(Some(32))),
        ));
        coordinator.start_chapter_worker();

        coordinator
            .update_cloud_consent(CloudConsentUpdate {
                granted: true,
                disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
            })
            .await
            .unwrap();
        // Conversation remains local; pause review and chapter review use cloud.
        <AgentCoordinator as PairWriterRuntime>::update_models(
            &coordinator,
            ModelSettingsUpdate {
                conversation: None,
                pause_review: Some("foundry-gpt-6-luna".to_owned()),
                review: Some("foundry-gpt-6-luna".to_owned()),
            },
        )
        .await
        .unwrap();

        let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000077").unwrap();
        agent_store
            .create_thread(NewThread {
                id: tid.clone(),
                document_id: doc_id.clone(),
                document_title: Title::parse("Harbor").unwrap(),
                finding_id: None,
                pinned_finding: None,
                title: Title::parse("Local chat").unwrap(),
            })
            .await
            .unwrap();

        // 1. Start a cloud pause review and run a local chat turn while it is in flight.
        cloud.gate_next_structured.store(true, Ordering::SeqCst);
        let entered = cloud.structured_entered.notified();
        tokio::pin!(entered);
        let mut review_stream = coordinator.start_document_review(StartDocumentReviewRequest {
            document_id: doc_id.clone(),
            title: Title::parse("Harbor").unwrap(),
            content: chapter_md.clone(),
            passages: vec![],
            active_passage_hashes: None,
            agents: Some(vec![BackgroundAgent::WeakProse]),
        });
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("cloud pause review should start");

        let mut chat_stream = coordinator
            .start_thread_turn(StartThreadTurnRequest {
                thread_id: tid.clone(),
                turn_id: TurnId::parse("c0000000-0000-4000-8000-000000000771").unwrap(),
                initiator: TurnInitiator::Writer,
                message: "Local question.".to_owned(),
                document_title: Title::parse("Harbor").unwrap(),
                document_content: Markdown::parse("Short draft.\n").unwrap(),
                document_scope: None,
                cursor_offset: None,
                selection: None,
                artifacts: vec![],
                context_documents: vec![],
                scripted_override: None,
            })
            .await
            .unwrap();
        while chat_stream.recv().await.is_some() {}
        assert_eq!(local.chat_calls.load(Ordering::SeqCst), 1);

        // Release cloud pause review and verify it completed (not preempted!).
        cloud.structured_release.notify_one();
        let mut done_status = None;
        while let Some(ev) = review_stream.recv().await {
            if let DocumentReviewEvent::Done { status, .. } = ev {
                done_status = Some(status);
            }
        }
        assert_eq!(
            done_status,
            Some(DocumentReviewDoneStatus::Completed),
            "local chat must not preempt an in-flight cloud pause review"
        );
        assert_eq!(cloud.structured_calls.load(Ordering::SeqCst), 1);

        // 2. Start a cloud chapter continuity job and run a local chat turn while it is in flight.
        cloud.structured_calls.store(0, Ordering::SeqCst);
        cloud.gate_next_structured.store(true, Ordering::SeqCst);
        let mut events_rx = coordinator.subscribe_events();
        let entered = cloud.structured_entered.notified();
        tokio::pin!(entered);
        coordinator.notify_chapter_settled(doc_id.clone());
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("cloud chapter job should start");

        let mut chat_stream2 = coordinator
            .start_thread_turn(StartThreadTurnRequest {
                thread_id: tid,
                turn_id: TurnId::parse("c0000000-0000-4000-8000-000000000772").unwrap(),
                initiator: TurnInitiator::Writer,
                message: "Second local question.".to_owned(),
                document_title: Title::parse("Harbor").unwrap(),
                document_content: Markdown::parse("Short draft.\n").unwrap(),
                document_scope: None,
                cursor_offset: None,
                selection: None,
                artifacts: vec![],
                context_documents: vec![],
                scripted_override: None,
            })
            .await
            .unwrap();
        while chat_stream2.recv().await.is_some() {}
        assert_eq!(local.chat_calls.load(Ordering::SeqCst), 2);

        // Release the cloud chapter job and wait for its FindingsUpdated event.
        cloud.structured_release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(WorkspaceAgentEvent::FindingsUpdated { document_id, .. }) =
                    events_rx.recv().await
                    && document_id == doc_id
                {
                    break;
                }
            }
        })
        .await
        .expect("cloud chapter job must complete without being preempted");

        // Wait past the 250ms re-enqueue delay to prove the job was not billed twice.
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert_eq!(
            cloud.structured_calls.load(Ordering::SeqCst),
            1,
            "cloud chapter job must run once and never be preempted/re-billed by local chat"
        );
        coordinator.shutdown();
    }

    #[tokio::test]
    async fn consent_withdrawal_preserves_queued_local_chapter_jobs() {
        use writer_agent_contract::enrich_cloud_model;
        use writer_domain::{Language, Placement};

        let local = Arc::new(TestDualProvider::new(
            "ollama",
            ModelLocality::Local,
            vec![local_installed_model("local-review:latest")],
        ));
        let cloud = Arc::new(TestDualProvider::new(
            "proxy",
            ModelLocality::Cloud,
            vec![enrich_cloud_model("foundry-gpt-6-luna")],
        ));
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());
        let doc1 = ItemId::parse("a0000000-0000-4000-8000-000000000078").unwrap();
        let doc2 = ItemId::parse("a0000000-0000-4000-8000-000000000079").unwrap();
        let chapter_md = Markdown::parse(long_chapter_prose()).unwrap();
        for (idx, doc_id) in [&doc1, &doc2].into_iter().enumerate() {
            ws_store
                .seed_document(
                    doc_id.clone(),
                    Title::parse(format!("Chapter {}", idx + 1)).unwrap(),
                    Placement {
                        parent_id: None,
                        before_id: None,
                    },
                    chapter_md.clone(),
                    Language::En,
                )
                .unwrap();
            let rev = ws_store.content(doc_id.clone()).await.unwrap().revision;
            for kind in [ArtifactKind::StoryNotes, ArtifactKind::Timeline] {
                agent_store.seed_artifact_slice(ArtifactSlice {
                    book_root_id: doc_id.clone(),
                    document_id: doc_id.clone(),
                    artifact_kind: kind,
                    content_hash: rev.as_str().to_owned(),
                    extracted_at: "2026-12-10T00:00:00Z".to_owned(),
                    what_it_read: test_what_it_read(),
                    audit: AuditRecord {
                        what_it_read: test_what_it_read(),
                        prompt_digest: None,
                        outcome: AuditOutcome::Completed,
                        error_code: None,
                        started_at: "2026-12-10T00:00:00Z".to_owned(),
                        completed_at: Some("2026-12-10T00:00:00Z".to_owned()),
                        metrics: None,
                        cost_usd: None,
                    },
                    entries: vec![],
                });
            }
        }

        let coordinator = Arc::new(AgentCoordinator::new_with_cloud(
            ws_store,
            agent_store,
            local.clone(),
            Some(cloud),
            PromptRegistry::embedded(),
            Arc::new(FixedPowerMonitor::ac()),
            Arc::new(FixedMemoryMonitor::new(Some(32))),
        ));
        coordinator.start_chapter_worker();

        // Grant consent while Review mode stays Local.
        coordinator
            .update_cloud_consent(CloudConsentUpdate {
                granted: true,
                disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
            })
            .await
            .unwrap();

        // Gate local job 1 so job 2 stays queued while consent is withdrawn.
        local.gate_next_structured.store(true, Ordering::SeqCst);
        let mut events_rx = coordinator.subscribe_events();
        let entered = local.structured_entered.notified();
        tokio::pin!(entered);
        coordinator.notify_chapter_settled(doc1.clone());
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("local chapter job 1 should start");
        coordinator.notify_chapter_settled(doc2.clone());

        // Withdraw consent — Review mode is Local, so neither job 1 nor queued job 2 is dropped.
        coordinator
            .update_cloud_consent(CloudConsentUpdate {
                granted: false,
                disclosure_version: None,
            })
            .await
            .unwrap();

        local.structured_release.notify_one();

        let mut completed_docs = HashSet::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while completed_docs.len() < 2 {
                if let Ok(WorkspaceAgentEvent::FindingsUpdated { document_id, .. }) =
                    events_rx.recv().await
                {
                    completed_docs.insert(document_id);
                }
            }
        })
        .await
        .expect("both active and queued local chapter jobs must finish after consent withdrawal");
        assert!(completed_docs.contains(&doc1));
        assert!(completed_docs.contains(&doc2));
        coordinator.shutdown();
    }

    #[tokio::test]
    async fn custom_proxy_alias_in_ab_trial_survives_restart_and_routes_to_cloud() {
        use writer_agent_contract::{AbTrialService, enrich_cloud_model};
        use writer_domain::{NewThread, TurnId};

        let custom_alias = "my-custom-foundry-alias";
        let local1 = Arc::new(TestDualProvider::new(
            "ollama",
            ModelLocality::Local,
            vec![local_installed_model("local-base:latest")],
        ));
        let cloud1 = Arc::new(TestDualProvider::new(
            "proxy",
            ModelLocality::Cloud,
            vec![enrich_cloud_model(custom_alias)],
        ));
        let ws_store = Arc::new(FakeWorkspaceStore::new());
        let agent_store = Arc::new(FakeAgentStore::new());

        let coord1 = AgentCoordinator::new_with_cloud(
            ws_store.clone(),
            agent_store.clone(),
            local1,
            Some(cloud1),
            PromptRegistry::embedded(),
            Arc::new(FixedPowerMonitor::ac()),
            Arc::new(FixedMemoryMonitor::new(Some(32))),
        );
        coord1
            .update_cloud_consent(CloudConsentUpdate {
                granted: true,
                disclosure_version: Some(CURRENT_CLOUD_DISCLOSURE_VERSION),
            })
            .await
            .unwrap();

        let snapshot = <AgentCoordinator as AbTrialService>::configure_ab_trial(
            &coord1,
            AbTrialConfigureRequest {
                mode: AbTrialMode::Conversation,
                challenger_model: Some(custom_alias.to_owned()),
                challenger_prompt: None,
                sampling_percent: 100,
                max_samples: Some(5),
                duration_hours: None,
                ends_at: None,
            },
        )
        .await
        .unwrap();
        let trial_cfg = snapshot.trial.expect("trial configured").config;
        assert_eq!(trial_cfg.baseline_locality, Some(ModelLocality::Local));
        assert_eq!(trial_cfg.challenger_locality, Some(ModelLocality::Cloud));

        // Simulate a service restart: fresh coordinator with empty known_cloud_models
        // and no prior list_installed_models() call.
        let local2 = Arc::new(TestDualProvider::new(
            "ollama",
            ModelLocality::Local,
            vec![local_installed_model("local-base:latest")],
        ));
        let cloud2 = Arc::new(TestDualProvider::new(
            "proxy",
            ModelLocality::Cloud,
            vec![enrich_cloud_model(custom_alias)],
        ));
        let coord2 = AgentCoordinator::new_with_cloud(
            ws_store,
            agent_store.clone(),
            local2.clone(),
            Some(cloud2.clone()),
            PromptRegistry::embedded(),
            Arc::new(FixedPowerMonitor::ac()),
            Arc::new(FixedMemoryMonitor::new(Some(32))),
        );
        let persisted = agent_store.get_settings().await.unwrap();
        coord2.initialize_settings(&persisted);

        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000080").unwrap();
        let tid = ThreadId::parse("b0000000-0000-4000-8000-000000000080").unwrap();
        agent_store
            .create_thread(NewThread {
                id: tid.clone(),
                document_id: doc_id,
                document_title: Title::parse("Harbor").unwrap(),
                finding_id: None,
                pinned_finding: None,
                title: Title::parse("Restart alias").unwrap(),
            })
            .await
            .unwrap();

        let mut stream = coord2
            .start_thread_turn(StartThreadTurnRequest {
                thread_id: tid.clone(),
                turn_id: TurnId::parse("c0000000-0000-4000-8000-000000000080").unwrap(),
                initiator: TurnInitiator::Writer,
                message: "Check cadence.".to_owned(),
                document_title: Title::parse("Harbor").unwrap(),
                document_content: Markdown::parse("The tide rose slowly.\n").unwrap(),
                document_scope: None,
                cursor_offset: None,
                selection: None,
                artifacts: vec![],
                context_documents: vec![],
                scripted_override: None,
            })
            .await
            .unwrap();
        while stream.recv().await.is_some() {}

        assert_eq!(
            local2.chat_calls.load(Ordering::SeqCst),
            1,
            "local baseline should call Ollama once"
        );
        assert_eq!(
            cloud2.chat_calls.load(Ordering::SeqCst),
            1,
            "custom non-catalog proxy alias must route to the cloud proxy after restart"
        );
        assert!(coord2.pending_comparison(&tid).is_some());

        // Withdrawing consent after restart must recognize the custom alias trial
        // as cloud, stop it, and discard the pending blind comparison.
        coord2
            .update_cloud_consent(CloudConsentUpdate {
                granted: false,
                disclosure_version: None,
            })
            .await
            .unwrap();
        let after = agent_store.get_settings().await.unwrap();
        let stopped_trial = after.active_ab_trial.expect("trial persisted");
        assert!(!stopped_trial.active);
        assert_eq!(
            stopped_trial.ended_reason,
            Some(AbTrialEndedReason::Stopped)
        );
        assert!(coord2.pending_comparison(&tid).is_none());
    }
}
