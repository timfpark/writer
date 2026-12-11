//! Integration tests for ADR 0013 and ADR 0014 background review SSE streams,
//! persisted findings, dismissals, audit records, Pause, OS power policy,
//! quietness gates, edit-aware cancellation, chat preemption, and zero-prose
//! privacy.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{
    AgentFuture, AgentServices, FixedPowerMonitor, ModelChatRequest, ModelProvider,
    ModelReplyStream, ModelStreamEvent, ModelStructuredRequest, PairWriterStatus, PowerSource,
    RawPowerReading, ReplyError, StructuredCompletion,
};
use writer_api::{
    AuditRecord, Dismissal, DismissalList, Document, DocumentFindings, PairWriterPauseStatus,
    PairWriterStatus as ApiPairWriterStatus, Problem, ReviewDoneEvent, ReviewDoneStatus,
    ReviewFindingEvent,
};
use writer_kit::sha256_hex;
use writer_provider_ollama::{OllamaConfig, OllamaProvider};
use writer_provider_scripted::{ScriptedConfig, ScriptedProvider};
use writer_storage_fs::FilesystemStore;

fn router_with_agent(
    store: Arc<FilesystemStore>,
    agent_store: Arc<FilesystemStore>,
    agent: Arc<AgentCoordinator>,
) -> axum::Router {
    writer_api::router_with_agent(store, agent_store, AgentServices::from_coordinator(agent))
}

const SYNTHETIC_MARKER: &str = "SYNTHETIC-REVIEW-MARKER-Q7M4";

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> Self::Writer {
        BufferWriter(Arc::clone(&self.0))
    }
}

fn synthetic_long_scene() -> (String, Vec<(String, String, String)>) {
    // 170+ words across 5 synthetic paragraphs triggering all 5 scripted pause agents.
    let p1 = "Mara climbed the slate stairwell with a very bright brass lantern in her left hand while salt fog curled beneath the timber beams of the watchtower and the iron bell struck nine across the harbor channel below the stone seawall.";
    let p2 = "She lifted the heavy ledger from the cedar drawer and checked every numbered stamp along the margin. She lifted the brass key from her pocket before stepping toward the casement window to watch the ferry slip clear of the outer pier.";
    let p3 = "Beside the damp chart table, the harbor clerk watched the rain sweep across the jetty as the narrow wooden hull vanished into the gray squall beyond the breakwater stones while the wind rattled the latch.";
    let p4 = "Later he told his cousin that he had kept the wax-sealed parcel hidden beneath the oak stair since Tuesday evening, though nobody at the pier knew what lay inside or why the lock had been pried open before dawn.";
    let p5 = "Yesterday the ferryman waited near the boathouse door and listens carefully to the creak of wet mooring lines as the tide turns along the stone pilings while lanterns bob across the dark water.";

    let content = format!("{p1}\n\n{p2}\n\n{p3}\n\n{p4}\n\n{p5}\n");
    let passages = vec![
        ("p-1".to_owned(), p1.to_owned(), sha256_hex(p1.as_bytes())),
        ("p-2".to_owned(), p2.to_owned(), sha256_hex(p2.as_bytes())),
        ("p-3".to_owned(), p3.to_owned(), sha256_hex(p3.as_bytes())),
        ("p-4".to_owned(), p4.to_owned(), sha256_hex(p4.as_bytes())),
        ("p-5".to_owned(), p5.to_owned(), sha256_hex(p5.as_bytes())),
    ];
    (content, passages)
}

fn parse_sse_events(body: &str) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut current_event = String::new();
    let mut data_lines = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            if !data_lines.is_empty() {
                let raw = data_lines.join("\n");
                if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                    events.push((std::mem::take(&mut current_event), val));
                }
                data_lines.clear();
            }
            continue;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            current_event = ev.trim().to_owned();
        } else if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim().to_owned());
        }
    }
    if !data_lines.is_empty() {
        let raw = data_lines.join("\n");
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            events.push((current_event, val));
        }
    }
    events
}

async fn json_request(
    router: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = match body {
        Some(val) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(val.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Counts structured LLM calls and returns scripted findings so tests can prove
/// unchanged text makes zero model calls and deterministically gate in-flight reviews.
struct CountingProvider {
    calls: Arc<AtomicUsize>,
    response_json: String,
    delay: Duration,
    entered: Option<Arc<Notify>>,
    release: Option<Arc<Notify>>,
    review_entered: Option<Arc<Notify>>,
    review_release: Option<Arc<Notify>>,
}

impl ModelProvider for CountingProvider {
    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(async {
            let mode = writer_agent::ModeReadiness {
                ready: true,
                model: Some("counting-model".to_owned()),
                locality: writer_domain::ModelLocality::Local,
                provider: Some("counting".to_owned()),
                sku: None,
                issue: None,
                detail: None,
            };
            PairWriterStatus {
                ready: true,
                provider: Some("counting".to_owned()),
                model: Some("counting-model".to_owned()),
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
                power: RawPowerReading::default().evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async { Ok(vec!["counting-model".to_owned()]) })
    }

    fn stream_chat(
        &self,
        _request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        let entered = self.entered.clone();
        let release = self.release.clone();
        Box::pin(async move {
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = tx.send(ModelStreamEvent::Delta("Advice ".to_owned())).await;
                if let Some(notify) = entered {
                    notify.notify_one();
                }
                if let Some(gate) = release {
                    gate.notified().await;
                }
                let _ = tx
                    .send(ModelStreamEvent::Done {
                        model: "counting-model".to_owned(),
                        metrics: None,
                    })
                    .await;
            });
            Ok(ModelReplyStream::from_receiver(rx))
        })
    }

    fn complete_structured(
        &self,
        _request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let delay = self.delay;
        let content = self.response_json.clone();
        let review_entered = self.review_entered.clone();
        let review_release = self.review_release.clone();
        Box::pin(async move {
            if let Some(notify) = review_entered {
                notify.notify_one();
            }
            if let Some(gate) = review_release {
                gate.notified().await;
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(StructuredCompletion {
                content,
                model: "counting-model".to_owned(),
                metrics: None,
            })
        })
    }
}

#[tokio::test]
async fn reviewing_unchanged_text_makes_zero_model_calls_even_after_restart() {
    let dir = TempDir::new().unwrap();
    let doc_id = "11111111-1111-4111-8111-111111111111";
    let (content, passages) = synthetic_long_scene();
    let calls = Arc::new(AtomicUsize::new(0));
    let response_json = json!({
        "findings": [{
            "kind": "weak-prose",
            "text": "Replace the weak intensifier with a sharper image.",
            "passages": [{
                "document": doc_id,
                "quote": "a very bright brass lantern"
            }]
        }]
    })
    .to_string();

    let payload = json!({
        "title": "Harbor Scene",
        "content": content,
        "passages": passages.iter().enumerate().map(|(i, (id, text, hash))| json!({
            "passageId": id,
            "index": i,
            "blockKind": "paragraph",
            "text": text,
            "contentHash": hash,
        })).collect::<Vec<_>>()
    });

    // First review calls the model once, streams the finding, and persists it.
    {
        let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
        let provider = Arc::new(CountingProvider {
            calls: Arc::clone(&calls),
            response_json: response_json.clone(),
            delay: Duration::ZERO,
            entered: None,
            release: None,
            review_entered: None,
            review_release: None,
        });
        let agent = Arc::new(AgentCoordinator::new(
            store.clone(),
            store.clone(),
            provider,
            PromptRegistry::embedded(),
        ));
        let app = router_with_agent(store.clone(), store, agent);

        let (status, body) = json_request(
            &app,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let events = parse_sse_events(&body);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0, "finding");
        let finding_ev: ReviewFindingEvent = serde_json::from_value(events[0].1.clone()).unwrap();
        assert_eq!(finding_ev.anchor.quote, "a very bright brass lantern");
        assert_eq!(finding_ev.anchor.passage_id.as_deref(), Some("p-1"));
        assert_eq!(events[1].0, "done");
        let done_ev: ReviewDoneEvent = serde_json::from_value(events[1].1.clone()).unwrap();
        assert_eq!(done_ev.status, ReviewDoneStatus::Completed);
        assert_eq!(done_ev.findings_count, 1);

        // Reviewing the exact same unchanged text again makes zero model calls.
        let (status2, body2) = json_request(
            &app,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status2, StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let events2 = parse_sse_events(&body2);
        assert_eq!(events2.len(), 1);
        assert_eq!(events2[0].0, "done");

        // Persisted findings and audit are readable with zero model calls.
        let (f_status, f_body) = json_request(
            &app,
            "GET",
            &format!("/api/v1/documents/{doc_id}/findings"),
            None,
        )
        .await;
        assert_eq!(f_status, StatusCode::OK);
        let listed: DocumentFindings = serde_json::from_str(&f_body).unwrap();
        assert_eq!(listed.items.len(), 1);
        assert!(listed.reader_reaction.is_none());

        let (a_status, a_body) = json_request(
            &app,
            "GET",
            &format!("/api/v1/findings/{}/audit", listed.items[0].id),
            None,
        )
        .await;
        assert_eq!(a_status, StatusCode::OK);
        let audit: AuditRecord = serde_json::from_str(&a_body).unwrap();
        assert!(audit.prompt_digest.is_some());
    }

    // Reopen store (simulated restart): reviewing unchanged text still makes zero model calls.
    {
        let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
        let provider = Arc::new(CountingProvider {
            calls: Arc::clone(&calls),
            response_json,
            delay: Duration::ZERO,
            entered: None,
            release: None,
            review_entered: None,
            review_release: None,
        });
        let agent = Arc::new(AgentCoordinator::new(
            store.clone(),
            store.clone(),
            provider,
            PromptRegistry::embedded(),
        ));
        let app = router_with_agent(store.clone(), store, agent);

        let (status, _) = json_request(
            &app,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn edit_outside_keeps_review_running_edit_inside_cancels_and_chat_preempts() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let doc_id = "22222222-2222-4222-8222-222222222222";
    let (content, passages) = synthetic_long_scene();

    let review_entered = Arc::new(Notify::new());
    let review_release = Arc::new(Notify::new());
    let provider = Arc::new(CountingProvider {
        calls: Arc::new(AtomicUsize::new(0)),
        response_json: json!({
            "findings": [{
                "kind": "weak-prose",
                "text": "Tighten the weak intensifier.",
                "passages": [{
                    "document": doc_id,
                    "quote": "a very bright brass lantern"
                }]
            }]
        })
        .to_string(),
        delay: Duration::ZERO,
        entered: None,
        release: None,
        review_entered: Some(Arc::clone(&review_entered)),
        review_release: Some(Arc::clone(&review_release)),
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store, agent);

    // Create the document in the workspace store so PUT /content can save edits to it.
    let (c_status, c_body) = json_request(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": content,
        })),
    )
    .await;
    assert_eq!(c_status, StatusCode::CREATED);
    let doc: Document = serde_json::from_str(&c_body).unwrap();

    // 1. Edit OUTSIDE passage p-1 leaves the in-flight review of p-1 running to completion.
    let review_p1 = json!({
        "title": "Harbor Scene",
        "content": content,
        "passages": [{
            "passageId": passages[0].0,
            "index": 0,
            "blockKind": "paragraph",
            "text": passages[0].1,
            "contentHash": passages[0].2,
        }]
    });
    let app_rev1 = app.clone();
    let review_task = tokio::spawn(async move {
        json_request(
            &app_rev1,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(review_p1),
        )
        .await
    });
    review_entered.notified().await;

    let edited_outside = content.replace("breakwater stones", "granite breakwater stones");
    let (s_status, s_body) = json_request(
        &app,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": edited_outside,
            "baseRevision": doc.revision,
        })),
    )
    .await;
    assert_eq!(s_status, StatusCode::OK);
    let doc: Document = serde_json::from_str(&s_body).unwrap();

    review_release.notify_one();
    let (r1_status, r1_body) = review_task.await.unwrap();
    assert_eq!(r1_status, StatusCode::OK);
    let events1 = parse_sse_events(&r1_body);
    let done1: ReviewDoneEvent = serde_json::from_value(events1.last().unwrap().1.clone()).unwrap();
    assert_eq!(done1.status, ReviewDoneStatus::Completed);
    assert!(done1.findings_count >= 1);

    // 2. Edit INSIDE passage p-2 (mid-paragraph replacement) cancels the in-flight review.
    let review_p2 = json!({
        "title": "Harbor Scene",
        "content": edited_outside,
        "passages": [{
            "passageId": passages[1].0,
            "index": 1,
            "blockKind": "paragraph",
            "text": passages[1].1,
            "contentHash": passages[1].2,
        }]
    });
    let app_rev2 = app.clone();
    let review_task2 = tokio::spawn(async move {
        json_request(
            &app_rev2,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(review_p2),
        )
        .await
    });
    review_entered.notified().await;

    let edited_inside = edited_outside.replace("heavy ledger", "waterlogged brass ledger");
    let (s2_status, s2_body) = json_request(
        &app,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": edited_inside,
            "baseRevision": doc.revision,
        })),
    )
    .await;
    assert_eq!(s2_status, StatusCode::OK);
    let doc: Document = serde_json::from_str(&s2_body).unwrap();

    let (r2_status, r2_body) = review_task2.await.unwrap();
    assert_eq!(r2_status, StatusCode::OK);
    let events2 = parse_sse_events(&r2_body);
    let done2: ReviewDoneEvent = serde_json::from_value(events2.last().unwrap().1.clone()).unwrap();
    assert_eq!(done2.status, ReviewDoneStatus::Preempted);
    assert_eq!(done2.findings_count, 0);

    // 3. Appending to the end of reviewed passage p-4 cancels the in-flight review
    //    even though the old text remains a prefix substring.
    let review_p4 = json!({
        "title": "Harbor Scene",
        "content": edited_inside,
        "passages": [{
            "passageId": passages[3].0,
            "index": 3,
            "blockKind": "paragraph",
            "text": passages[3].1,
            "contentHash": passages[3].2,
        }]
    });
    let app_rev3 = app.clone();
    let review_task3 = tokio::spawn(async move {
        json_request(
            &app_rev3,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(review_p4),
        )
        .await
    });
    review_entered.notified().await;

    let appended_inside = edited_inside.replace(
        &passages[3].1,
        &format!("{} Rain hammered the shutters.", passages[3].1),
    );
    let (s3_status, _s3_body) = json_request(
        &app,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": appended_inside,
            "baseRevision": doc.revision,
        })),
    )
    .await;
    assert_eq!(s3_status, StatusCode::OK);

    let (r3_status, r3_body) = review_task3.await.unwrap();
    assert_eq!(r3_status, StatusCode::OK);
    let events3 = parse_sse_events(&r3_body);
    let done3: ReviewDoneEvent = serde_json::from_value(events3.last().unwrap().1.clone()).unwrap();
    assert_eq!(done3.status, ReviewDoneStatus::Preempted);
    assert_eq!(done3.findings_count, 0);

    // 4. Starting a chat turn preempts an in-flight review and blocks reviews until
    //    the reply ends; afterward, review resumes normally.
    let dir2 = TempDir::new().unwrap();
    let store2 = Arc::new(FilesystemStore::open(dir2.path()).await.unwrap());
    let chat_entered = Arc::new(Notify::new());
    let chat_release = Arc::new(Notify::new());
    let rev2_entered = Arc::new(Notify::new());
    let rev2_release = Arc::new(Notify::new());
    let gated_provider = Arc::new(CountingProvider {
        calls: Arc::new(AtomicUsize::new(0)),
        response_json: json!({
            "findings": [{
                "kind": "pov-tense",
                "text": "Tense drifts into present.",
                "passages": [{
                    "document": doc_id,
                    "quote": "waited near the boathouse door and listens carefully"
                }]
            }]
        })
        .to_string(),
        delay: Duration::ZERO,
        entered: Some(Arc::clone(&chat_entered)),
        release: Some(Arc::clone(&chat_release)),
        review_entered: Some(Arc::clone(&rev2_entered)),
        review_release: Some(Arc::clone(&rev2_release)),
    });
    let agent2 = Arc::new(AgentCoordinator::new(
        store2.clone(),
        store2.clone(),
        gated_provider,
        PromptRegistry::embedded(),
    ));
    let app2 = router_with_agent(store2.clone(), store2, agent2);

    let thread_id = "33333333-3333-4333-8333-333333333333";
    let (t_status, _) = json_request(
        &app2,
        "POST",
        "/api/v1/threads",
        Some(json!({
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": "Harbor Scene",
        })),
    )
    .await;
    assert_eq!(t_status, StatusCode::CREATED);

    let review_p5 = json!({
        "title": "Harbor Scene",
        "content": content,
        "passages": [{
            "passageId": passages[4].0,
            "index": 4,
            "blockKind": "paragraph",
            "text": passages[4].1,
            "contentHash": passages[4].2,
        }]
    });

    // Launch review and wait until it is deterministically inside the model call,
    // then preempt it with a chat turn.
    let app2_rev = app2.clone();
    let rev_payload_clone = review_p5.clone();
    let preempted_rev = tokio::spawn(async move {
        json_request(
            &app2_rev,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(rev_payload_clone),
        )
        .await
    });
    rev2_entered.notified().await;

    let app2_chat = app2.clone();
    let content_for_chat = content.clone();
    let chat_task = tokio::spawn(async move {
        json_request(
            &app2_chat,
            "POST",
            &format!("/api/v1/threads/{thread_id}/turns"),
            Some(json!({
                "turnId": "44444444-4444-4444-8444-444444444444",
                "message": "How can I tighten the ending?",
                "document": {
                    "title": "Harbor Scene",
                    "content": content_for_chat,
                }
            })),
        )
        .await
    });

    // Wait for chat to start streaming; the in-flight review must already be preempted.
    chat_entered.notified().await;
    let (_, preempted_body) = preempted_rev.await.unwrap();
    let evs = parse_sse_events(&preempted_body);
    let done: ReviewDoneEvent = serde_json::from_value(evs.last().unwrap().1.clone()).unwrap();
    assert_eq!(done.status, ReviewDoneStatus::Preempted);

    // While chat is still streaming, a new review stops immediately as preempted.
    let (_, during_chat_body) = json_request(
        &app2,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(review_p5.clone()),
    )
    .await;
    let during_evs = parse_sse_events(&during_chat_body);
    let during_done: ReviewDoneEvent =
        serde_json::from_value(during_evs.last().unwrap().1.clone()).unwrap();
    assert_eq!(during_done.status, ReviewDoneStatus::Preempted);

    // Release chat reply; once it finishes, review resumes and completes normally.
    chat_release.notify_one();
    let (chat_status, _) = chat_task.await.unwrap();
    assert_eq!(chat_status, StatusCode::OK);

    let app2_after = app2.clone();
    let after_task = tokio::spawn(async move {
        json_request(
            &app2_after,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(review_p5),
        )
        .await
    });
    rev2_entered.notified().await;
    rev2_release.notify_one();
    let (_, after_chat_body) = after_task.await.unwrap();
    let after_evs = parse_sse_events(&after_chat_body);
    let after_done: ReviewDoneEvent =
        serde_json::from_value(after_evs.last().unwrap().1.clone()).unwrap();
    assert_eq!(after_done.status, ReviewDoneStatus::Completed);
    assert_eq!(after_done.findings_count, 1);
}

#[tokio::test]
async fn pause_low_battery_dismissals_and_quietness_gates_work_end_to_end() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let power = Arc::new(FixedPowerMonitor::ac());
    let provider = Arc::new(ScriptedProvider::new(ScriptedConfig {
        review_delay: Duration::from_millis(10),
        ..ScriptedConfig::default()
    }));
    let agent = Arc::new(AgentCoordinator::new_with_power(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
        power.clone(),
    ));
    let app = router_with_agent(store.clone(), store, agent);

    let doc_id = "55555555-5555-4555-8555-555555555555";
    let (content, passages) = synthetic_long_scene();

    // 1. Short document (<150 words) triggers zero-cost quietness gate (0 findings).
    let short = "Her lantern was very bright in the small room.";
    let (_, short_body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": "Tiny Fragment",
            "content": short,
            "passages": [{
                "passageId": "s-1",
                "index": 0,
                "blockKind": "paragraph",
                "text": short,
                "contentHash": sha256_hex(short.as_bytes()),
            }]
        })),
    )
    .await;
    let short_done: ReviewDoneEvent =
        serde_json::from_value(parse_sse_events(&short_body).last().unwrap().1.clone()).unwrap();
    assert_eq!(short_done.status, ReviewDoneStatus::Completed);
    assert_eq!(short_done.findings_count, 0);

    // 2. Global Pause persists and stops background reviews immediately.
    let (p_status, p_body) = json_request(
        &app,
        "PUT",
        "/api/v1/pair-writer/pause",
        Some(json!({ "paused": true })),
    )
    .await;
    assert_eq!(p_status, StatusCode::OK);
    let pause_resp: PairWriterPauseStatus = serde_json::from_str(&p_body).unwrap();
    assert!(pause_resp.paused);
    assert!(!pause_resp.power.background_allowed);

    let (_, st_body) = json_request(&app, "GET", "/api/v1/pair-writer", None).await;
    let status_json: ApiPairWriterStatus = serde_json::from_str(&st_body).unwrap();
    assert!(status_json.paused);
    assert!(!status_json.power.background_allowed);

    let review_p1 = json!({
        "title": "Harbor Scene",
        "content": content,
        "passages": [{
            "passageId": passages[0].0,
            "index": 0,
            "blockKind": "paragraph",
            "text": passages[0].1,
            "contentHash": passages[0].2,
        }]
    });
    let (_, paused_body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(review_p1.clone()),
    )
    .await;
    let paused_done: ReviewDoneEvent =
        serde_json::from_value(parse_sse_events(&paused_body).last().unwrap().1.clone()).unwrap();
    assert_eq!(paused_done.status, ReviewDoneStatus::Paused);

    // 3. Low battery auto-pauses background work until resumeAnyway is enabled.
    let _ = json_request(
        &app,
        "PUT",
        "/api/v1/pair-writer/pause",
        Some(json!({ "paused": false, "resumeAnyway": false })),
    )
    .await;
    power.set(RawPowerReading {
        source: PowerSource::Battery,
        battery_percent: Some(15),
        low_power_mode: false,
    });
    let (_, low_body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(review_p1.clone()),
    )
    .await;
    let low_done: ReviewDoneEvent =
        serde_json::from_value(parse_sse_events(&low_body).last().unwrap().1.clone()).unwrap();
    assert_eq!(low_done.status, ReviewDoneStatus::Paused);

    let (r_status, r_body) = json_request(
        &app,
        "PUT",
        "/api/v1/pair-writer/pause",
        Some(json!({ "paused": false, "resumeAnyway": true })),
    )
    .await;
    assert_eq!(r_status, StatusCode::OK);
    let resumed: PairWriterPauseStatus = serde_json::from_str(&r_body).unwrap();
    assert!(resumed.resume_anyway);
    assert!(resumed.power.background_allowed);

    // 4. Review now produces a finding; dismissing it clears it and suppresses repeat runs.
    let (_, ok_body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(review_p1),
    )
    .await;
    let evs = parse_sse_events(&ok_body);
    let finding_ev: ReviewFindingEvent = serde_json::from_value(evs[0].1.clone()).unwrap();

    let dismissal_id = "66666666-6666-4666-8666-666666666666";
    let (d_status, d_body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/dismissals"),
        Some(json!({
            "dismissalId": dismissal_id,
            "agent": finding_ev.finding.agent,
            "quote": finding_ev.anchor.quote,
        })),
    )
    .await;
    assert_eq!(d_status, StatusCode::CREATED);
    let dismissal: Dismissal = serde_json::from_str(&d_body).unwrap();
    assert_eq!(dismissal.id, dismissal_id);

    // Repeat dismissal returns 200 idempotently.
    let (d2_status, _) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/dismissals"),
        Some(json!({
            "dismissalId": "77777777-7777-4777-8777-777777777777",
            "agent": finding_ev.finding.agent,
            "quote": finding_ev.anchor.quote,
        })),
    )
    .await;
    assert_eq!(d2_status, StatusCode::OK);

    // Active findings cleared by the dismissal; dismissal is listed and removable.
    let (_, f_body) = json_request(
        &app,
        "GET",
        &format!("/api/v1/documents/{doc_id}/findings"),
        None,
    )
    .await;
    let remaining: DocumentFindings = serde_json::from_str(&f_body).unwrap();
    assert!(remaining.items.is_empty());

    let (_, dl_body) = json_request(
        &app,
        "GET",
        &format!("/api/v1/documents/{doc_id}/dismissals"),
        None,
    )
    .await;
    let dl: DismissalList = serde_json::from_str(&dl_body).unwrap();
    assert_eq!(dl.items.len(), 1);

    let (del_status, _) = json_request(
        &app,
        "DELETE",
        &format!("/api/v1/documents/{doc_id}/dismissals/{dismissal_id}"),
        None,
    )
    .await;
    assert_eq!(del_status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn ollama_structured_review_anchors_quotes_and_never_logs_or_leaks_marker() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let received_format = Arc::new(Mutex::new(false));
    let received_format_srv = Arc::clone(&received_format);

    let doc_id = "88888888-8888-4888-8888-888888888888";
    let (base_content, _) = synthetic_long_scene();
    let content = format!("{base_content}\n{SYNTHETIC_MARKER} lingered beside the harbor bell.\n");
    let expected_quote = format!("{SYNTHETIC_MARKER} lingered beside the harbor bell.");
    let expected_note = format!("Tighten the line about {SYNTHETIC_MARKER} at the bell.");

    let chat_reply_json = json!({
        "findings": [{
            "kind": "weak-prose",
            "text": expected_note,
            "passages": [{
                "document": doc_id,
                "quote": expected_quote,
            }]
        }]
    })
    .to_string();

    let server_handle = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut expected_total: Option<usize> = None;
            loop {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if expected_total.is_none()
                    && let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&raw[..header_end]);
                    let content_len = headers
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    expected_total = Some(header_end + 4 + content_len);
                }
                if let Some(total) = expected_total
                    && raw.len() >= total
                {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&raw);
            if req.starts_with("GET /api/tags") {
                let body = json!({
                    "models": [{ "name": "gemma4:31b-mlx", "digest": "abc123" }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            } else if req.starts_with("POST /api/show") {
                let body = json!({ "capabilities": ["completion", "thinking"] }).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            } else if req.starts_with("POST /api/chat") {
                if req.contains("\"format\"") && req.contains("\"weak-prose\"") {
                    *received_format_srv.lock().unwrap() = true;
                }
                let chunk = json!({
                    "message": { "role": "assistant", "content": chat_reply_json },
                    "done": true,
                    "prompt_eval_count": 320,
                    "eval_count": 48,
                    "total_duration": 1_500_000_000u64,
                    "prompt_eval_duration": 400_000_000u64,
                    "eval_duration": 900_000_000u64
                })
                .to_string();
                let body = format!("{chunk}\n");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        }
    });

    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let ollama = OllamaProvider::new(OllamaConfig {
        host: format!("http://{addr}"),
        model: "gemma4:31b-mlx".to_owned(),
        pause_review_model: Some("gemma4:31b-mlx".to_owned()),
        ..OllamaConfig::default()
    })
    .unwrap();
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        Arc::new(ollama),
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store, agent);

    let (status, body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": format!("Harbor {SYNTHETIC_MARKER}"),
            "content": content,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(*received_format.lock().unwrap());

    let events = parse_sse_events(&body);
    assert_eq!(events.len(), 2);
    let finding_ev: ReviewFindingEvent = serde_json::from_value(events[0].1.clone()).unwrap();
    assert_eq!(finding_ev.anchor.quote, expected_quote);

    let (a_status, a_body) = json_request(
        &app,
        "GET",
        &format!("/api/v1/findings/{}/audit", finding_ev.finding.id),
        None,
    )
    .await;
    assert_eq!(a_status, StatusCode::OK);
    let audit: AuditRecord = serde_json::from_str(&a_body).unwrap();
    assert_eq!(audit.metrics.as_ref().unwrap().prompt_tokens, Some(320));
    assert_eq!(audit.metrics.as_ref().unwrap().output_tokens, Some(48));

    // Validation error must never echo the marker from title or quote.
    let (err_status, err_body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/dismissals"),
        Some(json!({
            "dismissalId": "not-a-uuid",
            "agent": "weakProse",
            "quote": expected_quote,
        })),
    )
    .await;
    assert_eq!(err_status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Problem = serde_json::from_str(&err_body).unwrap();
    assert!(!err_body.contains(SYNTHETIC_MARKER));
    assert!(!problem.detail.contains(SYNTHETIC_MARKER));

    // Deleting the finding works cleanly.
    let (del_status, _) = json_request(
        &app,
        "DELETE",
        &format!("/api/v1/findings/{}", finding_ev.finding.id),
        None,
    )
    .await;
    assert_eq!(del_status, StatusCode::NO_CONTENT);

    // Zero-prose log privacy: synthetic marker must never appear in any captured log line.
    let captured_logs = logs.text();
    assert!(
        !captured_logs.contains(SYNTHETIC_MARKER),
        "marker leaked into logs: {captured_logs}"
    );

    server_handle.abort();
}

#[tokio::test]
async fn workspace_events_stream_publishes_pause_and_findings_updates() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let provider = Arc::new(ScriptedProvider::new(ScriptedConfig {
        review_delay: Duration::from_millis(5),
        ..ScriptedConfig::default()
    }));
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store, agent.clone());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/pair-writer/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(content_type.starts_with("text/event-stream"));

    let mut rx = agent.subscribe_events();
    let (p_status, _) = json_request(
        &app,
        "PUT",
        "/api/v1/pair-writer/pause",
        Some(json!({ "paused": true, "resumeAnyway": false })),
    )
    .await;
    assert_eq!(p_status, StatusCode::OK);

    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ev,
        writer_agent::WorkspaceAgentEvent::PauseChanged {
            paused: true,
            resume_anyway: false,
        }
    );
}

#[tokio::test]
async fn deleting_document_or_folder_cancels_in_flight_review_without_resurrecting_findings() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let (content, passages) = synthetic_long_scene();
    let snapshot_id = sha256_hex(content.as_bytes());
    let doc_direct = "88888888-8888-4888-8888-888888888881";
    let folder_id = "88888888-8888-4888-8888-888888888882";
    let doc_nested = "88888888-8888-4888-8888-888888888883";

    let review_entered = Arc::new(Notify::new());
    let review_release = Arc::new(Notify::new());
    let provider = Arc::new(CountingProvider {
        calls: Arc::new(AtomicUsize::new(0)),
        response_json: json!({
            "findings": [{
                "kind": "weak-prose",
                "text": "Tighten the weak intensifier.",
                "passages": [{
                    "document": doc_direct,
                    "quote": "a very bright brass lantern"
                }]
            }]
        })
        .to_string(),
        delay: Duration::ZERO,
        entered: None,
        release: None,
        review_entered: Some(Arc::clone(&review_entered)),
        review_release: Some(Arc::clone(&review_release)),
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store, agent);

    // 1. Direct document delete cancels in-flight review and leaves no findings or snapshot.
    let (c1, _) = json_request(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_direct,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": content,
        })),
    )
    .await;
    assert_eq!(c1, StatusCode::CREATED);

    let review_payload = json!({
        "title": "Harbor Scene",
        "content": content,
        "passages": [{
            "passageId": passages[0].0,
            "index": 0,
            "blockKind": "paragraph",
            "text": passages[0].1,
            "contentHash": passages[0].2,
        }]
    });
    let app_rev = app.clone();
    let payload_clone = review_payload.clone();
    let rev_task = tokio::spawn(async move {
        json_request(
            &app_rev,
            "POST",
            &format!("/api/v1/documents/{doc_direct}/reviews"),
            Some(payload_clone),
        )
        .await
    });
    review_entered.notified().await;

    let (del_status, _) = json_request(
        &app,
        "DELETE",
        &format!("/api/v1/documents/{doc_direct}"),
        None,
    )
    .await;
    assert_eq!(del_status, StatusCode::NO_CONTENT);

    let (_, rev_body) = rev_task.await.unwrap();
    let evs = parse_sse_events(&rev_body);
    let done: ReviewDoneEvent = serde_json::from_value(evs.last().unwrap().1.clone()).unwrap();
    assert_eq!(done.status, ReviewDoneStatus::Preempted);
    assert_eq!(done.findings_count, 0);

    let (f_status, f_body) = json_request(
        &app,
        "GET",
        &format!("/api/v1/documents/{doc_direct}/findings"),
        None,
    )
    .await;
    assert_eq!(f_status, StatusCode::OK);
    let listed: DocumentFindings = serde_json::from_str(&f_body).unwrap();
    assert!(listed.items.is_empty());

    let (snap_status, _) = json_request(
        &app,
        "GET",
        &format!("/api/v1/snapshots/{snapshot_id}"),
        None,
    )
    .await;
    assert_eq!(snap_status, StatusCode::NOT_FOUND);

    // 2. Deleting a containing folder also cancels an in-flight review on its descendant document.
    let (cf, _) = json_request(
        &app,
        "POST",
        "/api/v1/folders",
        Some(json!({
            "folderId": folder_id,
            "parentId": null,
            "beforeId": null,
            "title": "Part One",
        })),
    )
    .await;
    assert_eq!(cf, StatusCode::CREATED);
    let (c2, _) = json_request(
        &app,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_nested,
            "parentId": folder_id,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": content,
        })),
    )
    .await;
    assert_eq!(c2, StatusCode::CREATED);

    let app_rev2 = app.clone();
    let rev_task2 = tokio::spawn(async move {
        json_request(
            &app_rev2,
            "POST",
            &format!("/api/v1/documents/{doc_nested}/reviews"),
            Some(review_payload),
        )
        .await
    });
    review_entered.notified().await;

    let (del_folder_status, _) = json_request(
        &app,
        "DELETE",
        &format!("/api/v1/folders/{folder_id}"),
        None,
    )
    .await;
    assert_eq!(del_folder_status, StatusCode::NO_CONTENT);

    let (_, rev_body2) = rev_task2.await.unwrap();
    let evs2 = parse_sse_events(&rev_body2);
    let done2: ReviewDoneEvent = serde_json::from_value(evs2.last().unwrap().1.clone()).unwrap();
    assert_eq!(done2.status, ReviewDoneStatus::Preempted);
    assert_eq!(done2.findings_count, 0);

    let (snap_status2, _) = json_request(
        &app,
        "GET",
        &format!("/api/v1/snapshots/{snapshot_id}"),
        None,
    )
    .await;
    assert_eq!(snap_status2, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn failed_and_cancelled_reviews_count_toward_per_document_cap() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let doc_id = "99999999-9999-4999-8999-999999999991";
    let (content, passages) = synthetic_long_scene();

    let calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(CountingProvider {
        calls: Arc::clone(&calls),
        // Malformed JSON triggers 2 provider attempts then fails; must still count toward cap.
        response_json: "not valid json".to_owned(),
        delay: Duration::ZERO,
        entered: None,
        release: None,
        review_entered: None,
        review_release: None,
    });
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store, agent);

    let payload = json!({
        "title": "Harbor Scene",
        "content": content,
        "passages": [{
            "passageId": passages[0].0,
            "index": 0,
            "blockKind": "paragraph",
            "text": passages[0].1,
            "contentHash": passages[0].2,
        }]
    });

    // 12 failed reviews consume the full 12-per-60s per-document cap.
    for _ in 0..12 {
        let (status, body) = json_request(
            &app,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let evs = parse_sse_events(&body);
        assert_eq!(evs.last().unwrap().0, "error");
    }
    let calls_at_cap = calls.load(Ordering::SeqCst);
    assert_eq!(calls_at_cap, 24);

    // The 13th review must short-circuit with zero model calls.
    let (status13, body13) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(payload),
    )
    .await;
    assert_eq!(status13, StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), calls_at_cap);
    let evs13 = parse_sse_events(&body13);
    let done13: ReviewDoneEvent = serde_json::from_value(evs13.last().unwrap().1.clone()).unwrap();
    assert_eq!(done13.status, ReviewDoneStatus::Completed);
    assert_eq!(done13.findings_count, 0);
}

#[tokio::test]
async fn two_scene_scripted_review_returns_all_five_pause_agents_under_chapter_cap() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let provider = Arc::new(ScriptedProvider::new(ScriptedConfig {
        review_delay: Duration::ZERO,
        ..ScriptedConfig::default()
    }));
    let agent = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    let app = router_with_agent(store.clone(), store, agent);

    let doc_id = "99999999-9999-4999-8999-999999999999";
    let p1 = "\"Keep the lantern low until the ferry clears,\" Mara said as she climbed the slate stairwell with a very bright brass lantern while salt fog curled beneath the timber beams of the watchtower and the iron bell struck nine across the quiet harbor channel.";
    let p2 = "Mara paused beside the damp timber dock before she told her to wait near the granite pilings until the last ferry bell echoed across the misty harbor basin and the watchman swung the gate shut.";
    let p3 = "She never told the keeper where the brass key lay hidden beneath the cedar drawer while the November tide rose slowly along the stone seawall and cold spray brushed the lower windowpanes.";
    let p4 = "Tom walked along the narrow stone seawall and opens the rusted iron gate while the north wind rattled the timber shutters along the quiet harbor quay beside the empty boathouse.";
    let p5 = "Cold lantern light spilled from the lantern along the quay as gulls wheeled over the dark breakwater stones, wet mooring ropes, and weathered pilings stretching toward the outer beacon.";
    let content = format!("## Scene One\n\n{p1}\n\n{p2}\n\n{p3}\n\n## Scene Two\n\n{p4}\n\n{p5}\n");
    let passages = [
        ("p-1", 1u32, p1),
        ("p-2", 2u32, p2),
        ("p-3", 3u32, p3),
        ("p-4", 5u32, p4),
        ("p-5", 6u32, p5),
    ];

    let (status, body) = json_request(
        &app,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": "Two Scenes",
            "content": content,
            "passages": passages.iter().map(|(id, idx, text)| json!({
                "passageId": id,
                "index": idx,
                "blockKind": "paragraph",
                "text": text,
                "contentHash": sha256_hex(text.as_bytes()),
            })).collect::<Vec<_>>()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = parse_sse_events(&body);
    let finding_events: Vec<ReviewFindingEvent> = events
        .iter()
        .filter(|(name, _)| name == "finding")
        .map(|(_, data)| serde_json::from_value(data.clone()).unwrap())
        .collect();
    assert!(finding_events.len() >= 5 && finding_events.len() <= 6);
    let agents: Vec<writer_api::BackgroundAgent> =
        finding_events.iter().map(|e| e.finding.agent).collect();
    assert!(agents.contains(&writer_api::BackgroundAgent::WeakProse));
    assert!(agents.contains(&writer_api::BackgroundAgent::Clarity));
    assert!(agents.contains(&writer_api::BackgroundAgent::OpenQuestions));
    assert!(agents.contains(&writer_api::BackgroundAgent::PovAndTense));
    assert!(agents.contains(&writer_api::BackgroundAgent::Repetition));
}
