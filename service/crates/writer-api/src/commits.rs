//! Version history, explicit commits, automatic snapshot coordination,
//! historical reads, and workspace/item restore (ADR 0015).
//!
//! No commit message, title, or document content is ever logged or included
//! in an error response.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use utoipa::ToSchema;
use writer_domain::{
    self as domain, CommitId, CommitListQuery, CommitMessage, ItemId, SnapshotErrorCode,
    utc_rfc3339_now,
};
use writer_storage::StoreError;

use crate::extract::{Json, Path, Query};
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};
use crate::workspace::{Store, WorkspaceItem};

/// Shared handle to the in-memory automatic snapshot tracker and error state.
pub type SnapshotTracker = Arc<SnapshotCoordinator>;

#[derive(Default)]
struct SnapshotState {
    first_mutation_at: Option<Instant>,
    last_mutation_at: Option<Instant>,
    last_error: Option<domain::SnapshotError>,
}

/// Tracks uncommitted workspace mutations for `writer-server`'s automatic
/// snapshot timers (5 min idle, 30 min max interval, unconditional shutdown)
/// and stores `Workspace.lastSnapshotError` in memory until the next
/// successful commit or snapshot (ADR 0015).
#[derive(Default)]
pub struct SnapshotCoordinator {
    state: Mutex<SnapshotState>,
    notify: Notify,
}

impl SnapshotCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a workspace mutation (`create`, `rename`, `place`,
    /// `replace_content`, `replace_language`, `delete`, or `restore`).
    pub fn record_mutation(&self) {
        let now = Instant::now();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.first_mutation_at.get_or_insert(now);
        guard.last_mutation_at = Some(now);
        drop(guard);
        self.notify.notify_one();
    }

    /// Clears pending timers and `lastSnapshotError` after an explicit commit
    /// or automatic snapshot succeeds.
    pub fn record_commit_succeeded(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.first_mutation_at = None;
        guard.last_mutation_at = None;
        guard.last_error = None;
        drop(guard);
        self.notify.notify_one();
    }

    /// Records a failed background snapshot and resets retry timers to `now`
    /// so subsequent triggers keep retrying without busy-looping.
    pub fn record_snapshot_error(&self, error: domain::SnapshotError) {
        let now = Instant::now();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.last_error = Some(error);
        guard.first_mutation_at = Some(now);
        guard.last_mutation_at = Some(now);
        drop(guard);
        self.notify.notify_one();
    }

    /// Returns the most recent failed background snapshot, if any.
    pub fn last_error(&self) -> Option<SnapshotError> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.last_error.clone().map(SnapshotError::from)
    }

    fn next_deadline(&self, idle: Duration, max: Duration) -> Option<Instant> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first = guard.first_mutation_at?;
        let last = guard.last_mutation_at?;
        let idle_at = (!idle.is_zero()).then(|| last + idle);
        let max_at = (!max.is_zero()).then(|| first + max);
        match (idle_at, max_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Attempts one automatic snapshot and updates coordinator state and logs.
    pub async fn take_snapshot(&self, store: &Store, reason: &'static str) {
        match store.create_snapshot().await {
            Ok(Some(record)) => {
                self.record_commit_succeeded();
                tracing::info!(
                    commit_id = %record.id,
                    reason,
                    words_added = record.stats.words_added,
                    words_removed = record.stats.words_removed,
                    "recorded automatic workspace snapshot"
                );
            }
            Ok(None) => {
                self.record_commit_succeeded();
            }
            Err(StoreError::UnreadableContent { item_ids }) => {
                tracing::warn!(
                    reason,
                    unreadable_count = item_ids.len(),
                    ?item_ids,
                    "automatic snapshot skipped due to unreadable workspace content"
                );
                self.record_snapshot_error(domain::SnapshotError {
                    code: SnapshotErrorCode::UnreadableContent,
                    at: utc_rfc3339_now(),
                    item_ids,
                });
            }
            Err(error) => {
                tracing::warn!(%error, reason, "automatic snapshot failed");
                self.record_snapshot_error(domain::SnapshotError {
                    code: SnapshotErrorCode::InternalError,
                    at: utc_rfc3339_now(),
                    item_ids: Vec::new(),
                });
            }
        }
    }

    /// Runs the timer-driven background snapshot loop until `shutdown` signals
    /// `true`. Setting both `idle` and `max` to zero disables timer-driven
    /// snapshots cleanly.
    pub async fn run_background_loop(
        self: Arc<Self>,
        store: Store,
        idle: Duration,
        max: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) {
        if idle.is_zero() && max.is_zero() {
            let _ = shutdown.wait_for(|&stopped| stopped).await;
            return;
        }
        loop {
            if *shutdown.borrow() {
                break;
            }
            match self.next_deadline(idle, max) {
                None => {
                    tokio::select! {
                        () = self.notify.notified() => {}
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        self.take_snapshot(&store, "timer").await;
                        continue;
                    }
                    let sleep = tokio::time::sleep(deadline - now);
                    tokio::pin!(sleep);
                    tokio::select! {
                        () = &mut sleep => {
                            self.take_snapshot(&store, "timer").await;
                        }
                        () = self.notify.notified() => {}
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Runs one unconditional automatic snapshot during graceful shutdown
    /// (no-op when unchanged or empty).
    pub async fn run_shutdown_snapshot(&self, store: &Store) {
        self.take_snapshot(store, "shutdown").await;
    }
}

// --- Transport types (ADR 0015) ---

/// Details of the most recent failed background automatic snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotError {
    pub code: ProblemCode,
    /// UTC RFC 3339 timestamp when the failed snapshot ran.
    pub at: String,
    /// Affected document UUIDs for `unreadableContent`, or empty for I/O errors.
    pub item_ids: Vec<String>,
}

impl From<domain::SnapshotError> for SnapshotError {
    fn from(error: domain::SnapshotError) -> Self {
        let code = match error.code {
            SnapshotErrorCode::UnreadableContent => ProblemCode::UnreadableContent,
            SnapshotErrorCode::InternalError => ProblemCode::InternalError,
        };
        Self {
            code,
            at: error.at,
            item_ids: error
                .item_ids
                .into_iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
        }
    }
}

/// Whether a history entry is an explicit writer commit or an automatic snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum CommitKind {
    Commit,
    Snapshot,
}

impl From<domain::CommitKind> for CommitKind {
    fn from(kind: domain::CommitKind) -> Self {
        match kind {
            domain::CommitKind::Commit => Self::Commit,
            domain::CommitKind::Snapshot => Self::Snapshot,
        }
    }
}

impl From<CommitKind> for domain::CommitKind {
    fn from(kind: CommitKind) -> Self {
        match kind {
            CommitKind::Commit => Self::Commit,
            CommitKind::Snapshot => Self::Snapshot,
        }
    }
}

/// Workspace-level word and character delta plus resulting totals for one commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommitDelta {
    pub words_added: u64,
    pub words_removed: u64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub total_words: u64,
    pub total_chars: u64,
}

impl From<domain::CommitDelta> for CommitDelta {
    fn from(delta: domain::CommitDelta) -> Self {
        Self {
            words_added: delta.words_added,
            words_removed: delta.words_removed,
            chars_added: delta.chars_added,
            chars_removed: delta.chars_removed,
            total_words: delta.total_words,
            total_chars: delta.total_chars,
        }
    }
}

/// A recorded commit or automatic snapshot on the linear workspace history chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    /// 64-character lowercase hexadecimal SHA-256 commit identifier.
    pub id: String,
    /// Previous commit identifier, or `null` for the first commit.
    #[schema(required = true)]
    pub parent_id: Option<String>,
    pub kind: CommitKind,
    /// Optional explicit commit message, or `null` for snapshots or untitled commits.
    #[schema(required = true)]
    pub message: Option<String>,
    /// UTC RFC 3339 timestamp with millisecond precision (`YYYY-MM-DDTHH:MM:SS.sssZ`).
    pub created_at: String,
    pub stats: CommitDelta,
}

impl From<domain::CommitRecord> for Commit {
    fn from(rec: domain::CommitRecord) -> Self {
        Self {
            id: rec.id.as_str().to_owned(),
            parent_id: rec.parent_id.map(|id| id.as_str().to_owned()),
            kind: rec.kind.into(),
            message: rec.message.map(CommitMessage::into_string),
            created_at: rec.created_at,
            stats: rec.stats.into(),
        }
    }
}

/// A cursor-paginated page of commits ordered newest-first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommitList {
    pub items: Vec<Commit>,
    /// Opaque filter-bound cursor for the next page, or `null` on the final page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Request body to record an explicit commit.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateCommitRequest {
    /// Optional commit message (1 to 2,000 characters, no surrounding whitespace
    /// or disallowed control characters).
    #[serde(default)]
    #[schema(nullable = false)]
    pub message: Option<String>,
}

/// The complete workspace tree captured by one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommitTree {
    pub commit_id: String,
    pub items: Vec<WorkspaceItem>,
}

/// A document's metadata and exact Markdown content at one commit (never carries `revision`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommitDocument {
    pub id: String,
    pub commit_id: String,
    pub title: String,
    pub language: String,
    pub markdown: String,
}

impl From<domain::CommitDocument> for CommitDocument {
    fn from(doc: domain::CommitDocument) -> Self {
        Self {
            id: doc.id.as_str().to_owned(),
            commit_id: doc.commit_id.as_str().to_owned(),
            title: doc.title.into_string(),
            language: doc.language.as_str().to_owned(),
            markdown: doc.markdown.into_string(),
        }
    }
}

/// Request body to restore the whole workspace or a single item from a commit.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateCommitRestoreRequest {
    /// Optional item UUID to restore; omit to restore the whole workspace.
    #[serde(default)]
    #[schema(nullable = false)]
    pub item_id: Option<String>,
}

/// Outcome of restoring a commit or single item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommitRestoreResult {
    pub restored_commit_id: String,
    /// Pre-restore safety snapshot identifier if the working state was dirty, else `null`.
    #[schema(required = true)]
    pub safety_snapshot_id: Option<String>,
    /// Restored item UUID when a single item was restored, or `null` for whole-workspace restore.
    #[schema(required = true)]
    pub restored_item_id: Option<String>,
}

impl From<domain::RestoreOutcome> for CommitRestoreResult {
    fn from(outcome: domain::RestoreOutcome) -> Self {
        Self {
            restored_commit_id: outcome.restored_commit_id.as_str().to_owned(),
            safety_snapshot_id: outcome.safety_snapshot_id.map(|id| id.as_str().to_owned()),
            restored_item_id: outcome.restored_item_id.map(|id| id.as_str().to_owned()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListCommitsParams {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub kind: Option<CommitKind>,
    pub item_id: Option<String>,
}

fn parse_commit_path_id(raw: &str) -> Result<CommitId, Problem> {
    CommitId::parse(raw).map_err(|_| Problem::from(StoreError::NotFound))
}

fn parse_doc_path_id(raw: &str) -> Result<ItemId, Problem> {
    ItemId::parse(raw).map_err(|_| Problem::from(StoreError::NotFound))
}

// --- HTTP Handlers ---

/// List commits newest-first with filter-bound opaque cursor pagination.
#[utoipa::path(
    get,
    path = "/commits",
    operation_id = "listCommits",
    tag = "commits",
    params(
        ("cursor" = Option<String>, Query, description = "Opaque filter-bound cursor from a previous page."),
        ("limit" = Option<u32>, Query, description = "Page size from 1 to 100 (default 50)."),
        ("kind" = Option<CommitKind>, Query, description = "Filter to explicit commits (`commit`) or automatic snapshots (`snapshot`)."),
        ("itemId" = Option<String>, Query, description = "Filter to commits where this folder or document changed.")
    ),
    responses(
        (status = 200, description = "Commits ordered newest-first.", body = CommitList),
        (
            status = 400,
            description = "A query parameter, cursor, or page limit is invalid.",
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
pub(crate) async fn list_commits(
    State(store): State<Store>,
    Query(params): Query<ListCommitsParams>,
) -> Result<Json<CommitList>, Problem> {
    let item_id = match params.item_id.as_deref() {
        Some(raw) => Some(ItemId::parse(raw).map_err(|_| {
            Problem::new(
                ProblemCode::MalformedRequest,
                "The itemId query parameter is invalid.",
            )
        })?),
        None => None,
    };
    let page = store
        .list_commits(CommitListQuery {
            cursor: params.cursor,
            limit: params.limit,
            kind: params.kind.map(Into::into),
            item_id,
        })
        .await?;
    Ok(Json(CommitList {
        items: page.items.into_iter().map(Commit::from).collect(),
        next_cursor: page.next_cursor,
    }))
}

/// Record an explicit commit over the current workspace state.
#[utoipa::path(
    post,
    path = "/commits",
    operation_id = "createCommit",
    tag = "commits",
    request_body = CreateCommitRequest,
    responses(
        (
            status = 201,
            description = "Recorded the explicit commit.",
            body = Commit,
            headers(("Location" = String, description = "The path of the new commit."))
        ),
        (
            status = 409,
            description = "Nothing changed since the last explicit commit (`conflict`), or a workspace document cannot be read (`unreadableContent`).",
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
pub(crate) async fn create_commit(
    State(store): State<Store>,
    State(snapshots): State<SnapshotTracker>,
    Json(body): Json<CreateCommitRequest>,
) -> Result<Response, Problem> {
    let message = match body.message {
        Some(raw) => {
            Some(CommitMessage::parse(raw).map_err(|violation| Problem::violations([violation]))?)
        }
        None => None,
    };
    let record = store.create_commit(message).await?;
    snapshots.record_commit_succeeded();
    let location = format!("/api/v1/commits/{}", record.id);
    let commit = Commit::from(record);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(commit),
    )
        .into_response())
}

/// Read one commit record.
#[utoipa::path(
    get,
    path = "/commits/{commitId}",
    operation_id = "getCommit",
    tag = "commits",
    params(("commitId" = String, Path, description = "64-character lowercase SHA-256 commit identifier.")),
    responses(
        (status = 200, description = "The commit record.", body = Commit),
        (
            status = 404,
            description = "No commit has the identifier.",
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
pub(crate) async fn get_commit(
    State(store): State<Store>,
    Path(commit_id): Path<String>,
) -> Result<Json<Commit>, Problem> {
    let id = parse_commit_path_id(&commit_id)?;
    let record = store.commit(id).await?;
    Ok(Json(record.into()))
}

/// Read a commit's full workspace tree in pre-order.
#[utoipa::path(
    get,
    path = "/commits/{commitId}/tree",
    operation_id = "getCommitTree",
    tag = "commits",
    params(("commitId" = String, Path, description = "64-character lowercase SHA-256 commit identifier.")),
    responses(
        (status = 200, description = "The workspace tree at the commit.", body = CommitTree),
        (
            status = 404,
            description = "No commit has the identifier.",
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
pub(crate) async fn get_commit_tree(
    State(store): State<Store>,
    Path(commit_id): Path<String>,
) -> Result<Json<CommitTree>, Problem> {
    let id = parse_commit_path_id(&commit_id)?;
    let items = store.commit_tree(id.clone()).await?;
    Ok(Json(CommitTree {
        commit_id: id.as_str().to_owned(),
        items: items.into_iter().map(WorkspaceItem::from).collect(),
    }))
}

/// Read one document's metadata and Markdown content at a commit.
#[utoipa::path(
    get,
    path = "/commits/{commitId}/documents/{documentId}",
    operation_id = "getCommitDocument",
    tag = "commits",
    params(
        ("commitId" = String, Path, description = "64-character lowercase SHA-256 commit identifier."),
        ("documentId" = String, Path, description = "The document's UUID.")
    ),
    responses(
        (status = 200, description = "The document at the commit.", body = CommitDocument),
        (
            status = 404,
            description = "No commit or document at that commit has the identifier.",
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
pub(crate) async fn get_commit_document(
    State(store): State<Store>,
    Path((commit_id, document_id)): Path<(String, String)>,
) -> Result<Json<CommitDocument>, Problem> {
    let cid = parse_commit_path_id(&commit_id)?;
    let did = parse_doc_path_id(&document_id)?;
    let doc = store.commit_document(cid, did).await?;
    Ok(Json(doc.into()))
}

/// Restore the whole workspace or one item from a commit.
#[utoipa::path(
    post,
    path = "/commits/{commitId}/restores",
    operation_id = "createCommitRestore",
    tag = "commits",
    params(("commitId" = String, Path, description = "64-character lowercase SHA-256 commit identifier.")),
    request_body = CreateCommitRestoreRequest,
    responses(
        (status = 200, description = "Restored the workspace or item.", body = CommitRestoreResult),
        (
            status = 404,
            description = "The commit or requested item in that commit does not exist.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 409,
            description = "Target is an existing folder or wrong kind, or a removed folder contains untracked entries.",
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
pub(crate) async fn create_commit_restore(
    State(store): State<Store>,
    State(snapshots): State<SnapshotTracker>,
    Path(commit_id): Path<String>,
    Json(body): Json<CreateCommitRestoreRequest>,
) -> Result<Json<CommitRestoreResult>, Problem> {
    let cid = parse_commit_path_id(&commit_id)?;
    let item_id = match body.item_id.as_deref() {
        Some(raw) => Some(ItemId::parse(raw).map_err(|_| {
            Problem::validation_failed(vec![ProblemFieldError {
                pointer: "/itemId".to_owned(),
                detail: "Must be a lowercase hyphenated UUID.".to_owned(),
            }])
        })?),
        None => None,
    };
    let outcome = store.restore_commit(cid, item_id).await?;
    if outcome.safety_snapshot_id.is_some() {
        snapshots.record_commit_succeeded();
    }
    snapshots.record_mutation();
    Ok(Json(outcome.into()))
}
