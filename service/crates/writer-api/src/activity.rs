//! Live writing activity reporting and daily summary endpoints
//! (ADR 0004, ADR 0005, ADR 0006, ADR 0015).
//!
//! No document title, prose, pasted text, or dictated text ever appears in
//! activity payloads, logs, or error responses.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_domain::{self as domain, ActivityRecord, LocalDate};

use crate::extract::{Json, Query};
use crate::problem::{BodyProblems, Problem, ProblemCode};
use crate::workspace::Store;

/// Workspace-wide gross words written and active writing seconds for one local
/// calendar day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DailyActivity {
    /// Local calendar date in `YYYY-MM-DD` format.
    pub date: String,
    /// Gross prose words typed or dictated across the workspace on `date`.
    pub words_written: u64,
    /// Cumulative active writing seconds across the workspace on `date`.
    pub active_writing_seconds: u64,
}

impl From<domain::DailyActivity> for DailyActivity {
    fn from(daily: domain::DailyActivity) -> Self {
        Self {
            date: daily.date.as_str().to_owned(),
            words_written: daily.words_written,
            active_writing_seconds: daily.active_writing_seconds,
        }
    }
}

/// One validated, idempotent writing activity increment attributed to a single
/// document and local calendar day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateActivityRecordRequest {
    /// Client-generated lowercase hyphenated UUID used to deduplicate retries.
    pub activity_id: String,
    /// The document's lowercase hyphenated UUID.
    pub document_id: String,
    /// The writer's local calendar date (`YYYY-MM-DD`) when this activity occurred.
    pub local_date: String,
    /// Active writing seconds to credit (0 to 90000).
    pub active_seconds: u64,
    /// Gross eligible prose words written to credit (0 to 100000).
    pub words_written: u64,
}

/// Authoritative document and daily totals after recording or replaying an
/// activity increment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRecordResult {
    pub activity_id: String,
    pub document_id: String,
    pub local_date: String,
    /// Cumulative lifetime active writing seconds for `documentId`.
    pub document_active_writing_seconds: u64,
    /// Updated workspace-wide totals for `localDate`.
    pub daily: DailyActivity,
}

impl From<domain::RecordedActivity> for ActivityRecordResult {
    fn from(recorded: domain::RecordedActivity) -> Self {
        Self {
            activity_id: recorded.record.activity_id.as_str().to_owned(),
            document_id: recorded.record.document_id.as_str().to_owned(),
            local_date: recorded.record.local_date.as_str().to_owned(),
            document_active_writing_seconds: recorded.document_active_writing_seconds,
            daily: recorded.daily.into(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetDailyActivityParams {
    pub date: String,
}

/// Read workspace-wide words written and active writing seconds for one local
/// calendar day.
#[utoipa::path(
    get,
    path = "/activity/daily",
    operation_id = "getDailyActivity",
    tag = "activity",
    params(
        ("date" = String, Query, description = "Local calendar date in `YYYY-MM-DD` format.")
    ),
    responses(
        (status = 200, description = "Workspace-wide writing activity totals for the requested local calendar day.", body = DailyActivity),
        (
            status = 400,
            description = "The `date` query parameter is missing or not a valid `YYYY-MM-DD` calendar date.",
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
pub(crate) async fn get_daily_activity(
    State(store): State<Store>,
    Query(params): Query<GetDailyActivityParams>,
) -> Result<Json<DailyActivity>, Problem> {
    let date = LocalDate::parse(&params.date).map_err(|_| {
        Problem::new(
            ProblemCode::MalformedRequest,
            "The date query parameter must be a valid local calendar date in YYYY-MM-DD format.",
        )
    })?;
    let daily = store.daily_activity(date).await?;
    Ok(Json(daily.into()))
}

/// Record one idempotent writing activity increment for a document and local
/// calendar day without altering document content, revision, or commit history.
#[utoipa::path(
    post,
    path = "/activity/records",
    operation_id = "createActivityRecord",
    tag = "activity",
    request_body = CreateActivityRecordRequest,
    responses(
        (
            status = 201,
            description = "Recorded the activity increment and returned the updated document and daily totals.",
            body = ActivityRecordResult
        ),
        (
            status = 200,
            description = "An identical activity record with this `activityId` was already recorded; nothing changed.",
            body = ActivityRecordResult
        ),
        (
            status = 409,
            description = "The `documentId` belongs to a folder, or `activityId` was already recorded with different values.",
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
pub(crate) async fn create_activity_record(
    State(store): State<Store>,
    Json(body): Json<CreateActivityRecordRequest>,
) -> Result<Response, Problem> {
    let record = ActivityRecord::parse(
        &body.activity_id,
        &body.document_id,
        &body.local_date,
        body.active_seconds,
        body.words_written,
    )
    .map_err(Problem::violations)?;

    let recorded = store.record_activity(record).await?;
    let status = if recorded.is_new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let result: ActivityRecordResult = recorded.into();
    Ok((status, Json(result)).into_response())
}
