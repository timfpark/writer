//! Persisted pair-writer conversation threads, turns, audit records, and
//! on-demand exports (ADR 0014).
//!
//! No thread title, user message, assistant reply, selection, quote, or
//! snapshot text is ever logged or included in an error response.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_agent::{
    AgentFuture, ConversationRepository, CoordinatorError, RepositoryError, ScriptedStreamOverride,
    StartThreadTurnRequest, StartTurnContextDocument, ThreadTurnEvent, ThreadTurnStream,
};
use writer_domain::{
    self as domain, Conflict, FindingId, ItemId, MAX_CONTENT_BYTES, MAX_MESSAGE_BYTES, Markdown,
    NewThread, PageQuery, SnapshotId, ThreadId, ThreadListQuery, Title, TurnId,
    derive_thread_title,
};
use writer_storage::{AgentStore, StoreError};

use crate::AgentStoreHandle;
use crate::extract::{Json, Path, Query};
use crate::pair_writer::{
    Agent, ChatContextDocument, ChatReplyDelta, ChatReplyMetrics, ChatSelectionInput, ReadingScope,
};
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};
use crate::snapshots::TextSnapshot;
use crate::workspace::Store;

const MAX_CONTEXT_DOCUMENTS: usize = 20;
const MAX_FINDING_TEXT_BYTES: usize = 16 * 1024;
const MAX_FINDING_AGENT_BYTES: usize = 256;

/// Adapts `Arc<dyn AgentStore>` to `writer-agent`'s narrow
/// [`ConversationRepository`] port without coupling `writer-agent` to
/// `writer-storage`.
struct AgentStoreAdapter(AgentStoreHandle);

fn map_store_to_repo_err(error: StoreError) -> RepositoryError {
    match error {
        StoreError::NotFound => RepositoryError::NotFound,
        StoreError::Conflict(Conflict::StreamActive) => RepositoryError::StreamActive,
        StoreError::Conflict(Conflict::DuplicateTurn) => RepositoryError::DuplicateTurn,
        _ => RepositoryError::Internal,
    }
}

impl ConversationRepository for AgentStoreAdapter {
    fn put_snapshot(
        &self,
        content: Markdown,
    ) -> AgentFuture<'_, Result<domain::TextSnapshot, RepositoryError>> {
        Box::pin(async move {
            self.0
                .put_snapshot(content)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn get_snapshot(
        &self,
        id: &SnapshotId,
    ) -> AgentFuture<'_, Result<domain::TextSnapshot, RepositoryError>> {
        let id = id.clone();
        Box::pin(async move {
            self.0
                .get_snapshot(&id)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn get_thread(&self, id: ThreadId) -> AgentFuture<'_, Result<domain::Thread, RepositoryError>> {
        Box::pin(async move { self.0.get_thread(id).await.map_err(map_store_to_repo_err) })
    }

    fn list_turns(
        &self,
        id: ThreadId,
        page: PageQuery,
    ) -> AgentFuture<'_, Result<domain::Page<domain::Turn>, RepositoryError>> {
        Box::pin(async move {
            self.0
                .list_turns(id, page)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn begin_turn(
        &self,
        turn: domain::NewTurn,
    ) -> AgentFuture<'_, Result<domain::Turn, RepositoryError>> {
        Box::pin(async move { self.0.begin_turn(turn).await.map_err(map_store_to_repo_err) })
    }

    fn finish_turn(
        &self,
        update: domain::TurnCompletion,
    ) -> AgentFuture<'_, Result<domain::Turn, RepositoryError>> {
        Box::pin(async move {
            self.0
                .finish_turn(update)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn expire_ab_trial(
        &self,
        trial_id: String,
        reason: domain::AbTrialEndedReason,
        ended_at: String,
    ) -> AgentFuture<'_, Result<(), RepositoryError>> {
        Box::pin(async move {
            let mut settings = self.0.get_settings().await.map_err(map_store_to_repo_err)?;
            if let Some(ref mut trial) = settings.active_ab_trial
                && trial.trial_id == trial_id
                && trial.active
            {
                trial.active = false;
                trial.ended_reason = Some(reason);
                trial.ended_at = Some(ended_at);
                self.0
                    .replace_settings(settings)
                    .await
                    .map_err(map_store_to_repo_err)?;
            }
            Ok(())
        })
    }
}

// --- Transport types ---

/// The kind of source recorded in a persisted turn's `WhatItRead`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ReadSourceKind {
    Document,
    Selection,
    Finding,
    ContextDocument,
    LivingArtifact,
    History,
    Diff,
}

impl From<domain::ReadSourceKind> for ReadSourceKind {
    fn from(kind: domain::ReadSourceKind) -> Self {
        match kind {
            domain::ReadSourceKind::Document => Self::Document,
            domain::ReadSourceKind::Selection => Self::Selection,
            domain::ReadSourceKind::Finding => Self::Finding,
            domain::ReadSourceKind::ContextDocument => Self::ContextDocument,
            domain::ReadSourceKind::LivingArtifact => Self::LivingArtifact,
            domain::ReadSourceKind::History => Self::History,
            domain::ReadSourceKind::Diff => Self::Diff,
        }
    }
}

/// One source recorded in a persisted turn's `WhatItRead` disclosure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReadSource {
    pub kind: ReadSourceKind,
    #[schema(required = true)]
    pub document_id: Option<String>,
    #[schema(required = true)]
    pub title: Option<String>,
    #[schema(required = true)]
    pub scope: Option<ReadingScope>,
    /// Content-addressed SHA-256 snapshot digest for document sources, or `null`.
    #[schema(required = true)]
    pub snapshot_id: Option<String>,
    #[schema(required = true)]
    pub artifact_kind: Option<String>,
    pub word_count: u32,
    pub label: String,
}

impl From<domain::ReadSource> for ReadSource {
    fn from(src: domain::ReadSource) -> Self {
        Self {
            kind: src.kind.into(),
            document_id: src.document_id.map(|id| id.as_str().to_owned()),
            title: src.title,
            scope: src.scope.map(from_domain_scope),
            snapshot_id: src.snapshot_id.map(|id| id.as_str().to_owned()),
            artifact_kind: src.artifact_kind,
            word_count: src.word_count,
            label: src.label,
        }
    }
}

fn from_domain_scope(scope: domain::ReadingScope) -> ReadingScope {
    match scope {
        domain::ReadingScope::Whole => ReadingScope::Whole,
        domain::ReadingScope::AroundSelection => ReadingScope::AroundSelection,
        domain::ReadingScope::AroundCursor => ReadingScope::AroundCursor,
    }
}

/// What triggered a turn or background run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TriggerKind {
    WriterMessage,
    FindingHandoff,
    TypingPause,
    ChapterSettled,
    ArtifactEdited,
    SessionIdle,
}

impl From<domain::TriggerKind> for TriggerKind {
    fn from(kind: domain::TriggerKind) -> Self {
        match kind {
            domain::TriggerKind::WriterMessage => Self::WriterMessage,
            domain::TriggerKind::FindingHandoff => Self::FindingHandoff,
            domain::TriggerKind::TypingPause => Self::TypingPause,
            domain::TriggerKind::ChapterSettled => Self::ChapterSettled,
            domain::TriggerKind::ArtifactEdited => Self::ArtifactEdited,
            domain::TriggerKind::SessionIdle => Self::SessionIdle,
        }
    }
}

/// Facts displayed in the collapsed `What it read` disclosure (never timings
/// or token counts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WhatItRead {
    pub sources: Vec<ReadSource>,
    pub reason: String,
    pub trigger: TriggerKind,
    pub model: String,
    #[schema(required = true)]
    pub prompt_version: Option<String>,
    pub total_words: u32,
    pub dropped_history_turns: u32,
}

impl From<domain::WhatItRead> for WhatItRead {
    fn from(w: domain::WhatItRead) -> Self {
        Self {
            sources: w.sources.into_iter().map(Into::into).collect(),
            reason: w.reason,
            trigger: w.trigger.into(),
            model: w.model,
            prompt_version: w.prompt_version,
            total_words: w.total_words,
            dropped_history_turns: w.dropped_history_turns,
        }
    }
}

/// Terminal outcome recorded in an audit entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AuditOutcome {
    Completed,
    Stopped,
    Preempted,
    Paused,
    Failed,
}

impl From<domain::AuditOutcome> for AuditOutcome {
    fn from(v: domain::AuditOutcome) -> Self {
        match v {
            domain::AuditOutcome::Completed => Self::Completed,
            domain::AuditOutcome::Stopped => Self::Stopped,
            domain::AuditOutcome::Preempted => Self::Preempted,
            domain::AuditOutcome::Paused => Self::Paused,
            domain::AuditOutcome::Failed => Self::Failed,
        }
    }
}

fn from_domain_error_code(code: domain::AuditErrorCode) -> ProblemCode {
    match code {
        domain::AuditErrorCode::MalformedRequest => ProblemCode::MalformedRequest,
        domain::AuditErrorCode::NotFound => ProblemCode::NotFound,
        domain::AuditErrorCode::MethodNotAllowed => ProblemCode::MethodNotAllowed,
        domain::AuditErrorCode::Conflict => ProblemCode::Conflict,
        domain::AuditErrorCode::PayloadTooLarge => ProblemCode::PayloadTooLarge,
        domain::AuditErrorCode::UnsupportedMediaType => ProblemCode::UnsupportedMediaType,
        domain::AuditErrorCode::ValidationFailed => ProblemCode::ValidationFailed,
        domain::AuditErrorCode::InternalError => ProblemCode::InternalError,
        domain::AuditErrorCode::UpstreamFailed => ProblemCode::UpstreamFailed,
        domain::AuditErrorCode::Unavailable => ProblemCode::Unavailable,
        domain::AuditErrorCode::UpstreamTimeout => ProblemCode::UpstreamTimeout,
    }
}

/// Full execution audit record kept separate from `WhatItRead`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditRecord {
    pub what_it_read: WhatItRead,
    #[schema(required = true)]
    pub prompt_digest: Option<String>,
    pub outcome: AuditOutcome,
    #[schema(required = true)]
    pub error_code: Option<ProblemCode>,
    pub started_at: String,
    #[schema(required = true)]
    pub completed_at: Option<String>,
    #[schema(required = true)]
    pub metrics: Option<ChatReplyMetrics>,
}

impl From<domain::AuditRecord> for AuditRecord {
    fn from(a: domain::AuditRecord) -> Self {
        Self {
            what_it_read: a.what_it_read.into(),
            prompt_digest: a.prompt_digest,
            outcome: a.outcome.into(),
            error_code: a.error_code.map(from_domain_error_code),
            started_at: a.started_at,
            completed_at: a.completed_at,
            metrics: a.metrics.map(|m| ChatReplyMetrics {
                first_token_ms: m.first_token_ms,
                total_ms: m.total_ms,
                load_ms: m.load_ms,
                prompt_eval_ms: m.prompt_eval_ms,
                eval_ms: m.eval_ms,
                prompt_tokens: m.prompt_tokens,
                output_tokens: m.output_tokens,
            }),
        }
    }
}

/// One passage reference carried on a pinned finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PinnedPassage {
    pub document_id: String,
    pub content_hash: String,
    pub block_kind: String,
    pub quote: String,
    #[schema(required = true)]
    pub snapshot_id: Option<String>,
}

impl From<domain::PinnedPassage> for PinnedPassage {
    fn from(p: domain::PinnedPassage) -> Self {
        Self {
            document_id: p.document_id.as_str().to_owned(),
            content_hash: p.content_hash,
            block_kind: p.block_kind,
            quote: p.quote,
            snapshot_id: p.snapshot_id.map(|id| id.as_str().to_owned()),
        }
    }
}

/// Request input for a passage carried on a pinned finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PinnedPassageInput {
    pub document_id: String,
    pub content_hash: String,
    #[serde(default)]
    #[schema(nullable = false)]
    pub block_kind: Option<String>,
    pub quote: String,
    #[serde(default)]
    #[schema(nullable = false)]
    pub snapshot_id: Option<String>,
}

/// Self-contained finding copy pinned to a chat thread on handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PinnedFinding {
    pub finding_id: String,
    pub agent: String,
    pub quote: String,
    pub note: String,
    pub passages: Vec<PinnedPassage>,
}

impl From<domain::PinnedFinding> for PinnedFinding {
    fn from(f: domain::PinnedFinding) -> Self {
        Self {
            finding_id: f.finding_id.as_str().to_owned(),
            agent: f.agent,
            quote: f.quote,
            note: f.note,
            passages: f.passages.into_iter().map(Into::into).collect(),
        }
    }
}

/// Request input for pinning a finding when creating a chat thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PinnedFindingInput {
    pub finding_id: String,
    pub agent: String,
    pub quote: String,
    pub note: String,
    #[serde(default)]
    pub passages: Vec<PinnedPassageInput>,
}

/// A persisted conversation thread's metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub document_id: String,
    pub document_title: String,
    pub document_deleted: bool,
    #[schema(required = true)]
    pub finding_id: Option<String>,
    #[schema(required = true)]
    pub pinned_finding: Option<PinnedFinding>,
    pub title: String,
    pub unread: bool,
    pub streaming: bool,
    #[schema(required = true)]
    pub last_turn_document_snapshot_id: Option<String>,
    #[schema(required = true)]
    pub last_turn_draft_snapshot_id: Option<String>,
    pub turn_count: u32,
    pub created_at: String,
    pub last_activity_at: String,
}

impl From<domain::Thread> for Thread {
    fn from(t: domain::Thread) -> Self {
        Self {
            id: t.id.as_str().to_owned(),
            document_id: t.document_id.as_str().to_owned(),
            document_title: t.document_title.into_string(),
            document_deleted: t.document_deleted,
            finding_id: t.finding_id.map(|id| id.as_str().to_owned()),
            pinned_finding: t.pinned_finding.map(Into::into),
            title: t.title.into_string(),
            unread: t.unread,
            streaming: t.streaming,
            last_turn_document_snapshot_id: t
                .last_turn_document_snapshot_id
                .map(|id| id.as_str().to_owned()),
            last_turn_draft_snapshot_id: t
                .last_turn_draft_snapshot_id
                .map(|id| id.as_str().to_owned()),
            turn_count: t.turn_count,
            created_at: t.created_at,
            last_activity_at: t.last_activity_at,
        }
    }
}

/// Cursor-paginated list of conversation threads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadList {
    pub items: Vec<Thread>,
    /// Opaque keyset cursor for the next page, or `null` on the final page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Who started a conversation turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TurnInitiator {
    #[default]
    Writer,
    FindingHandoff,
}

impl From<TurnInitiator> for domain::TurnInitiator {
    fn from(v: TurnInitiator) -> Self {
        match v {
            TurnInitiator::Writer => Self::Writer,
            TurnInitiator::FindingHandoff => Self::FindingHandoff,
        }
    }
}

impl From<domain::TurnInitiator> for TurnInitiator {
    fn from(v: domain::TurnInitiator) -> Self {
        match v {
            domain::TurnInitiator::Writer => Self::Writer,
            domain::TurnInitiator::FindingHandoff => Self::FindingHandoff,
        }
    }
}

/// Lifecycle state of a persisted turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum TurnStatus {
    Streaming,
    Completed,
    Stopped,
    Failed,
}

impl From<domain::TurnStatus> for TurnStatus {
    fn from(v: domain::TurnStatus) -> Self {
        match v {
            domain::TurnStatus::Streaming => Self::Streaming,
            domain::TurnStatus::Completed => Self::Completed,
            domain::TurnStatus::Stopped => Self::Stopped,
            domain::TurnStatus::Failed => Self::Failed,
        }
    }
}

/// Exact selected passage focused on for a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnSelection {
    pub text: String,
}

/// Document attached to a turn via `+ Context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnAddedDocument {
    pub document_id: String,
    pub title: String,
    pub snapshot_id: String,
    pub word_count: u32,
}

/// One persisted turn inside a chat thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub id: String,
    pub thread_id: String,
    pub sequence: u32,
    pub initiator: TurnInitiator,
    pub user_message: String,
    pub assistant_reply: String,
    pub status: TurnStatus,
    #[schema(required = true)]
    pub error_code: Option<ProblemCode>,
    pub draft_snapshot_id: String,
    pub continued_against_current_draft: bool,
    #[schema(required = true)]
    pub selection: Option<TurnSelection>,
    pub added_documents: Vec<TurnAddedDocument>,
    pub what_it_read: WhatItRead,
    pub created_at: String,
    #[schema(required = true)]
    pub completed_at: Option<String>,
}

impl From<domain::Turn> for Turn {
    fn from(t: domain::Turn) -> Self {
        Self {
            id: t.id.as_str().to_owned(),
            thread_id: t.thread_id.as_str().to_owned(),
            sequence: t.sequence,
            initiator: t.initiator.into(),
            user_message: t.user_message,
            assistant_reply: t.assistant_reply,
            status: t.status.into(),
            error_code: t.error_code.map(from_domain_error_code),
            draft_snapshot_id: t.draft_snapshot_id.as_str().to_owned(),
            continued_against_current_draft: t.continued_against_current_draft,
            selection: t.selection.map(|s| TurnSelection { text: s.text }),
            added_documents: t
                .added_documents
                .into_iter()
                .map(|d| TurnAddedDocument {
                    document_id: d.document_id.as_str().to_owned(),
                    title: d.title.into_string(),
                    snapshot_id: d.snapshot_id.as_str().to_owned(),
                    word_count: d.word_count,
                })
                .collect(),
            what_it_read: t.what_it_read.into(),
            created_at: t.created_at,
            completed_at: t.completed_at,
        }
    }
}

/// Cursor-paginated list of turns in `sequence ASC` order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnList {
    pub items: Vec<Turn>,
    /// Opaque keyset cursor for the next page, or `null` on the final page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// One turn's full audit entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnAudit {
    pub turn_id: String,
    pub sequence: u32,
    pub audit: AuditRecord,
}

impl From<domain::TurnAudit> for TurnAudit {
    fn from(entry: domain::TurnAudit) -> Self {
        Self {
            turn_id: entry.turn_id.as_str().to_owned(),
            sequence: entry.sequence,
            audit: entry.audit.into(),
        }
    }
}

/// Full execution audit entries for every turn in a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAudit {
    pub thread_id: String,
    pub items: Vec<TurnAudit>,
}

/// Export format for `GET /api/v1/threads/{threadId}/export`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ThreadExportFormat {
    #[default]
    Markdown,
    Json,
}

/// JSON envelope carrying an on-demand thread export (ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadExport {
    pub format: ThreadExportFormat,
    pub suggested_filename: String,
    pub media_type: String,
    pub content: String,
}

/// Payload of a `started` SSE event on `POST /api/v1/threads/{threadId}/turns`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnStartedEvent {
    pub turn_id: String,
    pub sequence: u32,
    pub continued_against_current_draft: bool,
    pub sources: Vec<ReadSource>,
}

/// Payload of a `done` SSE event on `POST /api/v1/threads/{threadId}/turns`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnDoneEvent {
    pub turn: Turn,
    pub unread: bool,
}

// --- Request bodies & query structs ---

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ListThreadsQuery {
    #[serde(default)]
    pub document_id: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ListTurnsQuery {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExportThreadQuery {
    #[serde(default)]
    pub format: Option<ThreadExportFormat>,
    #[serde(default)]
    pub include_snapshots: Option<bool>,
}

/// Request body for `POST /api/v1/threads`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateThreadRequest {
    /// Client-generated lowercase hyphenated UUID.
    pub thread_id: String,
    /// Stable UUID of the open document when this thread started.
    pub document_id: String,
    /// Latest known title of `documentId`.
    pub document_title: String,
    /// Optional 1 to 200 character thread title; derived automatically if omitted.
    #[serde(default)]
    #[schema(nullable = false)]
    pub title: Option<String>,
    /// Optional finding UUID for idempotent `Answer in Chat` / `Discuss in Chat` handoffs.
    #[serde(default)]
    #[schema(nullable = false)]
    pub finding_id: Option<String>,
    /// Optional self-contained finding copy pinned to this thread.
    #[serde(default)]
    #[schema(nullable = false)]
    pub pinned_finding: Option<PinnedFindingInput>,
}

/// Open document state submitted with a persisted turn (unsaved edits included).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnDocumentInput {
    pub title: String,
    pub content: String,
    #[serde(default)]
    #[schema(nullable = false)]
    pub scope: Option<ReadingScope>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub cursor_offset: Option<u32>,
}

/// Request body for `POST /api/v1/threads/{threadId}/turns`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateThreadTurnRequest {
    /// Client-generated lowercase hyphenated UUID for this turn.
    pub turn_id: String,
    /// The writer's prompt text (up to 64 KiB UTF-8).
    pub message: String,
    /// Who started the turn (`writer` by default, or `findingHandoff`).
    #[serde(default)]
    #[schema(nullable = false)]
    pub initiator: Option<TurnInitiator>,
    /// Open document as it stands right now, unsaved edits included.
    pub document: TurnDocumentInput,
    /// Optional active editor selection.
    #[serde(default)]
    #[schema(nullable = false)]
    pub selection: Option<ChatSelectionInput>,
    /// Optional additional documents attached via `+ Context`.
    #[serde(default)]
    pub context_documents: Vec<ChatContextDocument>,
}

/// Request body for `PUT /api/v1/threads/{threadId}/read`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceThreadReadRequest {
    /// Set `true` to mark the thread read (`unread = false`), or `false` to mark unread.
    pub read: bool,
}

fn path_thread_id(value: &str) -> Result<ThreadId, Problem> {
    ThreadId::parse(value).map_err(|_| Problem::from(StoreError::NotFound))
}

fn malformed_query(detail: &'static str) -> Problem {
    Problem::new(ProblemCode::MalformedRequest, detail)
}

// --- Handlers ---

/// List conversation threads ordered by most recent activity with opaque keyset
/// cursor pagination.
#[utoipa::path(
    get,
    path = "/threads",
    operation_id = "listThreads",
    tag = "threads",
    params(
        ("documentId" = Option<String>, Query, nullable = false, description = "Optional document UUID filter for `This document`."),
        ("cursor" = Option<String>, Query, nullable = false, description = "Opaque cursor from a previous `nextCursor`."),
        ("limit" = Option<u32>, Query, nullable = false, description = "Page size from 1 to 100 (default 50).")
    ),
    responses(
        (status = 200, description = "One page of conversation threads.", body = ThreadList),
        (
            status = 400,
            description = "A query parameter is invalid or the cursor does not match.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn list_threads(
    State(agent_store): State<AgentStoreHandle>,
    Query(query): Query<ListThreadsQuery>,
) -> Result<Json<ThreadList>, Problem> {
    let document_id = match query.document_id.as_deref() {
        Some(raw) => Some(
            ItemId::parse(raw)
                .map_err(|_| malformed_query("The documentId parameter is invalid."))?,
        ),
        None => None,
    };
    let page = agent_store
        .list_threads(ThreadListQuery {
            document_id,
            cursor: query.cursor,
            limit: query.limit,
        })
        .await?;
    Ok(Json(ThreadList {
        items: page.items.into_iter().map(Into::into).collect(),
        next_cursor: page.next_cursor,
    }))
}

/// Create a conversation thread idempotently by `threadId` or `findingId`.
#[utoipa::path(
    post,
    path = "/threads",
    operation_id = "createThread",
    tag = "threads",
    request_body = CreateThreadRequest,
    responses(
        (
            status = 201,
            description = "Created the conversation thread.",
            body = Thread,
            headers(("Location" = String, description = "The path of the new thread."))
        ),
        (
            status = 200,
            description = "A thread with this `threadId` or `findingId` already exists.",
            body = Thread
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
pub(crate) async fn create_thread(
    State(agent_store): State<AgentStoreHandle>,
    Json(body): Json<CreateThreadRequest>,
) -> Result<Response, Problem> {
    let mut errors = Vec::new();
    let thread_id = ThreadId::parse(&body.thread_id).map_err(|_| {
        errors.push(ProblemFieldError {
            pointer: "/threadId".to_owned(),
            detail: "Must be a lowercase hyphenated UUID.".to_owned(),
        });
    });
    let document_id = ItemId::parse(&body.document_id).map_err(|_| {
        errors.push(ProblemFieldError {
            pointer: "/documentId".to_owned(),
            detail: "Must be a lowercase hyphenated UUID.".to_owned(),
        });
    });
    let document_title = Title::parse(body.document_title).map_err(|v| {
        errors.push(ProblemFieldError {
            pointer: "/documentTitle".to_owned(),
            detail: v.detail().to_owned(),
        });
    });

    let finding_id = match body.finding_id.as_deref() {
        Some(raw) => match FindingId::parse(raw) {
            Ok(id) => Some(id),
            Err(_) => {
                errors.push(ProblemFieldError {
                    pointer: "/findingId".to_owned(),
                    detail: "Must be a lowercase hyphenated UUID.".to_owned(),
                });
                None
            }
        },
        None => None,
    };

    let pinned_finding = match body.pinned_finding {
        Some(pf) => parse_pinned_finding(pf, &mut errors),
        None => None,
    };

    let derived_fallback = pinned_finding
        .as_ref()
        .map(|pf| pf.note.as_str())
        .or_else(|| document_title.as_ref().ok().map(Title::as_str))
        .unwrap_or("New chat");
    let title = match body.title {
        Some(raw) => Title::parse(raw).map_err(|v| {
            errors.push(ProblemFieldError {
                pointer: "/title".to_owned(),
                detail: v.detail().to_owned(),
            });
        }),
        None => Ok(derive_thread_title(derived_fallback)),
    };

    if !errors.is_empty() {
        return Err(Problem::validation_failed(errors));
    }

    let id = thread_id.expect("checked errors empty");
    let document_id = document_id.expect("checked errors empty");
    let document_title = document_title.expect("checked errors empty");
    let title = title.expect("checked errors empty");

    let created = agent_store
        .create_thread(NewThread {
            id,
            document_id,
            document_title,
            finding_id,
            pinned_finding,
            title,
        })
        .await?;
    let is_new = created.is_new();
    let thread: Thread = created.into_thread().into();
    if is_new {
        let location = format!("/api/v1/threads/{}", thread.id);
        Ok((
            StatusCode::CREATED,
            [(header::LOCATION, location)],
            Json(thread),
        )
            .into_response())
    } else {
        Ok((StatusCode::OK, Json(thread)).into_response())
    }
}

fn parse_pinned_finding(
    input: PinnedFindingInput,
    errors: &mut Vec<ProblemFieldError>,
) -> Option<domain::PinnedFinding> {
    let fid = FindingId::parse(&input.finding_id).ok();
    if fid.is_none() {
        errors.push(ProblemFieldError {
            pointer: "/pinnedFinding/findingId".to_owned(),
            detail: "Must be a lowercase hyphenated UUID.".to_owned(),
        });
    }
    if input.agent.trim().is_empty() || input.agent.len() > MAX_FINDING_AGENT_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/pinnedFinding/agent".to_owned(),
            detail: "Must be between 1 and 256 bytes.".to_owned(),
        });
    }
    if input.quote.trim().is_empty()
        || input.quote.len() > MAX_FINDING_TEXT_BYTES
        || input.quote.contains('\0')
    {
        errors.push(ProblemFieldError {
            pointer: "/pinnedFinding/quote".to_owned(),
            detail: "Must be non-empty, within 16 KiB, and contain no NUL characters.".to_owned(),
        });
    }
    if input.note.trim().is_empty()
        || input.note.len() > MAX_FINDING_TEXT_BYTES
        || input.note.contains('\0')
    {
        errors.push(ProblemFieldError {
            pointer: "/pinnedFinding/note".to_owned(),
            detail: "Must be non-empty, within 16 KiB, and contain no NUL characters.".to_owned(),
        });
    }

    let mut passages = Vec::with_capacity(input.passages.len());
    for (idx, p) in input.passages.into_iter().enumerate() {
        let doc_id = ItemId::parse(&p.document_id).ok();
        if doc_id.is_none() {
            errors.push(ProblemFieldError {
                pointer: format!("/pinnedFinding/passages/{idx}/documentId"),
                detail: "Must be a lowercase hyphenated UUID.".to_owned(),
            });
        }
        let snap_id = match p.snapshot_id.as_deref() {
            Some(raw) => match SnapshotId::parse(raw) {
                Ok(id) => Some(id),
                Err(_) => {
                    errors.push(ProblemFieldError {
                        pointer: format!("/pinnedFinding/passages/{idx}/snapshotId"),
                        detail: "Must be a 64-character lowercase SHA-256 hex digest.".to_owned(),
                    });
                    None
                }
            },
            None => None,
        };
        if p.quote.trim().is_empty()
            || p.quote.len() > MAX_FINDING_TEXT_BYTES
            || p.quote.contains('\0')
        {
            errors.push(ProblemFieldError {
                pointer: format!("/pinnedFinding/passages/{idx}/quote"),
                detail: "Must be non-empty, within 16 KiB, and contain no NUL characters."
                    .to_owned(),
            });
        }
        if let Some(document_id) = doc_id {
            passages.push(domain::PinnedPassage {
                document_id,
                content_hash: p.content_hash,
                block_kind: p.block_kind.unwrap_or_else(|| "paragraph".to_owned()),
                quote: p.quote,
                snapshot_id: snap_id,
            });
        }
    }

    fid.map(|finding_id| domain::PinnedFinding {
        finding_id,
        agent: input.agent,
        quote: input.quote,
        note: input.note,
        passages,
    })
}

/// Read one conversation thread's metadata and pinned finding.
#[utoipa::path(
    get,
    path = "/threads/{threadId}",
    operation_id = "getThread",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    responses(
        (status = 200, description = "The conversation thread.", body = Thread),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_thread(
    State(agent_store): State<AgentStoreHandle>,
    Path(thread_id): Path<String>,
) -> Result<Json<Thread>, Problem> {
    let thread = agent_store.get_thread(path_thread_id(&thread_id)?).await?;
    Ok(Json(thread.into()))
}

/// List turns in a conversation thread in `sequence ASC` order with opaque
/// keyset cursor pagination.
#[utoipa::path(
    get,
    path = "/threads/{threadId}/turns",
    operation_id = "listThreadTurns",
    tag = "threads",
    params(
        ("threadId" = String, Path, description = "The thread's identifier."),
        ("cursor" = Option<String>, Query, nullable = false, description = "Opaque cursor from a previous `nextCursor`."),
        ("limit" = Option<u32>, Query, nullable = false, description = "Page size from 1 to 100 (default 50).")
    ),
    responses(
        (status = 200, description = "One page of turns.", body = TurnList),
        (
            status = 400,
            description = "A query parameter is invalid or the cursor does not match.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn list_thread_turns(
    State(agent_store): State<AgentStoreHandle>,
    Path(thread_id): Path<String>,
    Query(query): Query<ListTurnsQuery>,
) -> Result<Json<TurnList>, Problem> {
    let page = agent_store
        .list_turns(
            path_thread_id(&thread_id)?,
            PageQuery {
                cursor: query.cursor,
                limit: query.limit,
            },
        )
        .await?;
    Ok(Json(TurnList {
        items: page.items.into_iter().map(Into::into).collect(),
        next_cursor: page.next_cursor,
    }))
}

/// Which blind side-by-side slot a candidate occupies during a sampled Chat A/B turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbSlot {
    A,
    B,
}

impl From<writer_agent::AbSlot> for AbSlot {
    fn from(slot: writer_agent::AbSlot) -> Self {
        match slot {
            writer_agent::AbSlot::A => Self::A,
            writer_agent::AbSlot::B => Self::B,
        }
    }
}

/// The writer's blind preference on a sampled Chat A/B turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbChoice {
    A,
    B,
    Tie,
}

impl From<AbChoice> for writer_agent::AbChoice {
    fn from(choice: AbChoice) -> Self {
        match choice {
            AbChoice::A => Self::A,
            AbChoice::B => Self::B,
            AbChoice::Tie => Self::Tie,
        }
    }
}

/// Resolved preference outcome against baseline vs challenger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbOutcome {
    Baseline,
    Challenger,
    Tie,
}

impl From<domain::AbOutcome> for AbOutcome {
    fn from(outcome: domain::AbOutcome) -> Self {
        match outcome {
            domain::AbOutcome::Baseline => Self::Baseline,
            domain::AbOutcome::Challenger => Self::Challenger,
            domain::AbOutcome::Tie => Self::Tie,
        }
    }
}

/// Payload of an `abDelta` SSE event streaming one blind candidate reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbTurnDeltaEvent {
    pub slot: AbSlot,
    pub text: String,
}

/// Blind candidate pair emitted by `abReady` and returned by
/// `GET /api/v1/threads/{threadId}/pending-comparison`. Contains no model
/// names, prompt names, or prompt digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingAbComparison {
    pub comparison_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub reply_a: String,
    pub reply_b: String,
}

impl From<writer_agent::PendingAbComparison> for PendingAbComparison {
    fn from(c: writer_agent::PendingAbComparison) -> Self {
        Self {
            comparison_id: c.comparison_id,
            thread_id: c.thread_id.as_str().to_owned(),
            turn_id: c.turn_id.as_str().to_owned(),
            reply_a: c.reply_a,
            reply_b: c.reply_b,
        }
    }
}

/// Response returned by `GET /api/v1/threads/{threadId}/pending-comparison`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingAbComparisonResponse {
    #[schema(required = true)]
    pub comparison: Option<PendingAbComparison>,
}

/// Request body for `PUT /api/v1/threads/{threadId}/turns/{turnId}/choice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceThreadTurnChoiceRequest {
    pub choice: AbChoice,
}

/// Response returned by `PUT /api/v1/threads/{threadId}/turns/{turnId}/choice`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTurnChoiceResponse {
    pub turn: Turn,
    pub outcome: AbOutcome,
    pub trial_completed: bool,
    pub trial_active: bool,
}

struct SseThreadTurnStream {
    inner: ThreadTurnStream,
}

impl Stream for SseThreadTurnStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(event)) => {
                let sse_event = match event {
                    ThreadTurnEvent::Started(started) => Event::default()
                        .event("started")
                        .json_data(TurnStartedEvent {
                            turn_id: started.turn_id.as_str().to_owned(),
                            sequence: started.sequence,
                            continued_against_current_draft: started
                                .continued_against_current_draft,
                            sources: started.sources.into_iter().map(Into::into).collect(),
                        })
                        .unwrap_or_else(|_| Event::default().event("started").data("{}")),
                    ThreadTurnEvent::Delta(text) => Event::default()
                        .event("delta")
                        .json_data(ChatReplyDelta { text })
                        .unwrap_or_else(|_| {
                            Event::default().event("delta").data("{\"text\":\"\"}")
                        }),
                    ThreadTurnEvent::AbDelta { slot, text } => Event::default()
                        .event("abDelta")
                        .json_data(AbTurnDeltaEvent {
                            slot: slot.into(),
                            text,
                        })
                        .unwrap_or_else(|_| Event::default().event("abDelta").data("{}")),
                    ThreadTurnEvent::AbReady(comparison) => Event::default()
                        .event("abReady")
                        .json_data(PendingAbComparison::from(comparison))
                        .unwrap_or_else(|_| Event::default().event("abReady").data("{}")),
                    ThreadTurnEvent::Done { turn, unread } => Event::default()
                        .event("done")
                        .json_data(TurnDoneEvent {
                            turn: (*turn).into(),
                            unread,
                        })
                        .unwrap_or_else(|_| Event::default().event("done").data("{}")),
                    ThreadTurnEvent::Error(err) => Event::default()
                        .event("error")
                        .json_data(Problem::from(err))
                        .unwrap_or_else(|_| {
                            Event::default()
                                .event("error")
                                .json_data(Problem::internal_error())
                                .expect("Problem serializes to JSON")
                        }),
                };
                Poll::Ready(Some(Ok(sse_event)))
            }
        }
    }
}

const SCRIPTED_FIRST_TOKEN_MS_HEADER: &str = "x-writer-scripted-first-token-ms";
const SCRIPTED_TOKENS_PER_SEC_HEADER: &str = "x-writer-scripted-tokens-per-sec";
const MAX_SCRIPTED_FIRST_TOKEN_OVERRIDE_MS: u64 = 10_000;

fn parse_scripted_stream_override(
    headers: &HeaderMap,
    is_scripted: bool,
) -> Option<ScriptedStreamOverride> {
    if !is_scripted {
        return None;
    }
    let first_token_delay = headers
        .get(SCRIPTED_FIRST_TOKEN_MS_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms.min(MAX_SCRIPTED_FIRST_TOKEN_OVERRIDE_MS)));
    let tokens_per_second = headers
        .get(SCRIPTED_TOKENS_PER_SEC_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok());
    if first_token_delay.is_none() && tokens_per_second.is_none() {
        return None;
    }
    Some(ScriptedStreamOverride {
        first_token_delay,
        tokens_per_second,
    })
}

/// Start and stream a persisted conversation turn in a thread.
///
/// Streams `text/event-stream` with `started` (`TurnStartedEvent`), zero or
/// more `delta` (`ChatReplyDelta`), and a terminal `done` (`TurnDoneEvent`) or
/// `error` (`Problem`) event. Closing the SSE connection does not stop
/// generation; only `DELETE /api/v1/threads/{threadId}/stream` or deleting the
/// thread ends it early.
#[utoipa::path(
    post,
    path = "/threads/{threadId}/turns",
    operation_id = "createThreadTurn",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    request_body = CreateThreadTurnRequest,
    responses(
        (
            status = 200,
            description = "Server-sent event stream (`text/event-stream`). Events: `started` (`TurnStartedEvent`), `delta` (`ChatReplyDelta`), ending with `done` (`TurnDoneEvent`) or `error` (`Problem`).",
            content_type = "text/event-stream",
            body = String
        ),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 409,
            description = "Another conversation turn is already streaming or the turnId already exists.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 502,
            description = "The model provider failed before the stream started.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 503,
            description = "The pair writer is not configured or its model is not installed.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 504,
            description = "The model provider timed out before the stream started.",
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
pub(crate) async fn create_thread_turn(
    State(store): State<Store>,
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<Agent>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CreateThreadTurnRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Problem> {
    let thread_id = path_thread_id(&thread_id)?;

    let mut errors = Vec::new();
    let turn_id = TurnId::parse(&body.turn_id).map_err(|_| {
        errors.push(ProblemFieldError {
            pointer: "/turnId".to_owned(),
            detail: "Must be a lowercase hyphenated UUID.".to_owned(),
        });
    });

    if body.message.trim().is_empty() {
        errors.push(ProblemFieldError {
            pointer: "/message".to_owned(),
            detail: "Must not be empty.".to_owned(),
        });
    } else if body.message.len() > MAX_MESSAGE_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/message".to_owned(),
            detail: "Exceeds the 64 KiB maximum message size.".to_owned(),
        });
    } else if body.message.contains('\0') {
        errors.push(ProblemFieldError {
            pointer: "/message".to_owned(),
            detail: "Must not contain NUL characters.".to_owned(),
        });
    }

    let document_title = Title::parse(body.document.title).map_err(|v| {
        errors.push(ProblemFieldError {
            pointer: "/document/title".to_owned(),
            detail: v.detail().to_owned(),
        });
    });
    let document_content = Markdown::parse(body.document.content).map_err(|v| {
        errors.push(ProblemFieldError {
            pointer: "/document/content".to_owned(),
            detail: v.detail().to_owned(),
        });
    });

    if let Some(ref sel) = body.selection
        && (sel.text.len() > MAX_CONTENT_BYTES || sel.text.contains('\0'))
    {
        errors.push(ProblemFieldError {
            pointer: "/selection/text".to_owned(),
            detail: "Exceeds the size limit or contains NUL characters.".to_owned(),
        });
    }

    if body.context_documents.len() > MAX_CONTEXT_DOCUMENTS {
        errors.push(ProblemFieldError {
            pointer: "/contextDocuments".to_owned(),
            detail: "Exceeds the maximum number of context documents.".to_owned(),
        });
    }
    let mut context_documents = Vec::with_capacity(body.context_documents.len());
    for (idx, doc) in body.context_documents.into_iter().enumerate() {
        let doc_id = ItemId::parse(&doc.document_id).ok();
        if doc_id.is_none() {
            errors.push(ProblemFieldError {
                pointer: format!("/contextDocuments/{idx}/documentId"),
                detail: "Must be a lowercase hyphenated UUID.".to_owned(),
            });
        }
        let doc_title = Title::parse(doc.title).ok();
        if doc_title.is_none() {
            errors.push(ProblemFieldError {
                pointer: format!("/contextDocuments/{idx}/title"),
                detail: "Must be 1 to 200 characters with no surrounding whitespace or control characters."
                    .to_owned(),
            });
        }
        let doc_content = Markdown::parse(doc.content).ok();
        if doc_content.is_none() {
            errors.push(ProblemFieldError {
                pointer: format!("/contextDocuments/{idx}/content"),
                detail: "Must be at most 1048576 bytes of UTF-8 with no U+0000 characters."
                    .to_owned(),
            });
        }
        if let (Some(document_id), Some(title), Some(content)) = (doc_id, doc_title, doc_content) {
            context_documents.push(StartTurnContextDocument {
                document_id,
                title,
                content,
            });
        }
    }

    if !errors.is_empty() {
        return Err(Problem::validation_failed(errors));
    }

    // Include the active book's merged Story notes and Timeline in what the turn reads (ADR 0012).
    let artifacts = match agent_store.get_thread(thread_id.clone()).await {
        Ok(thread) => {
            crate::artifacts::load_chat_living_artifacts(&store, &agent_store, &thread.document_id)
                .await
        }
        Err(_) => Vec::new(),
    };

    let scripted_override = parse_scripted_stream_override(&headers, agent.is_scripted());

    let request = StartThreadTurnRequest {
        thread_id,
        turn_id: turn_id.expect("checked errors empty"),
        initiator: body.initiator.unwrap_or_default().into(),
        message: body.message,
        document_title: document_title.expect("checked errors empty"),
        document_content: document_content.expect("checked errors empty"),
        document_scope: body.document.scope.map(Into::into),
        cursor_offset: body.document.cursor_offset.map(|n| n as usize),
        selection: body.selection.map(|s| s.text),
        artifacts,
        context_documents,
        scripted_override,
    };

    let repo: Arc<dyn ConversationRepository> = Arc::new(AgentStoreAdapter(agent_store));
    let stream = agent
        .start_thread_turn(repo, request)
        .await
        .map_err(|err| match err {
            CoordinatorError::NotFound => Problem::from(StoreError::NotFound),
            CoordinatorError::StreamActive => {
                Problem::new(ProblemCode::Conflict, Conflict::StreamActive.detail())
            }
            CoordinatorError::DuplicateTurn => {
                Problem::new(ProblemCode::Conflict, Conflict::DuplicateTurn.detail())
            }
            CoordinatorError::Reply(reply_err) => Problem::from(reply_err),
            CoordinatorError::Internal => Problem::internal_error(),
        })?;

    Ok(Sse::new(SseThreadTurnStream { inner: stream }).keep_alive(KeepAlive::default()))
}

/// Stop an actively streaming turn in a thread, persisting any partial reply
/// with `status: "stopped"` and releasing the GPU permit.
#[utoipa::path(
    delete,
    path = "/threads/{threadId}/stream",
    operation_id = "deleteThreadStream",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    responses(
        (status = 204, description = "Stopped any active turn in this thread (idempotent)."),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn delete_thread_stream(
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<Agent>,
    Path(thread_id): Path<String>,
) -> Result<StatusCode, Problem> {
    let id = path_thread_id(&thread_id)?;
    // Verify the thread exists first.
    let _ = agent_store.get_thread(id.clone()).await?;
    agent.stop_thread_stream(&id).await;
    if let Some(pending) = agent.cancel_pending_comparison(&id) {
        let _ = agent_store
            .finish_turn(domain::TurnCompletion {
                thread_id: pending.thread_id,
                turn_id: pending.turn_id,
                assistant_reply: String::new(),
                status: domain::TurnStatus::Stopped,
                error_code: None,
                what_it_read: pending.pending_what_it_read,
                prompt_digest: None,
                metrics: None,
                document_snapshot_id: pending.document_snapshot_id,
                draft_snapshot_id: pending.draft_snapshot_id,
            })
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Return any pending blind A/B candidate pair awaiting the writer's choice on
/// `threadId`, omitting model names, prompt names, and prompt digests.
#[utoipa::path(
    get,
    path = "/threads/{threadId}/pending-comparison",
    operation_id = "getThreadPendingComparison",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    responses(
        (
            status = 200,
            description = "Pending blind A/B comparison for this thread, or null when none awaits choice.",
            body = PendingAbComparisonResponse
        ),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_thread_pending_comparison(
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<Agent>,
    Path(thread_id): Path<String>,
) -> Result<Json<PendingAbComparisonResponse>, Problem> {
    let id = path_thread_id(&thread_id)?;
    let _ = agent_store.get_thread(id.clone()).await?;
    Ok(Json(PendingAbComparisonResponse {
        comparison: agent.pending_comparison(&id).map(Into::into),
    }))
}

/// Record the writer's blind A/B preference (`a`, `b`, or `tie`) for a sampled
/// turn, commit only the chosen reply (or baseline on a tie) into thread
/// history, and update zero-prose A/B statistics.
#[utoipa::path(
    put,
    path = "/threads/{threadId}/turns/{turnId}/choice",
    operation_id = "replaceThreadTurnChoice",
    tag = "threads",
    params(
        ("threadId" = String, Path, description = "The thread's identifier."),
        ("turnId" = String, Path, description = "The sampled turn's identifier.")
    ),
    request_body = ReplaceThreadTurnChoiceRequest,
    responses(
        (
            status = 200,
            description = "Committed the winning reply to thread history and recorded zero-prose A/B statistics.",
            body = ThreadTurnChoiceResponse
        ),
        (
            status = 404,
            description = "No pending A/B comparison matches the thread and turn identifiers.",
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
pub(crate) async fn replace_thread_turn_choice(
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<Agent>,
    Path((thread_id, turn_id)): Path<(String, String)>,
    Json(body): Json<ReplaceThreadTurnChoiceRequest>,
) -> Result<Json<ThreadTurnChoiceResponse>, Problem> {
    let thread_id = path_thread_id(&thread_id)?;
    let turn_id = TurnId::parse(&turn_id).map_err(|_| Problem::from(StoreError::NotFound))?;
    let thread = agent_store.get_thread(thread_id.clone()).await?;

    let Some(record) = agent.take_pending_comparison(&thread_id, &turn_id) else {
        return Err(Problem::from(StoreError::NotFound));
    };

    let choice: writer_agent::AbChoice = body.choice.into();
    let outcome = record.resolve_outcome(choice);
    let winning_slot = record.winning_slot(choice);

    let (winning_reply, winning_what_it_read, winning_prompt_digest, winning_metrics) =
        match winning_slot {
            writer_agent::AbSlot::A => (
                record.reply_a.clone(),
                record.what_it_read_a.clone(),
                record.prompt_digest_a.clone(),
                record.metrics_a.clone(),
            ),
            writer_agent::AbSlot::B => (
                record.reply_b.clone(),
                record.what_it_read_b.clone(),
                record.prompt_digest_b.clone(),
                record.metrics_b.clone(),
            ),
        };

    let (baseline_metrics, challenger_metrics) = if record.slot_a_is_baseline {
        (&record.metrics_a, &record.metrics_b)
    } else {
        (&record.metrics_b, &record.metrics_a)
    };

    let completion = domain::TurnCompletion {
        thread_id: thread_id.clone(),
        turn_id: turn_id.clone(),
        assistant_reply: winning_reply,
        status: domain::TurnStatus::Completed,
        error_code: None,
        what_it_read: winning_what_it_read,
        prompt_digest: winning_prompt_digest,
        metrics: winning_metrics,
        document_snapshot_id: record.document_snapshot_id.clone(),
        draft_snapshot_id: record.draft_snapshot_id.clone(),
    };

    let finished = match agent_store.finish_turn(completion).await {
        Ok(turn) => turn,
        Err(err) => {
            agent.restore_pending_comparison(record);
            return Err(Problem::from(err));
        }
    };

    let (trial_completed, trial_active) = {
        let _guard = agent.lock_settings().await;
        let was_active = agent
            .ab_trial_config()
            .as_ref()
            .is_some_and(|t| t.active && Some(&t.trial_id) == record.trial_id.as_ref());
        let outcome_input = domain::NewAbOutcome {
            trial_id: record.trial_id.clone(),
            mode: domain::AbTrialMode::Conversation,
            baseline: record.baseline.clone(),
            challenger: record.challenger.clone(),
            outcome,
            baseline_first_token_ms: baseline_metrics.as_ref().and_then(|m| m.first_token_ms),
            baseline_total_ms: baseline_metrics.as_ref().and_then(|m| m.total_ms),
            challenger_first_token_ms: challenger_metrics.as_ref().and_then(|m| m.first_token_ms),
            challenger_total_ms: challenger_metrics.as_ref().and_then(|m| m.total_ms),
        };
        // The winning reply is already committed to thread history above; if
        // persisting statistics fails transiently, retry once and return 200
        // rather than stranding the client with an unrecoverable 404 retry.
        let mut stats_res = agent_store.record_ab_outcome(outcome_input.clone()).await;
        if stats_res.is_err() {
            stats_res = agent_store.record_ab_outcome(outcome_input).await;
        }
        if let Err(err) = stats_res {
            tracing::warn!(
                operation = "record_ab_outcome",
                error = ?err,
                "committed blind choice reply but failed to persist A/B statistics"
            );
            let still_active = agent.ab_trial_config().as_ref().is_some_and(|t| t.active);
            (false, still_active)
        } else {
            match agent_store.get_settings().await {
                Ok(updated_settings) => {
                    let now_active = updated_settings
                        .active_ab_trial
                        .as_ref()
                        .is_some_and(|t| t.active);
                    agent.set_ab_trial_config(updated_settings.active_ab_trial);
                    (was_active && !now_active, now_active)
                }
                Err(err) => {
                    tracing::warn!(
                        operation = "get_settings",
                        error = ?err,
                        "recorded A/B statistics but failed to reload trial settings"
                    );
                    let still_active = agent.ab_trial_config().as_ref().is_some_and(|t| t.active);
                    (false, still_active)
                }
            }
        }
    };

    agent.notify_thread_activity(
        thread_id,
        thread.document_id,
        true,
        domain::TurnStatus::Completed,
    );

    Ok(Json(ThreadTurnChoiceResponse {
        turn: finished.into(),
        outcome: outcome.into(),
        trial_completed,
        trial_active,
    }))
}

/// Request body for `PUT /api/v1/threads/{threadId}/turns/{turnId}/suggestion-outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceThreadTurnSuggestionOutcomeRequest {
    pub outcome: crate::ab::SuggestionOutcome,
}

/// Record or update a durable zero-prose implicit suggestion outcome (`kept`,
/// `edited`, or `discarded`) for one completed conversation turn.
#[utoipa::path(
    put,
    path = "/threads/{threadId}/turns/{turnId}/suggestion-outcome",
    operation_id = "replaceThreadTurnSuggestionOutcome",
    tag = "threads",
    params(
        ("threadId" = String, Path, description = "The thread's identifier."),
        ("turnId" = String, Path, description = "The completed turn's identifier.")
    ),
    request_body = ReplaceThreadTurnSuggestionOutcomeRequest,
    responses(
        (status = 204, description = "Recorded the zero-prose implicit suggestion outcome."),
        (
            status = 404,
            description = "No thread or turn matches the identifiers.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 409,
            description = "The turn is not yet completed.",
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
pub(crate) async fn replace_thread_turn_suggestion_outcome(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Path((thread_id, turn_id)): Path<(String, String)>,
    Json(body): Json<ReplaceThreadTurnSuggestionOutcomeRequest>,
) -> Result<StatusCode, Problem> {
    let tid = path_thread_id(&thread_id)?;
    let turn_id = TurnId::parse(&turn_id).map_err(|_| Problem::not_found())?;
    let conv_prompt = agent.prompts_snapshot().settings.conversation;
    let fallback = Some((conv_prompt.prompt, conv_prompt.digest));
    agent_store
        .record_turn_suggestion_outcome(tid, turn_id, body.outcome.into(), fallback)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Mark a conversation thread read (`unread = false`) or unread.
#[utoipa::path(
    put,
    path = "/threads/{threadId}/read",
    operation_id = "replaceThreadRead",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    request_body = ReplaceThreadReadRequest,
    responses(
        (status = 200, description = "Updated thread metadata.", body = Thread),
        (
            status = 404,
            description = "No thread has the identifier.",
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
pub(crate) async fn replace_thread_read(
    State(agent_store): State<AgentStoreHandle>,
    Path(thread_id): Path<String>,
    Json(body): Json<ReplaceThreadReadRequest>,
) -> Result<Json<Thread>, Problem> {
    let id = path_thread_id(&thread_id)?;
    let thread = agent_store.mark_thread_read(id, body.read).await?;
    Ok(Json(thread.into()))
}

/// Return full audit records (including timings, tokens, and full prompt
/// digests) for every turn in a conversation thread.
#[utoipa::path(
    get,
    path = "/threads/{threadId}/audit",
    operation_id = "getThreadAudit",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    responses(
        (status = 200, description = "Audit records for every turn in the thread.", body = ThreadAudit),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_thread_audit(
    State(agent_store): State<AgentStoreHandle>,
    Path(thread_id): Path<String>,
) -> Result<Json<ThreadAudit>, Problem> {
    let id = path_thread_id(&thread_id)?;
    let entries = agent_store.thread_audit(id.clone()).await?;
    Ok(Json(ThreadAudit {
        thread_id: id.as_str().to_owned(),
        items: entries.into_iter().map(Into::into).collect(),
    }))
}

/// Export a conversation thread on demand as Markdown or structured JSON
/// (optionally embedding referenced text snapshots).
#[utoipa::path(
    get,
    path = "/threads/{threadId}/export",
    operation_id = "getThreadExport",
    tag = "threads",
    params(
        ("threadId" = String, Path, description = "The thread's identifier."),
        ("format" = Option<ThreadExportFormat>, Query, nullable = false, description = "Export format: `markdown` (default) or `json`."),
        ("includeSnapshots" = Option<bool>, Query, nullable = false, description = "When `true` with `format=json`, include referenced snapshot texts.")
    ),
    responses(
        (status = 200, description = "The exported conversation envelope.", body = ThreadExport),
        (
            status = 400,
            description = "A query parameter is invalid.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_thread_export(
    State(agent_store): State<AgentStoreHandle>,
    Path(thread_id): Path<String>,
    Query(query): Query<ExportThreadQuery>,
) -> Result<Json<ThreadExport>, Problem> {
    let id = path_thread_id(&thread_id)?;
    let thread = agent_store.get_thread(id.clone()).await?;
    let turns = load_all_turns(agent_store.as_ref(), &id).await?;
    let audits = agent_store.thread_audit(id.clone()).await?;

    let format = query.format.unwrap_or_default();
    let include_snapshots = query.include_snapshots.unwrap_or(false);
    let slug = filename_slug(thread.title.as_str(), id.as_str());

    let api_thread: Thread = thread.clone().into();
    let api_turns: Vec<Turn> = turns.iter().cloned().map(Into::into).collect();
    let api_audits: Vec<TurnAudit> = audits.into_iter().map(Into::into).collect();

    let (suggested_filename, media_type, content) = match format {
        ThreadExportFormat::Markdown => (
            format!("{slug}.md"),
            "text/markdown; charset=utf-8".to_owned(),
            render_markdown_export(&api_thread, &api_turns),
        ),
        ThreadExportFormat::Json => {
            let mut snapshots: Option<Vec<TextSnapshot>> = None;
            if include_snapshots {
                let mut ids = BTreeSet::new();
                if let Some(ref s) = thread.last_turn_document_snapshot_id {
                    ids.insert(s.clone());
                }
                if let Some(ref s) = thread.last_turn_draft_snapshot_id {
                    ids.insert(s.clone());
                }
                for turn in &turns {
                    ids.insert(turn.draft_snapshot_id.clone());
                    for doc in &turn.added_documents {
                        ids.insert(doc.snapshot_id.clone());
                    }
                    for src in &turn.what_it_read.sources {
                        if let Some(ref s) = src.snapshot_id {
                            ids.insert(s.clone());
                        }
                    }
                }
                let mut loaded = Vec::with_capacity(ids.len());
                for snap_id in ids {
                    if let Ok(snap) = agent_store.get_snapshot(&snap_id).await {
                        loaded.push(TextSnapshot::from(snap));
                    }
                }
                snapshots = Some(loaded);
            }
            let payload = match snapshots {
                Some(snaps) => serde_json::json!({
                    "thread": api_thread,
                    "turns": api_turns,
                    "audit": api_audits,
                    "snapshots": snaps,
                }),
                None => serde_json::json!({
                    "thread": api_thread,
                    "turns": api_turns,
                    "audit": api_audits,
                }),
            };
            let json =
                serde_json::to_string_pretty(&payload).map_err(|_| Problem::internal_error())?;
            (
                format!("{slug}.json"),
                "application/json".to_owned(),
                format!("{json}\n"),
            )
        }
    };

    Ok(Json(ThreadExport {
        format,
        suggested_filename,
        media_type,
        content,
    }))
}

/// Permanently delete a conversation thread, cancelling any in-flight stream
/// and removing its turns, audit records, and unreferenced snapshots.
#[utoipa::path(
    delete,
    path = "/threads/{threadId}",
    operation_id = "deleteThread",
    tag = "threads",
    params(("threadId" = String, Path, description = "The thread's identifier.")),
    responses(
        (status = 204, description = "Permanently deleted the thread and any unreferenced snapshots."),
        (
            status = 404,
            description = "No thread has the identifier.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn delete_thread(
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<Agent>,
    Path(thread_id): Path<String>,
) -> Result<StatusCode, Problem> {
    let id = path_thread_id(&thread_id)?;
    agent.cancel_for_delete(&id).await;
    agent_store.delete_thread(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn load_all_turns(
    store: &dyn AgentStore,
    thread_id: &ThreadId,
) -> Result<Vec<domain::Turn>, StoreError> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page = store
            .list_turns(
                thread_id.clone(),
                PageQuery {
                    cursor,
                    limit: Some(100),
                },
            )
            .await?;
        all.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(all)
}

fn filename_slug(title: &str, id: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        format!("thread-{}", &id[..8])
    } else {
        trimmed.to_owned()
    }
}

fn render_markdown_export(thread: &Thread, turns: &[Turn]) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", thread.title));
    if thread.document_deleted {
        out.push_str(&format!(
            "Document: {} (deleted)\n\n",
            thread.document_title
        ));
    } else {
        out.push_str(&format!("Document: {}\n\n", thread.document_title));
    }
    if let Some(ref pinned) = thread.pinned_finding {
        out.push_str(&format!(
            "> Finding ({}): \"{}\"\n>\n> {}\n\n",
            pinned.agent, pinned.quote, pinned.note
        ));
    }
    for turn in turns {
        if turn.continued_against_current_draft {
            out.push_str("---\n\n*Continuing against the current draft*\n\n");
        }
        out.push_str(&format!("## Turn {}\n\n", turn.sequence));
        out.push_str(&format!("**Writer:** {}\n\n", turn.user_message));
        if !turn.assistant_reply.is_empty() {
            out.push_str(&format!("**Pair writer:** {}\n\n", turn.assistant_reply));
        }
        if turn.status == TurnStatus::Stopped {
            out.push_str("*Reply stopped early by the writer.*\n\n");
        } else if turn.status == TurnStatus::Failed {
            out.push_str("*Reply failed before completing.*\n\n");
        }
        let sources: Vec<&str> = turn
            .what_it_read
            .sources
            .iter()
            .map(|s| s.label.as_str())
            .collect();
        let prompt_part = turn
            .what_it_read
            .prompt_version
            .as_deref()
            .map(|v| format!(" · {v}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "*What it read: {} · {}{}*\n\n",
            sources.join("; "),
            turn.what_it_read.model,
            prompt_part
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue};

    use super::*;

    #[test]
    fn parse_scripted_stream_override_ignored_when_not_scripted() {
        let mut headers = HeaderMap::new();
        headers.insert(
            SCRIPTED_FIRST_TOKEN_MS_HEADER,
            HeaderValue::from_static("120"),
        );
        headers.insert(
            SCRIPTED_TOKENS_PER_SEC_HEADER,
            HeaderValue::from_static("40"),
        );

        assert_eq!(parse_scripted_stream_override(&headers, false), None);
    }

    #[test]
    fn parse_scripted_stream_override_caps_first_token_delay_and_parses_values() {
        let mut headers = HeaderMap::new();
        headers.insert(
            SCRIPTED_FIRST_TOKEN_MS_HEADER,
            HeaderValue::from_static(" 99999 "),
        );
        headers.insert(
            SCRIPTED_TOKENS_PER_SEC_HEADER,
            HeaderValue::from_static(" 45 "),
        );

        assert_eq!(
            parse_scripted_stream_override(&headers, true),
            Some(ScriptedStreamOverride {
                first_token_delay: Some(Duration::from_millis(
                    MAX_SCRIPTED_FIRST_TOKEN_OVERRIDE_MS
                )),
                tokens_per_second: Some(45),
            })
        );
    }

    #[test]
    fn parse_scripted_stream_override_handles_missing_partial_and_invalid_headers() {
        let empty = HeaderMap::new();
        assert_eq!(parse_scripted_stream_override(&empty, true), None);

        let mut invalid = HeaderMap::new();
        invalid.insert(
            SCRIPTED_FIRST_TOKEN_MS_HEADER,
            HeaderValue::from_static("-5"),
        );
        invalid.insert(
            SCRIPTED_TOKENS_PER_SEC_HEADER,
            HeaderValue::from_static("fast"),
        );
        assert_eq!(parse_scripted_stream_override(&invalid, true), None);

        let mut partial = HeaderMap::new();
        partial.insert(
            SCRIPTED_TOKENS_PER_SEC_HEADER,
            HeaderValue::from_static("0"),
        );
        assert_eq!(
            parse_scripted_stream_override(&partial, true),
            Some(ScriptedStreamOverride {
                first_token_delay: None,
                tokens_per_second: Some(0),
            })
        );
    }
}
