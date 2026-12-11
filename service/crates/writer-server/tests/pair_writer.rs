//! Pair-writer readiness and streaming reply operations, exercised through the
//! served router without binding a socket.
//!
//! Messages, titles, and document prose carry a synthetic marker. Every error
//! response and every captured log line is checked to ensure the marker never
//! appears.

use std::io;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{
    AgentServices, FixedMemoryMonitor, FixedPowerMonitor, ModelProvider, UnconfiguredProvider,
};
use writer_api::{
    ChatReplyDelta, PairWriterIssue, PairWriterModelsResponse, PairWriterStatus as ApiStatus,
    Problem, ProblemCode, ThreadAudit, TurnDoneEvent,
};
use writer_provider_ollama::{DEFAULT_CONVERSATION_MODEL, OllamaConfig, OllamaProvider};
use writer_provider_scripted::{
    DEFAULT_SCRIPTED_MODEL, ScriptedConfig, ScriptedMode, ScriptedProvider,
};
use writer_storage::AgentStore;
use writer_storage_fs::FilesystemStore;

const MARKER: &str = "SYNTHETIC-PAIR-WRITER-MARKER-9b2d4e";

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

async fn router_for(provider: Arc<dyn ModelProvider>) -> (TempDir, Router) {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let coordinator = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    let router = writer_api::router_with_agent(
        store.clone(),
        store,
        AgentServices::from_coordinator(coordinator),
    );
    (dir, router)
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

const DOC_ID: &str = "a0000000-0000-4000-8000-000000000001";
const THREAD_ID: &str = "b0000000-0000-4000-8000-000000000001";
const TURN_ID: &str = "c0000000-0000-4000-8000-000000000001";

async fn create_sample_thread(router: &Router) {
    let body = json!({
        "threadId": THREAD_ID,
        "documentId": DOC_ID,
        "documentTitle": format!("Chapter 1 {MARKER}")
    })
    .to_string();
    let res = router
        .clone()
        .oneshot(
            Request::post("/api/v1/threads")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
}

fn sample_turn_body() -> String {
    json!({
        "turnId": TURN_ID,
        "message": format!("Give me some ideas about how I can improve this text ({MARKER})"),
        "document": {
            "title": format!("Chapter 1 {MARKER}"),
            "content": format!("The keeper climbed the stairs twice before lighting the lamp near {MARKER}.\n\nCold rain rattled against the window pane.\n")
        },
        "selection": {
            "text": format!("The keeper climbed the stairs twice before lighting the lamp near {MARKER}.")
        },
        "contextDocuments": [
            {
                "documentId": "a0000000-0000-4000-8000-000000000002",
                "title": format!("Harbor Notes {MARKER}"),
                "content": format!("The tide falls early in November {MARKER}.")
            }
        ]
    })
    .to_string()
}

#[tokio::test]
async fn provisional_replies_endpoint_is_removed() {
    let (_dir, router) = router_for(fast_scripted(ScriptedMode::Ready)).await;
    let res = router
        .oneshot(
            Request::post("/api/v1/pair-writer/replies")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let problem: Problem =
        serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(problem.code, ProblemCode::NotFound);
}

#[tokio::test]
async fn unconfigured_pair_writer_reports_not_ready_and_returns_503() {
    let (_dir, router) = router_for(Arc::new(UnconfiguredProvider)).await;

    let response = router
        .clone()
        .oneshot(
            Request::get("/api/v1/pair-writer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let status: ApiStatus = serde_json::from_slice(&body).unwrap();
    assert!(!status.ready);
    assert_eq!(status.issue, Some(PairWriterIssue::NotConfigured));
    assert!(status.detail.is_some());

    create_sample_thread(&router).await;
    let reply_response = router
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply_response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        reply_response.headers()[header::CONTENT_TYPE],
        "application/problem+json"
    );
    let bytes = to_bytes(reply_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!text.contains(MARKER), "503 problem echoed marker: {text}");
    let problem: Problem = serde_json::from_str(&text).unwrap();
    assert_eq!(problem.code, ProblemCode::Unavailable);
    assert_no_marker_in_logs();
}

#[tokio::test]
async fn scripted_provider_reports_ready_and_missing_model() {
    let (_dir, router) = router_for(fast_scripted(ScriptedMode::Ready)).await;
    let status_res = router
        .oneshot(
            Request::get("/api/v1/pair-writer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_res.status(), StatusCode::OK);
    let status: ApiStatus =
        serde_json::from_slice(&to_bytes(status_res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(status.ready);
    assert_eq!(status.provider.as_deref(), Some("scripted"));
    assert_eq!(status.model.as_deref(), Some(DEFAULT_SCRIPTED_MODEL));

    let (_dir2, missing_router) = router_for(fast_scripted(ScriptedMode::MissingModel)).await;
    let missing_res = missing_router
        .oneshot(
            Request::get("/api/v1/pair-writer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let missing_status: ApiStatus =
        serde_json::from_slice(&to_bytes(missing_res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(!missing_status.ready);
    assert_eq!(missing_status.issue, Some(PairWriterIssue::ModelMissing));
    assert_eq!(
        missing_status.model.as_deref(),
        Some(DEFAULT_SCRIPTED_MODEL)
    );
    assert_no_marker_in_logs();
}

#[derive(Clone)]
enum FakeOllamaMode {
    StreamWithMarker,
    MissingModel,
    FailEchoingMarker,
    StallAfterDelta,
    HoldUntilClosed,
}

async fn read_http_req(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let first_line = headers.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let mut body_len = buf.len().saturating_sub(header_end);
    while body_len < content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body_len += n;
    }
    Some((method, path))
}

async fn write_json(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn write_chunk(stream: &mut TcpStream, payload: &str) {
    let header = format!("{:x}\r\n", payload.len());
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(payload.as_bytes()).await;
    let _ = stream.write_all(b"\r\n").await;
    let _ = stream.flush().await;
}

async fn start_fake_ollama(
    mode: FakeOllamaMode,
) -> (String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let chat_started = Arc::new(tokio::sync::Notify::new());
    let chat_disconnected = Arc::new(tokio::sync::Notify::new());
    let started_clone = Arc::clone(&chat_started);
    let disconnected_clone = Arc::clone(&chat_disconnected);

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mode = mode.clone();
            let started = Arc::clone(&started_clone);
            let disconnected = Arc::clone(&disconnected_clone);
            tokio::spawn(async move {
                let Some((method, path)) = read_http_req(&mut socket).await else {
                    return;
                };
                match (method.as_str(), path.as_str()) {
                    ("GET", "/api/tags") => {
                        let body = match mode {
                            FakeOllamaMode::MissingModel => json!({ "models": [] }).to_string(),
                            _ => json!({
                                "models": [{ "name": DEFAULT_CONVERSATION_MODEL, "digest": "d1" }]
                            })
                            .to_string(),
                        };
                        write_json(&mut socket, "200 OK", &body).await;
                    }
                    ("POST", "/api/show") => {
                        let body = json!({
                            "capabilities": ["completion", "thinking"],
                            "thinking": { "values": [false, true] }
                        })
                        .to_string();
                        write_json(&mut socket, "200 OK", &body).await;
                    }
                    ("POST", "/api/chat") => {
                        started.notify_one();
                        match mode {
                            FakeOllamaMode::StreamWithMarker => {
                                let _ = socket
                                    .write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                                    )
                                    .await;
                                let delta = json!({
                                    "message": {
                                        "role": "assistant",
                                        "content": format!("1. Look at \"The keeper climbed the stairs twice before lighting the lamp near {MARKER}.\"")
                                    },
                                    "done": false
                                })
                                .to_string();
                                write_chunk(&mut socket, &format!("{delta}\n")).await;
                                let done = json!({
                                    "message": { "role": "assistant", "content": "" },
                                    "done": true,
                                    "total_duration": 2_100_000_000u64,
                                    "load_duration": 50_000_000u64,
                                    "prompt_eval_count": 320u64,
                                    "prompt_eval_duration": 1_200_000_000u64,
                                    "eval_count": 42u64,
                                    "eval_duration": 850_000_000u64
                                })
                                .to_string();
                                write_chunk(&mut socket, &format!("{done}\n")).await;
                                let _ = socket.write_all(b"0\r\n\r\n").await;
                                let _ = socket.flush().await;
                            }
                            FakeOllamaMode::FailEchoingMarker => {
                                let _ = socket
                                    .write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                                    )
                                    .await;
                                write_chunk(
                                    &mut socket,
                                    "{\"message\":{\"role\":\"assistant\",\"content\":\"Start \"},\"done\":false}\n",
                                )
                                .await;
                                let err_line = json!({
                                    "error": format!("upstream boom echoing {MARKER}")
                                })
                                .to_string();
                                write_chunk(&mut socket, &format!("{err_line}\n")).await;
                                let _ = socket.write_all(b"0\r\n\r\n").await;
                            }
                            FakeOllamaMode::StallAfterDelta => {
                                let _ = socket
                                    .write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                                    )
                                    .await;
                                write_chunk(
                                    &mut socket,
                                    "{\"message\":{\"role\":\"assistant\",\"content\":\"Halfway\"},\"done\":false}\n",
                                )
                                .await;
                                let mut buf = [0u8; 64];
                                let _ = socket.read(&mut buf).await;
                            }
                            FakeOllamaMode::HoldUntilClosed => {
                                let mut buf = [0u8; 64];
                                let _ = socket.read(&mut buf).await;
                                disconnected.notify_one();
                            }
                            FakeOllamaMode::MissingModel => {
                                write_json(&mut socket, "404 Not Found", "{}").await;
                            }
                        }
                    }
                    _ => write_json(&mut socket, "404 Not Found", "{}").await,
                }
            });
        }
    });

    (format!("http://{addr}"), chat_started, chat_disconnected)
}

#[tokio::test]
async fn ollama_provider_streams_metrics_and_prompt_version_without_logging_marker() {
    let (host, _, _) = start_fake_ollama(FakeOllamaMode::StreamWithMarker).await;
    let provider = OllamaProvider::new(OllamaConfig {
        host,
        ..OllamaConfig::default()
    })
    .unwrap();
    let (_dir, router) = router_for(Arc::new(provider)).await;

    let status_res = router
        .clone()
        .oneshot(
            Request::get("/api/v1/pair-writer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status: ApiStatus =
        serde_json::from_slice(&to_bytes(status_res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert!(status.ready);
    assert_eq!(status.provider.as_deref(), Some("ollama"));
    assert_eq!(status.model.as_deref(), Some(DEFAULT_CONVERSATION_MODEL));

    create_sample_thread(&router).await;
    let response = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let events = parse_sse(&body);
    let mut reply_text = String::new();
    let mut done: Option<TurnDoneEvent> = None;
    for (name, data) in events {
        match name.as_str() {
            "started" => {}
            "delta" => {
                let delta: ChatReplyDelta = serde_json::from_str(&data).unwrap();
                reply_text.push_str(&delta.text);
            }
            "done" => done = Some(serde_json::from_str(&data).unwrap()),
            other => panic!("unexpected event {other}: {data}"),
        }
    }
    assert!(reply_text.contains(MARKER));
    let done = done.expect("done event");
    assert_eq!(done.turn.what_it_read.model, DEFAULT_CONVERSATION_MODEL);
    assert_eq!(
        done.turn.what_it_read.prompt_version.as_deref(),
        Some("conversation-grounded@c0a3c0b9f874")
    );

    let audit_res = router
        .oneshot(
            Request::get(format!("/api/v1/threads/{THREAD_ID}/audit"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(audit_res.status(), StatusCode::OK);
    let audit: ThreadAudit =
        serde_json::from_slice(&to_bytes(audit_res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let metrics = audit.items[0]
        .audit
        .metrics
        .as_ref()
        .expect("Ollama metrics in audit record");
    assert!(metrics.first_token_ms.is_some());
    assert_eq!(metrics.total_ms, Some(2_100));
    assert_eq!(metrics.load_ms, Some(50));
    assert_eq!(metrics.prompt_eval_ms, Some(1_200));
    assert_eq!(metrics.eval_ms, Some(850));
    assert_eq!(metrics.prompt_tokens, Some(320));
    assert_eq!(metrics.output_tokens, Some(42));
    assert_no_marker_in_logs();
}

#[tokio::test]
async fn ollama_missing_model_and_failures_never_leak_marker() {
    // 1. Missing model -> 503 unavailable before stream.
    let (host, _, _) = start_fake_ollama(FakeOllamaMode::MissingModel).await;
    let provider = OllamaProvider::new(OllamaConfig {
        host,
        ..OllamaConfig::default()
    })
    .unwrap();
    let (_dir, router) = router_for(Arc::new(provider)).await;
    create_sample_thread(&router).await;

    let res = router
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let text = String::from_utf8(
        to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!text.contains(MARKER), "503 leaked marker: {text}");
    let problem: Problem = serde_json::from_str(&text).unwrap();
    assert_eq!(problem.code, ProblemCode::Unavailable);

    // 2. Mid-stream upstream error echoing marker -> SSE error upstreamFailed without marker.
    let (host, _, _) = start_fake_ollama(FakeOllamaMode::FailEchoingMarker).await;
    let provider = OllamaProvider::new(OllamaConfig {
        host,
        ..OllamaConfig::default()
    })
    .unwrap();
    let (_dir, router) = router_for(Arc::new(provider)).await;
    create_sample_thread(&router).await;

    let res = router
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = String::from_utf8(
        to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let events = parse_sse(&body);
    let err_data = events
        .into_iter()
        .find_map(|(name, data)| (name == "error").then_some(data))
        .expect("SSE error event");
    assert!(
        !err_data.contains(MARKER),
        "SSE error leaked marker: {err_data}"
    );
    let problem: Problem = serde_json::from_str(&err_data).unwrap();
    assert_eq!(problem.code, ProblemCode::UpstreamFailed);
    assert_eq!(problem.status, 502);

    // 3. Mid-stream timeout -> SSE error upstreamTimeout without marker.
    let (host, _, _) = start_fake_ollama(FakeOllamaMode::StallAfterDelta).await;
    let provider = OllamaProvider::new(OllamaConfig {
        host,
        idle_timeout: Duration::from_millis(120),
        ..OllamaConfig::default()
    })
    .unwrap();
    let (_dir, router) = router_for(Arc::new(provider)).await;
    create_sample_thread(&router).await;

    let res = router
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = String::from_utf8(
        to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let events = parse_sse(&body);
    let err_data = events
        .into_iter()
        .find_map(|(name, data)| (name == "error").then_some(data))
        .expect("SSE timeout error event");
    assert!(
        !err_data.contains(MARKER),
        "SSE timeout leaked marker: {err_data}"
    );
    let problem: Problem = serde_json::from_str(&err_data).unwrap();
    assert_eq!(problem.code, ProblemCode::UpstreamTimeout);
    assert_eq!(problem.status, 504);

    assert_no_marker_in_logs();
}

#[tokio::test]
async fn provisional_reviews_endpoint_is_removed() {
    let (_dir, router) = router_for(fast_scripted(ScriptedMode::Ready)).await;
    let res = router
        .oneshot(
            Request::post("/api/v1/pair-writer/reviews")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let problem: Problem =
        serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(problem.code, ProblemCode::NotFound);
    assert_no_marker_in_logs();
}

#[tokio::test]
async fn thread_turn_accepts_pinned_finding_and_records_it_in_what_it_read() {
    let (_dir, router) = router_for(fast_scripted(ScriptedMode::Ready)).await;
    let create_body = json!({
        "threadId": THREAD_ID,
        "documentId": DOC_ID,
        "documentTitle": "Harbor Chapter",
        "findingId": "d0000000-0000-4000-8000-000000000001",
        "pinnedFinding": {
            "findingId": "d0000000-0000-4000-8000-000000000001",
            "agent": "weakProse",
            "quote": "very dark",
            "note": "The intensifier softens the image."
        }
    })
    .to_string();
    let created = router
        .clone()
        .oneshot(
            Request::post("/api/v1/threads")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(create_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);

    let turn_body = json!({
        "turnId": TURN_ID,
        "message": "How might I tighten this?",
        "initiator": "findingHandoff",
        "document": {
            "title": "Harbor Chapter",
            "content": "The harbor felt very dark beneath the low pier.\n"
        }
    })
    .to_string();

    let response = router
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(turn_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let raw = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let events = parse_sse(&raw);
    let mut reply_text = String::new();
    let mut done: Option<TurnDoneEvent> = None;
    for (name, data) in events {
        if name == "delta" {
            let delta: ChatReplyDelta = serde_json::from_str(&data).unwrap();
            reply_text.push_str(&delta.text);
        } else if name == "done" {
            done = Some(serde_json::from_str(&data).unwrap());
        }
    }
    assert!(reply_text.contains("\"very dark\""), "reply: {reply_text}");
    let done = done.expect("done event");
    assert!(
        done.turn
            .what_it_read
            .sources
            .iter()
            .any(|s| s.kind == writer_api::ReadSourceKind::Finding)
    );
}

#[tokio::test]
async fn stopping_thread_stream_cancels_in_flight_ollama_request() {
    let (host, chat_started, chat_disconnected) =
        start_fake_ollama(FakeOllamaMode::HoldUntilClosed).await;
    let provider = OllamaProvider::new(OllamaConfig {
        host,
        ..OllamaConfig::default()
    })
    .unwrap();
    let (_dir, router) = router_for(Arc::new(provider)).await;
    create_sample_thread(&router).await;

    let response = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), chat_started.notified())
        .await
        .expect("fake Ollama should receive the chat request");

    let stop_res = router
        .oneshot(
            Request::delete(format!("/api/v1/threads/{THREAD_ID}/stream"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stop_res.status(), StatusCode::NO_CONTENT);
    tokio::time::timeout(Duration::from_secs(2), chat_disconnected.notified())
        .await
        .expect("DELETE /stream should cancel the in-flight Ollama request");
    drop(response);
    assert_no_marker_in_logs();
}

async fn read_http_req_with_body(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let first_line = headers.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len().saturating_sub(header_end) < content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_end = (header_end + content_length).min(buf.len());
    let body = String::from_utf8_lossy(&buf[header_end..body_end]).into_owned();
    Some((method, path, body))
}

#[tokio::test]
async fn ollama_model_settings_lists_measured_models_switches_at_runtime_and_clears_show_cache() {
    capture_logs();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let show_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let chat_models: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let show_calls_srv = Arc::clone(&show_calls);
    let chat_models_srv = Arc::clone(&chat_models);

    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let show_calls = Arc::clone(&show_calls_srv);
            let chat_models = Arc::clone(&chat_models_srv);
            tokio::spawn(async move {
                let Some((method, path, body)) = read_http_req_with_body(&mut socket).await else {
                    return;
                };
                match (method.as_str(), path.as_str()) {
                    ("GET", "/api/tags") => {
                        let payload = json!({
                            "models": [
                                {
                                    "name": "gemma4:31b-mlx",
                                    "digest": "digest-gemma",
                                    "size": 19_000_000_000u64,
                                    "details": {
                                        "family": "gemma4",
                                        "parameter_size": "31.7B",
                                        "quantization_level": "nvfp4"
                                    }
                                },
                                {
                                    "name": "qwen3.8:27b-mlx",
                                    "digest": "digest-qwen",
                                    "size": 16_000_000_000u64,
                                    "details": {
                                        "family": "qwen3",
                                        "parameter_size": "27B",
                                        "quantization_level": "nvfp4"
                                    }
                                },
                                {
                                    "name": "custom-unmeasured:latest",
                                    "digest": "digest-custom",
                                    "size": 10_737_418_240u64,
                                    "details": {
                                        "family": "custom",
                                        "parameter_size": "14B",
                                        "quantization_level": "Q4_K_M"
                                    }
                                }
                            ]
                        })
                        .to_string();
                        write_json(&mut socket, "200 OK", &payload).await;
                    }
                    ("POST", "/api/show") => {
                        let req: serde_json::Value =
                            serde_json::from_str(&body).unwrap_or_default();
                        let model = req["model"].as_str().unwrap_or_default().to_owned();
                        show_calls.lock().unwrap().push(model.clone());
                        let payload = if model == "qwen3.8:27b-mlx" {
                            json!({
                                "capabilities": ["completion", "thinking"],
                                "thinking": { "values": ["low", "high"] }
                            })
                        } else {
                            json!({
                                "capabilities": ["completion", "thinking"],
                                "thinking": { "values": [false, true] }
                            })
                        };
                        write_json(&mut socket, "200 OK", &payload.to_string()).await;
                    }
                    ("POST", "/api/chat") => {
                        let req: serde_json::Value =
                            serde_json::from_str(&body).unwrap_or_default();
                        let model = req["model"].as_str().unwrap_or_default().to_owned();
                        chat_models.lock().unwrap().push(model);
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        write_chunk(
                            &mut socket,
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"1. Sharp opening.\"},\"done\":false}\n",
                        )
                        .await;
                        write_chunk(
                            &mut socket,
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n",
                        )
                        .await;
                        let _ = socket.write_all(b"0\r\n\r\n").await;
                        let _ = socket.flush().await;
                    }
                    _ => write_json(&mut socket, "404 Not Found", "{}").await,
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let provider = Arc::new(
        OllamaProvider::new(OllamaConfig {
            host: format!("http://{addr}"),
            model: "gemma4:31b-mlx".to_owned(),
            pause_review_model: Some("gemma4:31b-mlx".to_owned()),
            review_model: Some("muse-glimmer:30b-mlx".to_owned()),
            ..OllamaConfig::default()
        })
        .unwrap(),
    );
    let coordinator = Arc::new(AgentCoordinator::new_with_monitors(
        store.clone(),
        store.clone(),
        provider.clone(),
        PromptRegistry::embedded(),
        Arc::new(FixedPowerMonitor::ac()),
        Arc::new(FixedMemoryMonitor::new(Some(32))),
    ));
    let router = writer_api::router_with_agent(
        store.clone(),
        store.clone(),
        AgentServices::from_coordinator(coordinator),
    );

    // 1. GET /api/v1/pair-writer/models lists pulled models with ADR 0010 data and memory warnings.
    let res = router
        .clone()
        .oneshot(
            Request::get("/api/v1/pair-writer/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let listed: PairWriterModelsResponse =
        serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert!(listed.runtime_reachable);
    assert_eq!(listed.provider.as_deref(), Some("ollama"));
    assert_eq!(listed.machine_memory_gb, Some(32));
    assert_eq!(listed.available_model_memory_gb, Some(20.0));
    assert_eq!(listed.items.len(), 3);

    let gemma = listed
        .items
        .iter()
        .find(|m| m.name == "gemma4:31b-mlx")
        .unwrap();
    let gemma_m = gemma.measured.expect("gemma4:31b-mlx is measured");
    assert_eq!(gemma_m.peak_memory_gb, 18.3);
    assert_eq!(gemma_m.ttft_seconds, Some(2.0));
    assert_eq!(gemma_m.tokens_per_second, 38);
    assert!(!gemma.exceeds_machine_memory);

    let custom = listed
        .items
        .iter()
        .find(|m| m.name == "custom-unmeasured:latest")
        .unwrap();
    assert!(custom.measured.is_none());
    assert_eq!(custom.estimated_memory_gb, Some(10.0));
    assert_eq!(custom.quantization.as_deref(), Some("Q4_K_M"));

    // review default `muse-glimmer:30b-mlx` is not pulled -> reported clearly, and combined > 20 GB on 32 GB machine.
    assert!(listed.settings.conversation.ready);
    assert!(!listed.settings.review.ready);
    assert_eq!(
        listed.settings.review.issue,
        Some(PairWriterIssue::ModelMissing)
    );
    assert!(listed.combined_memory_warning.is_some());

    // 2. Run Turn 1 with initial conversation model (`gemma4:31b-mlx`) to warm `/api/show` cache.
    create_sample_thread(&router).await;
    let t1_res = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(sample_turn_body()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(t1_res.status(), StatusCode::OK);
    let t1_body = String::from_utf8(
        to_bytes(t1_res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let t1_done: TurnDoneEvent = parse_sse(&t1_body)
        .into_iter()
        .find_map(|(ev, data)| (ev == "done").then(|| serde_json::from_str(&data).unwrap()))
        .expect("turn 1 done");
    assert_eq!(t1_done.turn.what_it_read.model, "gemma4:31b-mlx");
    assert_eq!(show_calls.lock().unwrap().as_slice(), &["gemma4:31b-mlx"]);

    // 3. Reject an unpulled model containing MARKER with 422 and never echo MARKER.
    let bad_res = router
        .clone()
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": format!("not-pulled-{MARKER}:latest") }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bad_text = String::from_utf8(
        to_bytes(bad_res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        !bad_text.contains(MARKER),
        "422 problem echoed marker: {bad_text}"
    );
    let bad_problem: Problem = serde_json::from_str(&bad_text).unwrap();
    assert_eq!(bad_problem.code, ProblemCode::ValidationFailed);
    assert_eq!(bad_problem.errors[0].pointer, "/conversation");

    // 4. Reject empty update `{}` with 422.
    let empty_res = router
        .clone()
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_res.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 5. Switch conversation model to `qwen3.8:27b-mlx` at run time without restarting.
    let put_res = router
        .clone()
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": "qwen3.8:27b-mlx" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_res.status(), StatusCode::OK);
    let updated: PairWriterModelsResponse =
        serde_json::from_slice(&to_bytes(put_res.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        updated.settings.conversation.model.as_deref(),
        Some("qwen3.8:27b-mlx")
    );
    assert!(updated.settings.conversation.customized);

    // GET /api/v1/pair-writer immediately reflects the new model.
    let status_res = router
        .clone()
        .oneshot(
            Request::get("/api/v1/pair-writer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status: ApiStatus =
        serde_json::from_slice(&to_bytes(status_res.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    assert_eq!(status.model.as_deref(), Some("qwen3.8:27b-mlx"));
    assert_eq!(
        status.modes.conversation.model.as_deref(),
        Some("qwen3.8:27b-mlx")
    );

    // Turn 2 immediately uses `qwen3.8:27b-mlx` without restarting!
    let turn2_body = json!({
        "turnId": "c0000000-0000-4000-8000-000000000002",
        "message": "Follow up after model switch",
        "document": {
            "title": "Harbor",
            "content": "The keeper climbed the stairs.\n"
        }
    })
    .to_string();
    let t2_res = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(turn2_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(t2_res.status(), StatusCode::OK);
    let t2_body = String::from_utf8(
        to_bytes(t2_res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let t2_done: TurnDoneEvent = parse_sse(&t2_body)
        .into_iter()
        .find_map(|(ev, data)| (ev == "done").then(|| serde_json::from_str(&data).unwrap()))
        .expect("turn 2 done");
    assert_eq!(t2_done.turn.what_it_read.model, "qwen3.8:27b-mlx");
    assert_eq!(
        chat_models.lock().unwrap().as_slice(),
        &["gemma4:31b-mlx", "qwen3.8:27b-mlx"]
    );

    // 6. Switch back to `gemma4:31b-mlx` -> `/api/show` cache was cleared on switch so `/api/show` is re-queried!
    let back_res = router
        .clone()
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": "gemma4:31b-mlx" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(back_res.status(), StatusCode::OK);
    let turn3_body = json!({
        "turnId": "c0000000-0000-4000-8000-000000000003",
        "message": "Third turn verifies /api/show cache was cleared",
        "document": {
            "title": "Harbor",
            "content": "The keeper climbed the stairs.\n"
        }
    })
    .to_string();
    let t3_res = router
        .clone()
        .oneshot(
            Request::post(format!("/api/v1/threads/{THREAD_ID}/turns"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(turn3_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(t3_res.status(), StatusCode::OK);
    let _ = to_bytes(t3_res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        show_calls.lock().unwrap().as_slice(),
        &["gemma4:31b-mlx", "qwen3.8:27b-mlx", "gemma4:31b-mlx"]
    );

    // 7. Persist `qwen3.8:27b-mlx` and verify reloading storage + new coordinator restores it.
    let save_res = router
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": "qwen3.8:27b-mlx", "review": "gemma4:31b-mlx" })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(save_res.status(), StatusCode::OK);
    drop(store);

    let reopened = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let persisted = reopened.get_settings().await.unwrap();
    assert_eq!(
        persisted.conversation_model.as_deref(),
        Some("qwen3.8:27b-mlx")
    );
    assert_eq!(persisted.review_model.as_deref(), Some("gemma4:31b-mlx"));
    let restored_coord = Arc::new(AgentCoordinator::new(
        reopened.clone(),
        reopened.clone(),
        provider,
        PromptRegistry::embedded(),
    ));
    restored_coord.initialize_settings(&persisted);
    let restored_status = restored_coord.status().await;
    assert_eq!(restored_status.model.as_deref(), Some("qwen3.8:27b-mlx"));
    assert_eq!(
        restored_status.modes.review.model.as_deref(),
        Some("gemma4:31b-mlx")
    );
    assert!(restored_status.modes.review.ready);

    assert_no_marker_in_logs();
}

#[tokio::test]
async fn put_pair_writer_models_returns_503_when_provider_is_unconfigured_or_unreachable() {
    let (_dir, router) = router_for(Arc::new(UnconfiguredProvider)).await;
    let res = router
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": "gemma4:31b-mlx" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let (exit_code, problem) = (
        res.status(),
        serde_json::from_slice::<Problem>(&to_bytes(res.into_body(), usize::MAX).await.unwrap())
            .unwrap(),
    );
    assert_eq!(exit_code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(problem.code, ProblemCode::Unavailable);
}

#[tokio::test]
async fn concurrent_pause_and_model_updates_preserve_all_persisted_settings() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let coordinator = Arc::new(AgentCoordinator::new(
        store.clone(),
        store.clone(),
        fast_scripted(ScriptedMode::Ready),
        PromptRegistry::embedded(),
    ));
    let router = writer_api::router_with_agent(
        store.clone(),
        store.clone(),
        AgentServices::from_coordinator(coordinator.clone()),
    );

    let (pause_res, conv_res, review_res) = tokio::join!(
        router.clone().oneshot(
            Request::put("/api/v1/pair-writer/pause")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "paused": true }).to_string()))
                .unwrap(),
        ),
        router.clone().oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": "qwen3.8:27b-mlx" }).to_string(),
                ))
                .unwrap(),
        ),
        router.clone().oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "review": "gemma4:31b-mlx" }).to_string(),
                ))
                .unwrap(),
        ),
    );
    assert_eq!(pause_res.unwrap().status(), StatusCode::OK);
    assert_eq!(conv_res.unwrap().status(), StatusCode::OK);
    assert_eq!(review_res.unwrap().status(), StatusCode::OK);

    // Disk and memory both preserve Pause plus both independent mode changes.
    let persisted = store.get_settings().await.unwrap();
    assert!(persisted.paused);
    assert_eq!(
        persisted.conversation_model.as_deref(),
        Some("qwen3.8:27b-mlx")
    );
    assert_eq!(persisted.review_model.as_deref(), Some("gemma4:31b-mlx"));
    assert!(coordinator.pause_state().paused);
    assert_eq!(
        coordinator.model_settings().conversation.as_deref(),
        Some("qwen3.8:27b-mlx")
    );
    assert_eq!(
        coordinator.model_settings().review.as_deref(),
        Some("gemma4:31b-mlx")
    );

    // Selecting the startup default clears the persisted override back to None.
    let reset_res = router
        .oneshot(
            Request::put("/api/v1/pair-writer/models")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "conversation": "scripted-pair-writer" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reset_res.status(), StatusCode::OK);
    let after_reset = store.get_settings().await.unwrap();
    assert!(after_reset.paused);
    assert_eq!(after_reset.conversation_model, None);
    assert_eq!(after_reset.review_model.as_deref(), Some("gemma4:31b-mlx"));
}
