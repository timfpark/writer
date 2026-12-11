//! Book-scoped living artifacts (`Story notes` and `Timeline`) endpoints and
//! chapter-settled notification route (ADR 0011, ADR 0013, and ADR 0014).
//!
//! No manuscript text, entity key, quote, or override content is ever logged or
//! placed in an error response or URL path.

use std::collections::{BTreeMap, BTreeSet};

use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_agent_contract::AgentServices;
use writer_domain::{
    self as domain, ArtifactEntryId, ArtifactOverride, ArtifactSuppression, ItemId, ItemKind,
    MAX_TITLE_CHARS, SuppressedCitation, book_root_map,
};
use writer_storage::{StoreError, quote_sha256_of};

use crate::AgentStoreHandle;
use crate::extract::{Json, Path, Query};
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};
use crate::workspace::{Store, path_id};

const MAX_OVERRIDE_FIELDS: usize = 32;
const MAX_FIELD_KEY_BYTES: usize = 64;
const MAX_FIELD_VALUE_BYTES: usize = 16 * 1024;

// --- Transport types (ADR 0004 & ADR 0014) ---

/// Living-artifact kind across Wave 1 and ADR 0011's nonfiction seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactKind {
    StoryNotes,
    Timeline,
    ReverseOutline,
    OpenThreads,
    Terminology,
    ConceptOrder,
}

impl From<domain::ArtifactKind> for ArtifactKind {
    fn from(k: domain::ArtifactKind) -> Self {
        match k {
            domain::ArtifactKind::StoryNotes => Self::StoryNotes,
            domain::ArtifactKind::Timeline => Self::Timeline,
            domain::ArtifactKind::ReverseOutline => Self::ReverseOutline,
            domain::ArtifactKind::OpenThreads => Self::OpenThreads,
            domain::ArtifactKind::Terminology => Self::Terminology,
            domain::ArtifactKind::ConceptOrder => Self::ConceptOrder,
        }
    }
}

impl From<ArtifactKind> for domain::ArtifactKind {
    fn from(k: ArtifactKind) -> Self {
        match k {
            ArtifactKind::StoryNotes => Self::StoryNotes,
            ArtifactKind::Timeline => Self::Timeline,
            ArtifactKind::ReverseOutline => Self::ReverseOutline,
            ArtifactKind::OpenThreads => Self::OpenThreads,
            ArtifactKind::Terminology => Self::Terminology,
            ArtifactKind::ConceptOrder => Self::ConceptOrder,
        }
    }
}

/// Ownership and conflict provenance of a living-artifact entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactProvenance {
    Extracted,
    EditedByYou,
    Conflict,
}

impl From<domain::ArtifactProvenance> for ArtifactProvenance {
    fn from(p: domain::ArtifactProvenance) -> Self {
        match p {
            domain::ArtifactProvenance::Extracted => Self::Extracted,
            domain::ArtifactProvenance::EditedByYou => Self::EditedByYou,
            domain::ArtifactProvenance::Conflict => Self::Conflict,
        }
    }
}

/// Status of an `openThreads` living-artifact entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum OpenThreadStatus {
    Open,
    Resolved,
    IntentionallyOpen,
}

impl From<domain::OpenThreadStatus> for OpenThreadStatus {
    fn from(s: domain::OpenThreadStatus) -> Self {
        match s {
            domain::OpenThreadStatus::Open => Self::Open,
            domain::OpenThreadStatus::Resolved => Self::Resolved,
            domain::OpenThreadStatus::IntentionallyOpen => Self::IntentionallyOpen,
        }
    }
}

/// One verbatim passage citation supporting a living-artifact entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactCitation {
    pub document_id: String,
    pub content_hash: String,
    pub quote: String,
}

impl From<domain::ArtifactCitation> for ArtifactCitation {
    fn from(c: domain::ArtifactCitation) -> Self {
        Self {
            document_id: c.document_id.to_string(),
            content_hash: c.content_hash,
            quote: c.quote,
        }
    }
}

/// One merged living-artifact entry returned by `GET /api/v1/artifacts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactEntry {
    /// Opaque 64-character lowercase SHA-256 entry identifier.
    pub entry_id: String,
    /// Top-level folder or document UUID scoping this book artifact.
    pub book_root_id: String,
    pub artifact_kind: ArtifactKind,
    pub category: String,
    pub title: String,
    pub fields: BTreeMap<String, String>,
    pub provenance: ArtifactProvenance,
    pub stale: bool,
    pub citations: Vec<ArtifactCitation>,
    #[schema(required = true)]
    pub thread_state: Option<OpenThreadStatus>,
}

impl From<domain::ArtifactEntry> for ArtifactEntry {
    fn from(e: domain::ArtifactEntry) -> Self {
        Self {
            entry_id: e.entry_id.to_string(),
            book_root_id: e.book_root_id.to_string(),
            artifact_kind: e.artifact_kind.into(),
            category: e.category,
            title: e.title,
            fields: e.fields,
            provenance: e.provenance.into(),
            stale: e.stale,
            citations: e.citations.into_iter().map(Into::into).collect(),
            thread_state: e.thread_state.map(Into::into),
        }
    }
}

/// Collection of merged living-artifact entries returned by `GET /api/v1/artifacts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactList {
    pub items: Vec<ArtifactEntry>,
}

/// Request body for `PUT /api/v1/artifacts/{entryId}/override` (`Save` -> `Edited by you`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceArtifactOverrideRequest {
    /// Updated display title (1 to 200 characters).
    pub title: String,
    /// Structured field map replacing the extracted fields for this entry.
    pub fields: BTreeMap<String, String>,
}

/// Response returned by `POST /api/v1/documents/{documentId}/settlements`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSettlement {
    pub document_id: String,
    pub queued: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ListArtifactsQuery {
    #[serde(default)]
    pub book_root_id: Option<String>,
    #[serde(default)]
    pub kind: Option<ArtifactKind>,
}

fn path_entry_id(value: &str) -> Result<ArtifactEntryId, Problem> {
    ArtifactEntryId::parse(value).map_err(|_| Problem::from(StoreError::NotFound))
}

// --- Handlers ---

/// List merged book-scoped living artifacts (`Story notes` and `Timeline`)
/// without invoking a model.
#[utoipa::path(
    get,
    path = "/artifacts",
    operation_id = "listArtifacts",
    tag = "artifacts",
    params(
        ("bookRootId" = Option<String>, Query, nullable = false, description = "Optional top-level folder or document UUID scoping one book; omit for a workspace overview."),
        ("kind" = Option<ArtifactKind>, Query, nullable = false, description = "Optional artifact kind filter (`storyNotes`, `timeline`, etc.).")
    ),
    responses(
        (status = 200, description = "Merged living-artifact entries.", body = ArtifactList),
        (
            status = 400,
            description = "A query parameter is invalid.",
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
pub(crate) async fn list_artifacts(
    State(store): State<Store>,
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<AgentServices>,
    Query(query): Query<ListArtifactsQuery>,
) -> Result<Json<ArtifactList>, Problem> {
    let kind: Option<domain::ArtifactKind> = query.kind.map(Into::into);
    let items = store.workspace().await?;
    let book_roots: Vec<ItemId> = match query.book_root_id.as_deref() {
        Some(raw) => {
            let id = ItemId::parse(raw).map_err(|_| {
                Problem::new(
                    ProblemCode::MalformedRequest,
                    "The bookRootId parameter is invalid.",
                )
            })?;
            vec![id]
        }
        None => {
            // Workspace overview ordered by top-level workspace tree order.
            let mut ordered: Vec<ItemId> = Vec::new();
            let mut seen = BTreeSet::new();
            for root in book_root_map(&items).into_values() {
                if seen.insert(root.clone()) {
                    ordered.push(root);
                }
            }
            for stored in agent_store.list_artifact_book_roots().await? {
                if seen.insert(stored.clone()) {
                    ordered.push(stored);
                }
            }
            ordered
        }
    };

    let mut merged = Vec::new();
    for book_root_id in book_roots {
        let book_entries = agent
            .reviews
            .load_book_artifacts(items.clone(), book_root_id, kind)
            .await?;
        merged.extend(book_entries.into_iter().map(Into::into));
    }

    Ok(Json(ArtifactList { items: merged }))
}

/// Save an authoritative writer override (`Edited by you`) on a living-artifact
/// entry and immediately trigger downstream continuity re-evaluation.
#[utoipa::path(
    put,
    path = "/artifacts/{entryId}/override",
    operation_id = "replaceArtifactOverride",
    tag = "artifacts",
    params(("entryId" = String, Path, description = "Opaque 64-character SHA-256 living-artifact entry identifier.")),
    request_body = ReplaceArtifactOverrideRequest,
    responses(
        (status = 200, description = "Saved the writer override and scheduled downstream re-evaluation.", body = ArtifactEntry),
        (
            status = 404,
            description = "No living-artifact entry has the identifier.",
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
pub(crate) async fn replace_artifact_override(
    State(store): State<Store>,
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<AgentServices>,
    Path(entry_id): Path<String>,
    Json(body): Json<ReplaceArtifactOverrideRequest>,
) -> Result<Json<ArtifactEntry>, Problem> {
    let entry_id = path_entry_id(&entry_id)?;
    let mut errors = Vec::new();
    let trimmed_title = body.title.trim();
    if trimmed_title.is_empty()
        || trimmed_title.chars().count() > MAX_TITLE_CHARS
        || trimmed_title.chars().any(char::is_control)
    {
        errors.push(ProblemFieldError {
            pointer: "/title".to_owned(),
            detail: "Must be 1 to 200 non-control characters.".to_owned(),
        });
    }
    if body.fields.is_empty() || body.fields.len() > MAX_OVERRIDE_FIELDS {
        errors.push(ProblemFieldError {
            pointer: "/fields".to_owned(),
            detail: "Must contain between 1 and 32 fields.".to_owned(),
        });
    }
    for (k, v) in &body.fields {
        if k.trim().is_empty()
            || k.len() > MAX_FIELD_KEY_BYTES
            || k.contains('\0')
            || v.len() > MAX_FIELD_VALUE_BYTES
            || v.contains('\0')
        {
            errors.push(ProblemFieldError {
                pointer: "/fields".to_owned(),
                detail: "Field keys and values must be valid non-NUL strings within size limits."
                    .to_owned(),
            });
            break;
        }
    }
    if !errors.is_empty() {
        return Err(Problem::validation_failed(errors));
    }

    let entry_ref = agent_store.resolve_artifact_entry(&entry_id).await?;
    agent_store
        .replace_artifact_override(ArtifactOverride {
            entry_id: entry_ref.entry_id.clone(),
            book_root_id: entry_ref.book_root_id.clone(),
            artifact_kind: entry_ref.artifact_kind,
            entry_key: entry_ref.entry_key.clone(),
            title: trimmed_title.to_owned(),
            fields: body.fields,
            edited_at: String::new(),
        })
        .await?;

    let items = store.workspace().await?;
    let merged = agent
        .reviews
        .load_book_artifacts(
            items,
            entry_ref.book_root_id.clone(),
            Some(entry_ref.artifact_kind),
        )
        .await?;

    let updated = merged
        .into_iter()
        .find(|e| e.entry_id == entry_ref.entry_id)
        .ok_or(StoreError::NotFound)?;

    let cited_docs: Vec<ItemId> = updated
        .citations
        .iter()
        .map(|c| c.document_id.clone())
        .collect();

    agent
        .reviews
        .notify_artifacts_updated(entry_ref.book_root_id.clone());
    agent
        .reviews
        .reevaluate_book_continuity(entry_ref.book_root_id, cited_docs)
        .await;

    Ok(Json(updated.into()))
}

/// Revert a writer override (`Revert to extracted`), restoring the extracted
/// entry and immediately triggering downstream continuity re-evaluation.
#[utoipa::path(
    delete,
    path = "/artifacts/{entryId}/override",
    operation_id = "deleteArtifactOverride",
    tag = "artifacts",
    params(("entryId" = String, Path, description = "Opaque 64-character SHA-256 living-artifact entry identifier.")),
    responses(
        (status = 204, description = "Removed the writer override and scheduled downstream re-evaluation."),
        (
            status = 404,
            description = "No writer override exists for the entry identifier.",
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
pub(crate) async fn delete_artifact_override(
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<AgentServices>,
    Path(entry_id): Path<String>,
) -> Result<StatusCode, Problem> {
    let entry_id = path_entry_id(&entry_id)?;
    let entry_ref = agent_store.resolve_artifact_entry(&entry_id).await?;
    agent_store.delete_artifact_override(&entry_id).await?;
    agent
        .reviews
        .notify_artifacts_updated(entry_ref.book_root_id.clone());
    agent
        .reviews
        .reevaluate_book_continuity(entry_ref.book_root_id, Vec::new())
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Delete a living-artifact entry, recording a passage-anchored suppression so
/// unrelated edits do not resurrect it, and re-evaluate continuity.
#[utoipa::path(
    delete,
    path = "/artifacts/{entryId}",
    operation_id = "deleteArtifactEntry",
    tag = "artifacts",
    params(("entryId" = String, Path, description = "Opaque 64-character SHA-256 living-artifact entry identifier.")),
    responses(
        (status = 204, description = "Suppressed the living-artifact entry and scheduled downstream re-evaluation."),
        (
            status = 404,
            description = "No living-artifact entry has the identifier.",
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
pub(crate) async fn delete_artifact_entry(
    State(store): State<Store>,
    State(agent_store): State<AgentStoreHandle>,
    State(agent): State<AgentServices>,
    Path(entry_id): Path<String>,
) -> Result<StatusCode, Problem> {
    let entry_id = path_entry_id(&entry_id)?;
    let entry_ref = agent_store.resolve_artifact_entry(&entry_id).await?;

    // Collect all citing passages across the book's current merged entry so suppression
    // is keyed strictly to citing passage hashes and verbatim quotes (ADR 0014).
    let items = store.workspace().await?;
    let merged = agent
        .reviews
        .load_book_artifacts(
            items,
            entry_ref.book_root_id.clone(),
            Some(entry_ref.artifact_kind),
        )
        .await?;
    let current = merged
        .into_iter()
        .find(|e| e.entry_id == entry_ref.entry_id)
        .ok_or(StoreError::NotFound)?;

    let suppressed_citations: Vec<SuppressedCitation> = current
        .citations
        .iter()
        .map(|c| SuppressedCitation {
            document_id: c.document_id.clone(),
            content_hash: c.content_hash.clone(),
            quote_sha256: quote_sha256_of(&c.quote),
            quote: c.quote.clone(),
        })
        .collect();
    let cited_docs: Vec<ItemId> = current
        .citations
        .iter()
        .map(|c| c.document_id.clone())
        .collect();

    agent_store
        .suppress_artifact_entry(ArtifactSuppression {
            entry_id: entry_ref.entry_id,
            book_root_id: entry_ref.book_root_id.clone(),
            artifact_kind: entry_ref.artifact_kind,
            entry_key: entry_ref.entry_key,
            suppressed_citations,
            deleted_at: String::new(),
        })
        .await?;

    agent
        .reviews
        .notify_artifacts_updated(entry_ref.book_root_id.clone());
    agent
        .reviews
        .reevaluate_book_continuity(entry_ref.book_root_id, cited_docs)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Notify the service that a chapter has settled (for example on document
/// switch), enqueuing Story notes, Timeline, and Continuity updates when the
/// document passes quietness gates and power policy allows.
#[utoipa::path(
    post,
    path = "/documents/{documentId}/settlements",
    operation_id = "createDocumentSettlement",
    tag = "documents",
    params(("documentId" = String, Path, description = "The settled document's identifier.")),
    responses(
        (status = 200, description = "Recorded the chapter-settled trigger.", body = DocumentSettlement),
        (
            status = 403,
            description = "Cloud model consent is absent, stale, or withdrawn.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 404,
            description = "No document has the identifier.",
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
pub(crate) async fn create_document_settlement(
    State(store): State<Store>,
    State(agent): State<AgentServices>,
    Path(document_id): Path<String>,
) -> Result<Json<DocumentSettlement>, Problem> {
    let id = path_id(&document_id)?;
    // Verify the document exists.
    let _ = store.item(id.clone(), ItemKind::Document).await?;
    agent.reviews.check_settlement_consent()?;
    agent.reviews.notify_chapter_settled(id.clone());
    Ok(Json(DocumentSettlement {
        document_id: id.to_string(),
        queued: true,
    }))
}
