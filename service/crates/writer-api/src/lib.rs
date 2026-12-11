//! HTTP routes, transport types, problem responses, and the OpenAPI contract
//! for the Writer service.
//!
//! The served router and the contract come from one `OpenApiRouter`
//! registration, so every served route is documented.

mod ab;
mod activity;
mod artifacts;
mod commits;
mod documents;
mod extract;
mod folders;
mod health;
mod pair_writer;
mod problem;
mod progress;
mod reviews;
mod snapshots;
mod threads;
mod workspace;

use std::any::Any;
use std::sync::Arc;

use axum::Router;
use axum::extract::{DefaultBodyLimit, FromRef};
use axum::response::{IntoResponse, Response};
use tower_http::catch_panic::CatchPanicLayer;
use utoipa::OpenApi;
use utoipa_axum::router::{OpenApiRouter, UtoipaMethodRouterExt};
use utoipa_axum::routes;
use writer_agent_contract::AgentServices;
use writer_storage::{AgentStore, NoopSnapshotTracker, SnapshotTracker, WorkspaceStore};

pub use ab::{
    AbMatchupStatsView, AbStatsExport, AbStatsExportKind, AbTrial, AbTrialChangedEvent,
    AbTrialCostEstimate, AbTrialEndedReason, AbTrialMode, AbTrialVariation, AbVariantInfo,
    AbVariantStatsView, AvailablePrompt, FindingImplicitOutcome, FindingOutcomeStatsView,
    ModePromptSetting, PairWriterAbStatsResponse, PairWriterAbTrialResponse,
    PairWriterPromptSettings, PairWriterPromptsResponse, PromptMode, PromptSource,
    PromptsChangedEvent, ReplacePairWriterAbTrialRequest, ReplacePairWriterPromptsRequest,
    SuggestionOutcome, SuggestionOutcomeStatsView,
};

pub use activity::{ActivityRecordResult, CreateActivityRecordRequest, DailyActivity};
pub use artifacts::{
    ArtifactCitation, ArtifactEntry, ArtifactKind, ArtifactList, ArtifactProvenance,
    DocumentSettlement, OpenThreadStatus, ReplaceArtifactOverrideRequest,
};
pub use commits::{
    Commit, CommitDelta, CommitDocument, CommitKind, CommitList, CommitRestoreResult, CommitTree,
    CreateCommitRequest, CreateCommitRestoreRequest, SnapshotError,
};
pub use documents::{Document, DocumentContent};
pub use folders::Folder;
pub use health::{Health, HealthStatus};
pub use pair_writer::{
    ArtifactsUpdatedEvent, AvailableModel, ChatContextDocument, ChatReadSource, ChatReplyDelta,
    ChatReplyMetrics, ChatSelectionInput, ChatSourceKind, CloudConsentChangedEvent,
    CloudConsentDisclosure, CloudModelTier, CloudPricingInfo, FindingsUpdatedEvent,
    MeasuredModelInfo, ModeModelSetting, ModeReadiness, ModelLocality, ModelsChangedEvent,
    PairWriterCloudConsentResponse, PairWriterIssue, PairWriterModelSettings,
    PairWriterModelsResponse, PairWriterModes, PairWriterPauseStatus, PairWriterRuntimes,
    PairWriterStatus, PauseChangedEvent, PowerChangedEvent, PowerPolicy, PowerPolicyStatus,
    PowerSource, ReadingScope, ReplacePairWriterCloudConsentRequest,
    ReplacePairWriterModelsRequest, ReplacePairWriterPauseRequest, ReviewAbReadyEvent,
    RuntimeReadiness, RuntimeStatus, ThreadActivityEvent,
};
pub use problem::{Problem, ProblemCode, ProblemFieldError};
pub use progress::{ItemStats, ProgressBucket, ProgressGroupBy, ProgressReport, ProgressTotals};
pub use reviews::{
    BackgroundAgent, BlindReviewFinding, BlindReviewPassage, BlockKind,
    CreateDocumentDismissalRequest, CreateDocumentReviewRequest, Dismissal, DismissalList,
    DocumentFindings, DocumentReviewAbChoiceResponse, DocumentReviewPassage, Finding,
    FindingPassage, LiveFindingAnchor, PendingReviewAbComparison,
    PendingReviewAbComparisonResponse, PersistedFindingCategory, ReaderReaction,
    ReplaceDocumentReviewAbChoiceRequest, ReplaceFindingOutcomeRequest, ReviewDoneEvent,
    ReviewDoneStatus, ReviewFindingEvent,
};
pub use snapshots::TextSnapshot;
pub use threads::{
    AbChoice, AbOutcome, AbSlot, AbTurnDeltaEvent, AuditOutcome, AuditRecord, CreateThreadRequest,
    CreateThreadTurnRequest, PendingAbComparison, PendingAbComparisonResponse, PinnedFinding,
    PinnedFindingInput, PinnedPassage, PinnedPassageInput, ReadSource, ReadSourceKind,
    ReplaceThreadReadRequest, ReplaceThreadTurnChoiceRequest,
    ReplaceThreadTurnSuggestionOutcomeRequest, Thread, ThreadAudit, ThreadExport,
    ThreadExportFormat, ThreadList, ThreadTurnChoiceResponse, TriggerKind, Turn, TurnAddedDocument,
    TurnAudit, TurnDocumentInput, TurnDoneEvent, TurnInitiator, TurnList, TurnSelection,
    TurnStartedEvent, TurnStatus, WhatItRead,
};
pub use workspace::{ItemKind, Store, Workspace, WorkspaceItem};

/// The agent storage every conversation and snapshot handler reaches through router state.
pub type AgentStoreHandle = Arc<dyn AgentStore>;

/// The automatic snapshot tracker every workspace mutation and commit handler
/// reaches through router state.
pub type SnapshotTrackerHandle = Arc<dyn SnapshotTracker>;

/// The request body limit of operations that carry document content: 1 MiB
/// of content escaped at up to six bytes per character, plus the other
/// fields, as ADR 0005 sets. Other operations keep axum's 2 MiB default.
const CONTENT_BODY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone)]
struct AppState {
    store: Store,
    agent_store: AgentStoreHandle,
    agent: AgentServices,
    snapshots: SnapshotTrackerHandle,
}

impl FromRef<AppState> for Store {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.store)
    }
}

impl FromRef<AppState> for AgentStoreHandle {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.agent_store)
    }
}

impl FromRef<AppState> for AgentServices {
    fn from_ref(state: &AppState) -> Self {
        state.agent.clone()
    }
}

impl FromRef<AppState> for SnapshotTrackerHandle {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.snapshots)
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Writer API",
        description = "HTTP API of the Writer service, the contract of record for its clients."
    ),
    tags(
        (name = "health", description = "Whether the service can serve requests"),
        (name = "workspace", description = "The whole tree of folders and documents"),
        (name = "folders", description = "Folders, which hold folders and documents"),
        (name = "documents", description = "Documents and their Markdown content"),
        (name = "commits", description = "Workspace version history, explicit commits, snapshots, and restores"),
        (name = "progress", description = "Writing progress over time for the workspace, folders, and documents"),
        (name = "activity", description = "Live writing activity reporting and daily summaries"),
        (name = "pair-writer", description = "Pair-writer readiness, pause control, and workspace events"),
        (name = "findings", description = "Background review finding audits and lifecycle"),
        (name = "artifacts", description = "Book-scoped living artifacts, writer overrides, and suppressions"),
        (name = "threads", description = "Persisted pair-writer conversation threads, turns, audit records, and exports"),
        (name = "snapshots", description = "Immutable content-addressed text snapshots read by turns and findings")
    ),
    components(schemas(
        ChatReplyDelta,
        ChatReplyMetrics,
        ChatReadSource,
        ChatSourceKind,
        ReadingScope,
        TurnStartedEvent,
        TurnDoneEvent,
        ReadSource,
        ReadSourceKind,
        WhatItRead,
        TriggerKind,
        AuditRecord,
        AuditOutcome,
        ReviewFindingEvent,
        ReviewDoneEvent,
        ReviewDoneStatus,
        LiveFindingAnchor,
        FindingsUpdatedEvent,
        ReviewAbReadyEvent,
        BlindReviewPassage,
        BlindReviewFinding,
        PendingReviewAbComparison,
        ArtifactsUpdatedEvent,
        PauseChangedEvent,
        PowerChangedEvent,
        ThreadActivityEvent,
        ModelsChangedEvent,
        PromptsChangedEvent,
        AbTrialChangedEvent,
        CloudConsentChangedEvent,
        AbTurnDeltaEvent,
        AbSlot,
        PendingAbComparison
    ))
)]
struct ApiDoc;

fn v1() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(health::get_health))
        .routes(routes!(workspace::get_workspace))
        .routes(routes!(folders::create_folder))
        .routes(routes!(folders::get_folder, folders::delete_folder))
        .routes(routes!(folders::replace_folder_title))
        .routes(routes!(folders::replace_folder_position))
        .routes(
            routes!(documents::create_document).layer(DefaultBodyLimit::max(CONTENT_BODY_LIMIT)),
        )
        .routes(routes!(documents::get_document, documents::delete_document))
        .routes(
            routes!(
                documents::get_document_content,
                documents::replace_document_content
            )
            .layer(DefaultBodyLimit::max(CONTENT_BODY_LIMIT)),
        )
        .routes(routes!(documents::replace_document_title))
        .routes(routes!(documents::replace_document_language))
        .routes(routes!(documents::replace_document_position))
        .routes(routes!(commits::list_commits, commits::create_commit))
        .routes(routes!(commits::get_commit))
        .routes(routes!(commits::get_commit_tree))
        .routes(routes!(commits::get_commit_document))
        .routes(routes!(commits::create_commit_restore))
        .routes(routes!(progress::get_progress))
        .routes(routes!(activity::get_daily_activity))
        .routes(routes!(activity::create_activity_record))
        .routes(
            routes!(reviews::create_document_review)
                .layer(DefaultBodyLimit::max(CONTENT_BODY_LIMIT)),
        )
        .routes(routes!(reviews::list_document_findings))
        .routes(routes!(reviews::get_document_pending_review_comparison))
        .routes(routes!(reviews::replace_document_review_ab_choice))
        .routes(routes!(
            reviews::list_document_dismissals,
            reviews::create_document_dismissal
        ))
        .routes(routes!(reviews::delete_document_dismissal))
        .routes(routes!(reviews::get_finding_audit))
        .routes(routes!(reviews::replace_finding_outcome))
        .routes(routes!(reviews::delete_finding))
        .routes(routes!(artifacts::create_document_settlement))
        .routes(routes!(artifacts::list_artifacts))
        .routes(routes!(
            artifacts::replace_artifact_override,
            artifacts::delete_artifact_override
        ))
        .routes(routes!(artifacts::delete_artifact_entry))
        .routes(routes!(pair_writer::get_pair_writer))
        .routes(routes!(
            pair_writer::list_pair_writer_models,
            pair_writer::replace_pair_writer_models
        ))
        .routes(routes!(
            pair_writer::get_pair_writer_cloud_consent,
            pair_writer::replace_pair_writer_cloud_consent
        ))
        .routes(routes!(
            ab::list_pair_writer_prompts,
            ab::replace_pair_writer_prompts
        ))
        .routes(routes!(
            ab::get_pair_writer_ab_trial,
            ab::replace_pair_writer_ab_trial,
            ab::delete_pair_writer_ab_trial
        ))
        .routes(routes!(ab::get_pair_writer_ab_stats))
        .routes(routes!(ab::export_pair_writer_ab_stats))
        .routes(routes!(pair_writer::replace_pair_writer_pause))
        .routes(routes!(pair_writer::get_pair_writer_events))
        .routes(routes!(threads::list_threads, threads::create_thread))
        .routes(routes!(threads::get_thread, threads::delete_thread))
        .routes(
            routes!(threads::list_thread_turns, threads::create_thread_turn)
                .layer(DefaultBodyLimit::max(CONTENT_BODY_LIMIT)),
        )
        .routes(routes!(threads::get_thread_pending_comparison))
        .routes(routes!(threads::replace_thread_turn_choice))
        .routes(routes!(threads::replace_thread_turn_suggestion_outcome))
        .routes(routes!(threads::delete_thread_stream))
        .routes(routes!(threads::replace_thread_read))
        .routes(routes!(threads::get_thread_audit))
        .routes(routes!(threads::get_thread_export))
        .routes(routes!(snapshots::get_snapshot))
}

fn parts() -> (Router<AppState>, utoipa::openapi::OpenApi) {
    let mut doc = ApiDoc::openapi();
    // utoipa fills an empty license from the unset Cargo `license` field.
    doc.info.license = None;
    OpenApiRouter::with_openapi(doc)
        .nest("/api/v1", v1())
        .split_for_parts()
}

/// Routes that match no path, or no method on a matched path, and handlers
/// that panic, all answer with problem details.
fn with_problem_fallbacks(router: Router) -> Router {
    router
        .fallback(|| async { Problem::not_found() })
        .method_not_allowed_fallback(|| async { Problem::method_not_allowed() })
        .layer(CatchPanicLayer::custom(panic_response))
}

fn panic_response(_panic: Box<dyn Any + Send + 'static>) -> Response {
    tracing::error!("request handler panicked");
    Problem::internal_error().into_response()
}

/// The router the service serves with null-object [`AgentServices::unconfigured`]
/// (no pair-writer provider, artifact merging, acted-finding detection, or
/// prompt catalog) and a no-op snapshot tracker, reading and writing workspace
/// and agent state in `store`. Callers that need unconfigured coordinator
/// behavior matching `WRITER_PAIR_WRITER=none` should use [`router_with_agent`].
pub fn router<S: WorkspaceStore + AgentStore + 'static>(store: Arc<S>) -> Router {
    let workspace_store: Store = store.clone();
    let agent_store: AgentStoreHandle = store;
    router_with_agent(workspace_store, agent_store, AgentServices::unconfigured())
}

/// The router the service serves, reading and writing workspace items in
/// `store`, agent state in `agent_store`, and answering pair-writer turns with
/// `agent` and a no-op snapshot tracker.
pub fn router_with_agent(
    store: Store,
    agent_store: AgentStoreHandle,
    agent: AgentServices,
) -> Router {
    router_with_agent_and_snapshots(store, agent_store, agent, Arc::new(NoopSnapshotTracker))
}

/// The router the service serves with externally managed [`AgentServices`] and
/// [`SnapshotTracker`] for timer-driven and shutdown automatic snapshots.
pub fn router_with_agent_and_snapshots(
    store: Store,
    agent_store: AgentStoreHandle,
    agent: AgentServices,
    snapshots: SnapshotTrackerHandle,
) -> Router {
    with_problem_fallbacks(parts().0.with_state(AppState {
        store,
        agent_store,
        agent,
        snapshots,
    }))
}

/// The OpenAPI document describing [`router`].
pub fn openapi() -> utoipa::openapi::OpenApi {
    parts().1
}

/// The contract as committed at `service/openapi.json`: pretty-printed JSON
/// ending in a newline.
pub fn openapi_json() -> String {
    let mut json = openapi()
        .to_pretty_json()
        .expect("the OpenAPI document serializes to JSON");
    json.push('\n');
    json
}

#[cfg(test)]
mod tests;
