//! The storage interfaces of ADR 0006, ADR 0014, and ADR 0015, the shared
//! revision, snapshot, quote, and canonical-history helpers every backend
//! shares, backend-agnostic workspace copy, conformance suites, and
//! feature-gated test-support fakes.
//!
//! No type here comes from axum, Tower, or utoipa, and nothing logs a path
//! inside the workspace, a title, or content.

#[cfg(any(test, feature = "conformance"))]
pub mod agent_conformance;
#[cfg(any(test, feature = "conformance"))]
pub mod conformance;
pub mod copy;
mod error;
pub mod history;
mod revision;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use std::future::Future;
use std::pin::Pin;

use writer_domain::{
    AbStats, ActivityDump, ActivityRecord, AgentSettings, AgentStateDump, ArtifactEntryId,
    ArtifactEntryRef, ArtifactKind, ArtifactOverlays, ArtifactOverride, ArtifactSlice,
    ArtifactSuppression, AuditRecord, BookScopeChange, CommitDocument, CommitId, CommitListQuery,
    CommitMessage, CommitRecord, CommitStats, CreatedDismissal, CreatedThread, DailyActivity,
    Dismissal, DismissalId, Document, DocumentContent, DocumentFindings, Finding,
    FindingFallbackPrompts, FindingId, FindingsUpdate, HistoryDump, Item, ItemId, ItemKind,
    Language, LocalDate, Markdown, NewAbOutcome, NewDismissal, NewItem, NewThread, NewTurn,
    OpenThreadState, Page, PageQuery, Placement, ProgressQuery, ProgressReport, RecordedActivity,
    RestoreOutcome, ReviewedPassageHash, Revision, SnapshotError, SnapshotId, SuggestionOutcome,
    TextSnapshot, Thread, ThreadId, ThreadListQuery, ThreadSummary, Title, Turn, TurnAudit,
    TurnCompletion, TurnId, WorkspaceHistoryStatus, WorkspaceImportItem, WorkspaceItem,
};

pub use copy::{CopyError, CopyOptions, CopyReport, copy_workspace};
pub use error::{Cause, InternalError, Operation, StoreError, Unreadable};
pub use history::{
    blob_hash_of, canonical_commit_json, canonical_tree_json, commit_id_of, tree_hash_of,
};
pub use revision::{artifact_entry_id_of, quote_sha256_of, revision_of, snapshot_id_of};

/// A boxed future, so [`WorkspaceStore`] and [`AgentStore`] are object-safe.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// Whether a create made a new item, for 201, or found it, for 200.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Created {
    New(Item),
    Existing(Item),
}

impl Created {
    pub fn item(&self) -> &Item {
        match self {
            Self::New(item) | Self::Existing(item) => item,
        }
    }

    pub fn into_item(self) -> Item {
        match self {
            Self::New(item) | Self::Existing(item) => item,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self, Self::New(_))
    }
}

/// One method per ADR 0005 operation. Every backend applies
/// `writer-domain`'s checks to its current tree in the same serialized step
/// as the write, and passes the conformance suite.
pub trait WorkspaceStore: Send + Sync {
    /// The whole tree in pre-order.
    fn workspace(&self) -> StoreFuture<'_, Vec<WorkspaceItem>>;

    /// A folder or document; a document carries its current revision.
    fn item(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, Item>;

    /// A document's content and revision.
    fn content(&self, id: ItemId) -> StoreFuture<'_, DocumentContent>;

    /// Creates an item, or returns the existing item of the same kind with
    /// the identifier unchanged.
    fn create(&self, item: NewItem) -> StoreFuture<'_, Created>;

    /// Changes an item's title, keeping its identifier and revision.
    fn rename(&self, id: ItemId, kind: ItemKind, title: Title) -> StoreFuture<'_, Item>;

    /// Moves or reorders an item with its subtree.
    fn place(&self, id: ItemId, kind: ItemKind, to: Placement) -> StoreFuture<'_, Item>;

    /// Replaces a document's content under ADR 0005's stale-write rule:
    /// identical content returns the current revision, a matching base
    /// replaces the content, and anything else is a conflict that changes
    /// nothing.
    fn replace_content(
        &self,
        id: ItemId,
        markdown: Markdown,
        base: Revision,
    ) -> StoreFuture<'_, Document>;

    /// Changes a document's language, leaving its content and revision
    /// unchanged.
    fn replace_language(&self, id: ItemId, language: Language) -> StoreFuture<'_, Document>;

    /// Permanently deletes an item with its subtree.
    fn delete(&self, id: ItemId, kind: ItemKind) -> StoreFuture<'_, ()>;

    /// Bulk-imports a whole workspace state in pre-order into an empty store,
    /// preserving identifiers, titles, languages, sibling order, and content
    /// (ADR 0006). Fails with [`writer_domain::Conflict::NonEmptyDestination`]
    /// if the store already holds items.
    fn import_workspace(&self, items: Vec<WorkspaceImportItem>) -> StoreFuture<'_, ()>;

    // --- Change control and version history (ADR 0015) ---

    /// Reads the whole workspace tree together with its history status
    /// (`headCommitId`, `latestManualCommitId`, `hasUncommittedChanges`) in one
    /// consistent step.
    fn workspace_with_history(
        &self,
    ) -> StoreFuture<'_, (Vec<WorkspaceItem>, WorkspaceHistoryStatus)>;

    /// Records an explicit writer commit (`kind = commit`) over the current
    /// working tree, computing and storing sparse per-commit stats.
    fn create_commit(&self, message: Option<CommitMessage>) -> StoreFuture<'_, CommitRecord>;

    /// Records an automatic snapshot (`kind = snapshot`) when the working tree
    /// differs from `HEAD.tree` (or is non-empty with no prior history);
    /// returns `None` when unchanged or empty with no history.
    fn create_snapshot(&self) -> StoreFuture<'_, Option<CommitRecord>>;

    /// Lists commits newest-first with filter-bound opaque cursor pagination.
    fn list_commits(&self, query: CommitListQuery) -> StoreFuture<'_, Page<CommitRecord>>;

    /// Reads one commit record by its 64-hex identifier.
    fn commit(&self, id: CommitId) -> StoreFuture<'_, CommitRecord>;

    /// Reads a commit's full workspace tree in pre-order.
    fn commit_tree(&self, id: CommitId) -> StoreFuture<'_, Vec<WorkspaceItem>>;

    /// Reads one document's metadata and Markdown content at a commit.
    fn commit_document(
        &self,
        commit_id: CommitId,
        doc_id: ItemId,
    ) -> StoreFuture<'_, CommitDocument>;

    /// Reads the stored sparse progress statistics for a commit.
    fn commit_stats(&self, id: CommitId) -> StoreFuture<'_, CommitStats>;

    /// Computes writing progress over stored sparse per-commit stats, recomputing
    /// missing or outdated stats on demand (ADR 0015).
    fn progress(&self, query: ProgressQuery) -> StoreFuture<'_, ProgressReport>;

    /// Restores the whole workspace (`item_id = None`) or one item from
    /// `commit_id`, taking a pre-restore safety snapshot first when dirty.
    fn restore_commit(
        &self,
        commit_id: CommitId,
        item_id: Option<ItemId>,
    ) -> StoreFuture<'_, RestoreOutcome>;

    /// Exports the entire reachable commit history in topological (root-to-HEAD)
    /// order for cross-backend migration.
    fn export_history(&self) -> StoreFuture<'_, HistoryDump>;

    /// Bulk-imports exported commit history into a store with no prior history.
    fn import_history(&self, dump: HistoryDump) -> StoreFuture<'_, ()>;

    // --- Live writing activity (ADR 0005, ADR 0006, ADR 0015) ---

    /// Atomically records one validated activity increment, crediting the
    /// document's lifetime active writing seconds and the local calendar day's
    /// workspace totals exactly once on retry. Never modifies `.md` files,
    /// `revision`, `hasUncommittedChanges`, or commit history.
    fn record_activity(&self, record: ActivityRecord) -> StoreFuture<'_, RecordedActivity>;

    /// Reads workspace-wide gross words written and active writing seconds for
    /// one local calendar day.
    fn daily_activity(&self, date: LocalDate) -> StoreFuture<'_, DailyActivity>;

    /// Exports all stored writing activity metadata for cross-backend copy.
    fn export_activity(&self) -> StoreFuture<'_, ActivityDump>;

    /// Bulk-imports exported writing activity metadata into a store with no
    /// prior activity.
    fn import_activity(&self, dump: ActivityDump) -> StoreFuture<'_, ()>;
}

/// Object-safe async persistence interface for ADR 0014 agent conversations,
/// immutable content-addressed snapshots, audit records, workspace deletion
/// coordination, and backend-agnostic copy/migration.
pub trait AgentStore: Send + Sync {
    // Content-addressed immutable snapshots
    fn put_snapshot(&self, content: Markdown) -> StoreFuture<'_, TextSnapshot>;
    fn get_snapshot(&self, id: &SnapshotId) -> StoreFuture<'_, TextSnapshot>;

    // Chat threads, turns, unread state, audit, and permanent deletion with GC
    fn list_threads(&self, query: ThreadListQuery) -> StoreFuture<'_, Page<ThreadSummary>>;
    fn create_thread(&self, thread: NewThread) -> StoreFuture<'_, CreatedThread>;
    fn get_thread(&self, id: ThreadId) -> StoreFuture<'_, Thread>;
    fn list_turns(&self, id: ThreadId, page: PageQuery) -> StoreFuture<'_, Page<Turn>>;
    fn begin_turn(&self, turn: NewTurn) -> StoreFuture<'_, Turn>;
    fn finish_turn(&self, update: TurnCompletion) -> StoreFuture<'_, Turn>;
    fn mark_thread_read(&self, id: ThreadId, read: bool) -> StoreFuture<'_, Thread>;
    fn thread_audit(&self, id: ThreadId) -> StoreFuture<'_, Vec<TurnAudit>>;
    fn delete_thread(&self, id: ThreadId) -> StoreFuture<'_, ()>;

    // Background findings, dismissals, reviewed-passage hashes, and settings
    fn list_document_findings(&self, document_id: ItemId) -> StoreFuture<'_, DocumentFindings>;
    fn replace_document_findings(&self, update: FindingsUpdate) -> StoreFuture<'_, Vec<Finding>>;
    fn finding_audit(&self, id: FindingId) -> StoreFuture<'_, AuditRecord>;
    fn delete_finding(&self, id: FindingId) -> StoreFuture<'_, ()>;
    fn list_dismissals(&self, document_id: ItemId) -> StoreFuture<'_, Vec<Dismissal>>;
    fn create_dismissal(&self, dismissal: NewDismissal) -> StoreFuture<'_, CreatedDismissal>;
    fn delete_dismissal(&self, document_id: ItemId, id: DismissalId) -> StoreFuture<'_, ()>;
    fn reviewed_hashes(&self, document_id: ItemId) -> StoreFuture<'_, Vec<ReviewedPassageHash>>;
    fn record_reviewed_hashes(
        &self,
        document_id: ItemId,
        hashes: Vec<ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> StoreFuture<'_, ()>;
    fn get_settings(&self) -> StoreFuture<'_, AgentSettings>;
    fn replace_settings(&self, settings: AgentSettings) -> StoreFuture<'_, AgentSettings>;
    fn get_ab_stats(&self) -> StoreFuture<'_, AbStats>;
    fn record_ab_outcome(&self, outcome: NewAbOutcome) -> StoreFuture<'_, AbStats>;
    fn record_finding_acted(
        &self,
        finding_id: FindingId,
        fallback_prompts: FindingFallbackPrompts,
    ) -> StoreFuture<'_, AbStats>;
    fn record_turn_suggestion_outcome(
        &self,
        thread_id: ThreadId,
        turn_id: TurnId,
        outcome: SuggestionOutcome,
        fallback_prompt: Option<(String, String)>,
    ) -> StoreFuture<'_, AbStats>;

    // Book-scoped living artifacts and writer overlays (ADR 0014)
    fn list_artifact_book_roots(&self) -> StoreFuture<'_, Vec<ItemId>>;
    fn list_artifact_slices(
        &self,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> StoreFuture<'_, Vec<ArtifactSlice>>;
    fn replace_artifact_slice(&self, slice: ArtifactSlice) -> StoreFuture<'_, ()>;
    fn list_artifact_overlays(&self, book_root_id: ItemId) -> StoreFuture<'_, ArtifactOverlays>;
    fn resolve_artifact_entry(
        &self,
        entry_id: &ArtifactEntryId,
    ) -> StoreFuture<'_, ArtifactEntryRef>;
    fn replace_artifact_override(&self, entry: ArtifactOverride) -> StoreFuture<'_, ()>;
    fn delete_artifact_override(&self, entry_id: &ArtifactEntryId) -> StoreFuture<'_, ()>;
    fn suppress_artifact_entry(&self, suppression: ArtifactSuppression) -> StoreFuture<'_, ()>;
    fn replace_open_thread_state(&self, state: OpenThreadState) -> StoreFuture<'_, ()>;

    // Workspace lifecycle coordination and backend-agnostic copy/migration
    fn on_items_moved(
        &self,
        moves: &[BookScopeChange],
        retired_book_roots: &[ItemId],
    ) -> StoreFuture<'_, ()>;
    fn on_documents_deleted(
        &self,
        document_ids: &[ItemId],
        deleted_book_roots: &[ItemId],
    ) -> StoreFuture<'_, ()>;
    fn export_agent_state(&self) -> StoreFuture<'_, AgentStateDump>;
    fn import_agent_state(&self, dump: AgentStateDump) -> StoreFuture<'_, ()>;
}

/// Narrow contract for notifying automatic snapshot timers of workspace
/// mutations and explicit commits, and reading the most recent background
/// snapshot error for `Workspace.lastSnapshotError` (ADR 0015).
pub trait SnapshotTracker: Send + Sync {
    /// Records a workspace mutation (`create`, `rename`, `place`,
    /// `replace_content`, `replace_language`, `delete`, or `restore`).
    fn record_mutation(&self);

    /// Clears pending timers and `lastSnapshotError` after an explicit commit
    /// or automatic snapshot succeeds.
    fn record_commit_succeeded(&self);

    /// Returns the most recent failed background automatic snapshot, if any.
    fn last_error(&self) -> Option<SnapshotError>;
}

/// Trivial null-object [`SnapshotTracker`] carrying no timers or I/O, so
/// `writer-api` and unit tests avoid depending on `writer-snapshots`.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSnapshotTracker;

impl SnapshotTracker for NoopSnapshotTracker {
    fn record_mutation(&self) {}

    fn record_commit_succeeded(&self) {}

    fn last_error(&self) -> Option<SnapshotError> {
        None
    }
}
