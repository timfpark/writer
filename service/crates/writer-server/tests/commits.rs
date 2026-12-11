//! History, commit, snapshot, and restore endpoints exercised through the
//! served router against the filesystem backend in a temporary directory.
//!
//! Commit messages, titles, and document content carry a synthetic marker.
//! Every error response is checked for it, and every test asserts on drop
//! that no log line at any level contains it.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::watch;
use tower::ServiceExt;
use writer_agent::AgentCoordinator;
use writer_agent_contract::AgentServices;
use writer_api::{
    Commit, CommitDocument, CommitKind, CommitList, CommitRestoreResult, CommitTree, Document,
    DocumentContent, Problem, ProblemCode, Workspace,
};
use writer_snapshots::SnapshotCoordinator;
use writer_storage_fs::FilesystemStore;

const MARKER: &str = "SYNTHETIC-HISTORY-MARKER-9d4e2a";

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

fn id(n: u16) -> String {
    format!("b0000000-0000-4000-8000-{n:012}")
}

struct Api {
    data: TempDir,
    store: Arc<FilesystemStore>,
    snapshots: Arc<SnapshotCoordinator>,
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

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json<T: DeserializeOwned>(&self, status: StatusCode) -> T {
        assert_eq!(self.status, status, "body: {}", self.text());
        assert_eq!(self.headers[header::CONTENT_TYPE], "application/json");
        serde_json::from_slice(&self.body).unwrap()
    }

    fn raw_json(&self, status: StatusCode) -> Value {
        assert_eq!(self.status, status, "body: {}", self.text());
        serde_json::from_slice(&self.body).unwrap()
    }

    fn problem(&self, code: ProblemCode) -> Problem {
        assert_eq!(self.status, code.status(), "body: {}", self.text());
        assert_eq!(
            self.headers[header::CONTENT_TYPE],
            "application/problem+json"
        );
        assert!(
            !self.text().contains(MARKER),
            "problem response leaked marker: {}",
            self.text()
        );
        let problem: Problem = serde_json::from_slice(&self.body).unwrap();
        assert_eq!(problem.code, code);
        problem
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Api {
    async fn open() -> Self {
        capture_logs();
        let data = tempfile::tempdir().unwrap();
        let store = Arc::new(FilesystemStore::open(data.path()).await.unwrap());
        let snapshots = Arc::new(SnapshotCoordinator::new());
        let router = writer_api::router_with_agent_and_snapshots(
            store.clone(),
            store.clone(),
            AgentServices::from_coordinator(Arc::new(AgentCoordinator::unconfigured(
                store.clone(),
                store.clone(),
            ))),
            snapshots.clone(),
        );
        Self {
            data,
            store,
            snapshots,
            router,
        }
    }

    fn workspace_dir(&self) -> PathBuf {
        self.data.path().join("workspace")
    }

    async fn send_bytes(&self, method: Method, uri: &str, body: Vec<u8>) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        Reply {
            status,
            headers,
            body: body.to_vec(),
        }
    }

    async fn send(&self, method: Method, uri: &str, body: Value) -> Reply {
        self.send_bytes(method, uri, serde_json::to_vec(&body).unwrap())
            .await
    }

    async fn get(&self, uri: &str) -> Reply {
        let request = Request::get(uri).body(Body::empty()).unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        Reply {
            status,
            headers,
            body: body.to_vec(),
        }
    }

    async fn workspace(&self) -> Workspace {
        self.get("/api/v1/workspace").await.json(StatusCode::OK)
    }

    async fn create_folder(&self, folder_id: &str, parent: Option<&str>, title: &str) {
        let body = json!({
            "folderId": folder_id,
            "parentId": parent,
            "beforeId": null,
            "title": title,
        });
        let reply = self.send(Method::POST, "/api/v1/folders", body).await;
        assert_eq!(reply.status, StatusCode::CREATED);
    }

    async fn create_document(
        &self,
        doc_id: &str,
        parent: Option<&str>,
        title: &str,
        markdown: &str,
    ) -> Document {
        let body = json!({
            "documentId": doc_id,
            "parentId": parent,
            "beforeId": null,
            "title": title,
            "markdown": markdown,
        });
        self.send(Method::POST, "/api/v1/documents", body)
            .await
            .json(StatusCode::CREATED)
    }
}

#[tokio::test]
async fn commit_read_list_and_restore_walkthrough_with_stale_revision_conflict() {
    let api = Api::open().await;

    // Fresh workspace reports null history fields and clean state.
    let ws0 = api.workspace().await;
    assert_eq!(ws0.head_commit_id, None);
    assert_eq!(ws0.latest_manual_commit_id, None);
    assert!(!ws0.has_uncommitted_changes);
    assert_eq!(ws0.last_snapshot_error, None);

    // Empty initial workspace commit returns 409 conflict.
    api.send(
        Method::POST,
        "/api/v1/commits",
        json!({"message": format!("Empty {MARKER}")}),
    )
    .await
    .problem(ProblemCode::Conflict);

    // Create folder and document with synthetic marker.
    api.create_folder(&id(1), None, &format!("Folder {MARKER}"))
        .await;
    let doc = api
        .create_document(
            &id(2),
            Some(&id(1)),
            &format!("Chapter {MARKER}"),
            &format!("First sentence {MARKER}.\n"),
        )
        .await;

    let ws_dirty = api.workspace().await;
    assert!(ws_dirty.has_uncommitted_changes);

    // Record explicit commit -> 201 with Location header and populated stats.
    let reply = api
        .send(
            Method::POST,
            "/api/v1/commits",
            json!({"message": format!("Checkpoint {MARKER}")}),
        )
        .await;
    let c1: Commit = reply.json(StatusCode::CREATED);
    assert_eq!(
        reply.headers[header::LOCATION],
        format!("/api/v1/commits/{}", c1.id)
    );
    assert_eq!(c1.kind, CommitKind::Commit);
    assert_eq!(c1.parent_id, None);
    assert!(c1.stats.words_added > 0);
    assert_eq!(c1.stats.words_removed, 0);

    // Duplicate commit with no changes returns 409 conflict.
    api.send(Method::POST, "/api/v1/commits", json!({}))
        .await
        .problem(ProblemCode::Conflict);

    let ws_clean = api.workspace().await;
    assert_eq!(ws_clean.head_commit_id, Some(c1.id.clone()));
    assert_eq!(ws_clean.latest_manual_commit_id, Some(c1.id.clone()));
    assert!(!ws_clean.has_uncommitted_changes);

    // Edit document content to v2.
    let v2: Document = api
        .send(
            Method::PUT,
            &format!("/api/v1/documents/{}/content", id(2)),
            json!({
                "markdown": format!("Second sentence revised {MARKER}.\n"),
                "baseRevision": doc.revision,
            }),
        )
        .await
        .json(StatusCode::OK);
    assert_ne!(v2.revision, doc.revision);

    // Read commit, commit tree, and commit document (verify no `revision` field).
    let got_commit: Commit = api
        .get(&format!("/api/v1/commits/{}", c1.id))
        .await
        .json(StatusCode::OK);
    assert_eq!(got_commit, c1);

    let tree: CommitTree = api
        .get(&format!("/api/v1/commits/{}/tree", c1.id))
        .await
        .json(StatusCode::OK);
    assert_eq!(tree.commit_id, c1.id);
    assert_eq!(tree.items.len(), 2);

    let doc_raw = api
        .get(&format!("/api/v1/commits/{}/documents/{}", c1.id, id(2)))
        .await
        .raw_json(StatusCode::OK);
    assert!(doc_raw.get("revision").is_none());
    let commit_doc: CommitDocument = serde_json::from_value(doc_raw).unwrap();
    assert_eq!(commit_doc.markdown, format!("First sentence {MARKER}.\n"));

    // Restore the single document from c1 -> pre-restore safety snapshot taken,
    // earlier text restored, and saving based on v2's now-stale revision returns 409!
    let restored: CommitRestoreResult = api
        .send(
            Method::POST,
            &format!("/api/v1/commits/{}/restores", c1.id),
            json!({"itemId": id(2)}),
        )
        .await
        .json(StatusCode::OK);
    assert_eq!(restored.restored_commit_id, c1.id);
    assert_eq!(restored.restored_item_id, Some(id(2)));
    let safety_id = restored.safety_snapshot_id.expect("safety snapshot taken");

    let content_after: DocumentContent = api
        .get(&format!("/api/v1/documents/{}/content", id(2)))
        .await
        .json(StatusCode::OK);
    assert_eq!(
        content_after.markdown,
        format!("First sentence {MARKER}.\n")
    );
    assert_eq!(content_after.revision, doc.revision);

    // A save based on the pre-restore revision (v2.revision) MUST return 409 conflict.
    api.send(
        Method::PUT,
        &format!("/api/v1/documents/{}/content", id(2)),
        json!({
            "markdown": format!("Stale client edit {MARKER}.\n"),
            "baseRevision": v2.revision,
        }),
    )
    .await
    .problem(ProblemCode::Conflict);

    // List commits shows [safety_snapshot, c1] newest-first and paginates cleanly.
    let list1: CommitList = api
        .get("/api/v1/commits?limit=1")
        .await
        .json(StatusCode::OK);
    assert_eq!(list1.items.len(), 1);
    assert_eq!(list1.items[0].id, safety_id);
    assert_eq!(list1.items[0].kind, CommitKind::Snapshot);
    let cursor = list1.next_cursor.expect("has next cursor");

    // Reusing cursor with mismatched filter returns 400 malformedRequest.
    api.get(&format!("/api/v1/commits?cursor={cursor}&kind=commit"))
        .await
        .problem(ProblemCode::MalformedRequest);

    let list2: CommitList = api
        .get(&format!("/api/v1/commits?limit=1&cursor={cursor}"))
        .await
        .json(StatusCode::OK);
    assert_eq!(list2.items.len(), 1);
    assert_eq!(list2.items[0].id, c1.id);
    assert_eq!(list2.next_cursor, None);
}

#[tokio::test]
async fn documented_error_statuses_and_unreadable_snapshot_error_reporting() {
    let api = Api::open().await;

    api.create_folder(&id(1), None, "Book").await;
    api.create_document(&id(2), Some(&id(1)), "Chapter", "Valid text.\n")
        .await;
    let c1: Commit = api
        .send(Method::POST, "/api/v1/commits", json!({"message": "Init"}))
        .await
        .json(StatusCode::CREATED);

    // listCommits 400 errors: invalid limit, invalid cursor, invalid itemId, invalid kind.
    for uri in [
        "/api/v1/commits?limit=0",
        "/api/v1/commits?limit=101",
        &format!("/api/v1/commits?cursor={MARKER}"),
        &format!("/api/v1/commits?itemId={MARKER}"),
        &format!("/api/v1/commits?kind={MARKER}"),
    ] {
        api.get(uri).await.problem(ProblemCode::MalformedRequest);
    }

    // createCommit 400 / 413 / 415 / 422 errors (none echoing MARKER).
    api.send_bytes(
        Method::POST,
        "/api/v1/commits",
        format!("{{\"message\": {MARKER}").into_bytes(),
    )
    .await
    .problem(ProblemCode::MalformedRequest);

    let too_big = format!("{{\"message\":\"{}\"}}", "a".repeat(3 * 1024 * 1024));
    api.send_bytes(Method::POST, "/api/v1/commits", too_big.into_bytes())
        .await
        .problem(ProblemCode::PayloadTooLarge);

    let bad_ct = Request::post("/api/v1/commits")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(MARKER))
        .unwrap();
    let resp = api.router.clone().oneshot(bad_ct).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let p422 = api
        .send(
            Method::POST,
            "/api/v1/commits",
            json!({"message": format!(" {MARKER} ")}),
        )
        .await
        .problem(ProblemCode::ValidationFailed);
    assert_eq!(p422.errors[0].pointer, "/message");

    // 404 on missing commit / invalid commitId / folder as document.
    let missing_commit = "0".repeat(64);
    for uri in [
        format!("/api/v1/commits/{missing_commit}"),
        format!("/api/v1/commits/{MARKER}"),
        format!("/api/v1/commits/{missing_commit}/tree"),
        format!("/api/v1/commits/{missing_commit}/documents/{}", id(2)),
        format!("/api/v1/commits/{}/documents/{}", c1.id, id(1)),
        format!("/api/v1/commits/{}/documents/{MARKER}", c1.id),
    ] {
        api.get(&uri).await.problem(ProblemCode::NotFound);
    }

    // createCommitRestore 400 / 404 / 409 / 422.
    api.send_bytes(
        Method::POST,
        &format!("/api/v1/commits/{}/restores", c1.id),
        b"{bad".to_vec(),
    )
    .await
    .problem(ProblemCode::MalformedRequest);

    let r422 = api
        .send(
            Method::POST,
            &format!("/api/v1/commits/{}/restores", c1.id),
            json!({"itemId": MARKER}),
        )
        .await
        .problem(ProblemCode::ValidationFailed);
    assert_eq!(r422.errors[0].pointer, "/itemId");

    api.send(
        Method::POST,
        &format!("/api/v1/commits/{missing_commit}/restores"),
        json!({}),
    )
    .await
    .problem(ProblemCode::NotFound);

    api.send(
        Method::POST,
        &format!("/api/v1/commits/{}/restores", c1.id),
        json!({"itemId": id(1)}), // existing folder -> 409 conflict
    )
    .await
    .problem(ProblemCode::Conflict);

    // Corrupt Chapter.md on disk -> POST /commits returns 409 unreadableContent,
    // and background snapshot sets Workspace.lastSnapshotError, cleared after restore + commit!
    fs::write(api.workspace_dir().join("Book/Chapter.md"), [0xff, 0x00]).unwrap();

    api.send(
        Method::POST,
        "/api/v1/commits",
        json!({"message": format!("Fail {MARKER}")}),
    )
    .await
    .problem(ProblemCode::UnreadableContent);

    // Trigger background snapshot loop once with a short idle timer.
    let (stop_tx, stop_rx) = watch::channel(false);
    let bg = tokio::spawn(Arc::clone(&api.snapshots).run_background_loop(
        api.store.clone(),
        Duration::from_millis(20),
        Duration::from_millis(50),
        stop_rx,
    ));
    api.snapshots.record_mutation();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = stop_tx.send(true);
    let _ = bg.await;

    let ws_err = api.workspace().await;
    assert!(ws_err.has_uncommitted_changes);
    let snap_err = ws_err
        .last_snapshot_error
        .expect("lastSnapshotError populated after background failure");
    assert_eq!(snap_err.code, ProblemCode::UnreadableContent);
    assert_eq!(snap_err.item_ids, vec![id(2)]);

    // Restoring Chapter.md succeeds even while unreadable, and then committing clears lastSnapshotError.
    api.send(
        Method::POST,
        &format!("/api/v1/commits/{}/restores", c1.id),
        json!({"itemId": id(2)}),
    )
    .await
    .json::<CommitRestoreResult>(StatusCode::OK);

    // Edit and commit cleanly -> clears lastSnapshotError to null.
    let cur: DocumentContent = api
        .get(&format!("/api/v1/documents/{}/content", id(2)))
        .await
        .json(StatusCode::OK);
    api.send(
        Method::PUT,
        &format!("/api/v1/documents/{}/content", id(2)),
        json!({"markdown": "Recovered prose.\n", "baseRevision": cur.revision}),
    )
    .await
    .json::<Document>(StatusCode::OK);

    api.send(
        Method::POST,
        "/api/v1/commits",
        json!({"message": "Recovered"}),
    )
    .await
    .json::<Commit>(StatusCode::CREATED);

    let ws_ok = api.workspace().await;
    assert_eq!(ws_ok.last_snapshot_error, None);
    assert!(!ws_ok.has_uncommitted_changes);
}
