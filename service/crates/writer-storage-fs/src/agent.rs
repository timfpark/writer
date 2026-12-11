//! Plain atomic filesystem persistence for ADR 0014 agent conversations,
//! content-addressed SHA-256 text snapshots, and audit records under
//! `<data>/workspace/.writer/agent/`.
//!
//! Shares `.writer/lock` and `.writer/tmp/` atomic writes with the workspace
//! backend. Never logs prose, titles, messages, or snapshot text.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use writer_domain::{
    AbLatencyTotals, AbMatchupStats, AbOutcome, AbStats, AbTrialConfig, AbTrialEndedReason,
    AbTrialMode, AbVariant, AbVariantStats, AgentSettings, AgentStateDump, ArtifactCitation,
    ArtifactEntryId, ArtifactEntryRef, ArtifactKind, ArtifactOverlays, ArtifactOverride,
    ArtifactSlice, ArtifactSliceEntry, ArtifactSuppression, AuditErrorCode, AuditOutcome,
    AuditRecord, BackgroundAgent, BlockKind, BookArtifactsDump, BookScopeChange, CloudConsent,
    Conflict, CreatedDismissal, CreatedThread, Dismissal, DismissalId, DocumentFindings,
    DocumentFindingsDump, Finding, FindingCategory, FindingFallbackPrompts, FindingId,
    FindingOutcomeStats, FindingPassage, FindingWithAudit, FindingsUpdate, ItemId,
    LEGACY_DEFAULT_PROVIDER, Markdown, ModelLocality, NewAbOutcome, NewDismissal, NewThread,
    NewTurn, OpenThreadState, OpenThreadStatus, Page, PageQuery, PinnedFinding, PinnedPassage,
    ReadSource, ReadSourceKind, ReadingScope, ReplyMetrics, ReviewedPassageHash, SnapshotId,
    SuggestionOutcome, SuggestionOutcomeStats, SuppressedCitation, TextSnapshot, Thread,
    ThreadCursor, ThreadDump, ThreadId, ThreadListQuery, ThreadSummary, Title, TriggerKind, Turn,
    TurnAddedDocument, TurnAudit, TurnCompletion, TurnCursor, TurnId, TurnInitiator, TurnSelection,
    TurnStatus, TurnWithAudit, WhatItRead, count_words, resolve_page_limit, utc_rfc3339_now,
};

use super::disk::{self, Disk, ReadFailure, sync_dir};
use crate::OpenError;
use writer_storage::{
    Cause, Operation, StoreError, artifact_entry_id_of, quote_sha256_of, snapshot_id_of,
};

const AGENT_FORMAT: u64 = 1;
const FORMAT_FILE: &str = "format.json";
const SETTINGS_FILE: &str = "settings.json";
const AB_STATS_FILE: &str = "ab-stats.json";
const SNAPSHOTS_DIR: &str = "snapshots";
const REFS_FILE: &str = "refs.json";
const THREADS_DIR: &str = "threads";
const THREADS_INDEX_FILE: &str = "index.json";
const FINDINGS_DIR: &str = "findings";
const ARTIFACTS_DIR: &str = "artifacts";
const ARTIFACT_SLICES_DIR: &str = "slices";
const ARTIFACT_OVERRIDES_FILE: &str = "overrides.json";

pub(crate) struct AgentState {
    disk: Disk,
    /// In-memory mirror of `threads/index.json`, keyed by thread id.
    threads: BTreeMap<ThreadId, ThreadSummary>,
    /// In-memory index from finding id to owning document ids (a continuity or
    /// deterministic finding id can exist under multiple documents).
    finding_docs: BTreeMap<FindingId, BTreeSet<ItemId>>,
    /// In-memory index from opaque SHA-256 `entry_id` to `(book_root_id, artifact_kind, entry_key)`.
    entry_refs: BTreeMap<ArtifactEntryId, ArtifactEntryRef>,
    /// In-memory mirror of `settings.json`.
    settings: AgentSettings,
    /// In-memory mirror of zero-prose `ab-stats.json`.
    ab_stats: AbStats,
    /// In-memory mirror of `snapshots/refs.json`, keyed by snapshot id.
    refs: BTreeMap<SnapshotId, SnapshotRefEntry>,
    /// Last emitted timestamp so rapid writes stay strictly monotonic.
    last_ts: String,
}

#[derive(Serialize, Deserialize)]
struct FormatFile {
    format: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotRefEntry {
    created_at: String,
    word_count: u32,
    byte_length: u32,
    owners: BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotRefsFile {
    snapshots: BTreeMap<String, SnapshotRefEntry>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadsIndexFile {
    threads: Vec<StoredThreadSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredThreadFile {
    thread: StoredThreadSummary,
    turns: Vec<StoredTurn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredThreadSummary {
    id: String,
    document_id: String,
    document_title: String,
    document_deleted: bool,
    finding_id: Option<String>,
    pinned_finding: Option<StoredPinnedFinding>,
    title: String,
    unread: bool,
    streaming: bool,
    last_turn_document_snapshot_id: Option<String>,
    last_turn_draft_snapshot_id: Option<String>,
    turn_count: u32,
    created_at: String,
    last_activity_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPinnedPassage {
    document_id: String,
    content_hash: String,
    block_kind: String,
    quote: String,
    snapshot_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPinnedFinding {
    finding_id: String,
    agent: String,
    quote: String,
    note: String,
    passages: Vec<StoredPinnedPassage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTurn {
    id: String,
    thread_id: String,
    sequence: u32,
    initiator: StoredTurnInitiator,
    user_message: String,
    assistant_reply: String,
    status: StoredTurnStatus,
    error_code: Option<StoredErrorCode>,
    draft_snapshot_id: String,
    continued_against_current_draft: bool,
    selection: Option<StoredTurnSelection>,
    added_documents: Vec<StoredTurnAddedDocument>,
    what_it_read: StoredWhatItRead,
    audit: StoredAuditRecord,
    created_at: String,
    completed_at: Option<String>,
    #[serde(default)]
    suggestion_outcome: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredTurnInitiator {
    Writer,
    FindingHandoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredTurnStatus {
    Streaming,
    Completed,
    Stopped,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTurnSelection {
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTurnAddedDocument {
    document_id: String,
    title: String,
    snapshot_id: String,
    word_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredReadingScope {
    Whole,
    AroundSelection,
    AroundCursor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredReadSourceKind {
    Document,
    Selection,
    Finding,
    ContextDocument,
    LivingArtifact,
    History,
    Diff,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredReadSource {
    kind: StoredReadSourceKind,
    document_id: Option<String>,
    title: Option<String>,
    scope: Option<StoredReadingScope>,
    snapshot_id: Option<String>,
    artifact_kind: Option<String>,
    word_count: u32,
    label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredTriggerKind {
    WriterMessage,
    FindingHandoff,
    TypingPause,
    ChapterSettled,
    ArtifactEdited,
    SessionIdle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredModelLocality {
    #[default]
    Local,
    Cloud,
}

impl StoredModelLocality {
    fn from_domain(locality: ModelLocality) -> Self {
        match locality {
            ModelLocality::Local => Self::Local,
            ModelLocality::Cloud => Self::Cloud,
        }
    }

    fn to_domain(self) -> ModelLocality {
        match self {
            Self::Local => ModelLocality::Local,
            Self::Cloud => ModelLocality::Cloud,
        }
    }
}

fn default_legacy_provider() -> String {
    LEGACY_DEFAULT_PROVIDER.to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredWhatItRead {
    sources: Vec<StoredReadSource>,
    reason: String,
    trigger: StoredTriggerKind,
    model: String,
    prompt_version: Option<String>,
    total_words: u32,
    dropped_history_turns: u32,
    #[serde(default)]
    locality: StoredModelLocality,
    #[serde(default = "default_legacy_provider")]
    provider: String,
    #[serde(default)]
    sku: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredAuditOutcome {
    Completed,
    Stopped,
    Preempted,
    Paused,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StoredErrorCode {
    MalformedRequest,
    ConsentRequired,
    NotFound,
    MethodNotAllowed,
    Conflict,
    PayloadTooLarge,
    UnsupportedMediaType,
    ValidationFailed,
    BudgetExceeded,
    InternalError,
    UpstreamFailed,
    Unavailable,
    UpstreamTimeout,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredReplyMetrics {
    first_token_ms: Option<u64>,
    total_ms: Option<u64>,
    load_ms: Option<u64>,
    prompt_eval_ms: Option<u64>,
    eval_ms: Option<u64>,
    prompt_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAuditRecord {
    what_it_read: StoredWhatItRead,
    prompt_digest: Option<String>,
    outcome: StoredAuditOutcome,
    error_code: Option<StoredErrorCode>,
    started_at: String,
    completed_at: Option<String>,
    metrics: Option<StoredReplyMetrics>,
    #[serde(default)]
    cost_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAbVariant {
    model: String,
    prompt_name: String,
    prompt_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAbTrialConfig {
    trial_id: String,
    mode: String,
    baseline: StoredAbVariant,
    challenger: StoredAbVariant,
    #[serde(default)]
    baseline_locality: Option<StoredModelLocality>,
    #[serde(default)]
    challenger_locality: Option<StoredModelLocality>,
    sampling_percent: u8,
    #[serde(default)]
    max_samples: Option<u32>,
    #[serde(default)]
    ends_at: Option<String>,
    #[serde(default)]
    completed_samples: u32,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    ended_reason: Option<String>,
    started_at: String,
    #[serde(default)]
    ended_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAbLatencyTotals {
    #[serde(default)]
    sum_ms: u64,
    #[serde(default)]
    count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAbVariantStats {
    mode: String,
    variant: StoredAbVariant,
    #[serde(default)]
    wins: u64,
    #[serde(default)]
    losses: u64,
    #[serde(default)]
    ties: u64,
    #[serde(default)]
    samples: u64,
    #[serde(default)]
    first_token_ms: StoredAbLatencyTotals,
    #[serde(default)]
    total_ms: StoredAbLatencyTotals,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAbMatchupStats {
    mode: String,
    baseline: StoredAbVariant,
    challenger: StoredAbVariant,
    #[serde(default)]
    baseline_wins: u64,
    #[serde(default)]
    challenger_wins: u64,
    #[serde(default)]
    ties: u64,
    #[serde(default)]
    samples: u64,
    #[serde(default)]
    baseline_first_token_ms: StoredAbLatencyTotals,
    #[serde(default)]
    baseline_total_ms: StoredAbLatencyTotals,
    #[serde(default)]
    challenger_first_token_ms: StoredAbLatencyTotals,
    #[serde(default)]
    challenger_total_ms: StoredAbLatencyTotals,
    first_recorded_at: String,
    last_recorded_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredFindingOutcomeStats {
    mode: String,
    agent: String,
    variant: StoredAbVariant,
    #[serde(default)]
    acted: u64,
    #[serde(default)]
    dismissed: u64,
    first_recorded_at: String,
    last_recorded_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSuggestionOutcomeStats {
    mode: String,
    variant: StoredAbVariant,
    #[serde(default)]
    kept: u64,
    #[serde(default)]
    edited: u64,
    #[serde(default)]
    discarded: u64,
    first_recorded_at: String,
    last_recorded_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAbStatsFile {
    #[serde(default)]
    variants: Vec<StoredAbVariantStats>,
    #[serde(default)]
    matchups: Vec<StoredAbMatchupStats>,
    #[serde(default)]
    finding_outcomes: Vec<StoredFindingOutcomeStats>,
    #[serde(default)]
    suggestion_outcomes: Vec<StoredSuggestionOutcomeStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCloudConsent {
    #[serde(default)]
    granted: bool,
    #[serde(default)]
    disclosure_version: u32,
    #[serde(default)]
    granted_at: Option<String>,
    #[serde(default)]
    revoked_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAgentSettings {
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    conversation_model: Option<String>,
    #[serde(default)]
    pause_review_model: Option<String>,
    #[serde(default)]
    review_model: Option<String>,
    #[serde(default)]
    conversation_locality: Option<StoredModelLocality>,
    #[serde(default)]
    pause_review_locality: Option<StoredModelLocality>,
    #[serde(default)]
    review_locality: Option<StoredModelLocality>,
    #[serde(default)]
    conversation_prompt: Option<String>,
    #[serde(default)]
    pause_review_prompt: Option<String>,
    #[serde(default)]
    review_prompt: Option<String>,
    #[serde(default)]
    active_ab_trial: Option<StoredAbTrialConfig>,
    #[serde(default)]
    cloud_consent: StoredCloudConsent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredFindingPassage {
    document_id: String,
    content_hash: String,
    block_kind: String,
    quote: String,
    snapshot_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredFinding {
    id: String,
    document_id: String,
    agent: String,
    category: String,
    confidence: f64,
    note: String,
    passages: Vec<StoredFindingPassage>,
    what_it_read: StoredWhatItRead,
    audit: StoredAuditRecord,
    created_at: String,
    #[serde(default)]
    acted_recorded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDismissal {
    id: String,
    document_id: String,
    agent: String,
    quote: String,
    quote_sha256: String,
    dismissed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredReviewedPassageHash {
    document_id: String,
    passage_content_hash: String,
    agent: String,
    prompt_version: String,
    reviewed_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDocumentFindingsFile {
    #[serde(default)]
    findings: Vec<StoredFinding>,
    #[serde(default)]
    dismissals: Vec<StoredDismissal>,
    #[serde(default)]
    reviewed_hashes: Vec<StoredReviewedPassageHash>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredArtifactCitation {
    document_id: String,
    content_hash: String,
    quote: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSuppressedCitation {
    document_id: String,
    content_hash: String,
    quote_sha256: String,
    quote: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredArtifactSliceEntry {
    entry_id: String,
    entry_key: String,
    category: String,
    title: String,
    fields: BTreeMap<String, String>,
    citations: Vec<StoredArtifactCitation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredArtifactSlice {
    book_root_id: String,
    document_id: String,
    artifact_kind: String,
    content_hash: String,
    extracted_at: String,
    what_it_read: StoredWhatItRead,
    audit: StoredAuditRecord,
    entries: Vec<StoredArtifactSliceEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDocumentSlicesFile {
    slices: Vec<StoredArtifactSlice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredArtifactOverride {
    entry_id: String,
    book_root_id: String,
    artifact_kind: String,
    entry_key: String,
    title: String,
    fields: BTreeMap<String, String>,
    edited_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredArtifactSuppression {
    entry_id: String,
    book_root_id: String,
    artifact_kind: String,
    entry_key: String,
    suppressed_citations: Vec<StoredSuppressedCitation>,
    deleted_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOpenThreadState {
    entry_id: String,
    book_root_id: String,
    entry_key: String,
    status: String,
    updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredArtifactOverlaysFile {
    overrides: Vec<StoredArtifactOverride>,
    suppressions: Vec<StoredArtifactSuppression>,
    open_thread_states: Vec<StoredOpenThreadState>,
}

fn artifacts_dir(disk: &Disk) -> PathBuf {
    disk.agent.join(ARTIFACTS_DIR)
}

fn artifact_book_dir(disk: &Disk, book_root_id: &ItemId) -> PathBuf {
    artifacts_dir(disk).join(book_root_id.as_str())
}

fn artifact_slices_dir(disk: &Disk, book_root_id: &ItemId) -> PathBuf {
    artifact_book_dir(disk, book_root_id).join(ARTIFACT_SLICES_DIR)
}

fn artifact_slice_path(disk: &Disk, book_root_id: &ItemId, document_id: &ItemId) -> PathBuf {
    artifact_slices_dir(disk, book_root_id).join(format!("{}.json", document_id.as_str()))
}

fn artifact_overlays_path(disk: &Disk, book_root_id: &ItemId) -> PathBuf {
    artifact_book_dir(disk, book_root_id).join(ARTIFACT_OVERRIDES_FILE)
}

fn thread_owner(id: &ThreadId) -> String {
    format!("thread:{id}")
}

fn finding_owner(doc_id: &ItemId, id: &FindingId) -> String {
    format!("finding:{doc_id}:{id}")
}

fn settings_path(disk: &Disk) -> PathBuf {
    disk.agent.join(SETTINGS_FILE)
}

fn ab_stats_path(disk: &Disk) -> PathBuf {
    disk.agent.join(AB_STATS_FILE)
}

fn findings_dir(disk: &Disk) -> PathBuf {
    disk.agent.join(FINDINGS_DIR)
}

fn findings_file_path(disk: &Disk, document_id: &ItemId) -> PathBuf {
    findings_dir(disk).join(format!("{}.json", document_id.as_str()))
}

fn collect_finding_snapshot_ids(finding: &StoredFinding) -> BTreeSet<SnapshotId> {
    let mut ids = BTreeSet::new();
    let mut push = |raw: &str| {
        if let Ok(id) = SnapshotId::parse(raw) {
            ids.insert(id);
        }
    };
    for passage in &finding.passages {
        push(&passage.snapshot_id);
    }
    for src in &finding.what_it_read.sources {
        if let Some(ref s) = src.snapshot_id {
            push(s);
        }
    }
    for src in &finding.audit.what_it_read.sources {
        if let Some(ref s) = src.snapshot_id {
            push(s);
        }
    }
    ids
}

fn snapshots_dir(disk: &Disk) -> PathBuf {
    disk.agent.join(SNAPSHOTS_DIR)
}

fn snapshot_path(disk: &Disk, id: &SnapshotId) -> PathBuf {
    snapshots_dir(disk)
        .join(id.shard())
        .join(format!("{}.md", id.as_str()))
}

fn refs_path(disk: &Disk) -> PathBuf {
    snapshots_dir(disk).join(REFS_FILE)
}

fn threads_dir(disk: &Disk) -> PathBuf {
    disk.agent.join(THREADS_DIR)
}

fn threads_index_path(disk: &Disk) -> PathBuf {
    threads_dir(disk).join(THREADS_INDEX_FILE)
}

fn thread_file_path(disk: &Disk, id: &ThreadId) -> PathBuf {
    threads_dir(disk).join(format!("{}.json", id.as_str()))
}

fn collect_thread_snapshot_ids(file: &StoredThreadFile) -> BTreeSet<SnapshotId> {
    let mut ids = BTreeSet::new();
    let mut push = |raw: &str| {
        if let Ok(id) = SnapshotId::parse(raw) {
            ids.insert(id);
        }
    };
    if let Some(ref s) = file.thread.last_turn_document_snapshot_id {
        push(s);
    }
    if let Some(ref s) = file.thread.last_turn_draft_snapshot_id {
        push(s);
    }
    if let Some(ref pinned) = file.thread.pinned_finding {
        for passage in &pinned.passages {
            if let Some(ref s) = passage.snapshot_id {
                push(s);
            }
        }
    }
    for turn in &file.turns {
        push(&turn.draft_snapshot_id);
        for doc in &turn.added_documents {
            push(&doc.snapshot_id);
        }
        for src in &turn.what_it_read.sources {
            if let Some(ref s) = src.snapshot_id {
                push(s);
            }
        }
        for src in &turn.audit.what_it_read.sources {
            if let Some(ref s) = src.snapshot_id {
                push(s);
            }
        }
    }
    ids
}

fn write_json_atomic<T: Serialize>(disk: &Disk, path: &Path, value: &T) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec_pretty(value).map_err(|_| io::Error::other("json serialize failed"))?;
    bytes.push(b'\n');
    disk::write_atomic(disk, path, &bytes)
}

/// Opens and recovers `.writer/agent/` under the already-acquired `.writer/lock`.
pub(crate) fn open_agent(disk: Disk) -> Result<AgentState, OpenError> {
    open_agent_with_mode(disk, false)
}

/// Opens `.writer/agent/` strictly read-only without creating directories,
/// rewriting indexes, recovering streaming turns, or deleting orphan snapshots.
pub(crate) fn open_agent_read_only(disk: Disk) -> Result<AgentState, OpenError> {
    open_agent_with_mode(disk, true)
}

fn open_agent_with_mode(disk: Disk, read_only: bool) -> Result<AgentState, OpenError> {
    let io_err = |path: &Path| {
        let path = path.to_owned();
        move |error: io::Error| OpenError::Io {
            path,
            kind: error.kind(),
        }
    };

    if read_only {
        if !disk.agent.is_dir() {
            return Ok(AgentState {
                disk,
                threads: BTreeMap::new(),
                finding_docs: BTreeMap::new(),
                entry_refs: BTreeMap::new(),
                settings: AgentSettings::default(),
                ab_stats: AbStats::default(),
                refs: BTreeMap::new(),
                last_ts: String::new(),
            });
        }
    } else {
        for dir in [
            &disk.agent,
            &snapshots_dir(&disk),
            &threads_dir(&disk),
            &findings_dir(&disk),
            &artifacts_dir(&disk),
        ] {
            fs::create_dir_all(dir).map_err(io_err(&disk.data))?;
        }
    }

    let format_path = disk.agent.join(FORMAT_FILE);
    match fs::read(&format_path) {
        Ok(bytes) => {
            let parsed: FormatFile =
                serde_json::from_slice(&bytes).map_err(|_| OpenError::InvalidIndex {
                    path: format_path.clone(),
                })?;
            if parsed.format > AGENT_FORMAT {
                return Err(OpenError::NewerIndex {
                    path: format_path,
                    format: parsed.format,
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !read_only {
                write_json_atomic(
                    &disk,
                    &format_path,
                    &FormatFile {
                        format: AGENT_FORMAT,
                    },
                )
                .map_err(io_err(&format_path))?;
            }
        }
        Err(error) => return Err(io_err(&format_path)(error)),
    }

    // Scan every thread file, recover any orphaned `streaming` turns (unless
    // read-only), and gather authoritative thread summaries and snapshot ownership.
    let mut threads = BTreeMap::new();
    let mut expected_owners: BTreeMap<SnapshotId, BTreeSet<String>> = BTreeMap::new();
    let mut last_ts = String::new();
    let mut recovered_turns = 0usize;

    let threads_path = threads_dir(&disk);
    if threads_path.is_dir() {
        for entry in fs::read_dir(&threads_path).map_err(io_err(&disk.agent))? {
            let entry = entry.map_err(io_err(&disk.agent))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name == THREADS_INDEX_FILE || !name.ends_with(".json") {
                continue;
            }
            let stem = name.trim_end_matches(".json");
            let Ok(thread_id) = ThreadId::parse(stem) else {
                continue;
            };
            let path = entry.path();
            let bytes = fs::read(&path).map_err(io_err(&path))?;
            let mut stored: StoredThreadFile = serde_json::from_slice(&bytes)
                .map_err(|_| OpenError::InvalidIndex { path: path.clone() })?;

            if !read_only {
                let mut modified = false;
                let now = utc_rfc3339_now();
                for turn in &mut stored.turns {
                    if turn.status == StoredTurnStatus::Streaming {
                        turn.status = StoredTurnStatus::Failed;
                        turn.error_code = Some(StoredErrorCode::InternalError);
                        turn.completed_at = Some(now.clone());
                        turn.audit.outcome = StoredAuditOutcome::Failed;
                        turn.audit.error_code = Some(StoredErrorCode::InternalError);
                        turn.audit.completed_at = Some(now.clone());
                        modified = true;
                        recovered_turns += 1;
                    }
                }
                if stored.thread.streaming {
                    stored.thread.streaming = false;
                    modified = true;
                }
                if modified {
                    write_json_atomic(&disk, &path, &stored).map_err(io_err(&path))?;
                }
            }

            let owner = thread_owner(&thread_id);
            for snap_id in collect_thread_snapshot_ids(&stored) {
                expected_owners
                    .entry(snap_id)
                    .or_default()
                    .insert(owner.clone());
            }

            let domain_thread = stored
                .thread
                .to_domain()
                .ok_or_else(|| OpenError::InvalidIndex { path: path.clone() })?;
            if domain_thread.last_activity_at > last_ts {
                last_ts = domain_thread.last_activity_at.clone();
            }
            threads.insert(thread_id, domain_thread);
        }
    }

    if recovered_turns > 0 {
        tracing::warn!(
            recovered_turns,
            "recovered orphaned streaming turns to failed on startup"
        );
    }

    // Verify threads/index.json matches scanned threads; rebuild if missing or
    // inconsistent (unless read-only).
    if !read_only {
        let index_path = threads_index_path(&disk);
        let index_matches = fs::read(&index_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ThreadsIndexFile>(&bytes).ok())
            .is_some_and(|loaded| {
                loaded.threads.len() == threads.len()
                    && loaded.threads.iter().all(|s| {
                        s.to_domain()
                            .is_some_and(|t| threads.get(&t.id) == Some(&t))
                    })
            });
        if !index_matches {
            let rebuilt = ThreadsIndexFile {
                threads: threads
                    .values()
                    .map(StoredThreadSummary::from_domain)
                    .collect(),
            };
            write_json_atomic(&disk, &index_path, &rebuilt).map_err(io_err(&index_path))?;
        }
    }

    // Scan findings/*.json to rebuild finding_docs index and collect finding
    // snapshot owners.
    let mut finding_docs: BTreeMap<FindingId, BTreeSet<ItemId>> = BTreeMap::new();
    let findings_path = findings_dir(&disk);
    if findings_path.is_dir() {
        for entry in fs::read_dir(&findings_path).map_err(io_err(&disk.agent))? {
            let entry = entry.map_err(io_err(&disk.agent))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.ends_with(".json") {
                continue;
            }
            let stem = name.trim_end_matches(".json");
            let Ok(doc_id) = ItemId::parse(stem) else {
                continue;
            };
            let path = entry.path();
            let bytes = fs::read(&path).map_err(io_err(&path))?;
            let stored: StoredDocumentFindingsFile = serde_json::from_slice(&bytes)
                .map_err(|_| OpenError::InvalidIndex { path: path.clone() })?;
            for finding in &stored.findings {
                let fid = FindingId::parse(&finding.id)
                    .map_err(|_| OpenError::InvalidIndex { path: path.clone() })?;
                let owner = finding_owner(&doc_id, &fid);
                for snap_id in collect_finding_snapshot_ids(finding) {
                    expected_owners
                        .entry(snap_id)
                        .or_default()
                        .insert(owner.clone());
                }
                if finding.created_at > last_ts {
                    last_ts = finding.created_at.clone();
                }
                finding_docs.entry(fid).or_default().insert(doc_id.clone());
            }
        }
    }

    // Load settings.json (defaults if absent).
    let settings_file = settings_path(&disk);
    let settings = match fs::read(&settings_file) {
        Ok(bytes) => {
            let stored: StoredAgentSettings =
                serde_json::from_slice(&bytes).map_err(|_| OpenError::InvalidIndex {
                    path: settings_file.clone(),
                })?;
            stored.to_domain().ok_or_else(|| OpenError::InvalidIndex {
                path: settings_file.clone(),
            })?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => AgentSettings::default(),
        Err(error) => return Err(io_err(&settings_file)(error)),
    };

    // Load zero-prose ab-stats.json (defaults if absent).
    let ab_stats_file = ab_stats_path(&disk);
    let ab_stats = match fs::read(&ab_stats_file) {
        Ok(bytes) => {
            let stored: StoredAbStatsFile =
                serde_json::from_slice(&bytes).map_err(|_| OpenError::InvalidIndex {
                    path: ab_stats_file.clone(),
                })?;
            let stats = stored.to_domain().ok_or_else(|| OpenError::InvalidIndex {
                path: ab_stats_file.clone(),
            })?;
            for m in &stats.matchups {
                if m.last_recorded_at > last_ts {
                    last_ts = m.last_recorded_at.clone();
                }
            }
            for f in &stats.finding_outcomes {
                if f.last_recorded_at > last_ts {
                    last_ts = f.last_recorded_at.clone();
                }
            }
            for s in &stats.suggestion_outcomes {
                if s.last_recorded_at > last_ts {
                    last_ts = s.last_recorded_at.clone();
                }
            }
            stats
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => AbStats::default(),
        Err(error) => return Err(io_err(&ab_stats_file)(error)),
    };

    // Verify snapshots/refs.json matches scanned thread and finding references; if missing,
    // corrupt, or inconsistent, rebuild it and GC unreferenced snapshot files.
    let refs_file = refs_path(&disk);
    let existing_refs: Option<BTreeMap<SnapshotId, SnapshotRefEntry>> = fs::read(&refs_file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SnapshotRefsFile>(&bytes).ok())
        .and_then(|parsed| {
            let mut map = BTreeMap::new();
            for (k, v) in parsed.snapshots {
                let id = SnapshotId::parse(&k).ok()?;
                map.insert(id, v);
            }
            Some(map)
        });

    let refs_consistent = existing_refs.as_ref().is_some_and(|refs| {
        // Every thread- and finding-owned reference expected from disk must match refs.json,
        // and no ref may claim an owner that no longer exists on disk.
        let mut actual_owners: BTreeMap<SnapshotId, BTreeSet<String>> = BTreeMap::new();
        for (snap_id, entry) in refs {
            let tracked: BTreeSet<String> = entry
                .owners
                .iter()
                .filter(|owner| owner.starts_with("thread:") || owner.starts_with("finding:"))
                .cloned()
                .collect();
            if !tracked.is_empty() {
                actual_owners.insert(snap_id.clone(), tracked);
            }
        }
        actual_owners == expected_owners
            && refs
                .keys()
                .all(|snap_id| snapshot_path(&disk, snap_id).is_file())
    });

    let refs = if refs_consistent {
        existing_refs.expect("checked is_some")
    } else {
        tracing::info!("rebuilding agent snapshot reference index");
        let existing_created: BTreeMap<SnapshotId, String> = existing_refs
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k, v.created_at))
            .collect();
        let mut rebuilt = BTreeMap::new();
        let now = utc_rfc3339_now();

        // Walk all sharded snapshot files on disk. Keep referenced ones; GC orphans.
        let mut on_disk = Vec::new();
        if let Ok(shards) = fs::read_dir(snapshots_dir(&disk)) {
            for shard in shards.flatten() {
                let Ok(ft) = shard.file_type() else {
                    continue;
                };
                if !ft.is_dir() {
                    continue;
                }
                if let Ok(files) = fs::read_dir(shard.path()) {
                    for file in files.flatten() {
                        let name = file.file_name();
                        let Some(name) = name.to_str() else {
                            continue;
                        };
                        if let Some(hex) = name.strip_suffix(".md")
                            && let Ok(snap_id) = SnapshotId::parse(hex)
                        {
                            on_disk.push((snap_id, file.path()));
                        }
                    }
                }
            }
        }

        let mut removed_orphans = 0usize;
        for (snap_id, path) in on_disk {
            if let Some(owners) = expected_owners.get(&snap_id) {
                if let Ok(bytes) = fs::read(&path) {
                    let word_count = std::str::from_utf8(&bytes).map(count_words).unwrap_or(0);
                    rebuilt.insert(
                        snap_id.clone(),
                        SnapshotRefEntry {
                            created_at: existing_created
                                .get(&snap_id)
                                .cloned()
                                .unwrap_or_else(|| now.clone()),
                            word_count: u32::try_from(word_count).unwrap_or(u32::MAX),
                            byte_length: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
                            owners: owners.clone(),
                        },
                    );
                }
            } else if !read_only {
                let _ = fs::remove_file(&path);
                removed_orphans += 1;
            }
        }
        if removed_orphans > 0 {
            tracing::info!(
                removed_orphans,
                "removed unreferenced snapshot files during startup rebuild"
            );
        }

        if !read_only {
            let serialized = SnapshotRefsFile {
                snapshots: rebuilt
                    .iter()
                    .map(|(k, v)| (k.as_str().to_owned(), v.clone()))
                    .collect(),
            };
            write_json_atomic(&disk, &refs_file, &serialized).map_err(io_err(&refs_file))?;
        }
        rebuilt
    };

    // Scan artifacts/<bookRootId>/slices/*.json and overrides.json to build entry_refs.
    let mut entry_refs = BTreeMap::new();
    let artifacts_root = artifacts_dir(&disk);
    if artifacts_root.is_dir() {
        for book_entry in fs::read_dir(&artifacts_root).map_err(io_err(&disk.agent))? {
            let book_entry = book_entry.map_err(io_err(&disk.agent))?;
            let Ok(ft) = book_entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name = book_entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Ok(book_root_id) = ItemId::parse(name) else {
                continue;
            };
            let slices_path = artifact_slices_dir(&disk, &book_root_id);
            if slices_path.is_dir() {
                for file in fs::read_dir(&slices_path).map_err(io_err(&slices_path))? {
                    let file = file.map_err(io_err(&slices_path))?;
                    let fname = file.file_name();
                    let Some(fname) = fname.to_str() else {
                        continue;
                    };
                    if !fname.ends_with(".json") {
                        continue;
                    }
                    let path = file.path();
                    let bytes = fs::read(&path).map_err(io_err(&path))?;
                    let stored: StoredDocumentSlicesFile = serde_json::from_slice(&bytes)
                        .map_err(|_| OpenError::InvalidIndex { path: path.clone() })?;
                    for slice in &stored.slices {
                        let Some(kind) = ArtifactKind::parse(&slice.artifact_kind) else {
                            return Err(OpenError::InvalidIndex { path: path.clone() });
                        };
                        if slice.extracted_at > last_ts {
                            last_ts = slice.extracted_at.clone();
                        }
                        for entry in &slice.entries {
                            let Ok(entry_id) = ArtifactEntryId::parse(&entry.entry_id) else {
                                return Err(OpenError::InvalidIndex { path: path.clone() });
                            };
                            entry_refs.insert(
                                entry_id.clone(),
                                ArtifactEntryRef {
                                    entry_id,
                                    book_root_id: book_root_id.clone(),
                                    artifact_kind: kind,
                                    entry_key: entry.entry_key.clone(),
                                },
                            );
                        }
                    }
                }
            }
            let overlays_path = artifact_overlays_path(&disk, &book_root_id);
            if overlays_path.is_file() {
                let bytes = fs::read(&overlays_path).map_err(io_err(&overlays_path))?;
                let stored: StoredArtifactOverlaysFile =
                    serde_json::from_slice(&bytes).map_err(|_| OpenError::InvalidIndex {
                        path: overlays_path.clone(),
                    })?;
                for ov in &stored.overrides {
                    let Some(kind) = ArtifactKind::parse(&ov.artifact_kind) else {
                        return Err(OpenError::InvalidIndex {
                            path: overlays_path.clone(),
                        });
                    };
                    let Ok(entry_id) = ArtifactEntryId::parse(&ov.entry_id) else {
                        return Err(OpenError::InvalidIndex {
                            path: overlays_path.clone(),
                        });
                    };
                    if ov.edited_at > last_ts {
                        last_ts = ov.edited_at.clone();
                    }
                    entry_refs.insert(
                        entry_id.clone(),
                        ArtifactEntryRef {
                            entry_id,
                            book_root_id: book_root_id.clone(),
                            artifact_kind: kind,
                            entry_key: ov.entry_key.clone(),
                        },
                    );
                }
                for sup in &stored.suppressions {
                    let Some(kind) = ArtifactKind::parse(&sup.artifact_kind) else {
                        return Err(OpenError::InvalidIndex {
                            path: overlays_path.clone(),
                        });
                    };
                    let Ok(entry_id) = ArtifactEntryId::parse(&sup.entry_id) else {
                        return Err(OpenError::InvalidIndex {
                            path: overlays_path.clone(),
                        });
                    };
                    if sup.deleted_at > last_ts {
                        last_ts = sup.deleted_at.clone();
                    }
                    entry_refs.insert(
                        entry_id.clone(),
                        ArtifactEntryRef {
                            entry_id,
                            book_root_id: book_root_id.clone(),
                            artifact_kind: kind,
                            entry_key: sup.entry_key.clone(),
                        },
                    );
                }
                for st in &stored.open_thread_states {
                    let Ok(entry_id) = ArtifactEntryId::parse(&st.entry_id) else {
                        return Err(OpenError::InvalidIndex {
                            path: overlays_path.clone(),
                        });
                    };
                    if st.updated_at > last_ts {
                        last_ts = st.updated_at.clone();
                    }
                    entry_refs.insert(
                        entry_id.clone(),
                        ArtifactEntryRef {
                            entry_id,
                            book_root_id: book_root_id.clone(),
                            artifact_kind: ArtifactKind::OpenThreads,
                            entry_key: st.entry_key.clone(),
                        },
                    );
                }
            }
        }
    }

    Ok(AgentState {
        disk,
        threads,
        finding_docs,
        entry_refs,
        settings,
        ab_stats,
        refs,
        last_ts,
    })
}

impl AgentState {
    fn next_timestamp(&mut self) -> String {
        let now = utc_rfc3339_now();
        if now > self.last_ts {
            self.last_ts = now.clone();
            return now;
        }
        // Bump the microsecond component by 1 to preserve strict monotonic order
        // when two writes land within the same microsecond.
        let bumped = bump_rfc3339_micros(&self.last_ts);
        self.last_ts = bumped.clone();
        bumped
    }

    fn save_threads_index(&self, op: Operation, id: Option<&str>) -> Result<(), StoreError> {
        let file = ThreadsIndexFile {
            threads: self
                .threads
                .values()
                .map(StoredThreadSummary::from_domain)
                .collect(),
        };
        self.disk
            .step("agent.threads_index")
            .and_then(|()| write_json_atomic(&self.disk, &threads_index_path(&self.disk), &file))
            .map_err(|error| StoreError::io(op, id, &error))
    }

    fn save_refs(&self, op: Operation, id: Option<&str>) -> Result<(), StoreError> {
        let file = SnapshotRefsFile {
            snapshots: self
                .refs
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), v.clone()))
                .collect(),
        };
        self.disk
            .step("agent.snapshot_refs")
            .and_then(|()| write_json_atomic(&self.disk, &refs_path(&self.disk), &file))
            .map_err(|error| StoreError::io(op, id, &error))
    }

    fn load_thread_file(
        &self,
        id: &ThreadId,
        op: Operation,
    ) -> Result<StoredThreadFile, StoreError> {
        let path = thread_file_path(&self.disk, id);
        match disk::read_stable(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| StoreError::internal(op, Some(id.as_str()), Cause::Corrupt)),
            Err(ReadFailure::Missing) => Err(StoreError::NotFound),
            Err(ReadFailure::Unstable) => {
                Err(StoreError::internal(op, Some(id.as_str()), Cause::Unstable))
            }
            Err(ReadFailure::Io(error)) => Err(StoreError::io(op, Some(id.as_str()), &error)),
        }
    }

    fn save_thread_file(
        &self,
        id: &ThreadId,
        file: &StoredThreadFile,
        op: Operation,
    ) -> Result<(), StoreError> {
        self.disk
            .step("agent.thread_write")
            .and_then(|()| write_json_atomic(&self.disk, &thread_file_path(&self.disk, id), file))
            .map_err(|error| StoreError::io(op, Some(id.as_str()), &error))
    }

    fn write_snapshot_file(
        &self,
        id: &SnapshotId,
        bytes: &[u8],
        op: Operation,
    ) -> Result<(), StoreError> {
        let target = snapshot_path(&self.disk, id);
        let shard_dir = disk::parent(&target);
        fs::create_dir_all(shard_dir)
            .map_err(|error| StoreError::io(op, Some(id.as_str()), &error))?;

        if !target.is_file() {
            let temp = disk::temp_file(&self.disk, bytes, None)
                .map_err(|error| StoreError::io(op, Some(id.as_str()), &error))?;
            self.disk
                .step("agent.snapshot_persist")
                .map_err(|error| StoreError::io(op, Some(id.as_str()), &error))?;
            match temp.persist_noclobber(&target) {
                Ok(_) => {
                    sync_dir(shard_dir)
                        .map_err(|error| StoreError::io(op, Some(id.as_str()), &error))?;
                }
                Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                    // Content-addressed: an existing file with the same SHA-256 holds identical bytes.
                }
                Err(err) => return Err(StoreError::io(op, Some(id.as_str()), &err.error)),
            }
        }
        Ok(())
    }

    fn add_snapshot_owners(
        &mut self,
        owner: &str,
        ids: &BTreeSet<SnapshotId>,
        require_present: &BTreeSet<SnapshotId>,
        op: Operation,
        op_id: &str,
    ) -> Result<(), StoreError> {
        // Verify every required snapshot file exists on disk before mutating refs.
        for snap_id in require_present {
            if !snapshot_path(&self.disk, snap_id).is_file() {
                return Err(StoreError::NotFound);
            }
        }

        let mut dirty = false;
        let now = self.next_timestamp();
        for snap_id in ids {
            if snapshot_path(&self.disk, snap_id).is_file() {
                if let Some(entry) = self.refs.get_mut(snap_id) {
                    if entry.owners.insert(owner.to_owned()) {
                        dirty = true;
                    }
                } else if let Ok(bytes) = fs::read(snapshot_path(&self.disk, snap_id)) {
                    let word_count = std::str::from_utf8(&bytes).map(count_words).unwrap_or(0);
                    let mut owners = BTreeSet::new();
                    owners.insert(owner.to_owned());
                    self.refs.insert(
                        snap_id.clone(),
                        SnapshotRefEntry {
                            created_at: now.clone(),
                            word_count: u32::try_from(word_count).unwrap_or(u32::MAX),
                            byte_length: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
                            owners,
                        },
                    );
                    dirty = true;
                }
            }
        }
        if dirty {
            self.save_refs(op, Some(op_id))?;
        }
        Ok(())
    }

    pub fn put_snapshot(&mut self, content: Markdown) -> Result<TextSnapshot, StoreError> {
        const OP: Operation = Operation::PutSnapshot;
        let bytes = content.as_str().as_bytes();
        let id = snapshot_id_of(bytes);
        let word_count = u32::try_from(count_words(content.as_str())).unwrap_or(u32::MAX);
        let byte_length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);

        self.write_snapshot_file(&id, bytes, OP)?;

        let created_at = if let Some(entry) = self.refs.get(&id) {
            entry.created_at.clone()
        } else {
            let ts = self.next_timestamp();
            self.refs.insert(
                id.clone(),
                SnapshotRefEntry {
                    created_at: ts.clone(),
                    word_count,
                    byte_length,
                    owners: BTreeSet::new(),
                },
            );
            self.save_refs(OP, Some(id.as_str()))?;
            ts
        };

        Ok(TextSnapshot {
            snapshot_id: id,
            content,
            word_count,
            byte_length,
            created_at,
        })
    }

    pub fn get_snapshot(&self, id: &SnapshotId) -> Result<TextSnapshot, StoreError> {
        const OP: Operation = Operation::GetSnapshot;
        let path = snapshot_path(&self.disk, id);
        let bytes = match disk::read_stable(&path) {
            Ok(bytes) => bytes,
            Err(ReadFailure::Missing) => return Err(StoreError::NotFound),
            Err(ReadFailure::Unstable) => {
                return Err(StoreError::internal(OP, Some(id.as_str()), Cause::Unstable));
            }
            Err(ReadFailure::Io(error)) => {
                return Err(StoreError::io(OP, Some(id.as_str()), &error));
            }
        };
        let text = String::from_utf8(bytes)
            .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
        let markdown = Markdown::parse(text)
            .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
        let word_count = u32::try_from(count_words(markdown.as_str())).unwrap_or(u32::MAX);
        let byte_length = u32::try_from(markdown.as_str().len()).unwrap_or(u32::MAX);
        let created_at = self
            .refs
            .get(id)
            .map(|entry| entry.created_at.clone())
            .unwrap_or_else(utc_rfc3339_now);

        Ok(TextSnapshot {
            snapshot_id: id.clone(),
            content: markdown,
            word_count,
            byte_length,
            created_at,
        })
    }

    pub fn list_threads(&self, query: ThreadListQuery) -> Result<Page<ThreadSummary>, StoreError> {
        let limit = resolve_page_limit(query.limit)?;
        let cursor = match query.cursor.as_deref() {
            Some(raw) => Some(ThreadCursor::decode(raw, query.document_id.as_ref())?),
            None => None,
        };

        let mut matching: Vec<&ThreadSummary> = self
            .threads
            .values()
            .filter(|thread| {
                query
                    .document_id
                    .as_ref()
                    .is_none_or(|doc_id| &thread.document_id == doc_id)
            })
            .collect();

        // Order strictly by (last_activity_at DESC, id DESC).
        matching.sort_by(|a, b| {
            b.last_activity_at
                .cmp(&a.last_activity_at)
                .then_with(|| b.id.cmp(&a.id))
        });

        let filtered: Vec<ThreadSummary> = matching
            .into_iter()
            .filter(|thread| match cursor {
                Some(ref cur) => {
                    (&thread.last_activity_at, &thread.id) < (&cur.last_activity_at, &cur.thread_id)
                }
                None => true,
            })
            .take(limit + 1)
            .cloned()
            .collect();

        let has_more = filtered.len() > limit;
        let items: Vec<ThreadSummary> = filtered.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            items.last().map(|last| {
                ThreadCursor {
                    document_id: query.document_id,
                    last_activity_at: last.last_activity_at.clone(),
                    thread_id: last.id.clone(),
                }
                .encode()
            })
        } else {
            None
        };

        Ok(Page { items, next_cursor })
    }

    pub fn create_thread(&mut self, input: NewThread) -> Result<CreatedThread, StoreError> {
        const OP: Operation = Operation::CreateThread;
        if let Some(existing) = self.threads.get(&input.id) {
            return Ok(CreatedThread::Existing(existing.clone()));
        }
        if let Some(ref finding_id) = input.finding_id
            && let Some(existing) = self
                .threads
                .values()
                .find(|thread| thread.finding_id.as_ref() == Some(finding_id))
        {
            return Ok(CreatedThread::Existing(existing.clone()));
        }

        let now = self.next_timestamp();
        let thread = Thread {
            id: input.id.clone(),
            document_id: input.document_id,
            document_title: input.document_title,
            document_deleted: false,
            finding_id: input.finding_id,
            pinned_finding: input.pinned_finding,
            title: input.title,
            unread: false,
            streaming: false,
            last_turn_document_snapshot_id: None,
            last_turn_draft_snapshot_id: None,
            turn_count: 0,
            created_at: now.clone(),
            last_activity_at: now,
        };

        let stored = StoredThreadFile {
            thread: StoredThreadSummary::from_domain(&thread),
            turns: Vec::new(),
        };
        let referenced = collect_thread_snapshot_ids(&stored);
        if !referenced.is_empty() {
            let empty_required = BTreeSet::new();
            self.add_snapshot_owners(
                &thread_owner(&thread.id),
                &referenced,
                &empty_required,
                OP,
                thread.id.as_str(),
            )?;
        }
        self.save_thread_file(&thread.id, &stored, OP)?;
        self.threads.insert(thread.id.clone(), thread.clone());
        self.save_threads_index(OP, Some(thread.id.as_str()))?;
        Ok(CreatedThread::New(thread))
    }

    pub fn get_thread(&self, id: &ThreadId) -> Result<Thread, StoreError> {
        self.threads.get(id).cloned().ok_or(StoreError::NotFound)
    }

    pub fn list_turns(&self, id: &ThreadId, page: PageQuery) -> Result<Page<Turn>, StoreError> {
        const OP: Operation = Operation::ListTurns;
        let limit = resolve_page_limit(page.limit)?;
        let cursor = match page.cursor.as_deref() {
            Some(raw) => Some(TurnCursor::decode(raw, id)?),
            None => None,
        };

        let stored = self.load_thread_file(id, OP)?;
        let mut turns = Vec::with_capacity(stored.turns.len());
        for raw in stored.turns {
            let turn = raw
                .to_domain_turn()
                .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            turns.push(turn);
        }
        turns.sort_by_key(|turn| turn.sequence);

        let filtered: Vec<Turn> = turns
            .into_iter()
            .filter(|turn| match cursor {
                Some(ref cur) => turn.sequence > cur.sequence,
                None => true,
            })
            .take(limit + 1)
            .collect();

        let has_more = filtered.len() > limit;
        let items: Vec<Turn> = filtered.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            items.last().map(|last| {
                TurnCursor {
                    thread_id: id.clone(),
                    sequence: last.sequence,
                }
                .encode()
            })
        } else {
            None
        };

        Ok(Page { items, next_cursor })
    }

    pub fn begin_turn(&mut self, input: NewTurn) -> Result<Turn, StoreError> {
        const OP: Operation = Operation::BeginTurn;
        let mut stored = self.load_thread_file(&input.thread_id, OP)?;
        if stored.thread.streaming {
            return Err(StoreError::Conflict(Conflict::StreamActive));
        }
        if stored.turns.iter().any(|t| t.id == input.id.as_str()) {
            return Err(StoreError::Conflict(Conflict::DuplicateTurn));
        }

        // Collect all snapshot IDs referenced by this turn and verify that each
        // is either supplied inline or already present on disk before persisting
        // anything, preventing orphaned snapshots and missing-snapshot turns.
        let mut required_snapshots = BTreeSet::new();
        required_snapshots.insert(input.document_snapshot_id.clone());
        required_snapshots.insert(input.draft_snapshot_id.clone());
        for added in &input.added_documents {
            required_snapshots.insert(added.snapshot_id.clone());
        }
        for source in &input.what_it_read.sources {
            if let Some(snap_id) = &source.snapshot_id {
                required_snapshots.insert(snap_id.clone());
            }
        }

        let mut provided: BTreeMap<SnapshotId, Markdown> = BTreeMap::new();
        for md in input.snapshots {
            let snap_id = snapshot_id_of(md.as_str().as_bytes());
            provided.entry(snap_id).or_insert(md);
        }

        for snap_id in &required_snapshots {
            if !provided.contains_key(snap_id) && !snapshot_path(&self.disk, snap_id).is_file() {
                return Err(StoreError::NotFound);
            }
        }

        for snap_id in &required_snapshots {
            if let Some(md) = provided.get(snap_id) {
                self.write_snapshot_file(snap_id, md.as_str().as_bytes(), OP)?;
            }
        }

        let now = self.next_timestamp();
        let sequence = stored.turns.last().map_or(1, |t| t.sequence + 1);

        if let Some(title) = input.document_title {
            stored.thread.document_title = title.into_string();
        }
        stored.thread.streaming = true;
        stored.thread.turn_count = sequence;
        stored.thread.last_activity_at = now.clone();

        let turn = Turn {
            id: input.id.clone(),
            thread_id: input.thread_id.clone(),
            sequence,
            initiator: input.initiator,
            user_message: input.user_message,
            assistant_reply: String::new(),
            status: TurnStatus::Streaming,
            error_code: None,
            draft_snapshot_id: input.draft_snapshot_id.clone(),
            continued_against_current_draft: input.continued_against_current_draft,
            selection: input.selection,
            added_documents: input.added_documents,
            what_it_read: input.what_it_read.clone(),
            created_at: now.clone(),
            completed_at: None,
        };

        let audit = AuditRecord {
            what_it_read: input.what_it_read,
            prompt_digest: input.prompt_digest,
            outcome: AuditOutcome::Failed,
            error_code: None,
            started_at: now,
            completed_at: None,
            metrics: None,
            cost_usd: None,
        };

        stored
            .turns
            .push(StoredTurn::from_domain(&turn, &audit, None));

        let mut referenced = collect_thread_snapshot_ids(&stored);
        referenced.extend(required_snapshots.iter().cloned());
        self.add_snapshot_owners(
            &thread_owner(&input.thread_id),
            &referenced,
            &required_snapshots,
            OP,
            input.thread_id.as_str(),
        )?;

        self.save_thread_file(&input.thread_id, &stored, OP)?;
        let summary = stored.thread.to_domain().ok_or_else(|| {
            StoreError::internal(OP, Some(input.thread_id.as_str()), Cause::Corrupt)
        })?;
        self.threads.insert(input.thread_id.clone(), summary);
        self.save_threads_index(OP, Some(input.thread_id.as_str()))?;
        Ok(turn)
    }

    pub fn finish_turn(&mut self, update: TurnCompletion) -> Result<Turn, StoreError> {
        const OP: Operation = Operation::FinishTurn;
        let mut stored = self.load_thread_file(&update.thread_id, OP)?;
        let now = self.next_timestamp();

        let Some(stored_turn) = stored
            .turns
            .iter_mut()
            .find(|t| t.id == update.turn_id.as_str() && t.status == StoredTurnStatus::Streaming)
        else {
            return Err(StoreError::NotFound);
        };

        let outcome = match update.status {
            TurnStatus::Completed => StoredAuditOutcome::Completed,
            TurnStatus::Stopped => StoredAuditOutcome::Stopped,
            TurnStatus::Failed | TurnStatus::Streaming => StoredAuditOutcome::Failed,
        };

        stored_turn.assistant_reply = update.assistant_reply;
        stored_turn.status = StoredTurnStatus::from_domain(update.status);
        stored_turn.error_code = update.error_code.map(StoredErrorCode::from_domain);
        stored_turn.what_it_read = StoredWhatItRead::from_domain(&update.what_it_read);
        stored_turn.completed_at = Some(now.clone());

        stored_turn.audit.what_it_read = StoredWhatItRead::from_domain(&update.what_it_read);
        stored_turn.audit.prompt_digest = update.prompt_digest;
        stored_turn.audit.outcome = outcome;
        stored_turn.audit.error_code = update.error_code.map(StoredErrorCode::from_domain);
        stored_turn.audit.completed_at = Some(now.clone());
        stored_turn.audit.metrics = update.metrics.as_ref().map(StoredReplyMetrics::from_domain);
        stored_turn.audit.cost_usd = update.cost_usd;

        let finished_turn = stored_turn.to_domain_turn().ok_or_else(|| {
            StoreError::internal(OP, Some(update.thread_id.as_str()), Cause::Corrupt)
        })?;

        stored.thread.streaming = false;
        stored.thread.last_activity_at = now;
        if matches!(update.status, TurnStatus::Completed | TurnStatus::Stopped) {
            stored.thread.last_turn_document_snapshot_id =
                Some(update.document_snapshot_id.as_str().to_owned());
            stored.thread.last_turn_draft_snapshot_id =
                Some(update.draft_snapshot_id.as_str().to_owned());
        }
        if update.status == TurnStatus::Completed {
            stored.thread.unread = true;
        }

        let referenced = collect_thread_snapshot_ids(&stored);
        let empty_required = BTreeSet::new();
        self.add_snapshot_owners(
            &thread_owner(&update.thread_id),
            &referenced,
            &empty_required,
            OP,
            update.thread_id.as_str(),
        )?;

        self.save_thread_file(&update.thread_id, &stored, OP)?;
        let summary = stored.thread.to_domain().ok_or_else(|| {
            StoreError::internal(OP, Some(update.thread_id.as_str()), Cause::Corrupt)
        })?;
        self.threads.insert(update.thread_id.clone(), summary);
        self.save_threads_index(OP, Some(update.thread_id.as_str()))?;
        Ok(finished_turn)
    }

    pub fn mark_thread_read(&mut self, id: &ThreadId, read: bool) -> Result<Thread, StoreError> {
        const OP: Operation = Operation::MarkThreadRead;
        let mut stored = self.load_thread_file(id, OP)?;
        stored.thread.unread = !read;
        self.save_thread_file(id, &stored, OP)?;
        let thread = stored
            .thread
            .to_domain()
            .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
        self.threads.insert(id.clone(), thread.clone());
        self.save_threads_index(OP, Some(id.as_str()))?;
        Ok(thread)
    }

    pub fn thread_audit(&self, id: &ThreadId) -> Result<Vec<TurnAudit>, StoreError> {
        const OP: Operation = Operation::ThreadAudit;
        let stored = self.load_thread_file(id, OP)?;
        let mut items = Vec::with_capacity(stored.turns.len());
        for raw in stored.turns {
            let turn_id = TurnId::parse(&raw.id)
                .map_err(|_| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            let audit = raw
                .audit
                .to_domain()
                .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
            items.push(TurnAudit {
                turn_id,
                sequence: raw.sequence,
                audit,
            });
        }
        items.sort_by_key(|entry| entry.sequence);
        Ok(items)
    }

    fn release_snapshot_owners(
        &mut self,
        owners: &[String],
        op: Operation,
        op_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.release_snapshot_owners_except(owners, &BTreeMap::new(), op, op_id)
    }

    fn release_snapshot_owners_except(
        &mut self,
        owners: &[String],
        retained: &BTreeMap<String, BTreeSet<SnapshotId>>,
        op: Operation,
        op_id: Option<&str>,
    ) -> Result<(), StoreError> {
        if owners.is_empty() {
            return Ok(());
        }
        let mut to_delete = Vec::new();
        let mut refs_changed = false;
        for (snap_id, entry) in &mut self.refs {
            let mut removed_any = false;
            for owner in owners {
                if retained
                    .get(owner)
                    .is_some_and(|keep| keep.contains(snap_id))
                {
                    continue;
                }
                if entry.owners.remove(owner) {
                    removed_any = true;
                    refs_changed = true;
                }
            }
            if removed_any && entry.owners.is_empty() {
                to_delete.push(snap_id.clone());
            }
        }
        for snap_id in &to_delete {
            self.refs.remove(snap_id);
            let snap_file = snapshot_path(&self.disk, snap_id);
            let _ = fs::remove_file(&snap_file);
        }
        if refs_changed {
            self.save_refs(op, op_id)?;
        }
        Ok(())
    }

    fn load_findings_file(
        &self,
        document_id: &ItemId,
        op: Operation,
    ) -> Result<StoredDocumentFindingsFile, StoreError> {
        let path = findings_file_path(&self.disk, document_id);
        match disk::read_stable(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| StoreError::internal(op, Some(document_id.as_str()), Cause::Corrupt)),
            Err(ReadFailure::Missing) => Ok(StoredDocumentFindingsFile::default()),
            Err(ReadFailure::Unstable) => Err(StoreError::internal(
                op,
                Some(document_id.as_str()),
                Cause::Unstable,
            )),
            Err(ReadFailure::Io(error)) => {
                Err(StoreError::io(op, Some(document_id.as_str()), &error))
            }
        }
    }

    fn save_findings_file(
        &self,
        document_id: &ItemId,
        file: &StoredDocumentFindingsFile,
        op: Operation,
    ) -> Result<(), StoreError> {
        let path = findings_file_path(&self.disk, document_id);
        if file.findings.is_empty() && file.dismissals.is_empty() && file.reviewed_hashes.is_empty()
        {
            return self
                .disk
                .step("agent.findings_delete")
                .and_then(|()| match fs::remove_file(&path) {
                    Ok(()) => sync_dir(disk::parent(&path)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error),
                })
                .map_err(|error| StoreError::io(op, Some(document_id.as_str()), &error));
        }
        self.disk
            .step("agent.findings_write")
            .and_then(|()| write_json_atomic(&self.disk, &path, file))
            .map_err(|error| StoreError::io(op, Some(document_id.as_str()), &error))
    }

    pub fn list_document_findings(
        &self,
        document_id: &ItemId,
    ) -> Result<DocumentFindings, StoreError> {
        const OP: Operation = Operation::ListDocumentFindings;
        let stored = self.load_findings_file(document_id, OP)?;
        let mut items = Vec::with_capacity(stored.findings.len());
        for raw in stored.findings {
            let finding = raw.to_domain_finding().ok_or_else(|| {
                StoreError::internal(OP, Some(document_id.as_str()), Cause::Corrupt)
            })?;
            items.push(finding);
        }
        Ok(DocumentFindings {
            items,
            reader_reaction: None,
        })
    }

    pub fn replace_document_findings(
        &mut self,
        update: FindingsUpdate,
    ) -> Result<Vec<Finding>, StoreError> {
        const OP: Operation = Operation::ReplaceDocumentFindings;
        let doc_id = update.document_id.clone();
        let mut stored = self.load_findings_file(&doc_id, OP)?;

        // Collect all snapshots referenced by incoming findings and persist inline snapshots first.
        let mut provided: BTreeMap<SnapshotId, Markdown> = BTreeMap::new();
        for md in update.snapshots {
            let snap_id = snapshot_id_of(md.as_str().as_bytes());
            provided.entry(snap_id).or_insert(md);
        }

        let mut required_snapshots = BTreeSet::new();
        for entry in &update.findings {
            for passage in &entry.finding.passages {
                required_snapshots.insert(passage.snapshot_id.clone());
            }
            for src in &entry.finding.what_it_read.sources {
                if let Some(ref s) = src.snapshot_id {
                    required_snapshots.insert(s.clone());
                }
            }
            for src in &entry.audit.what_it_read.sources {
                if let Some(ref s) = src.snapshot_id {
                    required_snapshots.insert(s.clone());
                }
            }
        }

        for snap_id in &required_snapshots {
            if !provided.contains_key(snap_id) && !snapshot_path(&self.disk, snap_id).is_file() {
                return Err(StoreError::NotFound);
            }
        }
        for snap_id in &required_snapshots {
            if let Some(md) = provided.get(snap_id) {
                self.write_snapshot_file(snap_id, md.as_str().as_bytes(), OP)?;
            }
        }

        // Prune reviewed_hashes if active_passage_hashes is provided.
        let active_set: Option<BTreeSet<&str>> = update
            .active_passage_hashes
            .as_ref()
            .map(|hashes| hashes.iter().map(String::as_str).collect());
        if let Some(ref active) = active_set {
            stored
                .reviewed_hashes
                .retain(|h| active.contains(h.passage_content_hash.as_str()));
        }

        let replaced_agents: BTreeSet<&str> = if update.replaced_agents.is_empty() {
            BackgroundAgent::PAUSE_AGENTS
                .iter()
                .map(|a| a.as_str())
                .collect()
        } else {
            update.replaced_agents.iter().map(|a| a.as_str()).collect()
        };
        let replaced_hashes: Option<BTreeSet<&str>> = update
            .replaced_passage_hashes
            .as_ref()
            .map(|hashes| hashes.iter().map(String::as_str).collect());

        let previously_acted_ids: BTreeSet<String> = stored
            .findings
            .iter()
            .filter(|f| f.acted_recorded)
            .map(|f| f.id.clone())
            .collect();

        let mut removed_finding_ids = Vec::new();
        let mut kept = Vec::with_capacity(stored.findings.len());
        for existing in stored.findings.drain(..) {
            let primary_hash = existing
                .passages
                .first()
                .map(|p| p.content_hash.as_str())
                .unwrap_or_default();
            let stale_passage = active_set
                .as_ref()
                .is_some_and(|active| !active.contains(primary_hash));
            let agent_matches = replaced_agents.contains(existing.agent.as_str());
            let passage_matches = replaced_hashes
                .as_ref()
                .is_none_or(|hashes| hashes.contains(primary_hash));

            if stale_passage || (agent_matches && passage_matches) {
                if let Ok(fid) = FindingId::parse(&existing.id) {
                    removed_finding_ids.push(fid);
                }
            } else {
                kept.push(existing);
            }
        }

        // Build dismissed (agent, quote_sha256) set so dismissed passages stay suppressed.
        let dismissed_keys: BTreeSet<(&str, &str)> = stored
            .dismissals
            .iter()
            .map(|d| (d.agent.as_str(), d.quote_sha256.as_str()))
            .collect();

        let mut added_owners: Vec<(FindingId, BTreeSet<SnapshotId>)> = Vec::new();
        for mut item in update.findings {
            let dismissed = item.finding.passages.iter().any(|p| {
                let qhash = quote_sha256_of(&p.quote);
                dismissed_keys.contains(&(item.finding.agent.as_str(), qhash.as_str()))
            });
            if dismissed {
                continue;
            }
            if item.finding.created_at.is_empty() {
                item.finding.created_at = self.next_timestamp();
            }
            if let Some(pos) = kept.iter().position(|f| f.id == item.finding.id.as_str()) {
                kept.remove(pos);
                removed_finding_ids.push(item.finding.id.clone());
            }
            let acted_recorded =
                item.acted_recorded || previously_acted_ids.contains(item.finding.id.as_str());
            let stored_finding =
                StoredFinding::from_domain(&item.finding, &item.audit, acted_recorded);
            let snap_ids = collect_finding_snapshot_ids(&stored_finding);
            added_owners.push((item.finding.id.clone(), snap_ids));
            kept.push(stored_finding);
        }

        // Claim snapshot ownership for newly added findings before releasing old ones
        // so shared snapshots are never prematurely deleted.
        for (fid, snap_ids) in &added_owners {
            if !snap_ids.is_empty() {
                self.add_snapshot_owners(
                    &finding_owner(&doc_id, fid),
                    snap_ids,
                    snap_ids,
                    OP,
                    fid.as_str(),
                )?;
            }
        }

        let mut retained_owners: BTreeMap<String, BTreeSet<SnapshotId>> = BTreeMap::new();
        for f in &kept {
            if let Ok(fid) = FindingId::parse(&f.id) {
                retained_owners
                    .entry(finding_owner(&doc_id, &fid))
                    .or_default()
                    .extend(collect_finding_snapshot_ids(f));
            }
        }

        stored.findings = kept;
        self.save_findings_file(&doc_id, &stored, OP)?;

        for fid in &removed_finding_ids {
            if let Some(docs) = self.finding_docs.get_mut(fid) {
                docs.remove(&doc_id);
                if docs.is_empty() {
                    self.finding_docs.remove(fid);
                }
            }
        }
        for (fid, _) in &added_owners {
            self.finding_docs
                .entry(fid.clone())
                .or_default()
                .insert(doc_id.clone());
        }

        let removed_owners: Vec<String> = removed_finding_ids
            .iter()
            .map(|fid| finding_owner(&doc_id, fid))
            .collect();
        self.release_snapshot_owners_except(
            &removed_owners,
            &retained_owners,
            OP,
            Some(doc_id.as_str()),
        )?;

        let mut result = Vec::with_capacity(stored.findings.len());
        for raw in &stored.findings {
            let finding = raw
                .to_domain_finding()
                .ok_or_else(|| StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt))?;
            result.push(finding);
        }
        Ok(result)
    }

    pub fn finding_audit(&self, id: &FindingId) -> Result<AuditRecord, StoreError> {
        const OP: Operation = Operation::FindingAudit;
        let doc_id = self
            .finding_docs
            .get(id)
            .and_then(|docs| docs.iter().next())
            .ok_or(StoreError::NotFound)?;
        let stored = self.load_findings_file(doc_id, OP)?;
        let raw = stored
            .findings
            .iter()
            .find(|f| f.id == id.as_str())
            .ok_or(StoreError::NotFound)?;
        raw.audit
            .to_domain()
            .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))
    }

    pub fn delete_finding(&mut self, id: &FindingId) -> Result<(), StoreError> {
        const OP: Operation = Operation::DeleteFinding;
        let doc_ids: Vec<ItemId> = self
            .finding_docs
            .get(id)
            .filter(|docs| !docs.is_empty())
            .map(|docs| docs.iter().cloned().collect())
            .ok_or(StoreError::NotFound)?;

        let mut removed_owners = Vec::with_capacity(doc_ids.len());
        for doc_id in &doc_ids {
            let mut stored = self.load_findings_file(doc_id, OP)?;
            let before = stored.findings.len();
            stored.findings.retain(|f| f.id != id.as_str());
            if stored.findings.len() < before {
                self.save_findings_file(doc_id, &stored, OP)?;
                removed_owners.push(finding_owner(doc_id, id));
            }
        }
        if removed_owners.is_empty() {
            return Err(StoreError::NotFound);
        }
        self.finding_docs.remove(id);
        self.release_snapshot_owners(&removed_owners, OP, Some(id.as_str()))?;
        Ok(())
    }

    pub fn list_dismissals(&self, document_id: &ItemId) -> Result<Vec<Dismissal>, StoreError> {
        const OP: Operation = Operation::ListDismissals;
        let stored = self.load_findings_file(document_id, OP)?;
        let mut items = Vec::with_capacity(stored.dismissals.len());
        for raw in stored.dismissals {
            let d = raw.to_domain().ok_or_else(|| {
                StoreError::internal(OP, Some(document_id.as_str()), Cause::Corrupt)
            })?;
            items.push(d);
        }
        Ok(items)
    }

    pub fn create_dismissal(
        &mut self,
        input: NewDismissal,
    ) -> Result<CreatedDismissal, StoreError> {
        const OP: Operation = Operation::CreateDismissal;
        let doc_id = input.document_id.clone();
        let mut stored = self.load_findings_file(&doc_id, OP)?;

        if let Some(existing) = stored.dismissals.iter().find(|d| {
            d.id == input.id.as_str()
                || (d.agent == input.agent.as_str() && d.quote_sha256 == input.quote_sha256)
        }) {
            let domain = existing
                .to_domain()
                .ok_or_else(|| StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt))?;
            return Ok(CreatedDismissal::Existing(domain));
        }

        let now = self.next_timestamp();
        let dismissal = Dismissal {
            id: input.id,
            document_id: doc_id.clone(),
            agent: input.agent,
            quote: input.quote,
            quote_sha256: input.quote_sha256,
            dismissed_at: now.clone(),
        };
        stored
            .dismissals
            .push(StoredDismissal::from_domain(&dismissal));

        // Clear any active finding for this document + agent matching the dismissed quote
        // and record durable zero-prose implicit dismissed counts for un-acted findings.
        let mut removed_ids = Vec::new();
        let mut dismissed_records: Vec<(AbTrialMode, BackgroundAgent, AbVariant)> = Vec::new();
        stored.findings.retain(|f| {
            let matches = f.agent == dismissal.agent.as_str()
                && f.passages
                    .iter()
                    .any(|p| quote_sha256_of(&p.quote) == dismissal.quote_sha256);
            if matches {
                if let Ok(fid) = FindingId::parse(&f.id) {
                    removed_ids.push(fid);
                }
                if !f.acted_recorded
                    && let Some(agent_kind) = BackgroundAgent::parse(&f.agent)
                    && let Some(wir) = f.what_it_read.to_domain()
                {
                    let variant =
                        AbVariant::from_what_it_read(&wir, f.audit.prompt_digest.as_deref(), None);
                    dismissed_records.push((agent_kind.trial_mode(), agent_kind, variant));
                }
                false
            } else {
                true
            }
        });

        self.save_findings_file(&doc_id, &stored, OP)?;
        for fid in &removed_ids {
            if let Some(docs) = self.finding_docs.get_mut(fid) {
                docs.remove(&doc_id);
                if docs.is_empty() {
                    self.finding_docs.remove(fid);
                }
            }
        }
        let owners: Vec<String> = removed_ids
            .iter()
            .map(|fid| finding_owner(&doc_id, fid))
            .collect();
        self.release_snapshot_owners(&owners, OP, Some(doc_id.as_str()))?;

        if !dismissed_records.is_empty() {
            let mut next_stats = self.ab_stats.clone();
            for (mode, agent_kind, variant) in dismissed_records {
                update_finding_outcome_stats(
                    &mut next_stats.finding_outcomes,
                    mode,
                    agent_kind,
                    &variant,
                    0,
                    1,
                    &now,
                );
            }
            let stored_stats = StoredAbStatsFile::from_domain(&next_stats);
            match self.disk.step("agent.ab_stats_write").and_then(|()| {
                write_json_atomic(&self.disk, &ab_stats_path(&self.disk), &stored_stats)
            }) {
                Ok(()) => {
                    self.ab_stats = next_stats;
                }
                Err(error) => {
                    tracing::warn!(
                        operation = ?OP,
                        id = doc_id.as_str(),
                        error_kind = ?error.kind(),
                        "dismissal saved, but failed to persist implicit dismissal statistics"
                    );
                }
            }
        }

        Ok(CreatedDismissal::New(dismissal))
    }

    pub fn delete_dismissal(
        &mut self,
        document_id: &ItemId,
        id: &DismissalId,
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::DeleteDismissal;
        let mut stored = self.load_findings_file(document_id, OP)?;
        let before = stored.dismissals.len();
        stored.dismissals.retain(|d| d.id != id.as_str());
        if stored.dismissals.len() == before {
            return Err(StoreError::NotFound);
        }
        self.save_findings_file(document_id, &stored, OP)?;
        Ok(())
    }

    pub fn reviewed_hashes(
        &self,
        document_id: &ItemId,
    ) -> Result<Vec<ReviewedPassageHash>, StoreError> {
        const OP: Operation = Operation::ReviewedHashes;
        let stored = self.load_findings_file(document_id, OP)?;
        let mut items = Vec::with_capacity(stored.reviewed_hashes.len());
        for raw in stored.reviewed_hashes {
            let entry = raw.to_domain().ok_or_else(|| {
                StoreError::internal(OP, Some(document_id.as_str()), Cause::Corrupt)
            })?;
            items.push(entry);
        }
        Ok(items)
    }

    pub fn record_reviewed_hashes(
        &mut self,
        document_id: &ItemId,
        hashes: Vec<ReviewedPassageHash>,
        active_passage_hashes: Option<Vec<String>>,
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::RecordReviewedHashes;
        let mut stored = self.load_findings_file(document_id, OP)?;

        if let Some(ref active) = active_passage_hashes {
            let active_set: BTreeSet<&str> = active.iter().map(String::as_str).collect();
            stored
                .reviewed_hashes
                .retain(|h| active_set.contains(h.passage_content_hash.as_str()));
        }

        for mut entry in hashes {
            if entry.reviewed_at.is_empty() {
                entry.reviewed_at = self.next_timestamp();
            }
            let raw = StoredReviewedPassageHash::from_domain(&entry);
            if let Some(existing) = stored.reviewed_hashes.iter_mut().find(|h| {
                h.passage_content_hash == raw.passage_content_hash
                    && h.agent == raw.agent
                    && h.prompt_version == raw.prompt_version
            }) {
                existing.reviewed_at = raw.reviewed_at;
            } else {
                stored.reviewed_hashes.push(raw);
            }
        }

        self.save_findings_file(document_id, &stored, OP)?;
        Ok(())
    }

    pub fn get_settings(&self) -> AgentSettings {
        self.settings.clone()
    }

    pub fn replace_settings(
        &mut self,
        settings: AgentSettings,
    ) -> Result<AgentSettings, StoreError> {
        const OP: Operation = Operation::ReplaceSettings;
        let stored = StoredAgentSettings::from_domain(&settings);
        self.disk
            .step("agent.settings_write")
            .and_then(|()| write_json_atomic(&self.disk, &settings_path(&self.disk), &stored))
            .map_err(|error| StoreError::io(OP, None, &error))?;
        self.settings = settings.clone();
        Ok(settings)
    }

    pub fn get_ab_stats(&self) -> AbStats {
        self.ab_stats.clone()
    }

    fn save_ab_stats(&self, op: Operation) -> Result<(), StoreError> {
        let stored = StoredAbStatsFile::from_domain(&self.ab_stats);
        self.disk
            .step("agent.ab_stats_write")
            .and_then(|()| write_json_atomic(&self.disk, &ab_stats_path(&self.disk), &stored))
            .map_err(|error| StoreError::io(op, None, &error))
    }

    pub fn record_ab_outcome(&mut self, input: NewAbOutcome) -> Result<AbStats, StoreError> {
        const OP: Operation = Operation::RecordAbOutcome;
        let now = self.next_timestamp();

        let mut next_stats = self.ab_stats.clone();
        // Update baseline variant aggregate.
        let (base_w, base_l, base_t, chal_w, chal_l, chal_t) = match input.outcome {
            AbOutcome::Baseline => (1, 0, 0, 0, 1, 0),
            AbOutcome::Challenger => (0, 1, 0, 1, 0, 0),
            AbOutcome::Tie => (0, 0, 1, 0, 0, 1),
        };
        update_variant_stats(
            &mut next_stats.variants,
            input.mode,
            &input.baseline,
            base_w,
            base_l,
            base_t,
            input.baseline_first_token_ms,
            input.baseline_total_ms,
        );
        update_variant_stats(
            &mut next_stats.variants,
            input.mode,
            &input.challenger,
            chal_w,
            chal_l,
            chal_t,
            input.challenger_first_token_ms,
            input.challenger_total_ms,
        );
        update_matchup_stats(&mut next_stats.matchups, &input, &now);

        let stored = StoredAbStatsFile::from_domain(&next_stats);
        self.disk
            .step("agent.ab_stats_write")
            .and_then(|()| write_json_atomic(&self.disk, &ab_stats_path(&self.disk), &stored))
            .map_err(|error| StoreError::io(OP, None, &error))?;
        self.ab_stats = next_stats;

        // If this outcome belongs to the active persisted trial, increment its completed count
        // and stop it automatically if it reached `max_samples` or `ends_at`.
        if let Some(ref trial_id) = input.trial_id
            && let Some(ref mut trial) = self.settings.active_ab_trial
            && trial.trial_id == *trial_id
        {
            trial.completed_samples = trial.completed_samples.saturating_add(1);
            if trial.active {
                if trial
                    .max_samples
                    .is_some_and(|max| trial.completed_samples >= max)
                {
                    trial.active = false;
                    trial.ended_reason = Some(AbTrialEndedReason::CountReached);
                    trial.ended_at = Some(now);
                } else if trial
                    .ends_at
                    .as_deref()
                    .is_some_and(|ends| now.as_str() >= ends)
                {
                    trial.active = false;
                    trial.ended_reason = Some(AbTrialEndedReason::PeriodEnded);
                    trial.ended_at = Some(now);
                }
            }
            let updated_settings = self.settings.clone();
            self.replace_settings(updated_settings)?;
        }

        Ok(self.ab_stats.clone())
    }

    pub fn record_finding_acted(
        &mut self,
        id: &FindingId,
        fallback_prompts: &FindingFallbackPrompts,
    ) -> Result<AbStats, StoreError> {
        const OP: Operation = Operation::RecordFindingActed;
        let doc_ids: Vec<ItemId> = self
            .finding_docs
            .get(id)
            .filter(|docs| !docs.is_empty())
            .map(|docs| docs.iter().cloned().collect())
            .ok_or(StoreError::NotFound)?;

        let mut loaded_files = Vec::with_capacity(doc_ids.len());
        let mut any_found = false;
        let mut any_acted = false;
        for doc_id in &doc_ids {
            let stored = self.load_findings_file(doc_id, OP)?;
            if let Some(target) = stored.findings.iter().find(|f| f.id == id.as_str()) {
                any_found = true;
                if target.acted_recorded {
                    any_acted = true;
                }
            }
            loaded_files.push((doc_id.clone(), stored));
        }
        if !any_found {
            return Err(StoreError::NotFound);
        }
        if any_acted {
            for (doc_id, mut stored) in loaded_files {
                let mut changed = false;
                for f in &mut stored.findings {
                    if f.id == id.as_str() && !f.acted_recorded {
                        f.acted_recorded = true;
                        changed = true;
                    }
                }
                if changed {
                    self.save_findings_file(&doc_id, &stored, OP)?;
                }
            }
            return Ok(self.ab_stats.clone());
        }

        let first_target = loaded_files
            .iter()
            .find_map(|(_, stored)| stored.findings.iter().find(|f| f.id == id.as_str()))
            .ok_or(StoreError::NotFound)?;

        let agent_kind = BackgroundAgent::parse(&first_target.agent)
            .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
        let wir = first_target
            .what_it_read
            .to_domain()
            .ok_or_else(|| StoreError::internal(OP, Some(id.as_str()), Cause::Corrupt))?;
        let mode = agent_kind.trial_mode();
        let variant = AbVariant::from_what_it_read(
            &wir,
            first_target.audit.prompt_digest.as_deref(),
            fallback_prompts.for_mode(mode),
        );
        let now = self.next_timestamp();
        let mut next_stats = self.ab_stats.clone();
        update_finding_outcome_stats(
            &mut next_stats.finding_outcomes,
            mode,
            agent_kind,
            &variant,
            1,
            0,
            &now,
        );

        for (doc_id, mut stored) in loaded_files {
            let mut changed = false;
            for f in &mut stored.findings {
                if f.id == id.as_str() && !f.acted_recorded {
                    f.acted_recorded = true;
                    changed = true;
                }
            }
            if changed {
                self.save_findings_file(&doc_id, &stored, OP)?;
            }
        }

        let stored_stats = StoredAbStatsFile::from_domain(&next_stats);
        self.disk
            .step("agent.ab_stats_write")
            .and_then(|()| write_json_atomic(&self.disk, &ab_stats_path(&self.disk), &stored_stats))
            .map_err(|error| StoreError::io(OP, Some(id.as_str()), &error))?;
        self.ab_stats = next_stats;

        Ok(self.ab_stats.clone())
    }

    pub fn record_turn_suggestion_outcome(
        &mut self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
        outcome: SuggestionOutcome,
        fallback_prompt: Option<(&str, &str)>,
    ) -> Result<AbStats, StoreError> {
        const OP: Operation = Operation::RecordTurnSuggestionOutcome;
        let mut stored = self.load_thread_file(thread_id, OP)?;
        let Some(stored_turn) = stored.turns.iter_mut().find(|t| t.id == turn_id.as_str()) else {
            return Err(StoreError::NotFound);
        };
        if stored_turn.status != StoredTurnStatus::Completed {
            return Err(StoreError::Conflict(Conflict::StreamActive));
        }

        let previous = stored_turn
            .suggestion_outcome
            .as_deref()
            .and_then(SuggestionOutcome::parse);
        if previous == Some(outcome) {
            return Ok(self.ab_stats.clone());
        }

        let wir = stored_turn
            .what_it_read
            .to_domain()
            .ok_or_else(|| StoreError::internal(OP, Some(thread_id.as_str()), Cause::Corrupt))?;
        let variant = AbVariant::from_what_it_read(
            &wir,
            stored_turn.audit.prompt_digest.as_deref(),
            fallback_prompt,
        );
        let now = self.next_timestamp();
        let mut next_stats = self.ab_stats.clone();
        update_suggestion_outcome_stats(
            &mut next_stats.suggestion_outcomes,
            AbTrialMode::Conversation,
            &variant,
            previous,
            outcome,
            &now,
        );

        stored_turn.suggestion_outcome = Some(outcome.as_str().to_owned());
        self.save_thread_file(thread_id, &stored, OP)?;

        let stored_stats = StoredAbStatsFile::from_domain(&next_stats);
        self.disk
            .step("agent.ab_stats_write")
            .and_then(|()| write_json_atomic(&self.disk, &ab_stats_path(&self.disk), &stored_stats))
            .map_err(|error| StoreError::io(OP, Some(thread_id.as_str()), &error))?;
        self.ab_stats = next_stats;

        Ok(self.ab_stats.clone())
    }

    pub fn delete_thread(&mut self, id: &ThreadId) -> Result<(), StoreError> {
        const OP: Operation = Operation::DeleteThread;
        if !self.threads.contains_key(id) {
            return Err(StoreError::NotFound);
        }

        let path = thread_file_path(&self.disk, id);
        self.disk
            .step("agent.thread_delete")
            .and_then(|()| match fs::remove_file(&path) {
                Ok(()) => sync_dir(disk::parent(&path)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            })
            .map_err(|error| StoreError::io(OP, Some(id.as_str()), &error))?;

        self.threads.remove(id);
        self.save_threads_index(OP, Some(id.as_str()))?;

        // Decrement snapshot references and immediately delete any snapshot
        // that belonged to this thread and now has zero remaining owners.
        self.release_snapshot_owners(&[thread_owner(id)], OP, Some(id.as_str()))?;
        Ok(())
    }

    pub fn on_documents_deleted(
        &mut self,
        document_ids: &[ItemId],
        deleted_book_roots: &[ItemId],
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::OnDocumentsDeleted;
        if document_ids.is_empty() && deleted_book_roots.is_empty() {
            return Ok(());
        }
        let deleted_set: BTreeSet<&ItemId> = document_ids.iter().collect();
        let affected: Vec<ThreadId> = self
            .threads
            .values()
            .filter(|thread| !thread.document_deleted && deleted_set.contains(&thread.document_id))
            .map(|thread| thread.id.clone())
            .collect();

        if !affected.is_empty() {
            for thread_id in &affected {
                let mut stored = self.load_thread_file(thread_id, OP)?;
                stored.thread.document_deleted = true;
                self.save_thread_file(thread_id, &stored, OP)?;
                if let Some(summary) = self.threads.get_mut(thread_id) {
                    summary.document_deleted = true;
                }
            }
            self.save_threads_index(OP, None)?;
        }

        // Clear document-owned findings, dismissals, and reviewed hashes, and
        // GC snapshots referenced only by those findings.
        let mut removed_owners = Vec::new();
        for doc_id in document_ids {
            let path = findings_file_path(&self.disk, doc_id);
            if path.is_file() {
                let stored = self.load_findings_file(doc_id, OP)?;
                for f in &stored.findings {
                    if let Ok(fid) = FindingId::parse(&f.id) {
                        if let Some(docs) = self.finding_docs.get_mut(&fid) {
                            docs.remove(doc_id);
                            if docs.is_empty() {
                                self.finding_docs.remove(&fid);
                            }
                        }
                        removed_owners.push(finding_owner(doc_id, &fid));
                    }
                }
                self.disk
                    .step("agent.findings_delete")
                    .and_then(|()| match fs::remove_file(&path) {
                        Ok(()) => sync_dir(disk::parent(&path)),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(error),
                    })
                    .map_err(|error| StoreError::io(OP, Some(doc_id.as_str()), &error))?;
            }
        }
        self.release_snapshot_owners(&removed_owners, OP, None)?;

        // Remove deleted book root directories and deleted documents' artifact slices.
        let deleted_roots_set: BTreeSet<&ItemId> = deleted_book_roots.iter().collect();
        for root_id in deleted_book_roots {
            let book_dir = artifact_book_dir(&self.disk, root_id);
            if book_dir.exists() {
                self.disk
                    .step("agent.artifact_book_delete")
                    .and_then(|()| disk::remove_entry(&book_dir))
                    .map_err(|error| StoreError::io(OP, Some(root_id.as_str()), &error))?;
            }
            self.entry_refs.retain(|_, r| &r.book_root_id != root_id);
        }

        if !document_ids.is_empty() {
            let book_roots = self.list_artifact_book_roots()?;
            for book_root_id in book_roots {
                if deleted_roots_set.contains(&book_root_id) {
                    continue;
                }
                let mut touched = false;
                for doc_id in document_ids {
                    let slice_path = artifact_slice_path(&self.disk, &book_root_id, doc_id);
                    if slice_path.is_file() {
                        self.disk
                            .step("agent.artifact_slice_delete")
                            .and_then(|()| match fs::remove_file(&slice_path) {
                                Ok(()) => sync_dir(disk::parent(&slice_path)),
                                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                                Err(error) => Err(error),
                            })
                            .map_err(|error| StoreError::io(OP, Some(doc_id.as_str()), &error))?;
                        touched = true;
                    }
                }
                if touched {
                    self.cleanup_empty_artifact_book_dir(&book_root_id, OP)?;
                    self.rebuild_book_entry_refs(&book_root_id, OP)?;
                }
            }
        }
        Ok(())
    }

    fn load_document_slices_file(
        &self,
        book_root_id: &ItemId,
        document_id: &ItemId,
        op: Operation,
    ) -> Result<StoredDocumentSlicesFile, StoreError> {
        let path = artifact_slice_path(&self.disk, book_root_id, document_id);
        match disk::read_stable(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| StoreError::internal(op, Some(document_id.as_str()), Cause::Corrupt)),
            Err(ReadFailure::Missing) => Ok(StoredDocumentSlicesFile::default()),
            Err(ReadFailure::Unstable) => Err(StoreError::internal(
                op,
                Some(document_id.as_str()),
                Cause::Unstable,
            )),
            Err(ReadFailure::Io(error)) => {
                Err(StoreError::io(op, Some(document_id.as_str()), &error))
            }
        }
    }

    fn save_document_slices_file(
        &self,
        book_root_id: &ItemId,
        document_id: &ItemId,
        file: &StoredDocumentSlicesFile,
        op: Operation,
    ) -> Result<(), StoreError> {
        let path = artifact_slice_path(&self.disk, book_root_id, document_id);
        if file.slices.is_empty() {
            return self
                .disk
                .step("agent.artifact_slice_delete")
                .and_then(|()| match fs::remove_file(&path) {
                    Ok(()) => sync_dir(disk::parent(&path)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error),
                })
                .map_err(|error| StoreError::io(op, Some(document_id.as_str()), &error));
        }
        let dir = artifact_slices_dir(&self.disk, book_root_id);
        fs::create_dir_all(&dir)
            .map_err(|error| StoreError::io(op, Some(book_root_id.as_str()), &error))?;
        self.disk
            .step("agent.artifact_slice_write")
            .and_then(|()| write_json_atomic(&self.disk, &path, file))
            .map_err(|error| StoreError::io(op, Some(document_id.as_str()), &error))
    }

    fn load_overlays_file(
        &self,
        book_root_id: &ItemId,
        op: Operation,
    ) -> Result<StoredArtifactOverlaysFile, StoreError> {
        let path = artifact_overlays_path(&self.disk, book_root_id);
        match disk::read_stable(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| StoreError::internal(op, Some(book_root_id.as_str()), Cause::Corrupt)),
            Err(ReadFailure::Missing) => Ok(StoredArtifactOverlaysFile::default()),
            Err(ReadFailure::Unstable) => Err(StoreError::internal(
                op,
                Some(book_root_id.as_str()),
                Cause::Unstable,
            )),
            Err(ReadFailure::Io(error)) => {
                Err(StoreError::io(op, Some(book_root_id.as_str()), &error))
            }
        }
    }

    fn save_overlays_file(
        &self,
        book_root_id: &ItemId,
        file: &StoredArtifactOverlaysFile,
        op: Operation,
    ) -> Result<(), StoreError> {
        let path = artifact_overlays_path(&self.disk, book_root_id);
        if file.overrides.is_empty()
            && file.suppressions.is_empty()
            && file.open_thread_states.is_empty()
        {
            return self
                .disk
                .step("agent.artifact_overlays_delete")
                .and_then(|()| match fs::remove_file(&path) {
                    Ok(()) => sync_dir(disk::parent(&path)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(error),
                })
                .map_err(|error| StoreError::io(op, Some(book_root_id.as_str()), &error));
        }
        let dir = artifact_book_dir(&self.disk, book_root_id);
        fs::create_dir_all(&dir)
            .map_err(|error| StoreError::io(op, Some(book_root_id.as_str()), &error))?;
        self.disk
            .step("agent.artifact_overlays_write")
            .and_then(|()| write_json_atomic(&self.disk, &path, file))
            .map_err(|error| StoreError::io(op, Some(book_root_id.as_str()), &error))
    }

    fn cleanup_empty_artifact_book_dir(
        &self,
        book_root_id: &ItemId,
        op: Operation,
    ) -> Result<(), StoreError> {
        let slices_dir = artifact_slices_dir(&self.disk, book_root_id);
        if slices_dir.is_dir() {
            let empty = fs::read_dir(&slices_dir)
                .map_err(|error| StoreError::io(op, Some(book_root_id.as_str()), &error))?
                .next()
                .is_none();
            if empty {
                let _ = fs::remove_dir(&slices_dir);
            }
        }
        let book_dir = artifact_book_dir(&self.disk, book_root_id);
        if book_dir.is_dir() {
            let empty = fs::read_dir(&book_dir)
                .map_err(|error| StoreError::io(op, Some(book_root_id.as_str()), &error))?
                .next()
                .is_none();
            if empty {
                let _ = fs::remove_dir(&book_dir);
            }
        }
        Ok(())
    }

    fn rebuild_book_entry_refs(
        &mut self,
        book_root_id: &ItemId,
        op: Operation,
    ) -> Result<(), StoreError> {
        self.entry_refs
            .retain(|_, r| &r.book_root_id != book_root_id);
        for slice in self.list_artifact_slices(book_root_id, None)? {
            for entry in slice.entries {
                self.entry_refs.insert(
                    entry.entry_id.clone(),
                    ArtifactEntryRef {
                        entry_id: entry.entry_id,
                        book_root_id: book_root_id.clone(),
                        artifact_kind: slice.artifact_kind,
                        entry_key: entry.entry_key,
                    },
                );
            }
        }
        let overlays = self.load_overlays_file(book_root_id, op)?;
        for ov in overlays.overrides {
            if let (Ok(entry_id), Some(kind)) = (
                ArtifactEntryId::parse(&ov.entry_id),
                ArtifactKind::parse(&ov.artifact_kind),
            ) {
                self.entry_refs.insert(
                    entry_id.clone(),
                    ArtifactEntryRef {
                        entry_id,
                        book_root_id: book_root_id.clone(),
                        artifact_kind: kind,
                        entry_key: ov.entry_key,
                    },
                );
            }
        }
        for sup in overlays.suppressions {
            if let (Ok(entry_id), Some(kind)) = (
                ArtifactEntryId::parse(&sup.entry_id),
                ArtifactKind::parse(&sup.artifact_kind),
            ) {
                self.entry_refs.insert(
                    entry_id.clone(),
                    ArtifactEntryRef {
                        entry_id,
                        book_root_id: book_root_id.clone(),
                        artifact_kind: kind,
                        entry_key: sup.entry_key,
                    },
                );
            }
        }
        for st in overlays.open_thread_states {
            if let Ok(entry_id) = ArtifactEntryId::parse(&st.entry_id) {
                self.entry_refs.insert(
                    entry_id.clone(),
                    ArtifactEntryRef {
                        entry_id,
                        book_root_id: book_root_id.clone(),
                        artifact_kind: ArtifactKind::OpenThreads,
                        entry_key: st.entry_key,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn list_artifact_book_roots(&self) -> Result<Vec<ItemId>, StoreError> {
        const OP: Operation = Operation::ListArtifactBookRoots;
        let mut roots = Vec::new();
        let dir = artifacts_dir(&self.disk);
        if !dir.is_dir() {
            return Ok(roots);
        }
        for entry in fs::read_dir(&dir).map_err(|error| StoreError::io(OP, None, &error))? {
            let entry = entry.map_err(|error| StoreError::io(OP, None, &error))?;
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            if let Some(name) = name.to_str()
                && let Ok(book_root_id) = ItemId::parse(name)
            {
                roots.push(book_root_id);
            }
        }
        roots.sort();
        Ok(roots)
    }

    pub fn list_artifact_slices(
        &self,
        book_root_id: &ItemId,
        kind: Option<ArtifactKind>,
    ) -> Result<Vec<ArtifactSlice>, StoreError> {
        const OP: Operation = Operation::ListArtifactSlices;
        let slices_dir = artifact_slices_dir(&self.disk, book_root_id);
        if !slices_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut doc_ids = Vec::new();
        for entry in fs::read_dir(&slices_dir)
            .map_err(|error| StoreError::io(OP, Some(book_root_id.as_str()), &error))?
        {
            let entry =
                entry.map_err(|error| StoreError::io(OP, Some(book_root_id.as_str()), &error))?;
            let name = entry.file_name();
            if let Some(name) = name.to_str()
                && let Some(stem) = name.strip_suffix(".json")
                && let Ok(doc_id) = ItemId::parse(stem)
            {
                doc_ids.push(doc_id);
            }
        }
        doc_ids.sort();
        let mut out = Vec::new();
        for doc_id in doc_ids {
            let stored = self.load_document_slices_file(book_root_id, &doc_id, OP)?;
            for raw in stored.slices {
                let slice = raw.to_domain().ok_or_else(|| {
                    StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt)
                })?;
                if kind.is_none_or(|k| k == slice.artifact_kind) {
                    out.push(slice);
                }
            }
        }
        Ok(out)
    }

    pub fn replace_artifact_slice(&mut self, mut slice: ArtifactSlice) -> Result<(), StoreError> {
        const OP: Operation = Operation::ReplaceArtifactSlice;
        if slice.extracted_at.is_empty() {
            slice.extracted_at = self.next_timestamp();
        }
        // Normalize entry_ids deterministically under slice.book_root_id.
        for entry in &mut slice.entries {
            entry.entry_id =
                artifact_entry_id_of(&slice.book_root_id, slice.artifact_kind, &entry.entry_key);
        }
        let mut stored =
            self.load_document_slices_file(&slice.book_root_id, &slice.document_id, OP)?;
        let kind_str = slice.artifact_kind.as_str();
        stored.slices.retain(|s| s.artifact_kind != kind_str);
        stored.slices.push(StoredArtifactSlice::from_domain(&slice));
        self.save_document_slices_file(&slice.book_root_id, &slice.document_id, &stored, OP)?;
        self.rebuild_book_entry_refs(&slice.book_root_id, OP)?;
        Ok(())
    }

    pub fn list_artifact_overlays(
        &self,
        book_root_id: &ItemId,
    ) -> Result<ArtifactOverlays, StoreError> {
        const OP: Operation = Operation::ListArtifactOverlays;
        let stored = self.load_overlays_file(book_root_id, OP)?;
        stored
            .to_domain()
            .ok_or_else(|| StoreError::internal(OP, Some(book_root_id.as_str()), Cause::Corrupt))
    }

    pub fn resolve_artifact_entry(
        &self,
        entry_id: &ArtifactEntryId,
    ) -> Result<ArtifactEntryRef, StoreError> {
        self.entry_refs
            .get(entry_id)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    pub fn replace_artifact_override(
        &mut self,
        mut entry: ArtifactOverride,
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::ReplaceArtifactOverride;
        if entry.edited_at.is_empty() {
            entry.edited_at = self.next_timestamp();
        }
        entry.entry_id =
            artifact_entry_id_of(&entry.book_root_id, entry.artifact_kind, &entry.entry_key);
        let mut stored = self.load_overlays_file(&entry.book_root_id, OP)?;
        stored.overrides.retain(|o| {
            !(o.artifact_kind == entry.artifact_kind.as_str() && o.entry_key == entry.entry_key)
        });
        // Editing an entry explicitly lifts any prior deletion suppression on the same key.
        stored.suppressions.retain(|s| {
            !(s.artifact_kind == entry.artifact_kind.as_str() && s.entry_key == entry.entry_key)
        });
        stored
            .overrides
            .push(StoredArtifactOverride::from_domain(&entry));
        self.save_overlays_file(&entry.book_root_id, &stored, OP)?;
        self.entry_refs.insert(
            entry.entry_id.clone(),
            ArtifactEntryRef {
                entry_id: entry.entry_id,
                book_root_id: entry.book_root_id,
                artifact_kind: entry.artifact_kind,
                entry_key: entry.entry_key,
            },
        );
        Ok(())
    }

    pub fn delete_artifact_override(
        &mut self,
        entry_id: &ArtifactEntryId,
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::DeleteArtifactOverride;
        let entry_ref = self
            .entry_refs
            .get(entry_id)
            .cloned()
            .ok_or(StoreError::NotFound)?;
        let mut stored = self.load_overlays_file(&entry_ref.book_root_id, OP)?;
        let before = stored.overrides.len();
        stored.overrides.retain(|o| o.entry_id != entry_id.as_str());
        if stored.overrides.len() == before {
            return Err(StoreError::NotFound);
        }
        self.save_overlays_file(&entry_ref.book_root_id, &stored, OP)?;
        self.cleanup_empty_artifact_book_dir(&entry_ref.book_root_id, OP)?;
        self.rebuild_book_entry_refs(&entry_ref.book_root_id, OP)?;
        Ok(())
    }

    pub fn suppress_artifact_entry(
        &mut self,
        mut suppression: ArtifactSuppression,
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::SuppressArtifactEntry;
        if suppression.deleted_at.is_empty() {
            suppression.deleted_at = self.next_timestamp();
        }
        suppression.entry_id = artifact_entry_id_of(
            &suppression.book_root_id,
            suppression.artifact_kind,
            &suppression.entry_key,
        );
        let mut stored = self.load_overlays_file(&suppression.book_root_id, OP)?;
        // Deleting an entry removes any writer override and records/merges suppression citations.
        stored.overrides.retain(|o| {
            !(o.artifact_kind == suppression.artifact_kind.as_str()
                && o.entry_key == suppression.entry_key)
        });
        let mut citations: BTreeSet<SuppressedCitation> =
            suppression.suppressed_citations.into_iter().collect();
        if let Some(existing) = stored.suppressions.iter().find(|s| {
            s.artifact_kind == suppression.artifact_kind.as_str()
                && s.entry_key == suppression.entry_key
        }) {
            for c in &existing.suppressed_citations {
                if let Some(dom) = c.to_domain() {
                    citations.insert(dom);
                }
            }
        }
        stored.suppressions.retain(|s| {
            !(s.artifact_kind == suppression.artifact_kind.as_str()
                && s.entry_key == suppression.entry_key)
        });
        let merged = ArtifactSuppression {
            entry_id: suppression.entry_id.clone(),
            book_root_id: suppression.book_root_id.clone(),
            artifact_kind: suppression.artifact_kind,
            entry_key: suppression.entry_key.clone(),
            suppressed_citations: citations.into_iter().collect(),
            deleted_at: suppression.deleted_at,
        };
        stored
            .suppressions
            .push(StoredArtifactSuppression::from_domain(&merged));
        self.save_overlays_file(&suppression.book_root_id, &stored, OP)?;
        self.entry_refs.insert(
            merged.entry_id.clone(),
            ArtifactEntryRef {
                entry_id: merged.entry_id,
                book_root_id: merged.book_root_id,
                artifact_kind: merged.artifact_kind,
                entry_key: merged.entry_key,
            },
        );
        Ok(())
    }

    pub fn replace_open_thread_state(
        &mut self,
        mut state: OpenThreadState,
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::ReplaceOpenThreadState;
        if state.updated_at.is_empty() {
            state.updated_at = self.next_timestamp();
        }
        state.entry_id = artifact_entry_id_of(
            &state.book_root_id,
            ArtifactKind::OpenThreads,
            &state.entry_key,
        );
        let mut stored = self.load_overlays_file(&state.book_root_id, OP)?;
        stored
            .open_thread_states
            .retain(|s| s.entry_key != state.entry_key);
        stored
            .open_thread_states
            .push(StoredOpenThreadState::from_domain(&state));
        self.save_overlays_file(&state.book_root_id, &stored, OP)?;
        self.entry_refs.insert(
            state.entry_id.clone(),
            ArtifactEntryRef {
                entry_id: state.entry_id,
                book_root_id: state.book_root_id,
                artifact_kind: ArtifactKind::OpenThreads,
                entry_key: state.entry_key,
            },
        );
        Ok(())
    }

    /// Re-scopes living-artifact slices and writer overlays when documents or
    /// folders move across book boundaries (ADR 0014).
    pub fn on_items_moved(
        &mut self,
        moves: &[BookScopeChange],
        retired_book_roots: &[ItemId],
    ) -> Result<(), StoreError> {
        const OP: Operation = Operation::OnItemsMoved;
        if moves.is_empty() && retired_book_roots.is_empty() {
            return Ok(());
        }

        // Group moves by old_book_root_id.
        let mut moves_by_old: BTreeMap<ItemId, Vec<&BookScopeChange>> = BTreeMap::new();
        let mut affected_roots: BTreeSet<ItemId> = BTreeSet::new();
        for mv in moves {
            if mv.old_book_root_id == mv.new_book_root_id {
                continue;
            }
            moves_by_old
                .entry(mv.old_book_root_id.clone())
                .or_default()
                .push(mv);
            affected_roots.insert(mv.old_book_root_id.clone());
            affected_roots.insert(mv.new_book_root_id.clone());
        }
        let retired_set: BTreeSet<ItemId> = retired_book_roots.iter().cloned().collect();
        for root in &retired_set {
            affected_roots.insert(root.clone());
        }

        // 1. Move each moved document's slices and record which (kind, entry_key)
        //    moved to which destination book root(s).
        let mut moved_key_dests: BTreeMap<(ItemId, ArtifactKind, String), BTreeSet<ItemId>> =
            BTreeMap::new();
        let mut doc_dest_by_old: BTreeMap<(ItemId, ItemId), ItemId> = BTreeMap::new();

        for (old_root, group) in &moves_by_old {
            for mv in group {
                doc_dest_by_old.insert(
                    (old_root.clone(), mv.document_id.clone()),
                    mv.new_book_root_id.clone(),
                );
                let slice_path = artifact_slice_path(&self.disk, old_root, &mv.document_id);
                if !slice_path.is_file() {
                    continue;
                }
                let old_file = self.load_document_slices_file(old_root, &mv.document_id, OP)?;
                if old_file.slices.is_empty() {
                    continue;
                }
                let mut dest_file =
                    self.load_document_slices_file(&mv.new_book_root_id, &mv.document_id, OP)?;
                for raw in old_file.slices {
                    let Some(mut slice) = raw.to_domain() else {
                        return Err(StoreError::internal(
                            OP,
                            Some(mv.document_id.as_str()),
                            Cause::Corrupt,
                        ));
                    };
                    slice.book_root_id = mv.new_book_root_id.clone();
                    for entry in &mut slice.entries {
                        entry.entry_id = artifact_entry_id_of(
                            &mv.new_book_root_id,
                            slice.artifact_kind,
                            &entry.entry_key,
                        );
                        moved_key_dests
                            .entry((
                                old_root.clone(),
                                slice.artifact_kind,
                                entry.entry_key.clone(),
                            ))
                            .or_default()
                            .insert(mv.new_book_root_id.clone());
                    }
                    let kind_str = slice.artifact_kind.as_str();
                    dest_file.slices.retain(|s| s.artifact_kind != kind_str);
                    dest_file
                        .slices
                        .push(StoredArtifactSlice::from_domain(&slice));
                }
                self.save_document_slices_file(
                    &mv.new_book_root_id,
                    &mv.document_id,
                    &dest_file,
                    OP,
                )?;
                // Remove old slice file after destination write succeeds.
                self.save_document_slices_file(
                    old_root,
                    &mv.document_id,
                    &StoredDocumentSlicesFile::default(),
                    OP,
                )?;
            }
        }

        // 2. Migrate overlays for every affected source book root (retired or surviving).
        let source_roots: BTreeSet<ItemId> = moves_by_old
            .keys()
            .cloned()
            .chain(retired_set.iter().cloned())
            .collect();

        for old_root in source_roots {
            let old_overlays = self
                .load_overlays_file(&old_root, OP)?
                .to_domain()
                .ok_or_else(|| StoreError::internal(OP, Some(old_root.as_str()), Cause::Corrupt))?;
            if old_overlays.overrides.is_empty()
                && old_overlays.suppressions.is_empty()
                && old_overlays.open_thread_states.is_empty()
            {
                self.cleanup_empty_artifact_book_dir(&old_root, OP)?;
                continue;
            }

            let is_retired = retired_set.contains(&old_root);
            let unique_retired_dest = if is_retired {
                let dests: BTreeSet<ItemId> = moves_by_old
                    .get(&old_root)
                    .into_iter()
                    .flatten()
                    .map(|m| m.new_book_root_id.clone())
                    .collect();
                if dests.len() == 1 {
                    dests.into_iter().next()
                } else {
                    None
                }
            } else {
                None
            };

            // Determine remaining cited keys in old_root when surviving.
            let remaining_keys: BTreeSet<(ArtifactKind, String)> = if is_retired {
                BTreeSet::new()
            } else {
                self.list_artifact_slices(&old_root, None)?
                    .into_iter()
                    .flat_map(|s| {
                        let k = s.artifact_kind;
                        s.entries.into_iter().map(move |e| (k, e.entry_key))
                    })
                    .collect()
            };

            let mut keep_overrides = Vec::new();
            let mut migrate_overrides: BTreeMap<ItemId, Vec<ArtifactOverride>> = BTreeMap::new();
            for ov in old_overlays.overrides {
                let target = if is_retired {
                    unique_retired_dest.clone().or_else(|| {
                        moved_key_dests
                            .get(&(old_root.clone(), ov.artifact_kind, ov.entry_key.clone()))
                            .filter(|s| s.len() == 1)
                            .and_then(|s| s.iter().next().cloned())
                    })
                } else if !remaining_keys.contains(&(ov.artifact_kind, ov.entry_key.clone())) {
                    moved_key_dests
                        .get(&(old_root.clone(), ov.artifact_kind, ov.entry_key.clone()))
                        .filter(|s| s.len() == 1)
                        .and_then(|s| s.iter().next().cloned())
                } else {
                    None
                };
                if let Some(dest) = target {
                    migrate_overrides.entry(dest).or_default().push(ov);
                } else if !is_retired {
                    keep_overrides.push(ov);
                }
            }

            let mut keep_states = Vec::new();
            let mut migrate_states: BTreeMap<ItemId, Vec<OpenThreadState>> = BTreeMap::new();
            for st in old_overlays.open_thread_states {
                let target = if is_retired {
                    unique_retired_dest.clone().or_else(|| {
                        moved_key_dests
                            .get(&(
                                old_root.clone(),
                                ArtifactKind::OpenThreads,
                                st.entry_key.clone(),
                            ))
                            .filter(|s| s.len() == 1)
                            .and_then(|s| s.iter().next().cloned())
                    })
                } else if !remaining_keys
                    .contains(&(ArtifactKind::OpenThreads, st.entry_key.clone()))
                {
                    moved_key_dests
                        .get(&(
                            old_root.clone(),
                            ArtifactKind::OpenThreads,
                            st.entry_key.clone(),
                        ))
                        .filter(|s| s.len() == 1)
                        .and_then(|s| s.iter().next().cloned())
                } else {
                    None
                };
                if let Some(dest) = target {
                    migrate_states.entry(dest).or_default().push(st);
                } else if !is_retired {
                    keep_states.push(st);
                }
            }

            let mut keep_suppressions = Vec::new();
            let mut migrate_suppressions: BTreeMap<ItemId, Vec<ArtifactSuppression>> =
                BTreeMap::new();
            for sup in old_overlays.suppressions {
                if is_retired {
                    if let Some(ref dest) = unique_retired_dest {
                        migrate_suppressions
                            .entry(dest.clone())
                            .or_default()
                            .push(sup);
                    } else {
                        // Partition by destination document move.
                        let mut by_dest: BTreeMap<ItemId, Vec<SuppressedCitation>> =
                            BTreeMap::new();
                        for cite in sup.suppressed_citations {
                            if let Some(dest) =
                                doc_dest_by_old.get(&(old_root.clone(), cite.document_id.clone()))
                            {
                                by_dest.entry(dest.clone()).or_default().push(cite);
                            }
                        }
                        for (dest, cites) in by_dest {
                            migrate_suppressions.entry(dest.clone()).or_default().push(
                                ArtifactSuppression {
                                    entry_id: artifact_entry_id_of(
                                        &dest,
                                        sup.artifact_kind,
                                        &sup.entry_key,
                                    ),
                                    book_root_id: dest,
                                    artifact_kind: sup.artifact_kind,
                                    entry_key: sup.entry_key.clone(),
                                    suppressed_citations: cites,
                                    deleted_at: sup.deleted_at.clone(),
                                },
                            );
                        }
                    }
                } else {
                    let mut stay_cites = Vec::new();
                    let mut by_dest: BTreeMap<ItemId, Vec<SuppressedCitation>> = BTreeMap::new();
                    for cite in &sup.suppressed_citations {
                        if let Some(dest) =
                            doc_dest_by_old.get(&(old_root.clone(), cite.document_id.clone()))
                        {
                            by_dest.entry(dest.clone()).or_default().push(cite.clone());
                        } else {
                            stay_cites.push(cite.clone());
                        }
                    }
                    if !stay_cites.is_empty() {
                        keep_suppressions.push(ArtifactSuppression {
                            suppressed_citations: stay_cites,
                            ..sup.clone()
                        });
                    }
                    for (dest, cites) in by_dest {
                        migrate_suppressions.entry(dest.clone()).or_default().push(
                            ArtifactSuppression {
                                entry_id: artifact_entry_id_of(
                                    &dest,
                                    sup.artifact_kind,
                                    &sup.entry_key,
                                ),
                                book_root_id: dest,
                                artifact_kind: sup.artifact_kind,
                                entry_key: sup.entry_key.clone(),
                                suppressed_citations: cites,
                                deleted_at: sup.deleted_at.clone(),
                            },
                        );
                    }
                }
            }

            // Write migrated overlays into each destination book root with ADR 0014 collision rules.
            let dest_roots: BTreeSet<ItemId> = migrate_overrides
                .keys()
                .chain(migrate_states.keys())
                .chain(migrate_suppressions.keys())
                .cloned()
                .collect();
            for dest_root in dest_roots {
                let mut dest_file = self.load_overlays_file(&dest_root, OP)?;
                if let Some(ovs) = migrate_overrides.remove(&dest_root) {
                    for mut ov in ovs {
                        let exists = dest_file.overrides.iter().any(|existing| {
                            existing.artifact_kind == ov.artifact_kind.as_str()
                                && existing.entry_key == ov.entry_key
                        });
                        if !exists {
                            ov.book_root_id = dest_root.clone();
                            ov.entry_id =
                                artifact_entry_id_of(&dest_root, ov.artifact_kind, &ov.entry_key);
                            dest_file
                                .overrides
                                .push(StoredArtifactOverride::from_domain(&ov));
                        }
                    }
                }
                if let Some(sups) = migrate_suppressions.remove(&dest_root) {
                    for mut sup in sups {
                        sup.book_root_id = dest_root.clone();
                        sup.entry_id =
                            artifact_entry_id_of(&dest_root, sup.artifact_kind, &sup.entry_key);
                        if let Some(existing) = dest_file.suppressions.iter_mut().find(|s| {
                            s.artifact_kind == sup.artifact_kind.as_str()
                                && s.entry_key == sup.entry_key
                        }) {
                            let mut union: BTreeSet<SuppressedCitation> = existing
                                .suppressed_citations
                                .iter()
                                .filter_map(StoredSuppressedCitation::to_domain)
                                .collect();
                            for c in sup.suppressed_citations {
                                union.insert(c);
                            }
                            existing.suppressed_citations = union
                                .iter()
                                .map(StoredSuppressedCitation::from_domain)
                                .collect();
                        } else {
                            dest_file
                                .suppressions
                                .push(StoredArtifactSuppression::from_domain(&sup));
                        }
                    }
                }
                if let Some(states) = migrate_states.remove(&dest_root) {
                    for mut st in states {
                        st.book_root_id = dest_root.clone();
                        st.entry_id = artifact_entry_id_of(
                            &dest_root,
                            ArtifactKind::OpenThreads,
                            &st.entry_key,
                        );
                        if let Some(existing) = dest_file
                            .open_thread_states
                            .iter_mut()
                            .find(|s| s.entry_key == st.entry_key)
                        {
                            // Preserve intentionallyOpen if either side set it.
                            if st.status == OpenThreadStatus::IntentionallyOpen {
                                existing.status =
                                    OpenThreadStatus::IntentionallyOpen.as_str().to_owned();
                            }
                        } else {
                            dest_file
                                .open_thread_states
                                .push(StoredOpenThreadState::from_domain(&st));
                        }
                    }
                }
                self.save_overlays_file(&dest_root, &dest_file, OP)?;
            }

            // Persist remaining overlays (or delete empty file) in old_root.
            let next_old = StoredArtifactOverlaysFile {
                overrides: keep_overrides
                    .iter()
                    .map(StoredArtifactOverride::from_domain)
                    .collect(),
                suppressions: keep_suppressions
                    .iter()
                    .map(StoredArtifactSuppression::from_domain)
                    .collect(),
                open_thread_states: keep_states
                    .iter()
                    .map(StoredOpenThreadState::from_domain)
                    .collect(),
            };
            self.save_overlays_file(&old_root, &next_old, OP)?;
            self.cleanup_empty_artifact_book_dir(&old_root, OP)?;
        }

        for root in &affected_roots {
            self.rebuild_book_entry_refs(root, OP)?;
        }
        Ok(())
    }

    /// Reconciles stored artifact slice book roots against the workspace tree's
    /// current `book_root_map`, repairing any drift from crashes or external moves.
    pub fn reconcile_artifact_book_roots(
        &mut self,
        current_book_roots: &BTreeMap<ItemId, ItemId>,
        active_top_level_ids: &BTreeSet<ItemId>,
    ) -> Result<(), StoreError> {
        let stored_roots = self.list_artifact_book_roots()?;
        let mut moves = Vec::new();
        let mut retired = Vec::new();
        for old_root in stored_roots {
            let slices = self.list_artifact_slices(&old_root, None)?;
            let mut seen_docs = BTreeSet::new();
            let mut had_move_out = false;
            for slice in slices {
                if !seen_docs.insert(slice.document_id.clone()) {
                    continue;
                }
                if let Some(new_root) = current_book_roots.get(&slice.document_id)
                    && new_root != &old_root
                {
                    had_move_out = true;
                    moves.push(BookScopeChange {
                        document_id: slice.document_id,
                        old_book_root_id: old_root.clone(),
                        new_book_root_id: new_root.clone(),
                    });
                }
            }
            if had_move_out && !active_top_level_ids.contains(&old_root) {
                retired.push(old_root);
            }
        }
        if !moves.is_empty() || !retired.is_empty() {
            self.on_items_moved(&moves, &retired)?;
        }
        Ok(())
    }

    pub fn export_agent_state(&self) -> Result<AgentStateDump, StoreError> {
        const OP: Operation = Operation::ExportAgentState;
        let mut snapshots = Vec::with_capacity(self.refs.len());
        for snap_id in self.refs.keys() {
            snapshots.push(self.get_snapshot(snap_id)?);
        }

        let mut threads = Vec::with_capacity(self.threads.len());
        for thread_id in self.threads.keys() {
            let stored = self.load_thread_file(thread_id, OP)?;
            let thread = stored.thread.to_domain().ok_or_else(|| {
                StoreError::internal(OP, Some(thread_id.as_str()), Cause::Corrupt)
            })?;
            let mut turns = Vec::with_capacity(stored.turns.len());
            for raw in stored.turns {
                let turn = raw.to_domain_turn().ok_or_else(|| {
                    StoreError::internal(OP, Some(thread_id.as_str()), Cause::Corrupt)
                })?;
                let audit = raw.audit.to_domain().ok_or_else(|| {
                    StoreError::internal(OP, Some(thread_id.as_str()), Cause::Corrupt)
                })?;
                let suggestion_outcome = raw
                    .suggestion_outcome
                    .as_deref()
                    .and_then(SuggestionOutcome::parse);
                turns.push(TurnWithAudit {
                    turn,
                    audit,
                    suggestion_outcome,
                });
            }
            turns.sort_by_key(|t| t.turn.sequence);
            threads.push(ThreadDump { thread, turns });
        }

        let mut findings = Vec::new();
        let mut doc_ids = Vec::new();
        let findings_path = findings_dir(&self.disk);
        if findings_path.is_dir() {
            for entry in
                fs::read_dir(&findings_path).map_err(|error| StoreError::io(OP, None, &error))?
            {
                let entry = entry.map_err(|error| StoreError::io(OP, None, &error))?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if let Some(stem) = name.strip_suffix(".json")
                    && let Ok(doc_id) = ItemId::parse(stem)
                {
                    doc_ids.push(doc_id);
                }
            }
        }
        doc_ids.sort();
        for doc_id in doc_ids {
            let stored = self.load_findings_file(&doc_id, OP)?;
            let mut doc_findings = Vec::with_capacity(stored.findings.len());
            for raw in stored.findings {
                let finding = raw.to_domain_finding().ok_or_else(|| {
                    StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt)
                })?;
                let audit = raw.audit.to_domain().ok_or_else(|| {
                    StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt)
                })?;
                doc_findings.push(FindingWithAudit {
                    finding,
                    audit,
                    acted_recorded: raw.acted_recorded,
                });
            }
            let mut dismissals = Vec::with_capacity(stored.dismissals.len());
            for raw in stored.dismissals {
                let d = raw.to_domain().ok_or_else(|| {
                    StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt)
                })?;
                dismissals.push(d);
            }
            let mut reviewed_hashes = Vec::with_capacity(stored.reviewed_hashes.len());
            for raw in stored.reviewed_hashes {
                let h = raw.to_domain().ok_or_else(|| {
                    StoreError::internal(OP, Some(doc_id.as_str()), Cause::Corrupt)
                })?;
                reviewed_hashes.push(h);
            }
            findings.push(DocumentFindingsDump {
                document_id: doc_id,
                findings: doc_findings,
                dismissals,
                reviewed_hashes,
            });
        }

        let mut artifacts = Vec::new();
        for book_root_id in self.list_artifact_book_roots()? {
            let slices = self.list_artifact_slices(&book_root_id, None)?;
            let overlays = self.list_artifact_overlays(&book_root_id)?;
            if !slices.is_empty()
                || !overlays.overrides.is_empty()
                || !overlays.suppressions.is_empty()
                || !overlays.open_thread_states.is_empty()
            {
                artifacts.push(BookArtifactsDump {
                    book_root_id,
                    slices,
                    overlays,
                });
            }
        }

        Ok(AgentStateDump {
            snapshots,
            threads,
            findings,
            artifacts,
            settings: self.settings.clone(),
            ab_stats: self.ab_stats.clone(),
        })
    }

    pub fn import_agent_state(&mut self, dump: AgentStateDump) -> Result<(), StoreError> {
        const OP: Operation = Operation::ImportAgentState;

        for snap in dump.snapshots {
            let computed = snapshot_id_of(snap.content.as_str().as_bytes());
            if computed != snap.snapshot_id {
                return Err(StoreError::internal(
                    OP,
                    Some(snap.snapshot_id.as_str()),
                    Cause::Corrupt,
                ));
            }
            let target = snapshot_path(&self.disk, &snap.snapshot_id);
            let shard_dir = disk::parent(&target);
            fs::create_dir_all(shard_dir)
                .map_err(|error| StoreError::io(OP, Some(snap.snapshot_id.as_str()), &error))?;
            if !target.is_file() {
                let temp = disk::temp_file(&self.disk, snap.content.as_str().as_bytes(), None)
                    .map_err(|error| StoreError::io(OP, Some(snap.snapshot_id.as_str()), &error))?;
                match temp.persist_noclobber(&target) {
                    Ok(_) => {
                        sync_dir(shard_dir).map_err(|error| {
                            StoreError::io(OP, Some(snap.snapshot_id.as_str()), &error)
                        })?;
                    }
                    Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => {
                        return Err(StoreError::io(
                            OP,
                            Some(snap.snapshot_id.as_str()),
                            &err.error,
                        ));
                    }
                }
            }
            self.refs
                .entry(snap.snapshot_id)
                .or_insert(SnapshotRefEntry {
                    created_at: snap.created_at,
                    word_count: snap.word_count,
                    byte_length: snap.byte_length,
                    owners: BTreeSet::new(),
                });
        }

        for thread_dump in dump.threads {
            let thread_id = thread_dump.thread.id.clone();
            let stored = StoredThreadFile {
                thread: StoredThreadSummary::from_domain(&thread_dump.thread),
                turns: thread_dump
                    .turns
                    .iter()
                    .map(|t| StoredTurn::from_domain(&t.turn, &t.audit, t.suggestion_outcome))
                    .collect(),
            };
            let referenced = collect_thread_snapshot_ids(&stored);
            let owner = thread_owner(&thread_id);
            for snap_id in &referenced {
                if let Some(entry) = self.refs.get_mut(snap_id) {
                    entry.owners.insert(owner.clone());
                }
            }
            if thread_dump.thread.last_activity_at > self.last_ts {
                self.last_ts = thread_dump.thread.last_activity_at.clone();
            }
            self.save_thread_file(&thread_id, &stored, OP)?;
            self.threads.insert(thread_id, thread_dump.thread);
        }

        for doc_dump in dump.findings {
            let doc_id = doc_dump.document_id.clone();
            let stored = StoredDocumentFindingsFile {
                findings: doc_dump
                    .findings
                    .iter()
                    .map(|f| StoredFinding::from_domain(&f.finding, &f.audit, f.acted_recorded))
                    .collect(),
                dismissals: doc_dump
                    .dismissals
                    .iter()
                    .map(StoredDismissal::from_domain)
                    .collect(),
                reviewed_hashes: doc_dump
                    .reviewed_hashes
                    .iter()
                    .map(StoredReviewedPassageHash::from_domain)
                    .collect(),
            };
            for f in &stored.findings {
                if let Ok(fid) = FindingId::parse(&f.id) {
                    let owner = finding_owner(&doc_id, &fid);
                    for snap_id in collect_finding_snapshot_ids(f) {
                        if let Some(entry) = self.refs.get_mut(&snap_id) {
                            entry.owners.insert(owner.clone());
                        }
                    }
                    self.finding_docs
                        .entry(fid)
                        .or_default()
                        .insert(doc_id.clone());
                }
                if f.created_at > self.last_ts {
                    self.last_ts = f.created_at.clone();
                }
            }
            self.save_findings_file(&doc_id, &stored, OP)?;
        }

        for book_dump in dump.artifacts {
            let mut by_doc: BTreeMap<ItemId, Vec<StoredArtifactSlice>> = BTreeMap::new();
            for mut slice in book_dump.slices {
                slice.book_root_id = book_dump.book_root_id.clone();
                if slice.extracted_at > self.last_ts {
                    self.last_ts = slice.extracted_at.clone();
                }
                for entry in &mut slice.entries {
                    entry.entry_id = artifact_entry_id_of(
                        &book_dump.book_root_id,
                        slice.artifact_kind,
                        &entry.entry_key,
                    );
                }
                by_doc
                    .entry(slice.document_id.clone())
                    .or_default()
                    .push(StoredArtifactSlice::from_domain(&slice));
            }
            for (doc_id, slices) in by_doc {
                self.save_document_slices_file(
                    &book_dump.book_root_id,
                    &doc_id,
                    &StoredDocumentSlicesFile { slices },
                    OP,
                )?;
            }
            let stored_overlays = StoredArtifactOverlaysFile {
                overrides: book_dump
                    .overlays
                    .overrides
                    .into_iter()
                    .map(|mut o| {
                        o.book_root_id = book_dump.book_root_id.clone();
                        o.entry_id = artifact_entry_id_of(
                            &book_dump.book_root_id,
                            o.artifact_kind,
                            &o.entry_key,
                        );
                        if o.edited_at > self.last_ts {
                            self.last_ts = o.edited_at.clone();
                        }
                        StoredArtifactOverride::from_domain(&o)
                    })
                    .collect(),
                suppressions: book_dump
                    .overlays
                    .suppressions
                    .into_iter()
                    .map(|mut s| {
                        s.book_root_id = book_dump.book_root_id.clone();
                        s.entry_id = artifact_entry_id_of(
                            &book_dump.book_root_id,
                            s.artifact_kind,
                            &s.entry_key,
                        );
                        if s.deleted_at > self.last_ts {
                            self.last_ts = s.deleted_at.clone();
                        }
                        StoredArtifactSuppression::from_domain(&s)
                    })
                    .collect(),
                open_thread_states: book_dump
                    .overlays
                    .open_thread_states
                    .into_iter()
                    .map(|mut st| {
                        st.book_root_id = book_dump.book_root_id.clone();
                        st.entry_id = artifact_entry_id_of(
                            &book_dump.book_root_id,
                            ArtifactKind::OpenThreads,
                            &st.entry_key,
                        );
                        if st.updated_at > self.last_ts {
                            self.last_ts = st.updated_at.clone();
                        }
                        StoredOpenThreadState::from_domain(&st)
                    })
                    .collect(),
            };
            self.save_overlays_file(&book_dump.book_root_id, &stored_overlays, OP)?;
            self.rebuild_book_entry_refs(&book_dump.book_root_id, OP)?;
        }

        self.replace_settings(dump.settings)?;
        for m in &dump.ab_stats.matchups {
            if m.last_recorded_at > self.last_ts {
                self.last_ts = m.last_recorded_at.clone();
            }
        }
        for f in &dump.ab_stats.finding_outcomes {
            if f.last_recorded_at > self.last_ts {
                self.last_ts = f.last_recorded_at.clone();
            }
        }
        for s in &dump.ab_stats.suggestion_outcomes {
            if s.last_recorded_at > self.last_ts {
                self.last_ts = s.last_recorded_at.clone();
            }
        }
        self.ab_stats = dump.ab_stats;
        self.save_ab_stats(OP)?;
        self.save_threads_index(OP, None)?;
        self.save_refs(OP, None)?;
        Ok(())
    }
}

fn bump_rfc3339_micros(ts: &str) -> String {
    // Expected format: YYYY-MM-DDTHH:MM:SS.uuuuuuZ
    if ts.len() == 27
        && ts.ends_with('Z')
        && ts.as_bytes()[19] == b'.'
        && let Ok(micros) = ts[20..26].parse::<u32>()
        && micros < 999_999
    {
        return format!("{}.{:06}Z", &ts[..19], micros + 1);
    }
    // Fallback if at .999999 or unexpected format: wait 1ms and re-read clock.
    std::thread::sleep(std::time::Duration::from_millis(1));
    utc_rfc3339_now()
}

// --- Conversions between domain types and stored JSON DTOs ---

impl StoredThreadSummary {
    fn from_domain(thread: &Thread) -> Self {
        Self {
            id: thread.id.as_str().to_owned(),
            document_id: thread.document_id.as_str().to_owned(),
            document_title: thread.document_title.as_str().to_owned(),
            document_deleted: thread.document_deleted,
            finding_id: thread.finding_id.as_ref().map(|id| id.as_str().to_owned()),
            pinned_finding: thread
                .pinned_finding
                .as_ref()
                .map(StoredPinnedFinding::from_domain),
            title: thread.title.as_str().to_owned(),
            unread: thread.unread,
            streaming: thread.streaming,
            last_turn_document_snapshot_id: thread
                .last_turn_document_snapshot_id
                .as_ref()
                .map(|id| id.as_str().to_owned()),
            last_turn_draft_snapshot_id: thread
                .last_turn_draft_snapshot_id
                .as_ref()
                .map(|id| id.as_str().to_owned()),
            turn_count: thread.turn_count,
            created_at: thread.created_at.clone(),
            last_activity_at: thread.last_activity_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<Thread> {
        Some(Thread {
            id: ThreadId::parse(&self.id).ok()?,
            document_id: ItemId::parse(&self.document_id).ok()?,
            document_title: Title::parse(self.document_title.clone()).ok()?,
            document_deleted: self.document_deleted,
            finding_id: self
                .finding_id
                .as_deref()
                .map(FindingId::parse)
                .transpose()
                .ok()?,
            pinned_finding: match &self.pinned_finding {
                Some(finding) => Some(finding.to_domain()?),
                None => None,
            },
            title: Title::parse(self.title.clone()).ok()?,
            unread: self.unread,
            streaming: self.streaming,
            last_turn_document_snapshot_id: self
                .last_turn_document_snapshot_id
                .as_deref()
                .map(SnapshotId::parse)
                .transpose()
                .ok()?,
            last_turn_draft_snapshot_id: self
                .last_turn_draft_snapshot_id
                .as_deref()
                .map(SnapshotId::parse)
                .transpose()
                .ok()?,
            turn_count: self.turn_count,
            created_at: self.created_at.clone(),
            last_activity_at: self.last_activity_at.clone(),
        })
    }
}

impl StoredPinnedFinding {
    fn from_domain(finding: &PinnedFinding) -> Self {
        Self {
            finding_id: finding.finding_id.as_str().to_owned(),
            agent: finding.agent.clone(),
            quote: finding.quote.clone(),
            note: finding.note.clone(),
            passages: finding
                .passages
                .iter()
                .map(|p| StoredPinnedPassage {
                    document_id: p.document_id.as_str().to_owned(),
                    content_hash: p.content_hash.clone(),
                    block_kind: p.block_kind.clone(),
                    quote: p.quote.clone(),
                    snapshot_id: p.snapshot_id.as_ref().map(|id| id.as_str().to_owned()),
                })
                .collect(),
        }
    }

    fn to_domain(&self) -> Option<PinnedFinding> {
        let mut passages = Vec::with_capacity(self.passages.len());
        for p in &self.passages {
            passages.push(PinnedPassage {
                document_id: ItemId::parse(&p.document_id).ok()?,
                content_hash: p.content_hash.clone(),
                block_kind: p.block_kind.clone(),
                quote: p.quote.clone(),
                snapshot_id: p
                    .snapshot_id
                    .as_deref()
                    .map(SnapshotId::parse)
                    .transpose()
                    .ok()?,
            });
        }
        Some(PinnedFinding {
            finding_id: FindingId::parse(&self.finding_id).ok()?,
            agent: self.agent.clone(),
            quote: self.quote.clone(),
            note: self.note.clone(),
            passages,
        })
    }
}

impl StoredTurn {
    fn from_domain(
        turn: &Turn,
        audit: &AuditRecord,
        suggestion_outcome: Option<SuggestionOutcome>,
    ) -> Self {
        Self {
            id: turn.id.as_str().to_owned(),
            thread_id: turn.thread_id.as_str().to_owned(),
            sequence: turn.sequence,
            initiator: StoredTurnInitiator::from_domain(turn.initiator),
            user_message: turn.user_message.clone(),
            assistant_reply: turn.assistant_reply.clone(),
            status: StoredTurnStatus::from_domain(turn.status),
            error_code: turn.error_code.map(StoredErrorCode::from_domain),
            draft_snapshot_id: turn.draft_snapshot_id.as_str().to_owned(),
            continued_against_current_draft: turn.continued_against_current_draft,
            selection: turn.selection.as_ref().map(|s| StoredTurnSelection {
                text: s.text.clone(),
            }),
            added_documents: turn
                .added_documents
                .iter()
                .map(|d| StoredTurnAddedDocument {
                    document_id: d.document_id.as_str().to_owned(),
                    title: d.title.as_str().to_owned(),
                    snapshot_id: d.snapshot_id.as_str().to_owned(),
                    word_count: d.word_count,
                })
                .collect(),
            what_it_read: StoredWhatItRead::from_domain(&turn.what_it_read),
            audit: StoredAuditRecord::from_domain(audit),
            created_at: turn.created_at.clone(),
            completed_at: turn.completed_at.clone(),
            suggestion_outcome: suggestion_outcome.map(|o| o.as_str().to_owned()),
        }
    }

    fn to_domain_turn(&self) -> Option<Turn> {
        let mut added_documents = Vec::with_capacity(self.added_documents.len());
        for d in &self.added_documents {
            added_documents.push(TurnAddedDocument {
                document_id: ItemId::parse(&d.document_id).ok()?,
                title: Title::parse(d.title.clone()).ok()?,
                snapshot_id: SnapshotId::parse(&d.snapshot_id).ok()?,
                word_count: d.word_count,
            });
        }
        Some(Turn {
            id: TurnId::parse(&self.id).ok()?,
            thread_id: ThreadId::parse(&self.thread_id).ok()?,
            sequence: self.sequence,
            initiator: self.initiator.to_domain(),
            user_message: self.user_message.clone(),
            assistant_reply: self.assistant_reply.clone(),
            status: self.status.to_domain(),
            error_code: self.error_code.map(StoredErrorCode::to_domain),
            draft_snapshot_id: SnapshotId::parse(&self.draft_snapshot_id).ok()?,
            continued_against_current_draft: self.continued_against_current_draft,
            selection: self.selection.as_ref().map(|s| TurnSelection {
                text: s.text.clone(),
            }),
            added_documents,
            what_it_read: self.what_it_read.to_domain()?,
            created_at: self.created_at.clone(),
            completed_at: self.completed_at.clone(),
        })
    }
}

impl StoredTurnInitiator {
    fn from_domain(v: TurnInitiator) -> Self {
        match v {
            TurnInitiator::Writer => Self::Writer,
            TurnInitiator::FindingHandoff => Self::FindingHandoff,
        }
    }

    fn to_domain(self) -> TurnInitiator {
        match self {
            Self::Writer => TurnInitiator::Writer,
            Self::FindingHandoff => TurnInitiator::FindingHandoff,
        }
    }
}

impl StoredTurnStatus {
    fn from_domain(v: TurnStatus) -> Self {
        match v {
            TurnStatus::Streaming => Self::Streaming,
            TurnStatus::Completed => Self::Completed,
            TurnStatus::Stopped => Self::Stopped,
            TurnStatus::Failed => Self::Failed,
        }
    }

    fn to_domain(self) -> TurnStatus {
        match self {
            Self::Streaming => TurnStatus::Streaming,
            Self::Completed => TurnStatus::Completed,
            Self::Stopped => TurnStatus::Stopped,
            Self::Failed => TurnStatus::Failed,
        }
    }
}

impl StoredReadingScope {
    fn from_domain(v: ReadingScope) -> Self {
        match v {
            ReadingScope::Whole => Self::Whole,
            ReadingScope::AroundSelection => Self::AroundSelection,
            ReadingScope::AroundCursor => Self::AroundCursor,
        }
    }

    fn to_domain(self) -> ReadingScope {
        match self {
            Self::Whole => ReadingScope::Whole,
            Self::AroundSelection => ReadingScope::AroundSelection,
            Self::AroundCursor => ReadingScope::AroundCursor,
        }
    }
}

impl StoredReadSourceKind {
    fn from_domain(v: ReadSourceKind) -> Self {
        match v {
            ReadSourceKind::Document => Self::Document,
            ReadSourceKind::Selection => Self::Selection,
            ReadSourceKind::Finding => Self::Finding,
            ReadSourceKind::ContextDocument => Self::ContextDocument,
            ReadSourceKind::LivingArtifact => Self::LivingArtifact,
            ReadSourceKind::History => Self::History,
            ReadSourceKind::Diff => Self::Diff,
        }
    }

    fn to_domain(self) -> ReadSourceKind {
        match self {
            Self::Document => ReadSourceKind::Document,
            Self::Selection => ReadSourceKind::Selection,
            Self::Finding => ReadSourceKind::Finding,
            Self::ContextDocument => ReadSourceKind::ContextDocument,
            Self::LivingArtifact => ReadSourceKind::LivingArtifact,
            Self::History => ReadSourceKind::History,
            Self::Diff => ReadSourceKind::Diff,
        }
    }
}

impl StoredTriggerKind {
    fn from_domain(v: TriggerKind) -> Self {
        match v {
            TriggerKind::WriterMessage => Self::WriterMessage,
            TriggerKind::FindingHandoff => Self::FindingHandoff,
            TriggerKind::TypingPause => Self::TypingPause,
            TriggerKind::ChapterSettled => Self::ChapterSettled,
            TriggerKind::ArtifactEdited => Self::ArtifactEdited,
            TriggerKind::SessionIdle => Self::SessionIdle,
        }
    }

    fn to_domain(self) -> TriggerKind {
        match self {
            Self::WriterMessage => TriggerKind::WriterMessage,
            Self::FindingHandoff => TriggerKind::FindingHandoff,
            Self::TypingPause => TriggerKind::TypingPause,
            Self::ChapterSettled => TriggerKind::ChapterSettled,
            Self::ArtifactEdited => TriggerKind::ArtifactEdited,
            Self::SessionIdle => TriggerKind::SessionIdle,
        }
    }
}

impl StoredWhatItRead {
    fn from_domain(w: &WhatItRead) -> Self {
        Self {
            sources: w
                .sources
                .iter()
                .map(|s| StoredReadSource {
                    kind: StoredReadSourceKind::from_domain(s.kind),
                    document_id: s.document_id.as_ref().map(|id| id.as_str().to_owned()),
                    title: s.title.clone(),
                    scope: s.scope.map(StoredReadingScope::from_domain),
                    snapshot_id: s.snapshot_id.as_ref().map(|id| id.as_str().to_owned()),
                    artifact_kind: s.artifact_kind.clone(),
                    word_count: s.word_count,
                    label: s.label.clone(),
                })
                .collect(),
            reason: w.reason.clone(),
            trigger: StoredTriggerKind::from_domain(w.trigger),
            model: w.model.clone(),
            prompt_version: w.prompt_version.clone(),
            total_words: w.total_words,
            dropped_history_turns: w.dropped_history_turns,
            locality: StoredModelLocality::from_domain(w.locality),
            provider: w.provider.clone(),
            sku: w.sku.clone(),
        }
    }

    fn to_domain(&self) -> Option<WhatItRead> {
        let mut sources = Vec::with_capacity(self.sources.len());
        for s in &self.sources {
            sources.push(ReadSource {
                kind: s.kind.to_domain(),
                document_id: s
                    .document_id
                    .as_deref()
                    .map(ItemId::parse)
                    .transpose()
                    .ok()?,
                title: s.title.clone(),
                scope: s.scope.map(StoredReadingScope::to_domain),
                snapshot_id: s
                    .snapshot_id
                    .as_deref()
                    .map(SnapshotId::parse)
                    .transpose()
                    .ok()?,
                artifact_kind: s.artifact_kind.clone(),
                word_count: s.word_count,
                label: s.label.clone(),
            });
        }
        Some(WhatItRead {
            sources,
            reason: self.reason.clone(),
            trigger: self.trigger.to_domain(),
            model: self.model.clone(),
            prompt_version: self.prompt_version.clone(),
            total_words: self.total_words,
            dropped_history_turns: self.dropped_history_turns,
            locality: self.locality.to_domain(),
            provider: self.provider.clone(),
            sku: self.sku.clone(),
        })
    }
}

impl StoredAuditOutcome {
    fn from_domain(v: AuditOutcome) -> Self {
        match v {
            AuditOutcome::Completed => Self::Completed,
            AuditOutcome::Stopped => Self::Stopped,
            AuditOutcome::Preempted => Self::Preempted,
            AuditOutcome::Paused => Self::Paused,
            AuditOutcome::Failed => Self::Failed,
        }
    }

    fn to_domain(self) -> AuditOutcome {
        match self {
            Self::Completed => AuditOutcome::Completed,
            Self::Stopped => AuditOutcome::Stopped,
            Self::Preempted => AuditOutcome::Preempted,
            Self::Paused => AuditOutcome::Paused,
            Self::Failed => AuditOutcome::Failed,
        }
    }
}

impl StoredErrorCode {
    fn from_domain(v: AuditErrorCode) -> Self {
        match v {
            AuditErrorCode::MalformedRequest => Self::MalformedRequest,
            AuditErrorCode::ConsentRequired => Self::ConsentRequired,
            AuditErrorCode::NotFound => Self::NotFound,
            AuditErrorCode::MethodNotAllowed => Self::MethodNotAllowed,
            AuditErrorCode::Conflict => Self::Conflict,
            AuditErrorCode::PayloadTooLarge => Self::PayloadTooLarge,
            AuditErrorCode::UnsupportedMediaType => Self::UnsupportedMediaType,
            AuditErrorCode::ValidationFailed => Self::ValidationFailed,
            AuditErrorCode::BudgetExceeded => Self::BudgetExceeded,
            AuditErrorCode::InternalError => Self::InternalError,
            AuditErrorCode::UpstreamFailed => Self::UpstreamFailed,
            AuditErrorCode::Unavailable => Self::Unavailable,
            AuditErrorCode::UpstreamTimeout => Self::UpstreamTimeout,
        }
    }

    fn to_domain(self) -> AuditErrorCode {
        match self {
            Self::MalformedRequest => AuditErrorCode::MalformedRequest,
            Self::ConsentRequired => AuditErrorCode::ConsentRequired,
            Self::NotFound => AuditErrorCode::NotFound,
            Self::MethodNotAllowed => AuditErrorCode::MethodNotAllowed,
            Self::Conflict => AuditErrorCode::Conflict,
            Self::PayloadTooLarge => AuditErrorCode::PayloadTooLarge,
            Self::UnsupportedMediaType => AuditErrorCode::UnsupportedMediaType,
            Self::ValidationFailed => AuditErrorCode::ValidationFailed,
            Self::BudgetExceeded => AuditErrorCode::BudgetExceeded,
            Self::InternalError => AuditErrorCode::InternalError,
            Self::UpstreamFailed => AuditErrorCode::UpstreamFailed,
            Self::Unavailable => AuditErrorCode::Unavailable,
            Self::UpstreamTimeout => AuditErrorCode::UpstreamTimeout,
        }
    }
}

impl StoredReplyMetrics {
    fn from_domain(m: &ReplyMetrics) -> Self {
        Self {
            first_token_ms: m.first_token_ms,
            total_ms: m.total_ms,
            load_ms: m.load_ms,
            prompt_eval_ms: m.prompt_eval_ms,
            eval_ms: m.eval_ms,
            prompt_tokens: m.prompt_tokens,
            output_tokens: m.output_tokens,
        }
    }

    fn to_domain(&self) -> ReplyMetrics {
        ReplyMetrics {
            first_token_ms: self.first_token_ms,
            total_ms: self.total_ms,
            load_ms: self.load_ms,
            prompt_eval_ms: self.prompt_eval_ms,
            eval_ms: self.eval_ms,
            prompt_tokens: self.prompt_tokens,
            output_tokens: self.output_tokens,
        }
    }
}

impl StoredAuditRecord {
    fn from_domain(a: &AuditRecord) -> Self {
        Self {
            what_it_read: StoredWhatItRead::from_domain(&a.what_it_read),
            prompt_digest: a.prompt_digest.clone(),
            outcome: StoredAuditOutcome::from_domain(a.outcome),
            error_code: a.error_code.map(StoredErrorCode::from_domain),
            started_at: a.started_at.clone(),
            completed_at: a.completed_at.clone(),
            metrics: a.metrics.as_ref().map(StoredReplyMetrics::from_domain),
            cost_usd: a.cost_usd,
        }
    }

    fn to_domain(&self) -> Option<AuditRecord> {
        Some(AuditRecord {
            what_it_read: self.what_it_read.to_domain()?,
            prompt_digest: self.prompt_digest.clone(),
            outcome: self.outcome.to_domain(),
            error_code: self.error_code.map(StoredErrorCode::to_domain),
            started_at: self.started_at.clone(),
            completed_at: self.completed_at.clone(),
            metrics: self.metrics.as_ref().map(StoredReplyMetrics::to_domain),
            cost_usd: self.cost_usd,
        })
    }
}

impl StoredAbVariant {
    fn from_domain(v: &AbVariant) -> Self {
        Self {
            model: v.model.clone(),
            prompt_name: v.prompt_name.clone(),
            prompt_digest: v.prompt_digest.clone(),
        }
    }

    fn to_domain(&self) -> AbVariant {
        AbVariant {
            model: self.model.clone(),
            prompt_name: self.prompt_name.clone(),
            prompt_digest: self.prompt_digest.clone(),
        }
    }
}

impl StoredAbTrialConfig {
    fn from_domain(c: &AbTrialConfig) -> Self {
        Self {
            trial_id: c.trial_id.clone(),
            mode: c.mode.as_str().to_owned(),
            baseline: StoredAbVariant::from_domain(&c.baseline),
            challenger: StoredAbVariant::from_domain(&c.challenger),
            baseline_locality: c.baseline_locality.map(StoredModelLocality::from_domain),
            challenger_locality: c.challenger_locality.map(StoredModelLocality::from_domain),
            sampling_percent: c.sampling_percent,
            max_samples: c.max_samples,
            ends_at: c.ends_at.clone(),
            completed_samples: c.completed_samples,
            active: c.active,
            ended_reason: c.ended_reason.map(|r| r.as_str().to_owned()),
            started_at: c.started_at.clone(),
            ended_at: c.ended_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<AbTrialConfig> {
        let ended_reason = match self.ended_reason.as_deref() {
            Some(raw) => Some(AbTrialEndedReason::parse(raw)?),
            None => None,
        };
        Some(AbTrialConfig {
            trial_id: self.trial_id.clone(),
            mode: AbTrialMode::parse(&self.mode)?,
            baseline: self.baseline.to_domain(),
            challenger: self.challenger.to_domain(),
            baseline_locality: self.baseline_locality.map(StoredModelLocality::to_domain),
            challenger_locality: self.challenger_locality.map(StoredModelLocality::to_domain),
            sampling_percent: self.sampling_percent,
            max_samples: self.max_samples,
            ends_at: self.ends_at.clone(),
            completed_samples: self.completed_samples,
            active: self.active,
            ended_reason,
            started_at: self.started_at.clone(),
            ended_at: self.ended_at.clone(),
        })
    }
}

impl StoredAbLatencyTotals {
    fn from_domain(t: AbLatencyTotals) -> Self {
        Self {
            sum_ms: t.sum_ms,
            count: t.count,
        }
    }

    fn to_domain(self) -> AbLatencyTotals {
        AbLatencyTotals {
            sum_ms: self.sum_ms,
            count: self.count,
        }
    }
}

impl StoredAbStatsFile {
    fn from_domain(s: &AbStats) -> Self {
        Self {
            variants: s
                .variants
                .iter()
                .map(|v| StoredAbVariantStats {
                    mode: v.mode.as_str().to_owned(),
                    variant: StoredAbVariant::from_domain(&v.variant),
                    wins: v.wins,
                    losses: v.losses,
                    ties: v.ties,
                    samples: v.samples,
                    first_token_ms: StoredAbLatencyTotals::from_domain(v.first_token_ms),
                    total_ms: StoredAbLatencyTotals::from_domain(v.total_ms),
                })
                .collect(),
            matchups: s
                .matchups
                .iter()
                .map(|m| StoredAbMatchupStats {
                    mode: m.mode.as_str().to_owned(),
                    baseline: StoredAbVariant::from_domain(&m.baseline),
                    challenger: StoredAbVariant::from_domain(&m.challenger),
                    baseline_wins: m.baseline_wins,
                    challenger_wins: m.challenger_wins,
                    ties: m.ties,
                    samples: m.samples,
                    baseline_first_token_ms: StoredAbLatencyTotals::from_domain(
                        m.baseline_first_token_ms,
                    ),
                    baseline_total_ms: StoredAbLatencyTotals::from_domain(m.baseline_total_ms),
                    challenger_first_token_ms: StoredAbLatencyTotals::from_domain(
                        m.challenger_first_token_ms,
                    ),
                    challenger_total_ms: StoredAbLatencyTotals::from_domain(m.challenger_total_ms),
                    first_recorded_at: m.first_recorded_at.clone(),
                    last_recorded_at: m.last_recorded_at.clone(),
                })
                .collect(),
            finding_outcomes: s
                .finding_outcomes
                .iter()
                .map(|f| StoredFindingOutcomeStats {
                    mode: f.mode.as_str().to_owned(),
                    agent: f.agent.as_str().to_owned(),
                    variant: StoredAbVariant::from_domain(&f.variant),
                    acted: f.acted,
                    dismissed: f.dismissed,
                    first_recorded_at: f.first_recorded_at.clone(),
                    last_recorded_at: f.last_recorded_at.clone(),
                })
                .collect(),
            suggestion_outcomes: s
                .suggestion_outcomes
                .iter()
                .map(|sg| StoredSuggestionOutcomeStats {
                    mode: sg.mode.as_str().to_owned(),
                    variant: StoredAbVariant::from_domain(&sg.variant),
                    kept: sg.kept,
                    edited: sg.edited,
                    discarded: sg.discarded,
                    first_recorded_at: sg.first_recorded_at.clone(),
                    last_recorded_at: sg.last_recorded_at.clone(),
                })
                .collect(),
        }
    }

    fn to_domain(&self) -> Option<AbStats> {
        let mut variants = Vec::with_capacity(self.variants.len());
        for v in &self.variants {
            variants.push(AbVariantStats {
                mode: AbTrialMode::parse(&v.mode)?,
                variant: v.variant.to_domain(),
                wins: v.wins,
                losses: v.losses,
                ties: v.ties,
                samples: v.samples,
                first_token_ms: v.first_token_ms.to_domain(),
                total_ms: v.total_ms.to_domain(),
            });
        }
        let mut matchups = Vec::with_capacity(self.matchups.len());
        for m in &self.matchups {
            matchups.push(AbMatchupStats {
                mode: AbTrialMode::parse(&m.mode)?,
                baseline: m.baseline.to_domain(),
                challenger: m.challenger.to_domain(),
                baseline_wins: m.baseline_wins,
                challenger_wins: m.challenger_wins,
                ties: m.ties,
                samples: m.samples,
                baseline_first_token_ms: m.baseline_first_token_ms.to_domain(),
                baseline_total_ms: m.baseline_total_ms.to_domain(),
                challenger_first_token_ms: m.challenger_first_token_ms.to_domain(),
                challenger_total_ms: m.challenger_total_ms.to_domain(),
                first_recorded_at: m.first_recorded_at.clone(),
                last_recorded_at: m.last_recorded_at.clone(),
            });
        }
        let mut finding_outcomes = Vec::with_capacity(self.finding_outcomes.len());
        for f in &self.finding_outcomes {
            finding_outcomes.push(FindingOutcomeStats {
                mode: AbTrialMode::parse(&f.mode)?,
                agent: BackgroundAgent::parse(&f.agent)?,
                variant: f.variant.to_domain(),
                acted: f.acted,
                dismissed: f.dismissed,
                first_recorded_at: f.first_recorded_at.clone(),
                last_recorded_at: f.last_recorded_at.clone(),
            });
        }
        let mut suggestion_outcomes = Vec::with_capacity(self.suggestion_outcomes.len());
        for sg in &self.suggestion_outcomes {
            suggestion_outcomes.push(SuggestionOutcomeStats {
                mode: AbTrialMode::parse(&sg.mode)?,
                variant: sg.variant.to_domain(),
                kept: sg.kept,
                edited: sg.edited,
                discarded: sg.discarded,
                first_recorded_at: sg.first_recorded_at.clone(),
                last_recorded_at: sg.last_recorded_at.clone(),
            });
        }
        Some(AbStats {
            variants,
            matchups,
            finding_outcomes,
            suggestion_outcomes,
        })
    }
}

fn update_finding_outcome_stats(
    outcomes: &mut Vec<FindingOutcomeStats>,
    mode: AbTrialMode,
    agent: BackgroundAgent,
    variant: &AbVariant,
    acted_delta: u64,
    dismissed_delta: u64,
    now: &str,
) {
    if let Some(existing) = outcomes
        .iter_mut()
        .find(|o| o.mode == mode && o.agent == agent && o.variant == *variant)
    {
        existing.acted = existing.acted.saturating_add(acted_delta);
        existing.dismissed = existing.dismissed.saturating_add(dismissed_delta);
        existing.last_recorded_at = now.to_owned();
        return;
    }
    outcomes.push(FindingOutcomeStats {
        mode,
        agent,
        variant: variant.clone(),
        acted: acted_delta,
        dismissed: dismissed_delta,
        first_recorded_at: now.to_owned(),
        last_recorded_at: now.to_owned(),
    });
    outcomes.sort_by(|a, b| {
        a.mode
            .cmp(&b.mode)
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.variant.cmp(&b.variant))
    });
}

fn update_suggestion_outcome_stats(
    outcomes: &mut Vec<SuggestionOutcomeStats>,
    mode: AbTrialMode,
    variant: &AbVariant,
    previous: Option<SuggestionOutcome>,
    next: SuggestionOutcome,
    now: &str,
) {
    if let Some(existing) = outcomes
        .iter_mut()
        .find(|o| o.mode == mode && o.variant == *variant)
    {
        if let Some(prev) = previous {
            match prev {
                SuggestionOutcome::Kept => existing.kept = existing.kept.saturating_sub(1),
                SuggestionOutcome::Edited => existing.edited = existing.edited.saturating_sub(1),
                SuggestionOutcome::Discarded => {
                    existing.discarded = existing.discarded.saturating_sub(1);
                }
            }
        }
        match next {
            SuggestionOutcome::Kept => existing.kept = existing.kept.saturating_add(1),
            SuggestionOutcome::Edited => existing.edited = existing.edited.saturating_add(1),
            SuggestionOutcome::Discarded => {
                existing.discarded = existing.discarded.saturating_add(1);
            }
        }
        existing.last_recorded_at = now.to_owned();
        return;
    }
    let (kept, edited, discarded) = match next {
        SuggestionOutcome::Kept => (1, 0, 0),
        SuggestionOutcome::Edited => (0, 1, 0),
        SuggestionOutcome::Discarded => (0, 0, 1),
    };
    outcomes.push(SuggestionOutcomeStats {
        mode,
        variant: variant.clone(),
        kept,
        edited,
        discarded,
        first_recorded_at: now.to_owned(),
        last_recorded_at: now.to_owned(),
    });
    outcomes.sort_by(|a, b| a.mode.cmp(&b.mode).then_with(|| a.variant.cmp(&b.variant)));
}

#[allow(clippy::too_many_arguments)]
fn update_variant_stats(
    variants: &mut Vec<AbVariantStats>,
    mode: AbTrialMode,
    variant: &AbVariant,
    wins: u64,
    losses: u64,
    ties: u64,
    first_token_ms: Option<u64>,
    total_ms: Option<u64>,
) {
    if let Some(existing) = variants
        .iter_mut()
        .find(|v| v.mode == mode && v.variant == *variant)
    {
        existing.wins = existing.wins.saturating_add(wins);
        existing.losses = existing.losses.saturating_add(losses);
        existing.ties = existing.ties.saturating_add(ties);
        existing.samples = existing.samples.saturating_add(1);
        existing.first_token_ms.record(first_token_ms);
        existing.total_ms.record(total_ms);
        return;
    }
    let mut ft = AbLatencyTotals::default();
    ft.record(first_token_ms);
    let mut tot = AbLatencyTotals::default();
    tot.record(total_ms);
    variants.push(AbVariantStats {
        mode,
        variant: variant.clone(),
        wins,
        losses,
        ties,
        samples: 1,
        first_token_ms: ft,
        total_ms: tot,
    });
    variants.sort_by(|a, b| a.mode.cmp(&b.mode).then_with(|| a.variant.cmp(&b.variant)));
}

fn update_matchup_stats(matchups: &mut Vec<AbMatchupStats>, input: &NewAbOutcome, now: &str) {
    let (base_w, chal_w, ties) = match input.outcome {
        AbOutcome::Baseline => (1, 0, 0),
        AbOutcome::Challenger => (0, 1, 0),
        AbOutcome::Tie => (0, 0, 1),
    };
    if let Some(existing) = matchups.iter_mut().find(|m| {
        m.mode == input.mode && m.baseline == input.baseline && m.challenger == input.challenger
    }) {
        existing.baseline_wins = existing.baseline_wins.saturating_add(base_w);
        existing.challenger_wins = existing.challenger_wins.saturating_add(chal_w);
        existing.ties = existing.ties.saturating_add(ties);
        existing.samples = existing.samples.saturating_add(1);
        existing
            .baseline_first_token_ms
            .record(input.baseline_first_token_ms);
        existing.baseline_total_ms.record(input.baseline_total_ms);
        existing
            .challenger_first_token_ms
            .record(input.challenger_first_token_ms);
        existing
            .challenger_total_ms
            .record(input.challenger_total_ms);
        existing.last_recorded_at = now.to_owned();
        return;
    }
    // Check reverse order (challenger vs baseline) so opposite directions combine cleanly?
    // Keep directed (baseline vs challenger) distinct so the summary matches configured trials.
    let mut b_ft = AbLatencyTotals::default();
    b_ft.record(input.baseline_first_token_ms);
    let mut b_tot = AbLatencyTotals::default();
    b_tot.record(input.baseline_total_ms);
    let mut c_ft = AbLatencyTotals::default();
    c_ft.record(input.challenger_first_token_ms);
    let mut c_tot = AbLatencyTotals::default();
    c_tot.record(input.challenger_total_ms);
    matchups.push(AbMatchupStats {
        mode: input.mode,
        baseline: input.baseline.clone(),
        challenger: input.challenger.clone(),
        baseline_wins: base_w,
        challenger_wins: chal_w,
        ties,
        samples: 1,
        baseline_first_token_ms: b_ft,
        baseline_total_ms: b_tot,
        challenger_first_token_ms: c_ft,
        challenger_total_ms: c_tot,
        first_recorded_at: now.to_owned(),
        last_recorded_at: now.to_owned(),
    });
    matchups.sort_by(|a, b| {
        a.mode
            .cmp(&b.mode)
            .then_with(|| a.baseline.cmp(&b.baseline))
            .then_with(|| a.challenger.cmp(&b.challenger))
    });
}

impl StoredCloudConsent {
    fn from_domain(c: &CloudConsent) -> Self {
        Self {
            granted: c.granted,
            disclosure_version: c.disclosure_version,
            granted_at: c.granted_at.clone(),
            revoked_at: c.revoked_at.clone(),
        }
    }

    fn to_domain(&self) -> CloudConsent {
        CloudConsent {
            granted: self.granted,
            disclosure_version: self.disclosure_version,
            granted_at: self.granted_at.clone(),
            revoked_at: self.revoked_at.clone(),
        }
    }
}

impl StoredAgentSettings {
    fn from_domain(s: &AgentSettings) -> Self {
        Self {
            paused: s.paused,
            conversation_model: s.conversation_model.clone(),
            pause_review_model: s.pause_review_model.clone(),
            review_model: s.review_model.clone(),
            conversation_locality: s
                .conversation_locality
                .map(StoredModelLocality::from_domain),
            pause_review_locality: s
                .pause_review_locality
                .map(StoredModelLocality::from_domain),
            review_locality: s.review_locality.map(StoredModelLocality::from_domain),
            conversation_prompt: s.conversation_prompt.clone(),
            pause_review_prompt: s.pause_review_prompt.clone(),
            review_prompt: s.review_prompt.clone(),
            active_ab_trial: s
                .active_ab_trial
                .as_ref()
                .map(StoredAbTrialConfig::from_domain),
            cloud_consent: StoredCloudConsent::from_domain(&s.cloud_consent),
        }
    }

    fn to_domain(&self) -> Option<AgentSettings> {
        let active_ab_trial = match self.active_ab_trial.as_ref() {
            Some(raw) => Some(raw.to_domain()?),
            None => None,
        };
        Some(AgentSettings {
            paused: self.paused,
            conversation_model: self.conversation_model.clone(),
            pause_review_model: self.pause_review_model.clone(),
            review_model: self.review_model.clone(),
            conversation_locality: self
                .conversation_locality
                .map(StoredModelLocality::to_domain),
            pause_review_locality: self
                .pause_review_locality
                .map(StoredModelLocality::to_domain),
            review_locality: self.review_locality.map(StoredModelLocality::to_domain),
            conversation_prompt: self.conversation_prompt.clone(),
            pause_review_prompt: self.pause_review_prompt.clone(),
            review_prompt: self.review_prompt.clone(),
            active_ab_trial,
            cloud_consent: self.cloud_consent.to_domain(),
        })
    }
}

impl StoredFinding {
    fn from_domain(f: &Finding, audit: &AuditRecord, acted_recorded: bool) -> Self {
        Self {
            id: f.id.as_str().to_owned(),
            document_id: f.document_id.as_str().to_owned(),
            agent: f.agent.as_str().to_owned(),
            category: f.category.as_str().to_owned(),
            confidence: f.confidence,
            note: f.note.clone(),
            passages: f
                .passages
                .iter()
                .map(|p| StoredFindingPassage {
                    document_id: p.document_id.as_str().to_owned(),
                    content_hash: p.content_hash.clone(),
                    block_kind: p.block_kind.as_str().to_owned(),
                    quote: p.quote.clone(),
                    snapshot_id: p.snapshot_id.as_str().to_owned(),
                })
                .collect(),
            what_it_read: StoredWhatItRead::from_domain(&f.what_it_read),
            audit: StoredAuditRecord::from_domain(audit),
            created_at: f.created_at.clone(),
            acted_recorded,
        }
    }

    fn to_domain_finding(&self) -> Option<Finding> {
        let mut passages = Vec::with_capacity(self.passages.len());
        for p in &self.passages {
            passages.push(FindingPassage {
                document_id: ItemId::parse(&p.document_id).ok()?,
                content_hash: p.content_hash.clone(),
                block_kind: BlockKind::parse(&p.block_kind)?,
                quote: p.quote.clone(),
                snapshot_id: SnapshotId::parse(&p.snapshot_id).ok()?,
            });
        }
        Some(Finding {
            id: FindingId::parse(&self.id).ok()?,
            document_id: ItemId::parse(&self.document_id).ok()?,
            agent: BackgroundAgent::parse(&self.agent)?,
            category: FindingCategory::parse(&self.category)?,
            confidence: self.confidence,
            note: self.note.clone(),
            passages,
            what_it_read: self.what_it_read.to_domain()?,
            created_at: self.created_at.clone(),
        })
    }
}

impl StoredDismissal {
    fn from_domain(d: &Dismissal) -> Self {
        Self {
            id: d.id.as_str().to_owned(),
            document_id: d.document_id.as_str().to_owned(),
            agent: d.agent.as_str().to_owned(),
            quote: d.quote.clone(),
            quote_sha256: d.quote_sha256.clone(),
            dismissed_at: d.dismissed_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<Dismissal> {
        Some(Dismissal {
            id: DismissalId::parse(&self.id).ok()?,
            document_id: ItemId::parse(&self.document_id).ok()?,
            agent: BackgroundAgent::parse(&self.agent)?,
            quote: self.quote.clone(),
            quote_sha256: self.quote_sha256.clone(),
            dismissed_at: self.dismissed_at.clone(),
        })
    }
}

impl StoredReviewedPassageHash {
    fn from_domain(h: &ReviewedPassageHash) -> Self {
        Self {
            document_id: h.document_id.as_str().to_owned(),
            passage_content_hash: h.passage_content_hash.clone(),
            agent: h.agent.as_str().to_owned(),
            prompt_version: h.prompt_version.clone(),
            reviewed_at: h.reviewed_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<ReviewedPassageHash> {
        Some(ReviewedPassageHash {
            document_id: ItemId::parse(&self.document_id).ok()?,
            passage_content_hash: self.passage_content_hash.clone(),
            agent: BackgroundAgent::parse(&self.agent)?,
            prompt_version: self.prompt_version.clone(),
            reviewed_at: self.reviewed_at.clone(),
        })
    }
}

impl StoredArtifactCitation {
    fn from_domain(c: &ArtifactCitation) -> Self {
        Self {
            document_id: c.document_id.as_str().to_owned(),
            content_hash: c.content_hash.clone(),
            quote: c.quote.clone(),
        }
    }

    fn to_domain(&self) -> Option<ArtifactCitation> {
        Some(ArtifactCitation {
            document_id: ItemId::parse(&self.document_id).ok()?,
            content_hash: self.content_hash.clone(),
            quote: self.quote.clone(),
        })
    }
}

impl StoredSuppressedCitation {
    fn from_domain(c: &SuppressedCitation) -> Self {
        Self {
            document_id: c.document_id.as_str().to_owned(),
            content_hash: c.content_hash.clone(),
            quote_sha256: c.quote_sha256.clone(),
            quote: c.quote.clone(),
        }
    }

    fn to_domain(&self) -> Option<SuppressedCitation> {
        Some(SuppressedCitation {
            document_id: ItemId::parse(&self.document_id).ok()?,
            content_hash: self.content_hash.clone(),
            quote_sha256: self.quote_sha256.clone(),
            quote: self.quote.clone(),
        })
    }
}

impl StoredArtifactSliceEntry {
    fn from_domain(e: &ArtifactSliceEntry) -> Self {
        Self {
            entry_id: e.entry_id.as_str().to_owned(),
            entry_key: e.entry_key.clone(),
            category: e.category.clone(),
            title: e.title.clone(),
            fields: e.fields.clone(),
            citations: e
                .citations
                .iter()
                .map(StoredArtifactCitation::from_domain)
                .collect(),
        }
    }

    fn to_domain(&self) -> Option<ArtifactSliceEntry> {
        let mut citations = Vec::with_capacity(self.citations.len());
        for c in &self.citations {
            citations.push(c.to_domain()?);
        }
        Some(ArtifactSliceEntry {
            entry_id: ArtifactEntryId::parse(&self.entry_id).ok()?,
            entry_key: self.entry_key.clone(),
            category: self.category.clone(),
            title: self.title.clone(),
            fields: self.fields.clone(),
            citations,
        })
    }
}

impl StoredArtifactSlice {
    fn from_domain(s: &ArtifactSlice) -> Self {
        Self {
            book_root_id: s.book_root_id.as_str().to_owned(),
            document_id: s.document_id.as_str().to_owned(),
            artifact_kind: s.artifact_kind.as_str().to_owned(),
            content_hash: s.content_hash.clone(),
            extracted_at: s.extracted_at.clone(),
            what_it_read: StoredWhatItRead::from_domain(&s.what_it_read),
            audit: StoredAuditRecord::from_domain(&s.audit),
            entries: s
                .entries
                .iter()
                .map(StoredArtifactSliceEntry::from_domain)
                .collect(),
        }
    }

    fn to_domain(&self) -> Option<ArtifactSlice> {
        let mut entries = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            entries.push(e.to_domain()?);
        }
        Some(ArtifactSlice {
            book_root_id: ItemId::parse(&self.book_root_id).ok()?,
            document_id: ItemId::parse(&self.document_id).ok()?,
            artifact_kind: ArtifactKind::parse(&self.artifact_kind)?,
            content_hash: self.content_hash.clone(),
            extracted_at: self.extracted_at.clone(),
            what_it_read: self.what_it_read.to_domain()?,
            audit: self.audit.to_domain()?,
            entries,
        })
    }
}

impl StoredArtifactOverride {
    fn from_domain(o: &ArtifactOverride) -> Self {
        Self {
            entry_id: o.entry_id.as_str().to_owned(),
            book_root_id: o.book_root_id.as_str().to_owned(),
            artifact_kind: o.artifact_kind.as_str().to_owned(),
            entry_key: o.entry_key.clone(),
            title: o.title.clone(),
            fields: o.fields.clone(),
            edited_at: o.edited_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<ArtifactOverride> {
        Some(ArtifactOverride {
            entry_id: ArtifactEntryId::parse(&self.entry_id).ok()?,
            book_root_id: ItemId::parse(&self.book_root_id).ok()?,
            artifact_kind: ArtifactKind::parse(&self.artifact_kind)?,
            entry_key: self.entry_key.clone(),
            title: self.title.clone(),
            fields: self.fields.clone(),
            edited_at: self.edited_at.clone(),
        })
    }
}

impl StoredArtifactSuppression {
    fn from_domain(s: &ArtifactSuppression) -> Self {
        Self {
            entry_id: s.entry_id.as_str().to_owned(),
            book_root_id: s.book_root_id.as_str().to_owned(),
            artifact_kind: s.artifact_kind.as_str().to_owned(),
            entry_key: s.entry_key.clone(),
            suppressed_citations: s
                .suppressed_citations
                .iter()
                .map(StoredSuppressedCitation::from_domain)
                .collect(),
            deleted_at: s.deleted_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<ArtifactSuppression> {
        let mut suppressed_citations = Vec::with_capacity(self.suppressed_citations.len());
        for c in &self.suppressed_citations {
            suppressed_citations.push(c.to_domain()?);
        }
        Some(ArtifactSuppression {
            entry_id: ArtifactEntryId::parse(&self.entry_id).ok()?,
            book_root_id: ItemId::parse(&self.book_root_id).ok()?,
            artifact_kind: ArtifactKind::parse(&self.artifact_kind)?,
            entry_key: self.entry_key.clone(),
            suppressed_citations,
            deleted_at: self.deleted_at.clone(),
        })
    }
}

impl StoredOpenThreadState {
    fn from_domain(s: &OpenThreadState) -> Self {
        Self {
            entry_id: s.entry_id.as_str().to_owned(),
            book_root_id: s.book_root_id.as_str().to_owned(),
            entry_key: s.entry_key.clone(),
            status: s.status.as_str().to_owned(),
            updated_at: s.updated_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<OpenThreadState> {
        Some(OpenThreadState {
            entry_id: ArtifactEntryId::parse(&self.entry_id).ok()?,
            book_root_id: ItemId::parse(&self.book_root_id).ok()?,
            entry_key: self.entry_key.clone(),
            status: OpenThreadStatus::parse(&self.status)?,
            updated_at: self.updated_at.clone(),
        })
    }
}

impl StoredArtifactOverlaysFile {
    fn to_domain(&self) -> Option<ArtifactOverlays> {
        let mut overrides = Vec::with_capacity(self.overrides.len());
        for o in &self.overrides {
            overrides.push(o.to_domain()?);
        }
        let mut suppressions = Vec::with_capacity(self.suppressions.len());
        for s in &self.suppressions {
            suppressions.push(s.to_domain()?);
        }
        let mut open_thread_states = Vec::with_capacity(self.open_thread_states.len());
        for st in &self.open_thread_states {
            open_thread_states.push(st.to_domain()?);
        }
        Some(ArtifactOverlays {
            overrides,
            suppressions,
            open_thread_states,
        })
    }
}
