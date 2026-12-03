//! Immutable content-addressed text snapshots (`GET /api/v1/snapshots/{snapshotId}`).

use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_domain::{self as domain, SnapshotId};
use writer_storage::StoreError;

use crate::AgentStoreHandle;
use crate::extract::{Json, Path};
use crate::problem::Problem;

/// An immutable UTF-8 text snapshot read by one or more turns or findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TextSnapshot {
    /// Full 64-character lowercase hexadecimal SHA-256 digest of `content`.
    pub snapshot_id: String,
    /// Exact UTF-8 Markdown text as the agent read it.
    pub content: String,
    /// Word count computed with Writer's shared word counter.
    pub word_count: u32,
    /// Exact UTF-8 byte length of `content`.
    pub byte_length: u32,
    /// UTC RFC 3339 timestamp when this snapshot digest was first stored.
    pub created_at: String,
}

impl From<domain::TextSnapshot> for TextSnapshot {
    fn from(snap: domain::TextSnapshot) -> Self {
        Self {
            snapshot_id: snap.snapshot_id.as_str().to_owned(),
            content: snap.content.into_string(),
            word_count: snap.word_count,
            byte_length: snap.byte_length,
            created_at: snap.created_at,
        }
    }
}

/// Read an immutable text snapshot verbatim by its 64-character SHA-256 digest.
#[utoipa::path(
    get,
    path = "/snapshots/{snapshotId}",
    operation_id = "getSnapshot",
    tag = "snapshots",
    params(("snapshotId" = String, Path, description = "64-character lowercase SHA-256 snapshot digest.")),
    responses(
        (status = 200, description = "The immutable text snapshot.", body = TextSnapshot),
        (
            status = 404,
            description = "No snapshot has the identifier.",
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
pub(crate) async fn get_snapshot(
    State(agent_store): State<AgentStoreHandle>,
    Path(snapshot_id): Path<String>,
) -> Result<Json<TextSnapshot>, Problem> {
    let id = SnapshotId::parse(&snapshot_id).map_err(|_| Problem::from(StoreError::NotFound))?;
    let snap = agent_store.get_snapshot(&id).await?;
    Ok(Json(snap.into()))
}
