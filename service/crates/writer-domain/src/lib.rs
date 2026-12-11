//! The workspace model of ADR 0005: identifiers, titles, content, revisions,
//! the limits, and a tree that validates every operation against them.
//!
//! The crate performs no I/O and depends on no framework, so its rules are
//! tested without a runtime. Storage backends apply [`Tree`]'s checks in the
//! same serialized step as their writes.

mod activity;
mod agent;
mod error;
mod history;
mod item;
mod tree;
mod values;

#[cfg(test)]
mod tests;

pub use activity::{
    ActivityDump, ActivityId, ActivityRecord, DailyActivity, DailyActivityDump,
    DocumentActivityDump, LocalDate, MAX_ACTIVITY_SECONDS_PER_RECORD,
    MAX_ACTIVITY_WORDS_PER_RECORD, RecordedActivity,
};

pub use agent::{
    AbLatencyTotals, AbMatchupStats, AbOutcome, AbStats, AbTrialConfig, AbTrialEndedReason,
    AbTrialMode, AbTrialVariation, AbVariant, AbVariantStats, AgentSettings, AgentStateDump,
    ArtifactCitation, ArtifactEntry, ArtifactEntryId, ArtifactEntryRef, ArtifactKind,
    ArtifactOverlays, ArtifactOverride, ArtifactProvenance, ArtifactSlice, ArtifactSliceEntry,
    ArtifactSuppression, AuditErrorCode, AuditOutcome, AuditRecord, BackgroundAgent, BlockKind,
    BookArtifactsDump, BookScopeChange, CURRENT_CLOUD_DISCLOSURE_VERSION, CloudConsent,
    CreatedDismissal, CreatedThread, CursorError, DEFAULT_PAGE_LIMIT, Dismissal, DismissalId,
    DocumentFindings, DocumentFindingsDump, Finding, FindingCategory, FindingFallbackPrompts,
    FindingId, FindingImplicitOutcome, FindingOutcomeStats, FindingPassage, FindingWithAudit,
    FindingsUpdate, LEGACY_DEFAULT_PROVIDER, MAX_MESSAGE_BYTES, MAX_PAGE_LIMIT, ModelLocality,
    NewAbOutcome, NewDismissal, NewThread, NewTurn, OpenThreadState, OpenThreadStatus, Page,
    PageQuery, PinnedFinding, PinnedPassage, ReadSource, ReadSourceKind, ReaderReaction,
    ReadingScope, ReplyMetrics, ReviewedPassageHash, SnapshotId, SuggestionOutcome,
    SuggestionOutcomeStats, SuppressedCitation, TextSnapshot, Thread, ThreadCursor, ThreadDump,
    ThreadId, ThreadListQuery, ThreadSummary, TriggerKind, Turn, TurnAddedDocument, TurnAudit,
    TurnCompletion, TurnCursor, TurnId, TurnInitiator, TurnSelection, TurnStatus, TurnWithAudit,
    WhatItRead, artifact_entry_id_preimage, book_root_map, count_words, daily_writer_run_id,
    derive_thread_title, format_utc_rfc3339, resolve_book_root_id, resolve_page_limit,
    utc_date_now, utc_rfc3339_now,
};
pub use error::{Conflict, DomainError, Violation};
pub use history::{
    BlobHash, CommitCursor, CommitDelta, CommitDocument, CommitId, CommitKind, CommitListQuery,
    CommitMessage, CommitRecord, CommitStats, DEFAULT_PROGRESS_DAYS, HistoryBlobDump,
    HistoryCommitDump, HistoryDump, HistoryTree, HistoryTreeDump, HistoryTreeEntry,
    ItemCommitStats, ItemProgressStats, MAX_COMMIT_MESSAGE_CHARS, MAX_PROGRESS_COMMITS,
    MAX_PROGRESS_DAYS, MAX_TZ_OFFSET_MIN, MIN_TZ_OFFSET_MIN, ProgressBucket, ProgressCommitInput,
    ProgressGroupBy, ProgressItemMeta, ProgressQuery, ProgressQueryError, ProgressReport,
    ProgressTotals, ProseCounts, ProseDiff, RestoreOutcome, STATS_VERSION, SnapshotError,
    SnapshotErrorCode, TreeHash, WorkspaceHistoryStatus, build_progress_report,
    compute_commit_stats, count_markdown_prose, diff_markdown_prose, diff_prose_tokens,
    extract_markdown_prose_tokens, format_calendar_date, format_utc_rfc3339_millis,
    local_day_end_utc_ms, local_day_from_utc_ms, local_day_start_utc_ms, next_commit_timestamp,
    parse_calendar_date, parse_utc_rfc3339_millis, parse_utc_rfc3339_timestamp,
    resolve_progress_query, strip_frontmatter, utc_now_millis,
};
pub use item::{
    Document, DocumentContent, Folder, Item, ItemKind, NewItem, Placement, WorkspaceImportItem,
    WorkspaceItem,
};
pub use tree::{CreateCheck, Node, PlaceCheck, Position, Tree};
pub use values::{InvalidId, ItemId, Language, Markdown, Revision, Title};

/// The most items the workspace holds.
pub const MAX_ITEMS: usize = 10_000;
/// The deepest an item may be; a top-level item is at depth 1.
pub const MAX_DEPTH: usize = 16;
/// The most Unicode scalar values in a title.
pub const MAX_TITLE_CHARS: usize = 200;
/// The most UTF-8 bytes in a document's content.
pub const MAX_CONTENT_BYTES: usize = 1_048_576;
