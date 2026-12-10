//! Pair-writer agent contracts: [`ModelProvider`], [`PowerMonitor`],
//! [`HostMemoryMonitor`], shared DTOs and error enums, pure [`model_matches`],
//! cohesive coordinator traits ([`PairWriterRuntime`], [`ConversationEngine`],
//! [`ReviewEngine`], [`AbTrialService`]), [`AgentServices`], and trivial
//! null-object/fixed stubs for downstream callers and unit tests.
//!
//! No type here comes from axum, Tower, or utoipa, and no type here performs
//! network or OS I/O.

pub mod ab;
pub mod models;
pub mod power;
pub mod prompt;
pub mod provider;
pub mod review;
pub mod services;

use std::future::Future;
use std::pin::Pin;

pub use ab::{
    AbChoice, AbChoiceResolution, AbSlot, AbTrialConfigureError, AbTrialConfigureRequest,
    AbTrialCostEstimate, AbTrialView, BlindReviewFinding, BlindReviewPassage,
    MAX_TRIAL_DURATION_HOURS, MAX_TRIAL_SAMPLES, PairWriterAbTrialSnapshot, PendingAbComparison,
    PendingAbComparisonRecord, PendingReviewAbComparison, PendingReviewAbComparisonRecord,
    ReviewAbChoiceResolution, SampleDecision,
};
pub use models::{
    AvailableModelInfo, FixedMemoryMonitor, HostMemoryMonitor, InstalledModel,
    MeasuredModelMetrics, ModeModelInfo, ModeSettingsView, ModelMode, ModelSettings,
    ModelSettingsUpdate, ModelUpdateError, PairWriterModelsSnapshot, available_model_memory_gb,
    build_models_snapshot, estimate_model_memory_gb, lookup_measured_model,
    normalize_requested_model, recommended_machine_gb_for,
};
pub use power::{
    AC_PAUSE_WINDOW_MS, BATTERY_DUTY_BUDGET, BATTERY_DUTY_WINDOW, BATTERY_PAUSE_WINDOW_MS,
    FixedPowerMonitor, LOW_BATTERY_PERCENT, PauseState, PowerMonitor, PowerPolicy,
    PowerPolicyStatus, PowerSource, RawPowerReading,
};
pub use prompt::{
    AvailablePromptInfo, CONTINUITY_PROMPT_NAME, CONTINUITY_STRICT_PROMPT_NAME,
    CONVERSATION_CONCISE_NAME, CONVERSATION_GROUNDED_NAME, CONVERSATION_SHARP_NAME, ModePromptInfo,
    PAUSE_REVIEW_PROMPT_NAME, PAUSE_REVIEW_STRICT_PROMPT_NAME, PairWriterPromptsSnapshot,
    PromptMessage, PromptMode, PromptSettings, PromptSettingsUpdate, PromptSettingsView,
    PromptSource, PromptUpdateError, STORY_NOTES_PROMPT_NAME, TIMELINE_PROMPT_NAME,
};
pub use provider::{
    ModelChatRequest, ModelProvider, ModelReplyStream, ModelStreamEvent, ModelStructuredRequest,
    ScriptedChatHint, ScriptedStreamOverride, ScriptedStructuredHint, StructuredCompletion,
    UnconfiguredProvider,
};
pub use review::{
    DocumentReviewDoneStatus, DocumentReviewEvent, DocumentReviewPassageInput,
    DocumentReviewStream, FindingAnchor, FindingAudit, FindingCategory, LiveFindingAnchor,
    LiveReviewFinding, ReviewAgentKind, ReviewFinding, ReviewPassageInput, ReviewRequest,
    ReviewResponse, StartDocumentReviewRequest, agent_prompt_slug,
};
pub use services::{
    AbTrialService, AgentServiceError, AgentServices, ConversationEngine, CoordinatorError,
    PairWriterRuntime, ReviewEngine, StartThreadTurnRequest, StartTurnContextDocument,
    ThreadTurnEvent, ThreadTurnStarted, ThreadTurnStream, UnconfiguredAgentServices,
    WorkspaceAgentEvent, WorkspaceEventStream,
};

/// A boxed future, so [`ModelProvider`], [`PowerMonitor`], [`HostMemoryMonitor`],
/// and the cohesive coordinator traits are object-safe.
pub type AgentFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Checks whether an installed model tag matches `configured`, treating an
/// untagged name like `gemma4` as matching `gemma4:latest`.
pub fn model_matches(installed: &str, configured: &str) -> bool {
    if installed == configured {
        return true;
    }
    if !configured.contains(':')
        && let Some(stem) = installed.strip_suffix(":latest")
    {
        return stem == configured;
    }
    false
}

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

/// The bounded reading produced from a [`ChatTurnRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledReading {
    pub document_id: String,
    pub document_title: String,
    pub document_text: String,
    pub document_scope: ReadingScope,
    pub document_words: usize,
    pub selection: Option<String>,
    pub finding: Option<FindingContext>,
    pub artifacts: Vec<LivingArtifactInput>,
    pub context_documents: Vec<ContextDocument>,
    pub history: Vec<HistoryMessage>,
    pub revival_diff: Option<String>,
    pub dropped_history_turns: usize,
    pub sources: Vec<ReadSource>,
    pub total_words: usize,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_matches_exact_and_implicit_latest_tag() {
        assert!(model_matches("gemma4:31b-mlx", "gemma4:31b-mlx"));
        assert!(model_matches("gemma4:latest", "gemma4"));
        assert!(!model_matches("gemma4:31b-mlx", "gemma4"));
        assert!(!model_matches("gemma4:latest", "gemma4:31b-mlx"));
    }
}
