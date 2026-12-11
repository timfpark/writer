//! Pure domain types, identifiers, cursor codecs, and timestamp helpers for
//! ADR 0014 agent conversations, content-addressed snapshots, and audit
//! records. Free of I/O and external dependencies.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::values::is_lowercase_uuid;
use crate::{InvalidId, ItemId, ItemKind, MAX_TITLE_CHARS, Markdown, Title, WorkspaceItem};

/// Maximum UTF-8 bytes in a writer's chat message (64 KiB, per ADR 0014).
pub const MAX_MESSAGE_BYTES: usize = 65_536;

/// Default page size for cursor-paginated collections (ADR 0004 / ADR 0014).
pub const DEFAULT_PAGE_LIMIT: u32 = 50;

/// Maximum page size for cursor-paginated collections (ADR 0004 / ADR 0014).
pub const MAX_PAGE_LIMIT: u32 = 100;

/// Counts whitespace-delimited words in `text`.
pub fn count_words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// Formats a UTC timestamp from seconds and nanoseconds since the Unix epoch
/// as RFC 3339 with fixed 6-digit microsecond precision so lexicographical
/// ordering matches chronological ordering.
pub fn format_utc_rfc3339(secs: u64, nanos: u32) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;
    let micros = (nanos / 1_000) % 1_000_000;

    // Howard Hinnant's civil-from-days algorithm (Gregorian proleptic calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

/// Current wall-clock UTC timestamp in RFC 3339 format with microsecond precision.
pub fn utc_rfc3339_now() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc_rfc3339(duration.as_secs(), duration.subsec_nanos())
}

/// Current UTC calendar date (`YYYY-MM-DD`), used for non-prose
/// `X-Writer-Run-Id` scoping (`writer-day-YYYY-MM-DD`, ADR 0017).
pub fn utc_date_now() -> String {
    utc_rfc3339_now()[..10].to_owned()
}

/// Non-prose daily interactive writing run identifier (`writer-day-YYYY-MM-DD`
/// in UTC, ADR 0017) sent as `X-Writer-Run-Id` to the local cloud proxy.
pub fn daily_writer_run_id() -> String {
    format!("writer-day-{}", utc_date_now())
}

/// Current required version of the ADR 0017 cloud model consent disclosure.
/// Incrementing this constant forces writers to review and re-accept the
/// updated disclosure before any further cloud calls succeed.
pub const CURRENT_CLOUD_DISCLOSURE_VERSION: u32 = 1;

/// Whether a model executes locally on the writer's machine or via a cloud
/// provider behind the local proxy (ADR 0017).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModelLocality {
    #[default]
    Local,
    Cloud,
}

impl ModelLocality {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Cloud => "cloud",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "cloud" => Some(Self::Cloud),
            _ => None,
        }
    }
}

/// Default legacy provider string applied when deserializing pre-ADR-0017
/// persisted records that lacked explicit provider metadata.
pub const LEGACY_DEFAULT_PROVIDER: &str = "ollama";

/// Persisted workspace-level opt-in cloud model consent (ADR 0017).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudConsent {
    pub granted: bool,
    pub disclosure_version: u32,
    pub granted_at: Option<String>,
    pub revoked_at: Option<String>,
}

impl CloudConsent {
    /// Returns `true` only when consent is granted and matches the current
    /// required disclosure version.
    pub fn is_active(&self) -> bool {
        self.granted && self.disclosure_version == CURRENT_CLOUD_DISCLOSURE_VERSION
    }
}

/// Derives a valid 1..=200 character thread title from arbitrary text without
/// calling a model. Falls back to `"New chat"` when the input has no visible
/// characters.
pub fn derive_thread_title(raw: &str) -> Title {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = collapsed.chars().take(MAX_TITLE_CHARS).collect();
    let trimmed = truncated.trim();
    if trimmed.is_empty() {
        Title::parse("New chat").expect("fallback title is valid")
    } else {
        Title::parse(trimmed).unwrap_or_else(|_| Title::parse("New chat").expect("valid"))
    }
}

macro_rules! uuid_newtype {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn parse(value: &str) -> Result<Self, InvalidId> {
                if is_lowercase_uuid(value) {
                    Ok(Self(value.to_owned()))
                } else {
                    Err(InvalidId)
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

uuid_newtype!(
    ThreadId,
    "A conversation thread's identifier: a lowercase hyphenated UUID."
);
uuid_newtype!(
    TurnId,
    "A conversation turn's identifier: a lowercase hyphenated UUID."
);
uuid_newtype!(
    FindingId,
    "A background finding's identifier: a lowercase hyphenated UUID."
);
uuid_newtype!(
    DismissalId,
    "A finding dismissal's identifier: a lowercase hyphenated UUID."
);

/// A content-addressed text snapshot identifier: 64 lowercase hexadecimal
/// characters representing the full SHA-256 digest of the snapshot's UTF-8
/// bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SnapshotId(String);

impl SnapshotId {
    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        let bytes = value.as_bytes();
        let valid = bytes.len() == 64
            && bytes
                .iter()
                .all(|&byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Two-character hex prefix used for filesystem fan-out directories.
    pub fn shard(&self) -> &str {
        &self.0[..2]
    }
}

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An immutable UTF-8 text snapshot keyed by its full SHA-256 digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSnapshot {
    pub snapshot_id: SnapshotId,
    pub content: Markdown,
    pub word_count: u32,
    pub byte_length: u32,
    pub created_at: String,
}

/// How much of a document was read for a turn or finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingScope {
    Whole,
    AroundSelection,
    AroundCursor,
}

/// The kind of source recorded in `WhatItRead`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadSourceKind {
    Document,
    Selection,
    Finding,
    ContextDocument,
    LivingArtifact,
    History,
    Diff,
}

/// One source entry shown inside the collapsed `What it read` disclosure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadSource {
    pub kind: ReadSourceKind,
    pub document_id: Option<ItemId>,
    pub title: Option<String>,
    pub scope: Option<ReadingScope>,
    pub snapshot_id: Option<SnapshotId>,
    pub artifact_kind: Option<String>,
    pub word_count: u32,
    pub label: String,
}

/// What triggered an agent turn or background run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    WriterMessage,
    FindingHandoff,
    TypingPause,
    ChapterSettled,
    ArtifactEdited,
    SessionIdle,
}

/// Structured disclosure facts shown in `What it read` (excludes timings and
/// token counts, which stay on [`AuditRecord`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhatItRead {
    pub sources: Vec<ReadSource>,
    pub reason: String,
    pub trigger: TriggerKind,
    pub model: String,
    pub prompt_version: Option<String>,
    pub total_words: u32,
    pub dropped_history_turns: u32,
    pub locality: ModelLocality,
    pub provider: String,
    pub sku: Option<String>,
}

/// Terminal outcome recorded in an [`AuditRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditOutcome {
    Completed,
    Stopped,
    Preempted,
    Paused,
    Failed,
}

/// Problem code values recorded on failed turns and audit records, matching
/// ADR 0004's `ProblemCode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditErrorCode {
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

/// Model runtime timing and token metrics kept strictly on [`AuditRecord`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyMetrics {
    pub first_token_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub load_ms: Option<u64>,
    pub prompt_eval_ms: Option<u64>,
    pub eval_ms: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// Complete audit record for one turn or background run.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditRecord {
    pub what_it_read: WhatItRead,
    pub prompt_digest: Option<String>,
    pub outcome: AuditOutcome,
    pub error_code: Option<AuditErrorCode>,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub metrics: Option<ReplyMetrics>,
    pub cost_usd: Option<f64>,
}

/// One passage reference carried on a pinned finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedPassage {
    pub document_id: ItemId,
    pub content_hash: String,
    pub block_kind: String,
    pub quote: String,
    pub snapshot_id: Option<SnapshotId>,
}

/// Self-contained finding copy pinned to a chat thread on handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedFinding {
    pub finding_id: FindingId,
    pub agent: String,
    pub quote: String,
    pub note: String,
    pub passages: Vec<PinnedPassage>,
}

/// A persisted chat thread's metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub id: ThreadId,
    pub document_id: ItemId,
    pub document_title: Title,
    pub document_deleted: bool,
    pub finding_id: Option<FindingId>,
    pub pinned_finding: Option<PinnedFinding>,
    pub title: Title,
    pub unread: bool,
    pub streaming: bool,
    pub last_turn_document_snapshot_id: Option<SnapshotId>,
    pub last_turn_draft_snapshot_id: Option<SnapshotId>,
    pub turn_count: u32,
    pub created_at: String,
    pub last_activity_at: String,
}

/// Summary row returned by `list_threads`.
pub type ThreadSummary = Thread;

/// Who started a conversation turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnInitiator {
    Writer,
    FindingHandoff,
}

/// Lifecycle state of a persisted turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Streaming,
    Completed,
    Stopped,
    Failed,
}

/// Exact selected text focused on for a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSelection {
    pub text: String,
}

/// Additional document attached to a turn via `+ Context`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnAddedDocument {
    pub document_id: ItemId,
    pub title: Title,
    pub snapshot_id: SnapshotId,
    pub word_count: u32,
}

/// One persisted turn inside a chat thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    pub id: TurnId,
    pub thread_id: ThreadId,
    pub sequence: u32,
    pub initiator: TurnInitiator,
    pub user_message: String,
    pub assistant_reply: String,
    pub status: TurnStatus,
    pub error_code: Option<AuditErrorCode>,
    pub draft_snapshot_id: SnapshotId,
    pub continued_against_current_draft: bool,
    pub selection: Option<TurnSelection>,
    pub added_documents: Vec<TurnAddedDocument>,
    pub what_it_read: WhatItRead,
    pub created_at: String,
    pub completed_at: Option<String>,
}

/// One turn's audit entry returned by `thread_audit`.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnAudit {
    pub turn_id: TurnId,
    pub sequence: u32,
    pub audit: AuditRecord,
}

/// Input to create a thread idempotently by `id` or `finding_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewThread {
    pub id: ThreadId,
    pub document_id: ItemId,
    pub document_title: Title,
    pub finding_id: Option<FindingId>,
    pub pinned_finding: Option<PinnedFinding>,
    pub title: Title,
}

/// Whether `create_thread` created a new thread (`201`) or returned an
/// existing one (`200`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreatedThread {
    New(Thread),
    Existing(Thread),
}

impl CreatedThread {
    pub fn thread(&self) -> &Thread {
        match self {
            Self::New(thread) | Self::Existing(thread) => thread,
        }
    }

    pub fn into_thread(self) -> Thread {
        match self {
            Self::New(thread) | Self::Existing(thread) => thread,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self, Self::New(_))
    }
}

/// Input to start a new streaming turn in a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTurn {
    pub id: TurnId,
    pub thread_id: ThreadId,
    pub initiator: TurnInitiator,
    pub user_message: String,
    pub document_title: Option<Title>,
    pub document_snapshot_id: SnapshotId,
    pub draft_snapshot_id: SnapshotId,
    pub continued_against_current_draft: bool,
    pub selection: Option<TurnSelection>,
    pub added_documents: Vec<TurnAddedDocument>,
    pub what_it_read: WhatItRead,
    pub prompt_digest: Option<String>,
    /// Optional snapshot contents to persist and claim atomically in the same
    /// locked operation as starting the turn.
    pub snapshots: Vec<Markdown>,
}

/// Terminal update finalizing a streaming turn.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnCompletion {
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub assistant_reply: String,
    pub status: TurnStatus,
    pub error_code: Option<AuditErrorCode>,
    pub what_it_read: WhatItRead,
    pub prompt_digest: Option<String>,
    pub metrics: Option<ReplyMetrics>,
    pub cost_usd: Option<f64>,
    pub document_snapshot_id: SnapshotId,
    pub draft_snapshot_id: SnapshotId,
}

/// One turn together with its full audit record, used in state dumps.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnWithAudit {
    pub turn: Turn,
    pub audit: AuditRecord,
    pub suggestion_outcome: Option<SuggestionOutcome>,
}

/// One thread together with all of its turns and audits, used in state dumps.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadDump {
    pub thread: Thread,
    pub turns: Vec<TurnWithAudit>,
}

/// Top-level ProseMirror block kind addressed by a passage anchor (ADR 0013).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockKind {
    Paragraph,
    Heading,
    CodeBlock,
    Other,
}

impl BlockKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Paragraph => "paragraph",
            Self::Heading => "heading",
            Self::CodeBlock => "codeBlock",
            Self::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "paragraph" => Some(Self::Paragraph),
            "heading" => Some(Self::Heading),
            "codeBlock" => Some(Self::CodeBlock),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

/// Category filter tabs defined in ADR 0011 and ADR 0014.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FindingCategory {
    Prose,
    Continuity,
    Questions,
    Chapter,
    Rules,
}

impl FindingCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prose => "prose",
            Self::Continuity => "continuity",
            Self::Questions => "questions",
            Self::Chapter => "chapter",
            Self::Rules => "rules",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "prose" => Some(Self::Prose),
            "continuity" => Some(Self::Continuity),
            "questions" => Some(Self::Questions),
            "chapter" => Some(Self::Chapter),
            "rules" => Some(Self::Rules),
            _ => None,
        }
    }
}

/// Background agent identifiers from ADR 0014.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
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

impl BackgroundAgent {
    /// The five pause-triggered agents shipped in backlog 35.
    pub const PAUSE_AGENTS: [Self; 5] = [
        Self::WeakProse,
        Self::Clarity,
        Self::OpenQuestions,
        Self::PovAndTense,
        Self::Repetition,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WeakProse => "weakProse",
            Self::Clarity => "clarity",
            Self::OpenQuestions => "openQuestions",
            Self::PovAndTense => "povAndTense",
            Self::Repetition => "repetition",
            Self::Continuity => "continuity",
            Self::ScenePurposeAndPacing => "scenePurposeAndPacing",
            Self::CharacterVoice => "characterVoice",
            Self::WriterRules => "writerRules",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::WeakProse => "Weak prose",
            Self::Clarity => "Clarity",
            Self::OpenQuestions => "Open questions",
            Self::PovAndTense => "Point of view and tense",
            Self::Repetition => "Repetition",
            Self::Continuity => "Continuity check",
            Self::ScenePurposeAndPacing => "Scene purpose and pacing",
            Self::CharacterVoice => "Character voice",
            Self::WriterRules => "The writer's own rules",
        }
    }

    pub const fn category(self) -> FindingCategory {
        match self {
            Self::WeakProse | Self::Clarity | Self::PovAndTense | Self::Repetition => {
                FindingCategory::Prose
            }
            Self::OpenQuestions => FindingCategory::Questions,
            Self::Continuity => FindingCategory::Continuity,
            Self::ScenePurposeAndPacing | Self::CharacterVoice => FindingCategory::Chapter,
            Self::WriterRules => FindingCategory::Rules,
        }
    }

    /// The A/B trial execution mode responsible for producing findings from this agent.
    pub const fn trial_mode(self) -> AbTrialMode {
        match self {
            Self::WeakProse
            | Self::Clarity
            | Self::OpenQuestions
            | Self::PovAndTense
            | Self::Repetition => AbTrialMode::PauseReview,
            Self::Continuity
            | Self::ScenePurposeAndPacing
            | Self::CharacterVoice
            | Self::WriterRules => AbTrialMode::Review,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "weakProse" | "weak-prose" => Some(Self::WeakProse),
            "clarity" => Some(Self::Clarity),
            "openQuestions" | "open-questions" => Some(Self::OpenQuestions),
            "povAndTense" | "povTense" | "pov-tense" => Some(Self::PovAndTense),
            "repetition" => Some(Self::Repetition),
            "continuity" => Some(Self::Continuity),
            "scenePurposeAndPacing" => Some(Self::ScenePurposeAndPacing),
            "characterVoice" => Some(Self::CharacterVoice),
            "writerRules" => Some(Self::WriterRules),
            _ => None,
        }
    }
}

/// Durable passage anchor persisted on a background finding (ADR 0013 / ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindingPassage {
    pub document_id: ItemId,
    pub content_hash: String,
    pub block_kind: BlockKind,
    pub quote: String,
    pub snapshot_id: SnapshotId,
}

/// One persisted advice-only background finding (ADR 0014).
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub id: FindingId,
    pub document_id: ItemId,
    pub agent: BackgroundAgent,
    pub category: FindingCategory,
    /// Confidence score in `0.0..=1.0`.
    pub confidence: f64,
    pub note: String,
    pub passages: Vec<FindingPassage>,
    pub what_it_read: WhatItRead,
    pub created_at: String,
}

/// One finding paired with its full [`AuditRecord`].
#[derive(Clone, Debug, PartialEq)]
pub struct FindingWithAudit {
    pub finding: Finding,
    pub audit: AuditRecord,
    pub acted_recorded: bool,
}

/// Optional `(promptName, promptDigest)` fallbacks by review mode when a
/// finding's `WhatItRead` omits a full `name@digest` version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindingFallbackPrompts {
    pub pause_review: Option<(String, String)>,
    pub review: Option<(String, String)>,
}

impl FindingFallbackPrompts {
    pub fn for_mode(&self, mode: AbTrialMode) -> Option<(&str, &str)> {
        let pair = match mode {
            AbTrialMode::PauseReview => self.pause_review.as_ref(),
            AbTrialMode::Review => self.review.as_ref(),
            AbTrialMode::Conversation => None,
        };
        pair.map(|(name, digest)| (name.as_str(), digest.as_str()))
    }
}

/// Per-chapter Reader reaction card returned alongside document findings (ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReaderReaction {
    pub document_id: ItemId,
    pub content_hash: String,
    pub snapshot_id: SnapshotId,
    pub engagement: String,
    pub confusion: String,
    pub predictions: String,
    pub stale: bool,
    pub what_it_read: WhatItRead,
    pub created_at: String,
}

/// Active findings and optional chapter reader reaction for one document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocumentFindings {
    pub items: Vec<Finding>,
    pub reader_reaction: Option<ReaderReaction>,
}

/// Input to replace active findings for reviewed passages or agents on a document.
#[derive(Clone, Debug, PartialEq)]
pub struct FindingsUpdate {
    pub document_id: ItemId,
    /// Agents whose findings on the targeted passages are replaced. Empty means
    /// all pause agents on the targeted passages.
    pub replaced_agents: Vec<BackgroundAgent>,
    /// Passage content hashes covered by this review. `None` replaces all
    /// findings for `replaced_agents` on the document.
    pub replaced_passage_hashes: Option<Vec<String>>,
    /// Current passage content hashes in the document, used to prune findings
    /// and reviewed hashes for deleted or edited passages.
    pub active_passage_hashes: Option<Vec<String>>,
    /// New findings with their audit records to persist.
    pub findings: Vec<FindingWithAudit>,
    /// Snapshot contents to persist atomically before claiming ownership.
    pub snapshots: Vec<Markdown>,
}

/// Persisted dismissal suppressing one agent on one exact passage quote (ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dismissal {
    pub id: DismissalId,
    pub document_id: ItemId,
    pub agent: BackgroundAgent,
    pub quote: String,
    pub quote_sha256: String,
    pub dismissed_at: String,
}

/// Input to idempotently create a dismissal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewDismissal {
    pub id: DismissalId,
    pub document_id: ItemId,
    pub agent: BackgroundAgent,
    pub quote: String,
    pub quote_sha256: String,
}

/// Whether `create_dismissal` created a new dismissal (`201`) or returned an
/// existing one (`200`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreatedDismissal {
    New(Dismissal),
    Existing(Dismissal),
}

impl CreatedDismissal {
    pub fn dismissal(&self) -> &Dismissal {
        match self {
            Self::New(d) | Self::Existing(d) => d,
        }
    }

    pub fn into_dismissal(self) -> Dismissal {
        match self {
            Self::New(d) | Self::Existing(d) => d,
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self, Self::New(_))
    }
}

/// Persisted record of an already-reviewed passage so unchanged text skips
/// model calls across sessions and restarts (ADR 0013 / ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedPassageHash {
    pub document_id: ItemId,
    pub passage_content_hash: String,
    pub agent: BackgroundAgent,
    pub prompt_version: String,
    pub reviewed_at: String,
}

/// Execution mode covered by an A/B trial or implicit outcome counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AbTrialMode {
    Conversation,
    PauseReview,
    Review,
}

impl AbTrialMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::PauseReview => "pauseReview",
            Self::Review => "review",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "conversation" => Some(Self::Conversation),
            "pauseReview" => Some(Self::PauseReview),
            "review" => Some(Self::Review),
            _ => None,
        }
    }
}

/// Identifies one `(model, promptName, promptDigest)` variant in A/B trials
/// and statistics. Holds identifiers and digests only, never prose.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AbVariant {
    pub model: String,
    pub prompt_name: String,
    /// First 12 lowercase hex characters of the prompt template's SHA-256.
    pub prompt_digest: String,
}

impl AbVariant {
    pub fn prompt_version(&self) -> String {
        if self.prompt_digest.is_empty() {
            self.prompt_name.clone()
        } else {
            format!("{}@{}", self.prompt_name, self.prompt_digest)
        }
    }

    /// Derives a zero-prose variant key from a persisted `WhatItRead` and
    /// optional full `AuditRecord::prompt_digest`, using `fallback_prompt`
    /// (`(promptName, promptDigest)`) when the record omitted a prompt version
    /// (for example in scripted chat mode).
    pub fn from_what_it_read(
        what_it_read: &WhatItRead,
        audit_prompt_digest: Option<&str>,
        fallback_prompt: Option<(&str, &str)>,
    ) -> Self {
        let model = {
            let trimmed = what_it_read.model.trim();
            if trimmed.is_empty() {
                "unknown".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let short_audit = audit_prompt_digest
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(12).collect::<String>());

        let (prompt_name, prompt_digest) = match what_it_read
            .prompt_version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(version) => {
                if let Some((name, digest)) = version.split_once('@')
                    && !name.is_empty()
                    && !digest.is_empty()
                {
                    (name.to_owned(), digest.to_owned())
                } else if let Some(digest) = short_audit {
                    (version.to_owned(), digest)
                } else if let Some((fb_name, fb_digest)) = fallback_prompt {
                    (fb_name.to_owned(), fb_digest.to_owned())
                } else {
                    (version.to_owned(), String::new())
                }
            }
            None => match fallback_prompt {
                Some((fb_name, fb_digest)) => (fb_name.to_owned(), fb_digest.to_owned()),
                None => ("default".to_owned(), short_audit.unwrap_or_default()),
            },
        };

        Self {
            model,
            prompt_name,
            prompt_digest,
        }
    }
}

/// Which dimension(s) differ between a trial's baseline and challenger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AbTrialVariation {
    Model,
    Prompt,
    Both,
}

impl AbTrialVariation {
    pub fn between(baseline: &AbVariant, challenger: &AbVariant) -> Option<Self> {
        let model_differs = baseline.model != challenger.model;
        let prompt_differs = baseline.prompt_name != challenger.prompt_name
            || baseline.prompt_digest != challenger.prompt_digest;
        match (model_differs, prompt_differs) {
            (true, true) => Some(Self::Both),
            (true, false) => Some(Self::Model),
            (false, true) => Some(Self::Prompt),
            (false, false) => None,
        }
    }
}

/// Writer preference resolved against baseline vs challenger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AbOutcome {
    Baseline,
    Challenger,
    Tie,
}

impl AbOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Challenger => "challenger",
            Self::Tie => "tie",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "baseline" => Some(Self::Baseline),
            "challenger" => Some(Self::Challenger),
            "tie" => Some(Self::Tie),
            _ => None,
        }
    }
}

/// Why a configured A/B trial stopped sampling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AbTrialEndedReason {
    Stopped,
    CountReached,
    PeriodEnded,
    BaselineChanged,
}

impl AbTrialEndedReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::CountReached => "countReached",
            Self::PeriodEnded => "periodEnded",
            Self::BaselineChanged => "baselineChanged",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "stopped" => Some(Self::Stopped),
            "countReached" => Some(Self::CountReached),
            "periodEnded" => Some(Self::PeriodEnded),
            "baselineChanged" => Some(Self::BaselineChanged),
            _ => None,
        }
    }
}

/// Persisted configuration and progress for an opt-in blind A/B trial.
/// Stores identifiers, counts, and timestamps only — never prose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbTrialConfig {
    pub trial_id: String,
    pub mode: AbTrialMode,
    pub baseline: AbVariant,
    pub challenger: AbVariant,
    /// Persisted execution locality for `baseline.model` so custom proxy
    /// aliases route to the proxy after restart before model discovery runs.
    pub baseline_locality: Option<ModelLocality>,
    /// Persisted execution locality for `challenger.model`.
    pub challenger_locality: Option<ModelLocality>,
    /// Percentage of eligible turns sampled (1..=100).
    pub sampling_percent: u8,
    /// Optional cap on recorded blind choices.
    pub max_samples: Option<u32>,
    /// Optional RFC 3339 UTC timestamp after which the trial stops sampling.
    pub ends_at: Option<String>,
    pub completed_samples: u32,
    pub active: bool,
    pub ended_reason: Option<AbTrialEndedReason>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

/// Aggregated latency totals in milliseconds (zero prose).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbLatencyTotals {
    pub sum_ms: u64,
    pub count: u64,
}

impl AbLatencyTotals {
    pub fn record(&mut self, value_ms: Option<u64>) {
        if let Some(ms) = value_ms {
            self.sum_ms = self.sum_ms.saturating_add(ms);
            self.count = self.count.saturating_add(1);
        }
    }

    pub fn mean_ms(&self) -> Option<u64> {
        self.sum_ms.checked_div(self.count)
    }
}

/// Zero-prose aggregate statistics for one `(mode, model, promptName, promptDigest)` variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbVariantStats {
    pub mode: AbTrialMode,
    pub variant: AbVariant,
    pub wins: u64,
    pub losses: u64,
    pub ties: u64,
    pub samples: u64,
    pub first_token_ms: AbLatencyTotals,
    pub total_ms: AbLatencyTotals,
}

impl AbVariantStats {
    pub fn win_rate(&self) -> Option<f64> {
        if self.samples == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.wins as f64 / self.samples as f64)
        }
    }
}

/// Zero-prose head-to-head aggregate statistics for one `(mode, baseline, challenger)` matchup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbMatchupStats {
    pub mode: AbTrialMode,
    pub baseline: AbVariant,
    pub challenger: AbVariant,
    pub baseline_wins: u64,
    pub challenger_wins: u64,
    pub ties: u64,
    pub samples: u64,
    pub baseline_first_token_ms: AbLatencyTotals,
    pub baseline_total_ms: AbLatencyTotals,
    pub challenger_first_token_ms: AbLatencyTotals,
    pub challenger_total_ms: AbLatencyTotals,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

impl AbMatchupStats {
    pub fn baseline_win_rate(&self) -> Option<f64> {
        if self.samples == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.baseline_wins as f64 / self.samples as f64)
        }
    }

    pub fn challenger_win_rate(&self) -> Option<f64> {
        if self.samples == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.challenger_wins as f64 / self.samples as f64)
        }
    }
}

/// Implicit writer action observed on a background finding (zero prose).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FindingImplicitOutcome {
    Acted,
    Dismissed,
}

impl FindingImplicitOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Acted => "acted",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "acted" => Some(Self::Acted),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

/// Implicit writer adoption outcome observed on a conversation reply's
/// suggestion (zero prose).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SuggestionOutcome {
    Kept,
    Edited,
    Discarded,
}

impl SuggestionOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Edited => "edited",
            Self::Discarded => "discarded",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "kept" => Some(Self::Kept),
            "edited" => Some(Self::Edited),
            "discarded" => Some(Self::Discarded),
            _ => None,
        }
    }
}

/// Durable zero-prose implicit finding act/dismiss counters keyed by
/// `(mode, agent, model, promptName, promptDigest)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindingOutcomeStats {
    pub mode: AbTrialMode,
    pub agent: BackgroundAgent,
    pub variant: AbVariant,
    pub acted: u64,
    pub dismissed: u64,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

impl FindingOutcomeStats {
    pub fn total(&self) -> u64 {
        self.acted.saturating_add(self.dismissed)
    }

    pub fn act_rate(&self) -> Option<f64> {
        let total = self.total();
        if total == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.acted as f64 / total as f64)
        }
    }

    pub fn dismiss_rate(&self) -> Option<f64> {
        let total = self.total();
        if total == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.dismissed as f64 / total as f64)
        }
    }
}

/// Durable zero-prose implicit conversation suggestion keep/edit/discard
/// counters keyed by `(mode, model, promptName, promptDigest)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionOutcomeStats {
    pub mode: AbTrialMode,
    pub variant: AbVariant,
    pub kept: u64,
    pub edited: u64,
    pub discarded: u64,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

impl SuggestionOutcomeStats {
    pub fn total(&self) -> u64 {
        self.kept
            .saturating_add(self.edited)
            .saturating_add(self.discarded)
    }

    pub fn kept_rate(&self) -> Option<f64> {
        let total = self.total();
        if total == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.kept as f64 / total as f64)
        }
    }

    pub fn edited_rate(&self) -> Option<f64> {
        let total = self.total();
        if total == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.edited as f64 / total as f64)
        }
    }

    pub fn discarded_rate(&self) -> Option<f64> {
        let total = self.total();
        if total == 0 {
            None
        } else {
            #[allow(clippy::cast_precision_loss)]
            Some(self.discarded as f64 / total as f64)
        }
    }
}

/// Zero-prose A/B and implicit outcome statistics persisted in `AgentStore`
/// and `AgentStateDump`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbStats {
    pub variants: Vec<AbVariantStats>,
    pub matchups: Vec<AbMatchupStats>,
    pub finding_outcomes: Vec<FindingOutcomeStats>,
    pub suggestion_outcomes: Vec<SuggestionOutcomeStats>,
}

impl AbStats {
    pub fn total_samples(&self) -> u64 {
        self.matchups.iter().map(|m| m.samples).sum()
    }
}

/// One zero-prose blind choice outcome recorded into `AgentStore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAbOutcome {
    pub trial_id: Option<String>,
    pub mode: AbTrialMode,
    pub baseline: AbVariant,
    pub challenger: AbVariant,
    pub outcome: AbOutcome,
    pub baseline_first_token_ms: Option<u64>,
    pub baseline_total_ms: Option<u64>,
    pub challenger_first_token_ms: Option<u64>,
    pub challenger_total_ms: Option<u64>,
}

/// Persisted pair-writer settings (global Pause, per-mode model and prompt
/// choices, opt-in cloud consent, and opt-in A/B trial configuration).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentSettings {
    pub paused: bool,
    pub conversation_model: Option<String>,
    pub pause_review_model: Option<String>,
    pub review_model: Option<String>,
    pub conversation_locality: Option<ModelLocality>,
    pub pause_review_locality: Option<ModelLocality>,
    pub review_locality: Option<ModelLocality>,
    pub conversation_prompt: Option<String>,
    pub pause_review_prompt: Option<String>,
    pub review_prompt: Option<String>,
    pub active_ab_trial: Option<AbTrialConfig>,
    pub cloud_consent: CloudConsent,
}

/// Per-document background review state exported in [`AgentStateDump`].
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentFindingsDump {
    pub document_id: ItemId,
    pub findings: Vec<FindingWithAudit>,
    pub dismissals: Vec<Dismissal>,
    pub reviewed_hashes: Vec<ReviewedPassageHash>,
}

/// Book-scoped living artifact kinds across Wave 1 and ADR 0011's nonfiction seam (ADR 0014).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ArtifactKind {
    StoryNotes,
    Timeline,
    ReverseOutline,
    OpenThreads,
    Terminology,
    ConceptOrder,
}

impl ArtifactKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StoryNotes => "storyNotes",
            Self::Timeline => "timeline",
            Self::ReverseOutline => "reverseOutline",
            Self::OpenThreads => "openThreads",
            Self::Terminology => "terminology",
            Self::ConceptOrder => "conceptOrder",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "storyNotes" => Some(Self::StoryNotes),
            "timeline" => Some(Self::Timeline),
            "reverseOutline" => Some(Self::ReverseOutline),
            "openThreads" => Some(Self::OpenThreads),
            "terminology" => Some(Self::Terminology),
            "conceptOrder" => Some(Self::ConceptOrder),
            _ => None,
        }
    }
}

/// An opaque living-artifact entry identifier: 64 lowercase hexadecimal
/// characters representing `SHA-256("writer-artifact-entry-v1\0" + bookRootId
/// + "\0" + artifactKind + "\0" + entryKey)` (ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArtifactEntryId(String);

impl ArtifactEntryId {
    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        let bytes = value.as_bytes();
        let valid = bytes.len() == 64
            && bytes
                .iter()
                .all(|&byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ArtifactEntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Builds the canonical byte payload hashed with SHA-256 to derive an
/// [`ArtifactEntryId`] (ADR 0014).
pub fn artifact_entry_id_preimage(
    book_root_id: &ItemId,
    artifact_kind: ArtifactKind,
    entry_key: &str,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        25 + book_root_id.as_str().len() + artifact_kind.as_str().len() + entry_key.len() + 3,
    );
    out.extend_from_slice(b"writer-artifact-entry-v1\0");
    out.extend_from_slice(book_root_id.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(artifact_kind.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(entry_key.as_bytes());
    out
}

/// Ownership and conflict provenance of a merged living-artifact entry (ADR 0011 / ADR 0014).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArtifactProvenance {
    Extracted,
    EditedByYou,
    Conflict,
}

impl ArtifactProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Extracted => "extracted",
            Self::EditedByYou => "editedByYou",
            Self::Conflict => "conflict",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "extracted" => Some(Self::Extracted),
            "editedByYou" => Some(Self::EditedByYou),
            "conflict" => Some(Self::Conflict),
            _ => None,
        }
    }
}

/// Writer-controlled status on an `openThreads` living-artifact entry (ADR 0014).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpenThreadStatus {
    Open,
    Resolved,
    IntentionallyOpen,
}

impl OpenThreadStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::IntentionallyOpen => "intentionallyOpen",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "resolved" => Some(Self::Resolved),
            "intentionallyOpen" => Some(Self::IntentionallyOpen),
            _ => None,
        }
    }
}

/// One verbatim passage citation supporting a living-artifact entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactCitation {
    pub document_id: ItemId,
    /// SHA-256 hash of the citing passage block (distinct from `ArtifactSlice.content_hash`).
    pub content_hash: String,
    pub quote: String,
}

/// One passage citation captured when a writer deletes an extracted entry (ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SuppressedCitation {
    pub document_id: ItemId,
    /// SHA-256 hash of the citing passage block when deleted.
    pub content_hash: String,
    /// Full 64-char SHA-256 hex digest of the exact verbatim `quote`.
    pub quote_sha256: String,
    pub quote: String,
}

/// One extracted entry inside a per-chapter [`ArtifactSlice`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactSliceEntry {
    pub entry_id: ArtifactEntryId,
    pub entry_key: String,
    pub category: String,
    pub title: String,
    pub fields: BTreeMap<String, String>,
    pub citations: Vec<ArtifactCitation>,
}

/// Per-chapter extracted living-artifact slice keyed by `(book_root_id, document_id, artifact_kind)`.
#[derive(Clone, Debug, PartialEq)]
pub struct ArtifactSlice {
    pub book_root_id: ItemId,
    pub document_id: ItemId,
    pub artifact_kind: ArtifactKind,
    /// The chapter's ADR 0006 `revision` when extracted.
    pub content_hash: String,
    pub extracted_at: String,
    pub what_it_read: WhatItRead,
    pub audit: AuditRecord,
    pub entries: Vec<ArtifactSliceEntry>,
}

/// Authoritative writer override (`Edited by you`), reversible via `Revert to extracted`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactOverride {
    pub entry_id: ArtifactEntryId,
    pub book_root_id: ItemId,
    pub artifact_kind: ArtifactKind,
    pub entry_key: String,
    pub title: String,
    pub fields: BTreeMap<String, String>,
    pub edited_at: String,
}

/// Deleted-entry suppression keyed to citing passage hashes and verbatim quotes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactSuppression {
    pub entry_id: ArtifactEntryId,
    pub book_root_id: ItemId,
    pub artifact_kind: ArtifactKind,
    pub entry_key: String,
    pub suppressed_citations: Vec<SuppressedCitation>,
    pub deleted_at: String,
}

/// Persisted `openThreads` status overlay (`open`, `resolved`, or `intentionallyOpen`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenThreadState {
    pub entry_id: ArtifactEntryId,
    pub book_root_id: ItemId,
    pub entry_key: String,
    pub status: OpenThreadStatus,
    pub updated_at: String,
}

/// All writer overlays stored for one `book_root_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactOverlays {
    pub overrides: Vec<ArtifactOverride>,
    pub suppressions: Vec<ArtifactSuppression>,
    pub open_thread_states: Vec<OpenThreadState>,
}

/// Resolution of an opaque external `entry_id` back to its internal identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactEntryRef {
    pub entry_id: ArtifactEntryId,
    pub book_root_id: ItemId,
    pub artifact_kind: ArtifactKind,
    pub entry_key: String,
}

/// One merged living-artifact entry returned by `GET /api/v1/artifacts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactEntry {
    pub entry_id: ArtifactEntryId,
    pub book_root_id: ItemId,
    pub artifact_kind: ArtifactKind,
    pub category: String,
    pub title: String,
    pub fields: BTreeMap<String, String>,
    pub provenance: ArtifactProvenance,
    pub stale: bool,
    pub citations: Vec<ArtifactCitation>,
    pub thread_state: Option<OpenThreadStatus>,
}

/// One document whose `book_root_id` changed during a workspace move or external reconciliation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookScopeChange {
    pub document_id: ItemId,
    pub old_book_root_id: ItemId,
    pub new_book_root_id: ItemId,
}

/// Per-book living artifact slices and overlays exported in [`AgentStateDump`].
#[derive(Clone, Debug, PartialEq)]
pub struct BookArtifactsDump {
    pub book_root_id: ItemId,
    pub slices: Vec<ArtifactSlice>,
    pub overlays: ArtifactOverlays,
}

/// Resolves every document's `book_root_id` from a pre-order workspace tree (ADR 0014):
/// top-level ancestor folder (`parent_id == None`), or the document's own ID if top-level.
pub fn book_root_map(items: &[WorkspaceItem]) -> BTreeMap<ItemId, ItemId> {
    let parent_by_id: BTreeMap<&ItemId, Option<&ItemId>> = items
        .iter()
        .map(|item| (&item.id, item.parent_id.as_ref()))
        .collect();
    let mut roots = BTreeMap::new();
    for item in items {
        if item.kind != ItemKind::Document {
            continue;
        }
        let mut current = &item.id;
        while let Some(Some(parent)) = parent_by_id.get(current) {
            current = parent;
        }
        roots.insert(item.id.clone(), current.clone());
    }
    roots
}

/// Resolves one document's `book_root_id` from a workspace tree.
pub fn resolve_book_root_id(items: &[WorkspaceItem], document_id: &ItemId) -> Option<ItemId> {
    let parent_by_id: BTreeMap<&ItemId, Option<&ItemId>> = items
        .iter()
        .map(|item| (&item.id, item.parent_id.as_ref()))
        .collect();
    if !items
        .iter()
        .any(|item| item.kind == ItemKind::Document && &item.id == document_id)
    {
        return None;
    }
    let mut current = document_id;
    while let Some(Some(parent)) = parent_by_id.get(current) {
        current = parent;
    }
    Some(current.clone())
}

/// Backend-agnostic export of persisted agent state for copy/migration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentStateDump {
    pub snapshots: Vec<TextSnapshot>,
    pub threads: Vec<ThreadDump>,
    pub findings: Vec<DocumentFindingsDump>,
    pub artifacts: Vec<BookArtifactsDump>,
    pub settings: AgentSettings,
    pub ab_stats: AbStats,
}

/// Pagination parameters for cursor-paginated queries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// Query parameters for listing threads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadListQuery {
    pub document_id: Option<ItemId>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// One page of results with an optional opaque cursor for the next page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// Why a pagination parameter (`cursor` or `limit`) is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorError {
    InvalidLimit,
    InvalidCursor,
}

/// Resolves and validates `limit` into `[1, 100]`, defaulting to `50`.
pub fn resolve_page_limit(limit: Option<u32>) -> Result<usize, CursorError> {
    match limit {
        None => Ok(DEFAULT_PAGE_LIMIT as usize),
        Some(value) if (1..=MAX_PAGE_LIMIT).contains(&value) => Ok(value as usize),
        Some(_) => Err(CursorError::InvalidLimit),
    }
}

/// Keyset cursor for `list_threads`, ordered by `(last_activity_at DESC, id DESC)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadCursor {
    pub document_id: Option<ItemId>,
    pub last_activity_at: String,
    pub thread_id: ThreadId,
}

impl ThreadCursor {
    pub fn encode(&self) -> String {
        let doc = self
            .document_id
            .as_ref()
            .map(ItemId::as_str)
            .unwrap_or_default();
        let raw = format!("t1\0{doc}\0{}\0{}", self.last_activity_at, self.thread_id);
        base64url_encode(raw.as_bytes())
    }

    pub fn decode(
        encoded: &str,
        expected_document_id: Option<&ItemId>,
    ) -> Result<Self, CursorError> {
        let bytes = base64url_decode(encoded).ok_or(CursorError::InvalidCursor)?;
        let text = String::from_utf8(bytes).map_err(|_| CursorError::InvalidCursor)?;
        let parts: Vec<&str> = text.split('\0').collect();
        if parts.len() != 4 || parts[0] != "t1" {
            return Err(CursorError::InvalidCursor);
        }
        let document_id = if parts[1].is_empty() {
            None
        } else {
            Some(ItemId::parse(parts[1]).map_err(|_| CursorError::InvalidCursor)?)
        };
        if document_id.as_ref() != expected_document_id {
            return Err(CursorError::InvalidCursor);
        }
        let last_activity_at = parts[2];
        if last_activity_at.is_empty() {
            return Err(CursorError::InvalidCursor);
        }
        let thread_id = ThreadId::parse(parts[3]).map_err(|_| CursorError::InvalidCursor)?;
        Ok(Self {
            document_id,
            last_activity_at: last_activity_at.to_owned(),
            thread_id,
        })
    }
}

/// Keyset cursor for `list_turns`, ordered by `(sequence ASC)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnCursor {
    pub thread_id: ThreadId,
    pub sequence: u32,
}

impl TurnCursor {
    pub fn encode(&self) -> String {
        let raw = format!("u1\0{}\0{}", self.thread_id, self.sequence);
        base64url_encode(raw.as_bytes())
    }

    pub fn decode(encoded: &str, expected_thread_id: &ThreadId) -> Result<Self, CursorError> {
        let bytes = base64url_decode(encoded).ok_or(CursorError::InvalidCursor)?;
        let text = String::from_utf8(bytes).map_err(|_| CursorError::InvalidCursor)?;
        let parts: Vec<&str> = text.split('\0').collect();
        if parts.len() != 3 || parts[0] != "u1" {
            return Err(CursorError::InvalidCursor);
        }
        let thread_id = ThreadId::parse(parts[1]).map_err(|_| CursorError::InvalidCursor)?;
        if &thread_id != expected_thread_id {
            return Err(CursorError::InvalidCursor);
        }
        let sequence = parts[2]
            .parse::<u32>()
            .map_err(|_| CursorError::InvalidCursor)?;
        Ok(Self {
            thread_id,
            sequence,
        })
    }
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub(crate) fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3f) as usize] as char);
        }
    }
    out
}

fn base64url_val(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub(crate) fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks(4) {
        let v0 = base64url_val(chunk[0])?;
        let v1 = base64url_val(chunk[1])?;
        out.push(((v0 << 2) | (v1 >> 4)) as u8);
        if chunk.len() >= 3 {
            let v2 = base64url_val(chunk[2])?;
            out.push((((v1 & 0x0f) << 4) | (v2 >> 2)) as u8);
            if chunk.len() == 4 {
                let v3 = base64url_val(chunk[3])?;
                out.push((((v2 & 0x03) << 6) | v3) as u8);
            } else if v2 & 0x03 != 0 {
                return None;
            }
        } else if v1 & 0x0f != 0 {
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agent_identifiers_strictly() {
        let uuid = "a1b2c3d4-e5f6-4a7b-8c9d-0123456789ab";
        assert_eq!(ThreadId::parse(uuid).unwrap().as_str(), uuid);
        assert_eq!(TurnId::parse(uuid).unwrap().as_str(), uuid);
        assert_eq!(FindingId::parse(uuid).unwrap().as_str(), uuid);
        assert!(ThreadId::parse("A1B2C3D4-E5F6-4A7B-8C9D-0123456789AB").is_err());
        assert!(TurnId::parse("not-a-uuid").is_err());

        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let snap = SnapshotId::parse(sha).unwrap();
        assert_eq!(snap.as_str(), sha);
        assert_eq!(snap.shard(), "e3");
        assert!(SnapshotId::parse(&sha[..32]).is_err());
        assert!(SnapshotId::parse(&sha.to_uppercase()).is_err());
    }

    #[test]
    fn formats_utc_rfc3339_accurately_and_monotonically() {
        assert_eq!(format_utc_rfc3339(0, 0), "1970-01-01T00:00:00.000000Z");
        // 2000-02-29T12:34:56.789012Z (leap day)
        assert_eq!(
            format_utc_rfc3339(951_827_696, 789_012_345),
            "2000-02-29T12:34:56.789012Z"
        );
        // 2026-12-01T00:00:00Z
        assert_eq!(
            format_utc_rfc3339(1_796_083_200, 5_000),
            "2026-12-01T00:00:00.000005Z"
        );
        let earlier = format_utc_rfc3339(1_796_083_200, 1_000);
        let later = format_utc_rfc3339(1_796_083_200, 2_000);
        assert!(earlier < later);
    }

    #[test]
    fn cursors_round_trip_and_reject_mismatches() {
        let doc_a = ItemId::parse("10000000-0000-4000-8000-000000000001").unwrap();
        let doc_b = ItemId::parse("10000000-0000-4000-8000-000000000002").unwrap();
        let thread_a = ThreadId::parse("20000000-0000-4000-8000-000000000001").unwrap();
        let thread_b = ThreadId::parse("20000000-0000-4000-8000-000000000002").unwrap();

        let tc = ThreadCursor {
            document_id: Some(doc_a.clone()),
            last_activity_at: "2026-12-01T00:00:00.000000Z".to_owned(),
            thread_id: thread_a.clone(),
        };
        let encoded = tc.encode();
        assert!(!encoded.contains('='));
        assert_eq!(ThreadCursor::decode(&encoded, Some(&doc_a)).unwrap(), tc);
        assert_eq!(
            ThreadCursor::decode(&encoded, Some(&doc_b)),
            Err(CursorError::InvalidCursor)
        );
        assert_eq!(
            ThreadCursor::decode(&encoded, None),
            Err(CursorError::InvalidCursor)
        );

        let uc = TurnCursor {
            thread_id: thread_a.clone(),
            sequence: 7,
        };
        let uc_encoded = uc.encode();
        assert_eq!(TurnCursor::decode(&uc_encoded, &thread_a).unwrap(), uc);
        assert_eq!(
            TurnCursor::decode(&uc_encoded, &thread_b),
            Err(CursorError::InvalidCursor)
        );
        // Cross-type cursor rejected
        assert_eq!(
            ThreadCursor::decode(&uc_encoded, None),
            Err(CursorError::InvalidCursor)
        );
        assert_eq!(
            TurnCursor::decode(&encoded, &thread_a),
            Err(CursorError::InvalidCursor)
        );
    }

    #[test]
    fn derives_safe_thread_titles() {
        assert_eq!(
            derive_thread_title("  Line one\nLine two\u{2028}  ").as_str(),
            "Line one Line two"
        );
        assert_eq!(derive_thread_title("   \n\t  ").as_str(), "New chat");
        let long = "a".repeat(250);
        assert_eq!(derive_thread_title(&long).as_str().chars().count(), 200);
    }

    #[test]
    fn validates_page_limits() {
        assert_eq!(resolve_page_limit(None), Ok(50));
        assert_eq!(resolve_page_limit(Some(1)), Ok(1));
        assert_eq!(resolve_page_limit(Some(100)), Ok(100));
        assert_eq!(resolve_page_limit(Some(0)), Err(CursorError::InvalidLimit));
        assert_eq!(
            resolve_page_limit(Some(101)),
            Err(CursorError::InvalidLimit)
        );
    }
}
