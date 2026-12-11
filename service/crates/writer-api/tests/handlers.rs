//! Contract-fake unit tests for `writer-api` HTTP handlers, transport DTO
//! mapping, SSE framing, and RFC 9457 `Problem` responses.
//!
//! Uses only `writer-storage`'s `test-support` fakes, `NoopSnapshotTracker` /
//! a fake `SnapshotTracker`, and `writer-agent-contract` fakes and stubs, with
//! zero concrete storage, agent, provider, or snapshot implementations.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tower::ServiceExt;
use writer_agent_contract::{
    AbTrialConfigureError, AbTrialConfigureRequest, AbTrialService, AgentFuture, AgentServiceError,
    AgentServices, ConversationEngine, CoordinatorError, DocumentReviewDoneStatus,
    DocumentReviewEvent, DocumentReviewStream, LiveFindingAnchor, LiveReviewFinding, ModelMode,
    ModelSettings, ModelSettingsUpdate, ModelUpdateError, PairWriterAbTrialSnapshot,
    PairWriterModelsSnapshot, PairWriterPromptsSnapshot, PairWriterRuntime, PairWriterStatus,
    PauseState, PendingAbComparison, PendingReviewAbComparison, PowerPolicyStatus, PromptMode,
    PromptSettingsUpdate, PromptUpdateError, RawPowerReading, ReplyError, ReplyErrorKind,
    ReviewAbChoiceResolution, ReviewEngine, StartDocumentReviewRequest, StartThreadTurnRequest,
    ThreadTurnEvent, ThreadTurnStarted, ThreadTurnStream, UnconfiguredAgentServices,
    WorkspaceAgentEvent, WorkspaceEventStream,
};
use writer_domain::{
    AbTrialMode, ArtifactCitation, ArtifactEntry, ArtifactEntryId, ArtifactKind,
    ArtifactProvenance, ArtifactSlice, AuditOutcome, AuditRecord, BackgroundAgent, BlockKind,
    Conflict, Finding, FindingCategory, FindingId, FindingPassage, ItemId, Language, Markdown,
    NewThread, ReadSource as DomainReadSource, ReadSourceKind as DomainReadSourceKind,
    SnapshotError, SnapshotErrorCode, SnapshotId, ThreadId, Title, TriggerKind, Turn, TurnId,
    TurnInitiator, TurnStatus, WhatItRead, WorkspaceItem,
};
use writer_storage::test_support::{FakeAgentStore, FakeWorkspaceStore};
use writer_storage::{
    AgentStore, Cause, InternalError, NoopSnapshotTracker, Operation, SnapshotTracker, StoreError,
};

use writer_api::{
    AbSlot, AbTrialChangedEvent, AbTurnDeltaEvent, ArtifactEntry as ApiArtifactEntry, ArtifactList,
    ArtifactsUpdatedEvent, ChatReplyDelta, Commit, CommitRestoreResult, Document,
    FindingsUpdatedEvent, Folder, Health, HealthStatus, ModelsChangedEvent,
    PairWriterAbTrialResponse, PairWriterIssue, PairWriterModelsResponse,
    PairWriterPromptsResponse, PairWriterStatus as ApiPairWriterStatus, PauseChangedEvent,
    PendingAbComparison as ApiPendingAbComparison,
    PendingReviewAbComparison as ApiPendingReviewAbComparison, PowerChangedEvent, Problem,
    ProblemCode, PromptsChangedEvent, ReviewAbReadyEvent, ReviewDoneEvent, ReviewDoneStatus,
    ReviewFindingEvent, ThreadActivityEvent, TurnDoneEvent, TurnStartedEvent, Workspace,
};

const MARKER: &str = "SYNTHETIC-API-FAKE-MARKER-3c9e1a";

fn item_id(n: u16) -> ItemId {
    ItemId::parse(&format!("a1000000-0000-4000-8000-{n:012}")).unwrap()
}

fn thread_id(n: u16) -> ThreadId {
    ThreadId::parse(&format!("b1000000-0000-4000-8000-{n:012}")).unwrap()
}

fn turn_id(n: u16) -> TurnId {
    TurnId::parse(&format!("c1000000-0000-4000-8000-{n:012}")).unwrap()
}

fn finding_id(n: u16) -> FindingId {
    FindingId::parse(&format!("d1000000-0000-4000-8000-{n:012}")).unwrap()
}

fn snapshot_id(hex_char: char) -> SnapshotId {
    SnapshotId::parse(&hex_char.to_string().repeat(64)).unwrap()
}

fn entry_id(hex_char: char) -> ArtifactEntryId {
    ArtifactEntryId::parse(&hex_char.to_string().repeat(64)).unwrap()
}

async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Option<String>, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_owned());
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        content_type,
        location,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

fn decode_json<T: DeserializeOwned>(
    (status, content_type, _, body): &(StatusCode, Option<String>, Option<String>, String),
    expected: StatusCode,
) -> T {
    assert_eq!(*status, expected, "body: {body}");
    assert_eq!(content_type.as_deref(), Some("application/json"));
    serde_json::from_str(body).unwrap()
}

fn decode_problem(
    (status, content_type, _, body): &(StatusCode, Option<String>, Option<String>, String),
    expected: ProblemCode,
) -> Problem {
    assert_eq!(*status, expected.status(), "body: {body}");
    assert_eq!(content_type.as_deref(), Some("application/problem+json"));
    assert!(
        !body.contains(MARKER),
        "problem response must never echo marker: {body}"
    );
    let problem: Problem = serde_json::from_str(body).unwrap();
    assert_eq!(problem.code, expected);
    assert_eq!(problem.status, expected.status().as_u16());
    problem
}

fn parse_sse(body: &str) -> Vec<(String, String)> {
    let mut events = Vec::new();
    let mut current_event = String::new();
    let mut current_data = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            if !current_event.is_empty() || !current_data.is_empty() {
                events.push((
                    std::mem::take(&mut current_event),
                    std::mem::take(&mut current_data).join("\n"),
                ));
            }
            continue;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            current_event = ev.trim().to_owned();
        } else if let Some(data) = line.strip_prefix("data:") {
            current_data.push(data.trim().to_owned());
        }
    }
    if !current_event.is_empty() || !current_data.is_empty() {
        events.push((current_event, current_data.join("\n")));
    }
    events
}

// --- Contract fakes ---

#[derive(Default)]
struct FakeSnapshotTracker {
    mutations: AtomicUsize,
    commits: AtomicUsize,
    last_error: Mutex<Option<SnapshotError>>,
}

impl FakeSnapshotTracker {
    fn set_error(&self, error: Option<SnapshotError>) {
        *self.last_error.lock().unwrap() = error;
    }

    fn mutations(&self) -> usize {
        self.mutations.load(Ordering::SeqCst)
    }

    fn commits(&self) -> usize {
        self.commits.load(Ordering::SeqCst)
    }
}

impl SnapshotTracker for FakeSnapshotTracker {
    fn record_mutation(&self) {
        self.mutations.fetch_add(1, Ordering::SeqCst);
    }

    fn record_commit_succeeded(&self) {
        self.commits.fetch_add(1, Ordering::SeqCst);
        *self.last_error.lock().unwrap() = None;
    }

    fn last_error(&self) -> Option<SnapshotError> {
        self.last_error.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct FakeReviewEngine {
    saved_docs: Mutex<Vec<(ItemId, String, String)>>,
    moved_docs: Mutex<Vec<Vec<ItemId>>>,
    cancelled_docs: Mutex<Vec<Vec<ItemId>>>,
    artifacts_updated: Mutex<Vec<ItemId>>,
    reevaluated: Mutex<Vec<(ItemId, Vec<ItemId>)>>,
    merged_artifacts: Mutex<Vec<ArtifactEntry>>,
    review_events: Mutex<Vec<DocumentReviewEvent>>,
}

impl ReviewEngine for FakeReviewEngine {
    fn start_document_review(&self, _request: StartDocumentReviewRequest) -> DocumentReviewStream {
        let events = std::mem::take(&mut *self.review_events.lock().unwrap());
        let (tx, rx) = mpsc::channel(events.len().max(1));
        for event in events {
            tx.try_send(event).unwrap();
        }
        DocumentReviewStream::from_receiver(rx)
    }

    fn cancel_reviews_for_documents(&self, document_ids: &[ItemId]) -> AgentFuture<'_, ()> {
        self.cancelled_docs
            .lock()
            .unwrap()
            .push(document_ids.to_vec());
        Box::pin(async {})
    }

    fn notify_document_saved(
        &self,
        document_id: ItemId,
        revision: String,
        content: String,
    ) -> AgentFuture<'_, ()> {
        self.saved_docs
            .lock()
            .unwrap()
            .push((document_id, revision, content));
        Box::pin(async {})
    }

    fn notify_documents_moved(&self, document_ids: &[ItemId]) {
        self.moved_docs.lock().unwrap().push(document_ids.to_vec());
    }

    fn notify_chapter_settled(&self, _document_id: ItemId) {}

    fn reevaluate_book_continuity(
        &self,
        book_root_id: ItemId,
        cited_documents: Vec<ItemId>,
    ) -> AgentFuture<'_, ()> {
        self.reevaluated
            .lock()
            .unwrap()
            .push((book_root_id, cited_documents));
        Box::pin(async {})
    }

    fn notify_findings_updated(&self, _document_id: ItemId, _count: usize) {}

    fn notify_artifacts_updated(&self, book_root_id: ItemId) {
        self.artifacts_updated.lock().unwrap().push(book_root_id);
    }

    fn load_book_artifacts(
        &self,
        _items: Vec<WorkspaceItem>,
        book_root_id: ItemId,
        kind: Option<ArtifactKind>,
    ) -> AgentFuture<'_, Result<Vec<ArtifactEntry>, AgentServiceError>> {
        let entries: Vec<ArtifactEntry> = self
            .merged_artifacts
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.book_root_id == book_root_id && kind.is_none_or(|k| e.artifact_kind == k))
            .cloned()
            .collect();
        Box::pin(async move { Ok(entries) })
    }

    fn load_chat_living_artifacts(
        &self,
        _document_id: ItemId,
    ) -> AgentFuture<'_, Vec<writer_agent_contract::LivingArtifactInput>> {
        Box::pin(async { Vec::new() })
    }
}

struct FakeRuntime {
    scripted: bool,
    events: Mutex<Vec<WorkspaceAgentEvent>>,
    model_update_err: Mutex<Option<ModelUpdateError>>,
    prompt_update_err: Mutex<Option<PromptUpdateError>>,
    pause_err: Mutex<Option<AgentServiceError>>,
}

impl Default for FakeRuntime {
    fn default() -> Self {
        Self {
            scripted: false,
            events: Mutex::new(Vec::new()),
            model_update_err: Mutex::new(None),
            prompt_update_err: Mutex::new(None),
            pause_err: Mutex::new(None),
        }
    }
}

impl PairWriterRuntime for FakeRuntime {
    fn is_scripted(&self) -> bool {
        self.scripted
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        UnconfiguredAgentServices.status()
    }

    fn power_status(&self) -> AgentFuture<'_, PowerPolicyStatus> {
        UnconfiguredAgentServices.power_status()
    }

    fn pause_state(&self) -> PauseState {
        PauseState::default()
    }

    fn set_pause_state(
        &self,
        paused: bool,
        resume_anyway: bool,
    ) -> AgentFuture<'_, Result<(PauseState, PowerPolicyStatus), AgentServiceError>> {
        let err = self.pause_err.lock().unwrap().take();
        Box::pin(async move {
            if let Some(err) = err {
                return Err(err);
            }
            Ok((
                PauseState {
                    paused,
                    resume_anyway,
                },
                RawPowerReading::default().evaluate_policy(paused, resume_anyway, false),
            ))
        })
    }

    fn model_settings(&self) -> ModelSettings {
        ModelSettings::default()
    }

    fn models_snapshot(&self) -> AgentFuture<'_, PairWriterModelsSnapshot> {
        UnconfiguredAgentServices.models_snapshot()
    }

    fn update_models(
        &self,
        update: ModelSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterModelsSnapshot, ModelUpdateError>> {
        let err = self.model_update_err.lock().unwrap().take();
        Box::pin(async move {
            if let Some(err) = err {
                return Err(err);
            }
            UnconfiguredAgentServices.update_models(update).await
        })
    }

    fn prompts_snapshot(&self) -> PairWriterPromptsSnapshot {
        UnconfiguredAgentServices.prompts_snapshot()
    }

    fn update_prompts(
        &self,
        update: PromptSettingsUpdate,
    ) -> AgentFuture<'_, Result<PairWriterPromptsSnapshot, PromptUpdateError>> {
        let err = self.prompt_update_err.lock().unwrap().take();
        Box::pin(async move {
            if let Some(err) = err {
                return Err(err);
            }
            UnconfiguredAgentServices.update_prompts(update).await
        })
    }

    fn event_stream(&self) -> WorkspaceEventStream {
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        let (tx, rx) = mpsc::channel(events.len().max(1));
        for event in events {
            tx.try_send(event).unwrap();
        }
        WorkspaceEventStream::from_receiver(rx)
    }

    fn shutdown(&self) {}
}

#[derive(Default)]
struct FakeConversationEngine {
    next_error: Mutex<Option<CoordinatorError>>,
    events: Mutex<Vec<ThreadTurnEvent>>,
    last_request: Mutex<Option<StartThreadTurnRequest>>,
}

impl ConversationEngine for FakeConversationEngine {
    fn start_thread_turn(
        &self,
        request: StartThreadTurnRequest,
    ) -> AgentFuture<'_, Result<ThreadTurnStream, CoordinatorError>> {
        *self.last_request.lock().unwrap() = Some(request);
        let err = self.next_error.lock().unwrap().take();
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        Box::pin(async move {
            if let Some(err) = err {
                return Err(err);
            }
            let (tx, rx) = mpsc::channel(events.len().max(1));
            for event in events {
                tx.try_send(event).unwrap();
            }
            Ok(ThreadTurnStream::from_receiver(rx))
        })
    }

    fn stop_thread_stream(&self, _thread_id: &ThreadId) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn cancel_for_delete(&self, _thread_id: &ThreadId) -> AgentFuture<'_, ()> {
        Box::pin(async {})
    }

    fn notify_thread_activity(
        &self,
        _thread_id: ThreadId,
        _document_id: ItemId,
        _unread: bool,
        _status: TurnStatus,
    ) {
    }
}

#[derive(Default)]
struct FakeAbTrialService {
    configure_err: Mutex<Option<AbTrialConfigureError>>,
    end_err: Mutex<Option<AgentServiceError>>,
}

impl AbTrialService for FakeAbTrialService {
    fn ab_trial_snapshot(&self) -> AgentFuture<'_, PairWriterAbTrialSnapshot> {
        UnconfiguredAgentServices.ab_trial_snapshot()
    }

    fn configure_ab_trial(
        &self,
        request: AbTrialConfigureRequest,
    ) -> AgentFuture<'_, Result<PairWriterAbTrialSnapshot, AbTrialConfigureError>> {
        let err = self.configure_err.lock().unwrap().take();
        Box::pin(async move {
            if let Some(err) = err {
                return Err(err);
            }
            UnconfiguredAgentServices.configure_ab_trial(request).await
        })
    }

    fn end_ab_trial(&self) -> AgentFuture<'_, Result<(), AgentServiceError>> {
        let err = self.end_err.lock().unwrap().take();
        Box::pin(async move {
            if let Some(err) = err {
                return Err(err);
            }
            Ok(())
        })
    }

    fn pending_comparison(&self, _thread_id: &ThreadId) -> Option<PendingAbComparison> {
        None
    }

    fn cancel_pending_comparison(
        &self,
        _thread_id: &ThreadId,
    ) -> AgentFuture<'_, Result<bool, AgentServiceError>> {
        Box::pin(async { Ok(false) })
    }

    fn resolve_thread_turn_choice(
        &self,
        _thread_id: ThreadId,
        _turn_id: TurnId,
        _choice: writer_agent_contract::AbChoice,
    ) -> AgentFuture<'_, Result<writer_agent_contract::AbChoiceResolution, AgentServiceError>> {
        Box::pin(async { Err(AgentServiceError::NotFound) })
    }

    fn pending_review_comparison(
        &self,
        _document_id: &ItemId,
    ) -> Option<PendingReviewAbComparison> {
        None
    }

    fn cancel_pending_review_comparison(&self, _document_id: &ItemId) -> bool {
        false
    }

    fn resolve_document_review_choice(
        &self,
        _document_id: ItemId,
        _comparison_id: String,
        _choice: writer_agent_contract::AbChoice,
    ) -> AgentFuture<'_, Result<ReviewAbChoiceResolution, AgentServiceError>> {
        Box::pin(async { Err(AgentServiceError::NotFound) })
    }
}

// --- Tests ---

#[tokio::test]
async fn workspace_handlers_notify_snapshot_tracker_and_review_engine_fakes() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let tracker = Arc::new(FakeSnapshotTracker::default());
    let reviews = Arc::new(FakeReviewEngine::default());
    let router = writer_api::router_with_agent_and_snapshots(
        ws.clone(),
        agent_store,
        AgentServices::unconfigured().with_reviews(reviews.clone()),
        tracker.clone(),
    );

    let folder_id = item_id(1);
    let doc_id = item_id(2);

    // Creating a folder records a mutation (201 + Location); replay (200) does not.
    let res = send_json(
        &router,
        Method::POST,
        "/api/v1/folders",
        Some(json!({
            "folderId": folder_id.as_str(),
            "parentId": null,
            "beforeId": null,
            "title": "Part One"
        })),
    )
    .await;
    assert_eq!(
        res.2.as_deref(),
        Some(&*format!("/api/v1/folders/{folder_id}"))
    );
    let folder: Folder = decode_json(&res, StatusCode::CREATED);
    assert_eq!(folder.title, "Part One");
    assert_eq!(tracker.mutations(), 1);

    let replay = send_json(
        &router,
        Method::POST,
        "/api/v1/folders",
        Some(json!({
            "folderId": folder_id.as_str(),
            "parentId": null,
            "beforeId": null,
            "title": "Part One"
        })),
    )
    .await;
    let _: Folder = decode_json(&replay, StatusCode::OK);
    assert_eq!(
        tracker.mutations(),
        1,
        "idempotent replay must not record a mutation"
    );

    // Creating a document and replacing its content notifies both tracker and ReviewEngine.
    let doc_res = send_json(
        &router,
        Method::POST,
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id.as_str(),
            "parentId": folder_id.as_str(),
            "beforeId": null,
            "title": "Chapter One",
            "markdown": "Opening line.\n"
        })),
    )
    .await;
    let created_doc: Document = decode_json(&doc_res, StatusCode::CREATED);
    assert_eq!(tracker.mutations(), 2);

    let save_res = send_json(
        &router,
        Method::PUT,
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": "Revised opening line.\n",
            "baseRevision": created_doc.revision
        })),
    )
    .await;
    let saved_doc: Document = decode_json(&save_res, StatusCode::OK);
    assert_eq!(tracker.mutations(), 3);
    assert_eq!(
        *reviews.saved_docs.lock().unwrap(),
        vec![(
            doc_id.clone(),
            saved_doc.revision.clone(),
            "Revised opening line.\n".to_owned(),
        )]
    );

    // Workspace surfaces FakeSnapshotTracker::last_error() mapped to camelCase DTO.
    tracker.set_error(Some(SnapshotError {
        code: SnapshotErrorCode::UnreadableContent,
        at: "2026-12-10T10:00:00.000Z".to_owned(),
        item_ids: vec![doc_id.clone()],
    }));
    let ws_res = send_json(&router, Method::GET, "/api/v1/workspace", None).await;
    let ws_view: Workspace = decode_json(&ws_res, StatusCode::OK);
    let snap_err = ws_view
        .last_snapshot_error
        .expect("snapshot error surfaced");
    assert_eq!(snap_err.code, ProblemCode::UnreadableContent);
    assert_eq!(snap_err.item_ids, vec![doc_id.as_str().to_owned()]);

    // Explicit commit calls record_commit_succeeded() and clears lastSnapshotError.
    let commit_res = send_json(
        &router,
        Method::POST,
        "/api/v1/commits",
        Some(json!({ "message": "Checkpoint one" })),
    )
    .await;
    let commit: Commit = decode_json(&commit_res, StatusCode::CREATED);
    assert_eq!(
        commit_res.2.as_deref(),
        Some(&*format!("/api/v1/commits/{}", commit.id))
    );
    assert_eq!(tracker.commits(), 1);
    let ws_after: Workspace = decode_json(
        &send_json(&router, Method::GET, "/api/v1/workspace", None).await,
        StatusCode::OK,
    );
    assert_eq!(ws_after.last_snapshot_error, None);

    // Deleting a folder cancels reviews for all descendant documents and records a mutation.
    let del_res = send_json(
        &router,
        Method::DELETE,
        &format!("/api/v1/folders/{folder_id}"),
        None,
    )
    .await;
    assert_eq!(del_res.0, StatusCode::NO_CONTENT);
    assert_eq!(*reviews.cancelled_docs.lock().unwrap(), vec![vec![doc_id]]);
    assert_eq!(tracker.mutations(), 4);
}

#[tokio::test]
async fn rename_language_position_and_restore_handlers_notify_tracker_and_reviews() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let tracker = Arc::new(FakeSnapshotTracker::default());
    let reviews = Arc::new(FakeReviewEngine::default());
    let router = writer_api::router_with_agent_and_snapshots(
        ws,
        agent_store,
        AgentServices::unconfigured().with_reviews(reviews.clone()),
        tracker.clone(),
    );

    let book_a = item_id(10);
    let book_b = item_id(11);
    let subfolder = item_id(12);
    let doc_id = item_id(13);

    let _: Folder = decode_json(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/folders",
            Some(json!({
                "folderId": book_a.as_str(),
                "parentId": null,
                "beforeId": null,
                "title": "Book A"
            })),
        )
        .await,
        StatusCode::CREATED,
    );
    let _: Folder = decode_json(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/folders",
            Some(json!({
                "folderId": book_b.as_str(),
                "parentId": null,
                "beforeId": null,
                "title": "Book B"
            })),
        )
        .await,
        StatusCode::CREATED,
    );
    let _: Folder = decode_json(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/folders",
            Some(json!({
                "folderId": subfolder.as_str(),
                "parentId": book_a.as_str(),
                "beforeId": null,
                "title": "Part One"
            })),
        )
        .await,
        StatusCode::CREATED,
    );
    let _: Document = decode_json(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/documents",
            Some(json!({
                "documentId": doc_id.as_str(),
                "parentId": subfolder.as_str(),
                "beforeId": null,
                "title": "Chapter One",
                "markdown": "Draft text.\n"
            })),
        )
        .await,
        StatusCode::CREATED,
    );
    assert_eq!(tracker.mutations(), 4);

    // Explicit commit establishes a restore target.
    let baseline: Commit = decode_json(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/commits",
            Some(json!({ "message": "Baseline" })),
        )
        .await,
        StatusCode::CREATED,
    );
    assert_eq!(tracker.commits(), 1);

    // Renaming a folder, renaming a document, and changing document language each record a mutation.
    let _: Folder = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/folders/{subfolder}/title"),
            Some(json!({ "title": "Part One Revised" })),
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(tracker.mutations(), 5);

    let _: Document = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/documents/{doc_id}/title"),
            Some(json!({ "title": "Chapter One Revised" })),
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(tracker.mutations(), 6);

    let _: Document = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/documents/{doc_id}/language"),
            Some(json!({ "language": "es" })),
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(tracker.mutations(), 7);

    // Moving a document across book roots records a mutation and notifies moved docs & both books.
    let _: Document = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/documents/{doc_id}/position"),
            Some(json!({
                "parentId": book_b.as_str(),
                "beforeId": null
            })),
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(tracker.mutations(), 8);
    assert_eq!(
        *reviews.moved_docs.lock().unwrap(),
        vec![vec![doc_id.clone()]]
    );
    assert_eq!(
        *reviews.artifacts_updated.lock().unwrap(),
        vec![book_a.clone(), book_b.clone()]
    );

    // Move document back into subfolder under book_a, then move the folder into book_b.
    reviews.moved_docs.lock().unwrap().clear();
    reviews.artifacts_updated.lock().unwrap().clear();
    let _: Document = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/documents/{doc_id}/position"),
            Some(json!({
                "parentId": subfolder.as_str(),
                "beforeId": null
            })),
        )
        .await,
        StatusCode::OK,
    );
    reviews.moved_docs.lock().unwrap().clear();
    reviews.artifacts_updated.lock().unwrap().clear();

    let _: Folder = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/folders/{subfolder}/position"),
            Some(json!({
                "parentId": book_b.as_str(),
                "beforeId": null
            })),
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(tracker.mutations(), 10);
    assert_eq!(*reviews.moved_docs.lock().unwrap(), vec![vec![doc_id]]);
    assert_eq!(
        *reviews.artifacts_updated.lock().unwrap(),
        vec![book_a, book_b]
    );

    // Restoring while dirty records both commit_succeeded (for the safety snapshot) and a mutation.
    let restore: CommitRestoreResult = decode_json(
        &send_json(
            &router,
            Method::POST,
            &format!("/api/v1/commits/{}/restores", baseline.id),
            Some(json!({})),
        )
        .await,
        StatusCode::OK,
    );
    assert!(restore.safety_snapshot_id.is_some());
    assert_eq!(tracker.commits(), 2);
    assert_eq!(tracker.mutations(), 11);
}

#[tokio::test]
async fn unconfigured_router_and_dto_mapping_preserve_required_null_fields() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let router = writer_api::router_with_agent_and_snapshots(
        ws,
        agent_store,
        AgentServices::unconfigured(),
        Arc::new(NoopSnapshotTracker),
    );

    let health: Health = decode_json(
        &send_json(&router, Method::GET, "/api/v1/health", None).await,
        StatusCode::OK,
    );
    assert_eq!(health.status, HealthStatus::Ok);

    // Verify explicit `null` presence on required nullable fields in raw JSON.
    let status_res = send_json(&router, Method::GET, "/api/v1/pair-writer", None).await;
    let raw: Value = serde_json::from_str(&status_res.3).unwrap();
    assert_eq!(raw["provider"], Value::Null);
    assert_eq!(raw["model"], Value::Null);
    let parsed: ApiPairWriterStatus = decode_json(&status_res, StatusCode::OK);
    assert!(!parsed.ready);
    assert_eq!(parsed.issue, Some(PairWriterIssue::NotConfigured));
    assert_eq!(
        parsed.modes.conversation.issue,
        Some(PairWriterIssue::NotConfigured)
    );

    let models: PairWriterModelsResponse = decode_json(
        &send_json(&router, Method::GET, "/api/v1/pair-writer/models", None).await,
        StatusCode::OK,
    );
    assert!(!models.runtime_reachable);
    assert!(models.items.is_empty());

    let prompts: PairWriterPromptsResponse = decode_json(
        &send_json(&router, Method::GET, "/api/v1/pair-writer/prompts", None).await,
        StatusCode::OK,
    );
    assert!(!prompts.settings.conversation.customized);

    let ab: PairWriterAbTrialResponse = decode_json(
        &send_json(&router, Method::GET, "/api/v1/pair-writer/ab-trial", None).await,
        StatusCode::OK,
    );
    assert!(ab.trial.is_none());
}

#[tokio::test]
async fn problem_mapping_covers_storage_and_agent_contract_errors_without_leaking_marker() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let runtime = Arc::new(FakeRuntime::default());
    let conversations = Arc::new(FakeConversationEngine::default());
    let ab_trials = Arc::new(FakeAbTrialService::default());

    let doc_id = item_id(10);
    let tid = thread_id(10);
    agent_store
        .create_thread(NewThread {
            id: tid.clone(),
            document_id: doc_id.clone(),
            document_title: Title::parse("Chapter").unwrap(),
            finding_id: None,
            pinned_finding: None,
            title: Title::parse("Draft thread").unwrap(),
        })
        .await
        .unwrap();

    let router = writer_api::router_with_agent(
        ws.clone(),
        agent_store,
        AgentServices::unconfigured()
            .with_runtime(runtime.clone())
            .with_conversations(conversations.clone())
            .with_ab_trials(ab_trials.clone()),
    );

    // StoreError -> ProblemCode mapping.
    ws.fail_next(
        Operation::WorkspaceWithHistory,
        StoreError::Internal(InternalError {
            operation: Operation::WorkspaceWithHistory,
            id: None,
            cause: Cause::Io(std::io::ErrorKind::Other),
        }),
    );
    decode_problem(
        &send_json(&router, Method::GET, "/api/v1/workspace", None).await,
        ProblemCode::InternalError,
    );

    ws.fail_next(
        Operation::CreateCommit,
        StoreError::UnreadableContent {
            item_ids: vec![doc_id.clone()],
        },
    );
    decode_problem(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/commits",
            Some(json!({ "message": MARKER })),
        )
        .await,
        ProblemCode::UnreadableContent,
    );

    ws.fail_next(
        Operation::CreateCommit,
        StoreError::Conflict(Conflict::NothingToCommit),
    );
    decode_problem(
        &send_json(
            &router,
            Method::POST,
            "/api/v1/commits",
            Some(json!({ "message": MARKER })),
        )
        .await,
        ProblemCode::Conflict,
    );

    // ModelUpdateError variants -> 422 (pointer), 503, 500.
    for (err, code, expected_pointer) in [
        (
            ModelUpdateError::EmptyUpdate,
            ProblemCode::ValidationFailed,
            Some(""),
        ),
        (
            ModelUpdateError::InvalidModelName {
                mode: ModelMode::Conversation,
            },
            ProblemCode::ValidationFailed,
            Some("/conversation"),
        ),
        (
            ModelUpdateError::ModelNotPulled {
                mode: ModelMode::Review,
                provider: "ollama".to_owned(),
            },
            ProblemCode::ValidationFailed,
            Some("/review"),
        ),
        (
            ModelUpdateError::Unavailable {
                detail: "Runtime unreachable.".to_owned(),
            },
            ProblemCode::Unavailable,
            None,
        ),
        (ModelUpdateError::Internal, ProblemCode::InternalError, None),
    ] {
        *runtime.model_update_err.lock().unwrap() = Some(err);
        let problem = decode_problem(
            &send_json(
                &router,
                Method::PUT,
                "/api/v1/pair-writer/models",
                Some(json!({ "conversation": MARKER })),
            )
            .await,
            code,
        );
        if let Some(pointer) = expected_pointer {
            assert_eq!(problem.errors[0].pointer, pointer);
        }
    }

    // PromptUpdateError variants -> 422 (pointer), 500.
    for (err, code, expected_pointer) in [
        (
            PromptUpdateError::EmptyUpdate,
            ProblemCode::ValidationFailed,
            Some(""),
        ),
        (
            PromptUpdateError::InvalidPromptName {
                mode: PromptMode::Conversation,
            },
            ProblemCode::ValidationFailed,
            Some("/conversation"),
        ),
        (
            PromptUpdateError::PromptNotFound {
                mode: PromptMode::PauseReview,
            },
            ProblemCode::ValidationFailed,
            Some("/pauseReview"),
        ),
        (
            PromptUpdateError::WrongMode {
                mode: PromptMode::Review,
            },
            ProblemCode::ValidationFailed,
            Some("/review"),
        ),
        (
            PromptUpdateError::Internal,
            ProblemCode::InternalError,
            None,
        ),
    ] {
        *runtime.prompt_update_err.lock().unwrap() = Some(err);
        let problem = decode_problem(
            &send_json(
                &router,
                Method::PUT,
                "/api/v1/pair-writer/prompts",
                Some(json!({ "pauseReview": MARKER })),
            )
            .await,
            code,
        );
        if let Some(pointer) = expected_pointer {
            assert_eq!(problem.errors[0].pointer, pointer);
        }
    }

    // AbTrialConfigureError variants -> 422 (pointer), 503, 500; AgentServiceError -> 404 / 500.
    *ab_trials.configure_err.lock().unwrap() = Some(AbTrialConfigureError::Validation {
        pointer: "/samplingPercent",
        detail: "Must be between 1 and 100.".to_owned(),
    });
    let ab_422 = decode_problem(
        &send_json(
            &router,
            Method::PUT,
            "/api/v1/pair-writer/ab-trial",
            Some(json!({ "samplingPercent": 50, "challengerModel": MARKER })),
        )
        .await,
        ProblemCode::ValidationFailed,
    );
    assert_eq!(ab_422.errors[0].pointer, "/samplingPercent");

    *ab_trials.end_err.lock().unwrap() = Some(AgentServiceError::Internal);
    decode_problem(
        &send_json(
            &router,
            Method::DELETE,
            "/api/v1/pair-writer/ab-trial",
            None,
        )
        .await,
        ProblemCode::InternalError,
    );

    *runtime.pause_err.lock().unwrap() = Some(AgentServiceError::NotFound);
    decode_problem(
        &send_json(
            &router,
            Method::PUT,
            "/api/v1/pair-writer/pause",
            Some(json!({ "paused": true })),
        )
        .await,
        ProblemCode::NotFound,
    );

    // CoordinatorError variants on POST /threads/{threadId}/turns.
    for (err, code) in [
        (CoordinatorError::NotFound, ProblemCode::NotFound),
        (CoordinatorError::StreamActive, ProblemCode::Conflict),
        (CoordinatorError::DuplicateTurn, ProblemCode::Conflict),
        (
            CoordinatorError::Reply(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "Unavailable.".to_owned(),
            }),
            ProblemCode::Unavailable,
        ),
        (
            CoordinatorError::Reply(ReplyError {
                kind: ReplyErrorKind::UpstreamFailed,
                detail: "Upstream failed.".to_owned(),
            }),
            ProblemCode::UpstreamFailed,
        ),
        (
            CoordinatorError::Reply(ReplyError {
                kind: ReplyErrorKind::UpstreamTimeout,
                detail: "Timed out.".to_owned(),
            }),
            ProblemCode::UpstreamTimeout,
        ),
        (CoordinatorError::Internal, ProblemCode::InternalError),
    ] {
        *conversations.next_error.lock().unwrap() = Some(err);
        decode_problem(
            &send_json(
                &router,
                Method::POST,
                &format!("/api/v1/threads/{tid}/turns"),
                Some(json!({
                    "turnId": turn_id(1).as_str(),
                    "message": MARKER,
                    "document": {
                        "title": "Chapter",
                        "content": MARKER
                    }
                })),
            )
            .await,
            code,
        );
    }
}

#[tokio::test]
async fn workspace_events_sse_frames_every_event_variant() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let runtime = Arc::new(FakeRuntime::default());
    let doc_id = item_id(20);
    let root_id = item_id(21);
    let tid = thread_id(20);

    *runtime.events.lock().unwrap() = vec![
        WorkspaceAgentEvent::FindingsUpdated {
            document_id: doc_id.clone(),
            count: 3,
        },
        WorkspaceAgentEvent::ReviewAbReady {
            document_id: doc_id.clone(),
            comparison_id: "cmp-1".to_owned(),
            mode: AbTrialMode::PauseReview,
        },
        WorkspaceAgentEvent::ArtifactsUpdated {
            book_root_id: root_id.clone(),
        },
        WorkspaceAgentEvent::PauseChanged {
            paused: true,
            resume_anyway: false,
        },
        WorkspaceAgentEvent::PowerChanged {
            power: RawPowerReading::default().evaluate_policy(false, false, false),
        },
        WorkspaceAgentEvent::ThreadActivity {
            thread_id: tid.clone(),
            document_id: doc_id.clone(),
            unread: true,
            status: TurnStatus::Completed,
        },
        WorkspaceAgentEvent::ModelsChanged {
            conversation: Some("model-a".to_owned()),
            pause_review: None,
            review: Some("model-b".to_owned()),
        },
        WorkspaceAgentEvent::PromptsChanged {
            conversation: "conversation-grounded".to_owned(),
            pause_review: "pause-combined-focused".to_owned(),
            review: "continuity-focused".to_owned(),
        },
        WorkspaceAgentEvent::AbTrialChanged { active: true },
    ];

    let router = writer_api::router_with_agent(
        ws,
        agent_store,
        AgentServices::unconfigured().with_runtime(runtime),
    );

    let response = router
        .oneshot(
            Request::get("/api/v1/pair-writer/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");

    let body = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let events = parse_sse(&body);
    let names: Vec<&str> = events.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "findingsUpdated",
            "reviewAbReady",
            "artifactsUpdated",
            "pauseChanged",
            "powerChanged",
            "threadActivity",
            "modelsChanged",
            "promptsChanged",
            "abTrialChanged",
        ]
    );

    let f: FindingsUpdatedEvent = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(f.document_id, doc_id.as_str());
    assert_eq!(f.count, 3);
    let rab: ReviewAbReadyEvent = serde_json::from_str(&events[1].1).unwrap();
    assert_eq!(rab.comparison_id, "cmp-1");
    let au: ArtifactsUpdatedEvent = serde_json::from_str(&events[2].1).unwrap();
    assert_eq!(au.book_root_id, root_id.as_str());
    let pc: PauseChangedEvent = serde_json::from_str(&events[3].1).unwrap();
    assert!(pc.paused);
    let _: PowerChangedEvent = serde_json::from_str(&events[4].1).unwrap();
    let ta: ThreadActivityEvent = serde_json::from_str(&events[5].1).unwrap();
    assert_eq!(ta.thread_id, tid.as_str());
    assert!(ta.unread);
    let mc: ModelsChangedEvent = serde_json::from_str(&events[6].1).unwrap();
    assert_eq!(mc.conversation.as_deref(), Some("model-a"));
    assert_eq!(mc.pause_review, None);
    let prc: PromptsChangedEvent = serde_json::from_str(&events[7].1).unwrap();
    assert_eq!(prc.conversation, "conversation-grounded");
    let abc: AbTrialChangedEvent = serde_json::from_str(&events[8].1).unwrap();
    assert!(abc.active);
}

#[tokio::test]
async fn thread_turn_and_review_sse_streams_frame_events_and_problems() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let runtime = Arc::new(FakeRuntime {
        scripted: true,
        ..FakeRuntime::default()
    });
    let conversations = Arc::new(FakeConversationEngine::default());
    let reviews = Arc::new(FakeReviewEngine::default());

    let doc_id = item_id(30);
    let tid = thread_id(30);
    let turn = turn_id(30);
    let snap = snapshot_id('a');

    agent_store
        .create_thread(NewThread {
            id: tid.clone(),
            document_id: doc_id.clone(),
            document_title: Title::parse("Chapter 1").unwrap(),
            finding_id: None,
            pinned_finding: None,
            title: Title::parse("SSE thread").unwrap(),
        })
        .await
        .unwrap();

    let completed_turn = Turn {
        id: turn.clone(),
        thread_id: tid.clone(),
        sequence: 1,
        initiator: TurnInitiator::Writer,
        user_message: "Tighten this scene.".to_owned(),
        assistant_reply: "Consider trimming the opening clause.".to_owned(),
        status: TurnStatus::Completed,
        error_code: None,
        draft_snapshot_id: snap.clone(),
        continued_against_current_draft: false,
        added_documents: Vec::new(),
        selection: None,
        what_it_read: WhatItRead {
            model: "fake-model".to_owned(),
            prompt_version: Some("conversation-grounded@00000000".to_owned()),
            trigger: TriggerKind::WriterMessage,
            reason: "Writer asked".to_owned(),
            sources: vec![DomainReadSource {
                kind: DomainReadSourceKind::Document,
                document_id: Some(doc_id.clone()),
                title: Some("Chapter 1".to_owned()),
                scope: Some(writer_domain::ReadingScope::Whole),
                artifact_kind: None,
                snapshot_id: Some(snap.clone()),
                word_count: 12,
                label: "Chapter 1".to_owned(),
            }],
            total_words: 12,
            dropped_history_turns: 0,
            locality: writer_domain::ModelLocality::Local,
            provider: "ollama".to_owned(),
            sku: None,
        },
        created_at: "2026-12-10T10:00:00.000Z".to_owned(),
        completed_at: Some("2026-12-10T10:00:01.000Z".to_owned()),
    };

    *conversations.events.lock().unwrap() = vec![
        ThreadTurnEvent::Started(ThreadTurnStarted {
            turn_id: turn.clone(),
            sequence: 1,
            continued_against_current_draft: false,
            sources: completed_turn.what_it_read.sources.clone(),
        }),
        ThreadTurnEvent::Delta("Consider trimming".to_owned()),
        ThreadTurnEvent::AbDelta {
            slot: writer_agent_contract::AbSlot::A,
            text: "Variant A".to_owned(),
        },
        ThreadTurnEvent::AbReady(PendingAbComparison {
            comparison_id: "cmp-chat".to_owned(),
            thread_id: tid.clone(),
            turn_id: turn.clone(),
            reply_a: "Reply A".to_owned(),
            reply_b: "Reply B".to_owned(),
        }),
        ThreadTurnEvent::Done {
            turn: Box::new(completed_turn),
            unread: true,
        },
        ThreadTurnEvent::Error(ReplyError {
            kind: ReplyErrorKind::UpstreamTimeout,
            detail: "Model timed out.".to_owned(),
        }),
    ];

    let live_finding = LiveReviewFinding {
        finding: Finding {
            id: finding_id(30),
            document_id: doc_id.clone(),
            agent: BackgroundAgent::Clarity,
            category: FindingCategory::Prose,
            confidence: 0.85,
            note: "Ambiguous pronoun reference.".to_owned(),
            passages: vec![FindingPassage {
                document_id: doc_id.clone(),
                block_kind: BlockKind::Paragraph,
                content_hash: "b".repeat(64),
                quote: "He told him it was late.".to_owned(),
                snapshot_id: snap.clone(),
            }],
            what_it_read: WhatItRead {
                model: "fake-pause".to_owned(),
                prompt_version: None,
                trigger: TriggerKind::TypingPause,
                reason: "Typing pause".to_owned(),
                sources: Vec::new(),
                total_words: 6,
                dropped_history_turns: 0,
                locality: writer_domain::ModelLocality::Local,
                provider: "ollama".to_owned(),
                sku: None,
            },
            created_at: "2026-12-10T10:00:00.000Z".to_owned(),
        },
        anchor: LiveFindingAnchor {
            document_id: doc_id.clone(),
            passage_id: Some("p-1".to_owned()),
            block_kind: BlockKind::Paragraph,
            content_hash: "b".repeat(64),
            start_offset: 0,
            end_offset: 23,
            quote: "He told him it was late.".to_owned(),
            snapshot_id: snap.clone(),
        },
    };

    *reviews.review_events.lock().unwrap() = vec![
        DocumentReviewEvent::Finding(Box::new(live_finding)),
        DocumentReviewEvent::AbReady(Box::new(PendingReviewAbComparison {
            comparison_id: "cmp-rev".to_owned(),
            document_id: doc_id.clone(),
            mode: AbTrialMode::PauseReview,
            findings_a: Vec::new(),
            findings_b: Vec::new(),
        })),
        DocumentReviewEvent::Done {
            status: DocumentReviewDoneStatus::Completed,
            findings_count: 1,
        },
        DocumentReviewEvent::Error(ReplyError {
            kind: ReplyErrorKind::UpstreamFailed,
            detail: "Review failed.".to_owned(),
        }),
    ];

    let router = writer_api::router_with_agent(
        ws,
        agent_store,
        AgentServices::unconfigured()
            .with_runtime(runtime)
            .with_conversations(conversations.clone())
            .with_reviews(reviews),
    );

    // 1. Thread turn SSE stream (with scripted timing header parsed because runtime.is_scripted()).
    let turn_req = Request::post(format!("/api/v1/threads/{tid}/turns"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-writer-scripted-first-token-ms", "15")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "turnId": turn.as_str(),
                "message": "Tighten this scene.",
                "document": {
                    "title": "Chapter 1",
                    "content": "He told him it was late."
                }
            }))
            .unwrap(),
        ))
        .unwrap();
    let turn_resp = router.clone().oneshot(turn_req).await.unwrap();
    assert_eq!(turn_resp.status(), StatusCode::OK);
    assert!(
        turn_resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let recorded = conversations.last_request.lock().unwrap().clone().unwrap();
    assert!(recorded.scripted_override.is_some());

    let turn_body = String::from_utf8(
        to_bytes(turn_resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let turn_events = parse_sse(&turn_body);
    let turn_names: Vec<&str> = turn_events.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        turn_names,
        vec!["started", "delta", "abDelta", "abReady", "done", "error"]
    );
    let started: TurnStartedEvent = serde_json::from_str(&turn_events[0].1).unwrap();
    assert_eq!(started.turn_id, turn.as_str());
    let delta: ChatReplyDelta = serde_json::from_str(&turn_events[1].1).unwrap();
    assert_eq!(delta.text, "Consider trimming");
    let ab_delta: AbTurnDeltaEvent = serde_json::from_str(&turn_events[2].1).unwrap();
    assert_eq!(ab_delta.slot, AbSlot::A);
    let ab_ready: ApiPendingAbComparison = serde_json::from_str(&turn_events[3].1).unwrap();
    assert_eq!(ab_ready.comparison_id, "cmp-chat");
    let done: TurnDoneEvent = serde_json::from_str(&turn_events[4].1).unwrap();
    assert!(done.unread);
    let err_problem: Problem = serde_json::from_str(&turn_events[5].1).unwrap();
    assert_eq!(err_problem.code, ProblemCode::UpstreamTimeout);

    // 2. Document review SSE stream.
    let review_req = Request::post(format!("/api/v1/documents/{doc_id}/reviews"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "title": "Chapter 1",
                "content": "He told him it was late.",
                "passages": [{
                    "passageId": "p-1",
                    "index": 0,
                    "blockKind": "paragraph",
                    "text": "He told him it was late.",
                    "contentHash": "b".repeat(64)
                }]
            }))
            .unwrap(),
        ))
        .unwrap();
    let review_resp = router.oneshot(review_req).await.unwrap();
    assert_eq!(review_resp.status(), StatusCode::OK);
    assert_eq!(review_resp.headers()[header::CACHE_CONTROL], "no-cache");
    let review_body = String::from_utf8(
        to_bytes(review_resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let review_events = parse_sse(&review_body);
    let review_names: Vec<&str> = review_events.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(review_names, vec!["finding", "abReady", "done", "error"]);
    let finding_ev: ReviewFindingEvent = serde_json::from_str(&review_events[0].1).unwrap();
    assert_eq!(finding_ev.anchor.passage_id.as_deref(), Some("p-1"));
    let rev_ab: ApiPendingReviewAbComparison = serde_json::from_str(&review_events[1].1).unwrap();
    assert_eq!(rev_ab.comparison_id, "cmp-rev");
    let rev_done: ReviewDoneEvent = serde_json::from_str(&review_events[2].1).unwrap();
    assert_eq!(rev_done.status, ReviewDoneStatus::Completed);
    assert_eq!(rev_done.findings_count, 1);
    let rev_err: Problem = serde_json::from_str(&review_events[3].1).unwrap();
    assert_eq!(rev_err.code, ProblemCode::UpstreamFailed);
}

#[tokio::test]
async fn artifacts_handlers_delegate_merged_loads_and_continuity_reevaluation_to_review_engine() {
    let ws = Arc::new(FakeWorkspaceStore::new());
    let agent_store = Arc::new(FakeAgentStore::new());
    let reviews = Arc::new(FakeReviewEngine::default());

    let book_root = item_id(40);
    let doc_id = item_id(41);
    let eid = entry_id('e');

    ws.seed_folder(
        book_root.clone(),
        Title::parse("Novel").unwrap(),
        writer_domain::Placement {
            parent_id: None,
            before_id: None,
        },
    )
    .unwrap();
    ws.seed_document(
        doc_id.clone(),
        Title::parse("Ch 1").unwrap(),
        writer_domain::Placement {
            parent_id: Some(book_root.clone()),
            before_id: None,
        },
        Markdown::parse("Elena had green eyes.").unwrap(),
        Language::default(),
    )
    .unwrap();

    let slice_what_it_read = WhatItRead {
        sources: Vec::new(),
        reason: "Chapter settled".to_owned(),
        trigger: TriggerKind::ChapterSettled,
        model: "fake-review".to_owned(),
        prompt_version: None,
        total_words: 4,
        dropped_history_turns: 0,
        locality: writer_domain::ModelLocality::Local,
        provider: "ollama".to_owned(),
        sku: None,
    };

    // Seed a slice in FakeAgentStore so resolve_artifact_entry succeeds for `eid`.
    agent_store.seed_artifact_slice(ArtifactSlice {
        book_root_id: book_root.clone(),
        document_id: doc_id.clone(),
        artifact_kind: ArtifactKind::StoryNotes,
        content_hash: "rev1".to_owned(),
        extracted_at: "2026-12-10T10:00:00.000Z".to_owned(),
        what_it_read: slice_what_it_read.clone(),
        audit: AuditRecord {
            what_it_read: slice_what_it_read,
            prompt_digest: None,
            outcome: AuditOutcome::Completed,
            error_code: None,
            started_at: "2026-12-10T10:00:00.000Z".to_owned(),
            completed_at: Some("2026-12-10T10:00:01.000Z".to_owned()),
            metrics: None,
            cost_usd: None,
        },
        entries: vec![writer_domain::ArtifactSliceEntry {
            entry_id: eid.clone(),
            entry_key: "character:elena".to_owned(),
            category: "character".to_owned(),
            title: "Elena".to_owned(),
            fields: BTreeMap::from([("eyes".to_owned(), "green".to_owned())]),
            citations: vec![ArtifactCitation {
                document_id: doc_id.clone(),
                content_hash: "1".repeat(64),
                quote: "Elena had green eyes.".to_owned(),
            }],
        }],
    });

    *reviews.merged_artifacts.lock().unwrap() = vec![ArtifactEntry {
        entry_id: eid.clone(),
        book_root_id: book_root.clone(),
        artifact_kind: ArtifactKind::StoryNotes,
        category: "character".to_owned(),
        title: "Elena".to_owned(),
        fields: BTreeMap::from([("eyes".to_owned(), "amber".to_owned())]),
        provenance: ArtifactProvenance::EditedByYou,
        stale: false,
        citations: vec![ArtifactCitation {
            document_id: doc_id.clone(),
            content_hash: "1".repeat(64),
            quote: "Elena had green eyes.".to_owned(),
        }],
        thread_state: None,
    }];

    let router = writer_api::router_with_agent(
        ws,
        agent_store,
        AgentServices::unconfigured().with_reviews(reviews.clone()),
    );

    let list: ArtifactList = decode_json(
        &send_json(
            &router,
            Method::GET,
            &format!("/api/v1/artifacts?bookRootId={book_root}&kind=storyNotes"),
            None,
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].entry_id, eid.as_str());

    let updated: ApiArtifactEntry = decode_json(
        &send_json(
            &router,
            Method::PUT,
            &format!("/api/v1/artifacts/{eid}/override"),
            Some(json!({
                "title": "Elena",
                "fields": { "eyes": "amber" }
            })),
        )
        .await,
        StatusCode::OK,
    );
    assert_eq!(
        updated.fields.get("eyes").map(String::as_str),
        Some("amber")
    );
    assert_eq!(
        *reviews.artifacts_updated.lock().unwrap(),
        vec![book_root.clone()]
    );
    assert_eq!(
        *reviews.reevaluated.lock().unwrap(),
        vec![(book_root.clone(), vec![doc_id.clone()])]
    );

    let del = send_json(
        &router,
        Method::DELETE,
        &format!("/api/v1/artifacts/{eid}"),
        None,
    )
    .await;
    assert_eq!(del.0, StatusCode::NO_CONTENT);
    assert_eq!(reviews.artifacts_updated.lock().unwrap().len(), 2);
    assert_eq!(reviews.reevaluated.lock().unwrap().len(), 2);
}
