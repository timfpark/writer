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
use crate::problem::{BodyProblems, Problem, ProblemCode};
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
    let mut settings = agent_store.get_settings().await?;
    settings.paused = body.paused;
    agent_store.replace_settings(settings).await?;

    let state = agent.set_pause_state(body.paused, body.resume_anyway);
    let power = agent.power_status().await.into();
    Ok(AxumJson(PairWriterPauseStatus {
        paused: state.paused,
        resume_anyway: state.resume_anyway,
        power,
    }))
}

/// Workspace-wide SSE event stream for background findings updates, Pause
/// changes, OS power state transitions, and chat thread activity (ADR 0013).
#[utoipa::path(
    get,
    path = "/pair-writer/events",
    operation_id = "getPairWriterEvents",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Server-Sent Events stream of workspace pair-writer events (`findingsUpdated`, `pauseChanged`, `powerChanged`, `threadActivity`).",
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
                };
                Poll::Ready(Some(Ok(sse)))
            }
        }
    }
}
