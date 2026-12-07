//! Pure history types, filter-bound commit cursors, millisecond RFC 3339
//! timestamps, stripped-Markdown UAX #29 word/character counting, and Myers
//! word-diff computation (ADR 0015).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use similar::{Algorithm, DiffOp, capture_diff_slices};
use unicode_segmentation::UnicodeSegmentation;

use crate::agent::{base64url_decode, base64url_encode};
use crate::{
    CursorError, InvalidId, ItemId, ItemKind, Language, Markdown, Revision, Title, Violation,
};

/// Maximum Unicode scalar values in an explicit commit message (ADR 0015).
pub const MAX_COMMIT_MESSAGE_CHARS: usize = 2_000;

/// Current version of derived per-commit progress statistics (ADR 0015).
pub const STATS_VERSION: u32 = 1;

/// Maximum inclusive local calendar days allowed for `groupBy = day` (ADR 0015).
pub const MAX_PROGRESS_DAYS: u32 = 366;

/// Maximum commits allowed for `groupBy = commit` (ADR 0015).
pub const MAX_PROGRESS_COMMITS: usize = 500;

/// Minimum allowed `tzOffsetMin` (UTC-14:00, ADR 0015).
pub const MIN_TZ_OFFSET_MIN: i32 = -840;

/// Maximum allowed `tzOffsetMin` (UTC+14:00, ADR 0015).
pub const MAX_TZ_OFFSET_MIN: i32 = 840;

/// Default inclusive calendar-day span when `from` or `to` is omitted.
pub const DEFAULT_PROGRESS_DAYS: u32 = 30;

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .as_bytes()
            .iter()
            .all(|&b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

macro_rules! sha256_id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// Accepts exactly 64 lowercase hexadecimal characters.
            pub fn parse(value: &str) -> Result<Self, InvalidId> {
                if is_sha256_hex(value) {
                    Ok(Self(value.to_owned()))
                } else {
                    Err(InvalidId)
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Two-hex fan-out prefix and remaining 62-hex filename suffix.
            pub fn shard(&self) -> (&str, &str) {
                (&self.0[..2], &self.0[2..])
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

sha256_id_type!(
    /// Full 64-character lowercase hexadecimal SHA-256 digest of a document's UTF-8 bytes.
    BlobHash
);

impl BlobHash {
    /// ADR 0006's 128-bit working-state `revision` is the first 32 hex characters.
    pub fn revision(&self) -> Revision {
        Revision::new(&self.0[..32])
    }
}

sha256_id_type!(
    /// Full 64-character lowercase hexadecimal SHA-256 digest of a domain-separated canonical tree.
    TreeHash
);

sha256_id_type!(
    /// Full 64-character lowercase hexadecimal SHA-256 digest of a domain-separated canonical commit.
    CommitId
);

/// Whether a commit was recorded explicitly by the writer or automatically as a snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommitKind {
    Commit,
    Snapshot,
}

impl CommitKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "commit" => Some(Self::Commit),
            "snapshot" => Some(Self::Snapshot),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Snapshot => "snapshot",
        }
    }
}

impl fmt::Display for CommitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated explicit commit message: 1 to 2,000 Unicode scalar values, no U+0000,
/// no control characters other than LF (`\n`), no U+2028/U+2029, and no leading
/// or trailing whitespace (ADR 0015). Never logged or included in error details.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommitMessage(String);

impl CommitMessage {
    pub fn parse(value: impl Into<String>) -> Result<Self, Violation> {
        let value = value.into();
        let count = value.chars().count();
        let surrounded =
            value.starts_with(char::is_whitespace) || value.ends_with(char::is_whitespace);
        let forbidden = value.chars().any(|c| {
            c == '\0' || (c.is_control() && c != '\n') || c == '\u{2028}' || c == '\u{2029}'
        });
        if (1..=MAX_COMMIT_MESSAGE_CHARS).contains(&count) && !surrounded && !forbidden {
            Ok(Self(value))
        } else {
            Err(Violation::CommitMessage)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// Workspace-level word and character delta plus totals for one commit (`Commit.stats`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitDelta {
    pub words_added: u64,
    pub words_removed: u64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub total_words: u64,
    pub total_chars: u64,
}

/// Sparse per-item progress delta and resulting count for one document or folder in a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemCommitStats {
    pub item_id: ItemId,
    pub kind: ItemKind,
    pub words_added: u64,
    pub words_removed: u64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub word_count: u64,
    pub char_count: u64,
}

/// Full versioned derived statistics stored beside a commit (outside the commit hash).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitStats {
    pub stats_version: u32,
    pub delta: CommitDelta,
    pub items: Vec<ItemCommitStats>,
}

/// A recorded commit or automatic snapshot on the linear history chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRecord {
    pub id: CommitId,
    pub parent_id: Option<CommitId>,
    pub tree_hash: TreeHash,
    pub kind: CommitKind,
    pub message: Option<CommitMessage>,
    pub created_at: String,
    pub stats: CommitDelta,
}

/// A document read at a historical commit (never carries a working `revision`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDocument {
    pub id: ItemId,
    pub commit_id: CommitId,
    pub title: Title,
    pub language: Language,
    pub markdown: Markdown,
}

/// Query parameters for `list_commits`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitListQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub kind: Option<CommitKind>,
    pub item_id: Option<ItemId>,
}

/// Filter-bound opaque cursor for `GET /api/v1/commits` (ADR 0015).
///
/// Binds the next `commit_id` to the active `kind` and `item_id` query filters
/// so reusing a cursor with different filters fails with `400 malformedRequest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitCursor {
    pub commit_id: CommitId,
    pub kind: Option<CommitKind>,
    pub item_id: Option<ItemId>,
}

impl CommitCursor {
    pub fn encode(&self) -> String {
        let kind = self.kind.map_or("", CommitKind::as_str);
        let item_id = self.item_id.as_ref().map_or("", ItemId::as_str);
        let raw = format!("v1|{}|{kind}|{item_id}", self.commit_id);
        base64url_encode(raw.as_bytes())
    }

    pub fn decode(
        encoded: &str,
        expected_kind: Option<CommitKind>,
        expected_item_id: Option<&ItemId>,
    ) -> Result<Self, CursorError> {
        let bytes = base64url_decode(encoded).ok_or(CursorError::InvalidCursor)?;
        let raw = String::from_utf8(bytes).map_err(|_| CursorError::InvalidCursor)?;
        let mut parts = raw.split('|');
        let version = parts.next().ok_or(CursorError::InvalidCursor)?;
        let commit_str = parts.next().ok_or(CursorError::InvalidCursor)?;
        let kind_str = parts.next().ok_or(CursorError::InvalidCursor)?;
        let item_str = parts.next().ok_or(CursorError::InvalidCursor)?;
        if version != "v1" || parts.next().is_some() {
            return Err(CursorError::InvalidCursor);
        }
        let commit_id = CommitId::parse(commit_str).map_err(|_| CursorError::InvalidCursor)?;
        let kind = if kind_str.is_empty() {
            None
        } else {
            Some(CommitKind::parse(kind_str).ok_or(CursorError::InvalidCursor)?)
        };
        let item_id = if item_str.is_empty() {
            None
        } else {
            Some(ItemId::parse(item_str).map_err(|_| CursorError::InvalidCursor)?)
        };
        if kind != expected_kind || item_id.as_ref() != expected_item_id {
            return Err(CursorError::InvalidCursor);
        }
        Ok(Self {
            commit_id,
            kind,
            item_id,
        })
    }
}

/// Result of restoring a commit or single item from a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub restored_commit_id: CommitId,
    pub safety_snapshot_id: Option<CommitId>,
    pub restored_item_id: Option<ItemId>,
}

/// History summary fields surfaced on `GET /api/v1/workspace`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceHistoryStatus {
    pub head_commit_id: Option<CommitId>,
    pub latest_manual_commit_id: Option<CommitId>,
    pub has_uncommitted_changes: bool,
}

/// Error code reported in `Workspace.lastSnapshotError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotErrorCode {
    UnreadableContent,
    InternalError,
}

/// Most recent failed background automatic snapshot (cleared on next successful commit/snapshot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotError {
    pub code: SnapshotErrorCode,
    pub at: String,
    pub item_ids: Vec<ItemId>,
}

/// Bulk-exported history blob for backend copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryBlobDump {
    pub hash: BlobHash,
    pub markdown: Markdown,
}

/// Bulk-exported history tree object for backend copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryTreeDump {
    pub hash: TreeHash,
    pub canonical_json: String,
}

/// Bulk-exported commit record and its sparse stats in topological (root-to-HEAD) order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryCommitDump {
    pub id: CommitId,
    pub seq: u64,
    pub tree_hash: TreeHash,
    pub parent_id: Option<CommitId>,
    pub kind: CommitKind,
    pub message: Option<CommitMessage>,
    pub created_at: String,
    pub stats: CommitStats,
}

/// Complete history dump exported from a source backend and imported into an empty destination.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryDump {
    pub head: Option<CommitId>,
    pub blobs: Vec<HistoryBlobDump>,
    pub trees: Vec<HistoryTreeDump>,
    pub commits: Vec<HistoryCommitDump>,
}

// --- Millisecond UTC RFC 3339 timestamps (ADR 0015) ---

/// Formats Unix epoch milliseconds as `YYYY-MM-DDTHH:MM:SS.sssZ`.
pub fn format_utc_rfc3339_millis(epoch_ms: u64) -> String {
    let secs = epoch_ms / 1_000;
    let millis = epoch_ms % 1_000;
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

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

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Parses `YYYY-MM-DDTHH:MM:SS.sssZ` back into Unix epoch milliseconds.
pub fn parse_utc_rfc3339_millis(raw: &str) -> Option<u64> {
    let b = raw.as_bytes();
    if b.len() != 24
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
        || b[23] != b'Z'
    {
        return None;
    }
    let year: i64 = raw[0..4].parse().ok()?;
    let month: u64 = raw[5..7].parse().ok()?;
    let day: u64 = raw[8..10].parse().ok()?;
    let hour: u64 = raw[11..13].parse().ok()?;
    let minute: u64 = raw[14..16].parse().ok()?;
    let second: u64 = raw[17..19].parse().ok()?;
    let millis: u64 = raw[20..23].parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
        || millis > 999
    {
        return None;
    }

    // Howard Hinnant's days-from-civil algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m_shifted = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_shifted + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    let ms = secs.checked_mul(1_000)?.checked_add(millis)?;
    // Verify calendar date round-trips (rejects invalid dates like Feb 30).
    if format_utc_rfc3339_millis(ms) != raw {
        return None;
    }
    Some(ms)
}

/// Returns `max(now_ms, parent_ms + 1)` formatted as `YYYY-MM-DDTHH:MM:SS.sssZ`,
/// guaranteeing strictly increasing timestamps along the commit chain (ADR 0015).
pub fn next_commit_timestamp(parent_created_at: Option<&str>) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    next_commit_timestamp_at(now_ms, parent_created_at)
}

pub(crate) fn next_commit_timestamp_at(now_ms: u64, parent_created_at: Option<&str>) -> String {
    let parent_next = parent_created_at
        .and_then(parse_utc_rfc3339_millis)
        .map_or(0, |ms| ms.saturating_add(1));
    format_utc_rfc3339_millis(now_ms.max(parent_next))
}

// --- Stripped-Markdown prose counting and Myers word diffing (ADR 0015) ---

/// Prose word and character counts for a single document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProseCounts {
    pub words: u64,
    pub chars: u64,
}

/// Word and character diff between two document versions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProseDiff {
    pub words_added: u64,
    pub words_removed: u64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub old_counts: ProseCounts,
    pub new_counts: ProseCounts,
}

/// Strips leading YAML (`---`) or TOML (`+++`) frontmatter matching ADR 0008's
/// `micromark-extension-frontmatter` rules. Returns the input unchanged if no
/// valid closed frontmatter block starts at byte 0.
pub fn strip_frontmatter(markdown: &str) -> &str {
    let bytes = markdown.as_bytes();
    if bytes.len() < 3 {
        return markdown;
    }
    let fence_byte = bytes[0];
    if fence_byte != b'-' && fence_byte != b'+' {
        return markdown;
    }
    let fence_len = bytes.iter().take_while(|&&b| b == fence_byte).count();
    if fence_len < 3 {
        return markdown;
    }
    let mut pos = fence_len;
    while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
        pos += 1;
    }
    // Opening fence must end with a line break.
    pos = match bytes.get(pos) {
        Some(b'\n') => pos + 1,
        Some(b'\r') => {
            if bytes.get(pos + 1) == Some(&b'\n') {
                pos + 2
            } else {
                pos + 1
            }
        }
        _ => return markdown,
    };

    // Scan subsequent lines for a closing fence with the exact same byte and length.
    while pos < bytes.len() {
        let line_start = pos;
        let mut line_end = pos;
        while line_end < bytes.len() && bytes[line_end] != b'\n' && bytes[line_end] != b'\r' {
            line_end += 1;
        }
        let next_pos = if line_end < bytes.len() {
            if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
                line_end + 2
            } else {
                line_end + 1
            }
        } else {
            line_end
        };

        let line = &bytes[line_start..line_end];
        let run = line.iter().take_while(|&&b| b == fence_byte).count();
        if run == fence_len && line[run..].iter().all(|&b| b == b' ' || b == b'\t') {
            return &markdown[next_pos..];
        }
        pos = next_pos;
    }

    // No closing fence found: treat as regular Markdown (e.g. a thematic break).
    markdown
}

/// Extracts visible prose word tokens from Markdown following ADR 0015:
/// 1. Strip leading YAML/TOML frontmatter.
/// 2. Parse CommonMark + GFM tables, strikethrough, footnotes, and task lists.
/// 3. Keep visible text (paragraphs, headings, emphasis/strong, block quotes,
///    list items, table cells, link labels, image alt text, inline code, code blocks)
///    and exclude delimiters, URLs/titles, HTML, footnote markers, task markers,
///    and thematic breaks.
/// 4. Segment by Unicode UAX #29 word boundaries, keeping segments with at least
///    one Unicode alphanumeric character.
pub fn extract_markdown_prose_tokens(markdown: &str) -> Vec<String> {
    let body = strip_frontmatter(markdown);
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(body, options);

    let mut prose = String::with_capacity(body.len());
    let push_sep = |buf: &mut String| {
        if !buf.is_empty() && !buf.ends_with(char::is_whitespace) {
            buf.push('\n');
        }
    };

    for event in parser {
        match event {
            Event::Text(text) | Event::Code(text) => {
                prose.push_str(&text);
            }
            Event::SoftBreak | Event::HardBreak => {
                push_sep(&mut prose);
            }
            Event::Start(Tag::Image { .. }) => {
                push_sep(&mut prose);
            }
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::BlockQuote(_)
                | TagEnd::CodeBlock
                | TagEnd::Item
                | TagEnd::TableCell
                | TagEnd::TableRow
                | TagEnd::TableHead
                | TagEnd::Table
                | TagEnd::FootnoteDefinition
                | TagEnd::Image,
            ) => {
                push_sep(&mut prose);
            }
            Event::Html(_)
            | Event::InlineHtml(_)
            | Event::FootnoteReference(_)
            | Event::Rule
            | Event::TaskListMarker(_)
            | Event::Start(_)
            | Event::End(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_) => {}
        }
    }

    prose
        .split_word_bounds()
        .filter(|segment| segment.chars().any(char::is_alphanumeric))
        .map(str::to_owned)
        .collect()
}

/// Counts prose words and non-whitespace prose characters (Unicode scalar values
/// across kept word tokens) for a Markdown document.
pub fn count_markdown_prose(markdown: &str) -> ProseCounts {
    let tokens = extract_markdown_prose_tokens(markdown);
    count_tokens(&tokens)
}

fn count_tokens(tokens: &[String]) -> ProseCounts {
    let words = tokens.len() as u64;
    let chars = tokens.iter().map(|t| t.chars().count() as u64).sum();
    ProseCounts { words, chars }
}

/// Computes a deterministic Myers word-level diff over two already-tokenized
/// prose sequences.
pub fn diff_prose_tokens(old_tokens: &[String], new_tokens: &[String]) -> ProseDiff {
    let old_counts = count_tokens(old_tokens);
    let new_counts = count_tokens(new_tokens);
    let ops = capture_diff_slices(Algorithm::Myers, old_tokens, new_tokens);

    let mut words_added = 0u64;
    let mut words_removed = 0u64;
    let mut chars_added = 0u64;
    let mut chars_removed = 0u64;

    for op in ops {
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                words_removed += old_len as u64;
                chars_removed += old_tokens[old_index..old_index + old_len]
                    .iter()
                    .map(|t| t.chars().count() as u64)
                    .sum::<u64>();
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                words_added += new_len as u64;
                chars_added += new_tokens[new_index..new_index + new_len]
                    .iter()
                    .map(|t| t.chars().count() as u64)
                    .sum::<u64>();
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                words_removed += old_len as u64;
                chars_removed += old_tokens[old_index..old_index + old_len]
                    .iter()
                    .map(|t| t.chars().count() as u64)
                    .sum::<u64>();
                words_added += new_len as u64;
                chars_added += new_tokens[new_index..new_index + new_len]
                    .iter()
                    .map(|t| t.chars().count() as u64)
                    .sum::<u64>();
            }
        }
    }

    ProseDiff {
        words_added,
        words_removed,
        chars_added,
        chars_removed,
        old_counts,
        new_counts,
    }
}

/// Computes the ADR 0015 word/character diff between two Markdown versions of a document.
pub fn diff_markdown_prose(old_markdown: &str, new_markdown: &str) -> ProseDiff {
    let old_tokens = extract_markdown_prose_tokens(old_markdown);
    let new_tokens = extract_markdown_prose_tokens(new_markdown);
    diff_prose_tokens(&old_tokens, &new_tokens)
}

// --- Pure sparse per-commit stats computation (ADR 0015) ---

/// One child entry inside a canonical history tree object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryTreeEntry {
    Folder {
        id: ItemId,
        title: Title,
        tree: TreeHash,
    },
    Document {
        id: ItemId,
        title: Title,
        language: Language,
        blob: BlobHash,
    },
}

impl HistoryTreeEntry {
    pub fn id(&self) -> &ItemId {
        match self {
            Self::Folder { id, .. } | Self::Document { id, .. } => id,
        }
    }
}

/// Ordered children of the workspace root or one folder in a commit tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryTree {
    pub entries: Vec<HistoryTreeEntry>,
}

struct FolderMeta {
    tree_hash: TreeHash,
    parent: Option<ItemId>,
    title: Title,
    depth: usize,
    children: Vec<ItemId>,
}

struct DocMeta {
    blob: BlobHash,
    parent: Option<ItemId>,
    title: Title,
    language: Language,
}

fn collect_ancestors(
    parent: &Option<ItemId>,
    folders: &BTreeMap<ItemId, FolderMeta>,
) -> Vec<ItemId> {
    let mut out = Vec::new();
    let mut cur = parent.as_ref();
    while let Some(id) = cur {
        out.push(id.clone());
        cur = folders.get(id).and_then(|f| f.parent.as_ref());
    }
    out
}

fn count_tree_recursive<E, FT, FB>(
    tree_hash: &TreeHash,
    load_tree: &mut FT,
    load_blob: &mut FB,
) -> Result<ProseCounts, E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
    FB: FnMut(&BlobHash) -> Result<String, E>,
{
    let tree = load_tree(tree_hash)?;
    let mut total = ProseCounts::default();
    for entry in &tree.entries {
        let child = match entry {
            HistoryTreeEntry::Folder { tree, .. } => {
                count_tree_recursive(tree, load_tree, load_blob)?
            }
            HistoryTreeEntry::Document { blob, .. } => {
                let text = load_blob(blob)?;
                count_markdown_prose(&text)
            }
        };
        total.words += child.words;
        total.chars += child.chars;
    }
    Ok(total)
}

/// Computes sparse per-commit stats comparing `old_root` (parent commit's tree,
/// or `None` for the initial commit) against `new_root` (ADR 0015).
///
/// Unchanged subtrees (same folder `ItemId` and `TreeHash` on both sides) are
/// skipped without reading blobs. Prior counts for unchanged/deleted items and
/// folders are fetched through `load_prior_item_counts`, falling back to
/// deterministic counting from immutable blobs/trees when missing.
pub fn compute_commit_stats<E, FT, FB, FP>(
    old_root: Option<&TreeHash>,
    new_root: &TreeHash,
    prior_total: ProseCounts,
    mut load_tree: FT,
    mut load_blob: FB,
    mut load_prior_item_counts: FP,
) -> Result<CommitStats, E>
where
    FT: FnMut(&TreeHash) -> Result<HistoryTree, E>,
    FB: FnMut(&BlobHash) -> Result<String, E>,
    FP: FnMut(&ItemId) -> Result<Option<ProseCounts>, E>,
{
    if old_root == Some(new_root) {
        return Ok(CommitStats {
            stats_version: STATS_VERSION,
            delta: CommitDelta {
                words_added: 0,
                words_removed: 0,
                chars_added: 0,
                chars_removed: 0,
                total_words: prior_total.words,
                total_chars: prior_total.chars,
            },
            items: Vec::new(),
        });
    }

    let mut old_folders: BTreeMap<ItemId, FolderMeta> = BTreeMap::new();
    let mut new_folders: BTreeMap<ItemId, FolderMeta> = BTreeMap::new();
    let mut old_docs: BTreeMap<ItemId, DocMeta> = BTreeMap::new();
    let mut new_docs: BTreeMap<ItemId, DocMeta> = BTreeMap::new();
    let mut old_unexpanded: BTreeSet<ItemId> = BTreeSet::new();
    let mut new_unexpanded: BTreeSet<ItemId> = BTreeSet::new();
    let mut unchanged_subtrees: BTreeSet<ItemId> = BTreeSet::new();

    let mut expand_side = |tree_hash: &TreeHash,
                           parent: Option<ItemId>,
                           depth: usize,
                           folders: &mut BTreeMap<ItemId, FolderMeta>,
                           docs: &mut BTreeMap<ItemId, DocMeta>,
                           unexpanded: &mut BTreeSet<ItemId>|
     -> Result<Vec<ItemId>, E> {
        let tree = load_tree(tree_hash)?;
        let mut child_ids = Vec::with_capacity(tree.entries.len());
        for entry in tree.entries {
            match entry {
                HistoryTreeEntry::Folder { id, title, tree } => {
                    child_ids.push(id.clone());
                    folders.insert(
                        id.clone(),
                        FolderMeta {
                            tree_hash: tree,
                            parent: parent.clone(),
                            title,
                            depth,
                            children: Vec::new(),
                        },
                    );
                    unexpanded.insert(id);
                }
                HistoryTreeEntry::Document {
                    id,
                    title,
                    language,
                    blob,
                } => {
                    child_ids.push(id.clone());
                    docs.insert(
                        id,
                        DocMeta {
                            blob,
                            parent: parent.clone(),
                            title,
                            language,
                        },
                    );
                }
            }
        }
        Ok(child_ids)
    };

    let old_root_children = if let Some(hash) = old_root {
        expand_side(
            hash,
            None,
            1,
            &mut old_folders,
            &mut old_docs,
            &mut old_unexpanded,
        )?
    } else {
        Vec::new()
    };
    let new_root_children = expand_side(
        new_root,
        None,
        1,
        &mut new_folders,
        &mut new_docs,
        &mut new_unexpanded,
    )?;

    // Expand changed folders only; match folders with identical (id, tree_hash) without expanding.
    while !old_unexpanded.is_empty() || !new_unexpanded.is_empty() {
        let common: Option<ItemId> = old_unexpanded
            .iter()
            .find(|id| new_unexpanded.contains(*id))
            .cloned();
        if let Some(id) = common {
            old_unexpanded.remove(&id);
            new_unexpanded.remove(&id);
            let old_hash = old_folders[&id].tree_hash.clone();
            let new_hash = new_folders[&id].tree_hash.clone();
            if old_hash == new_hash {
                unchanged_subtrees.insert(id);
                continue;
            }
            let old_depth = old_folders[&id].depth + 1;
            let old_kids = expand_side(
                &old_hash,
                Some(id.clone()),
                old_depth,
                &mut old_folders,
                &mut old_docs,
                &mut old_unexpanded,
            )?;
            old_folders.get_mut(&id).unwrap().children = old_kids;

            let new_depth = new_folders[&id].depth + 1;
            let new_kids = expand_side(
                &new_hash,
                Some(id.clone()),
                new_depth,
                &mut new_folders,
                &mut new_docs,
                &mut new_unexpanded,
            )?;
            new_folders.get_mut(&id).unwrap().children = new_kids;
            continue;
        }

        // Otherwise expand the shallowest one-sided folder (preferring `new` on ties).
        let next_new = new_unexpanded
            .iter()
            .min_by_key(|id| (new_folders[*id].depth, (*id).clone()))
            .cloned();
        let next_old = old_unexpanded
            .iter()
            .min_by_key(|id| (old_folders[*id].depth, (*id).clone()))
            .cloned();

        let expand_new = match (&next_new, &next_old) {
            (Some(n), Some(o)) => new_folders[n].depth <= old_folders[o].depth,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if expand_new {
            let id = next_new.unwrap();
            new_unexpanded.remove(&id);
            let hash = new_folders[&id].tree_hash.clone();
            let depth = new_folders[&id].depth + 1;
            let kids = expand_side(
                &hash,
                Some(id.clone()),
                depth,
                &mut new_folders,
                &mut new_docs,
                &mut new_unexpanded,
            )?;
            new_folders.get_mut(&id).unwrap().children = kids;
        } else {
            let id = next_old.unwrap();
            old_unexpanded.remove(&id);
            let hash = old_folders[&id].tree_hash.clone();
            let depth = old_folders[&id].depth + 1;
            let kids = expand_side(
                &hash,
                Some(id.clone()),
                depth,
                &mut old_folders,
                &mut old_docs,
                &mut old_unexpanded,
            )?;
            old_folders.get_mut(&id).unwrap().children = kids;
        }
    }

    // Identify siblings whose relative order among surviving children of the same parent changed.
    let mut reordered: BTreeSet<ItemId> = BTreeSet::new();
    let mut mark_reordered = |old_kids: &[ItemId], new_kids: &[ItemId]| {
        let new_set: BTreeSet<&ItemId> = new_kids.iter().collect();
        let old_set: BTreeSet<&ItemId> = old_kids.iter().collect();
        let old_common: Vec<&ItemId> = old_kids.iter().filter(|id| new_set.contains(id)).collect();
        let new_common: Vec<&ItemId> = new_kids.iter().filter(|id| old_set.contains(id)).collect();
        if old_common != new_common {
            for (o, n) in old_common.iter().zip(new_common.iter()) {
                if o != n {
                    reordered.insert((*o).clone());
                    reordered.insert((*n).clone());
                }
            }
        }
    };
    mark_reordered(&old_root_children, &new_root_children);
    for (fid, old_meta) in &old_folders {
        if unchanged_subtrees.contains(fid) {
            continue;
        }
        if let Some(new_meta) = new_folders.get(fid)
            && old_meta.tree_hash != new_meta.tree_hash
        {
            mark_reordered(&old_meta.children, &new_meta.children);
        }
    }

    // Helper: check if an expanded item sits inside a folder that existed on both
    // sides with an identical `tree_hash` (possible only if one side expanded before
    // the other discovered the folder).
    let is_inside_identical_folder =
        |parent: &Option<ItemId>, folders: &BTreeMap<ItemId, FolderMeta>| -> bool {
            let mut cur = parent.as_ref();
            while let Some(fid) = cur {
                if let (Some(o), Some(n)) = (old_folders.get(fid), new_folders.get(fid))
                    && o.tree_hash == n.tree_hash
                {
                    return true;
                }
                cur = folders.get(fid).and_then(|f| f.parent.as_ref());
            }
            false
        };

    let mut affected_folders: BTreeSet<ItemId> = BTreeSet::new();
    let mut doc_entries: BTreeMap<ItemId, ItemCommitStats> = BTreeMap::new();
    let mut folder_deltas: BTreeMap<ItemId, (u64, u64, u64, u64)> = BTreeMap::new();
    let mut folder_word_change: BTreeMap<ItemId, i64> = BTreeMap::new();
    let mut folder_char_change: BTreeMap<ItemId, i64> = BTreeMap::new();
    let mut root_words_added = 0u64;
    let mut root_words_removed = 0u64;
    let mut root_chars_added = 0u64;
    let mut root_chars_removed = 0u64;
    let mut root_word_change = 0i64;
    let mut root_char_change = 0i64;

    let mut prior_cache: BTreeMap<ItemId, ProseCounts> = BTreeMap::new();

    let all_doc_ids: BTreeSet<ItemId> = old_docs.keys().chain(new_docs.keys()).cloned().collect();

    for doc_id in all_doc_ids {
        match (old_docs.get(&doc_id), new_docs.get(&doc_id)) {
            (None, Some(new_doc)) => {
                if is_inside_identical_folder(&new_doc.parent, &new_folders) {
                    continue;
                }
                let text = load_blob(&new_doc.blob)?;
                let counts = count_markdown_prose(&text);
                root_words_added += counts.words;
                root_chars_added += counts.chars;
                root_word_change += counts.words as i64;
                root_char_change += counts.chars as i64;

                let anc_new = collect_ancestors(&new_doc.parent, &new_folders);
                for f in &anc_new {
                    let entry = folder_deltas.entry(f.clone()).or_default();
                    entry.0 += counts.words;
                    entry.2 += counts.chars;
                    *folder_word_change.entry(f.clone()).or_default() += counts.words as i64;
                    *folder_char_change.entry(f.clone()).or_default() += counts.chars as i64;
                    affected_folders.insert(f.clone());
                }

                doc_entries.insert(
                    doc_id.clone(),
                    ItemCommitStats {
                        item_id: doc_id,
                        kind: ItemKind::Document,
                        words_added: counts.words,
                        words_removed: 0,
                        chars_added: counts.chars,
                        chars_removed: 0,
                        word_count: counts.words,
                        char_count: counts.chars,
                    },
                );
            }
            (Some(old_doc), None) => {
                if is_inside_identical_folder(&old_doc.parent, &old_folders) {
                    continue;
                }
                let counts = if let Some(&cached) = prior_cache.get(&doc_id) {
                    cached
                } else if let Some(prior) = load_prior_item_counts(&doc_id)? {
                    prior_cache.insert(doc_id.clone(), prior);
                    prior
                } else {
                    let text = load_blob(&old_doc.blob)?;
                    let c = count_markdown_prose(&text);
                    prior_cache.insert(doc_id.clone(), c);
                    c
                };
                root_words_removed += counts.words;
                root_chars_removed += counts.chars;
                root_word_change -= counts.words as i64;
                root_char_change -= counts.chars as i64;

                let anc_old = collect_ancestors(&old_doc.parent, &old_folders);
                for f in &anc_old {
                    let entry = folder_deltas.entry(f.clone()).or_default();
                    entry.1 += counts.words;
                    entry.3 += counts.chars;
                    *folder_word_change.entry(f.clone()).or_default() -= counts.words as i64;
                    *folder_char_change.entry(f.clone()).or_default() -= counts.chars as i64;
                    affected_folders.insert(f.clone());
                }

                doc_entries.insert(
                    doc_id.clone(),
                    ItemCommitStats {
                        item_id: doc_id,
                        kind: ItemKind::Document,
                        words_added: 0,
                        words_removed: counts.words,
                        chars_added: 0,
                        chars_removed: counts.chars,
                        word_count: 0,
                        char_count: 0,
                    },
                );
            }
            (Some(old_doc), Some(new_doc)) => {
                if is_inside_identical_folder(&old_doc.parent, &old_folders)
                    && is_inside_identical_folder(&new_doc.parent, &new_folders)
                {
                    continue;
                }
                let anc_old = collect_ancestors(&old_doc.parent, &old_folders);
                let anc_new = collect_ancestors(&new_doc.parent, &new_folders);
                let changed_meta = old_doc.title != new_doc.title
                    || old_doc.language != new_doc.language
                    || old_doc.parent != new_doc.parent
                    || reordered.contains(&doc_id);

                if old_doc.blob != new_doc.blob {
                    let old_text = load_blob(&old_doc.blob)?;
                    let new_text = load_blob(&new_doc.blob)?;
                    let diff = diff_markdown_prose(&old_text, &new_text);

                    root_words_added += diff.words_added;
                    root_words_removed += diff.words_removed;
                    root_chars_added += diff.chars_added;
                    root_chars_removed += diff.chars_removed;
                    root_word_change += diff.new_counts.words as i64 - diff.old_counts.words as i64;
                    root_char_change += diff.new_counts.chars as i64 - diff.old_counts.chars as i64;

                    for f in &anc_old {
                        *folder_word_change.entry(f.clone()).or_default() -=
                            diff.old_counts.words as i64;
                        *folder_char_change.entry(f.clone()).or_default() -=
                            diff.old_counts.chars as i64;
                        affected_folders.insert(f.clone());
                    }
                    for f in &anc_new {
                        let entry = folder_deltas.entry(f.clone()).or_default();
                        entry.0 += diff.words_added;
                        entry.1 += diff.words_removed;
                        entry.2 += diff.chars_added;
                        entry.3 += diff.chars_removed;
                        *folder_word_change.entry(f.clone()).or_default() +=
                            diff.new_counts.words as i64;
                        *folder_char_change.entry(f.clone()).or_default() +=
                            diff.new_counts.chars as i64;
                        affected_folders.insert(f.clone());
                    }

                    doc_entries.insert(
                        doc_id.clone(),
                        ItemCommitStats {
                            item_id: doc_id,
                            kind: ItemKind::Document,
                            words_added: diff.words_added,
                            words_removed: diff.words_removed,
                            chars_added: diff.chars_added,
                            chars_removed: diff.chars_removed,
                            word_count: diff.new_counts.words,
                            char_count: diff.new_counts.chars,
                        },
                    );
                } else if changed_meta || anc_old != anc_new {
                    let counts = if let Some(&cached) = prior_cache.get(&doc_id) {
                        cached
                    } else if let Some(prior) = load_prior_item_counts(&doc_id)? {
                        prior_cache.insert(doc_id.clone(), prior);
                        prior
                    } else {
                        let text = load_blob(&new_doc.blob)?;
                        let c = count_markdown_prose(&text);
                        prior_cache.insert(doc_id.clone(), c);
                        c
                    };

                    if anc_old != anc_new {
                        let old_set: BTreeSet<&ItemId> = anc_old.iter().collect();
                        let new_set: BTreeSet<&ItemId> = anc_new.iter().collect();
                        for f in &anc_old {
                            if !new_set.contains(f) {
                                *folder_word_change.entry(f.clone()).or_default() -=
                                    counts.words as i64;
                                *folder_char_change.entry(f.clone()).or_default() -=
                                    counts.chars as i64;
                                affected_folders.insert(f.clone());
                            }
                        }
                        for f in &anc_new {
                            if !old_set.contains(f) {
                                *folder_word_change.entry(f.clone()).or_default() +=
                                    counts.words as i64;
                                *folder_char_change.entry(f.clone()).or_default() +=
                                    counts.chars as i64;
                                affected_folders.insert(f.clone());
                            }
                        }
                    }

                    if changed_meta {
                        for f in anc_old.iter().chain(anc_new.iter()) {
                            affected_folders.insert(f.clone());
                        }
                        doc_entries.insert(
                            doc_id.clone(),
                            ItemCommitStats {
                                item_id: doc_id,
                                kind: ItemKind::Document,
                                words_added: 0,
                                words_removed: 0,
                                chars_added: 0,
                                chars_removed: 0,
                                word_count: counts.words,
                                char_count: counts.chars,
                            },
                        );
                    }
                }
            }
            (None, None) => {}
        }
    }

    // Account for unexpanded unchanged subtrees whose ancestors changed or whose own metadata changed.
    for fid in &unchanged_subtrees {
        let old_f = &old_folders[fid];
        let new_f = &new_folders[fid];
        if is_inside_identical_folder(&old_f.parent, &old_folders)
            && is_inside_identical_folder(&new_f.parent, &new_folders)
        {
            continue;
        }
        let anc_old = collect_ancestors(&old_f.parent, &old_folders);
        let anc_new = collect_ancestors(&new_f.parent, &new_folders);
        let changed_meta =
            old_f.title != new_f.title || old_f.parent != new_f.parent || reordered.contains(fid);

        if anc_old != anc_new {
            let counts = if let Some(&cached) = prior_cache.get(fid) {
                cached
            } else if let Some(prior) = load_prior_item_counts(fid)? {
                prior_cache.insert(fid.clone(), prior);
                prior
            } else {
                let c = count_tree_recursive(&new_f.tree_hash, &mut load_tree, &mut load_blob)?;
                prior_cache.insert(fid.clone(), c);
                c
            };
            let old_set: BTreeSet<&ItemId> = anc_old.iter().collect();
            let new_set: BTreeSet<&ItemId> = anc_new.iter().collect();
            for f in &anc_old {
                if !new_set.contains(f) {
                    *folder_word_change.entry(f.clone()).or_default() -= counts.words as i64;
                    *folder_char_change.entry(f.clone()).or_default() -= counts.chars as i64;
                    affected_folders.insert(f.clone());
                }
            }
            for f in &anc_new {
                if !old_set.contains(f) {
                    *folder_word_change.entry(f.clone()).or_default() += counts.words as i64;
                    *folder_char_change.entry(f.clone()).or_default() += counts.chars as i64;
                    affected_folders.insert(f.clone());
                }
            }
        }
        if changed_meta {
            affected_folders.insert(fid.clone());
            for f in anc_old.iter().chain(anc_new.iter()) {
                affected_folders.insert(f.clone());
            }
        }
    }

    // Mark created, deleted, renamed, moved, reordered, or tree-changed folders as affected.
    let all_folder_ids: BTreeSet<ItemId> = old_folders
        .keys()
        .chain(new_folders.keys())
        .cloned()
        .collect();
    for fid in all_folder_ids {
        if unchanged_subtrees.contains(&fid) {
            continue;
        }
        match (old_folders.get(&fid), new_folders.get(&fid)) {
            (None, Some(new_f)) => {
                if is_inside_identical_folder(&new_f.parent, &new_folders) {
                    continue;
                }
                affected_folders.insert(fid.clone());
                for f in collect_ancestors(&new_f.parent, &new_folders) {
                    affected_folders.insert(f);
                }
            }
            (Some(old_f), None) => {
                if is_inside_identical_folder(&old_f.parent, &old_folders) {
                    continue;
                }
                affected_folders.insert(fid.clone());
                for f in collect_ancestors(&old_f.parent, &old_folders) {
                    affected_folders.insert(f);
                }
            }
            (Some(old_f), Some(new_f)) => {
                if is_inside_identical_folder(&old_f.parent, &old_folders)
                    && is_inside_identical_folder(&new_f.parent, &new_folders)
                {
                    continue;
                }
                if old_f.tree_hash != new_f.tree_hash
                    || old_f.title != new_f.title
                    || old_f.parent != new_f.parent
                    || reordered.contains(&fid)
                {
                    affected_folders.insert(fid.clone());
                    for f in collect_ancestors(&old_f.parent, &old_folders)
                        .into_iter()
                        .chain(collect_ancestors(&new_f.parent, &new_folders))
                    {
                        affected_folders.insert(f);
                    }
                }
            }
            (None, None) => {}
        }
    }

    // Materialize sparse item entries (documents + folders) in deterministic `ItemId` order.
    let mut items_map: BTreeMap<ItemId, ItemCommitStats> = doc_entries;
    for fid in affected_folders {
        let (wa, wr, ca, cr) = folder_deltas.get(&fid).copied().unwrap_or_default();
        let (word_count, char_count) = match (old_folders.get(&fid), new_folders.get(&fid)) {
            (_, None) => (0, 0),
            (None, Some(_)) => {
                let wc = folder_word_change.get(&fid).copied().unwrap_or(0).max(0) as u64;
                let cc = folder_char_change.get(&fid).copied().unwrap_or(0).max(0) as u64;
                (wc, cc)
            }
            (Some(old_f), Some(_)) => {
                let prior = if let Some(&cached) = prior_cache.get(&fid) {
                    cached
                } else if let Some(prior) = load_prior_item_counts(&fid)? {
                    prior_cache.insert(fid.clone(), prior);
                    prior
                } else {
                    let c = count_tree_recursive(&old_f.tree_hash, &mut load_tree, &mut load_blob)?;
                    prior_cache.insert(fid.clone(), c);
                    c
                };
                let wc = (prior.words as i64 + folder_word_change.get(&fid).copied().unwrap_or(0))
                    .max(0) as u64;
                let cc = (prior.chars as i64 + folder_char_change.get(&fid).copied().unwrap_or(0))
                    .max(0) as u64;
                (wc, cc)
            }
        };
        items_map.insert(
            fid.clone(),
            ItemCommitStats {
                item_id: fid,
                kind: ItemKind::Folder,
                words_added: wa,
                words_removed: wr,
                chars_added: ca,
                chars_removed: cr,
                word_count,
                char_count,
            },
        );
    }

    let total_words = (prior_total.words as i64 + root_word_change).max(0) as u64;
    let total_chars = (prior_total.chars as i64 + root_char_change).max(0) as u64;

    Ok(CommitStats {
        stats_version: STATS_VERSION,
        delta: CommitDelta {
            words_added: root_words_added,
            words_removed: root_words_removed,
            chars_added: root_chars_added,
            chars_removed: root_chars_removed,
            total_words,
            total_chars,
        },
        items: items_map.into_values().collect(),
    })
}

// --- Writing progress queries and aggregation (ADR 0015) ---

/// Grouping granularity for `GET /api/v1/progress` (ADR 0015).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProgressGroupBy {
    #[default]
    Day,
    Commit,
}

impl ProgressGroupBy {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "day" => Some(Self::Day),
            "commit" => Some(Self::Commit),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Commit => "commit",
        }
    }
}

impl fmt::Display for ProgressGroupBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validation failure for `GET /api/v1/progress` query parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressQueryError {
    InvalidFrom,
    InvalidTo,
    InvalidRange,
    RangeTooLarge,
    InvalidTzOffset,
}

impl fmt::Display for ProgressQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidFrom => "invalid from date or timestamp",
            Self::InvalidTo => "invalid to date or timestamp",
            Self::InvalidRange => "from must not be after to",
            Self::RangeTooLarge => "requested progress range exceeds maximum limit",
            Self::InvalidTzOffset => "tzOffsetMin must be between -840 and 840",
        })
    }
}

/// Resolved query parameters for `WorkspaceStore::progress` (ADR 0015).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressQuery {
    pub from_ms: u64,
    pub to_ms: u64,
    pub start_local_day: i64,
    pub end_local_day: i64,
    pub item_id: Option<ItemId>,
    pub group_by: ProgressGroupBy,
    pub tz_offset_min: i32,
}

/// Aggregate progress totals over the queried scope and range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProgressTotals {
    pub words_added: u64,
    pub words_removed: u64,
    pub net_words: i64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub net_chars: i64,
    pub commit_count: u64,
    pub total_words: u64,
    pub total_chars: u64,
}

/// One time bucket (local calendar day or single commit) in a progress report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressBucket {
    pub key: String,
    pub date: String,
    pub commit_id: Option<CommitId>,
    pub commit_kind: Option<CommitKind>,
    pub commit_message: Option<CommitMessage>,
    pub created_at: Option<String>,
    pub commit_count: u64,
    pub words_added: u64,
    pub words_removed: u64,
    pub net_words: i64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub net_chars: i64,
    pub total_words: u64,
    pub total_chars: u64,
}

/// Per-document or per-folder aggregated stats over the queried range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemProgressStats {
    pub item_id: ItemId,
    pub kind: ItemKind,
    pub title: Title,
    pub parent_id: Option<ItemId>,
    pub deleted: bool,
    pub words_added: u64,
    pub words_removed: u64,
    pub net_words: i64,
    pub chars_added: u64,
    pub chars_removed: u64,
    pub net_chars: i64,
    pub word_count: u64,
    pub char_count: u64,
    pub commit_count: u64,
}

/// Complete response model for `GET /api/v1/progress` (ADR 0015).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressReport {
    pub from: String,
    pub to: String,
    pub group_by: ProgressGroupBy,
    pub totals: ProgressTotals,
    pub buckets: Vec<ProgressBucket>,
    pub by_item: Vec<ItemProgressStats>,
}

/// One chronologically ordered commit within the progress range, supplied by a backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressCommitInput {
    pub commit_id: CommitId,
    pub kind: CommitKind,
    pub message: Option<CommitMessage>,
    pub created_at: String,
    pub created_at_ms: u64,
    pub delta: CommitDelta,
    pub scoped_items: Vec<ItemCommitStats>,
}

/// Display metadata resolved for an item appearing in `ProgressReport.by_item`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressItemMeta {
    pub title: Title,
    pub parent_id: Option<ItemId>,
    pub deleted: bool,
}

/// Formats days since Unix epoch (`1970-01-01` = 0) as `YYYY-MM-DD`.
pub fn format_calendar_date(days: i64) -> String {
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
    format!("{year:04}-{m:02}-{d:02}")
}

/// Parses a bare Gregorian calendar date `YYYY-MM-DD` into days since `1970-01-01`.
pub fn parse_calendar_date(raw: &str) -> Option<i64> {
    let b = raw.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    if !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i64 = raw[0..4].parse().ok()?;
    let month: u64 = raw[5..7].parse().ok()?;
    let day: u64 = raw[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m_shifted = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_shifted + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 || format_calendar_date(days) != raw {
        return None;
    }
    Some(days)
}

/// Parses a UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ` or with fractional
/// seconds `YYYY-MM-DDTHH:MM:SS.<digits>Z`) into Unix epoch milliseconds.
pub fn parse_utc_rfc3339_timestamp(raw: &str) -> Option<u64> {
    let body = raw.strip_suffix('Z')?;
    let (datetime, millis) = match body.split_once('.') {
        Some((dt, frac)) => {
            if frac.is_empty() || frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let padded = format!("{frac:0<3}");
            let ms: u64 = padded[..3].parse().ok()?;
            (dt, ms)
        }
        None => (body, 0),
    };
    let b = datetime.as_bytes();
    if b.len() != 19 || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let days = parse_calendar_date(&datetime[0..10])?;
    if !b[11..13].iter().all(u8::is_ascii_digit)
        || !b[14..16].iter().all(u8::is_ascii_digit)
        || !b[17..19].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let hour: u64 = datetime[11..13].parse().ok()?;
    let minute: u64 = datetime[14..16].parse().ok()?;
    let second: u64 = datetime[17..19].parse().ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    secs.checked_mul(1_000)?.checked_add(millis)
}

/// Maps a UTC epoch millisecond timestamp to its local calendar day at `tz_offset_min`.
pub fn local_day_from_utc_ms(utc_ms: u64, tz_offset_min: i32) -> i64 {
    let shifted = i128::from(utc_ms) + i128::from(tz_offset_min) * 60_000;
    shifted.div_euclid(86_400_000) as i64
}

/// Start (`00:00:00.000`) of `local_day` at `tz_offset_min` expressed in UTC epoch ms.
pub fn local_day_start_utc_ms(local_day: i64, tz_offset_min: i32) -> Option<u64> {
    let utc_ms = i128::from(local_day) * 86_400_000 - i128::from(tz_offset_min) * 60_000;
    u64::try_from(utc_ms).ok()
}

/// End (`23:59:59.999`) of `local_day` at `tz_offset_min` expressed in UTC epoch ms.
pub fn local_day_end_utc_ms(local_day: i64, tz_offset_min: i32) -> Option<u64> {
    let utc_ms =
        i128::from(local_day) * 86_400_000 + 86_399_999 - i128::from(tz_offset_min) * 60_000;
    u64::try_from(utc_ms).ok()
}

/// Current UTC Unix epoch milliseconds.
pub fn utc_now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Parses and validates `GET /api/v1/progress` bounds against ADR 0015 rules.
pub fn resolve_progress_query(
    from: Option<&str>,
    to: Option<&str>,
    item_id: Option<ItemId>,
    group_by: ProgressGroupBy,
    tz_offset_min: i32,
    now_ms: u64,
) -> Result<ProgressQuery, ProgressQueryError> {
    if !(MIN_TZ_OFFSET_MIN..=MAX_TZ_OFFSET_MIN).contains(&tz_offset_min) {
        return Err(ProgressQueryError::InvalidTzOffset);
    }

    let parse_start = |raw: &str| -> Result<u64, ProgressQueryError> {
        if let Some(day) = parse_calendar_date(raw) {
            local_day_start_utc_ms(day, tz_offset_min).ok_or(ProgressQueryError::InvalidFrom)
        } else {
            parse_utc_rfc3339_timestamp(raw).ok_or(ProgressQueryError::InvalidFrom)
        }
    };
    let parse_end = |raw: &str| -> Result<u64, ProgressQueryError> {
        if let Some(day) = parse_calendar_date(raw) {
            local_day_end_utc_ms(day, tz_offset_min).ok_or(ProgressQueryError::InvalidTo)
        } else {
            parse_utc_rfc3339_timestamp(raw).ok_or(ProgressQueryError::InvalidTo)
        }
    };

    let today_local = local_day_from_utc_ms(now_ms, tz_offset_min);
    let default_span = i64::from(DEFAULT_PROGRESS_DAYS - 1);

    let (from_ms, to_ms) = match (from, to) {
        (Some(f), Some(t)) => (parse_start(f)?, parse_end(t)?),
        (Some(f), None) => {
            let f_ms = parse_start(f)?;
            let t_ms = local_day_end_utc_ms(today_local, tz_offset_min)
                .ok_or(ProgressQueryError::InvalidTo)?;
            (f_ms, t_ms)
        }
        (None, Some(t)) => {
            let t_ms = parse_end(t)?;
            let end_day = local_day_from_utc_ms(t_ms, tz_offset_min);
            let start_day = (end_day - default_span).max(0);
            let f_ms = local_day_start_utc_ms(start_day, tz_offset_min).unwrap_or(0);
            (f_ms, t_ms)
        }
        (None, None) => {
            let start_day = (today_local - default_span).max(0);
            let f_ms = local_day_start_utc_ms(start_day, tz_offset_min).unwrap_or(0);
            let t_ms = local_day_end_utc_ms(today_local, tz_offset_min)
                .ok_or(ProgressQueryError::InvalidTo)?;
            (f_ms, t_ms)
        }
    };

    if from_ms > to_ms {
        return Err(ProgressQueryError::InvalidRange);
    }

    let start_local_day = local_day_from_utc_ms(from_ms, tz_offset_min);
    let end_local_day = local_day_from_utc_ms(to_ms, tz_offset_min);

    if group_by == ProgressGroupBy::Day {
        let span_days = end_local_day.saturating_sub(start_local_day) + 1;
        if span_days > i64::from(MAX_PROGRESS_DAYS) {
            return Err(ProgressQueryError::RangeTooLarge);
        }
    }

    Ok(ProgressQuery {
        from_ms,
        to_ms,
        start_local_day,
        end_local_day,
        item_id,
        group_by,
        tz_offset_min,
    })
}

fn signed_net(added: u64, removed: u64) -> i64 {
    i64::try_from(i128::from(added) - i128::from(removed)).unwrap_or(if added >= removed {
        i64::MAX
    } else {
        i64::MIN
    })
}

/// Builds a deterministic [`ProgressReport`] from pre-filtered chronological
/// commits and resolved item metadata (shared by all storage backends).
pub fn build_progress_report(
    query: &ProgressQuery,
    baseline: ProseCounts,
    commits: Vec<ProgressCommitInput>,
    item_meta: &BTreeMap<ItemId, ProgressItemMeta>,
) -> Result<ProgressReport, ProgressQueryError> {
    if query.group_by == ProgressGroupBy::Commit && commits.len() > MAX_PROGRESS_COMMITS {
        return Err(ProgressQueryError::RangeTooLarge);
    }

    let mut words_added = 0u64;
    let mut words_removed = 0u64;
    let mut chars_added = 0u64;
    let mut chars_removed = 0u64;
    for commit in &commits {
        words_added += commit.delta.words_added;
        words_removed += commit.delta.words_removed;
        chars_added += commit.delta.chars_added;
        chars_removed += commit.delta.chars_removed;
    }
    let (total_words, total_chars) = commits
        .last()
        .map_or((baseline.words, baseline.chars), |c| {
            (c.delta.total_words, c.delta.total_chars)
        });

    let totals = ProgressTotals {
        words_added,
        words_removed,
        net_words: signed_net(words_added, words_removed),
        chars_added,
        chars_removed,
        net_chars: signed_net(chars_added, chars_removed),
        commit_count: commits.len() as u64,
        total_words,
        total_chars,
    };

    let buckets = match query.group_by {
        ProgressGroupBy::Commit => commits
            .iter()
            .map(|c| {
                let day = local_day_from_utc_ms(c.created_at_ms, query.tz_offset_min);
                ProgressBucket {
                    key: c.commit_id.as_str().to_owned(),
                    date: format_calendar_date(day),
                    commit_id: Some(c.commit_id.clone()),
                    commit_kind: Some(c.kind),
                    commit_message: c.message.clone(),
                    created_at: Some(c.created_at.clone()),
                    commit_count: 1,
                    words_added: c.delta.words_added,
                    words_removed: c.delta.words_removed,
                    net_words: signed_net(c.delta.words_added, c.delta.words_removed),
                    chars_added: c.delta.chars_added,
                    chars_removed: c.delta.chars_removed,
                    net_chars: signed_net(c.delta.chars_added, c.delta.chars_removed),
                    total_words: c.delta.total_words,
                    total_chars: c.delta.total_chars,
                }
            })
            .collect(),
        ProgressGroupBy::Day => {
            let mut by_day: BTreeMap<i64, Vec<&ProgressCommitInput>> = BTreeMap::new();
            for commit in &commits {
                let day = local_day_from_utc_ms(commit.created_at_ms, query.tz_offset_min);
                by_day.entry(day).or_default().push(commit);
            }
            let mut running_words = baseline.words;
            let mut running_chars = baseline.chars;
            let mut out = Vec::with_capacity(
                usize::try_from(query.end_local_day - query.start_local_day + 1).unwrap_or(0),
            );
            for day in query.start_local_day..=query.end_local_day {
                let date = format_calendar_date(day);
                let mut day_wa = 0u64;
                let mut day_wr = 0u64;
                let mut day_ca = 0u64;
                let mut day_cr = 0u64;
                let mut day_commits = 0u64;
                if let Some(day_list) = by_day.get(&day) {
                    day_commits = day_list.len() as u64;
                    for c in day_list {
                        day_wa += c.delta.words_added;
                        day_wr += c.delta.words_removed;
                        day_ca += c.delta.chars_added;
                        day_cr += c.delta.chars_removed;
                        running_words = c.delta.total_words;
                        running_chars = c.delta.total_chars;
                    }
                }
                out.push(ProgressBucket {
                    key: date.clone(),
                    date,
                    commit_id: None,
                    commit_kind: None,
                    commit_message: None,
                    created_at: None,
                    commit_count: day_commits,
                    words_added: day_wa,
                    words_removed: day_wr,
                    net_words: signed_net(day_wa, day_wr),
                    chars_added: day_ca,
                    chars_removed: day_cr,
                    net_chars: signed_net(day_ca, day_cr),
                    total_words: running_words,
                    total_chars: running_chars,
                });
            }
            out
        }
    };

    struct ItemAcc {
        kind: ItemKind,
        words_added: u64,
        words_removed: u64,
        chars_added: u64,
        chars_removed: u64,
        word_count: u64,
        char_count: u64,
        commit_count: u64,
    }

    let mut acc_map: BTreeMap<ItemId, ItemAcc> = BTreeMap::new();
    for commit in &commits {
        for entry in &commit.scoped_items {
            let acc = acc_map.entry(entry.item_id.clone()).or_insert(ItemAcc {
                kind: entry.kind,
                words_added: 0,
                words_removed: 0,
                chars_added: 0,
                chars_removed: 0,
                word_count: entry.word_count,
                char_count: entry.char_count,
                commit_count: 0,
            });
            acc.words_added += entry.words_added;
            acc.words_removed += entry.words_removed;
            acc.chars_added += entry.chars_added;
            acc.chars_removed += entry.chars_removed;
            acc.word_count = entry.word_count;
            acc.char_count = entry.char_count;
            acc.commit_count += 1;
        }
    }

    let fallback_title = Title::parse("Untitled").expect("valid fallback title");
    let mut by_item: Vec<ItemProgressStats> = acc_map
        .into_iter()
        .map(|(item_id, acc)| {
            let (title, parent_id, deleted) = match item_meta.get(&item_id) {
                Some(meta) => (meta.title.clone(), meta.parent_id.clone(), meta.deleted),
                None => (fallback_title.clone(), None, true),
            };
            ItemProgressStats {
                item_id,
                kind: acc.kind,
                title,
                parent_id,
                deleted,
                words_added: acc.words_added,
                words_removed: acc.words_removed,
                net_words: signed_net(acc.words_added, acc.words_removed),
                chars_added: acc.chars_added,
                chars_removed: acc.chars_removed,
                net_chars: signed_net(acc.chars_added, acc.chars_removed),
                word_count: acc.word_count,
                char_count: acc.char_count,
                commit_count: acc.commit_count,
            }
        })
        .collect();

    by_item.sort_by(|a, b| {
        let act_a = a.words_added.saturating_add(a.words_removed);
        let act_b = b.words_added.saturating_add(b.words_removed);
        act_b
            .cmp(&act_a)
            .then_with(|| b.word_count.cmp(&a.word_count))
            .then_with(|| a.title.as_str().cmp(b.title.as_str()))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });

    Ok(ProgressReport {
        from: format_utc_rfc3339_millis(query.from_ms),
        to: format_utc_rfc3339_millis(query.to_ms),
        group_by: query.group_by,
        totals,
        buckets,
        by_item,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sha256_identifiers_and_revisions() {
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let blob = BlobHash::parse(hex).expect("valid blob hash");
        assert_eq!(blob.as_str(), hex);
        assert_eq!(blob.shard(), ("e3", &hex[2..]));
        assert_eq!(blob.revision().as_str(), "e3b0c44298fc1c149afbf4c8996fb924");

        assert!(BlobHash::parse(&hex.to_uppercase()).is_err());
        assert!(BlobHash::parse(&hex[..63]).is_err());
        assert!(TreeHash::parse(hex).is_ok());
        assert!(CommitId::parse(hex).is_ok());
    }

    #[test]
    fn validates_commit_messages() {
        assert!(CommitMessage::parse("Draft chapter one").is_ok());
        assert!(CommitMessage::parse("Line one\nLine two").is_ok());
        assert!(CommitMessage::parse("a".repeat(MAX_COMMIT_MESSAGE_CHARS)).is_ok());

        assert_eq!(CommitMessage::parse(""), Err(Violation::CommitMessage));
        assert_eq!(
            CommitMessage::parse(" leading"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("trailing "),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("trailing\n"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("has\0nul"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("has\rcarriage"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("has\ttab"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("line\u{2028}sep"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("para\u{2029}sep"),
            Err(Violation::CommitMessage)
        );
        assert_eq!(
            CommitMessage::parse("a".repeat(MAX_COMMIT_MESSAGE_CHARS + 1)),
            Err(Violation::CommitMessage)
        );
    }

    #[test]
    fn commit_cursor_round_trips_and_enforces_filter_binding() {
        let commit_id =
            CommitId::parse("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
                .unwrap();
        let item_id = ItemId::parse("3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3").unwrap();
        let other_item = ItemId::parse("5b9d1f3e-7a2c-4c6e-8b0a-2d4f6e8a0c1b").unwrap();

        let cursor = CommitCursor {
            commit_id: commit_id.clone(),
            kind: Some(CommitKind::Commit),
            item_id: Some(item_id.clone()),
        };
        let token = cursor.encode();
        assert!(!token.contains('='));

        assert_eq!(
            CommitCursor::decode(&token, Some(CommitKind::Commit), Some(&item_id)),
            Ok(cursor)
        );
        assert_eq!(
            CommitCursor::decode(&token, None, Some(&item_id)),
            Err(CursorError::InvalidCursor)
        );
        assert_eq!(
            CommitCursor::decode(&token, Some(CommitKind::Snapshot), Some(&item_id)),
            Err(CursorError::InvalidCursor)
        );
        assert_eq!(
            CommitCursor::decode(&token, Some(CommitKind::Commit), Some(&other_item)),
            Err(CursorError::InvalidCursor)
        );
        assert_eq!(
            CommitCursor::decode(&token, Some(CommitKind::Commit), None),
            Err(CursorError::InvalidCursor)
        );
        assert_eq!(
            CommitCursor::decode("!!!not-base64!!!", None, None),
            Err(CursorError::InvalidCursor)
        );
    }

    #[test]
    fn commit_timestamps_format_parse_and_advance_monotonically() {
        assert_eq!(format_utc_rfc3339_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            parse_utc_rfc3339_millis("1970-01-01T00:00:00.000Z"),
            Some(0)
        );

        let ts = "2026-11-29T14:30:00.123Z";
        let ms = parse_utc_rfc3339_millis(ts).expect("parses known timestamp");
        assert_eq!(format_utc_rfc3339_millis(ms), ts);

        // Leap day 2000-02-29 round-trips; invalid 2026-02-29 is rejected.
        let leap = "2000-02-29T12:34:56.789Z";
        assert_eq!(
            format_utc_rfc3339_millis(parse_utc_rfc3339_millis(leap).unwrap()),
            leap
        );
        assert_eq!(parse_utc_rfc3339_millis("2026-02-29T00:00:00.000Z"), None);

        // Clock stepping backward still produces parent + 1 ms.
        assert_eq!(
            next_commit_timestamp_at(ms - 10_000, Some(ts)),
            "2026-11-29T14:30:00.124Z"
        );
        assert_eq!(
            next_commit_timestamp_at(ms, Some(ts)),
            "2026-11-29T14:30:00.124Z"
        );
        assert_eq!(
            next_commit_timestamp_at(ms + 500, Some(ts)),
            "2026-11-29T14:30:00.623Z"
        );
    }

    #[test]
    fn strips_yaml_and_toml_frontmatter_and_preserves_thematic_breaks() {
        let yaml = "---\ntitle: Chapter One\ntags: [draft]\n---\n\nThe lamp burned.\n";
        assert_eq!(strip_frontmatter(yaml), "\nThe lamp burned.\n");

        let toml = "+++\ntitle = \"Harbor\"\n+++\r\nCold rain fell.\n";
        assert_eq!(strip_frontmatter(toml), "Cold rain fell.\n");

        let unclosed = "---\n\nJust a rule above prose.\n";
        assert_eq!(strip_frontmatter(unclosed), unclosed);

        let indented = " ---\ntitle: x\n---\nBody\n";
        assert_eq!(strip_frontmatter(indented), indented);
    }

    #[test]
    fn strips_markdown_markup_and_counts_uax29_words_and_chars() {
        let md = "\
---
title: Ignored frontmatter words
---

# Harbor Watch

She *don't* look back at [the pier](https://example.invalid/long-url \"ignored title\").
![foggy lighthouse](https://example.invalid/image.png)

> El corazón late 42 veces.[^1]

- [x] Check `brass_key`
- ~~old~~ **new** <span>raw</span>

| ColA | ColB |
|------|------|
| uno  | dos  |

---

```rust
let lamp = 1;
```

[^1]: Footnote prose.
";
        let tokens = extract_markdown_prose_tokens(md);
        assert_eq!(
            tokens,
            vec![
                "Harbor",
                "Watch",
                "She",
                "don't",
                "look",
                "back",
                "at",
                "the",
                "pier",
                "foggy",
                "lighthouse",
                "El",
                "corazón",
                "late",
                "42",
                "veces",
                "Check",
                "brass_key",
                "old",
                "new",
                "raw",
                "ColA",
                "ColB",
                "uno",
                "dos",
                "let",
                "lamp",
                "1",
                "Footnote",
                "prose",
            ]
        );
        let counts = count_markdown_prose(md);
        assert_eq!(counts.words, 30);
        assert_eq!(
            counts.chars,
            tokens.iter().map(|t| t.chars().count() as u64).sum::<u64>()
        );
    }

    #[test]
    fn myers_word_diff_satisfies_exact_invariants_and_handles_creation_deletion_reformat() {
        let v1 = "The keeper climbed the stairs twice before lighting the lamp.\n";
        let v2 = "The keeper climbed the stone stairs once before lighting the brass lamp.\n";
        let diff = diff_markdown_prose(v1, v2);
        // Removed: "twice" (5 chars)
        // Added: "stone" (5), "once" (4), "brass" (5) -> 3 words, 14 chars
        assert_eq!(diff.words_removed, 1);
        assert_eq!(diff.chars_removed, 5);
        assert_eq!(diff.words_added, 3);
        assert_eq!(diff.chars_added, 14);
        assert_eq!(
            diff.new_counts.words as i64 - diff.old_counts.words as i64,
            diff.words_added as i64 - diff.words_removed as i64
        );
        assert_eq!(
            diff.new_counts.chars as i64 - diff.old_counts.chars as i64,
            diff.chars_added as i64 - diff.chars_removed as i64
        );

        // Pure whitespace/line-wrapping reformatting produces zero diff.
        let wrapped = "The keeper\nclimbed the\n\nstairs twice before\nlighting the lamp.\n";
        let reformat = diff_markdown_prose(v1, wrapped);
        assert_eq!(reformat.words_added, 0);
        assert_eq!(reformat.words_removed, 0);
        assert_eq!(reformat.chars_added, 0);
        assert_eq!(reformat.chars_removed, 0);

        // Creation from empty counts all words added.
        let created = diff_markdown_prose("", v1);
        assert_eq!(created.words_added, created.new_counts.words);
        assert_eq!(created.words_removed, 0);
        assert_eq!(created.chars_added, created.new_counts.chars);
        assert_eq!(created.chars_removed, 0);

        // Deletion to empty counts all words removed.
        let deleted = diff_markdown_prose(v1, "");
        assert_eq!(deleted.words_added, 0);
        assert_eq!(deleted.words_removed, deleted.old_counts.words);
        assert_eq!(deleted.chars_added, 0);
        assert_eq!(deleted.chars_removed, deleted.old_counts.chars);
    }

    #[test]
    fn sparse_commit_stats_handle_renames_moves_deletions_and_folder_rollups() {
        let id =
            |n: u8| ItemId::parse(&format!("a0000000-0000-4000-8000-0000000000{n:02x}")).unwrap();
        let blob_hash = |n: u8| BlobHash::parse(&format!("{n:064x}")).unwrap();
        let tree_hash = |n: u8| TreeHash::parse(&format!("{n:064x}")).unwrap();
        let t = |s: &str| Title::parse(s).unwrap();

        let folder_a = id(1);
        let folder_b = id(2);
        let doc_1 = id(3);
        let doc_2 = id(4);

        let mut blobs = BTreeMap::new();
        blobs.insert(blob_hash(1), "One two three.".to_owned()); // 3 words, 11 chars
        blobs.insert(blob_hash(2), "Four five.".to_owned()); // 2 words, 8 chars
        blobs.insert(blob_hash(3), "One two four six.".to_owned()); // 4 words, 13 chars (del "three" 5, add "four" 4 + "six" 3 = +2w/+7c, -1w/-5c)

        let mut trees = BTreeMap::new();
        // Commit 1: Folder A { doc_1 }, Folder B { doc_2 }
        trees.insert(
            tree_hash(10),
            HistoryTree {
                entries: vec![HistoryTreeEntry::Document {
                    id: doc_1.clone(),
                    title: t("One"),
                    language: Language::En,
                    blob: blob_hash(1),
                }],
            },
        );
        trees.insert(
            tree_hash(11),
            HistoryTree {
                entries: vec![HistoryTreeEntry::Document {
                    id: doc_2.clone(),
                    title: t("Two"),
                    language: Language::En,
                    blob: blob_hash(2),
                }],
            },
        );
        trees.insert(
            tree_hash(1),
            HistoryTree {
                entries: vec![
                    HistoryTreeEntry::Folder {
                        id: folder_a.clone(),
                        title: t("Folder A"),
                        tree: tree_hash(10),
                    },
                    HistoryTreeEntry::Folder {
                        id: folder_b.clone(),
                        title: t("Folder B"),
                        tree: tree_hash(11),
                    },
                ],
            },
        );

        let mut latest_counts: BTreeMap<ItemId, ProseCounts> = BTreeMap::new();
        let record_latest = |stats: &CommitStats, map: &mut BTreeMap<ItemId, ProseCounts>| {
            for item in &stats.items {
                map.insert(
                    item.item_id.clone(),
                    ProseCounts {
                        words: item.word_count,
                        chars: item.char_count,
                    },
                );
            }
        };

        let s1 = compute_commit_stats(
            None,
            &tree_hash(1),
            ProseCounts::default(),
            |h| Ok::<_, ()>(trees[h].clone()),
            |h| Ok(blobs[h].clone()),
            |i| Ok(latest_counts.get(i).copied()),
        )
        .unwrap();
        assert_eq!(
            s1.delta,
            CommitDelta {
                words_added: 5,
                words_removed: 0,
                chars_added: 19,
                chars_removed: 0,
                total_words: 5,
                total_chars: 19,
            }
        );
        assert_eq!(s1.items.len(), 4);
        record_latest(&s1, &mut latest_counts);

        // Commit 2: Rename doc_1 only (unchanged blob, Folder B untouched).
        trees.insert(
            tree_hash(20),
            HistoryTree {
                entries: vec![HistoryTreeEntry::Document {
                    id: doc_1.clone(),
                    title: t("One Renamed"),
                    language: Language::En,
                    blob: blob_hash(1),
                }],
            },
        );
        trees.insert(
            tree_hash(2),
            HistoryTree {
                entries: vec![
                    HistoryTreeEntry::Folder {
                        id: folder_a.clone(),
                        title: t("Folder A"),
                        tree: tree_hash(20),
                    },
                    HistoryTreeEntry::Folder {
                        id: folder_b.clone(),
                        title: t("Folder B"),
                        tree: tree_hash(11),
                    },
                ],
            },
        );
        let mut blob_reads = 0usize;
        let s2 = compute_commit_stats(
            Some(&tree_hash(1)),
            &tree_hash(2),
            ProseCounts {
                words: s1.delta.total_words,
                chars: s1.delta.total_chars,
            },
            |h| Ok::<_, ()>(trees[h].clone()),
            |h| {
                blob_reads += 1;
                Ok(blobs[h].clone())
            },
            |i| Ok(latest_counts.get(i).copied()),
        )
        .unwrap();
        assert_eq!(blob_reads, 0, "rename must not read any document blobs");
        assert_eq!(s2.delta.words_added, 0);
        assert_eq!(s2.delta.words_removed, 0);
        assert_eq!(s2.delta.total_words, 5);
        // Only doc_1 and folder_a are in sparse items; folder_b and doc_2 are absent.
        let s2_ids: BTreeSet<_> = s2.items.iter().map(|i| i.item_id.clone()).collect();
        assert_eq!(s2_ids, BTreeSet::from([folder_a.clone(), doc_1.clone()]));
        record_latest(&s2, &mut latest_counts);

        // Commit 3: Move unedited doc_1 from Folder A to Folder B.
        trees.insert(tree_hash(30), HistoryTree { entries: vec![] });
        trees.insert(
            tree_hash(31),
            HistoryTree {
                entries: vec![
                    HistoryTreeEntry::Document {
                        id: doc_2.clone(),
                        title: t("Two"),
                        language: Language::En,
                        blob: blob_hash(2),
                    },
                    HistoryTreeEntry::Document {
                        id: doc_1.clone(),
                        title: t("One Renamed"),
                        language: Language::En,
                        blob: blob_hash(1),
                    },
                ],
            },
        );
        trees.insert(
            tree_hash(3),
            HistoryTree {
                entries: vec![
                    HistoryTreeEntry::Folder {
                        id: folder_a.clone(),
                        title: t("Folder A"),
                        tree: tree_hash(30),
                    },
                    HistoryTreeEntry::Folder {
                        id: folder_b.clone(),
                        title: t("Folder B"),
                        tree: tree_hash(31),
                    },
                ],
            },
        );
        blob_reads = 0;
        let s3 = compute_commit_stats(
            Some(&tree_hash(2)),
            &tree_hash(3),
            ProseCounts {
                words: s2.delta.total_words,
                chars: s2.delta.total_chars,
            },
            |h| Ok::<_, ()>(trees[h].clone()),
            |h| {
                blob_reads += 1;
                Ok(blobs[h].clone())
            },
            |i| Ok(latest_counts.get(i).copied()),
        )
        .unwrap();
        assert_eq!(blob_reads, 0, "move must not read any document blobs");
        assert_eq!(s3.delta.words_added, 0);
        assert_eq!(s3.delta.words_removed, 0);
        assert_eq!(s3.delta.total_words, 5);
        let by_id: BTreeMap<_, _> = s3.items.iter().map(|i| (i.item_id.clone(), i)).collect();
        assert_eq!(by_id[&folder_a].word_count, 0);
        assert_eq!(by_id[&folder_a].char_count, 0);
        assert_eq!(by_id[&folder_b].word_count, 5);
        assert_eq!(by_id[&folder_b].char_count, 19);
        assert_eq!(by_id[&doc_1].word_count, 3);
        assert!(!by_id.contains_key(&doc_2));
        record_latest(&s3, &mut latest_counts);

        // Commit 4: Edit doc_1 and delete doc_2 inside Folder B.
        trees.insert(
            tree_hash(41),
            HistoryTree {
                entries: vec![HistoryTreeEntry::Document {
                    id: doc_1.clone(),
                    title: t("One Renamed"),
                    language: Language::En,
                    blob: blob_hash(3),
                }],
            },
        );
        trees.insert(
            tree_hash(4),
            HistoryTree {
                entries: vec![
                    HistoryTreeEntry::Folder {
                        id: folder_a.clone(),
                        title: t("Folder A"),
                        tree: tree_hash(30),
                    },
                    HistoryTreeEntry::Folder {
                        id: folder_b.clone(),
                        title: t("Folder B"),
                        tree: tree_hash(41),
                    },
                ],
            },
        );
        let s4 = compute_commit_stats(
            Some(&tree_hash(3)),
            &tree_hash(4),
            ProseCounts {
                words: s3.delta.total_words,
                chars: s3.delta.total_chars,
            },
            |h| Ok::<_, ()>(trees[h].clone()),
            |h| Ok(blobs[h].clone()),
            |i| Ok(latest_counts.get(i).copied()),
        )
        .unwrap();
        // doc_1: +2 words / +7 chars, -1 word / -5 chars -> 4 words, 13 chars
        // doc_2 deleted: -2 words / -8 chars -> 0 words, 0 chars
        // Total delta: +2 words / +7 chars, -3 words / -13 chars -> 4 words, 13 chars
        assert_eq!(
            s4.delta,
            CommitDelta {
                words_added: 2,
                words_removed: 3,
                chars_added: 7,
                chars_removed: 13,
                total_words: 4,
                total_chars: 13,
            }
        );
        let by_id: BTreeMap<_, _> = s4.items.iter().map(|i| (i.item_id.clone(), i)).collect();
        assert!(!by_id.contains_key(&folder_a));
        assert_eq!(by_id[&folder_b].word_count, 4);
        assert_eq!(by_id[&folder_b].words_added, 2);
        assert_eq!(by_id[&folder_b].words_removed, 3);
        assert_eq!(by_id[&doc_1].word_count, 4);
        assert_eq!(by_id[&doc_2].word_count, 0);
        assert_eq!(by_id[&doc_2].words_removed, 2);
    }

    #[test]
    fn progress_query_parsing_timezone_and_bounds() {
        assert_eq!(parse_calendar_date("1970-01-01"), Some(0));
        assert_eq!(format_calendar_date(0), "1970-01-01");
        assert_eq!(parse_calendar_date("2026-02-29"), None);
        assert_eq!(
            parse_calendar_date("2024-02-29").map(format_calendar_date),
            Some("2024-02-29".to_owned())
        );
        assert_eq!(parse_calendar_date("2026-11-1"), None);

        assert_eq!(
            parse_utc_rfc3339_timestamp("2026-11-01T14:30:00Z"),
            parse_utc_rfc3339_millis("2026-11-01T14:30:00.000Z")
        );
        assert_eq!(
            parse_utc_rfc3339_timestamp("2026-11-01T14:30:00.5Z"),
            parse_utc_rfc3339_millis("2026-11-01T14:30:00.500Z")
        );
        assert_eq!(
            parse_utc_rfc3339_timestamp("2026-11-01T14:30:00+02:00"),
            None
        );

        let now = parse_utc_rfc3339_millis("2026-11-20T12:00:00.000Z").unwrap();

        // Local date bounds shift by tzOffsetMin (-300 = UTC-5).
        let q = resolve_progress_query(
            Some("2026-11-01"),
            Some("2026-11-01"),
            None,
            ProgressGroupBy::Day,
            -300,
            now,
        )
        .unwrap();
        assert_eq!(
            format_utc_rfc3339_millis(q.from_ms),
            "2026-11-01T05:00:00.000Z"
        );
        assert_eq!(
            format_utc_rfc3339_millis(q.to_ms),
            "2026-11-02T04:59:59.999Z"
        );
        assert_eq!(q.start_local_day, q.end_local_day);

        // 366 inclusive days succeeds; 367 fails.
        assert!(
            resolve_progress_query(
                Some("2025-01-01"),
                Some("2026-01-01"),
                None,
                ProgressGroupBy::Day,
                0,
                now,
            )
            .is_ok()
        );
        assert_eq!(
            resolve_progress_query(
                Some("2025-01-01"),
                Some("2026-01-02"),
                None,
                ProgressGroupBy::Day,
                0,
                now,
            ),
            Err(ProgressQueryError::RangeTooLarge)
        );
        // Reversed range fails.
        assert_eq!(
            resolve_progress_query(
                Some("2026-11-10"),
                Some("2026-11-01"),
                None,
                ProgressGroupBy::Day,
                0,
                now,
            ),
            Err(ProgressQueryError::InvalidRange)
        );
        // Out-of-range tzOffsetMin fails.
        assert_eq!(
            resolve_progress_query(
                Some("2026-11-01"),
                Some("2026-11-02"),
                None,
                ProgressGroupBy::Day,
                841,
                now,
            ),
            Err(ProgressQueryError::InvalidTzOffset)
        );
        assert_eq!(
            resolve_progress_query(
                Some("2026-11-01"),
                Some("2026-11-02"),
                None,
                ProgressGroupBy::Day,
                -841,
                now,
            ),
            Err(ProgressQueryError::InvalidTzOffset)
        );
    }

    #[test]
    fn builds_progress_report_for_days_timezone_and_commits() {
        let now = parse_utc_rfc3339_millis("2026-11-10T12:00:00.000Z").unwrap();
        let doc_a = ItemId::parse("00000000-0000-4000-8000-000000000010").unwrap();
        let cid1 = CommitId::parse(&format!("{:064x}", 1)).unwrap();
        let cid2 = CommitId::parse(&format!("{:064x}", 2)).unwrap();

        let ts1 = "2026-11-01T23:30:00.000Z";
        let ts2 = "2026-11-03T10:00:00.000Z";
        let ms1 = parse_utc_rfc3339_millis(ts1).unwrap();
        let ms2 = parse_utc_rfc3339_millis(ts2).unwrap();

        let commits = vec![
            ProgressCommitInput {
                commit_id: cid1.clone(),
                kind: CommitKind::Commit,
                message: Some(CommitMessage::parse("Evening draft").unwrap()),
                created_at: ts1.to_owned(),
                created_at_ms: ms1,
                delta: CommitDelta {
                    words_added: 50,
                    words_removed: 10,
                    chars_added: 250,
                    chars_removed: 50,
                    total_words: 140,
                    total_chars: 700,
                },
                scoped_items: vec![ItemCommitStats {
                    item_id: doc_a.clone(),
                    kind: ItemKind::Document,
                    words_added: 50,
                    words_removed: 10,
                    chars_added: 250,
                    chars_removed: 50,
                    word_count: 140,
                    char_count: 700,
                }],
            },
            ProgressCommitInput {
                commit_id: cid2.clone(),
                kind: CommitKind::Snapshot,
                message: None,
                created_at: ts2.to_owned(),
                created_at_ms: ms2,
                delta: CommitDelta {
                    words_added: 20,
                    words_removed: 5,
                    chars_added: 100,
                    chars_removed: 25,
                    total_words: 155,
                    total_chars: 775,
                },
                scoped_items: vec![ItemCommitStats {
                    item_id: doc_a.clone(),
                    kind: ItemKind::Document,
                    words_added: 20,
                    words_removed: 5,
                    chars_added: 100,
                    chars_removed: 25,
                    word_count: 155,
                    char_count: 775,
                }],
            },
        ];

        let mut meta = BTreeMap::new();
        meta.insert(
            doc_a.clone(),
            ProgressItemMeta {
                title: Title::parse("Chapter One").unwrap(),
                parent_id: None,
                deleted: false,
            },
        );

        // At tzOffsetMin = +120 (UTC+2), 2026-11-01T23:30:00.000Z falls on 2026-11-02!
        let query = resolve_progress_query(
            Some("2026-11-01"),
            Some("2026-11-03"),
            None,
            ProgressGroupBy::Day,
            120,
            now,
        )
        .unwrap();
        let report = build_progress_report(
            &query,
            ProseCounts {
                words: 100,
                chars: 500,
            },
            commits.clone(),
            &meta,
        )
        .unwrap();

        assert_eq!(report.totals.words_added, 70);
        assert_eq!(report.totals.words_removed, 15);
        assert_eq!(report.totals.net_words, 55);
        assert_eq!(report.totals.total_words, 155);
        assert_eq!(report.totals.commit_count, 2);
        assert_eq!(report.buckets.len(), 3);
        // 2026-11-01 carries forward baseline 100 words.
        assert_eq!(report.buckets[0].date, "2026-11-01");
        assert_eq!(report.buckets[0].words_added, 0);
        assert_eq!(report.buckets[0].total_words, 100);
        // 2026-11-02 gets commit 1 due to +120 offset.
        assert_eq!(report.buckets[1].date, "2026-11-02");
        assert_eq!(report.buckets[1].words_added, 50);
        assert_eq!(report.buckets[1].words_removed, 10);
        assert_eq!(report.buckets[1].total_words, 140);
        // 2026-11-03 gets commit 2.
        assert_eq!(report.buckets[2].date, "2026-11-03");
        assert_eq!(report.buckets[2].words_added, 20);
        assert_eq!(report.buckets[2].total_words, 155);
        assert_eq!(report.by_item.len(), 1);
        assert_eq!(report.by_item[0].words_added, 70);
        assert_eq!(report.by_item[0].word_count, 155);

        // groupBy=commit returns 2 buckets with commit metadata.
        let commit_query = resolve_progress_query(
            Some("2026-11-01"),
            Some("2026-11-03"),
            None,
            ProgressGroupBy::Commit,
            120,
            now,
        )
        .unwrap();
        let commit_report = build_progress_report(
            &commit_query,
            ProseCounts {
                words: 100,
                chars: 500,
            },
            commits,
            &meta,
        )
        .unwrap();
        assert_eq!(commit_report.buckets.len(), 2);
        assert_eq!(commit_report.buckets[0].commit_id, Some(cid1));
        assert_eq!(commit_report.buckets[0].date, "2026-11-02");
        assert_eq!(commit_report.buckets[1].commit_id, Some(cid2));
        assert_eq!(commit_report.buckets[1].date, "2026-11-03");
    }
}
