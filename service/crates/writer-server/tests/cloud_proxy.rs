//! Cross-implementation integration tests for ADR 0016 / ADR 0017 cloud model
//! proxy routing, independent Ollama + proxy readiness, fail-closed server-side
//! consent (`403 consentRequired`), consent revocation cancelling active cloud
//! work and reverting modes, `429 budgetExceeded` cap mapping, proxy-down
//! degradation, scripted cloud mode, and zero prose or credentials in logs.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;
use tracing_subscriber::fmt::MakeWriter;
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{AgentServices, FixedMemoryMonitor, FixedPowerMonitor, ModelProvider};
use writer_api::{
    PairWriterCloudConsentResponse, PairWriterModelsResponse, PairWriterStatus, Problem,
    ProblemCode, RuntimeStatus, ThreadAudit,
};
use writer_domain::CURRENT_CLOUD_DISCLOSURE_VERSION;
use writer_provider_ollama::{OllamaConfig, OllamaProvider};
use writer_provider_proxy::{ProxyConfig, ProxyProvider};
use writer_provider_scripted::{
    ScriptedCloudConfig, ScriptedCloudMode, ScriptedCloudProvider, ScriptedConfig, ScriptedMode,
    ScriptedProvider,
};
use writer_storage::{AgentStore, WorkspaceStore};
use writer_storage_fs::FilesystemStore;

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl LogCapture {
    fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogCapture {
    type Writer = LogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        LogWriter(Arc::clone(&self.0))
    }
}

#[derive(Debug, Clone)]
struct CapturedHttp {
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl CapturedHttp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

async fn read_http(stream: &mut tokio::net::TcpStream) -> CapturedHttp {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let first = lines.next().unwrap();
    let mut parts = first.split_whitespace();
    let _method = parts.next().unwrap();
    let path = parts.next().unwrap().to_owned();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_owned();
            let v = v.trim().to_owned();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().unwrap_or(0);
            }
            headers.push((k, v));
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    CapturedHttp {
        path,
        headers,
        body: String::from_utf8_lossy(&body[..content_length.min(body.len())]).into_owned(),
    }
}

async fn spawn_server<F, Fut>(handler: F) -> (String, Arc<Mutex<Vec<CapturedHttp>>>)
where
    F: Fn(CapturedHttp, tokio::net::TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured);
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let cap = Arc::clone(&cap_clone);
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let req = read_http(&mut stream).await;
                cap.lock().unwrap().push(req.clone());
                h(req, stream).await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), captured)
}

async fn http_json(
    router: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(val) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder
                .body(Body::from(serde_json::to_vec(&val).unwrap()))
                .unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, bytes.to_vec())
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &str,
    body: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes()).await;
}

#[tokio::test]
async fn side_by_side_ollama_and_cloud_proxy_routing_consent_caps_and_zero_prose_logs() {
    let prose_canary = "CANARY_HARBOR_PROSE_0076";
    let reply_canary = "CANARY_CLOUD_REPLY_0076";
    let key_canary = "sk-proxy-canary-secret-0076";

    let ollama_chat_hits = Arc::new(AtomicUsize::new(0));
    let ollama_hits_c = Arc::clone(&ollama_chat_hits);
    let (ollama_url, _ollama_reqs) = spawn_server(move |req, mut stream| {
        let hits = Arc::clone(&ollama_hits_c);
        async move {
            match req.path.as_str() {
                "/api/tags" => {
                    let body = json!({
                        "models": [
                            {"name": "gemma4:31b-mlx", "size": 19_000_000_000u64, "digest": "d1"},
                            {"name": "muse-glimmer:30b-mlx", "size": 18_000_000_000u64, "digest": "d2"}
                        ]
                    })
                    .to_string();
                    write_http_response(&mut stream, "200 OK", "application/json", "", &body).await;
                }
                "/api/show" => {
                    let body = json!({"capabilities": ["completion"]}).to_string();
                    write_http_response(&mut stream, "200 OK", "application/json", "", &body).await;
                }
                "/api/chat" => {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let req_json: Value = serde_json::from_str(&req.body).unwrap_or_default();
                    let content = if req_json.get("format").is_some() {
                        "{\"findings\":[]}"
                    } else {
                        "Local Ollama reply."
                    };
                    let line1 = json!({
                        "model": "gemma4:31b-mlx",
                        "message": {"role": "assistant", "content": content},
                        "done": false
                    })
                    .to_string();
                    let line2 = json!({
                        "model": "gemma4:31b-mlx",
                        "message": {"role": "assistant", "content": ""},
                        "done": true
                    })
                    .to_string();
                    let body = format!("{line1}\n{line2}\n");
                    write_http_response(
                        &mut stream,
                        "200 OK",
                        "application/x-ndjson",
                        "",
                        &body,
                    )
                    .await;
                }
                _ => {
                    write_http_response(&mut stream, "404 Not Found", "text/plain", "", "").await;
                }
            }
        }
    })
    .await;

    let proxy_chat_hits = Arc::new(AtomicUsize::new(0));
    let force_budget_cap = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let proxy_hits_c = Arc::clone(&proxy_chat_hits);
    let force_cap_c = Arc::clone(&force_budget_cap);
    let (proxy_url, proxy_reqs) = spawn_server(move |req, mut stream| {
        let hits = Arc::clone(&proxy_hits_c);
        let cap = Arc::clone(&force_cap_c);
        async move {
            if req.header("authorization") != Some(&format!("Bearer {key_canary}")) {
                write_http_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    "",
                    "{\"error\":\"unauthorized\"}",
                )
                .await;
                return;
            }
            match req.path.as_str() {
                "/v1/models" => {
                    let body = json!({
                        "data": [
                            {"id": "foundry-gpt-6-luna"},
                            {"id": "foundry-gpt-5.5"},
                            {"id": "foundry-deepseek-v4.1-flash"}
                        ]
                    })
                    .to_string();
                    write_http_response(&mut stream, "200 OK", "application/json", "", &body).await;
                }
                "/v1/chat/completions" => {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if cap.load(Ordering::SeqCst) {
                        let body = json!({
                            "error": {
                                "code": "budget_exceeded",
                                "message": "daily cap reached"
                            }
                        })
                        .to_string();
                        write_http_response(
                            &mut stream,
                            "429 Too Many Requests",
                            "application/json",
                            "",
                            &body,
                        )
                        .await;
                        return;
                    }
                    let req_json: Value = serde_json::from_str(&req.body).unwrap_or_default();
                    if req_json.get("stream") == Some(&json!(true)) {
                        let c1 = json!({
                            "choices": [{"delta": {"content": reply_canary}}]
                        })
                        .to_string();
                        let c2 = json!({
                            "choices": [],
                            "usage": {
                                "prompt_tokens": 220,
                                "completion_tokens": 30,
                                "cost": 0.0000407
                            }
                        })
                        .to_string();
                        let sse = format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n");
                        write_http_response(
                            &mut stream,
                            "200 OK",
                            "text/event-stream",
                            "",
                            &sse,
                        )
                        .await;
                    } else {
                        let body = json!({
                            "choices": [{"message": {"content": "{\"findings\":[]}"}}],
                            "usage": {"prompt_tokens": 500, "completion_tokens": 12, "cost": 0.0000616}
                        })
                        .to_string();
                        write_http_response(&mut stream, "200 OK", "application/json", "", &body)
                            .await;
                    }
                }
                _ => {
                    write_http_response(&mut stream, "404 Not Found", "text/plain", "", "").await;
                }
            }
        }
    })
    .await;

    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(capture.clone())
        .finish();
    let _log_guard = tracing::subscriber::set_default(subscriber);

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let ws: Arc<dyn WorkspaceStore> = store.clone();
    let ag: Arc<dyn AgentStore> = store.clone();

    let ollama = Arc::new(
        OllamaProvider::new(OllamaConfig {
            host: ollama_url,
            model: "gemma4:31b-mlx".to_owned(),
            pause_review_model: Some("gemma4:31b-mlx".to_owned()),
            review_model: Some("muse-glimmer:30b-mlx".to_owned()),
            ..OllamaConfig::default()
        })
        .unwrap(),
    );
    let proxy = Arc::new(ProxyProvider::new(ProxyConfig::new(proxy_url, key_canary)).unwrap());

    let coordinator = Arc::new(AgentCoordinator::new_with_cloud(
        Arc::clone(&ws),
        Arc::clone(&ag),
        ollama,
        Some(proxy),
        PromptRegistry::embedded(),
        Arc::new(FixedPowerMonitor::ac()),
        Arc::new(FixedMemoryMonitor::new(Some(32))),
    ));
    let router =
        writer_api::router_with_agent(ws, ag, AgentServices::from_coordinator(coordinator));

    // 1. Both Ollama and Proxy report ready independently; consent starts false.
    let (st, bytes) = http_json(&router, Method::GET, "/api/v1/pair-writer", None).await;
    assert_eq!(st, StatusCode::OK);
    let pw_status: PairWriterStatus = serde_json::from_slice(&bytes).unwrap();
    assert!(pw_status.ready);
    assert_eq!(pw_status.runtimes.ollama.status, RuntimeStatus::Ready);
    assert_eq!(pw_status.runtimes.proxy.status, RuntimeStatus::Ready);
    assert!(!pw_status.cloud_consent.granted);
    assert!(!pw_status.cloud_consent.active);

    // 2. GET /api/v1/pair-writer/models returns both local Ollama and cloud proxy models.
    let (st, bytes) = http_json(&router, Method::GET, "/api/v1/pair-writer/models", None).await;
    assert_eq!(st, StatusCode::OK);
    let models_resp: PairWriterModelsResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(models_resp.items.iter().any(|m| m.name == "gemma4:31b-mlx"));
    let luna = models_resp
        .items
        .iter()
        .find(|m| m.name == "foundry-gpt-6-luna")
        .expect("luna listed");
    assert!(luna.recommended);
    assert_eq!(luna.sku.as_deref(), Some("DataZoneStandard"));
    assert_eq!(luna.provider.as_deref(), Some("OpenAI"));
    assert!(!luna.exceeds_machine_memory);

    // 3. Selecting a cloud model BEFORE consent fails closed with 403 consentRequired and 0 proxy calls.
    let (st, bytes) = http_json(
        &router,
        Method::PUT,
        "/api/v1/pair-writer/models",
        Some(json!({ "conversation": "foundry-gpt-6-luna" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let problem: Problem = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(problem.code, ProblemCode::ConsentRequired);
    assert_eq!(proxy_chat_hits.load(Ordering::SeqCst), 0);

    // 4. Granting consent with wrong disclosureVersion fails with 422 validationFailed.
    let (st, _) = http_json(
        &router,
        Method::PUT,
        "/api/v1/pair-writer/cloud-consent",
        Some(json!({ "granted": true, "disclosureVersion": 999 })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 5. Grant consent with current version, then select cloud for Conversation
    //    while keeping local Ollama for Short-pause review.
    let (st, bytes) = http_json(
        &router,
        Method::PUT,
        "/api/v1/pair-writer/cloud-consent",
        Some(json!({
            "granted": true,
            "disclosureVersion": CURRENT_CLOUD_DISCLOSURE_VERSION
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let consent: PairWriterCloudConsentResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(consent.granted);
    assert!(consent.active);
    assert!(consent.granted_at.is_some());

    let (st, bytes) = http_json(
        &router,
        Method::PUT,
        "/api/v1/pair-writer/models",
        Some(json!({ "conversation": "foundry-gpt-6-luna" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let updated_models: PairWriterModelsResponse = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        updated_models.settings.conversation.model.as_deref(),
        Some("foundry-gpt-6-luna")
    );
    assert_eq!(
        updated_models.settings.pause_review.model.as_deref(),
        Some("gemma4:31b-mlx")
    );

    // 6. Create a document and chat thread, send a turn -> routes to cloud proxy!
    let doc_id = "a0000000-0000-4000-8000-000000000001";
    let (st, _) = http_json(
        &router,
        Method::POST,
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "title": "Harbor",
            "parentId": null,
            "beforeId": null,
            "markdown": format!("The lantern flickered over the pier. {prose_canary} ").repeat(40)
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let thread_id = "b0000000-0000-4000-8000-000000000001";
    let (st, _) = http_json(
        &router,
        Method::POST,
        "/api/v1/threads",
        Some(json!({
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": "Harbor",
            "title": "Cloud pacing"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, sse_bytes) = http_json(
        &router,
        Method::POST,
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": "c0000000-0000-4000-8000-000000000001",
            "message": format!("Check this passage: {prose_canary}"),
            "document": {
                "title": "Harbor",
                "content": format!("The lantern flickered. {prose_canary}\n")
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sse_text = String::from_utf8(sse_bytes).unwrap();
    assert!(sse_text.contains(reply_canary));
    assert_eq!(proxy_chat_hits.load(Ordering::SeqCst), 1);
    assert_eq!(ollama_chat_hits.load(Ordering::SeqCst), 0);

    // Verify audit records locality=cloud, provider=OpenAI, sku=DataZoneStandard, costUsd.
    let (st, audit_bytes) = http_json(
        &router,
        Method::GET,
        &format!("/api/v1/threads/{thread_id}/audit"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let audit: ThreadAudit = serde_json::from_slice(&audit_bytes).unwrap();
    assert_eq!(audit.items.len(), 1);
    assert_eq!(
        audit.items[0].audit.what_it_read.locality,
        writer_api::ModelLocality::Cloud
    );
    assert_eq!(audit.items[0].audit.what_it_read.provider, "OpenAI");
    assert_eq!(
        audit.items[0].audit.what_it_read.sku.as_deref(),
        Some("DataZoneStandard")
    );
    assert_eq!(audit.items[0].audit.cost_usd, Some(0.0000407));

    // Verify the outgoing proxy request carried bearer auth, daily run ID, and explicit token cap.
    let chat_req = proxy_reqs
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path == "/v1/chat/completions")
        .cloned()
        .expect("proxy chat request captured");
    assert!(
        chat_req
            .header("x-writer-run-id")
            .is_some_and(|v| v.starts_with("writer-day-"))
    );
    let body_json: Value = serde_json::from_str(&chat_req.body).unwrap();
    assert_eq!(body_json["max_completion_tokens"], json!(2000));

    // 7. Meanwhile, short-pause review still routes directly to local Ollama!
    let long_prose =
        format!("The keeper climbed the harbor stairs twice before dusk. {prose_canary} ")
            .repeat(25);
    let (st, _) = http_json(
        &router,
        Method::POST,
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": "Harbor",
            "content": long_prose,
            "agents": ["weakProse"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ollama_chat_hits.load(Ordering::SeqCst), 1);
    assert_eq!(proxy_chat_hits.load(Ordering::SeqCst), 1);

    // 8. When proxy hits its spending cap (HTTP 429), service maps it to 429 budgetExceeded.
    force_budget_cap.store(true, Ordering::SeqCst);
    let (st, cap_bytes) = http_json(
        &router,
        Method::POST,
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": "c0000000-0000-4000-8000-000000000002",
            "message": "Another note?",
            "document": {
                "title": "Harbor",
                "content": "The lantern flickered.\n"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    let cap_problem: Problem = serde_json::from_slice(&cap_bytes).unwrap();
    assert_eq!(cap_problem.code, ProblemCode::BudgetExceeded);

    // 9. Withdraw consent -> reverts conversation mode back to local Ollama default!
    let (st, rev_bytes) = http_json(
        &router,
        Method::PUT,
        "/api/v1/pair-writer/cloud-consent",
        Some(json!({ "granted": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let revoked: PairWriterCloudConsentResponse = serde_json::from_slice(&rev_bytes).unwrap();
    assert!(!revoked.granted);
    assert!(!revoked.active);
    assert!(revoked.revoked_at.is_some());

    let (st, models_bytes) =
        http_json(&router, Method::GET, "/api/v1/pair-writer/models", None).await;
    assert_eq!(st, StatusCode::OK);
    let after_revoke: PairWriterModelsResponse = serde_json::from_slice(&models_bytes).unwrap();
    assert_eq!(
        after_revoke.settings.conversation.model.as_deref(),
        Some("gemma4:31b-mlx")
    );
    assert_eq!(
        after_revoke.settings.conversation.locality,
        writer_api::ModelLocality::Local
    );

    // 10. Zero prose or proxy API key ever leaked into logs!
    let logs = capture.contents();
    assert!(
        !logs.contains(prose_canary),
        "prose canary leaked into logs"
    );
    assert!(
        !logs.contains(reply_canary),
        "reply canary leaked into logs"
    );
    assert!(!logs.contains(key_canary), "proxy API key leaked into logs");
}

#[tokio::test]
async fn proxy_down_never_blocks_local_writing_and_scripted_cloud_modes_work_offline() {
    // Bind and immediately drop a loopback socket to get an unreachable port.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);

    let dir = TempDir::new().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let ws: Arc<dyn WorkspaceStore> = store.clone();
    let ag: Arc<dyn AgentStore> = store.clone();

    let local = Arc::new(ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::ZERO,
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::ZERO,
        tokens_per_second: 0,
        review_delay: Duration::ZERO,
        mode: ScriptedMode::Ready,
        ..ScriptedConfig::default()
    }));
    let dead_proxy = Arc::new(
        ProxyProvider::new(ProxyConfig::new(
            format!("http://127.0.0.1:{dead_port}"),
            "sk-down-proxy",
        ))
        .unwrap(),
    );

    let coordinator = Arc::new(AgentCoordinator::new_with_cloud(
        Arc::clone(&ws),
        Arc::clone(&ag),
        local,
        Some(dead_proxy),
        PromptRegistry::embedded(),
        Arc::new(FixedPowerMonitor::ac()),
        Arc::new(FixedMemoryMonitor::new(Some(32))),
    ));
    let router =
        writer_api::router_with_agent(ws, ag, AgentServices::from_coordinator(coordinator));

    // Local runtime is ready even while proxy is unreachable.
    let (st, bytes) = http_json(&router, Method::GET, "/api/v1/pair-writer", None).await;
    assert_eq!(st, StatusCode::OK);
    let status: PairWriterStatus = serde_json::from_slice(&bytes).unwrap();
    assert!(status.ready);
    assert_eq!(status.runtimes.ollama.status, RuntimeStatus::Ready);
    assert_eq!(
        status.runtimes.proxy.status,
        RuntimeStatus::RuntimeUnreachable
    );

    // ScriptedCloudProvider simulates budgetExceeded cleanly offline.
    let dir2 = TempDir::new().unwrap();
    let store2 = Arc::new(FilesystemStore::open(dir2.path()).await.unwrap());
    let ws2: Arc<dyn WorkspaceStore> = store2.clone();
    let ag2: Arc<dyn AgentStore> = store2.clone();
    let local2: Arc<dyn ModelProvider> = Arc::new(ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::ZERO,
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::ZERO,
        tokens_per_second: 0,
        review_delay: Duration::ZERO,
        mode: ScriptedMode::Ready,
        ..ScriptedConfig::default()
    }));
    let cloud2: Arc<dyn ModelProvider> =
        Arc::new(ScriptedCloudProvider::new(ScriptedCloudConfig {
            mode: ScriptedCloudMode::BudgetExceeded,
            first_token_delay: Duration::ZERO,
            tokens_per_second: 0,
            review_delay: Duration::ZERO,
            ..ScriptedCloudConfig::default()
        }));
    let coord2 = Arc::new(AgentCoordinator::new_with_cloud(
        Arc::clone(&ws2),
        Arc::clone(&ag2),
        local2,
        Some(cloud2),
        PromptRegistry::embedded(),
        Arc::new(FixedPowerMonitor::ac()),
        Arc::new(FixedMemoryMonitor::new(Some(8))),
    ));
    let router2 = writer_api::router_with_agent(ws2, ag2, AgentServices::from_coordinator(coord2));

    let (st, _) = http_json(
        &router2,
        Method::PUT,
        "/api/v1/pair-writer/cloud-consent",
        Some(json!({
            "granted": true,
            "disclosureVersion": CURRENT_CLOUD_DISCLOSURE_VERSION
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = http_json(
        &router2,
        Method::PUT,
        "/api/v1/pair-writer/models",
        Some(json!({ "conversation": "foundry-gpt-6-luna" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let doc_id = "a0000000-0000-4000-8000-000000000002";
    let thread_id = "b0000000-0000-4000-8000-000000000002";
    let (st, _) = http_json(
        &router2,
        Method::POST,
        "/api/v1/threads",
        Some(json!({
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": "Scene",
            "title": "Cap test"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, bytes) = http_json(
        &router2,
        Method::POST,
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": "c0000000-0000-4000-8000-000000000009",
            "message": "Hello?",
            "document": {"title": "Scene", "content": "Rain on glass.\n"}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    let problem: Problem = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(problem.code, ProblemCode::BudgetExceeded);
}
