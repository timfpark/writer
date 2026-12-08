//! Low-level [`ModelProvider`] transport trait, narrow
//! [`ConversationRepository`] persistence port, and [`AgentCoordinator`]
//! orchestration engine (ADR 0013 and ADR 0014).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast, mpsc, oneshot, watch};
use writer_domain::{
    AbTrialConfig, AbTrialEndedReason, AbTrialMode, AbVariant, AgentSettings, ArtifactEntry,
    ArtifactKind, ArtifactOverlays, ArtifactSlice, AuditErrorCode, AuditOutcome, AuditRecord,
    BackgroundAgent, BlockKind, Dismissal, DocumentContent, DocumentFindings, Finding,
    FindingCategory as DomainFindingCategory, FindingId, FindingPassage, FindingWithAudit,
    FindingsUpdate, ItemId, ItemKind, Markdown, NewTurn, Page, PageQuery,
    ReadSource as DomainReadSource, ReadSourceKind as DomainReadSourceKind,
    ReadingScope as DomainReadingScope, ReplyMetrics as DomainReplyMetrics, ReviewedPassageHash,
    SnapshotId, TextSnapshot, Thread, ThreadId, Title, TriggerKind, Turn, TurnAddedDocument,
    TurnCompletion, TurnId, TurnInitiator, TurnSelection, TurnStatus, WhatItRead, WorkspaceItem,
    book_root_map, resolve_book_root_id, utc_rfc3339_now,
};

use crate::ab::{
    AbSlot, AbTrialConfigureError, AbTrialConfigureRequest, PairWriterAbTrialSnapshot,
    PendingAbComparison, PendingAbComparisonRecord, PendingReviewAbComparison,
    PendingReviewAbComparisonRecord, SampleDecision, build_trial_view, evaluate_trial_sampling,
    random_bool, random_uuid_v4, validate_and_build_ab_trial,
};
use crate::artifacts::{
    ResolvedContinuityCandidate, anchor_quote_in_blocks, compute_entry_id, continuity_finding_id,
    continuity_schema, deduplicate_continuity_candidates, format_story_notes_for_prompt,
    format_timeline_for_prompt, merge_book_artifacts, parse_continuity_response,
    parse_story_notes_response, parse_timeline_response, scripted_check_continuity_for_variant,
    scripted_extract_story_notes, scripted_extract_timeline, story_notes_schema, timeline_schema,
};
use crate::diff::compute_revival_diff;
use crate::models::{
    FixedMemoryMonitor, HostMemoryMonitor, InstalledModel, ModelMode, ModelSettings,
    ModelSettingsUpdate, ModelUpdateError, PairWriterModelsSnapshot, available_model_memory_gb,
    build_models_snapshot, normalize_requested_model,
};
use crate::ollama::model_matches;
use crate::power::{
    BATTERY_DUTY_BUDGET, BATTERY_DUTY_WINDOW, FixedPowerMonitor, PowerMonitor, PowerPolicyStatus,
    PowerSource,
};
use crate::prompt::{
    PairWriterPromptsSnapshot, PromptMessage, PromptMode, PromptRegistry, PromptSettings,
    PromptSettingsUpdate, PromptUpdateError,
};
use crate::quietness::{
    CHAPTER_MIN_WORDS, CapCandidate, MAX_FINDINGS_PER_CHAPTER, MAX_PAUSE_FINDINGS_PER_SCENE,
    apply_scene_density_caps, detect_document_shape, pause_quietness_skip_reason,
};
use crate::reading::{AssembledReading, assemble_reading, count_words, format_words};
use crate::review::{
    DocumentBlock, ReviewAgentKind, ReviewPassageInput, ReviewRequest, deterministic_uuid_v5,
    parse_structured_findings, pause_findings_schema, resolve_quote_in_text,
    scripted_review_for_variant, sha256_hex, split_document_blocks,
};
use crate::{
    AgentFuture, ChatTurnRequest, ContextDocument, DocumentInput, FindingContext, HistoryMessage,
    HistoryRole, LivingArtifactInput, PairWriterStatus, ReadSource, ReadSourceKind, ReadingScope,
    ReplyError, ReplyErrorKind, ReplyMetrics, UnconfiguredProvider,
};
#[cfg(test)]
use crate::{ReplyDone, ReplyEvent, ReplyStream};

/// Context passed alongside rendered prompt messages so [`crate::ScriptedProvider`]
/// can synthesize deterministic replies without parsing XML prompt blocks.
#[derive(Debug, Clone)]
pub struct ScriptedChatHint {
    pub message: String,
    pub reading: AssembledReading,
    pub prompt_name: Option<String>,
}

/// Optional per-request streaming pacing override honored only by
/// [`crate::ScriptedProvider`] (ignored by Ollama and unconfigured providers)
/// so mid-stream stop and concurrent-streaming tests can keep one turn in
/// flight without slowing the rest of the browser test suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptedStreamOverride {
    pub first_token_delay: Option<Duration>,
    pub tokens_per_second: Option<u32>,
}

/// Low-level chat completion request sent by [`AgentCoordinator`] to a
/// [`ModelProvider`].
#[derive(Debug, Clone)]
pub struct ModelChatRequest {
    pub model: Option<String>,
    pub messages: Vec<PromptMessage>,
    pub num_ctx: u32,
    pub scripted_hint: Option<ScriptedChatHint>,
    pub scripted_override: Option<ScriptedStreamOverride>,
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
    fn expire_ab_trial(
        &self,
        _trial_id: String,
        _reason: AbTrialEndedReason,
        _ended_at: String,
    ) -> AgentFuture<'_, Result<(), RepositoryError>> {
        Box::pin(async { Ok(()) })
    }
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
    AbReady(Box<PendingReviewAbComparison>),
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

/// Default AC settle idle window after substantive edits before chapter-settled
/// extraction runs (5 minutes, per ADR 0011 and ADR 0013).
pub const DEFAULT_CHAPTER_SETTLE_DELAY: Duration = Duration::from_secs(300);

/// Maximum number of queued chapter-settled / continuity jobs held at once.
const MAX_CHAPTER_QUEUE: usize = 64;

/// Narrow async workspace + artifact + findings persistence port used by
/// [`AgentCoordinator`]'s chapter-settled background worker (ADR 0013 / ADR 0014),
/// keeping `writer-agent` decoupled from `writer-storage`.
pub trait ChapterArtifactsContext: Send + Sync {
    fn workspace_items(&self) -> AgentFuture<'_, Result<Vec<WorkspaceItem>, RepositoryError>>;
    fn document_content(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<DocumentContent, RepositoryError>>;
    fn list_artifact_slices(
        &self,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> AgentFuture<'_, Result<Vec<ArtifactSlice>, RepositoryError>>;
    fn replace_artifact_slice(
        &self,
        slice: ArtifactSlice,
    ) -> AgentFuture<'_, Result<(), RepositoryError>>;
    fn list_artifact_overlays(
        &self,
        book_root_id: ItemId,
    ) -> AgentFuture<'_, Result<ArtifactOverlays, RepositoryError>>;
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
    fn delete_finding(&self, id: FindingId) -> AgentFuture<'_, Result<(), RepositoryError>>;
    fn expire_ab_trial(
        &self,
        _trial_id: String,
        _reason: AbTrialEndedReason,
        _ended_at: String,
    ) -> AgentFuture<'_, Result<(), RepositoryError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Workspace-wide asynchronous events broadcast on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceAgentEvent {
    FindingsUpdated {
        document_id: ItemId,
        count: usize,
    },
    ReviewAbReady {
        document_id: ItemId,
        comparison_id: String,
        mode: AbTrialMode,
    },
    ArtifactsUpdated {
        book_root_id: ItemId,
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
    PromptsChanged {
        conversation: String,
        pause_review: String,
        review: String,
    },
    AbTrialChanged {
        active: bool,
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

    /// Marks an expired A/B trial inactive in persisted settings when its
    /// count or period boundary is crossed at turn time.
    fn expire_ab_trial(
        &self,
        _trial_id: String,
        _reason: AbTrialEndedReason,
        _ended_at: String,
    ) -> AgentFuture<'_, Result<(), RepositoryError>> {
        Box::pin(async { Ok(()) })
    }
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
    pub artifacts: Vec<LivingArtifactInput>,
    pub context_documents: Vec<StartTurnContextDocument>,
    pub scripted_override: Option<ScriptedStreamOverride>,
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

/// Events streamed for a persisted thread turn (`started` -> `delta`* -> `done`/`error`,
/// or `started` -> `abDelta`* -> `abReady` for sampled blind A/B trials).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadTurnEvent {
    Started(ThreadTurnStarted),
    Delta(String),
    AbDelta { slot: AbSlot, text: String },
    AbReady(PendingAbComparison),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChapterCancelReason {
    Running,
    PreemptedByChat,
    Paused,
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
    provider: Arc<dyn ModelProvider>,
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
    chapter_ctx: Arc<std::sync::RwLock<Option<Arc<dyn ChapterArtifactsContext>>>>,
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
        let default_prompts = PromptSettings::default();
        let prompt_settings = Arc::new(std::sync::RwLock::new(default_prompts.clone()));
        Self {
            provider,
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
            chapter_ctx: Arc::new(std::sync::RwLock::new(None)),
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

    pub fn unconfigured() -> Self {
        Self::new(Arc::new(UnconfiguredProvider), PromptRegistry::embedded())
    }

    /// Returns `true` when backed by [`crate::ScriptedProvider`].
    pub fn is_scripted(&self) -> bool {
        self.provider.provider_name() == Some("scripted")
    }

    /// Initializes Pause, per-mode [`ModelSettings`], per-mode [`PromptSettings`],
    /// and any persisted A/B trial from `AgentStore` settings on startup (ADR 0013 / ADR 0014).
    pub fn initialize_settings(&self, settings: &AgentSettings) {
        self.initialize_pause(settings.paused);
        let resolved_models = self.default_models.with_persisted_overrides(settings);
        {
            let mut guard = self
                .model_settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = resolved_models;
        }
        let resolved_prompts = self
            .default_prompts
            .with_persisted_overrides(settings, &self.prompts);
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
    /// active baseline for `request.mode`, pulled models, prompt catalog, and
    /// host memory.
    pub async fn validate_ab_trial_config(
        &self,
        request: &AbTrialConfigureRequest,
    ) -> Result<AbTrialConfig, AbTrialConfigureError> {
        let active_models = self.model_settings();
        let active_prompts = self.prompt_settings();
        let installed = self
            .provider
            .list_installed_models()
            .await
            .map_err(|err| AbTrialConfigureError::Unavailable { detail: err.detail })?;
        let machine_memory_gb = self.memory_monitor.total_memory_gb().await;
        let (baseline_model, baseline_prompt) = match request.mode {
            AbTrialMode::Conversation => (
                active_models.conversation.as_deref(),
                active_prompts.conversation.as_str(),
            ),
            AbTrialMode::PauseReview => (
                active_models.pause_review.as_deref(),
                active_prompts.pause_review.as_str(),
            ),
            AbTrialMode::Review => (
                active_models.review.as_deref(),
                active_prompts.review.as_str(),
            ),
        };
        validate_and_build_ab_trial(
            request,
            baseline_model,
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
        let installed = self
            .provider
            .list_installed_models()
            .await
            .unwrap_or_default();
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
        let mut status = raw.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited);
        if let Some(override_ms) = self.power_monitor.pause_window_override_ms() {
            status.pause_window_ms = override_ms;
        }
        status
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
                    prompt_name: Some(prompt.name.clone()),
                }),
                scripted_override: None,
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
        self.cancel_active_chapter_job(ChapterCancelReason::PreemptedByChat);

        let active_guard = ActiveTurnGuard {
            slot: Arc::clone(&self.active_turn),
            done,
            chapter_notify: Arc::clone(&self.chapter_notify),
            permit: None,
            released: false,
        };
        let (ready_tx, ready_rx) = oneshot::channel();
        let provider = Arc::clone(&self.provider);
        let prompts = Arc::clone(&self.prompts);
        let model_settings = Arc::clone(&self.model_settings);
        let prompt_settings = Arc::clone(&self.prompt_settings);
        let ab_trial = Arc::clone(&self.ab_trial);
        let pending_comparisons = Arc::clone(&self.pending_comparisons);
        let settings_lock = Arc::clone(&self.settings_lock);
        let gpu_permit = Arc::clone(&self.gpu_permit);
        let events_tx = self.events_tx.clone();

        tokio::spawn(async move {
            run_thread_turn_task(
                provider,
                prompts,
                model_settings,
                prompt_settings,
                ab_trial,
                pending_comparisons,
                settings_lock,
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

        tokio::spawn(async move {
            run_document_review_task(
                review_id,
                start_deletion_seq,
                provider,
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
        self.chapter_notify.notify_one();
    }

    /// Attaches the workspace + artifact persistence context and starts the
    /// bounded chapter-settled worker task with startup recovery from stored
    /// chapter content hashes (ADR 0013 / ADR 0014).
    pub fn attach_chapter_context(&self, ctx: Arc<dyn ChapterArtifactsContext>) {
        {
            let mut slot = self
                .chapter_ctx
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(Arc::clone(&ctx));
        }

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

        let provider = Arc::clone(&self.provider);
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
        let chapter_ctx_weak: Weak<dyn ChapterArtifactsContext> = Arc::downgrade(&ctx);
        let chapter_queue = Arc::clone(&self.chapter_queue);
        let chapter_notify = Arc::clone(&self.chapter_notify);
        let events_tx = self.events_tx.clone();
        let shutdown_rx = self.shutdown_tx.subscribe();

        rt.spawn(async move {
            // Startup recovery: enqueue chapters whose current revision differs
            // from their persisted StoryNotes or Timeline slice hash.
            if let Some(strong_ctx) = chapter_ctx_weak.upgrade() {
                recover_changed_chapters(&strong_ctx, &chapter_queue, &chapter_notify).await;
            }

            run_chapter_worker(
                provider,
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
                chapter_ctx_weak,
                chapter_queue,
                chapter_notify,
                events_tx,
                shutdown_rx,
            )
            .await;
        });
    }

    /// Notifies the coordinator that `document_id` was saved with `revision`
    /// and `content`: cancels any in-flight chapter job for `document_id` and
    /// schedules a 5-minute AC chapter-settled timer when the document passes
    /// the 400-word floor and document-shape quietness gate.
    pub fn notify_document_saved(&self, document_id: ItemId, revision: String, content: &str) {
        let saved_hashes: Vec<String> = split_document_blocks(content)
            .into_iter()
            .map(|b| b.content_hash)
            .collect();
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
        let ctx = {
            self.chapter_ctx
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };
        let Some(ctx) = ctx else {
            return false;
        };
        let (cancel_tx, cancel_rx) = watch::channel(ChapterCancelReason::Running);
        let _keep_tx = cancel_tx;
        let outcome = execute_chapter_job(
            &self.provider,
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
            &ctx,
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
        let ctx = {
            self.chapter_ctx
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };
        let Some(ctx) = ctx else {
            return;
        };
        let Ok(items) = ctx.workspace_items().await else {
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

    fn cancel_active_chapter_job(&self, reason: ChapterCancelReason) {
        let q = self
            .chapter_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(active) = q.active.as_ref() {
            let _ = active.cancel_tx.send(reason);
            if let Some(ref handle) = active.handle {
                handle.abort();
            }
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChapterJobOutcome {
    Completed,
    PreemptedByChat,
    Deferred,
    Skipped,
    Cancelled,
}

async fn recover_changed_chapters(
    ctx: &Arc<dyn ChapterArtifactsContext>,
    chapter_queue: &Arc<std::sync::Mutex<ChapterQueueState>>,
    chapter_notify: &Arc<Notify>,
) {
    let Ok(items) = ctx.workspace_items().await else {
        return;
    };
    let roots = book_root_map(&items);
    let mut slices_by_book: HashMap<ItemId, Vec<ArtifactSlice>> = HashMap::new();
    let unique_roots: BTreeSet<ItemId> = roots.values().cloned().collect();
    for root in unique_roots {
        if let Ok(slices) = ctx.list_artifact_slices(root.clone(), None).await {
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
        let Ok(content) = ctx.document_content(item.id.clone()).await else {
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
    provider: Arc<dyn ModelProvider>,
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
    chapter_ctx: Weak<dyn ChapterArtifactsContext>,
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

        let Some(ctx) = chapter_ctx.upgrade() else {
            return;
        };

        // Check global Pause and battery deferral before spawning the job.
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

        if power.chapter_settled_deferred && !job.force_immediate() {
            // On battery above 20%: defer chapter-settled jobs until AC or extended idle.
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
        let p = Arc::clone(&provider);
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
        let ctx_clone = Arc::clone(&ctx);

        let task_handle = tokio::spawn(async move {
            execute_chapter_job(
                &p,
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
                &ctx_clone,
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
            q.active = Some(ActiveChapterJob {
                document_id: job.document_id().clone(),
                cancel_tx: cancel_tx.clone(),
                handle: Some(abort_handle),
            });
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

#[allow(clippy::too_many_arguments)]
async fn execute_chapter_job(
    provider: &Arc<dyn ModelProvider>,
    prompts: &Arc<PromptRegistry>,
    default_review_model: Option<&str>,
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
    ctx: &Arc<dyn ChapterArtifactsContext>,
    chapter_queue: &Arc<std::sync::Mutex<ChapterQueueState>>,
    chapter_notify: &Arc<Notify>,
    events_tx: &broadcast::Sender<WorkspaceAgentEvent>,
    job: ChapterJob,
    mut cancel_rx: watch::Receiver<ChapterCancelReason>,
) -> ChapterJobOutcome {
    let doc_id = job.document_id().clone();
    let force_immediate = job.force_immediate();

    let pause = *pause_state
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if pause.paused {
        return ChapterJobOutcome::Cancelled;
    }
    let raw_power = power_monitor.read().await;
    let duty_limited = {
        let mut rate = rate_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rate.is_battery_duty_limited(Instant::now())
    };
    let power = raw_power.evaluate_policy(pause.paused, pause.resume_anyway, duty_limited);
    if !power.background_allowed || (power.chapter_settled_deferred && !force_immediate) {
        return ChapterJobOutcome::Deferred;
    }

    let Ok(mut items) = ctx.workspace_items().await else {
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
    let Ok(doc_content) = ctx.document_content(doc_id.clone()).await else {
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

    // Acquire the single GPU permit, cancelling immediately if preempted by chat or newer edit.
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
    let _permit = permit;
    let _rate_guard = ReviewRateGuard {
        rate_state: Arc::clone(rate_state),
        document_id: doc_id.clone(),
        started: Instant::now(),
        on_battery: power.source == PowerSource::Battery,
        recorded: false,
    };

    let review_model = model_settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .review
        .clone();
    let uses_prompt = provider.uses_prompt_template();
    let doc_revision = doc_content.revision.as_str().to_owned();

    // Load existing slices for this book so we skip unchanged chapters and track changed entities.
    let existing_slices = ctx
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
            let started_at = utc_rfc3339_now();
            let extract_res = run_story_notes_extraction(
                provider,
                prompts,
                review_model.clone(),
                uses_prompt,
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
            let Ok(latest_items) = ctx.workspace_items().await else {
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
            };
            let audit = AuditRecord {
                what_it_read: wir.clone(),
                prompt_digest,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at,
                completed_at: Some(utc_rfc3339_now()),
                metrics: metrics.map(to_domain_metrics),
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
            if ctx.replace_artifact_slice(slice).await.is_ok() {
                let _ = events_tx.send(WorkspaceAgentEvent::ArtifactsUpdated {
                    book_root_id: book_root_id.clone(),
                });
            }
        }

        // 2. Extract Timeline slice if chapter revision changed.
        if prev_timeline_slice.is_none_or(|s| s.content_hash != doc_revision) {
            let started_at = utc_rfc3339_now();
            let extract_res = run_timeline_extraction(
                provider,
                prompts,
                review_model.clone(),
                uses_prompt,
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

            let Ok(latest_items) = ctx.workspace_items().await else {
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
            };
            let audit = AuditRecord {
                what_it_read: wir.clone(),
                prompt_digest,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at,
                completed_at: Some(utc_rfc3339_now()),
                metrics: metrics.map(to_domain_metrics),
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
            if ctx.replace_artifact_slice(slice).await.is_ok() {
                let _ = events_tx.send(WorkspaceAgentEvent::ArtifactsUpdated {
                    book_root_id: book_root_id.clone(),
                });
            }
        }
    }

    // Re-resolve the chapter's current book root before merging and checking continuity.
    if let Ok(latest_items) = ctx.workspace_items().await {
        let Some(current_book_root) = resolve_book_root_id(&latest_items, &doc_id) else {
            return ChapterJobOutcome::Cancelled;
        };
        items = latest_items;
        book_root_id = current_book_root;
    }

    // 3. Reload slices + overlays for the book and merge deterministically in Rust.
    let fresh_slices = ctx
        .list_artifact_slices(book_root_id.clone(), None)
        .await
        .unwrap_or_default();
    let overlays = ctx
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
        if let Ok(other) = ctx.document_content(other_id.clone()).await {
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
                            let _ = ctx.expire_ab_trial(trial.trial_id, reason, now).await;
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

    let default_rev_model = default_review_model.unwrap_or("scripted");

    if let Some(trial) = sampled_review_trial {
        let slot_a_is_baseline = random_bool();
        let (variant_a, variant_b) = if slot_a_is_baseline {
            (&trial.baseline, &trial.challenger)
        } else {
            (&trial.challenger, &trial.baseline)
        };

        let start_a_ts = utc_rfc3339_now();
        let start_a = Instant::now();
        let (cands_a, model_a, pv_a, pd_a, metrics_a) = match run_continuity_check(
            provider,
            prompts,
            &variant_a.prompt_name,
            Some(variant_a.model.clone()),
            default_rev_model,
            uses_prompt,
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

        let start_b_ts = utc_rfc3339_now();
        let start_b = Instant::now();
        let (cands_b, model_b, pv_b, pd_b, metrics_b) = match run_continuity_check(
            provider,
            prompts,
            &variant_b.prompt_name,
            Some(variant_b.model.clone()),
            default_rev_model,
            uses_prompt,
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

        let (findings_a, snapshots_a) = build_continuity_findings_set(
            ctx,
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
            pv_a,
            pd_a,
            metrics_a,
            &start_a_ts,
            false,
        )
        .await;
        let (findings_b, snapshots_b) = build_continuity_findings_set(
            ctx,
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
        let continuity_started = utc_rfc3339_now();
        let cont_res = run_continuity_check(
            provider,
            prompts,
            &review_prompt_name,
            review_model,
            default_rev_model,
            uses_prompt,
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
            ctx,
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
            prompt_version,
            prompt_digest,
            metrics,
            &continuity_started,
            true,
        )
        .await;

        if let Ok(updated) = ctx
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
    uses_prompt: bool,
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
    if !uses_prompt {
        if let Some(delay) = provider.scripted_review_delay()
            && !delay.is_zero()
        {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    return Err(match *cancel_rx.borrow() {
                        ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                        _ => ChapterJobOutcome::Cancelled,
                    });
                }
                () = tokio::time::sleep(delay) => {}
            }
        }
        let entries = scripted_extract_story_notes(book_root_id, document_id, markdown);
        return Ok((
            entries,
            model.unwrap_or_else(|| "scripted".to_owned()),
            Some("scripted-story-notes@v1".to_owned()),
            None,
            None,
        ));
    }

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
    uses_prompt: bool,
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
    if !uses_prompt {
        if let Some(delay) = provider.scripted_review_delay()
            && !delay.is_zero()
        {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    return Err(match *cancel_rx.borrow() {
                        ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                        _ => ChapterJobOutcome::Cancelled,
                    });
                }
                () = tokio::time::sleep(delay) => {}
            }
        }
        let entries = scripted_extract_timeline(book_root_id, document_id, markdown);
        return Ok((
            entries,
            model.unwrap_or_else(|| "scripted".to_owned()),
            Some("scripted-timeline@v1".to_owned()),
            None,
            None,
        ));
    }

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
    ctx: &Arc<dyn ChapterArtifactsContext>,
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
                let list = ctx.list_dismissals(pid.clone()).await.unwrap_or_default();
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
                let list = ctx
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
            if ctx.delete_finding(finding_id.clone()).await.is_ok()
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
    default_review_model: &str,
    uses_prompt: bool,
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
    if !uses_prompt {
        if let Some(delay) = provider.scripted_review_delay()
            && !delay.is_zero()
        {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    return Err(match *cancel_rx.borrow() {
                        ChapterCancelReason::PreemptedByChat => ChapterJobOutcome::PreemptedByChat,
                        _ => ChapterJobOutcome::Cancelled,
                    });
                }
                () = tokio::time::sleep(delay) => {}
            }
        }
        let model_name = model.unwrap_or_else(|| default_review_model.to_owned());
        let candidates = scripted_check_continuity_for_variant(
            book_root_id,
            document_id,
            markdown,
            merged,
            &model_name,
            default_review_model,
            Some(&tpl.name),
        );
        return Ok((
            candidates,
            model_name,
            Some(tpl.version()),
            Some(tpl.full_digest.clone()),
            None,
        ));
    }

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
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    model_settings: Arc<std::sync::RwLock<ModelSettings>>,
    prompt_settings: Arc<std::sync::RwLock<PromptSettings>>,
    ab_trial: Arc<std::sync::RwLock<Option<AbTrialConfig>>>,
    pending_comparisons: Arc<std::sync::Mutex<HashMap<ThreadId, PendingAbComparisonRecord>>>,
    settings_lock: Arc<tokio::sync::Mutex<()>>,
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
                            let _ = repo.expire_ab_trial(trial.trial_id, reason, now).await;
                        }
                        None
                    }
                }
            }
            _ => None,
        }
    };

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
            provider,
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

enum AbVariantRunResult {
    Completed {
        reply: String,
        model: String,
        prompt_version: Option<String>,
        prompt_digest: Option<String>,
        metrics: Option<DomainReplyMetrics>,
    },
    Cancelled(CancelMode),
    Failed(ReplyError),
}

#[allow(clippy::too_many_arguments)]
async fn run_one_ab_variant(
    provider: &Arc<dyn ModelProvider>,
    prompts: &Arc<PromptRegistry>,
    variant: &AbVariant,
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

    let tpl = prompts.resolve_conversation(&variant.prompt_name);
    let messages = tpl.render_messages(reading, request_message);
    let started = Instant::now();

    let stream_fut = provider.stream_chat(ModelChatRequest {
        model: Some(variant.model.clone()),
        messages,
        num_ctx,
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
                    return AbVariantRunResult::Completed {
                        reply,
                        model,
                        prompt_version: uses_prompt.then(|| tpl.version()),
                        prompt_digest: uses_prompt.then(|| tpl.full_digest.clone()),
                        metrics: Some(merged_metrics),
                    };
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
    provider: Arc<dyn ModelProvider>,
    prompts: Arc<PromptRegistry>,
    pending_comparisons: Arc<std::sync::Mutex<HashMap<ThreadId, PendingAbComparisonRecord>>>,
    repo: Arc<dyn ConversationRepository>,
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
        sources: domain_sources.clone(),
    });
    let _ = sse_tx.send(started_event).await;
    let _ = ready_tx.send(Ok(ThreadTurnStream { rx: sse_rx }));

    let thread_id = request.thread_id;
    let turn_id = began.id;

    // Randomize which side is Option A vs Option B.
    let slot_a_is_baseline = random_bool();
    let (variant_a, variant_b) = if slot_a_is_baseline {
        (&trial.baseline, &trial.challenger)
    } else {
        (&trial.challenger, &trial.baseline)
    };

    // Run Option A, then Option B sequentially under the held single GPU permit.
    let res_a = run_one_ab_variant(
        &provider,
        &prompts,
        variant_a,
        AbSlot::A,
        &reading,
        &request.message,
        num_ctx,
        &sse_tx,
        &mut cancel_rx,
    )
    .await;

    let (reply_a, model_a, prompt_ver_a, prompt_dig_a, metrics_a) = match res_a {
        AbVariantRunResult::Completed {
            reply,
            model,
            prompt_version,
            prompt_digest,
            metrics,
        } => (reply, model, prompt_version, prompt_digest, metrics),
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
        &provider,
        &prompts,
        variant_b,
        AbSlot::B,
        &reading,
        &request.message,
        num_ctx,
        &sse_tx,
        &mut cancel_rx,
    )
    .await;

    let (reply_b, model_b, prompt_ver_b, prompt_dig_b, metrics_b) = match res_b {
        AbVariantRunResult::Completed {
            reply,
            model,
            prompt_version,
            prompt_digest,
            metrics,
        } => (reply, model, prompt_version, prompt_digest, metrics),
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
    };
    let what_it_read_b = WhatItRead {
        sources: domain_sources,
        reason,
        trigger,
        model: model_b,
        prompt_version: prompt_ver_b,
        total_words: u32::try_from(reading.total_words).unwrap_or(u32::MAX),
        dropped_history_turns: u32::try_from(reading.dropped_history_turns).unwrap_or(u32::MAX),
    };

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
    provider: Arc<dyn ModelProvider>,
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
                            let _ = repo.expire_ab_trial(trial.trial_id, reason, now).await;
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
    let on_battery = raw_power.source == PowerSource::Battery;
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
        let (variant_a, variant_b) = if slot_a_is_baseline {
            (&trial.baseline, &trial.challenger)
        } else {
            (&trial.challenger, &trial.baseline)
        };

        let start_a = Instant::now();
        let pass_a = run_one_pause_review_pass(
            &provider,
            &prompts,
            Some(variant_a.model.clone()),
            default_p_model,
            &variant_a.prompt_name,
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
            &provider,
            &prompts,
            Some(variant_b.model.clone()),
            default_p_model,
            &variant_b.prompt_name,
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

        let cancel_now = *cancel_rx.borrow();
        if cancel_now != ReviewCancelReason::Running || is_doc_deleted() {
            send_done(&tx, cancel_to_done_status(cancel_now), 0).await;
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
        &provider,
        &prompts,
        active_models_now.pause_review.clone(),
        default_p_model,
        &pause_prompt_name,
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
    provider: &Arc<dyn ModelProvider>,
    prompts: &Arc<PromptRegistry>,
    target_model: Option<String>,
    default_pause_model: &str,
    prompt_name: &str,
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

    if let Some(delay) = provider.scripted_review_delay() {
        let check_models = ModelSettings {
            conversation: target_model.clone(),
            pause_review: target_model.clone(),
            review: target_model.clone(),
        };
        let status_info = provider.status_for(&check_models).await;
        if !status_info.modes.pause_review.ready {
            return PausePassOutcome::Failed(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: status_info.modes.pause_review.detail.unwrap_or_else(|| {
                    "The configured pair-writer model is not installed.".to_owned()
                }),
            });
        }
        if !delay.is_zero() {
            tokio::select! {
                biased;
                () = tx.closed() => return PausePassOutcome::ClientClosed,
                _ = cancel_rx.changed() => {
                    return PausePassOutcome::Cancelled(cancel_to_done_status(*cancel_rx.borrow()));
                }
                () = tokio::time::sleep(delay) => {}
            }
        }
        if *cancel_rx.borrow() != ReviewCancelReason::Running {
            return PausePassOutcome::Cancelled(cancel_to_done_status(*cancel_rx.borrow()));
        }

        let model_name = status_info
            .modes
            .pause_review
            .model
            .unwrap_or_else(|| default_pause_model.to_owned());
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
        let resp = scripted_review_for_variant(
            &review_req,
            &model_name,
            default_pause_model,
            Some(&prompt_template.name),
        );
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
        return PausePassOutcome::Completed((built, None, model_name, prompt_version));
    }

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
    let schema = pause_findings_schema(&BackgroundAgent::PAUSE_AGENTS);
    let num_ctx = context_for_words(doc_words as usize, 2_048);

    let mut last_err: Option<ReplyError> = None;
    let mut parsed_result = None;
    let mut final_model = String::new();
    let mut final_metrics: Option<ReplyMetrics> = None;

    for attempt in 0..2 {
        let fut = provider.complete_structured(ModelStructuredRequest {
            model: target_model.clone(),
            messages: messages.clone(),
            schema: schema.clone(),
            num_ctx,
            num_predict: 2_048,
            think_override: None,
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
    let domain_metrics = final_metrics.clone().map(to_domain_metrics);
    let mut built = Vec::new();
    for (idx, item) in parsed_findings.into_iter().enumerate() {
        let Some(resolved) =
            anchor_parsed_finding(&request.document_id, &item.quotes, passages, doc_blocks)
        else {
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
            artifacts: vec![],
            context_documents: vec![],
            scripted_override: None,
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
                DocumentReviewEvent::AbReady(_) => panic!("unexpected abReady event"),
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
                    let mode = crate::ModeReadiness {
                        ready: true,
                        model: Some("rec-model".to_owned()),
                        issue: None,
                        detail: None,
                    };
                    PairWriterStatus {
                        ready: true,
                        provider: Some("recording".to_owned()),
                        model: Some("rec-model".to_owned()),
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
        let coordinator = AgentCoordinator::new(Arc::clone(&provider), prompts.clone());
        let update = PromptSettingsUpdate {
            conversation: None,
            pause_review: Some("pause-custom".to_owned()),
            review: Some("continuity-custom".to_owned()),
        };
        let validated = coordinator.validate_prompt_update(&update).unwrap();
        coordinator.apply_prompt_update(&validated);

        // 1. Pause review uses the selected pause-custom prompt.
        let doc_id = ItemId::parse("a0000000-0000-4000-8000-000000000019").unwrap();
        let recorded_hashes = Arc::new(std::sync::Mutex::new(Vec::<ReviewedPassageHash>::new()));
        struct HashCaptureRepo {
            hashes: Arc<std::sync::Mutex<Vec<ReviewedPassageHash>>>,
        }
        impl FindingsRepository for HashCaptureRepo {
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
                Box::pin(async { Ok(DocumentFindings::default()) })
            }
            fn replace_document_findings(
                &self,
                _update: FindingsUpdate,
            ) -> AgentFuture<'_, Result<Vec<Finding>, RepositoryError>> {
                Box::pin(async { Ok(vec![]) })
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
                hashes: Vec<ReviewedPassageHash>,
                _active_passage_hashes: Option<Vec<String>>,
            ) -> AgentFuture<'_, Result<(), RepositoryError>> {
                self.hashes.lock().unwrap().extend(hashes);
                Box::pin(async { Ok(()) })
            }
        }

        let mut stream = coordinator.start_document_review(
            Arc::new(HashCaptureRepo {
                hashes: Arc::clone(&recorded_hashes),
            }),
            StartDocumentReviewRequest {
                document_id: doc_id.clone(),
                title: Title::parse("Harbor").unwrap(),
                content: Markdown::parse(long_synthetic_prose()).unwrap(),
                passages: vec![],
                active_passage_hashes: None,
                agents: Some(vec![BackgroundAgent::WeakProse]),
            },
        );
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
            recorded_hashes
                .lock()
                .unwrap()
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
            "rec-model",
            true,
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
}
