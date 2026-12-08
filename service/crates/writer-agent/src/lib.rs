//! Pair-writer agent coordinator, model provider trait, 19,000-word reading
//! assembly, bounded revived-thread diff, prompt registry, and Ollama and
//! scripted providers (ADR 0013 and ADR 0014).
//!
//! No type here comes from axum, Tower, or utoipa, and nothing logs request,
//! document, or reply text.

pub mod ab;
pub mod artifacts;
pub mod coordinator;
pub mod diff;
pub mod models;
pub mod ollama;
pub mod power;
pub mod prompt;
pub mod quietness;
pub mod reading;
pub mod review;
pub mod scripted;

use std::future::Future;
use std::pin::Pin;

#[cfg(test)]
use tokio::sync::mpsc;

pub use ab::{
    AbChoice, AbChoiceResolution, AbSlot, AbTrialConfigureError, AbTrialConfigureRequest,
    AbTrialCostEstimate, AbTrialView, BlindReviewFinding, BlindReviewPassage,
    MAX_TRIAL_DURATION_HOURS, MAX_TRIAL_SAMPLES, PairWriterAbTrialSnapshot, PendingAbComparison,
    PendingAbComparisonRecord, PendingReviewAbComparison, PendingReviewAbComparisonRecord,
    SampleDecision, build_trial_cost_estimate, build_trial_view, end_ab_trial_if_baseline_changed,
    evaluate_trial_sampling, random_bool, random_uuid_v4, validate_and_build_ab_trial,
};

pub use artifacts::{
    compute_entry_id, continuity_dedup_key, continuity_finding_id, continuity_schema,
    deduplicate_continuity_candidates, facts_indicate_conflict, format_story_notes_for_prompt,
    format_timeline_for_prompt, living_artifacts_for_chat, merge_book_artifacts,
    parse_continuity_response, parse_story_notes_response, parse_timeline_response,
    scripted_check_continuity, scripted_check_continuity_for_variant, scripted_extract_story_notes,
    scripted_extract_timeline, story_notes_schema, timeline_schema,
};
pub use coordinator::{
    AgentCoordinator, ChapterArtifactsContext, ConversationRepository, CoordinatorError,
    DEFAULT_CHAPTER_SETTLE_DELAY, DocumentReviewDoneStatus, DocumentReviewEvent,
    DocumentReviewPassageInput, DocumentReviewStream, FindingsRepository, LiveFindingAnchor,
    LiveReviewFinding, ModelChatRequest, ModelProvider, ModelReplyStream, ModelStreamEvent,
    ModelStructuredRequest, PauseState, RepositoryError, ScriptedChatHint, ScriptedStreamOverride,
    StartDocumentReviewRequest, StartThreadTurnRequest, StartTurnContextDocument,
    StructuredCompletion, ThreadTurnEvent, ThreadTurnStarted, ThreadTurnStream,
    WorkspaceAgentEvent, WorkspaceEventStream,
};
pub use diff::{MAX_REVIVAL_DIFF_WORDS, compute_revival_diff};
pub use models::{
    AvailableModelInfo, FixedMemoryMonitor, HostMemoryMonitor, InstalledModel,
    MeasuredModelMetrics, ModeModelInfo, ModeSettingsView, ModelMode, ModelSettings,
    ModelSettingsUpdate, ModelUpdateError, OsMemoryMonitor, PairWriterModelsSnapshot,
    available_model_memory_gb, estimate_model_memory_gb, lookup_measured_model,
    normalize_requested_model, recommended_machine_gb_for,
};
pub use ollama::{
    DEFAULT_CONVERSATION_MODEL, DEFAULT_OLLAMA_HOST, DEFAULT_PAUSE_REVIEW_MODEL,
    DEFAULT_REVIEW_MODEL, OllamaConfig, OllamaProvider, normalize_ollama_host,
    ollama_host_is_loopback,
};
pub use power::{
    AC_PAUSE_WINDOW_MS, BATTERY_DUTY_BUDGET, BATTERY_DUTY_WINDOW, BATTERY_PAUSE_WINDOW_MS,
    FixedPowerMonitor, LOW_BATTERY_PERCENT, OsPowerMonitor, PowerMonitor, PowerPolicy,
    PowerPolicyStatus, PowerSource, RawPowerReading,
};
pub use prompt::{
    AvailablePromptInfo, CONVERSATION_CONCISE_NAME, CONVERSATION_GROUNDED_NAME,
    CONVERSATION_SHARP_NAME, CatalogPrompt, ModePromptInfo, PairWriterPromptsSnapshot,
    PromptMessage, PromptMode, PromptRegistry, PromptSettings, PromptSettingsUpdate,
    PromptSettingsView, PromptSource, PromptTemplate, PromptUpdateError,
    conversation_concise_prompt, conversation_grounded_prompt, conversation_sharp_prompt,
};
pub use quietness::{
    CHAPTER_MIN_WORDS, CapCandidate, DocumentShape, MAX_FINDINGS_PER_CHAPTER,
    MAX_PAUSE_FINDINGS_PER_SCENE, SCENE_MIN_WORDS, apply_density_caps, apply_scene_density_caps,
    detect_document_shape, is_fiction_only_agent, pause_quietness_skip_reason,
};
pub use reading::{
    AssembledReading, READING_LIMIT_WORDS, RESERVE_WORDS, assemble_reading, count_words,
    strip_markdown_inline,
};
pub use review::{
    FindingAnchor, FindingAudit, FindingCategory, ReviewAgentKind, ReviewFinding,
    ReviewPassageInput, ReviewRequest, ReviewResponse, SCRIPTED_REVIEW_PROMPT_VERSION,
    scripted_review,
};
pub use scripted::{DEFAULT_SCRIPTED_MODEL, ScriptedConfig, ScriptedMode, ScriptedProvider};

/// A boxed future, so [`ModelProvider`] and [`ConversationRepository`] are object-safe.
pub type AgentFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why the pair writer is not ready to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairWriterIssue {
    NotConfigured,
    RuntimeUnreachable,
    ModelMissing,
}

/// Per-mode model readiness reported in [`PairWriterStatus`] (ADR 0013).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeReadiness {
    pub ready: bool,
    pub model: Option<String>,
    pub issue: Option<PairWriterIssue>,
    pub detail: Option<String>,
}

/// Readiness for each pair-writer execution mode (ADR 0013).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairWriterModes {
    pub conversation: ModeReadiness,
    pub pause_review: ModeReadiness,
    pub review: ModeReadiness,
}

/// Whether the pair writer can answer and, if not, what is missing, plus
/// per-mode readiness, global Pause state, and OS power/battery policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairWriterStatus {
    pub ready: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub issue: Option<PairWriterIssue>,
    pub detail: Option<String>,
    pub modes: PairWriterModes,
    pub paused: bool,
    pub resume_anyway: bool,
    pub power: PowerPolicyStatus,
}

/// How much of the open document a turn reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadingScope {
    Whole,
    AroundSelection,
    AroundCursor,
}

/// Who spoke an earlier turn in a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRole {
    Writer,
    Assistant,
}

/// One earlier message in the active thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryMessage {
    pub role: HistoryRole,
    pub text: String,
}

/// The open document as it stands when the writer sends, unsaved edits
/// included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentInput {
    pub document_id: String,
    pub title: String,
    pub content: String,
    /// When the caller already windowed a document past the reading limit,
    /// the scope it used.
    pub scope: Option<ReadingScope>,
    /// Approximate character offset of the caret inside `content` when no
    /// selection is active and `content` exceeds the reading limit.
    pub cursor_offset: Option<usize>,
}

/// Another document added with `+ Context`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextDocument {
    pub document_id: String,
    pub title: String,
    pub content: String,
}

/// A pinned finding handed off from the Findings tab to a Chat thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingContext {
    pub agent: String,
    pub quote: String,
    pub note: String,
}

/// A living artifact block (Story notes, Timeline, etc.) included in the
/// turn's bounded reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivingArtifactInput {
    pub kind: String,
    pub title: String,
    pub content: String,
}

/// One conversation turn sent to the pair writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTurnRequest {
    pub message: String,
    pub document: DocumentInput,
    pub selection: Option<String>,
    pub finding: Option<FindingContext>,
    pub artifacts: Vec<LivingArtifactInput>,
    pub context_documents: Vec<ContextDocument>,
    pub history: Vec<HistoryMessage>,
    pub revival_diff: Option<String>,
}

/// What kind of source a turn read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSourceKind {
    Document,
    Selection,
    Finding,
    ContextDocument,
    LivingArtifact,
    History,
    Diff,
}

/// One recorded source for `What it read`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSource {
    pub kind: ReadSourceKind,
    pub document_id: Option<String>,
    pub title: Option<String>,
    pub scope: Option<ReadingScope>,
    pub artifact_kind: Option<String>,
    pub word_count: u32,
    pub label: String,
}

/// Timing and token counts reported by the model runtime for one reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyMetrics {
    pub first_token_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub load_ms: Option<u64>,
    pub prompt_eval_ms: Option<u64>,
    pub eval_ms: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// Facts reported when a test reply finishes.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplyDone {
    pub model: String,
    pub prompt_version: Option<String>,
    pub sources: Vec<ReadSource>,
    pub metrics: Option<ReplyMetrics>,
}

/// The failure kind for a reply that could not start or failed mid-stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyErrorKind {
    Unavailable,
    UpstreamFailed,
    UpstreamTimeout,
}

/// A service-authored error that never quotes user or document text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyError {
    pub kind: ReplyErrorKind,
    pub detail: String,
}

/// Events produced by a streaming test reply.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReplyEvent {
    Delta(String),
    Done(ReplyDone),
    Error(ReplyError),
}

/// A stream of [`ReplyEvent`] items that cancels generation when dropped.
#[cfg(test)]
pub(crate) struct ReplyStream {
    rx: mpsc::Receiver<ReplyEvent>,
}

#[cfg(test)]
impl ReplyStream {
    /// Creates a stream from a channel receiver; dropping the stream closes
    /// the channel so the producer can cancel immediately.
    pub(crate) fn from_receiver(rx: mpsc::Receiver<ReplyEvent>) -> Self {
        Self { rx }
    }

    pub(crate) async fn recv(&mut self) -> Option<ReplyEvent> {
        self.rx.recv().await
    }
}

/// Used when no pair-writer provider is configured; the service starts
/// cleanly and reports the pair writer as not ready.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredProvider;

impl ModelProvider for UnconfiguredProvider {
    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(async {
            let detail = "No pair-writer provider is configured. Set WRITER_PAIR_WRITER=scripted to try the scripted pair writer.".to_owned();
            let mode = ModeReadiness {
                ready: false,
                model: None,
                issue: Some(PairWriterIssue::NotConfigured),
                detail: Some(detail.clone()),
            };
            PairWriterStatus {
                ready: false,
                provider: None,
                model: None,
                issue: Some(PairWriterIssue::NotConfigured),
                detail: Some(detail),
                modes: PairWriterModes {
                    conversation: mode.clone(),
                    pause_review: mode.clone(),
                    review: mode,
                },
                paused: false,
                resume_anyway: false,
                power: RawPowerReading::default().evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async {
            Err(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "No pair-writer provider is configured.".to_owned(),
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
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn complete_structured(
        &self,
        _request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
        Box::pin(async {
            Err(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn uses_prompt_template(&self) -> bool {
        false
    }
}
