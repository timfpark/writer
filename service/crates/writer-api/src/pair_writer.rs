//! Pair-writer readiness, global Pause, and workspace event endpoints.
//!
//! No message, document, or reply text is ever logged or placed in an error
//! response.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Json as AxumJson;
use axum::extract::State;
use axum::http::header;
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_agent::{
    self as agent, AgentCoordinator, ReplyError, ReplyErrorKind, WorkspaceAgentEvent,
    WorkspaceEventStream,
};

use crate::AgentStoreHandle;
use crate::extract::Json;
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};
use crate::threads::TurnStatus;

/// The pair-writer coordinator shared across handlers.
pub type Agent = Arc<AgentCoordinator>;

/// Why the pair writer is not ready to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PairWriterIssue {
    NotConfigured,
    RuntimeUnreachable,
    ModelMissing,
}

impl From<agent::PairWriterIssue> for PairWriterIssue {
    fn from(issue: agent::PairWriterIssue) -> Self {
        match issue {
            agent::PairWriterIssue::NotConfigured => Self::NotConfigured,
            agent::PairWriterIssue::RuntimeUnreachable => Self::RuntimeUnreachable,
            agent::PairWriterIssue::ModelMissing => Self::ModelMissing,
        }
    }
}

/// Host OS power source reported by the service (ADR 0011 / ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PowerSource {
    Ac,
    Battery,
}

impl From<agent::PowerSource> for PowerSource {
    fn from(src: agent::PowerSource) -> Self {
        match src {
            agent::PowerSource::Ac => Self::Ac,
            agent::PowerSource::Battery => Self::Battery,
        }
    }
}

/// Active background-review battery policy (ADR 0011 / ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PowerPolicy {
    Ac,
    Battery,
    LowBatteryAutoPaused,
}

impl From<agent::PowerPolicy> for PowerPolicy {
    fn from(policy: agent::PowerPolicy) -> Self {
        match policy {
            agent::PowerPolicy::Ac => Self::Ac,
            agent::PowerPolicy::Battery => Self::Battery,
            agent::PowerPolicy::LowBatteryAutoPaused => Self::LowBatteryAutoPaused,
        }
    }
}

/// OS power and battery policy exposed by `GET /api/v1/pair-writer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PowerPolicyStatus {
    pub source: PowerSource,
    /// Battery charge percentage (0-100), or `null` when unavailable.
    #[schema(required = true)]
    pub battery_percent: Option<u8>,
    pub low_power_mode: bool,
    pub policy: PowerPolicy,
    /// Recommended short typing-pause window in milliseconds (2,600 on AC; 12,000 on battery).
    pub pause_window_ms: u32,
    pub background_allowed: bool,
    pub chapter_settled_deferred: bool,
    pub duty_cycle_limited: bool,
}

impl From<agent::PowerPolicyStatus> for PowerPolicyStatus {
    fn from(p: agent::PowerPolicyStatus) -> Self {
        Self {
            source: p.source.into(),
            battery_percent: p.battery_percent,
            low_power_mode: p.low_power_mode,
            policy: p.policy.into(),
            pause_window_ms: p.pause_window_ms,
            background_allowed: p.background_allowed,
            chapter_settled_deferred: p.chapter_settled_deferred,
            duty_cycle_limited: p.duty_cycle_limited,
        }
    }
}

/// Per-mode readiness for conversation, pause review, and chapter-settled review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModeReadiness {
    pub ready: bool,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub issue: Option<PairWriterIssue>,
    #[schema(required = true)]
    pub detail: Option<String>,
}

impl From<agent::ModeReadiness> for ModeReadiness {
    fn from(m: agent::ModeReadiness) -> Self {
        Self {
            ready: m.ready,
            model: m.model,
            issue: m.issue.map(Into::into),
            detail: m.detail,
        }
    }
}

/// Per-mode readiness map exposed on `GET /api/v1/pair-writer` (ADR 0013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterModes {
    pub conversation: ModeReadiness,
    pub pause_review: ModeReadiness,
    pub review: ModeReadiness,
}

impl From<agent::PairWriterModes> for PairWriterModes {
    fn from(m: agent::PairWriterModes) -> Self {
        Self {
            conversation: m.conversation.into(),
            pause_review: m.pause_review.into(),
            review: m.review.into(),
        }
    }
}

/// Whether the pair writer can answer and, if not, what is missing, plus
/// per-mode status, global Pause state, and OS power/battery policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterStatus {
    pub ready: bool,
    /// Configured provider name, or `null` when none is configured.
    #[schema(required = true)]
    pub provider: Option<String>,
    /// Configured model name, or `null` when none is configured.
    #[schema(required = true)]
    pub model: Option<String>,
    /// Structured reason when `ready` is `false`; otherwise `null`.
    #[schema(required = true)]
    pub issue: Option<PairWriterIssue>,
    /// Short service-authored explanation of what is missing; otherwise `null`.
    #[schema(required = true)]
    pub detail: Option<String>,
    /// Per-mode model readiness for conversation, short-pause review, and chapter review.
    pub modes: PairWriterModes,
    /// Whether the writer has paused background work globally.
    pub paused: bool,
    /// Whether the writer has enabled the per-session `Resume anyway` override on low battery.
    pub resume_anyway: bool,
    /// Active OS power and battery policy.
    pub power: PowerPolicyStatus,
}

impl From<agent::PairWriterStatus> for PairWriterStatus {
    fn from(status: agent::PairWriterStatus) -> Self {
        Self {
            ready: status.ready,
            provider: status.provider,
            model: status.model,
            issue: status.issue.map(Into::into),
            detail: status.detail,
            modes: status.modes.into(),
            paused: status.paused,
            resume_anyway: status.resume_anyway,
            power: status.power.into(),
        }
    }
}

/// Request body for `PUT /api/v1/pair-writer/pause`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplacePairWriterPauseRequest {
    /// Whether background review work is globally paused (persisted).
    pub paused: bool,
    /// Per-session low-battery `Resume anyway` override (`false` when omitted).
    #[serde(default)]
    #[schema(nullable = false)]
    pub resume_anyway: bool,
}

/// Response returned by `PUT /api/v1/pair-writer/pause`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterPauseStatus {
    pub paused: bool,
    pub resume_anyway: bool,
    pub power: PowerPolicyStatus,
}

/// Payload of a `findingsUpdated` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FindingsUpdatedEvent {
    pub document_id: String,
    pub count: usize,
}

/// Payload of a `reviewAbReady` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAbReadyEvent {
    pub document_id: String,
    pub comparison_id: String,
    pub mode: crate::ab::AbTrialMode,
}

/// Payload of an `artifactsUpdated` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactsUpdatedEvent {
    pub book_root_id: String,
}

/// Payload of a `pauseChanged` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PauseChangedEvent {
    pub paused: bool,
    pub resume_anyway: bool,
}

/// Payload of a `powerChanged` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PowerChangedEvent {
    pub power: PowerPolicyStatus,
}

/// Payload of a `threadActivity` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadActivityEvent {
    pub thread_id: String,
    pub document_id: String,
    pub unread: bool,
    pub status: TurnStatus,
}

/// Payload of a `modelsChanged` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelsChangedEvent {
    #[schema(required = true)]
    pub conversation: Option<String>,
    #[schema(required = true)]
    pub pause_review: Option<String>,
    #[schema(required = true)]
    pub review: Option<String>,
}

/// ADR 0010 measured memory and speed for a model from `evals/results/`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredModelInfo {
    /// Peak runner resident memory in GB measured in ADR 0010.
    pub peak_memory_gb: f64,
    /// Median time to first visible conversation token in seconds, or `null`.
    #[schema(required = true)]
    pub ttft_seconds: Option<f64>,
    /// Median generation throughput in tokens per second.
    pub tokens_per_second: u32,
    /// Minimum recommended machine memory tier in GB per ADR 0010.
    pub recommended_machine_gb: u32,
}

impl From<agent::MeasuredModelMetrics> for MeasuredModelInfo {
    fn from(m: agent::MeasuredModelMetrics) -> Self {
        Self {
            peak_memory_gb: m.peak_memory_gb,
            ttft_seconds: m.ttft_seconds,
            tokens_per_second: m.tokens_per_second,
            recommended_machine_gb: m.recommended_machine_gb,
        }
    }
}

/// One model pulled in the active provider, enriched with ADR 0010 measurements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AvailableModel {
    pub name: String,
    #[schema(required = true)]
    pub size_bytes: Option<u64>,
    #[schema(required = true)]
    pub family: Option<String>,
    #[schema(required = true)]
    pub parameter_size: Option<String>,
    #[schema(required = true)]
    pub quantization: Option<String>,
    #[schema(required = true)]
    pub measured: Option<MeasuredModelInfo>,
    #[schema(required = true)]
    pub estimated_memory_gb: Option<f64>,
    pub exceeds_machine_memory: bool,
}

impl From<agent::AvailableModelInfo> for AvailableModel {
    fn from(m: agent::AvailableModelInfo) -> Self {
        Self {
            name: m.name,
            size_bytes: m.size_bytes,
            family: m.family,
            parameter_size: m.parameter_size,
            quantization: m.quantization,
            measured: m.measured.map(Into::into),
            estimated_memory_gb: m.estimated_memory_gb,
            exceeds_machine_memory: m.exceeds_machine_memory,
        }
    }
}

/// Active model choice, default, readiness, and memory warning for one mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModeModelSetting {
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub default_model: Option<String>,
    pub customized: bool,
    pub ready: bool,
    #[schema(required = true)]
    pub issue: Option<PairWriterIssue>,
    #[schema(required = true)]
    pub detail: Option<String>,
    #[schema(required = true)]
    pub memory_warning: Option<String>,
}

impl From<agent::ModeModelInfo> for ModeModelSetting {
    fn from(m: agent::ModeModelInfo) -> Self {
        Self {
            model: m.model,
            default_model: m.default_model,
            customized: m.customized,
            ready: m.ready,
            issue: m.issue.map(Into::into),
            detail: m.detail,
            memory_warning: m.memory_warning,
        }
    }
}

/// Per-mode model settings for conversation, short-pause review, and chapter review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterModelSettings {
    pub conversation: ModeModelSetting,
    pub pause_review: ModeModelSetting,
    pub review: ModeModelSetting,
}

impl From<agent::ModeSettingsView> for PairWriterModelSettings {
    fn from(s: agent::ModeSettingsView) -> Self {
        Self {
            conversation: s.conversation.into(),
            pause_review: s.pause_review.into(),
            review: s.review.into(),
        }
    }
}

/// Response returned by `GET /api/v1/pair-writer/models` and `PUT /api/v1/pair-writer/models`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterModelsResponse {
    #[schema(required = true)]
    pub provider: Option<String>,
    pub runtime_reachable: bool,
    #[schema(required = true)]
    pub runtime_issue: Option<PairWriterIssue>,
    #[schema(required = true)]
    pub runtime_detail: Option<String>,
    #[schema(required = true)]
    pub machine_memory_gb: Option<u32>,
    #[schema(required = true)]
    pub available_model_memory_gb: Option<f64>,
    pub settings: PairWriterModelSettings,
    #[schema(required = true)]
    pub combined_memory_warning: Option<String>,
    pub items: Vec<AvailableModel>,
}

impl From<agent::PairWriterModelsSnapshot> for PairWriterModelsResponse {
    fn from(s: agent::PairWriterModelsSnapshot) -> Self {
        Self {
            provider: s.provider,
            runtime_reachable: s.runtime_reachable,
            runtime_issue: s.runtime_issue.map(Into::into),
            runtime_detail: s.runtime_detail,
            machine_memory_gb: s.machine_memory_gb,
            available_model_memory_gb: s.available_model_memory_gb,
            settings: s.settings.into(),
            combined_memory_warning: s.combined_memory_warning,
            items: s.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// Request body for `PUT /api/v1/pair-writer/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplacePairWriterModelsRequest {
    /// Pulled model tag to activate for conversation.
    #[serde(default)]
    #[schema(nullable = false)]
    pub conversation: Option<String>,
    /// Pulled model tag to activate for short-pause background review.
    #[serde(default)]
    #[schema(nullable = false)]
    pub pause_review: Option<String>,
    /// Pulled model tag to activate for chapter-settled background review.
    #[serde(default)]
    #[schema(nullable = false)]
    pub review: Option<String>,
}

/// How much of the open document a turn reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ReadingScope {
    Whole,
    AroundSelection,
    AroundCursor,
}

impl From<ReadingScope> for agent::ReadingScope {
    fn from(scope: ReadingScope) -> Self {
        match scope {
            ReadingScope::Whole => Self::Whole,
            ReadingScope::AroundSelection => Self::AroundSelection,
            ReadingScope::AroundCursor => Self::AroundCursor,
        }
    }
}

impl From<agent::ReadingScope> for ReadingScope {
    fn from(scope: agent::ReadingScope) -> Self {
        match scope {
            agent::ReadingScope::Whole => Self::Whole,
            agent::ReadingScope::AroundSelection => Self::AroundSelection,
            agent::ReadingScope::AroundCursor => Self::AroundCursor,
        }
    }
}

/// The editor's active selection, used as the turn's focus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatSelectionInput {
    pub text: String,
}

/// Another document added to the turn with `+ Context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatContextDocument {
    pub document_id: String,
    pub title: String,
    pub content: String,
}

/// The kind of source recorded in `What it read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ChatSourceKind {
    Document,
    Selection,
    Finding,
    ContextDocument,
    LivingArtifact,
    History,
    Diff,
}

impl From<agent::ReadSourceKind> for ChatSourceKind {
    fn from(kind: agent::ReadSourceKind) -> Self {
        match kind {
            agent::ReadSourceKind::Document => Self::Document,
            agent::ReadSourceKind::Selection => Self::Selection,
            agent::ReadSourceKind::Finding => Self::Finding,
            agent::ReadSourceKind::ContextDocument => Self::ContextDocument,
            agent::ReadSourceKind::LivingArtifact => Self::LivingArtifact,
            agent::ReadSourceKind::History => Self::History,
            agent::ReadSourceKind::Diff => Self::Diff,
        }
    }
}

/// One source recorded in a reply's `done` event for `What it read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatReadSource {
    pub kind: ChatSourceKind,
    #[schema(required = true)]
    pub document_id: Option<String>,
    #[schema(required = true)]
    pub title: Option<String>,
    #[schema(required = true)]
    pub scope: Option<ReadingScope>,
    pub word_count: u32,
    pub label: String,
}

impl From<agent::ReadSource> for ChatReadSource {
    fn from(source: agent::ReadSource) -> Self {
        Self {
            kind: source.kind.into(),
            document_id: source.document_id,
            title: source.title,
            scope: source.scope.map(Into::into),
            word_count: source.word_count,
            label: source.label,
        }
    }
}

/// Payload of a `delta` SSE event carrying streamed reply text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatReplyDelta {
    pub text: String,
}

/// Timing and token counts reported by the model runtime for one reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatReplyMetrics {
    /// Milliseconds from sending the model request to the first visible reply token.
    #[schema(required = true)]
    pub first_token_ms: Option<u64>,
    /// Total milliseconds reported by the model runtime for the reply.
    #[schema(required = true)]
    pub total_ms: Option<u64>,
    /// Milliseconds spent loading the model into memory, when reported.
    #[schema(required = true)]
    pub load_ms: Option<u64>,
    /// Milliseconds spent evaluating the prompt, when reported.
    #[schema(required = true)]
    pub prompt_eval_ms: Option<u64>,
    /// Milliseconds spent generating output tokens, when reported.
    #[schema(required = true)]
    pub eval_ms: Option<u64>,
    /// Number of prompt tokens evaluated, when reported.
    #[schema(required = true)]
    pub prompt_tokens: Option<u64>,
    /// Number of output tokens generated, when reported.
    #[schema(required = true)]
    pub output_tokens: Option<u64>,
}

impl From<agent::ReplyMetrics> for ChatReplyMetrics {
    fn from(metrics: agent::ReplyMetrics) -> Self {
        Self {
            first_token_ms: metrics.first_token_ms,
            total_ms: metrics.total_ms,
            load_ms: metrics.load_ms,
            prompt_eval_ms: metrics.prompt_eval_ms,
            eval_ms: metrics.eval_ms,
            prompt_tokens: metrics.prompt_tokens,
            output_tokens: metrics.output_tokens,
        }
    }
}

impl From<ReplyError> for Problem {
    fn from(error: ReplyError) -> Self {
        let code = match error.kind {
            ReplyErrorKind::Unavailable => ProblemCode::Unavailable,
            ReplyErrorKind::UpstreamFailed => ProblemCode::UpstreamFailed,
            ReplyErrorKind::UpstreamTimeout => ProblemCode::UpstreamTimeout,
        };
        Self::new(code, error.detail)
    }
}

/// Report whether the pair writer is ready to answer and, if not, what is
/// missing.
#[utoipa::path(
    get,
    path = "/pair-writer",
    operation_id = "getPairWriter",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Whether the pair writer is ready and, if not, what is missing.",
            body = PairWriterStatus
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_pair_writer(State(agent): State<Agent>) -> AxumJson<PairWriterStatus> {
    AxumJson(agent.status().await.into())
}

/// Persist global background-review Pause state and session low-battery
/// `resumeAnyway` override, immediately cancelling any in-flight review when
/// paused (ADR 0011 / ADR 0013 / ADR 0014).
#[utoipa::path(
    put,
    path = "/pair-writer/pause",
    operation_id = "replacePairWriterPause",
    tag = "pair-writer",
    request_body = ReplacePairWriterPauseRequest,
    responses(
        (
            status = 200,
            description = "Updated Pause and power policy state.",
            body = PairWriterPauseStatus
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        BodyProblems,
    )
)]
pub(crate) async fn replace_pair_writer_pause(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Json(body): Json<ReplacePairWriterPauseRequest>,
) -> Result<AxumJson<PairWriterPauseStatus>, Problem> {
    let state = {
        let _guard = agent.lock_settings().await;
        let mut settings = agent_store.get_settings().await?;
        settings.paused = body.paused;
        agent_store.replace_settings(settings).await?;
        agent.set_pause_state(body.paused, body.resume_anyway)
    };
    let power = agent.power_status().await.into();
    Ok(AxumJson(PairWriterPauseStatus {
        paused: state.paused,
        resume_anyway: state.resume_anyway,
        power,
    }))
}

/// List pulled models from the active runtime, ADR 0010 measurements, current
/// per-mode model choices, and machine memory warnings (ADR 0010 / ADR 0013).
#[utoipa::path(
    get,
    path = "/pair-writer/models",
    operation_id = "listPairWriterModels",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Pulled models, active per-mode model settings, and memory sizing.",
            body = PairWriterModelsResponse
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn list_pair_writer_models(
    State(agent): State<Agent>,
) -> AxumJson<PairWriterModelsResponse> {
    AxumJson(agent.models_snapshot().await.into())
}

/// Switch the active model for one or more pair-writer modes at run time,
/// validating against the runtime's pulled models, persisting to workspace
/// settings, and clearing cached `/api/show` thinking metadata (ADR 0013 / ADR 0014).
#[utoipa::path(
    put,
    path = "/pair-writer/models",
    operation_id = "replacePairWriterModels",
    tag = "pair-writer",
    request_body = ReplacePairWriterModelsRequest,
    responses(
        (
            status = 200,
            description = "Updated per-mode model settings and pulled models.",
            body = PairWriterModelsResponse
        ),
        (
            status = 503,
            description = "The model runtime is unconfigured or unreachable.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        BodyProblems,
    )
)]
pub(crate) async fn replace_pair_writer_models(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Json(body): Json<ReplacePairWriterModelsRequest>,
) -> Result<AxumJson<PairWriterModelsResponse>, Problem> {
    let update = agent::ModelSettingsUpdate {
        conversation: body.conversation,
        pause_review: body.pause_review,
        review: body.review,
    };

    let (normalized, _installed) = agent.validate_model_update(&update).await.map_err(|err| {
        match err {
            agent::ModelUpdateError::EmptyUpdate => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: String::new(),
                    detail: "Specify at least one mode model to update.".to_owned(),
                }])
            }
            agent::ModelUpdateError::InvalidModelName { mode } => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: mode.json_pointer().to_owned(),
                    detail: "Model name must be a non-empty tag without whitespace.".to_owned(),
                }])
            }
            agent::ModelUpdateError::ModelNotPulled { mode, provider } => {
                let detail = if provider == "ollama" {
                    "The selected model is not pulled in Ollama. Pull it with `ollama pull` first."
                        .to_owned()
                } else {
                    "The selected model is not available in the active provider.".to_owned()
                };
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: mode.json_pointer().to_owned(),
                    detail,
                }])
            }
            agent::ModelUpdateError::Unavailable { detail } => {
                Problem::new(ProblemCode::Unavailable, detail)
            }
        }
    })?;

    {
        let _guard = agent.lock_settings().await;
        let mut persisted = agent_store.get_settings().await?;
        agent
            .default_models()
            .apply_persisted_update(&mut persisted, &normalized);
        let mut next_models = agent.model_settings();
        if let Some(ref conv) = normalized.conversation {
            next_models.conversation = Some(conv.clone());
        }
        if let Some(ref pause) = normalized.pause_review {
            next_models.pause_review = Some(pause.clone());
        }
        if let Some(ref rev) = normalized.review {
            next_models.review = Some(rev.clone());
        }
        let prompt_view = agent.prompts_snapshot().settings;
        let ended_trial =
            agent::end_ab_trial_if_baseline_changed(&mut persisted, &next_models, &prompt_view);
        let updated_trial = persisted.active_ab_trial.clone();
        agent_store.replace_settings(persisted).await?;
        agent.apply_model_update(&normalized);
        if ended_trial {
            agent.set_ab_trial_config(updated_trial);
        }
    }

    Ok(AxumJson(agent.models_snapshot().await.into()))
}

/// Workspace-wide SSE event stream for background findings updates, Pause
/// changes, OS power state transitions, model switches, and chat thread activity (ADR 0013).
#[utoipa::path(
    get,
    path = "/pair-writer/events",
    operation_id = "getPairWriterEvents",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Server-Sent Events stream of workspace pair-writer events (`findingsUpdated`, `artifactsUpdated`, `pauseChanged`, `powerChanged`, `threadActivity`, `modelsChanged`).",
            content_type = "text/event-stream",
            body = String
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_pair_writer_events(State(agent): State<Agent>) -> Response {
    let stream = agent.event_stream();
    let sse = Sse::new(WorkspaceEventsSseStream { inner: stream }).keep_alive(KeepAlive::default());
    let mut response = sse.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-cache".parse().expect("valid"));
    response
}

struct WorkspaceEventsSseStream {
    inner: WorkspaceEventStream,
}

impl Stream for WorkspaceEventsSseStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(event)) => {
                let sse = match event {
                    WorkspaceAgentEvent::FindingsUpdated { document_id, count } => {
                        let payload = FindingsUpdatedEvent {
                            document_id: document_id.as_str().to_owned(),
                            count,
                        };
                        Event::default()
                            .event("findingsUpdated")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::ReviewAbReady {
                        document_id,
                        comparison_id,
                        mode,
                    } => {
                        let payload = ReviewAbReadyEvent {
                            document_id: document_id.as_str().to_owned(),
                            comparison_id,
                            mode: mode.into(),
                        };
                        Event::default()
                            .event("reviewAbReady")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::ArtifactsUpdated { book_root_id } => {
                        let payload = ArtifactsUpdatedEvent {
                            book_root_id: book_root_id.as_str().to_owned(),
                        };
                        Event::default()
                            .event("artifactsUpdated")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::PauseChanged {
                        paused,
                        resume_anyway,
                    } => {
                        let payload = PauseChangedEvent {
                            paused,
                            resume_anyway,
                        };
                        Event::default()
                            .event("pauseChanged")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::PowerChanged { power } => {
                        let payload = PowerChangedEvent {
                            power: power.into(),
                        };
                        Event::default()
                            .event("powerChanged")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::ThreadActivity {
                        thread_id,
                        document_id,
                        unread,
                        status,
                    } => {
                        let payload = ThreadActivityEvent {
                            thread_id: thread_id.as_str().to_owned(),
                            document_id: document_id.as_str().to_owned(),
                            unread,
                            status: status.into(),
                        };
                        Event::default()
                            .event("threadActivity")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::ModelsChanged {
                        conversation,
                        pause_review,
                        review,
                    } => {
                        let payload = ModelsChangedEvent {
                            conversation,
                            pause_review,
                            review,
                        };
                        Event::default()
                            .event("modelsChanged")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::PromptsChanged {
                        conversation,
                        pause_review,
                        review,
                    } => {
                        let payload = crate::ab::PromptsChangedEvent {
                            conversation,
                            pause_review,
                            review,
                        };
                        Event::default()
                            .event("promptsChanged")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    WorkspaceAgentEvent::AbTrialChanged { active } => {
                        let payload = crate::ab::AbTrialChangedEvent { active };
                        Event::default()
                            .event("abTrialChanged")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                };
                Poll::Ready(Some(Ok(sse)))
            }
        }
    }
}
