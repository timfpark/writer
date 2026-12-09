use std::fmt;
use std::io;

use writer_domain::{Conflict, CursorError, DomainError, ItemId, ProgressQueryError, Violation};

/// One variant per outcome; `writer-api` maps each to an ADR 0004 problem
/// code. Nothing here holds a path, a title, or content, so every variant is
/// safe to log.
#[derive(Debug)]
pub enum StoreError {
    /// No item of the requested kind has the identifier.
    NotFound,
    /// A stale base revision, a missing parent or sibling, a cycle, an active
    /// stream, or an identifier of the other kind.
    Conflict(Conflict),
    /// A `writer-domain` rule is broken.
    Invalid(Violation),
    /// A cursor or page limit parameter could not be parsed or did not match.
    InvalidCursor(CursorError),
    /// A progress query parameter or range bound is invalid.
    InvalidProgressQuery(ProgressQueryError),
    /// Stored content cannot be served.
    Unreadable { id: ItemId, reason: Unreadable },
    /// One or more working documents violate ADR 0005's content rules, blocking a commit or snapshot.
    UnreadableContent { item_ids: Vec<ItemId> },
    /// An I/O or other failure of the backend.
    Internal(InternalError),
}

impl StoreError {
    pub fn internal(operation: Operation, id: Option<&str>, cause: Cause) -> Self {
        Self::Internal(InternalError {
            operation,
            id: id.map(str::to_owned),
            cause,
        })
    }

    pub fn database(operation: Operation, id: Option<&str>, code: Option<String>) -> Self {
        Self::internal(operation, id, Cause::Database(code))
    }

    pub fn io(operation: Operation, id: Option<&str>, error: &io::Error) -> Self {
        Self::internal(operation, id, Cause::Io(error.kind()))
    }
}

impl From<DomainError> for StoreError {
    fn from(error: DomainError) -> Self {
        match error {
            DomainError::NotFound => Self::NotFound,
            DomainError::Conflict(conflict) => Self::Conflict(conflict),
            DomainError::Invalid(violation) => Self::Invalid(violation),
        }
    }
}

impl From<CursorError> for StoreError {
    fn from(error: CursorError) -> Self {
        Self::InvalidCursor(error)
    }
}

impl From<ProgressQueryError> for StoreError {
    fn from(error: ProgressQueryError) -> Self {
        Self::InvalidProgressQuery(error)
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Conflict(conflict) => write!(f, "conflict: {conflict:?}"),
            Self::Invalid(violation) => write!(f, "invalid: {violation:?}"),
            Self::InvalidCursor(error) => write!(f, "invalid cursor or limit: {error:?}"),
            Self::InvalidProgressQuery(error) => write!(f, "invalid progress query: {error}"),
            Self::Unreadable { id, reason } => write!(f, "document {id} is unreadable: {reason}"),
            Self::UnreadableContent { item_ids } => {
                write!(f, "unreadable content in {} document(s)", item_ids.len())
            }
            Self::Internal(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StoreError {}

/// Why stored content cannot be served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    TooLarge,
    NotUtf8,
    ContainsNul,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLarge => "content exceeds 1 MiB",
            Self::NotUtf8 => "content is not UTF-8",
            Self::ContainsNul => "content contains U+0000",
        })
    }
}

/// The operation, opaque identifier, and cause of an internal failure, for the
/// log.
#[derive(Debug)]
pub struct InternalError {
    pub operation: Operation,
    pub id: Option<String>,
    pub cause: Cause,
}

impl fmt::Display for InternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} failed", self.operation)?;
        if let Some(id) = &self.id {
            write!(f, " for id {id}")?;
        }
        match &self.cause {
            Cause::Io(kind) => write!(f, ": I/O error: {kind}"),
            Cause::Database(Some(code)) => write!(f, ": database error (code {code})"),
            Cause::Database(None) => f.write_str(": database error"),
            Cause::Task => f.write_str(": the storage task stopped unexpectedly"),
            Cause::Unstable => f.write_str(": the file kept changing while it was read"),
            Cause::Corrupt => f.write_str(": stored metadata could not be decoded"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Operation {
    Workspace,
    Item,
    Content,
    Create,
    Rename,
    Place,
    ReplaceContent,
    ReplaceLanguage,
    Delete,
    ImportWorkspace,
    WorkspaceWithHistory,
    CreateCommit,
    CreateSnapshot,
    ListCommits,
    GetCommit,
    GetCommitTree,
    GetCommitDocument,
    GetCommitStats,
    GetProgress,
    RestoreCommit,
    ExportHistory,
    ImportHistory,
    RecordActivity,
    DailyActivity,
    ExportActivity,
    ImportActivity,
    PutSnapshot,
    GetSnapshot,
    ListThreads,
    CreateThread,
    GetThread,
    ListTurns,
    BeginTurn,
    FinishTurn,
    MarkThreadRead,
    ThreadAudit,
    DeleteThread,
    OnDocumentsDeleted,
    ExportAgentState,
    ImportAgentState,
    ListDocumentFindings,
    ReplaceDocumentFindings,
    FindingAudit,
    DeleteFinding,
    ListDismissals,
    CreateDismissal,
    DeleteDismissal,
    ReviewedHashes,
    RecordReviewedHashes,
    GetSettings,
    ReplaceSettings,
    GetAbStats,
    RecordAbOutcome,
    RecordFindingActed,
    RecordTurnSuggestionOutcome,
    ListArtifactSlices,
    ListArtifactBookRoots,
    ReplaceArtifactSlice,
    ListArtifactOverlays,
    ResolveArtifactEntry,
    ReplaceArtifactOverride,
    DeleteArtifactOverride,
    SuppressArtifactEntry,
    ReplaceOpenThreadState,
    OnItemsMoved,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A failed file system call, by error kind only.
    Io(io::ErrorKind),
    /// A failed database call, by database error code only (never the message).
    Database(Option<String>),
    /// The blocking task panicked or was cancelled.
    Task,
    /// Another program kept writing a file while it was being read.
    Unstable,
    /// Stored metadata could not be parsed.
    Corrupt,
}
