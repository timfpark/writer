//! Persisted conversation threads, turns, snapshots, audit, export, revival,
//! cancellation, and deletion tests through the served router.
//!
//! Every title, message, reply, quote, and snapshot carries a synthetic marker;
//! every error response and every captured log line is checked to ensure the
//! marker never appears.

use std::io;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{
    AgentFuture, AgentServices, ModelChatRequest, ModelProvider, ModelReplyStream,
    ModelStreamEvent, PairWriterStatus, PromptMessage, ReplyError, ScriptedStreamOverride,
    UnconfiguredProvider,
};
use writer_api::{
    AuditOutcome, ChatReplyDelta, Problem, ProblemCode, ReadSourceKind, TextSnapshot, Thread,
    ThreadAudit, ThreadExport, ThreadExportFormat, ThreadList, TurnDoneEvent, TurnList,
    TurnStartedEvent, TurnStatus,
};
use writer_provider_scripted::{
    DEFAULT_SCRIPTED_MODEL, ScriptedConfig, ScriptedMode, ScriptedProvider,
};
use writer_storage_fs::FilesystemStore;

const MARKER: &str = "SYNTHETIC-THREADS-MARKER-4d8a1c";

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

fn assert_no_marker_in_logs() {
    let logs = String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned();
    assert!(
        !logs.contains(MARKER),
        "a log line contained the synthetic marker:\n{logs}"
    );
}

fn fast_scripted(mode: ScriptedMode) -> Arc<dyn ModelProvider> {
    Arc::new(ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::from_millis(1),
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::from_millis(1),
        tokens_per_second: 0,
        review_delay: Duration::from_millis(1),
        mode,
        model: DEFAULT_SCRIPTED_MODEL.to_owned(),
        ..ScriptedConfig::default()
    }))
}

async fn open_router(dir: &std::path::Path, provider: Arc<dyn ModelProvider>) -> Router {
    capture_logs();
    let store = Arc::new(FilesystemStore::open(dir).await.unwrap());
    let coordinator = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    writer_api::router_with_agent(
        store.clone(),
        store,
        AgentServices::from_coordinator(coordinator),
    )
}

fn parse_sse(body: &str) -> Vec<(String, String)> {
    let mut events = Vec::new();
    let mut event_name = String::new();
    let mut data_lines = Vec::new();

    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !event_name.is_empty() || !data_lines.is_empty() {
                events.push((
                    std::mem::take(&mut event_name),
                    std::mem::take(&mut data_lines).join("\n"),
                ));
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        if let Some(name) = line.strip_prefix("event:") {
            event_name = name.trim().to_owned();
        } else if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim_start().to_owned());
        }
    }
    if !event_name.is_empty() || !data_lines.is_empty() {
        events.push((event_name, data_lines.join("\n")));
    }
    events
}

fn doc_uuid(n: u32) -> String {
    format!("a1000000-0000-4000-8000-{n:012x}")
}

fn thread_uuid(n: u32) -> String {
    format!("b1000000-0000-4000-8000-{n:012x}")
}

fn turn_uuid(n: u32) -> String {
    format!("c1000000-0000-4000-8000-{n:012x}")
}

fn finding_uuid(n: u32) -> String {
    format!("d1000000-0000-4000-8000-{n:012x}")
}

async fn json_post(router: &Router, path: &str, body: Value) -> (StatusCode, String) {
    let resp = router
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn json_put(router: &Router, path: &str, body: Value) -> (StatusCode, String) {
    let resp = router
        .clone()
        .oneshot(
            Request::put(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn get(router: &Router, path: &str) -> (StatusCode, String) {
    let resp = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn delete(router: &Router, path: &str) -> (StatusCode, String) {
    let resp = router
        .clone()
        .oneshot(Request::delete(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn thread_lifecycle_snapshots_audit_export_and_restart_survival() {
    let dir = TempDir::new().unwrap();
    let router = open_router(dir.path(), fast_scripted(ScriptedMode::Ready)).await;

    // 1. Create thread with findingId -> 201 with Location
    let create_body = json!({
        "threadId": thread_uuid(1),
        "documentId": doc_uuid(1),
        "documentTitle": format!("Harbor Chapter {MARKER}"),
        "title": format!("Opening pacing {MARKER}"),
        "findingId": finding_uuid(1),
        "pinnedFinding": {
            "findingId": finding_uuid(1),
            "agent": "weakProse",
            "quote": format!("The lantern burned very brightly near {MARKER}."),
            "note": format!("Tighten the adverb near {MARKER}."),
            "passages": [{
                "documentId": doc_uuid(1),
                "contentHash": "hash-1",
                "quote": format!("The lantern burned very brightly near {MARKER}.")
            }]
        }
    });
    let resp = router
        .clone()
        .oneshot(
            Request::post("/api/v1/threads")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(create_body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(
        resp.headers()[header::LOCATION],
        format!("/api/v1/threads/{}", thread_uuid(1))
    );
    let created: Thread =
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(created.id, thread_uuid(1));
    assert_eq!(
        created.finding_id.as_deref(),
        Some(finding_uuid(1).as_str())
    );

    // 2. Idempotent create with same findingId and different threadId -> 200 with existing thread
    let (status, body) = json_post(
        &router,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(99),
            "documentId": doc_uuid(1),
            "documentTitle": format!("Harbor Chapter {MARKER}"),
            "findingId": finding_uuid(1)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let existing: Thread = serde_json::from_str(&body).unwrap();
    assert_eq!(existing.id, thread_uuid(1));

    // 3. Stream Turn 1
    let draft = format!(
        "The keeper climbed the stairs twice before lighting the lamp near {MARKER}.\n\nCold rain ticked against the glass.\n"
    );
    let ctx_prose = format!("Tide tables for November near {MARKER}.\n");
    let (status, sse_body) = json_post(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(1)),
        json!({
            "turnId": turn_uuid(1),
            "message": format!("Give me some ideas about how I can improve this text ({MARKER})"),
            "initiator": "findingHandoff",
            "document": {
                "title": format!("Harbor Chapter {MARKER}"),
                "content": draft
            },
            "selection": {
                "text": format!("The keeper climbed the stairs twice before lighting the lamp near {MARKER}.")
            },
            "contextDocuments": [{
                "documentId": doc_uuid(2),
                "title": format!("Tide Notes {MARKER}"),
                "content": ctx_prose
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = parse_sse(&sse_body);
    assert_eq!(events[0].0, "started");
    let started: TurnStartedEvent = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(started.turn_id, turn_uuid(1));
    assert_eq!(started.sequence, 1);
    assert!(!started.continued_against_current_draft);

    let mut streamed = String::new();
    let mut done_ev: Option<TurnDoneEvent> = None;
    for (name, data) in &events[1..] {
        match name.as_str() {
            "delta" => {
                let d: ChatReplyDelta = serde_json::from_str(data).unwrap();
                streamed.push_str(&d.text);
            }
            "done" => {
                done_ev = Some(serde_json::from_str(data).unwrap());
            }
            other => panic!("unexpected event {other}: {data}"),
        }
    }
    let done = done_ev.expect("done event");
    assert!(done.unread);
    assert_eq!(done.turn.status, TurnStatus::Completed);
    assert_eq!(done.turn.assistant_reply, streamed);
    assert_eq!(done.turn.added_documents.len(), 1);

    let doc_source = done
        .turn
        .what_it_read
        .sources
        .iter()
        .find(|s| s.kind == ReadSourceKind::Document)
        .unwrap();
    let snap_id = doc_source.snapshot_id.as_ref().unwrap().clone();
    assert_eq!(snap_id, done.turn.draft_snapshot_id);

    // 4. Verify snapshot, turns, audit, read flag, export, and restart survival
    drop(router);
    let router = open_router(dir.path(), fast_scripted(ScriptedMode::Ready)).await;

    let (status, snap_body) = get(&router, &format!("/api/v1/snapshots/{snap_id}")).await;
    assert_eq!(status, StatusCode::OK);
    let snap: TextSnapshot = serde_json::from_str(&snap_body).unwrap();
    assert_eq!(snap.content, draft);

    let (status, list_body) = get(
        &router,
        &format!("/api/v1/threads?documentId={}&limit=10", doc_uuid(1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list: ThreadList = serde_json::from_str(&list_body).unwrap();
    assert_eq!(list.items.len(), 1);
    assert!(list.items[0].unread);
    assert_eq!(list.next_cursor, None);

    let (status, read_body) = json_put(
        &router,
        &format!("/api/v1/threads/{}/read", thread_uuid(1)),
        json!({ "read": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let read_thread: Thread = serde_json::from_str(&read_body).unwrap();
    assert!(!read_thread.unread);

    let (status, turns_body) = get(
        &router,
        &format!("/api/v1/threads/{}/turns?limit=10", thread_uuid(1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert_eq!(turns.items.len(), 1);

    let (status, audit_body) = get(
        &router,
        &format!("/api/v1/threads/{}/audit", thread_uuid(1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit: ThreadAudit = serde_json::from_str(&audit_body).unwrap();
    assert_eq!(audit.items.len(), 1);
    assert_eq!(audit.items[0].audit.outcome, AuditOutcome::Completed);

    let (status, md_export_body) = get(
        &router,
        &format!("/api/v1/threads/{}/export?format=markdown", thread_uuid(1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let md_export: ThreadExport = serde_json::from_str(&md_export_body).unwrap();
    assert_eq!(md_export.format, ThreadExportFormat::Markdown);
    assert!(md_export.suggested_filename.ends_with(".md"));
    assert!(md_export.content.contains("Opening pacing"));
    assert!(md_export.content.contains("What it read:"));

    let (status, json_export_body) = get(
        &router,
        &format!(
            "/api/v1/threads/{}/export?format=json&includeSnapshots=true",
            thread_uuid(1)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let json_export: ThreadExport = serde_json::from_str(&json_export_body).unwrap();
    assert_eq!(json_export.format, ThreadExportFormat::Json);
    let parsed_export: Value = serde_json::from_str(&json_export.content).unwrap();
    assert_eq!(parsed_export["snapshots"].as_array().unwrap().len(), 2);

    // 5. Invalid pagination query parameters return 400 without echoing marker
    let (status, bad_query) = get(
        &router,
        &format!("/api/v1/threads?cursor=bad-{MARKER}&limit=50"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!bad_query.contains(MARKER));
    let problem: Problem = serde_json::from_str(&bad_query).unwrap();
    assert_eq!(problem.code, ProblemCode::MalformedRequest);
    assert!(problem.errors.is_empty());

    assert_no_marker_in_logs();
}

struct CapturingProvider {
    captured_messages: Arc<Mutex<Vec<Vec<PromptMessage>>>>,
}

impl ModelProvider for CapturingProvider {
    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(async {
            let mode = writer_agent::ModeReadiness {
                ready: true,
                model: Some("capture-model".to_owned()),
                locality: writer_domain::ModelLocality::Local,
                provider: Some("capture".to_owned()),
                sku: None,
                issue: None,
                detail: None,
            };
            PairWriterStatus {
                ready: true,
                provider: Some("capture".to_owned()),
                model: Some("capture-model".to_owned()),
                issue: None,
                detail: None,
                modes: writer_agent::PairWriterModes {
                    conversation: mode.clone(),
                    pause_review: mode.clone(),
                    review: mode,
                },
                runtimes: writer_agent_contract::PairWriterRuntimes::unconfigured(),
                cloud_consent: writer_agent_contract::CloudConsentSnapshot::ungranted(),
                paused: false,
                resume_anyway: false,
                power: writer_agent::RawPowerReading::default()
                    .evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async { Ok(vec!["capture-model".to_owned()]) })
    }

    fn complete_structured(
        &self,
        _request: writer_agent::ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<writer_agent::StructuredCompletion, ReplyError>> {
        Box::pin(async {
            Ok(writer_agent::StructuredCompletion {
                content: "{\"findings\":[]}".to_owned(),
                model: "capture-model".to_owned(),
                metrics: None,
            })
        })
    }

    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        self.captured_messages
            .lock()
            .unwrap()
            .push(request.messages);
        Box::pin(async move {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = tx
                    .send(ModelStreamEvent::Delta("Captured reply.".to_owned()))
                    .await;
                let _ = tx
                    .send(ModelStreamEvent::Done {
                        model: "capture-model".to_owned(),
                        metrics: None,
                    })
                    .await;
            });
            Ok(ModelReplyStream::from_receiver(rx))
        })
    }
}

#[tokio::test]
async fn revived_thread_injects_bounded_diff_on_first_followup_and_preserves_prefix_later() {
    let dir = TempDir::new().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let router = open_router(
        dir.path(),
        Arc::new(CapturingProvider {
            captured_messages: Arc::clone(&captured),
        }),
    )
    .await;

    let (status, _) = json_post(
        &router,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(10),
            "documentId": doc_uuid(10),
            "documentTitle": "Harbor Scene"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let draft_v1 = "First paragraph stays.\n\nThe lantern burned dimly.\n";
    let draft_v2 = "First paragraph stays.\n\nThe lantern hissed in the salt wind.\n";

    // Turn 1 on draft_v1
    let (status, body1) = json_post(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(10)),
        json!({
            "turnId": turn_uuid(10),
            "message": "How does the opening read?",
            "document": { "title": "Harbor Scene", "content": draft_v1 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ev1 = parse_sse(&body1);
    let s1: TurnStartedEvent = serde_json::from_str(&ev1[0].1).unwrap();
    assert!(!s1.continued_against_current_draft);

    // Turn 2 on edited draft_v2 -> revived, injects bounded diff on follow-up user message
    let (status, body2) = json_post(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(10)),
        json!({
            "turnId": turn_uuid(11),
            "message": "Better now?",
            "document": { "title": "Harbor Scene", "content": draft_v2 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ev2 = parse_sse(&body2);
    let s2: TurnStartedEvent = serde_json::from_str(&ev2[0].1).unwrap();
    assert!(s2.continued_against_current_draft);
    assert!(s2.sources.iter().any(|s| s.kind == ReadSourceKind::Diff));

    // Turn 3 on unchanged draft_v2 -> no revival diff, byte-identical prefix with Turn 2!
    let (status, body3) = json_post(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(10)),
        json!({
            "turnId": turn_uuid(12),
            "message": "What about the next beat?",
            "document": { "title": "Harbor Scene", "content": draft_v2 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ev3 = parse_sse(&body3);
    let s3: TurnStartedEvent = serde_json::from_str(&ev3[0].1).unwrap();
    assert!(!s3.continued_against_current_draft);
    assert!(!s3.sources.iter().any(|s| s.kind == ReadSourceKind::Diff));

    let msgs = captured.lock().unwrap();
    assert_eq!(msgs.len(), 3);
    // Diff appears only on Turn 2's final user message, NOT in Turn 2's prefix.
    assert!(!msgs[1][1].content.contains("<draft-changes>"));
    assert!(msgs[1].last().unwrap().content.contains("<draft-changes>"));
    assert!(
        msgs[1]
            .last()
            .unwrap()
            .content
            .contains("The lantern hissed in the salt wind.")
    );
    // Turn 3 keeps byte-identical system + first user document prefix as Turn 2.
    assert_eq!(msgs[2][0], msgs[1][0]);
    assert_eq!(msgs[2][1], msgs[1][1]);
    assert!(!msgs[2].last().unwrap().content.contains("<draft-changes>"));
}

#[tokio::test]
async fn windowed_read_records_distinct_excerpt_and_whole_draft_snapshots() {
    let dir = TempDir::new().unwrap();
    let router = open_router(dir.path(), fast_scripted(ScriptedMode::Ready)).await;

    let (status, _) = json_post(
        &router,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(20),
            "documentId": doc_uuid(20),
            "documentTitle": "Long Novel"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let long_draft: String = (0..20_500)
        .map(|i| format!("word{i}"))
        .collect::<Vec<_>>()
        .join(" ");

    let (status, sse_body) = json_post(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(20)),
        json!({
            "turnId": turn_uuid(20),
            "message": "Check this section.",
            "document": {
                "title": "Long Novel",
                "content": long_draft,
                "cursorOffset": 0
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = parse_sse(&sse_body);
    let done: TurnDoneEvent = serde_json::from_str(&events.last().unwrap().1).unwrap();
    let doc_source = done
        .turn
        .what_it_read
        .sources
        .iter()
        .find(|s| s.kind == ReadSourceKind::Document)
        .unwrap();
    let excerpt_snap_id = doc_source.snapshot_id.as_ref().unwrap();
    assert_ne!(excerpt_snap_id, &done.turn.draft_snapshot_id);

    let (status, excerpt_body) =
        get(&router, &format!("/api/v1/snapshots/{excerpt_snap_id}")).await;
    assert_eq!(status, StatusCode::OK);
    let excerpt: TextSnapshot = serde_json::from_str(&excerpt_body).unwrap();
    assert_eq!(excerpt.word_count, 19_000);

    let (status, full_body) = get(
        &router,
        &format!("/api/v1/snapshots/{}", done.turn.draft_snapshot_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let full: TextSnapshot = serde_json::from_str(&full_body).unwrap();
    assert_eq!(full.word_count, 20_500);
}

struct GatedProvider {
    first_sent: Arc<Notify>,
    release: Arc<Notify>,
}

impl ModelProvider for GatedProvider {
    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(async {
            let mode = writer_agent::ModeReadiness {
                ready: true,
                model: Some("gated-model".to_owned()),
                locality: writer_domain::ModelLocality::Local,
                provider: Some("gated".to_owned()),
                sku: None,
                issue: None,
                detail: None,
            };
            PairWriterStatus {
                ready: true,
                provider: Some("gated".to_owned()),
                model: Some("gated-model".to_owned()),
                issue: None,
                detail: None,
                modes: writer_agent::PairWriterModes {
                    conversation: mode.clone(),
                    pause_review: mode.clone(),
                    review: mode,
                },
                runtimes: writer_agent_contract::PairWriterRuntimes::unconfigured(),
                cloud_consent: writer_agent_contract::CloudConsentSnapshot::ungranted(),
                paused: false,
                resume_anyway: false,
                power: writer_agent::RawPowerReading::default()
                    .evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async { Ok(vec!["gated-model".to_owned()]) })
    }

    fn complete_structured(
        &self,
        _request: writer_agent::ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<writer_agent::StructuredCompletion, ReplyError>> {
        Box::pin(async {
            Ok(writer_agent::StructuredCompletion {
                content: "{\"findings\":[]}".to_owned(),
                model: "gated-model".to_owned(),
                metrics: None,
            })
        })
    }

    fn stream_chat(
        &self,
        _request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        let first_sent = Arc::clone(&self.first_sent);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = tx
                    .send(ModelStreamEvent::Delta("Partial ".to_owned()))
                    .await;
                first_sent.notify_one();
                tokio::select! {
                    () = tx.closed() => return,
                    () = release.notified() => {}
                }
                let _ = tx
                    .send(ModelStreamEvent::Delta("finished.".to_owned()))
                    .await;
                let _ = tx
                    .send(ModelStreamEvent::Done {
                        model: "gated-model".to_owned(),
                        metrics: None,
                    })
                    .await;
            });
            Ok(ModelReplyStream::from_receiver(rx))
        })
    }

    fn uses_prompt_template(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn conflict_on_concurrent_turn_explicit_stop_and_sse_disconnect_completion() {
    let dir = TempDir::new().unwrap();
    let first_sent = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let router = open_router(
        dir.path(),
        Arc::new(GatedProvider {
            first_sent: Arc::clone(&first_sent),
            release: Arc::clone(&release),
        }),
    )
    .await;

    for n in [30u32, 31u32] {
        let (status, _) = json_post(
            &router,
            "/api/v1/threads",
            json!({
                "threadId": thread_uuid(n),
                "documentId": doc_uuid(30),
                "documentTitle": "Harbor"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    // Start turn in thread 30 and leave the response streaming.
    let resp1 = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{}/turns", thread_uuid(30)))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "turnId": turn_uuid(30),
                        "message": "First stream",
                        "document": { "title": "Harbor", "content": "Prose.\n" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), first_sent.notified())
        .await
        .expect("first delta sent");
    // Give the coordinator a moment to ingest the first delta into reply buffer.
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Concurrent turn in thread 31 gets 409 conflict.
    let (status, conflict_body) = json_post(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(31)),
        json!({
            "turnId": turn_uuid(31),
            "message": "Concurrent stream",
            "document": { "title": "Harbor", "content": "Prose.\n" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let conflict_problem: Problem = serde_json::from_str(&conflict_body).unwrap();
    assert_eq!(conflict_problem.code, ProblemCode::Conflict);

    // Explicit Stop via DELETE /stream -> 204 and persists partial reply as `stopped`.
    let (status, _) = delete(
        &router,
        &format!("/api/v1/threads/{}/stream", thread_uuid(30)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    drop(resp1);

    let (status, turns_body) = get(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(30)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert_eq!(turns.items[0].status, TurnStatus::Stopped);
    assert_eq!(turns.items[0].assistant_reply, "Partial ");

    // Now start turn in thread 31, immediately drop the SSE connection (disconnect),
    // release the model, and verify it finishes in the background with unread = true!
    let resp2 = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{}/turns", thread_uuid(31)))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "turnId": turn_uuid(32),
                        "message": "Finish after disconnect",
                        "document": { "title": "Harbor", "content": "Prose.\n" }
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), first_sent.notified())
        .await
        .expect("second stream started");
    drop(resp2);
    release.notify_one();

    // Poll until background turn completes.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (_, t_body) = get(&router, &format!("/api/v1/threads/{}", thread_uuid(31))).await;
        let t: Thread = serde_json::from_str(&t_body).unwrap();
        if !t.streaming {
            assert!(t.unread);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background turn did not finish after SSE disconnect"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (_, turns_body) = get(
        &router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(31)),
    )
    .await;
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert_eq!(turns.items[0].status, TurnStatus::Completed);
    assert_eq!(turns.items[0].assistant_reply, "Partial finished.");
}

#[tokio::test]
async fn document_delete_marks_threads_deleted_and_thread_delete_gcs_snapshots_safely() {
    let dir = TempDir::new().unwrap();
    let router = open_router(dir.path(), fast_scripted(ScriptedMode::Ready)).await;

    // Create two workspace documents.
    let doc1_text = format!("Document one prose near {MARKER}.\n");
    let doc2_text = format!("Document two prose near {MARKER}.\n");
    for (n, text) in [(40u32, &doc1_text), (41u32, &doc2_text)] {
        let (status, _) = json_post(
            &router,
            "/api/v1/documents",
            json!({
                "documentId": doc_uuid(n),
                "parentId": null,
                "beforeId": null,
                "title": format!("Doc {n}"),
                "markdown": text
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    // Create a thread on doc 40 and a thread on doc 41, and run a turn on each.
    for (n, text) in [(40u32, &doc1_text), (41u32, &doc2_text)] {
        let (status, _) = json_post(
            &router,
            "/api/v1/threads",
            json!({
                "threadId": thread_uuid(n),
                "documentId": doc_uuid(n),
                "documentTitle": format!("Doc {n}")
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, _) = json_post(
            &router,
            &format!("/api/v1/threads/{}/turns", thread_uuid(n)),
            json!({
                "turnId": turn_uuid(n),
                "message": "Review.",
                "document": { "title": format!("Doc {n}"), "content": text }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (_, t40_body) = get(&router, &format!("/api/v1/threads/{}", thread_uuid(40))).await;
    let t40: Thread = serde_json::from_str(&t40_body).unwrap();
    let snap40 = t40.last_turn_draft_snapshot_id.unwrap();

    // Deleting doc 40 marks thread 40 `documentDeleted = true` and keeps its snapshot readable.
    let (status, _) = delete(&router, &format!("/api/v1/documents/{}", doc_uuid(40))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, t40_after) = get(&router, &format!("/api/v1/threads/{}", thread_uuid(40))).await;
    let t40_after: Thread = serde_json::from_str(&t40_after).unwrap();
    assert!(t40_after.document_deleted);

    let (status, snap_body) = get(&router, &format!("/api/v1/snapshots/{snap40}")).await;
    assert_eq!(status, StatusCode::OK);
    let snap: TextSnapshot = serde_json::from_str(&snap_body).unwrap();
    assert_eq!(snap.content, doc1_text);

    // Deleting thread 41 removes its snapshot while leaving doc 41 completely untouched.
    let (_, t41_body) = get(&router, &format!("/api/v1/threads/{}", thread_uuid(41))).await;
    let t41: Thread = serde_json::from_str(&t41_body).unwrap();
    let snap41 = t41.last_turn_draft_snapshot_id.unwrap();

    let (status, _) = delete(&router, &format!("/api/v1/threads/{}", thread_uuid(41))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = get(&router, &format!("/api/v1/snapshots/{snap41}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, doc41_body) = get(
        &router,
        &format!("/api/v1/documents/{}/content", doc_uuid(41)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(doc41_body.contains(&doc2_text.replace('\n', "\\n")));

    assert_no_marker_in_logs();
}

#[tokio::test]
async fn failed_mid_stream_and_unconfigured_provider_preserve_privacy_and_persist_failures() {
    // 1. Unconfigured provider returns 503 without persisting an orphan turn or leaking marker.
    let dir1 = TempDir::new().unwrap();
    let unconf = open_router(dir1.path(), Arc::new(UnconfiguredProvider)).await;
    let (status, _) = json_post(
        &unconf,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(50),
            "documentId": doc_uuid(50),
            "documentTitle": format!("Secret {MARKER}")
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, err_body) = json_post(
        &unconf,
        &format!("/api/v1/threads/{}/turns", thread_uuid(50)),
        json!({
            "turnId": turn_uuid(50),
            "message": format!("Question {MARKER}"),
            "document": {
                "title": format!("Secret {MARKER}"),
                "content": format!("Prose {MARKER}")
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!err_body.contains(MARKER));
    let (_, turns_body) = get(
        &unconf,
        &format!("/api/v1/threads/{}/turns", thread_uuid(50)),
    )
    .await;
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert!(turns.items.is_empty());

    // 2. FailMidStream persists status=failed, errorCode=upstreamFailed, and partial reply.
    let dir2 = TempDir::new().unwrap();
    let failing = open_router(dir2.path(), fast_scripted(ScriptedMode::FailMidStream)).await;
    let (status, _) = json_post(
        &failing,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(51),
            "documentId": doc_uuid(51),
            "documentTitle": format!("Secret {MARKER}")
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, sse_body) = json_post(
        &failing,
        &format!("/api/v1/threads/{}/turns", thread_uuid(51)),
        json!({
            "turnId": turn_uuid(51),
            "message": format!("Question {MARKER}"),
            "document": {
                "title": format!("Secret {MARKER}"),
                "content": format!("The keeper climbed the stairs near {MARKER}.\n")
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = parse_sse(&sse_body);
    let error_ev = events
        .iter()
        .find(|(k, _)| k == "error")
        .expect("error event");
    assert!(!error_ev.1.contains(MARKER));
    let problem: Problem = serde_json::from_str(&error_ev.1).unwrap();
    assert_eq!(problem.code, ProblemCode::UpstreamFailed);

    let (_, turns_body) = get(
        &failing,
        &format!("/api/v1/threads/{}/turns", thread_uuid(51)),
    )
    .await;
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert_eq!(turns.items.len(), 1);
    assert_eq!(turns.items[0].status, TurnStatus::Failed);
    assert_eq!(turns.items[0].error_code, Some(ProblemCode::UpstreamFailed));
    assert!(!turns.items[0].assistant_reply.is_empty());

    // 3. Reusing an existing turnId returns 409 conflict and leaves the original turn intact.
    let (status, dup_body) = json_post(
        &failing,
        &format!("/api/v1/threads/{}/turns", thread_uuid(51)),
        json!({
            "turnId": turn_uuid(51),
            "message": "Duplicate turnId retry",
            "document": {
                "title": "Harbor",
                "content": "The keeper climbed the stairs.\n"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let dup_problem: Problem = serde_json::from_str(&dup_body).unwrap();
    assert_eq!(dup_problem.code, ProblemCode::Conflict);
    let (_, turns_after_dup) = get(
        &failing,
        &format!("/api/v1/threads/{}/turns", thread_uuid(51)),
    )
    .await;
    let turns_after: TurnList = serde_json::from_str(&turns_after_dup).unwrap();
    assert_eq!(turns_after.items.len(), 1);
    assert_eq!(turns_after.items[0].id, turn_uuid(51));
    assert_eq!(turns_after.items[0].status, TurnStatus::Failed);

    assert_no_marker_in_logs();
}

struct OverrideCapturingProvider {
    provider_name: &'static str,
    captured: Arc<Mutex<Vec<Option<ScriptedStreamOverride>>>>,
}

impl ModelProvider for OverrideCapturingProvider {
    fn provider_name(&self) -> Option<&'static str> {
        Some(self.provider_name)
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        let name = self.provider_name.to_owned();
        Box::pin(async move {
            let mode = writer_agent::ModeReadiness {
                ready: true,
                model: Some("capture-model".to_owned()),
                locality: writer_domain::ModelLocality::Local,
                provider: Some(name.clone()),
                sku: None,
                issue: None,
                detail: None,
            };
            PairWriterStatus {
                ready: true,
                provider: Some(name),
                model: Some("capture-model".to_owned()),
                issue: None,
                detail: None,
                modes: writer_agent::PairWriterModes {
                    conversation: mode.clone(),
                    pause_review: mode.clone(),
                    review: mode,
                },
                runtimes: writer_agent_contract::PairWriterRuntimes::unconfigured(),
                cloud_consent: writer_agent_contract::CloudConsentSnapshot::ungranted(),
                paused: false,
                resume_anyway: false,
                power: writer_agent::RawPowerReading::default()
                    .evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async { Ok(vec!["capture-model".to_owned()]) })
    }

    fn complete_structured(
        &self,
        _request: writer_agent::ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<writer_agent::StructuredCompletion, ReplyError>> {
        Box::pin(async {
            Ok(writer_agent::StructuredCompletion {
                content: "{\"findings\":[]}".to_owned(),
                model: "capture-model".to_owned(),
                metrics: None,
            })
        })
    }

    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        self.captured
            .lock()
            .unwrap()
            .push(request.scripted_override);
        Box::pin(async move {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = tx
                    .send(ModelStreamEvent::Delta("Captured reply.".to_owned()))
                    .await;
                let _ = tx
                    .send(ModelStreamEvent::Done {
                        model: "capture-model".to_owned(),
                        metrics: None,
                    })
                    .await;
            });
            Ok(ModelReplyStream::from_receiver(rx))
        })
    }
}

#[tokio::test]
async fn scripted_pacing_headers_apply_only_to_scripted_provider_and_cap_first_token_delay() {
    // 1. Scripted provider receives parsed & capped headers, and None when omitted.
    let scripted_dir = TempDir::new().unwrap();
    let scripted_captured = Arc::new(Mutex::new(Vec::new()));
    let scripted_router = open_router(
        scripted_dir.path(),
        Arc::new(OverrideCapturingProvider {
            provider_name: "scripted",
            captured: Arc::clone(&scripted_captured),
        }),
    )
    .await;

    let (status, _) = json_post(
        &scripted_router,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(60),
            "documentId": doc_uuid(60),
            "documentTitle": "Harbor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let req = Request::post(format!("/api/v1/threads/{}/turns", thread_uuid(60)))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-writer-scripted-first-token-ms", "25000")
        .header("x-writer-scripted-tokens-per-sec", "50")
        .body(Body::from(
            json!({
                "turnId": turn_uuid(60),
                "message": "Check pacing",
                "document": {
                    "title": "Harbor",
                    "content": "The tide rose over the pier.\n"
                }
            })
            .to_string(),
        ))
        .unwrap();
    let resp = scripted_router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = to_bytes(resp.into_body(), usize::MAX).await.unwrap();

    let (status, _) = json_post(
        &scripted_router,
        &format!("/api/v1/threads/{}/turns", thread_uuid(60)),
        json!({
            "turnId": turn_uuid(61),
            "message": "Follow-up without headers",
            "document": {
                "title": "Harbor",
                "content": "The tide rose over the pier.\n"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(
        *scripted_captured.lock().unwrap(),
        vec![
            Some(ScriptedStreamOverride {
                first_token_delay: Some(Duration::from_millis(10_000)),
                tokens_per_second: Some(50),
            }),
            None,
        ]
    );

    // 2. Non-scripted (ollama) provider ignores per-request scripted pacing headers.
    let ollama_dir = TempDir::new().unwrap();
    let ollama_captured = Arc::new(Mutex::new(Vec::new()));
    let ollama_router = open_router(
        ollama_dir.path(),
        Arc::new(OverrideCapturingProvider {
            provider_name: "ollama",
            captured: Arc::clone(&ollama_captured),
        }),
    )
    .await;

    let (status, _) = json_post(
        &ollama_router,
        "/api/v1/threads",
        json!({
            "threadId": thread_uuid(62),
            "documentId": doc_uuid(62),
            "documentTitle": "Harbor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let req = Request::post(format!("/api/v1/threads/{}/turns", thread_uuid(62)))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-writer-scripted-first-token-ms", "120")
        .header("x-writer-scripted-tokens-per-sec", "30")
        .body(Body::from(
            json!({
                "turnId": turn_uuid(62),
                "message": "Check ollama ignores headers",
                "document": {
                    "title": "Harbor",
                    "content": "The tide rose over the pier.\n"
                }
            })
            .to_string(),
        ))
        .unwrap();
    let resp = ollama_router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = to_bytes(resp.into_body(), usize::MAX).await.unwrap();

    assert_eq!(*ollama_captured.lock().unwrap(), vec![None]);
}
