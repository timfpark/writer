//! Provisional pair-writer readiness and background review endpoints.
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
    self as agent, AgentCoordinator, ReplyError, ReplyErrorKind,
    ReviewPassageInput as AgentReviewPassageInput, ReviewRequest, WorkspaceAgentEvent,
    WorkspaceEventStream,
};

use crate::AgentStoreHandle;
use crate::extract::Json;
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};
use crate::threads::TurnStatus;

/// The pair-writer coordinator shared across handlers.
pub type Agent = Arc<AgentCoordinator>;

const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_REVIEW_PASSAGES: usize = 200;
const MAX_PASSAGE_ID_BYTES: usize = 256;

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

/// One changed paragraph or scene sent for provisional background review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewPassageInput {
    /// Client-assigned stable identifier for the paragraph or scene block.
    pub passage_id: String,
    /// Zero-based block index in reading order within the document.
    pub index: u32,
    /// Plain prose text of the changed paragraph or scene.
    pub text: String,
    /// Content hash of `text` so callers correlate findings with the reviewed snapshot.
    pub content_hash: String,
}

/// Request to review changed paragraphs or scenes of one document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePairWriterReviewRequest {
    pub document_id: String,
    pub title: String,
    /// Changed paragraphs or scenes to review, in reading order.
    pub passages: Vec<ReviewPassageInput>,
    /// Optional document word count for quietness gates and `What it read`.
    #[serde(default)]
    #[schema(nullable = false)]
    pub document_word_count: Option<u32>,
}

/// The five pause-triggered background agents from ADR 0011.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ReviewAgentKind {
    WeakProse,
    Clarity,
    OpenQuestions,
    PovTense,
    Repetition,
}

impl From<agent::ReviewAgentKind> for ReviewAgentKind {
    fn from(kind: agent::ReviewAgentKind) -> Self {
        match kind {
            agent::ReviewAgentKind::WeakProse => Self::WeakProse,
            agent::ReviewAgentKind::Clarity => Self::Clarity,
            agent::ReviewAgentKind::OpenQuestions => Self::OpenQuestions,
            agent::ReviewAgentKind::PovTense => Self::PovTense,
            agent::ReviewAgentKind::Repetition => Self::Repetition,
        }
    }
}

/// Category filters defined in ADR 0011 for the Findings tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum FindingCategory {
    Prose,
    Continuity,
    Questions,
    Chapter,
    Rules,
}

impl From<agent::FindingCategory> for FindingCategory {
    fn from(category: agent::FindingCategory) -> Self {
        match category {
            agent::FindingCategory::Prose => Self::Prose,
            agent::FindingCategory::Continuity => Self::Continuity,
            agent::FindingCategory::Questions => Self::Questions,
            agent::FindingCategory::Chapter => Self::Chapter,
            agent::FindingCategory::Rules => Self::Rules,
        }
    }
}

/// Provisional passage anchor pointing to an exact substring inside one
/// reviewed passage, using UTF-16 code-unit offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FindingAnchor {
    pub passage_id: String,
    pub content_hash: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub quote: String,
}

impl From<agent::FindingAnchor> for FindingAnchor {
    fn from(anchor: agent::FindingAnchor) -> Self {
        Self {
            passage_id: anchor.passage_id,
            content_hash: anchor.content_hash,
            start_offset: anchor.start_offset,
            end_offset: anchor.end_offset,
            quote: anchor.quote,
        }
    }
}

/// Facts shown in a finding's collapsed `What it read` disclosure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FindingAudit {
    pub model: String,
    /// Prompt name and version when a prompt or rule set is used, or `null`.
    #[schema(required = true)]
    pub prompt_version: Option<String>,
    pub trigger: String,
    pub reason: String,
    pub sources: Vec<ChatReadSource>,
    pub total_words: u32,
}

impl From<agent::FindingAudit> for FindingAudit {
    fn from(audit: agent::FindingAudit) -> Self {
        Self {
            model: audit.model,
            prompt_version: audit.prompt_version,
            trigger: audit.trigger,
            reason: audit.reason,
            sources: audit.sources.into_iter().map(Into::into).collect(),
            total_words: audit.total_words,
        }
    }
}

/// One advice-only background review finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFinding {
    pub finding_id: String,
    pub agent: ReviewAgentKind,
    pub agent_label: String,
    pub category: FindingCategory,
    pub confidence: u32,
    pub note: String,
    pub anchor: FindingAnchor,
    pub audit: FindingAudit,
}

impl From<agent::ReviewFinding> for ReviewFinding {
    fn from(finding: agent::ReviewFinding) -> Self {
        Self {
            finding_id: finding.finding_id,
            agent: finding.agent.into(),
            agent_label: finding.agent_label,
            category: finding.category.into(),
            confidence: finding.confidence,
            note: finding.note,
            anchor: finding.anchor.into(),
            audit: finding.audit.into(),
        }
    }
}

/// Advice-only findings produced for one background review request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterReviewResponse {
    pub items: Vec<ReviewFinding>,
    pub model: String,
    /// Prompt name and version when a prompt or rule set is used, or `null`.
    #[schema(required = true)]
    pub prompt_version: Option<String>,
}

impl From<agent::ReviewResponse> for PairWriterReviewResponse {
    fn from(response: agent::ReviewResponse) -> Self {
        Self {
            items: response.items.into_iter().map(Into::into).collect(),
            model: response.model,
            prompt_version: response.prompt_version,
        }
    }
}

fn validate_review_request(body: &CreatePairWriterReviewRequest) -> Result<(), Problem> {
    let mut errors = Vec::new();
    if body.document_id.trim().is_empty() || body.document_id.len() > MAX_TITLE_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/documentId".to_owned(),
            detail: "Must be between 1 and 1,024 bytes.".to_owned(),
        });
    }
    if body.title.trim().is_empty() || body.title.len() > MAX_TITLE_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/title".to_owned(),
            detail: "Must be between 1 and 1,024 bytes.".to_owned(),
        });
    }
    if body.passages.is_empty() || body.passages.len() > MAX_REVIEW_PASSAGES {
        errors.push(ProblemFieldError {
            pointer: "/passages".to_owned(),
            detail: "Must contain between 1 and 200 passages.".to_owned(),
        });
    }
    let mut total_bytes = 0usize;
    for (idx, passage) in body.passages.iter().enumerate() {
        if passage.passage_id.trim().is_empty() || passage.passage_id.len() > MAX_PASSAGE_ID_BYTES {
            errors.push(ProblemFieldError {
                pointer: format!("/passages/{idx}/passageId"),
                detail: "Must be between 1 and 256 bytes.".to_owned(),
            });
        }
        if passage.content_hash.trim().is_empty()
            || passage.content_hash.len() > MAX_PASSAGE_ID_BYTES
        {
            errors.push(ProblemFieldError {
                pointer: format!("/passages/{idx}/contentHash"),
                detail: "Must be between 1 and 256 bytes.".to_owned(),
            });
        }
        if passage.text.contains('\0') {
            errors.push(ProblemFieldError {
                pointer: format!("/passages/{idx}/text"),
                detail: "Must not contain NUL characters.".to_owned(),
            });
        }
        total_bytes = total_bytes.saturating_add(passage.text.len());
    }
    if total_bytes > MAX_DOCUMENT_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/passages".to_owned(),
            detail: "Total passage text exceeds the 1 MiB limit.".to_owned(),
        });
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(Problem::validation_failed(errors))
    }
}

/// Review changed paragraphs or scenes for provisional background findings.
#[utoipa::path(
    post,
    path = "/pair-writer/reviews",
    operation_id = "createPairWriterReview",
    tag = "pair-writer",
    request_body = CreatePairWriterReviewRequest,
    responses(
        (
            status = 200,
            description = "Advice-only background findings for the changed passages.",
            body = PairWriterReviewResponse
        ),
        (
            status = 502,
            description = "The pair-writer provider failed before completing the review.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 503,
            description = "The pair writer is not configured or not ready.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 504,
            description = "The pair-writer provider timed out before completing the review.",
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
pub(crate) async fn create_pair_writer_review(
    State(agent): State<Agent>,
    Json(body): Json<CreatePairWriterReviewRequest>,
) -> Result<AxumJson<PairWriterReviewResponse>, Problem> {
    validate_review_request(&body)?;

    let request = ReviewRequest {
        document_id: body.document_id,
        title: body.title,
        passages: body
            .passages
            .into_iter()
            .map(|p| AgentReviewPassageInput {
                passage_id: p.passage_id,
                index: p.index,
                text: p.text,
                content_hash: p.content_hash,
            })
            .collect(),
        document_word_count: body.document_word_count,
    };

    let response = agent
        .provisional_review(request)
        .await
        .map_err(Problem::from)?;
    Ok(AxumJson(response.into()))
}
