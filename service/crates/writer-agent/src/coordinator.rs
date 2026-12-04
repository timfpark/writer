//! Low-level [`ModelProvider`] transport trait, narrow
//! [`ConversationRepository`] persistence port, and [`AgentCoordinator`]
//! orchestration engine (ADR 0013 and ADR 0014).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast, mpsc, oneshot, watch};
use writer_domain::{
    AgentSettings, AuditErrorCode, AuditOutcome, AuditRecord, BackgroundAgent, BlockKind,
    Dismissal, DocumentFindings, Finding, FindingId, FindingPassage, FindingWithAudit,
    FindingsUpdate, ItemId, Markdown, NewTurn, Page, PageQuery, ReadSource as DomainReadSource,
    ReadSourceKind as DomainReadSourceKind, ReadingScope as DomainReadingScope,
    ReplyMetrics as DomainReplyMetrics, ReviewedPassageHash, SnapshotId, TextSnapshot, Thread,
    ThreadId, Title, TriggerKind, Turn, TurnAddedDocument, TurnCompletion, TurnId, TurnInitiator,
    TurnSelection, TurnStatus, WhatItRead, utc_rfc3339_now,
};

use crate::diff::compute_revival_diff;
use crate::models::{
    FixedMemoryMonitor, HostMemoryMonitor, InstalledModel, ModelMode, ModelSettings,
    ModelSettingsUpdate, ModelUpdateError, PairWriterModelsSnapshot, build_models_snapshot,
    normalize_requested_model,
};
use crate::ollama::model_matches;
use crate::power::{
    BATTERY_DUTY_BUDGET, BATTERY_DUTY_WINDOW, FixedPowerMonitor, PowerMonitor, PowerPolicyStatus,
    PowerSource,
};
use crate::prompt::{PromptMessage, PromptRegistry};
use crate::quietness::{
    CapCandidate, MAX_FINDINGS_PER_CHAPTER, MAX_PAUSE_FINDINGS_PER_SCENE, apply_scene_density_caps,
    detect_document_shape, pause_quietness_skip_reason,
};
use crate::reading::{AssembledReading, assemble_reading, count_words, format_words};
use crate::review::{
    DocumentBlock, ReviewAgentKind, ReviewPassageInput, ReviewRequest,
    SCRIPTED_REVIEW_PROMPT_VERSION, deterministic_uuid_v5, parse_structured_findings,
    pause_findings_schema, resolve_quote_in_text, scripted_review, sha256_hex,
    split_document_blocks,
};
use crate::{
    AgentFuture, ChatTurnRequest, ContextDocument, DocumentInput, FindingContext, HistoryMessage,
    HistoryRole, PairWriterStatus, ReadSource, ReadSourceKind, ReadingScope, ReplyError,
    ReplyErrorKind, ReplyMetrics, UnconfiguredProvider,
};
#[cfg(test)]
use crate::{ReplyDone, ReplyEvent, ReplyStream};

/// Context passed alongside rendered prompt messages so [`crate::ScriptedProvider`]
/// can synthesize deterministic replies without parsing XML prompt blocks.
#[derive(Debug, Clone)]
pub struct ScriptedChatHint {
    pub message: String,
    pub reading: AssembledReading,
}

/// Low-level chat completion request sent by [`AgentCoordinator`] to a
/// [`ModelProvider`].
#[derive(Debug, Clone)]
pub struct ModelChatRequest {
    pub model: Option<String>,
    pub messages: Vec<PromptMessage>,
    pub num_ctx: u32,
    pub scripted_hint: Option<ScriptedChatHint>,
}

/// Events emitted by a [`ModelProvider::stream_chat`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelStreamEvent {
    Delta(String),
    Done {
        model: String,
        metrics: Option<ReplyMetrics>,
    },
    Error(ReplyError),
}

/// Stream of [`ModelStreamEvent`] items that cancels upstream generation on drop.
pub struct ModelReplyStream {
    rx: mpsc::Receiver<ModelStreamEvent>,
}

impl ModelReplyStream {
    pub fn from_receiver(rx: mpsc::Receiver<ModelStreamEvent>) -> Self {
        Self { rx }
    }

    pub async fn recv(&mut self) -> Option<ModelStreamEvent> {
        self.rx.recv().await
    }
}

/// Low-level schema-constrained JSON completion request sent to a [`ModelProvider`].
#[derive(Debug, Clone)]
pub struct ModelStructuredRequest {
    pub model: Option<String>,
    pub messages: Vec<PromptMessage>,
    pub schema: serde_json::Value,
    pub num_ctx: u32,
    pub num_predict: u32,
    pub think_override: Option<serde_json::Value>,
}

/// Completed schema-constrained JSON response and runtime metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredCompletion {
    pub content: String,
    pub model: String,
    pub metrics: Option<ReplyMetrics>,
}

/// Low-level model runtime transport (ADR 0013), decoupled from prompt loading,
/// reading assembly, GPU scheduling, and conversation storage.
pub trait ModelProvider: Send + Sync {
    /// Short provider identifier (`"ollama"`, `"scripted"`, or `None` when unconfigured).
    fn provider_name(&self) -> Option<&'static str> {
        None
    }

    /// Initial per-mode default model names for this provider.
    fn default_models(&self) -> ModelSettings {
        ModelSettings::default()
    }

    /// Checks whether the provider can answer turns right now.
    fn status(&self) -> AgentFuture<'_, PairWriterStatus>;

    /// Checks per-mode readiness against the active [`ModelSettings`].
    fn status_for<'a>(&'a self, _models: &'a ModelSettings) -> AgentFuture<'a, PairWriterStatus> {
        self.status()
    }

    /// Lists models available on this runtime (for readiness and settings).
    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>>;

    /// Lists pulled models with runtime metadata (such as Ollama `/api/tags`
    /// size and quantization details).
    fn list_installed_models(&self) -> AgentFuture<'_, Result<Vec<InstalledModel>, ReplyError>> {
        Box::pin(async move {
            let names = self.list_models().await?;
            Ok(names
                .into_iter()
                .map(|name| InstalledModel {
                    name,
                    size_bytes: None,
                    family: None,
                    parameter_size: None,
                    quantization: None,
                })
                .collect())
        })
    }

    /// Clears cached model capability/thinking metadata (such as Ollama
    /// `/api/show`) when a mode's active model switches at runtime (ADR 0013).
    fn clear_model_metadata_cache(&self, _models: &[&str]) {}

    /// Starts streaming a chat completion. Errors detected before the stream
    /// starts return `Err`. Dropping the returned [`ModelReplyStream`] cancels
    /// generation immediately.
    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>>;

    /// Runs a schema-constrained JSON completion (Ollama `/api/chat` `format`).
    /// Dropping the returned future cancels generation immediately.
    fn complete_structured(
        &self,
        request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>>;

    /// Whether this provider renders the product prompt template (true for
    /// Ollama and real LLM providers, false for scripted/unconfigured).
    fn uses_prompt_template(&self) -> bool {
        true
    }

    /// Returns `Some(delay)` for [`crate::ScriptedProvider`] so the coordinator
    /// can run deterministic pause-review detectors with simulated latency.
    fn scripted_review_delay(&self) -> Option<Duration> {
        None
    }
}

/// Narrow async persistence port for background findings, dismissals, and
/// reviewed-passage hashes (ADR 0013 / ADR 0014).
pub trait FindingsRepository: Send + Sync {
    fn put_snapshot(
        &self,
        content: Markdown,
    ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>>;
    fn list_document_findings(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<DocumentFindings, RepositoryError>>;
    fn replace_document_findings(
        &self,
        update: FindingsUpdate,
    ) -> AgentFuture<'_, Result<Vec<Finding>, RepositoryError>>;
    fn list_dismissals(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<Vec<Dismissal>, RepositoryError>>;
    fn reviewed_hashes(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<Vec<ReviewedPassageHash>, RepositoryError>>;
    fn record_reviewed_hashes(
        &self,
        document_id: ItemId,
        hashes: Vec<ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> AgentFuture<'_, Result<(), RepositoryError>>;
}

/// One changed passage submitted to `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentReviewPassageInput {
    pub passage_id: String,
    pub index: u32,
    pub block_kind: BlockKind,
    pub text: String,
    pub content_hash: String,
}

/// Request to run a pause-triggered SSE background review on one document.
#[derive(Debug, Clone)]
pub struct StartDocumentReviewRequest {
    pub document_id: ItemId,
    pub title: Title,
    pub content: Markdown,
    pub passages: Vec<DocumentReviewPassageInput>,
    pub active_passage_hashes: Option<Vec<String>>,
    pub agents: Option<Vec<BackgroundAgent>>,
}

/// Live-session dual-layer passage anchor (ADR 0013): UTF-16 block offsets
/// plus durable `documentId`, `blockKind`, `contentHash`, `quote`, `snapshotId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFindingAnchor {
    pub document_id: ItemId,
    pub passage_id: Option<String>,
    pub block_kind: BlockKind,
    pub content_hash: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub quote: String,
    pub snapshot_id: SnapshotId,
}

/// One persisted finding paired with its live-session UTF-16 anchor.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveReviewFinding {
    pub finding: Finding,
    pub anchor: LiveFindingAnchor,
}

/// Terminal status of an SSE pause-review stream (ADR 0013 / ADR 0014).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentReviewDoneStatus {
    Completed,
    Preempted,
    Paused,
}

/// Events streamed by `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentReviewEvent {
    Finding(Box<LiveReviewFinding>),
    Done {
        status: DocumentReviewDoneStatus,
        findings_count: usize,
    },
    Error(ReplyError),
}

/// SSE subscriber stream for one pause review; dropping it cancels any
/// in-flight model call immediately.
pub struct DocumentReviewStream {
    rx: mpsc::Receiver<DocumentReviewEvent>,
}

impl DocumentReviewStream {
    pub async fn recv(&mut self) -> Option<DocumentReviewEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<DocumentReviewEvent>> {
        self.rx.poll_recv(cx)
    }
}

/// Global Pause state plus per-session `resumeAnyway` low-battery override.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PauseState {
    pub paused: bool,
    pub resume_anyway: bool,
}

/// Stream of [`WorkspaceAgentEvent`] items for `GET /api/v1/pair-writer/events`.
/// Dropping the stream ends its subscription cleanly.
pub struct WorkspaceEventStream {
    rx: mpsc::Receiver<WorkspaceAgentEvent>,
}

impl WorkspaceEventStream {
    pub async fn recv(&mut self) -> Option<WorkspaceAgentEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<WorkspaceAgentEvent>> {
        self.rx.poll_recv(cx)
    }
}

/// Workspace-wide asynchronous events broadcast on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceAgentEvent {
    FindingsUpdated {
        document_id: ItemId,
        count: usize,
    },
    PauseChanged {
        paused: bool,
        resume_anyway: bool,
    },
    PowerChanged {
        power: PowerPolicyStatus,
    },
    ThreadActivity {
        thread_id: ThreadId,
        document_id: ItemId,
        unread: bool,
        status: TurnStatus,
    },
    ModelsChanged {
        conversation: Option<String>,
        pause_review: Option<String>,
        review: Option<String>,
    },
}

/// Narrow storage error returned by [`ConversationRepository`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryError {
    NotFound,
    StreamActive,
    DuplicateTurn,
    Internal,
}

/// Narrow async persistence port for persisted conversations (ADR 0013 / ADR 0014),
/// keeping `writer-agent` independent of `writer-storage`.
pub trait ConversationRepository: Send + Sync {
    fn put_snapshot(
        &self,
        content: Markdown,
    ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>>;
    fn get_snapshot(
        &self,
        id: &SnapshotId,
    ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>>;
    fn get_thread(&self, id: ThreadId) -> AgentFuture<'_, Result<Thread, RepositoryError>>;
    fn list_turns(
        &self,
        id: ThreadId,
        page: PageQuery,
    ) -> AgentFuture<'_, Result<Page<Turn>, RepositoryError>>;
    fn begin_turn(&self, turn: NewTurn) -> AgentFuture<'_, Result<Turn, RepositoryError>>;
    fn finish_turn(&self, update: TurnCompletion)
    -> AgentFuture<'_, Result<Turn, RepositoryError>>;
}

/// Input to start a persisted turn in an existing thread.
#[derive(Debug, Clone)]
pub struct StartThreadTurnRequest {
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub initiator: TurnInitiator,
    pub message: String,
    pub document_title: Title,
    pub document_content: Markdown,
    pub document_scope: Option<ReadingScope>,
    pub cursor_offset: Option<usize>,
    pub selection: Option<String>,
    pub context_documents: Vec<StartTurnContextDocument>,
}

/// One `+ Context` document submitted with a persisted turn.
#[derive(Debug, Clone)]
pub struct StartTurnContextDocument {
    pub document_id: ItemId,
    pub title: Title,
    pub content: Markdown,
}

/// Pre-stream errors returned by [`AgentCoordinator::start_thread_turn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorError {
    NotFound,
    StreamActive,
    DuplicateTurn,
    Reply(ReplyError),
    Internal,
}

/// Initial SSE `started` payload for a persisted turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTurnStarted {
    pub turn_id: TurnId,
    pub sequence: u32,
    pub continued_against_current_draft: bool,
    pub sources: Vec<DomainReadSource>,
}

/// Events streamed for a persisted thread turn (`started` -> `delta`* -> `done`/`error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadTurnEvent {
    Started(ThreadTurnStarted),
    Delta(String),
    Done { turn: Box<Turn>, unread: bool },
    Error(ReplyError),
}

/// SSE subscriber stream for a persisted thread turn. Dropping this stream
/// does NOT cancel the turn (ADR 0012 / ADR 0014): only explicit `Stop` or
/// deleting the thread ends it early.
pub struct ThreadTurnStream {
    rx: mpsc::Receiver<ThreadTurnEvent>,
}

impl ThreadTurnStream {
    pub async fn recv(&mut self) -> Option<ThreadTurnEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<ThreadTurnEvent>> {
        self.rx.poll_recv(cx)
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
    cancel_tx: watch::Sender<CancelMode>,
    done: Arc<Notify>,
}

struct ActiveTurnGuard {
    slot: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    done: Arc<Notify>,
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
    EditedInside,
    Deleted,
}

struct ActiveReview {
    id: u64,
    document_id: ItemId,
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

/// Application-level pair-writing engine (ADR 0013): owns prompt registry,
/// reading assembly, single GPU permit, chat preemption, Pause, OS power
/// policy, per-mode [`ModelSettings`], quietness gates, density caps, and
/// workspace event broadcast.
pub struct AgentCoordinator {
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    power_monitor: Arc<dyn PowerMonitor>,
    memory_monitor: Arc<dyn HostMemoryMonitor>,
    default_models: ModelSettings,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    settings_lock: tokio::sync::Mutex<()>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    active_review: Arc<std::sync::Mutex<Option<ActiveReview>>>,
    doc_deletion_seq: Arc<std::sync::Mutex<HashMap<ItemId, u64>>>,
    next_review_id: AtomicU64,
    pause_state: Arc<std::sync::RwLock<PauseState>>,
    rate_state: Arc<std::sync::Mutex<ReviewRateState>>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    shutdown_tx: watch::Sender<bool>,
}

impl AgentCoordinator {
    pub fn new(provider: Arc<dyn ModelProvider>, prompts: PromptRegistry) -> Self {
        Self::new_with_power(provider, prompts, Arc::new(FixedPowerMonitor::ac()))
    }

    pub fn new_with_power(
        provider: Arc<dyn ModelProvider>,
        prompts: PromptRegistry,
        power_monitor: Arc<dyn PowerMonitor>,
    ) -> Self {
        Self::new_with_monitors(
            provider,
            prompts,
            power_monitor,
            Arc::new(FixedMemoryMonitor::new(None)),
        )
    }

    pub fn new_with_monitors(
        provider: Arc<dyn ModelProvider>,
        prompts: PromptRegistry,
        power_monitor: Arc<dyn PowerMonitor>,
        memory_monitor: Arc<dyn HostMemoryMonitor>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(64);
        let (shutdown_tx, _) = watch::channel(false);
        let default_models = provider.default_models();
        let model_settings = Arc::new(std::sync::RwLock::new(default_models.clone()));
        Self {
            provider,
            prompts: Arc::new(prompts),
            power_monitor,
            memory_monitor,
            default_models,
            model_settings,
            settings_lock: tokio::sync::Mutex::new(()),
            gpu_permit: Arc::new(Semaphore::new(1)),
            active_turn: Arc::new(std::sync::Mutex::new(None)),
            active_review: Arc::new(std::sync::Mutex::new(None)),
            doc_deletion_seq: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_review_id: AtomicU64::new(1),
            pause_state: Arc::new(std::sync::RwLock::new(PauseState::default())),
            rate_state: Arc::new(std::sync::Mutex::new(ReviewRateState::default())),
            events_tx,
            shutdown_tx,
        }
    }

    pub fn unconfigured() -> Self {
        Self::new(Arc::new(UnconfiguredProvider), PromptRegistry::embedded())
    }

    /// Initializes Pause and per-mode [`ModelSettings`] from persisted
    /// `AgentStore` settings on startup (ADR 0013 / ADR 0014).
    pub fn initialize_settings(&self, settings: &AgentSettings) {
        self.initialize_pause(settings.paused);
        let resolved = self.default_models.with_persisted_overrides(settings);
        let mut guard = self
            .model_settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = resolved;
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

    /// Serializes read-modify-write persistence and in-memory application of
    /// `AgentSettings` across concurrent Pause and model-switch requests so
    /// neither overwrites the other on disk or diverges from memory.
    pub async fn lock_settings(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.settings_lock.lock().await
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
        WorkspaceEventStream { rx }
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
        raw.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited)
    }

    pub async fn status(&self) -> PairWriterStatus {
        let active_models = self.model_settings();
        let mut status = self.provider.status_for(&active_models).await;
        let pause = self.pause_state();
        let power = self.power_status().await;
        status.paused = pause.paused;
        status.resume_anyway = pause.resume_anyway;
        status.power = power;
        status
    }

    pub async fn list_models(&self) -> Result<Vec<String>, ReplyError> {
        self.provider.list_models().await
    }

    /// Returns pulled models enriched with ADR 0010 measurements, active per-mode
    /// model choices, per-mode readiness, and host memory warnings.
    pub async fn models_snapshot(&self) -> PairWriterModelsSnapshot {
        let active = self.model_settings();
        let status = self.provider.status_for(&active).await;
        let installed = self.provider.list_installed_models().await.ok();
        let machine_memory_gb = self.memory_monitor.total_memory_gb().await;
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
            installed,
            machine_memory_gb,
        )
    }

    /// Validates a runtime model update against the provider's pulled model list
    /// (`/api/tags`), returning normalized model names and the fresh installed list.
    pub async fn validate_model_update(
        &self,
        update: &ModelSettingsUpdate,
    ) -> Result<(ModelSettingsUpdate, Vec<InstalledModel>), ModelUpdateError> {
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

        let installed = self
            .provider
            .list_installed_models()
            .await
            .map_err(|err| ModelUpdateError::Unavailable { detail: err.detail })?;

        let provider_label = self
            .provider
            .provider_name()
            .unwrap_or("the configured provider")
            .to_owned();

        for (mode, requested) in normalized.iter() {
            if !installed
                .iter()
                .any(|entry| model_matches(&entry.name, requested))
            {
                return Err(ModelUpdateError::ModelNotPulled {
                    mode,
                    provider: provider_label,
                });
            }
        }

        Ok((normalized, installed))
    }

    /// Applies a previously validated model update to `Arc<RwLock<ModelSettings>>`,
    /// clears cached `/api/show` thinking metadata for affected modes, and emits
    /// a `modelsChanged` workspace event (ADR 0013).
    pub fn apply_model_update(&self, update: &ModelSettingsUpdate) -> ModelSettings {
        let mut to_clear: Vec<String> = Vec::new();
        let updated = {
            let mut guard = self
                .model_settings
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

    /// Test-only stateless streaming helper used by provider unit tests to
    /// exercise reading assembly, prompt rendering, and drop cancellation
    /// without a persistence repository.
    #[cfg(test)]
    pub(crate) async fn test_reply(
        &self,
        request: ChatTurnRequest,
    ) -> Result<ReplyStream, ReplyError> {
        let reading = assemble_reading(&request);
        let prompt = self.prompts.conversation();
        let messages = prompt.render_messages(&reading, &request.message);
        let extra_words =
            count_words(&request.message) + reading.selection.as_deref().map_or(0, count_words);
        let num_ctx = context_for_words(reading.total_words.saturating_add(extra_words), 2_000);

        let uses_prompt = self.provider.uses_prompt_template();
        let prompt_version = uses_prompt.then(|| prompt.version());
        let sources = reading.sources.clone();

        let permit = self
            .gpu_permit
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "The pair writer is shutting down.".to_owned(),
            })?;

        let active_model = self.model_settings().conversation;
        let mut model_stream = self
            .provider
            .stream_chat(ModelChatRequest {
                model: active_model,
                messages,
                num_ctx,
                scripted_hint: Some(ScriptedChatHint {
                    message: request.message,
                    reading,
                }),
            })
            .await?;

        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            let _permit = permit;
            loop {
                let next = tokio::select! {
                    biased;
                    () = tx.closed() => {
                        // Provisional stateless endpoint cancels on SSE disconnect.
                        drop(model_stream);
                        return;
                    }
                    ev = model_stream.recv() => ev,
                };
                match next {
                    Some(ModelStreamEvent::Delta(text)) => {
                        if tx.send(ReplyEvent::Delta(text)).await.is_err() {
                            return;
                        }
                    }
                    Some(ModelStreamEvent::Done { model, metrics }) => {
                        let _ = tx
                            .send(ReplyEvent::Done(ReplyDone {
                                model,
                                prompt_version,
                                sources,
                                metrics,
                            }))
                            .await;
                        return;
                    }
                    Some(ModelStreamEvent::Error(err)) => {
                        let _ = tx.send(ReplyEvent::Error(err)).await;
                        return;
                    }
                    None => {
                        return;
                    }
                }
            }
        });

        Ok(ReplyStream::from_receiver(rx))
    }

    /// Starts a persisted conversation turn in `request.thread_id` (ADR 0014).
    ///
    /// Preparation and streaming run inside a spawned task owning the
    /// [`ActiveTurnGuard`], returning the SSE receiver over a oneshot so a
    /// dropped HTTP request mid-preparation can never leak the workspace-wide
    /// active-turn slot or leave an orphaned `streaming` turn behind.
    pub async fn start_thread_turn(
        &self,
        repo: Arc<dyn ConversationRepository>,
        request: StartThreadTurnRequest,
    ) -> Result<ThreadTurnStream, CoordinatorError> {
        let (cancel_tx, cancel_rx) = watch::channel(CancelMode::Running);
        let done = Arc::new(Notify::new());

        // Enforce one active streaming turn across the workspace at a time,
        // and immediately preempt any in-flight background review (ADR 0013).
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
                cancel_tx,
                done: Arc::clone(&done),
            });
        }
        self.cancel_active_review(ReviewCancelReason::PreemptedByChat);

        let active_guard = ActiveTurnGuard {
            slot: Arc::clone(&self.active_turn),
            done,
            permit: None,
            released: false,
        };
        let (ready_tx, ready_rx) = oneshot::channel();
        let provider = Arc::clone(&self.provider);
        let prompts = Arc::clone(&self.prompts);
        let model_settings = Arc::clone(&self.model_settings);
        let gpu_permit = Arc::clone(&self.gpu_permit);
        let events_tx = self.events_tx.clone();

        tokio::spawn(async move {
            run_thread_turn_task(
                provider,
                prompts,
                model_settings,
                gpu_permit,
                events_tx,
                repo,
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
        repo: Arc<dyn FindingsRepository>,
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
        let provider = Arc::clone(&self.provider);
        let prompts = Arc::clone(&self.prompts);
        let model_settings = Arc::clone(&self.model_settings);
        let power_monitor = Arc::clone(&self.power_monitor);
        let gpu_permit = Arc::clone(&self.gpu_permit);
        let active_turn = Arc::clone(&self.active_turn);
        let active_review = Arc::clone(&self.active_review);
        let doc_deletion_seq = Arc::clone(&self.doc_deletion_seq);
        let pause_state = Arc::clone(&self.pause_state);
        let rate_state = Arc::clone(&self.rate_state);
        let events_tx = self.events_tx.clone();

        tokio::spawn(async move {
            run_document_review_task(
                review_id,
                start_deletion_seq,
                provider,
                prompts,
                model_settings,
                power_monitor,
                gpu_permit,
                active_turn,
                active_review,
                doc_deletion_seq,
                pause_state,
                rate_state,
                events_tx,
                repo,
                request,
                tx,
            )
            .await;
        });

        DocumentReviewStream { rx }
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
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    gpu_permit: Arc<Semaphore>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    repo: Arc<dyn ConversationRepository>,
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
    let thread = match thread_res.map_err(map_repo_err) {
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
        artifacts: Vec::new(),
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
    let prompt = prompts.conversation();
    let messages = prompt.render_messages(&reading, &request.message);
    let extra_words =
        count_words(&request.message) + reading.selection.as_deref().map_or(0, count_words);
    let num_ctx = context_for_words(reading.total_words.saturating_add(extra_words), 2_000);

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

    let active_conversation_model = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .conversation
        .clone();

    let Some(stream_res) = await_pre_begin(
        provider.stream_chat(ModelChatRequest {
            model: active_conversation_model.clone(),
            messages,
            num_ctx,
            scripted_hint: Some(ScriptedChatHint {
                message: request.message.clone(),
                reading: reading.clone(),
            }),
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

    let what_it_read = WhatItRead {
        sources: domain_sources.clone(),
        reason,
        trigger,
        model: initial_model,
        prompt_version: prompt_version.clone(),
        total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
        dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
    };

    let selection = reading
        .selection
        .as_ref()
        .map(|text| TurnSelection { text: text.clone() });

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
        .map_err(map_repo_err)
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
    let _ = ready_tx.send(Ok(ThreadTurnStream { rx: sse_rx }));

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

#[allow(clippy::too_many_arguments)]
async fn run_document_review_task(
    review_id: u64,
    start_deletion_seq: u64,
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    power_monitor: Arc<dyn PowerMonitor>,
    gpu_permit: Arc<Semaphore>,
    active_turn: Arc<std::sync::Mutex<Option<ActiveTurn>>>,
    active_review: Arc<std::sync::Mutex<Option<ActiveReview>>>,
    doc_deletion_seq: Arc<std::sync::Mutex<HashMap<ItemId, u64>>>,
    pause_state: Arc<std::sync::RwLock<PauseState>>,
    rate_state: Arc<std::sync::Mutex<ReviewRateState>>,
    events_tx: broadcast::Sender<WorkspaceAgentEvent>,
    repo: Arc<dyn FindingsRepository>,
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

    // 1. Check Pause & OS power / low-battery auto-pause before any model work.
    let pause = *pause_state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let raw_power = power_monitor.read().await;
    let duty_limited = {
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

    // 2. Stop review while a chat reply streams (ADR 0012 / ADR 0013).
    let chat_streaming = active_turn
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    if chat_streaming {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            "preempting pause review: chat reply is streaming"
        );
        send_done(&tx, DocumentReviewDoneStatus::Preempted, 0).await;
        return;
    }

    // 3. Enforce battery 10% duty-cycle cap and per-document period cap.
    if policy.duty_cycle_limited {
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

    // 6. Skip unchanged passages whose (documentId, passageContentHash, agent, promptVersion)
    //    is already persisted (ADR 0013 / ADR 0014) — zero model calls.
    let uses_prompt = provider.uses_prompt_template();
    let prompt_template = prompts.pause_review();
    let prompt_version = if uses_prompt {
        prompt_template.version()
    } else {
        SCRIPTED_REVIEW_PROMPT_VERSION.to_owned()
    };
    let prompt_digest = uses_prompt.then(|| prompt_template.full_digest.clone());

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

    let unreviewed_passages: Vec<DocumentReviewPassageInput> = passages
        .iter()
        .filter(|p| {
            active_agents.iter().any(|agent| {
                !reviewed_set.contains(&(p.content_hash.as_str(), *agent, prompt_version.as_str()))
            })
        })
        .cloned()
        .collect();

    if unreviewed_passages.is_empty() {
        tracing::debug!(
            document_id = request.document_id.as_str(),
            "skipping pause review: all requested passages already reviewed"
        );
        send_done(&tx, DocumentReviewDoneStatus::Completed, 0).await;
        return;
    }

    let unreviewed_agents: Vec<BackgroundAgent> = active_agents
        .iter()
        .copied()
        .filter(|agent| {
            unreviewed_passages.iter().any(|p| {
                !reviewed_set.contains(&(p.content_hash.as_str(), *agent, prompt_version.as_str()))
            })
        })
        .collect();

    // 7. Register active review for preemption / Pause / edit-inside / delete
    //    cancellation and acquire the single GPU execution permit.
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

    // Re-check delete, chat turn, and Pause after registration to close any
    // check-then-register race.
    if is_doc_deleted() {
        send_done(&tx, DocumentReviewDoneStatus::Preempted, 0).await;
        return;
    }
    let chat_active_now = active_turn
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    if chat_active_now {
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

    let permit = tokio::select! {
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
    let permit = permit;

    // 8. Run provider (scripted or schema-constrained Ollama) under cancellation.
    //    Once the model call starts, `rate_guard` ensures GPU elapsed time and the
    //    per-document review count are recorded even on cancel, disconnect, or error.
    let started_at = utc_rfc3339_now();
    let on_battery = raw_power.source == PowerSource::Battery;
    let mut rate_guard: ReviewRateGuard;
    let snapshot_id = sha256_snapshot_id(request.content.as_str().as_bytes());
    let doc_words = u32::try_from(count_words(request.content.as_str())).unwrap_or(u32::MAX);
    let scope_phrase = if unreviewed_passages.len() == 1 {
        "1 changed paragraph".to_owned()
    } else {
        format!("{} changed paragraphs", unreviewed_passages.len())
    };

    let active_models_now = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    type FindingCandidate = CapCandidate<(LiveReviewFinding, AuditRecord)>;
    let (candidates, metrics, model_name): (Vec<FindingCandidate>, Option<ReplyMetrics>, String) =
        if let Some(delay) = provider.scripted_review_delay() {
            let status_info = provider.status_for(&active_models_now).await;
            if !status_info.modes.pause_review.ready {
                let _ = tx
                    .send(DocumentReviewEvent::Error(ReplyError {
                        kind: ReplyErrorKind::Unavailable,
                        detail: status_info.modes.pause_review.detail.unwrap_or_else(|| {
                            "The configured pair-writer model is not installed.".to_owned()
                        }),
                    }))
                    .await;
                return;
            }
            rate_guard = ReviewRateGuard {
                rate_state: Arc::clone(&rate_state),
                document_id: request.document_id.clone(),
                started: Instant::now(),
                on_battery,
                recorded: false,
            };
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    () = tx.closed() => return,
                    _ = cancel_rx.changed() => {
                        let status = cancel_to_done_status(*cancel_rx.borrow());
                        send_done(&tx, status, 0).await;
                        return;
                    }
                    () = tokio::time::sleep(delay) => {}
                }
            }
            if *cancel_rx.borrow() != ReviewCancelReason::Running {
                let status = cancel_to_done_status(*cancel_rx.borrow());
                send_done(&tx, status, 0).await;
                return;
            }

            let model_name = status_info
                .modes
                .pause_review
                .model
                .unwrap_or_else(|| "scripted-pair-writer".to_owned());
            let review_req = ReviewRequest {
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
            };
            let resp = scripted_review(&review_req, &model_name);
            let completed_at = utc_rfc3339_now();
            let mut built = Vec::new();
            for item in resp.items {
                let agent = map_provisional_agent(item.agent);
                if !unreviewed_agents.contains(&agent) {
                    continue;
                }
                let matching_passage = unreviewed_passages
                    .iter()
                    .find(|p| p.passage_id == item.anchor.passage_id);
                let block_kind = matching_passage.map_or(BlockKind::Paragraph, |p| p.block_kind);
                let passage_index = matching_passage.map_or(0, |p| p.index);
                let quote = item.anchor.quote.clone();
                let quote_sha = sha256_hex(quote.as_bytes());
                let fid = FindingId::parse(&item.finding_id).unwrap_or_else(|_| {
                    FindingId::parse(&deterministic_uuid_v5(
                        agent.as_str(),
                        &item.anchor.passage_id,
                        &quote,
                    ))
                    .expect("valid uuid")
                });
                let confidence = (f64::from(item.confidence) / 100.0).clamp(0.0, 1.0);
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
                    reason: format!("Pause review by {} on {}", agent.label(), scope_phrase),
                    trigger: TriggerKind::TypingPause,
                    model: model_name.clone(),
                    prompt_version: Some(prompt_version.clone()),
                    total_words: doc_words,
                    dropped_history_turns: 0,
                };
                let finding = Finding {
                    id: fid,
                    document_id: request.document_id.clone(),
                    agent,
                    category: agent.category(),
                    confidence,
                    note: item.note,
                    passages: vec![FindingPassage {
                        document_id: request.document_id.clone(),
                        content_hash: item.anchor.content_hash.clone(),
                        block_kind,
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
                    metrics: None,
                };
                let live = LiveReviewFinding {
                    finding,
                    anchor: LiveFindingAnchor {
                        document_id: request.document_id.clone(),
                        passage_id: Some(item.anchor.passage_id.clone()),
                        block_kind,
                        content_hash: item.anchor.content_hash,
                        start_offset: item.anchor.start_offset,
                        end_offset: item.anchor.end_offset,
                        quote,
                        snapshot_id: snapshot_id.clone(),
                    },
                };
                let scene_index = scene_for_passage(
                    &live.anchor.content_hash,
                    Some(&live.anchor.quote),
                    Some(passage_index),
                );
                built.push(CapCandidate {
                    agent,
                    quote_sha256: quote_sha,
                    passage_key: item.anchor.passage_id,
                    scene_index,
                    passage_index,
                    start_offset: live.anchor.start_offset,
                    end_offset: live.anchor.end_offset,
                    confidence,
                    item: (live, audit),
                });
            }
            (built, None, model_name)
        } else {
            // Real LLM provider: schema-constrained structured JSON via `/api/chat` `format`.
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
            // Always give Ollama's structured grammar all five pause kinds matching
            // `pause-combined-focused.txt` so it never mislabels one agent's finding
            // under another kind when a subset is requested; `parse_structured_findings`
            // filters strictly to `unreviewed_agents`.
            let schema = pause_findings_schema(&BackgroundAgent::PAUSE_AGENTS);
            let num_ctx = context_for_words(doc_words as usize, 2_048);

            let mut last_err: Option<ReplyError> = None;
            let mut parsed_result = None;
            let mut final_model = String::new();
            let mut final_metrics: Option<ReplyMetrics> = None;

            rate_guard = ReviewRateGuard {
                rate_state: Arc::clone(&rate_state),
                document_id: request.document_id.clone(),
                started: Instant::now(),
                on_battery,
                recorded: false,
            };

            // Bounded JSON-parse retry (at most 1 retry per ADR 0013).
            for attempt in 0..2 {
                let fut = provider.complete_structured(ModelStructuredRequest {
                    model: active_models_now.pause_review.clone(),
                    messages: messages.clone(),
                    schema: schema.clone(),
                    num_ctx,
                    num_predict: 2_048,
                    think_override: None,
                });
                let completion = tokio::select! {
                    biased;
                    () = tx.closed() => return,
                    _ = cancel_rx.changed() => {
                        let status = cancel_to_done_status(*cancel_rx.borrow());
                        send_done(&tx, status, 0).await;
                        return;
                    }
                    res = fut => match res {
                        Ok(c) => c,
                        Err(err) => {
                            let _ = tx.send(DocumentReviewEvent::Error(err)).await;
                            return;
                        }
                    }
                };
                final_model = completion.model;
                final_metrics = completion.metrics;
                match parse_structured_findings(&completion.content, &unreviewed_agents) {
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
                let _ = tx
                    .send(DocumentReviewEvent::Error(last_err.unwrap_or_else(|| {
                        ReplyError {
                            kind: ReplyErrorKind::UpstreamFailed,
                            detail: "The pair writer returned malformed findings JSON.".to_owned(),
                        }
                    })))
                    .await;
                return;
            };

            let completed_at = utc_rfc3339_now();
            let domain_metrics = final_metrics.clone().map(to_domain_metrics);
            let mut built = Vec::new();
            for (idx, item) in parsed_findings.into_iter().enumerate() {
                let Some(resolved) = anchor_parsed_finding(
                    &request.document_id,
                    &item.quotes,
                    &passages,
                    &doc_blocks,
                ) else {
                    continue;
                };
                let confidence = (0.95 - (idx as f64) * 0.05).clamp(0.5, 0.99);
                let quote = resolved.quote.clone();
                let quote_sha = sha256_hex(quote.as_bytes());
                let passage_key = resolved
                    .passage_id
                    .clone()
                    .unwrap_or_else(|| resolved.content_hash.clone());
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
                        content_hash: resolved.content_hash.clone(),
                        block_kind: resolved.block_kind,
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
                };
                let live = LiveReviewFinding {
                    finding,
                    anchor: LiveFindingAnchor {
                        document_id: request.document_id.clone(),
                        passage_id: resolved.passage_id,
                        block_kind: resolved.block_kind,
                        content_hash: resolved.content_hash,
                        start_offset: resolved.start_offset,
                        end_offset: resolved.end_offset,
                        quote,
                        snapshot_id: snapshot_id.clone(),
                    },
                };
                let scene_index = scene_for_passage(
                    &live.anchor.content_hash,
                    Some(&live.anchor.quote),
                    Some(resolved.passage_index),
                );
                built.push(CapCandidate {
                    agent: item.agent,
                    quote_sha256: quote_sha,
                    passage_key,
                    scene_index,
                    passage_index: resolved.passage_index,
                    start_offset: live.anchor.start_offset,
                    end_offset: live.anchor.end_offset,
                    confidence,
                    item: (live, audit),
                });
            }
            (built, final_metrics, final_model)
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
        ReviewCancelReason::Paused => DocumentReviewDoneStatus::Paused,
        ReviewCancelReason::PreemptedByChat
        | ReviewCancelReason::EditedInside
        | ReviewCancelReason::Deleted
        | ReviewCancelReason::Running => DocumentReviewDoneStatus::Preempted,
    }
}

const fn map_provisional_agent(agent: ReviewAgentKind) -> BackgroundAgent {
    match agent {
        ReviewAgentKind::WeakProse => BackgroundAgent::WeakProse,
        ReviewAgentKind::Clarity => BackgroundAgent::Clarity,
        ReviewAgentKind::OpenQuestions => BackgroundAgent::OpenQuestions,
        ReviewAgentKind::PovTense => BackgroundAgent::PovAndTense,
        ReviewAgentKind::Repetition => BackgroundAgent::Repetition,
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
    passages: &[DocumentReviewPassageInput],
    doc_blocks: &[crate::review::DocumentBlock],
) -> Option<ResolvedQuoteAnchor> {
    for (_, raw_quote) in quotes {
        // Prefer explicitly submitted passages first so `passageId` matches live editor blocks.
        for p in passages {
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

fn map_repo_err(err: RepositoryError) -> CoordinatorError {
    match err {
        RepositoryError::NotFound => CoordinatorError::NotFound,
        RepositoryError::StreamActive => CoordinatorError::StreamActive,
        RepositoryError::DuplicateTurn => CoordinatorError::DuplicateTurn,
        RepositoryError::Internal => CoordinatorError::Internal,
    }
}

fn map_reply_error_code(kind: ReplyErrorKind) -> AuditErrorCode {
    match kind {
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
    repo: &dyn ConversationRepository,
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
            .map_err(map_repo_err)?;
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
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    SnapshotId::parse(&hex).expect("SHA-256 hex digest is 64 lowercase hex characters")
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
    use writer_domain::Thread;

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
                let mode = crate::ModeReadiness {
                    ready: true,
                    model: Some("blocking-test".to_owned()),
                    issue: None,
                    detail: None,
                };
                PairWriterStatus {
                    ready: true,
                    provider: Some("blocking".to_owned()),
                    model: Some("blocking-test".to_owned()),
                    issue: None,
                    detail: None,
                    modes: crate::PairWriterModes {
                        conversation: mode.clone(),
                        pause_review: mode.clone(),
                        review: mode,
                    },
                    paused: false,
                    resume_anyway: false,
                    power: crate::RawPowerReading::default().evaluate_policy(false, false, false),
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

    struct MemoryRepo {
        thread: std::sync::Mutex<Thread>,
        turns: std::sync::Mutex<Vec<Turn>>,
    }

    impl MemoryRepo {
        fn new(thread_id: ThreadId, doc_id: ItemId) -> Self {
            Self {
                thread: std::sync::Mutex::new(Thread {
                    id: thread_id,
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
                }),
                turns: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl ConversationRepository for MemoryRepo {
        fn put_snapshot(
            &self,
            _content: Markdown,
        ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::Internal) })
        }

        fn get_snapshot(
            &self,
            _id: &SnapshotId,
        ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::NotFound) })
        }

        fn get_thread(&self, _id: ThreadId) -> AgentFuture<'_, Result<Thread, RepositoryError>> {
            let thread = self.thread.lock().unwrap().clone();
            Box::pin(async move { Ok(thread) })
        }

        fn list_turns(
            &self,
            _id: ThreadId,
            _page: PageQuery,
        ) -> AgentFuture<'_, Result<Page<Turn>, RepositoryError>> {
            let items = self.turns.lock().unwrap().clone();
            Box::pin(async move {
                Ok(Page {
                    items,
                    next_cursor: None,
                })
            })
        }

        fn begin_turn(&self, input: NewTurn) -> AgentFuture<'_, Result<Turn, RepositoryError>> {
            let mut thread = self.thread.lock().unwrap();
            let mut turns = self.turns.lock().unwrap();
            if thread.streaming {
                return Box::pin(async { Err(RepositoryError::StreamActive) });
            }
            if turns.iter().any(|t| t.id == input.id) {
                return Box::pin(async { Err(RepositoryError::DuplicateTurn) });
            }
            assert!(
                !input.snapshots.is_empty(),
                "coordinator should pass inline snapshot contents into begin_turn"
            );
            thread.streaming = true;
            let seq = turns.len() as u32 + 1;
            thread.turn_count = seq;
            let turn = Turn {
                id: input.id,
                thread_id: input.thread_id,
                sequence: seq,
                initiator: input.initiator,
                user_message: input.user_message,
                assistant_reply: String::new(),
                status: TurnStatus::Streaming,
                error_code: None,
                draft_snapshot_id: input.draft_snapshot_id,
                continued_against_current_draft: input.continued_against_current_draft,
                selection: input.selection,
                added_documents: input.added_documents,
                what_it_read: input.what_it_read,
                created_at: "2026-12-01T00:00:01Z".to_owned(),
                completed_at: None,
            };
            turns.push(turn.clone());
            Box::pin(async move { Ok(turn) })
        }

        fn finish_turn(
            &self,
            update: TurnCompletion,
        ) -> AgentFuture<'_, Result<Turn, RepositoryError>> {
            let mut thread = self.thread.lock().unwrap();
            let mut turns = self.turns.lock().unwrap();
            let turn = turns
                .iter_mut()
                .find(|t| t.id == update.turn_id && t.status == TurnStatus::Streaming)
                .expect("streaming turn");
            turn.assistant_reply = update.assistant_reply;
            turn.status = update.status;
            turn.completed_at = Some("2026-12-01T00:00:02Z".to_owned());
            thread.streaming = false;
            let out = turn.clone();
            Box::pin(async move { Ok(out) })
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
        let coordinator = Arc::new(AgentCoordinator::new(provider, PromptRegistry::embedded()));
        let thread_id = ThreadId::parse("b0000000-0000-4000-8000-000000000001").unwrap();
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000001").unwrap();
        let repo = Arc::new(MemoryRepo::new(thread_id.clone(), doc_id));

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
            context_documents: vec![],
        };

        // Start a turn that blocks inside `provider.stream_chat`, then drop its future.
        let coord_clone = Arc::clone(&coordinator);
        let repo_clone: Arc<dyn ConversationRepository> = repo.clone();
        let req1 = make_req(1);
        let handle =
            tokio::spawn(async move { coord_clone.start_thread_turn(repo_clone, req1).await });
        entered.notified().await;
        handle.abort();
        let _ = handle.await;

        // Wait briefly for the spawned task to observe `ready_tx.closed()` and drop its guard.
        let mut started = None;
        for _ in 0..50 {
            match coordinator
                .start_thread_turn(repo.clone(), make_req(2))
                .await
            {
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
        assert_eq!(repo.turns.lock().unwrap().len(), 1);
        assert!(!repo.thread.lock().unwrap().streaming);
    }

    struct GatedReviewProvider {
        entered: Option<Arc<Notify>>,
        release: Option<Arc<Notify>>,
        response_json: String,
    }

    impl ModelProvider for GatedReviewProvider {
        fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
            Box::pin(async {
                let mode = crate::ModeReadiness {
                    ready: true,
                    model: Some("gated-review".to_owned()),
                    issue: None,
                    detail: None,
                };
                PairWriterStatus {
                    ready: true,
                    provider: Some("gated".to_owned()),
                    model: Some("gated-review".to_owned()),
                    issue: None,
                    detail: None,
                    modes: crate::PairWriterModes {
                        conversation: mode.clone(),
                        pause_review: mode.clone(),
                        review: mode,
                    },
                    paused: false,
                    resume_anyway: false,
                    power: crate::power::RawPowerReading::default()
                        .evaluate_policy(false, false, false),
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

    struct GatedFindingsRepo {
        dismissals_entered: Option<Arc<Notify>>,
        dismissals_release: Option<Arc<Notify>>,
        replace_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FindingsRepository for GatedFindingsRepo {
        fn put_snapshot(
            &self,
            _content: Markdown,
        ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::Internal) })
        }

        fn list_document_findings(
            &self,
            _document_id: ItemId,
        ) -> AgentFuture<'_, Result<DocumentFindings, RepositoryError>> {
            Box::pin(async {
                Ok(DocumentFindings {
                    items: vec![],
                    reader_reaction: None,
                })
            })
        }

        fn replace_document_findings(
            &self,
            _update: FindingsUpdate,
        ) -> AgentFuture<'_, Result<Vec<Finding>, RepositoryError>> {
            self.replace_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(vec![]) })
        }

        fn list_dismissals(
            &self,
            _document_id: ItemId,
        ) -> AgentFuture<'_, Result<Vec<Dismissal>, RepositoryError>> {
            let entered = self.dismissals_entered.clone();
            let release = self.dismissals_release.clone();
            Box::pin(async move {
                if let Some(notify) = entered {
                    notify.notify_one();
                }
                if let Some(gate) = release {
                    gate.notified().await;
                }
                Ok(vec![])
            })
        }

        fn reviewed_hashes(
            &self,
            _document_id: ItemId,
        ) -> AgentFuture<'_, Result<Vec<ReviewedPassageHash>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }

        fn record_reviewed_hashes(
            &self,
            _document_id: ItemId,
            _hashes: Vec<ReviewedPassageHash>,
            _active_passage_hashes: Option<Vec<String>>,
        ) -> AgentFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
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
        let battery = Arc::new(FixedPowerMonitor::new(crate::power::RawPowerReading {
            source: PowerSource::Battery,
            battery_percent: Some(65),
            low_power_mode: false,
        }));
        let coordinator =
            AgentCoordinator::new_with_power(provider, PromptRegistry::embedded(), battery);
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000010").unwrap();
        let repo = Arc::new(GatedFindingsRepo {
            dismissals_entered: None,
            dismissals_release: None,
            replace_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });

        let mut stream = coordinator.start_document_review(
            repo,
            StartDocumentReviewRequest {
                document_id: doc_id.clone(),
                title: Title::parse("Harbor").unwrap(),
                content: Markdown::parse(long_synthetic_prose()).unwrap(),
                passages: vec![],
                active_passage_hashes: None,
                agents: None,
            },
        );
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
        let replace_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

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
        let coordinator = AgentCoordinator::new(provider, PromptRegistry::embedded());
        let repo = Arc::new(GatedFindingsRepo {
            dismissals_entered: Some(Arc::clone(&dismissals_entered)),
            dismissals_release: Some(Arc::clone(&dismissals_release)),
            replace_calls: Arc::clone(&replace_calls),
        });

        let mut stream = coordinator.start_document_review(
            repo,
            StartDocumentReviewRequest {
                document_id: doc_id,
                title: Title::parse("Harbor").unwrap(),
                content: Markdown::parse(long_synthetic_prose()).unwrap(),
                passages: vec![],
                active_passage_hashes: None,
                agents: None,
            },
        );
        dismissals_entered.notified().await;
        coordinator.set_pause_state(true, false);
        dismissals_release.notify_one();

        let mut saw_finding = false;
        let mut done_status = None;
        while let Some(ev) = stream.recv().await {
            match ev {
                DocumentReviewEvent::Finding(_) => saw_finding = true,
                DocumentReviewEvent::Done { status, .. } => done_status = Some(status),
                DocumentReviewEvent::Error(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(!saw_finding);
        assert_eq!(done_status, Some(DocumentReviewDoneStatus::Paused));
        assert_eq!(replace_calls.load(Ordering::SeqCst), 0);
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
        let coordinator = AgentCoordinator::new(provider, PromptRegistry::embedded());

        // Pre-seed 3 existing findings in scene 2 (on the heading, blockquote, and list
        // blocks hashed without Markdown prefixes, matching the webapp). Without proper
        // scene separation, those 3 findings would be miscounted into scene 0 and suppress
        // the new finding in scene 0!
        struct SeededFindingsRepo {
            existing: Vec<Finding>,
        }
        impl FindingsRepository for SeededFindingsRepo {
            fn put_snapshot(
                &self,
                _content: Markdown,
            ) -> AgentFuture<'_, Result<TextSnapshot, RepositoryError>> {
                Box::pin(async { Err(RepositoryError::Internal) })
            }
            fn list_document_findings(
                &self,
                _document_id: ItemId,
            ) -> AgentFuture<'_, Result<DocumentFindings, RepositoryError>> {
                let items = self.existing.clone();
                Box::pin(async move {
                    Ok(DocumentFindings {
                        items,
                        reader_reaction: None,
                    })
                })
            }
            fn replace_document_findings(
                &self,
                update: FindingsUpdate,
            ) -> AgentFuture<'_, Result<Vec<Finding>, RepositoryError>> {
                Box::pin(
                    async move { Ok(update.findings.into_iter().map(|f| f.finding).collect()) },
                )
            }
            fn list_dismissals(
                &self,
                _document_id: ItemId,
            ) -> AgentFuture<'_, Result<Vec<Dismissal>, RepositoryError>> {
                Box::pin(async { Ok(vec![]) })
            }
            fn reviewed_hashes(
                &self,
                _document_id: ItemId,
            ) -> AgentFuture<'_, Result<Vec<ReviewedPassageHash>, RepositoryError>> {
                Box::pin(async { Ok(vec![]) })
            }
            fn record_reviewed_hashes(
                &self,
                _document_id: ItemId,
                _hashes: Vec<ReviewedPassageHash>,
                _active_passage_hashes: Option<Vec<String>>,
            ) -> AgentFuture<'_, Result<(), RepositoryError>> {
                Box::pin(async { Ok(()) })
            }
        }

        let snap = sha256_snapshot_id(content.as_bytes());
        let make_existing = |id: &str, text: &str, kind: BlockKind, quote: &str| Finding {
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
            what_it_read: WhatItRead {
                sources: vec![],
                reason: "seed".to_owned(),
                trigger: TriggerKind::TypingPause,
                model: "test".to_owned(),
                prompt_version: None,
                total_words: 100,
                dropped_history_turns: 0,
            },
            created_at: "2026-12-01T00:00:00Z".to_owned(),
        };

        let existing = vec![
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
        ];

        let repo = Arc::new(SeededFindingsRepo { existing });
        // Submit only p0 (scene 0) for review, keeping scene 2's blocks in active_passage_hashes
        // so scene 2's 3 existing findings survive and fill scene 2's budget (3/3), leaving
        // scene 0 with 0/3 used and chapter budget 3 remaining.
        let mut stream = coordinator.start_document_review(
            repo,
            StartDocumentReviewRequest {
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
            },
        );

        let mut quotes = Vec::new();
        while let Some(ev) = stream.recv().await {
            if let DocumentReviewEvent::Finding(live) = ev {
                quotes.push(live.anchor.quote);
            }
        }
        assert_eq!(quotes, vec!["a very bright brass lantern"]);
    }
}
