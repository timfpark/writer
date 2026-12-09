//! Live writing activity endpoints exercised through the served router against
//! the filesystem backend in a temporary directory.
//!
//! Document titles, prose, and invalid request fields carry a synthetic marker.
//! Every response and captured log line is checked so no title or prose ever
//! appears in activity payloads, error responses, or logs (ADR 0004).

use std::io;
use std::sync::{Arc, Mutex, Once};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;
use writer_api::{
    ActivityRecordResult, Commit, DailyActivity, Document, Problem, ProblemCode, Workspace,
};
use writer_storage_fs::FilesystemStore;

const MARKER: &str = "SYNTHETICACTIVITYMARKER9f2a4c";

static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct LogWriter;

impl io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        LOGS.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(|| LogWriter)
            .init();
    });
}

fn logs() -> String {
    String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned()
}

struct Api {
    _data: TempDir,
    router: Router,
}

impl Drop for Api {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let captured = logs();
            assert!(
                !captured.contains(MARKER),
                "a log line contains the synthetic marker:\n{captured}"
            );
        }
    }
}

impl Api {
    async fn open() -> Self {
        capture_logs();
        let data = TempDir::new().unwrap();
        let store = Arc::new(FilesystemStore::open(data.path()).await.unwrap());
        let router = writer_api::router(store);
        Self {
            _data: data,
            router,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, String) {
        let mut builder = Request::builder().method(method).uri(path);
        let req_body = if let Some(val) = body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&val).unwrap())
        } else {
            Body::empty()
        };
        let response = self
            .router
            .clone()
            .oneshot(builder.body(req_body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        (status, text)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, T) {
        let (status, text) = self.send(method, path, body).await;
        if status.is_client_error() || status.is_server_error() {
            assert!(
                !text.contains(MARKER),
                "error body leaked synthetic marker: {text}"
            );
        }
        let parsed = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("failed to decode response ({status}): {e}\n{text}"));
        (status, parsed)
    }
}

#[tokio::test]
async fn records_activity_updates_document_and_daily_totals_without_altering_revision_or_commits() {
    let api = Api::open().await;
    let folder_id = "10000000-0000-4000-8000-000000000001";
    let doc_id = "10000000-0000-4000-8000-000000000002";
    let doc2_id = "10000000-0000-4000-8000-000000000003";

    let (status, _) = api
        .send(
            Method::POST,
            "/api/v1/folders",
            Some(json!({
                "folderId": folder_id,
                "parentId": null,
                "beforeId": null,
                "title": format!("Folder {MARKER}")
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, doc): (StatusCode, Document) = api
        .json(
            Method::POST,
            "/api/v1/documents",
            Some(json!({
                "documentId": doc_id,
                "parentId": folder_id,
                "beforeId": null,
                "title": format!("Title {MARKER}"),
                "markdown": format!("Prose with {MARKER}.\n")
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(doc.active_writing_seconds, 0);
    let initial_revision = doc.revision.clone();

    let (status, doc2): (StatusCode, Document) = api
        .json(
            Method::POST,
            "/api/v1/documents",
            Some(json!({
                "documentId": doc2_id,
                "parentId": null,
                "beforeId": null,
                "title": "Second Scene",
                "markdown": "Another paragraph.\n"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(doc2.active_writing_seconds, 0);

    // Commit so workspace starts clean (`hasUncommittedChanges == false`).
    let (status, commit): (StatusCode, Commit) = api
        .json(
            Method::POST,
            "/api/v1/commits",
            Some(json!({ "message": "Baseline" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // Empty daily summary returns zeroes.
    let (status, empty_daily): (StatusCode, DailyActivity) = api
        .json(Method::GET, "/api/v1/activity/daily?date=2026-12-07", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty_daily.date, "2026-12-07");
    assert_eq!(empty_daily.words_written, 0);
    assert_eq!(empty_daily.active_writing_seconds, 0);

    // Record first increment (201 Created).
    let rec1_body = json!({
        "activityId": "a0000000-0000-4000-8000-000000000001",
        "documentId": doc_id,
        "localDate": "2026-12-07",
        "activeSeconds": 20,
        "wordsWritten": 15
    });
    let (status, text) = api
        .send(
            Method::POST,
            "/api/v1/activity/records",
            Some(rec1_body.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(
        !text.contains(MARKER),
        "activity payload must never contain title or prose"
    );
    let res1: ActivityRecordResult = serde_json::from_str(&text).unwrap();
    assert_eq!(res1.document_active_writing_seconds, 20);
    assert_eq!(res1.daily.words_written, 15);
    assert_eq!(res1.daily.active_writing_seconds, 20);

    // Idempotent retry returns 200 OK without double-crediting.
    let (status, res1_retry): (StatusCode, ActivityRecordResult) = api
        .json(Method::POST, "/api/v1/activity/records", Some(rec1_body))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(res1_retry, res1);

    // Conflicting retry with same activityId returns 409 conflict.
    let (status, conflict): (StatusCode, Problem) = api
        .json(
            Method::POST,
            "/api/v1/activity/records",
            Some(json!({
                "activityId": "a0000000-0000-4000-8000-000000000001",
                "documentId": doc_id,
                "localDate": "2026-12-07",
                "activeSeconds": 99,
                "wordsWritten": 15
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict.code, ProblemCode::Conflict);

    // Recording against a folder returns 409 conflict.
    let (status, folder_conflict): (StatusCode, Problem) = api
        .json(
            Method::POST,
            "/api/v1/activity/records",
            Some(json!({
                "activityId": "a0000000-0000-4000-8000-000000000002",
                "documentId": folder_id,
                "localDate": "2026-12-07",
                "activeSeconds": 10,
                "wordsWritten": 5
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(folder_conflict.code, ProblemCode::Conflict);

    // Record on doc2 for same day: workspace daily combines both documents.
    let (status, res2): (StatusCode, ActivityRecordResult) = api
        .json(
            Method::POST,
            "/api/v1/activity/records",
            Some(json!({
                "activityId": "a0000000-0000-4000-8000-000000000003",
                "documentId": doc2_id,
                "localDate": "2026-12-07",
                "activeSeconds": 35,
                "wordsWritten": 25
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(res2.document_active_writing_seconds, 35);
    assert_eq!(res2.daily.words_written, 40);
    assert_eq!(res2.daily.active_writing_seconds, 55);

    // GET document returns updated activeWritingSeconds and unchanged revision.
    let (status, fetched_doc): (StatusCode, Document) = api
        .json(Method::GET, &format!("/api/v1/documents/{doc_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched_doc.active_writing_seconds, 20);
    assert_eq!(fetched_doc.revision, initial_revision);

    // Workspace still has no uncommitted changes and same head commit.
    let (status, workspace): (StatusCode, Workspace) =
        api.json(Method::GET, "/api/v1/workspace", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(workspace.head_commit_id, Some(commit.id));
    assert!(!workspace.has_uncommitted_changes);

    // GET daily summary returns combined workspace totals.
    let (status, daily): (StatusCode, DailyActivity) = api
        .json(Method::GET, "/api/v1/activity/daily?date=2026-12-07", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(daily.words_written, 40);
    assert_eq!(daily.active_writing_seconds, 55);
}

#[tokio::test]
async fn validates_activity_payloads_and_queries_without_leaking_input() {
    let api = Api::open().await;

    // Invalid date query returns 400 malformedRequest and never echoes marker.
    let (status, problem): (StatusCode, Problem) = api
        .json(
            Method::GET,
            &format!("/api/v1/activity/daily?date={MARKER}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(problem.code, ProblemCode::MalformedRequest);

    // Missing date query returns 400 malformedRequest.
    let (status, problem): (StatusCode, Problem) =
        api.json(Method::GET, "/api/v1/activity/daily", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(problem.code, ProblemCode::MalformedRequest);

    // Unknown fields (e.g., an accidental prose field) are rejected with 422.
    let (status, problem): (StatusCode, Problem) = api
        .json(
            Method::POST,
            "/api/v1/activity/records",
            Some(json!({
                "activityId": "a0000000-0000-4000-8000-000000000010",
                "documentId": "10000000-0000-4000-8000-000000000002",
                "localDate": "2026-12-07",
                "activeSeconds": 10,
                "wordsWritten": 5,
                "prose": MARKER
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem.code, ProblemCode::ValidationFailed);

    // Invalid field values report exact JSON pointers and never echo input.
    let (status, problem): (StatusCode, Problem) = api
        .json(
            Method::POST,
            "/api/v1/activity/records",
            Some(json!({
                "activityId": MARKER,
                "documentId": MARKER,
                "localDate": MARKER,
                "activeSeconds": 90001,
                "wordsWritten": 100001
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem.code, ProblemCode::ValidationFailed);
    let pointers: Vec<&str> = problem.errors.iter().map(|e| e.pointer.as_str()).collect();
    assert_eq!(
        pointers,
        vec![
            "/activityId",
            "/documentId",
            "/localDate",
            "/activeSeconds",
            "/wordsWritten",
        ]
    );

    // All-zero record returns 422 validationFailed.
    let (status, problem): (StatusCode, Problem) = api
        .json(
            Method::POST,
            "/api/v1/activity/records",
            Some(json!({
                "activityId": "a0000000-0000-4000-8000-000000000011",
                "documentId": "10000000-0000-4000-8000-000000000002",
                "localDate": "2026-12-07",
                "activeSeconds": 0,
                "wordsWritten": 0
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem.code, ProblemCode::ValidationFailed);
}
