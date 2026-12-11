//! Cohesive coordinator service traits ([`PairWriterRuntime`],
//! [`ConversationEngine`], [`ReviewEngine`], [`AbTrialService`]), the
//! [`AgentServices`] bundle, and trivial [`UnconfiguredAgentServices`] stub.

use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::sync::mpsc;
use writer_domain::{
    AbTrialMode, ArtifactEntry, ArtifactKind, ItemId, Markdown, ReadSource as DomainReadSource,
    ThreadId, Title, Turn, TurnId, TurnInitiator, TurnStatus, WorkspaceItem,
};

use crate::ab::{
    AbChoice, AbChoiceResolution, AbSlot, AbTrialConfigureError, AbTrialConfigureRequest,
    PairWriterAbTrialSnapshot, PendingAbComparison, PendingReviewAbComparison,
    ReviewAbChoiceResolution,
};
use crate::models::{
    ModeModelInfo, ModeSettingsView, ModelSettings, ModelSettingsUpdate, ModelUpdateError,
    PairWriterModelsSnapshot,
};
use crate::power::{PauseState, PowerPolicyStatus, RawPowerReading};
use crate::prompt::{
    CONTINUITY_PROMPT_NAME, CONVERSATION_GROUNDED_NAME, ModePromptInfo, PAUSE_REVIEW_PROMPT_NAME,
    PairWriterPromptsSnapshot, PromptSettingsUpdate, PromptSettingsView, PromptUpdateError,
};
use crate::provider::ScriptedStreamOverride;
use crate::review::{
    DocumentReviewDoneStatus, DocumentReviewEvent, DocumentReviewStream, StartDocumentReviewRequest,
};
use crate::{
    AgentFuture, CloudConsentSnapshot, CloudConsentUpdate, CloudConsentUpdateError,
    LivingArtifactInput, ModeReadiness, PairWriterIssue, PairWriterModes, PairWriterRuntimes,
    PairWriterStatus, ReadingScope, ReplyError, ReplyErrorKind,
};

/// Narrow error returned by persisted coordinator service operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentServiceError {
    NotFound,
    Internal,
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

/// Pre-stream errors returned by [`ConversationEngine::start_thread_turn`].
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
    pub fn from_receiver(rx: mpsc::Receiver<ThreadTurnEvent>) -> Self {
        Self { rx }
    }

    pub async fn recv(&mut self) -> Option<ThreadTurnEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<ThreadTurnEvent>> {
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
    CloudConsentChanged {
        granted: bool,
        active: bool,
        disclosure_version: u32,
    },
}

/// Stream of [`WorkspaceAgentEvent`] items for `GET /api/v1/pair-writer/events`.
/// Dropping the stream ends its subscription cleanly.
pub struct WorkspaceEventStream {
    rx: mpsc::Receiver<WorkspaceAgentEvent>,
}

impl WorkspaceEventStream {
    pub fn from_receiver(rx: mpsc::Receiver<WorkspaceAgentEvent>) -> Self {
        Self { rx }
    }

    pub async fn recv(&mut self) -> Option<WorkspaceAgentEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<WorkspaceAgentEvent>> {
        self.rx.poll_recv(cx)
    }
}

/// Readiness, power, Pause, model/prompt catalogs and atomic persisted updates,
/// workspace SSE events, scripted-mode flag, and lifecycle shutdown.
pub trait PairWriterRuntime: Send + Sync {
    /// Returns `true` when backed by a scripted provider (for test-only pacing
    /// overrides).
    fn is_scripted(&self) -> bool;

    /// Checks per-mode readiness, global Pause state, and OS power policy.
    fn status(&self) -> AgentFuture<'_, PairWriterStatus>;

    /// Evaluates current OS power policy against global Pause, session
    /// `resumeAnyway`, and battery duty cycle.
    fn power_status(&self) -> AgentFuture<'_, PowerPolicyStatus>;

    /// Current global Pause and per-session `resumeAnyway` state.
    fn pause_state(&self) -> PauseState;

    /// Atomically persists `paused` in workspace settings, updates in-memory
    /// Pause and `resumeAnyway`, cancels active background work when pausing,
    /// broadcasts `PauseChanged`, and returns the updated state and power policy.
    fn set_pause_state(
        &self,
        paused: bool,
        resume_anyway: bool,
    ) -> AgentFuture<'_, Result<(PauseState, PowerPolicyStatus), AgentServiceError>>;

    /// Current active per-mode model choices.
    fn model_settings(&self) -> ModelSettings;

    /// Full snapshot of pulled models, ADR 0010 measurements, active per-mode
    /// model choices, and machine memory warnings.
    fn models_snapshot(&self) -> AgentFuture<'_, PairWriterModelsSnapshot>;

    /// Validates, atomically persists (ending any active A/B trial whose
    /// baseline changed), applies runtime model updates, clears cached provider
    /// metadata, broadcasts events, and returns the fresh models snapshot.
    fn update_models(
        &self,
        update: ModelSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterModelsSnapshot, ModelUpdateError>>;

    /// Full snapshot of available prompt templates and active per-mode selections.
    fn prompts_snapshot(&self) -> PairWriterPromptsSnapshot;

    /// Validates, atomically persists (ending any active A/B trial whose
    /// baseline changed), applies runtime prompt updates, broadcasts events,
    /// and returns the fresh prompts snapshot.
    fn update_prompts(
        &self,
        update: PromptSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterPromptsSnapshot, PromptUpdateError>>;

    /// Returns the workspace's persisted cloud consent state and current
    /// required disclosure metadata (ADR 0017).
    fn cloud_consent_snapshot(&self) -> CloudConsentSnapshot {
        CloudConsentSnapshot::ungranted()
    }

    /// Grants or withdraws workspace cloud model consent (ADR 0017).
    /// Withdrawing consent immediately cancels in-flight cloud work, stops
    /// cloud A/B trials, reverts cloud modes to local defaults, and broadcasts
    /// workspace events.
    fn update_cloud_consent(
        &self,
        _update: CloudConsentUpdate,
    ) -> AgentFuture<'_, Result<CloudConsentSnapshot, CloudConsentUpdateError>> {
        Box::pin(async { Ok(CloudConsentSnapshot::ungranted()) })
    }

    /// Subscribes to workspace-wide pair-writer events for SSE.
    fn event_stream(&self) -> WorkspaceEventStream;

    /// Starts any background workers (for example chapter-settled startup
    /// recovery) idempotently once persisted settings are loaded.
    fn start_background_workers(&self) {}

    /// Signals long-lived event streams and background work to stop cleanly.
    fn shutdown(&self);
}

/// Persisted pair-writer conversation streaming and lifecycle.
pub trait ConversationEngine: Send + Sync {
    /// Starts a persisted conversation turn in an existing thread and returns
    /// an SSE stream. Dropping the stream does not cancel generation.
    fn start_thread_turn(
        &self,
        request: StartThreadTurnRequest,
    ) -> AgentFuture<'_, Result<ThreadTurnStream, CoordinatorError>>;

    /// Stops any actively streaming turn in `thread_id` and waits until the
    /// GPU permit is released.
    fn stop_thread_stream(&self, thread_id: &ThreadId) -> AgentFuture<'_, ()>;

    /// Cancels any actively streaming turn and pending comparison before
    /// `thread_id` is permanently deleted.
    fn cancel_for_delete(&self, thread_id: &ThreadId) -> AgentFuture<'_, ()>;

    /// Broadcasts a `threadActivity` workspace event.
    fn notify_thread_activity(
        &self,
        thread_id: ThreadId,
        document_id: ItemId,
        unread: bool,
        status: TurnStatus,
    );
}

/// Pause reviews, chapter-settled living artifacts, document lifecycle
/// notifications, and merged book living-artifact reads.
pub trait ReviewEngine: Send + Sync {
    /// Checks whether the active short-pause review model has required cloud
    /// consent before opening an SSE stream (ADR 0017).
    fn check_review_consent(&self) -> Result<(), ReplyError> {
        Ok(())
    }

    /// Checks whether the active chapter-review model has required cloud
    /// consent before queuing a settlement job (ADR 0017).
    fn check_settlement_consent(&self) -> Result<(), ReplyError> {
        Ok(())
    }

    /// Starts a pause-triggered SSE background review on one document. Dropping
    /// the returned stream cancels any in-flight model call immediately.
    fn start_document_review(&self, request: StartDocumentReviewRequest) -> DocumentReviewStream;

    /// Cancels active reviews, queued chapter jobs, and pending review A/B
    /// comparisons for permanently deleted documents.
    fn cancel_reviews_for_documents(&self, document_ids: &[ItemId]) -> AgentFuture<'_, ()>;

    /// Handles a document save: passively detects active findings whose cited
    /// passage changed and records durable zero-prose `acted` counts, cancels
    /// active pause reviews touching edited blocks, invalidates stale pending
    /// review comparisons, and schedules chapter-settled extraction.
    fn notify_document_saved(
        &self,
        document_id: ItemId,
        revision: String,
        content: String,
    ) -> AgentFuture<'_, ()>;

    /// Cancels queued or active chapter-settled jobs for moved documents.
    fn notify_documents_moved(&self, document_ids: &[ItemId]);

    /// Enqueues a document for chapter-settled extraction and continuity check.
    fn notify_chapter_settled(&self, document_id: ItemId);

    /// Enqueues entity-aware continuity re-evaluation across chapters in
    /// `book_root_id` after a writer saves, reverts, or deletes an artifact entry.
    fn reevaluate_book_continuity(
        &self,
        book_root_id: ItemId,
        cited_documents: Vec<ItemId>,
    ) -> AgentFuture<'_, ()>;

    /// Broadcasts a `findingsUpdated` workspace event.
    fn notify_findings_updated(&self, document_id: ItemId, count: usize);

    /// Broadcasts an `artifactsUpdated` workspace event.
    fn notify_artifacts_updated(&self, book_root_id: ItemId);

    /// Loads and deterministically merges living artifacts for `book_root_id`
    /// with zero model calls, using ADR 0014's revision fast path.
    fn load_book_artifacts(
        &self,
        items: Vec<WorkspaceItem>,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> AgentFuture<'_, Result<Vec<ArtifactEntry>, AgentServiceError>>;

    /// Loads merged book living artifacts formatted for a chat turn's reading.
    fn load_chat_living_artifacts(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Vec<LivingArtifactInput>>;
}

/// Opt-in blind A/B trial lifecycle and pending comparison resolution.
pub trait AbTrialService: Send + Sync {
    /// Current A/B trial configuration, variation, and time/memory/battery
    /// cost estimate.
    fn ab_trial_snapshot(&self) -> AgentFuture<'_, PairWriterAbTrialSnapshot>;

    /// Validates, atomically persists, and activates a new A/B trial, returning
    /// the updated snapshot.
    fn configure_ab_trial(
        &self,
        request: AbTrialConfigureRequest,
    ) -> AgentFuture<'_, Result<PairWriterAbTrialSnapshot, AbTrialConfigureError>>;

    /// Stops any active A/B trial atomically (idempotent), preserving
    /// accumulated statistics.
    fn end_ab_trial(&self) -> AgentFuture<'_, Result<(), AgentServiceError>>;

    /// Returns any pending blind chat comparison awaiting choice on `thread_id`.
    fn pending_comparison(&self, thread_id: &ThreadId) -> Option<PendingAbComparison>;

    /// Cancels any pending blind chat comparison on `thread_id` and persists
    /// its turn as `stopped`. Returns `true` if a pending comparison existed.
    fn cancel_pending_comparison(
        &self,
        thread_id: &ThreadId,
    ) -> AgentFuture<'_, Result<bool, AgentServiceError>>;

    /// Records the writer's blind chat choice, commits the winning reply,
    /// persists zero-prose statistics, reloads trial state atomically, and
    /// notifies thread activity.
    fn resolve_thread_turn_choice(
        &self,
        thread_id: ThreadId,
        turn_id: TurnId,
        choice: AbChoice,
    ) -> AgentFuture<'_, Result<AbChoiceResolution, AgentServiceError>>;

    /// Returns any pending blind review comparison awaiting choice on `document_id`.
    fn pending_review_comparison(&self, document_id: &ItemId) -> Option<PendingReviewAbComparison>;

    /// Cancels any pending blind review comparison on `document_id`.
    fn cancel_pending_review_comparison(&self, document_id: &ItemId) -> bool;

    /// Records the writer's blind review choice, activates the winning finding
    /// set (including single-owner continuity deduplication across sibling
    /// chapters), records zero-prose statistics, reloads trial state atomically,
    /// and broadcasts findings updates.
    fn resolve_document_review_choice(
        &self,
        document_id: ItemId,
        comparison_id: String,
        choice: AbChoice,
    ) -> AgentFuture<'_, Result<ReviewAbChoiceResolution, AgentServiceError>>;
}

/// Lightweight bundle of cohesive coordinator trait handles so callers and
/// unit tests can supply only the traits they exercise.
#[derive(Clone)]
pub struct AgentServices {
    pub runtime: Arc<dyn PairWriterRuntime>,
    pub conversations: Arc<dyn ConversationEngine>,
    pub reviews: Arc<dyn ReviewEngine>,
    pub ab_trials: Arc<dyn AbTrialService>,
}

impl AgentServices {
    /// Builds a bundle backed by one coordinator implementing all four traits.
    pub fn from_coordinator<C>(coordinator: Arc<C>) -> Self
    where
        C: PairWriterRuntime + ConversationEngine + ReviewEngine + AbTrialService + 'static,
    {
        Self {
            runtime: coordinator.clone(),
            conversations: coordinator.clone(),
            reviews: coordinator.clone(),
            ab_trials: coordinator,
        }
    }

    /// Trivial unconfigured null-object bundle for callers and unit tests that
    /// do not configure a concrete coordinator implementation.
    pub fn unconfigured() -> Self {
        Self::from_coordinator(Arc::new(UnconfiguredAgentServices))
    }

    pub fn with_runtime(mut self, runtime: Arc<dyn PairWriterRuntime>) -> Self {
        self.runtime = runtime;
        self
    }

    pub fn with_conversations(mut self, conversations: Arc<dyn ConversationEngine>) -> Self {
        self.conversations = conversations;
        self
    }

    pub fn with_reviews(mut self, reviews: Arc<dyn ReviewEngine>) -> Self {
        self.reviews = reviews;
        self
    }

    pub fn with_ab_trials(mut self, ab_trials: Arc<dyn AbTrialService>) -> Self {
        self.ab_trials = ab_trials;
        self
    }
}

/// Trivial null-object stub implementing all four coordinator contract traits
/// with no I/O, networking, or business logic, so downstream crates and unit
/// tests avoid depending on `writer-agent`.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredAgentServices;

fn unconfigured_detail() -> String {
    "No pair-writer provider is configured. Set WRITER_PAIR_WRITER=scripted to try the scripted pair writer.".to_owned()
}

fn unconfigured_mode_readiness() -> ModeReadiness {
    ModeReadiness {
        ready: false,
        model: None,
        locality: writer_domain::ModelLocality::Local,
        provider: None,
        sku: None,
        issue: Some(PairWriterIssue::NotConfigured),
        detail: Some(unconfigured_detail()),
    }
}

fn unconfigured_mode_model_info() -> ModeModelInfo {
    ModeModelInfo {
        model: None,
        default_model: None,
        locality: writer_domain::ModelLocality::Local,
        provider: None,
        sku: None,
        customized: false,
        ready: false,
        issue: Some(PairWriterIssue::NotConfigured),
        detail: Some(unconfigured_detail()),
        memory_warning: None,
    }
}

impl PairWriterRuntime for UnconfiguredAgentServices {
    fn is_scripted(&self) -> bool {
        false
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(async {
            let mode = unconfigured_mode_readiness();
            PairWriterStatus {
                ready: false,
                provider: None,
                model: None,
                issue: Some(PairWriterIssue::NotConfigured),
                detail: Some(unconfigured_detail()),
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

    fn power_status(&self) -> AgentFuture<'_, PowerPolicyStatus> {
        Box::pin(async { RawPowerReading::default().evaluate_policy(false, false, false) })
    }

    fn pause_state(&self) -> PauseState {
        PauseState::default()
    }

    fn set_pause_state(
        &self,
        paused: bool,
        resume_anyway: bool,
    ) -> AgentFuture<'_, Result<(PauseState, PowerPolicyStatus), AgentServiceError>> {
        Box::pin(async move {
            let state = PauseState {
                paused,
                resume_anyway,
            };
            let power = RawPowerReading::default().evaluate_policy(paused, resume_anyway, false);
            Ok((state, power))
        })
    }

    fn model_settings(&self) -> ModelSettings {
        ModelSettings::default()
    }

    fn models_snapshot(&self) -> AgentFuture<'_, PairWriterModelsSnapshot> {
        Box::pin(async {
            let mode = unconfigured_mode_model_info();
            PairWriterModelsSnapshot {
                provider: None,
                runtime_reachable: false,
                runtime_issue: Some(PairWriterIssue::NotConfigured),
                runtime_detail: Some(unconfigured_detail()),
                runtimes: PairWriterRuntimes::unconfigured(),
                cloud_consent: CloudConsentSnapshot::ungranted(),
                machine_memory_gb: None,
                available_model_memory_gb: None,
                settings: ModeSettingsView {
                    conversation: mode.clone(),
                    pause_review: mode.clone(),
                    review: mode,
                },
                combined_memory_warning: None,
                items: Vec::new(),
            }
        })
    }

    fn update_models(
        &self,
        update: ModelSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterModelsSnapshot, ModelUpdateError>> {
        Box::pin(async move {
            if update.is_empty() {
                return Err(ModelUpdateError::EmptyUpdate);
            }
            Err(ModelUpdateError::Unavailable {
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn prompts_snapshot(&self) -> PairWriterPromptsSnapshot {
        let mode_info = |name: &str| ModePromptInfo {
            prompt: name.to_owned(),
            default_prompt: name.to_owned(),
            digest: String::new(),
            version: name.to_owned(),
            customized: false,
        };
        PairWriterPromptsSnapshot {
            settings: PromptSettingsView {
                conversation: mode_info(CONVERSATION_GROUNDED_NAME),
                pause_review: mode_info(PAUSE_REVIEW_PROMPT_NAME),
                review: mode_info(CONTINUITY_PROMPT_NAME),
            },
            items: Vec::new(),
        }
    }

    fn update_prompts(
        &self,
        update: PromptSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterPromptsSnapshot, PromptUpdateError>> {
        Box::pin(async move {
            if let Some((mode, _)) = update.iter().next() {
                Err(PromptUpdateError::PromptNotFound { mode })
            } else {
                Err(PromptUpdateError::EmptyUpdate)
            }
        })
    }

    fn event_stream(&self) -> WorkspaceEventStream {
        let (_tx, rx) = mpsc::channel(1);
        WorkspaceEventStream::from_receiver(rx)
    }

    fn shutdown(&self) {}
}

impl ConversationEngine for UnconfiguredAgentServices {
    fn start_thread_turn(
        &self,
        _request: StartThreadTurnRequest,
    ) -> AgentFuture<'_, Result<ThreadTurnStream, CoordinatorError>> {
        Box::pin(async {
            Err(CoordinatorError::Reply(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "No pair-writer provider is configured.".to_owned(),
            }))
        })
    }

    fn stop_thread_stream(&self, _thread_id: &ThreadId) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn cancel_for_delete(&self, _thread_id: &ThreadId) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn notify_thread_activity(
        &self,
        _thread_id: ThreadId,
        _document_id: ItemId,
        _unread: bool,
        _status: TurnStatus,
    ) {
    }
}

impl ReviewEngine for UnconfiguredAgentServices {
    fn start_document_review(&self, _request: StartDocumentReviewRequest) -> DocumentReviewStream {
        let (tx, rx) = mpsc::channel(1);
        let _ = tx.try_send(DocumentReviewEvent::Done {
            status: DocumentReviewDoneStatus::Completed,
            findings_count: 0,
        });
        DocumentReviewStream::from_receiver(rx)
    }

    fn cancel_reviews_for_documents(&self, _document_ids: &[ItemId]) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn notify_document_saved(
        &self,
        _document_id: ItemId,
        _revision: String,
        _content: String,
    ) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn notify_documents_moved(&self, _document_ids: &[ItemId]) {}

    fn notify_chapter_settled(&self, _document_id: ItemId) {}

    fn reevaluate_book_continuity(
        &self,
        _book_root_id: ItemId,
        _cited_documents: Vec<ItemId>,
    ) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn notify_findings_updated(&self, _document_id: ItemId, _count: usize) {}

    fn notify_artifacts_updated(&self, _book_root_id: ItemId) {}

    fn load_book_artifacts(
        &self,
        _items: Vec<WorkspaceItem>,
        _book_root_id: ItemId,
        _kind: Option<ArtifactKind>,
    ) -> AgentFuture<'_, Result<Vec<ArtifactEntry>, AgentServiceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn load_chat_living_artifacts(
        &self,
        _document_id: ItemId,
    ) -> AgentFuture<'_, Vec<LivingArtifactInput>> {
        Box::pin(async { Vec::new() })
    }
}

impl AbTrialService for UnconfiguredAgentServices {
    fn ab_trial_snapshot(&self) -> AgentFuture<'_, PairWriterAbTrialSnapshot> {
        Box::pin(async {
            PairWriterAbTrialSnapshot {
                trial: None,
                machine_memory_gb: None,
                available_model_memory_gb: None,
            }
        })
    }

    fn configure_ab_trial(
        &self,
        _request: AbTrialConfigureRequest,
    ) -> AgentFuture<'_, Result<PairWriterAbTrialSnapshot, AbTrialConfigureError>> {
        Box::pin(async {
            Err(AbTrialConfigureError::Unavailable {
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn end_ab_trial(&self) -> AgentFuture<'_, Result<(), AgentServiceError>> {
        Box::pin(async { Ok(()) })
    }

    fn pending_comparison(&self, _thread_id: &ThreadId) -> Option<PendingAbComparison> {
        None
    }

    fn cancel_pending_comparison(
        &self,
        _thread_id: &ThreadId,
    ) -> AgentFuture<'_, Result<bool, AgentServiceError>> {
        Box::pin(async { Ok(false) })
    }

    fn resolve_thread_turn_choice(
        &self,
        _thread_id: ThreadId,
        _turn_id: TurnId,
        _choice: AbChoice,
    ) -> AgentFuture<'_, Result<AbChoiceResolution, AgentServiceError>> {
        Box::pin(async { Err(AgentServiceError::NotFound) })
    }

    fn pending_review_comparison(
        &self,
        _document_id: &ItemId,
    ) -> Option<PendingReviewAbComparison> {
        None
    }

    fn cancel_pending_review_comparison(&self, _document_id: &ItemId) -> bool {
        false
    }

    fn resolve_document_review_choice(
        &self,
        _document_id: ItemId,
        _comparison_id: String,
        _choice: AbChoice,
    ) -> AgentFuture<'_, Result<ReviewAbChoiceResolution, AgentServiceError>> {
        Box::pin(async { Err(AgentServiceError::NotFound) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unconfigured_agent_services_reports_not_configured() {
        let services = AgentServices::unconfigured();
        assert!(!services.runtime.is_scripted());
        let status = services.runtime.status().await;
        assert!(!status.ready);
        assert_eq!(status.issue, Some(PairWriterIssue::NotConfigured));

        let models = services.runtime.models_snapshot().await;
        assert!(!models.runtime_reachable);
        assert_eq!(models.runtime_issue, Some(PairWriterIssue::NotConfigured));

        let ab = services.ab_trials.ab_trial_snapshot().await;
        assert!(ab.trial.is_none());
    }
}
