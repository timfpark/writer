//! Writing progress aggregation over stored sparse per-commit stats (ADR 0015).
//!
//! No title, commit message, or document content is ever logged or included in
//! an error response.

use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_domain::{
    self as domain, CommitMessage, ItemId, resolve_progress_query, utc_now_millis,
};
use writer_storage::StoreError;

use crate::commits::CommitKind;
use crate::extract::{Json, Query};
use crate::problem::{Problem, ProblemCode};
use crate::workspace::{ItemKind, Store};

/// Grouping granularity for `GET /api/v1/progress` (ADR 0015).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ProgressGroupBy {
    #[default]
    Day,
    Commit,
}

impl From<ProgressGroupBy> for domain::ProgressGroupBy {
    fn from(group_by: ProgressGroupBy) -> Self {
        match group_by {
            ProgressGroupBy::Day => Self::Day,
            ProgressGroupBy::Commit => Self::Commit,
        }
    }
}

impl From<domain::ProgressGroupBy> for ProgressGroupBy {
    fn from(group_by: domain::ProgressGroupBy) -> Self {
        match group_by {
            domain::ProgressGroupBy::Day => Self::Day,
            domain::ProgressGroupBy::Commit => Self::Commit,
        }
    }
}

/// Aggregate word and character totals over the queried scope and range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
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

impl From<domain::ProgressTotals> for ProgressTotals {
    fn from(totals: domain::ProgressTotals) -> Self {
        Self {
            words_added: totals.words_added,
            words_removed: totals.words_removed,
            net_words: totals.net_words,
            chars_added: totals.chars_added,
            chars_removed: totals.chars_removed,
            net_chars: totals.net_chars,
            commit_count: totals.commit_count,
            total_words: totals.total_words,
            total_chars: totals.total_chars,
        }
    }
}

/// One time bucket (local calendar day or single commit) in a progress report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgressBucket {
    /// Stable bucket key: `YYYY-MM-DD` for `day`, or 64-hex commit identifier for `commit`.
    pub key: String,
    /// Local calendar date (`YYYY-MM-DD`) in the requested `tzOffsetMin` offset.
    pub date: String,
    /// Commit identifier when `groupBy` is `commit`, or `null` for `day`.
    #[schema(required = true)]
    pub commit_id: Option<String>,
    /// Commit kind when `groupBy` is `commit`, or `null` for `day`.
    #[schema(required = true)]
    pub commit_kind: Option<CommitKind>,
    /// Commit message when `groupBy` is `commit` and present, otherwise `null`.
    #[schema(required = true)]
    pub commit_message: Option<String>,
    /// Commit UTC RFC 3339 timestamp when `groupBy` is `commit`, or `null` for `day`.
    #[schema(required = true)]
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

impl From<domain::ProgressBucket> for ProgressBucket {
    fn from(bucket: domain::ProgressBucket) -> Self {
        Self {
            key: bucket.key,
            date: bucket.date,
            commit_id: bucket.commit_id.map(|id| id.as_str().to_owned()),
            commit_kind: bucket.commit_kind.map(Into::into),
            commit_message: bucket.commit_message.map(CommitMessage::into_string),
            created_at: bucket.created_at,
            commit_count: bucket.commit_count,
            words_added: bucket.words_added,
            words_removed: bucket.words_removed,
            net_words: bucket.net_words,
            chars_added: bucket.chars_added,
            chars_removed: bucket.chars_removed,
            net_chars: bucket.net_chars,
            total_words: bucket.total_words,
            total_chars: bucket.total_chars,
        }
    }
}

/// Per-document or per-folder writing progress aggregated over the queried range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ItemStats {
    pub item_id: String,
    pub kind: ItemKind,
    pub title: String,
    /// Current parent folder UUID in the working tree, or `null` if top-level or deleted.
    #[schema(required = true)]
    pub parent_id: Option<String>,
    /// `true` when the item no longer exists in the working tree.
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

impl From<domain::ItemProgressStats> for ItemStats {
    fn from(item: domain::ItemProgressStats) -> Self {
        Self {
            item_id: item.item_id.as_str().to_owned(),
            kind: item.kind.into(),
            title: item.title.into_string(),
            parent_id: item.parent_id.map(|id| id.as_str().to_owned()),
            deleted: item.deleted,
            words_added: item.words_added,
            words_removed: item.words_removed,
            net_words: item.net_words,
            chars_added: item.chars_added,
            chars_removed: item.chars_removed,
            net_chars: item.net_chars,
            word_count: item.word_count,
            char_count: item.char_count,
            commit_count: item.commit_count,
        }
    }
}

/// Writing progress report for the workspace, a folder subtree, or a document (ADR 0015).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgressReport {
    /// Resolved inclusive lower bound as a UTC RFC 3339 timestamp.
    pub from: String,
    /// Resolved inclusive upper bound as a UTC RFC 3339 timestamp.
    pub to: String,
    pub group_by: ProgressGroupBy,
    pub totals: ProgressTotals,
    pub buckets: Vec<ProgressBucket>,
    pub by_item: Vec<ItemStats>,
}

impl From<domain::ProgressReport> for ProgressReport {
    fn from(report: domain::ProgressReport) -> Self {
        Self {
            from: report.from,
            to: report.to,
            group_by: report.group_by.into(),
            totals: report.totals.into(),
            buckets: report.buckets.into_iter().map(Into::into).collect(),
            by_item: report.by_item.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetProgressParams {
    pub from: Option<String>,
    pub to: Option<String>,
    pub item_id: Option<String>,
    pub group_by: Option<ProgressGroupBy>,
    pub tz_offset_min: Option<i32>,
}

/// Read writing progress over time for the workspace, a folder, or a document.
#[utoipa::path(
    get,
    path = "/progress",
    operation_id = "getProgress",
    tag = "progress",
    params(
        ("from" = Option<String>, Query, description = "Inclusive start bound: bare `YYYY-MM-DD` local calendar date in `tzOffsetMin` or UTC RFC 3339 timestamp."),
        ("to" = Option<String>, Query, description = "Inclusive end bound: bare `YYYY-MM-DD` local calendar date in `tzOffsetMin` or UTC RFC 3339 timestamp."),
        ("itemId" = Option<String>, Query, description = "Optional folder or document UUID scoping totals, buckets, and per-item stats."),
        ("groupBy" = Option<ProgressGroupBy>, Query, description = "Bucket granularity: `day` (default, max 366 days) or `commit` (max 500 commits)."),
        ("tzOffsetMin" = Option<i32>, Query, minimum = -840, maximum = 840, description = "Fixed UTC offset in minutes (-840 to 840, default 0) for local calendar day bounds and bucketing.")
    ),
    responses(
        (status = 200, description = "Aggregated writing progress for the requested scope and range.", body = ProgressReport),
        (
            status = 400,
            description = "A query parameter, date bound, timezone offset, or range size is invalid.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 404,
            description = "The requested itemId does not exist in the working tree or history.",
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
pub(crate) async fn get_progress(
    State(store): State<Store>,
    Query(params): Query<GetProgressParams>,
) -> Result<Json<ProgressReport>, Problem> {
    let item_id = match params.item_id.as_deref() {
        Some(raw) => Some(ItemId::parse(raw).map_err(|_| {
            Problem::new(
                ProblemCode::MalformedRequest,
                "The itemId query parameter is invalid.",
            )
        })?),
        None => None,
    };
    let group_by = params.group_by.unwrap_or_default().into();
    let tz_offset_min = params.tz_offset_min.unwrap_or(0);
    let query = resolve_progress_query(
        params.from.as_deref(),
        params.to.as_deref(),
        item_id,
        group_by,
        tz_offset_min,
        utc_now_millis(),
    )
    .map_err(StoreError::from)?;

    let report = store.progress(query).await?;
    Ok(Json(report.into()))
}
