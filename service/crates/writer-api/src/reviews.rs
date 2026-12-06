//! ADR 0013 and ADR 0014 background pause-review SSE streaming, persisted
//! findings, dismissals, and finding audit endpoints.
//!
//! No document content, quote, note, or title is ever logged or placed in an
//! error response.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::Json as AxumJson;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_agent::{
    AgentFuture, DocumentReviewDoneStatus, DocumentReviewEvent, DocumentReviewPassageInput,
    DocumentReviewStream, FindingsRepository, RepositoryError, StartDocumentReviewRequest,
    review::sha256_hex,
};
use writer_domain::{
    self as domain, Conflict, DismissalId, FindingId, ItemId, MAX_CONTENT_BYTES, Markdown,
    NewDismissal, Title,
};
use writer_storage::StoreError;

use crate::AgentStoreHandle;
use crate::extract::{Json, Path};
use crate::pair_writer::Agent;
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};
use crate::threads::{AuditRecord, WhatItRead};
use crate::workspace::Store;

const MAX_REVIEW_PASSAGES: usize = 500;
const MAX_PASSAGE_ID_BYTES: usize = 256;
const MAX_QUOTE_BYTES: usize = 16 * 1024;

struct FindingsStoreAdapter(AgentStoreHandle);

fn map_store_to_repo_err(error: StoreError) -> RepositoryError {
    match error {
        StoreError::NotFound => RepositoryError::NotFound,
        StoreError::Conflict(Conflict::StreamActive) => RepositoryError::StreamActive,
        StoreError::Conflict(Conflict::DuplicateTurn) => RepositoryError::DuplicateTurn,
        _ => RepositoryError::Internal,
    }
}

impl FindingsRepository for FindingsStoreAdapter {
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

    fn list_document_findings(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<domain::DocumentFindings, RepositoryError>> {
        Box::pin(async move {
            self.0
                .list_document_findings(document_id)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn replace_document_findings(
        &self,
        update: domain::FindingsUpdate,
    ) -> AgentFuture<'_, Result<Vec<domain::Finding>, RepositoryError>> {
        Box::pin(async move {
            self.0
                .replace_document_findings(update)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn list_dismissals(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<Vec<domain::Dismissal>, RepositoryError>> {
        Box::pin(async move {
            self.0
                .list_dismissals(document_id)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn reviewed_hashes(
        &self,
        document_id: ItemId,
    ) -> AgentFuture<'_, Result<Vec<domain::ReviewedPassageHash>, RepositoryError>> {
        Box::pin(async move {
            self.0
                .reviewed_hashes(document_id)
                .await
                .map_err(map_store_to_repo_err)
        })
    }

    fn record_reviewed_hashes(
        &self,
        document_id: ItemId,
        hashes: Vec<domain::ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> AgentFuture<'_, Result<(), RepositoryError>> {
        Box::pin(async move {
            self.0
                .record_reviewed_hashes(document_id, hashes, active_passage_hashes)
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

/// Top-level block kind addressed by a passage anchor (ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum BlockKind {
    Paragraph,
    Heading,
    CodeBlock,
    Other,
}

impl From<BlockKind> for domain::BlockKind {
    fn from(kind: BlockKind) -> Self {
        match kind {
            BlockKind::Paragraph => Self::Paragraph,
            BlockKind::Heading => Self::Heading,
            BlockKind::CodeBlock => Self::CodeBlock,
            BlockKind::Other => Self::Other,
        }
    }
}

impl From<domain::BlockKind> for BlockKind {
    fn from(kind: domain::BlockKind) -> Self {
        match kind {
            domain::BlockKind::Paragraph => Self::Paragraph,
            domain::BlockKind::Heading => Self::Heading,
            domain::BlockKind::CodeBlock => Self::CodeBlock,
            domain::BlockKind::Other => Self::Other,
        }
    }
}

/// Background agent identifier (ADR 0014).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundAgent {
    WeakProse,
    Clarity,
    OpenQuestions,
    PovAndTense,
    Repetition,
    Continuity,
    ScenePurposeAndPacing,
    CharacterVoice,
    WriterRules,
}

impl From<BackgroundAgent> for domain::BackgroundAgent {
    fn from(a: BackgroundAgent) -> Self {
        match a {
            BackgroundAgent::WeakProse => Self::WeakProse,
            BackgroundAgent::Clarity => Self::Clarity,
            BackgroundAgent::OpenQuestions => Self::OpenQuestions,
            BackgroundAgent::PovAndTense => Self::PovAndTense,
            BackgroundAgent::Repetition => Self::Repetition,
            BackgroundAgent::Continuity => Self::Continuity,
            BackgroundAgent::ScenePurposeAndPacing => Self::ScenePurposeAndPacing,
            BackgroundAgent::CharacterVoice => Self::CharacterVoice,
            BackgroundAgent::WriterRules => Self::WriterRules,
        }
    }
}

impl From<domain::BackgroundAgent> for BackgroundAgent {
    fn from(a: domain::BackgroundAgent) -> Self {
        match a {
            domain::BackgroundAgent::WeakProse => Self::WeakProse,
            domain::BackgroundAgent::Clarity => Self::Clarity,
            domain::BackgroundAgent::OpenQuestions => Self::OpenQuestions,
            domain::BackgroundAgent::PovAndTense => Self::PovAndTense,
            domain::BackgroundAgent::Repetition => Self::Repetition,
            domain::BackgroundAgent::Continuity => Self::Continuity,
            domain::BackgroundAgent::ScenePurposeAndPacing => Self::ScenePurposeAndPacing,
            domain::BackgroundAgent::CharacterVoice => Self::CharacterVoice,
            domain::BackgroundAgent::WriterRules => Self::WriterRules,
        }
    }
}

/// Finding category filter from ADR 0011 and ADR 0014.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PersistedFindingCategory {
    Prose,
    Continuity,
    Questions,
    Chapter,
    Rules,
}

impl From<domain::FindingCategory> for PersistedFindingCategory {
    fn from(c: domain::FindingCategory) -> Self {
        match c {
            domain::FindingCategory::Prose => Self::Prose,
            domain::FindingCategory::Continuity => Self::Continuity,
            domain::FindingCategory::Questions => Self::Questions,
            domain::FindingCategory::Chapter => Self::Chapter,
            domain::FindingCategory::Rules => Self::Rules,
        }
    }
}

/// Durable passage anchor persisted on a background finding (ADR 0013 / ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FindingPassage {
    pub document_id: String,
    pub content_hash: String,
    pub block_kind: BlockKind,
    pub quote: String,
    pub snapshot_id: String,
}

impl From<domain::FindingPassage> for FindingPassage {
    fn from(p: domain::FindingPassage) -> Self {
        Self {
            document_id: p.document_id.as_str().to_owned(),
            content_hash: p.content_hash,
            block_kind: p.block_kind.into(),
            quote: p.quote,
            snapshot_id: p.snapshot_id.as_str().to_owned(),
        }
    }
}

/// One persisted advice-only background finding (ADR 0014).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub id: String,
    pub document_id: String,
    pub agent: BackgroundAgent,
    pub agent_label: String,
    pub category: PersistedFindingCategory,
    pub confidence: f64,
    pub note: String,
    pub passages: Vec<FindingPassage>,
    pub what_it_read: WhatItRead,
    pub created_at: String,
}

impl From<domain::Finding> for Finding {
    fn from(f: domain::Finding) -> Self {
        Self {
            id: f.id.as_str().to_owned(),
            document_id: f.document_id.as_str().to_owned(),
            agent: f.agent.into(),
            agent_label: f.agent.label().to_owned(),
            category: f.category.into(),
            confidence: f.confidence,
            note: f.note,
            passages: f.passages.into_iter().map(Into::into).collect(),
            what_it_read: f.what_it_read.into(),
            created_at: f.created_at,
        }
    }
}

/// Live-session UTF-16 passage anchor carried on SSE `finding` events (ADR 0013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LiveFindingAnchor {
    pub document_id: String,
    #[schema(required = true)]
    pub passage_id: Option<String>,
    pub block_kind: BlockKind,
    pub content_hash: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub quote: String,
    pub snapshot_id: String,
}

impl From<writer_agent::LiveFindingAnchor> for LiveFindingAnchor {
    fn from(a: writer_agent::LiveFindingAnchor) -> Self {
        Self {
            document_id: a.document_id.as_str().to_owned(),
            passage_id: a.passage_id,
            block_kind: a.block_kind.into(),
            content_hash: a.content_hash,
            start_offset: a.start_offset,
            end_offset: a.end_offset,
            quote: a.quote,
            snapshot_id: a.snapshot_id.as_str().to_owned(),
        }
    }
}

/// Payload of a `finding` SSE event emitted by `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFindingEvent {
    pub finding: Finding,
    pub anchor: LiveFindingAnchor,
}

/// Terminal status of an SSE pause-review stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDoneStatus {
    Completed,
    Preempted,
    Paused,
}

impl From<DocumentReviewDoneStatus> for ReviewDoneStatus {
    fn from(status: DocumentReviewDoneStatus) -> Self {
        match status {
            DocumentReviewDoneStatus::Completed => Self::Completed,
            DocumentReviewDoneStatus::Preempted => Self::Preempted,
            DocumentReviewDoneStatus::Paused => Self::Paused,
        }
    }
}

/// Payload of the terminal `done` SSE event emitted by `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDoneEvent {
    pub status: ReviewDoneStatus,
    pub findings_count: usize,
}

/// Per-chapter Reader reaction card returned alongside findings (ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReaderReaction {
    pub document_id: String,
    pub content_hash: String,
    pub snapshot_id: String,
    pub engagement: String,
    pub confusion: String,
    pub predictions: String,
    pub stale: bool,
    pub what_it_read: WhatItRead,
    pub created_at: String,
}

impl From<domain::ReaderReaction> for ReaderReaction {
    fn from(r: domain::ReaderReaction) -> Self {
        Self {
            document_id: r.document_id.as_str().to_owned(),
            content_hash: r.content_hash,
            snapshot_id: r.snapshot_id.as_str().to_owned(),
            engagement: r.engagement,
            confusion: r.confusion,
            predictions: r.predictions,
            stale: r.stale,
            what_it_read: r.what_it_read.into(),
            created_at: r.created_at,
        }
    }
}

/// Active persisted findings and optional chapter reader reaction for one document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFindings {
    pub items: Vec<Finding>,
    #[schema(required = true)]
    pub reader_reaction: Option<ReaderReaction>,
}

impl From<domain::DocumentFindings> for DocumentFindings {
    fn from(df: domain::DocumentFindings) -> Self {
        Self {
            items: df.items.into_iter().map(Into::into).collect(),
            reader_reaction: df.reader_reaction.map(Into::into),
        }
    }
}

/// One changed passage submitted for SSE pause-triggered review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentReviewPassage {
    pub passage_id: String,
    pub index: u32,
    #[serde(default = "default_block_kind")]
    #[schema(nullable = false)]
    pub block_kind: BlockKind,
    pub text: String,
    pub content_hash: String,
}

fn default_block_kind() -> BlockKind {
    BlockKind::Paragraph
}

/// Request body for `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateDocumentReviewRequest {
    pub title: String,
    /// Full live Markdown content of the document, unsaved edits included.
    pub content: String,
    /// Changed passages to inspect; when omitted or empty, all top-level blocks
    /// are derived from `content`.
    #[serde(default)]
    #[schema(nullable = false)]
    pub passages: Vec<DocumentReviewPassage>,
    /// Current set of passage content hashes in the document, used to prune
    /// stale findings and reviewed-passage hashes.
    #[serde(default)]
    #[schema(nullable = false)]
    pub active_passage_hashes: Option<Vec<String>>,
    /// Optional subset of pause-triggered agents to run (defaults to all five).
    #[serde(default)]
    #[schema(nullable = false)]
    pub agents: Option<Vec<BackgroundAgent>>,
}

/// Persisted dismissal suppressing one agent on one exact passage quote (ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Dismissal {
    pub id: String,
    pub document_id: String,
    pub agent: BackgroundAgent,
    pub quote: String,
    pub quote_sha256: String,
    pub dismissed_at: String,
}

impl From<domain::Dismissal> for Dismissal {
    fn from(d: domain::Dismissal) -> Self {
        Self {
            id: d.id.as_str().to_owned(),
            document_id: d.document_id.as_str().to_owned(),
            agent: d.agent.into(),
            quote: d.quote,
            quote_sha256: d.quote_sha256,
            dismissed_at: d.dismissed_at,
        }
    }
}

/// List of persisted dismissals for one document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DismissalList {
    pub items: Vec<Dismissal>,
}

/// Request body for `POST /api/v1/documents/{documentId}/dismissals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateDocumentDismissalRequest {
    pub dismissal_id: String,
    pub agent: BackgroundAgent,
    pub quote: String,
}

// --- Handlers ---

/// Run pause-triggered background review over changed passages and stream
/// findings as Server-Sent Events (`finding` -> `done` or `error`).
#[utoipa::path(
    post,
    path = "/documents/{documentId}/reviews",
    operation_id = "createDocumentReview",
    tag = "documents",
    params(("documentId" = String, Path, description = "The document's identifier.")),
    request_body = CreateDocumentReviewRequest,
    responses(
        (
            status = 200,
            description = "Server-Sent Events stream of `finding` events ending with `done` (`ReviewDoneEvent`) or `error` (`Problem`).",
            content_type = "text/event-stream",
            body = String
        ),
        (
            status = 404,
            description = "The document identifier is invalid.",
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
pub(crate) async fn create_document_review(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Path(document_id): Path<String>,
    Json(body): Json<CreateDocumentReviewRequest>,
) -> Result<Response, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;

    let mut errors = Vec::new();
    let title = match Title::parse(body.title) {
        Ok(title) => Some(title),
        Err(_) => {
            errors.push(ProblemFieldError {
                pointer: "/title".to_owned(),
                detail: "Title must be 1 to 200 characters with no surrounding whitespace or control characters."
                    .to_owned(),
            });
            None
        }
    };
    let content = match Markdown::parse(body.content) {
        Ok(md) => Some(md),
        Err(_) => {
            errors.push(ProblemFieldError {
                pointer: "/content".to_owned(),
                detail: format!(
                    "Content must be at most {MAX_CONTENT_BYTES} bytes of UTF-8 without U+0000."
                ),
            });
            None
        }
    };
    if body.passages.len() > MAX_REVIEW_PASSAGES {
        errors.push(ProblemFieldError {
            pointer: "/passages".to_owned(),
            detail: format!("At most {MAX_REVIEW_PASSAGES} passages may be reviewed per request."),
        });
    }
    let mut total_passage_bytes = 0usize;
    let mut passages = Vec::with_capacity(body.passages.len());
    for (idx, p) in body.passages.into_iter().enumerate() {
        if p.passage_id.trim().is_empty() || p.passage_id.len() > MAX_PASSAGE_ID_BYTES {
            errors.push(ProblemFieldError {
                pointer: format!("/passages/{idx}/passageId"),
                detail: "Passage identifier must be a non-empty string.".to_owned(),
            });
        }
        if p.content_hash.trim().is_empty() || p.content_hash.len() > 128 {
            errors.push(ProblemFieldError {
                pointer: format!("/passages/{idx}/contentHash"),
                detail: "Passage contentHash must be a non-empty string.".to_owned(),
            });
        }
        total_passage_bytes = total_passage_bytes.saturating_add(p.text.len());
        passages.push(DocumentReviewPassageInput {
            passage_id: p.passage_id,
            index: p.index,
            block_kind: p.block_kind.into(),
            text: p.text,
            content_hash: p.content_hash,
        });
    }
    if total_passage_bytes > MAX_CONTENT_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/passages".to_owned(),
            detail: "Combined passage text exceeds 1 MiB.".to_owned(),
        });
    }
    if !errors.is_empty() {
        return Err(Problem::validation_failed(errors));
    }

    let agents = body
        .agents
        .map(|list| list.into_iter().map(Into::into).collect());

    let repo = Arc::new(FindingsStoreAdapter(agent_store));
    let stream = agent.start_document_review(
        repo,
        StartDocumentReviewRequest {
            document_id: doc_id,
            title: title.expect("validated"),
            content: content.expect("validated"),
            passages,
            active_passage_hashes: body.active_passage_hashes,
            agents,
        },
    );

    let sse = Sse::new(ReviewSseStream { inner: stream }).keep_alive(KeepAlive::default());
    let mut response = sse.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-cache".parse().expect("valid"));
    Ok(response)
}

struct ReviewSseStream {
    inner: DocumentReviewStream,
}

impl Stream for ReviewSseStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(event)) => {
                let sse_event = match event {
                    DocumentReviewEvent::Finding(live) => {
                        let payload = ReviewFindingEvent {
                            finding: live.finding.into(),
                            anchor: live.anchor.into(),
                        };
                        Event::default()
                            .event("finding")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    DocumentReviewEvent::AbReady(blind) => {
                        let payload: PendingReviewAbComparison = (*blind).into();
                        Event::default()
                            .event("abReady")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    DocumentReviewEvent::Done {
                        status,
                        findings_count,
                    } => {
                        let payload = ReviewDoneEvent {
                            status: status.into(),
                            findings_count,
                        };
                        Event::default()
                            .event("done")
                            .data(serde_json::to_string(&payload).unwrap_or_default())
                    }
                    DocumentReviewEvent::Error(err) => {
                        let problem: Problem = err.into();
                        Event::default()
                            .event("error")
                            .data(serde_json::to_string(&problem).unwrap_or_default())
                    }
                };
                Poll::Ready(Some(Ok(sse_event)))
            }
        }
    }
}

/// List persisted active findings and optional chapter reader reaction for a
/// document with zero model calls.
#[utoipa::path(
    get,
    path = "/documents/{documentId}/findings",
    operation_id = "listDocumentFindings",
    tag = "documents",
    params(("documentId" = String, Path, description = "The document's identifier.")),
    responses(
        (status = 200, description = "Active findings for the document.", body = DocumentFindings),
        (
            status = 404,
            description = "The document identifier is invalid.",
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
pub(crate) async fn list_document_findings(
    State(agent_store): State<AgentStoreHandle>,
    Path(document_id): Path<String>,
) -> Result<AxumJson<DocumentFindings>, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;
    let findings = agent_store.list_document_findings(doc_id).await?;
    Ok(AxumJson(findings.into()))
}

/// List persisted dismissals for a document.
#[utoipa::path(
    get,
    path = "/documents/{documentId}/dismissals",
    operation_id = "listDocumentDismissals",
    tag = "documents",
    params(("documentId" = String, Path, description = "The document's identifier.")),
    responses(
        (status = 200, description = "Persisted dismissals for the document.", body = DismissalList),
        (
            status = 404,
            description = "The document identifier is invalid.",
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
pub(crate) async fn list_document_dismissals(
    State(agent_store): State<AgentStoreHandle>,
    Path(document_id): Path<String>,
) -> Result<AxumJson<DismissalList>, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;
    let items = agent_store
        .list_dismissals(doc_id)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(AxumJson(DismissalList { items }))
}

/// Idempotently record a `(documentId, agent, exactQuote)` dismissal and clear
/// any matching active finding.
#[utoipa::path(
    post,
    path = "/documents/{documentId}/dismissals",
    operation_id = "createDocumentDismissal",
    tag = "documents",
    params(("documentId" = String, Path, description = "The document's identifier.")),
    request_body = CreateDocumentDismissalRequest,
    responses(
        (
            status = 201,
            description = "Recorded the dismissal.",
            body = Dismissal,
            headers(("Location" = String, description = "The path of the dismissal."))
        ),
        (
            status = 200,
            description = "A matching dismissal already exists; nothing changed.",
            body = Dismissal
        ),
        (
            status = 404,
            description = "The document identifier is invalid.",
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
pub(crate) async fn create_document_dismissal(
    State(agent_store): State<AgentStoreHandle>,
    Path(document_id): Path<String>,
    Json(body): Json<CreateDocumentDismissalRequest>,
) -> Result<Response, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;
    let mut errors = Vec::new();
    let id = match DismissalId::parse(&body.dismissal_id) {
        Ok(id) => Some(id),
        Err(_) => {
            errors.push(ProblemFieldError {
                pointer: "/dismissalId".to_owned(),
                detail: "Dismissal identifier must be a lowercase hyphenated UUID.".to_owned(),
            });
            None
        }
    };
    if body.quote.trim().is_empty() || body.quote.len() > MAX_QUOTE_BYTES {
        errors.push(ProblemFieldError {
            pointer: "/quote".to_owned(),
            detail: format!("Quote must be 1 to {MAX_QUOTE_BYTES} UTF-8 bytes."),
        });
    }
    if !errors.is_empty() {
        return Err(Problem::validation_failed(errors));
    }

    let quote_sha256 = sha256_hex(body.quote.as_bytes());
    let created = agent_store
        .create_dismissal(NewDismissal {
            id: id.expect("validated"),
            document_id: doc_id.clone(),
            agent: body.agent.into(),
            quote: body.quote,
            quote_sha256,
        })
        .await?;

    let is_new = created.is_new();
    let dismissal: Dismissal = created.into_dismissal().into();
    if is_new {
        let location = format!("/api/v1/documents/{doc_id}/dismissals/{}", dismissal.id);
        let mut response = (StatusCode::CREATED, AxumJson(dismissal)).into_response();
        response
            .headers_mut()
            .insert(header::LOCATION, location.parse().expect("valid location"));
        Ok(response)
    } else {
        Ok((StatusCode::OK, AxumJson(dismissal)).into_response())
    }
}

/// Remove a persisted dismissal.
#[utoipa::path(
    delete,
    path = "/documents/{documentId}/dismissals/{dismissalId}",
    operation_id = "deleteDocumentDismissal",
    tag = "documents",
    params(
        ("documentId" = String, Path, description = "The document's identifier."),
        ("dismissalId" = String, Path, description = "The dismissal's identifier.")
    ),
    responses(
        (status = 204, description = "Removed the dismissal."),
        (
            status = 404,
            description = "No dismissal has the identifier on this document.",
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
pub(crate) async fn delete_document_dismissal(
    State(agent_store): State<AgentStoreHandle>,
    Path((document_id, dismissal_id)): Path<(String, String)>,
) -> Result<StatusCode, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;
    let id = DismissalId::parse(&dismissal_id).map_err(|_| Problem::not_found())?;
    agent_store.delete_dismissal(doc_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Return the full audit record (prompt digest, outcome, timings, and token
/// counts) for one persisted finding.
#[utoipa::path(
    get,
    path = "/findings/{findingId}/audit",
    operation_id = "getFindingAudit",
    tag = "findings",
    params(("findingId" = String, Path, description = "The finding's identifier.")),
    responses(
        (status = 200, description = "The finding's full audit record.", body = AuditRecord),
        (
            status = 404,
            description = "No finding has the identifier.",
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
pub(crate) async fn get_finding_audit(
    State(agent_store): State<AgentStoreHandle>,
    Path(finding_id): Path<String>,
) -> Result<AxumJson<AuditRecord>, Problem> {
    let id = FindingId::parse(&finding_id).map_err(|_| Problem::not_found())?;
    let audit = agent_store.finding_audit(id).await?;
    Ok(AxumJson(audit.into()))
}

/// Delete a persisted finding and garbage-collect any snapshots referenced only
/// by it.
#[utoipa::path(
    delete,
    path = "/findings/{findingId}",
    operation_id = "deleteFinding",
    tag = "findings",
    params(("findingId" = String, Path, description = "The finding's identifier.")),
    responses(
        (status = 204, description = "Deleted the finding."),
        (
            status = 404,
            description = "No finding has the identifier.",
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
pub(crate) async fn delete_finding(
    State(agent_store): State<AgentStoreHandle>,
    Path(finding_id): Path<String>,
) -> Result<StatusCode, Problem> {
    let id = FindingId::parse(&finding_id).map_err(|_| Problem::not_found())?;
    agent_store.delete_finding(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// One passage reference shown on a blind background-review finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlindReviewPassage {
    pub document_id: String,
    pub quote: String,
}

impl From<writer_agent::BlindReviewPassage> for BlindReviewPassage {
    fn from(p: writer_agent::BlindReviewPassage) -> Self {
        Self {
            document_id: p.document_id.as_str().to_owned(),
            quote: p.quote,
        }
    }
}

/// One background-review finding presented blindly during a sampled A/B trial.
/// Deliberately omits model name, prompt name, prompt digest, and `WhatItRead`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlindReviewFinding {
    pub agent: BackgroundAgent,
    pub agent_label: String,
    pub category: PersistedFindingCategory,
    pub quote: String,
    pub note: String,
    pub passages: Vec<BlindReviewPassage>,
}

impl From<writer_agent::BlindReviewFinding> for BlindReviewFinding {
    fn from(f: writer_agent::BlindReviewFinding) -> Self {
        Self {
            agent: f.agent.into(),
            agent_label: f.agent.label().to_owned(),
            category: f.category.into(),
            quote: f.quote,
            note: f.note,
            passages: f.passages.into_iter().map(Into::into).collect(),
        }
    }
}

/// Blind side-by-side finding sets awaiting writer choice on a document.
/// Deliberately omits model names, prompt names, and prompt digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingReviewAbComparison {
    pub comparison_id: String,
    pub document_id: String,
    pub mode: crate::ab::AbTrialMode,
    pub findings_a: Vec<BlindReviewFinding>,
    pub findings_b: Vec<BlindReviewFinding>,
}

impl From<writer_agent::PendingReviewAbComparison> for PendingReviewAbComparison {
    fn from(p: writer_agent::PendingReviewAbComparison) -> Self {
        Self {
            comparison_id: p.comparison_id,
            document_id: p.document_id.as_str().to_owned(),
            mode: p.mode.into(),
            findings_a: p.findings_a.into_iter().map(Into::into).collect(),
            findings_b: p.findings_b.into_iter().map(Into::into).collect(),
        }
    }
}

/// Response returned by `GET /api/v1/documents/{documentId}/review-ab`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingReviewAbComparisonResponse {
    #[schema(required = true)]
    pub comparison: Option<PendingReviewAbComparison>,
}

/// Request body for `PUT /api/v1/documents/{documentId}/review-ab/{comparisonId}/choice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceDocumentReviewAbChoiceRequest {
    pub choice: crate::threads::AbChoice,
}

/// Response returned by `PUT /api/v1/documents/{documentId}/review-ab/{comparisonId}/choice`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DocumentReviewAbChoiceResponse {
    pub findings: Vec<Finding>,
    pub outcome: crate::threads::AbOutcome,
    pub trial_completed: bool,
    pub trial_active: bool,
}

/// Request body for `PUT /api/v1/findings/{findingId}/outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceFindingOutcomeRequest {
    pub outcome: crate::ab::FindingImplicitOutcome,
}

/// Inspect any pending blind background-review A/B comparison awaiting writer
/// choice on a document. Never exposes model or prompt identity.
#[utoipa::path(
    get,
    path = "/documents/{documentId}/review-ab",
    operation_id = "getDocumentPendingReviewComparison",
    tag = "documents",
    params(("documentId" = String, Path, description = "The document's identifier.")),
    responses(
        (
            status = 200,
            description = "Pending blind background-review comparison for this document, or `null` when none is awaiting a choice.",
            body = PendingReviewAbComparisonResponse
        ),
        (
            status = 404,
            description = "The document identifier is invalid.",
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
pub(crate) async fn get_document_pending_review_comparison(
    State(agent): State<Agent>,
    Path(document_id): Path<String>,
) -> Result<AxumJson<PendingReviewAbComparisonResponse>, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;
    let comparison = agent.pending_review_comparison(&doc_id).map(Into::into);
    Ok(AxumJson(PendingReviewAbComparisonResponse { comparison }))
}

/// Record the writer's blind choice (`a`, `b`, or `tie`) for a sampled
/// background review, activate only the chosen finding set (or baseline on a
/// tie), and persist zero-prose A/B statistics.
#[utoipa::path(
    put,
    path = "/documents/{documentId}/review-ab/{comparisonId}/choice",
    operation_id = "replaceDocumentReviewAbChoice",
    tag = "documents",
    params(
        ("documentId" = String, Path, description = "The document's identifier."),
        ("comparisonId" = String, Path, description = "The pending blind review comparison identifier.")
    ),
    request_body = ReplaceDocumentReviewAbChoiceRequest,
    responses(
        (
            status = 200,
            description = "Activated the chosen finding set and recorded zero-prose statistics.",
            body = DocumentReviewAbChoiceResponse
        ),
        (
            status = 404,
            description = "No pending review comparison matches this document and comparison identifier.",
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
pub(crate) async fn replace_document_review_ab_choice(
    State(store): State<Store>,
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Path((document_id, comparison_id)): Path<(String, String)>,
    Json(body): Json<ReplaceDocumentReviewAbChoiceRequest>,
) -> Result<AxumJson<DocumentReviewAbChoiceResponse>, Problem> {
    let doc_id = ItemId::parse(&document_id).map_err(|_| Problem::not_found())?;
    let Some(record) = agent.take_pending_review_comparison(&doc_id, &comparison_id) else {
        return Err(Problem::not_found());
    };

    let choice: writer_agent::AbChoice = body.choice.into();
    let outcome = record.resolve_outcome(choice);
    let winning_slot = record.winning_slot(choice);

    let (mut chosen_findings, chosen_snapshots, chosen_hashes) = match winning_slot {
        writer_agent::AbSlot::A => (
            record.findings_a.clone(),
            record.snapshots_a.clone(),
            record.reviewed_hashes_a.clone(),
        ),
        writer_agent::AbSlot::B => (
            record.findings_b.clone(),
            record.snapshots_b.clone(),
            record.reviewed_hashes_b.clone(),
        ),
    };

    // Enforce single-owner continuity deduplication across sibling chapters
    // before persisting the chosen chapter-review set so a sibling-owned
    // finding is either displaced (when this chapter comes later in book order)
    // or skipped (when a later chapter already owns it).
    let mut displaced_siblings: Vec<(ItemId, usize)> = Vec::new();
    if record.mode == domain::AbTrialMode::Review && !chosen_findings.is_empty() {
        let doc_order: std::collections::HashMap<ItemId, usize> = store
            .workspace()
            .await
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .filter(|(_, item)| item.kind == domain::ItemKind::Document)
            .map(|(idx, item)| (item.id, idx))
            .collect();
        let doc_rank = |id: &ItemId| -> (usize, ItemId) {
            (doc_order.get(id).copied().unwrap_or(usize::MAX), id.clone())
        };
        let mut sibling_findings_cache: std::collections::HashMap<ItemId, Vec<domain::Finding>> =
            std::collections::HashMap::new();
        let mut kept_chosen = Vec::with_capacity(chosen_findings.len());
        for entry in chosen_findings {
            let mut skip = false;
            let mut to_displace: Vec<ItemId> = Vec::new();
            for passage in &entry.finding.passages {
                let pid = &passage.document_id;
                if pid == &doc_id {
                    continue;
                }
                if !sibling_findings_cache.contains_key(pid) {
                    let list = agent_store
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
                    if doc_rank(&doc_id) > doc_rank(pid) {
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
                if agent_store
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

    let persisted_findings = match agent_store
        .replace_document_findings(domain::FindingsUpdate {
            document_id: doc_id.clone(),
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
            agent.restore_pending_review_comparison(record);
            return Err(err.into());
        }
    };

    for (sibling_doc_id, count) in displaced_siblings {
        agent.notify_findings_updated(sibling_doc_id, count);
    }

    if !chosen_hashes.is_empty() {
        let _ = agent_store
            .record_reviewed_hashes(
                doc_id.clone(),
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
        let _guard = agent.lock_settings().await;
        let was_active = agent
            .ab_trial_config()
            .as_ref()
            .is_some_and(|t| t.active && record.trial_id.as_deref() == Some(t.trial_id.as_str()));
        let record_res = agent_store
            .record_ab_outcome(domain::NewAbOutcome {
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
            let still_active = agent.ab_trial_config().as_ref().is_some_and(|t| t.active);
            (false, still_active)
        } else {
            match agent_store.get_settings().await {
                Ok(persisted) => {
                    let next_trial = persisted.active_ab_trial;
                    let is_active = next_trial.as_ref().is_some_and(|t| t.active);
                    let completed_now = was_active && !is_active;
                    agent.set_ab_trial_config(next_trial);
                    (completed_now, is_active)
                }
                Err(err) => {
                    tracing::error!(
                        operation = "get_settings",
                        error = ?err,
                        "recorded review A/B statistics but failed to reload trial settings"
                    );
                    let still_active = agent.ab_trial_config().as_ref().is_some_and(|t| t.active);
                    (false, still_active)
                }
            }
        }
    };

    let findings_count = persisted_findings.len();
    agent.notify_findings_updated(doc_id, findings_count);

    Ok(AxumJson(DocumentReviewAbChoiceResponse {
        findings: persisted_findings.into_iter().map(Into::into).collect(),
        outcome: outcome.into(),
        trial_completed,
        trial_active,
    }))
}

/// Record a durable zero-prose implicit `acted` outcome when the writer edits
/// the passage cited by an active background finding (idempotent per findingId).
#[utoipa::path(
    put,
    path = "/findings/{findingId}/outcome",
    operation_id = "replaceFindingOutcome",
    tag = "findings",
    params(("findingId" = String, Path, description = "The finding's identifier.")),
    request_body = ReplaceFindingOutcomeRequest,
    responses(
        (status = 204, description = "Recorded the zero-prose implicit finding outcome."),
        (
            status = 404,
            description = "No active finding has the identifier.",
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
pub(crate) async fn replace_finding_outcome(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Path(finding_id): Path<String>,
    Json(body): Json<ReplaceFindingOutcomeRequest>,
) -> Result<StatusCode, Problem> {
    let id = FindingId::parse(&finding_id).map_err(|_| Problem::not_found())?;
    if body.outcome != crate::ab::FindingImplicitOutcome::Acted {
        return Err(Problem::validation_failed(vec![ProblemFieldError {
            pointer: "/outcome".to_owned(),
            detail: "Use `acted` here; dismissals are recorded via `POST /api/v1/documents/{documentId}/dismissals`."
                .to_owned(),
        }]));
    }
    let prompts_snap = agent.prompts_snapshot().settings;
    let fallback = domain::FindingFallbackPrompts {
        pause_review: Some((
            prompts_snap.pause_review.prompt,
            prompts_snap.pause_review.digest,
        )),
        review: Some((prompts_snap.review.prompt, prompts_snap.review.digest)),
    };
    agent_store.record_finding_acted(id, fallback).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[allow(dead_code)]
fn _assert_problem_code(_: ProblemCode) {}
