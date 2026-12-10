//! Integration tests for the multi-prompt catalog, opt-in Chat A/B trials
//! (model-only, prompt-only, and combined), randomized blind presentation,
//! single-reply thread history commitment, host memory checks, zero-prose
//! statistics persistence, and evals export.

use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;
use writer_agent::{AgentCoordinator, PromptRegistry};
use writer_agent_contract::{
    AgentServices, FixedMemoryMonitor, FixedPowerMonitor, ModelProvider, RawPowerReading,
};
use writer_api::{
    AbChoice, AbOutcome, AbSlot, AbStatsExport, AbStatsExportKind, AbTrialEndedReason, AbTrialMode,
    AbTrialVariation, AbTurnDeltaEvent, BackgroundAgent, Document, DocumentFindings,
    DocumentReviewAbChoiceResponse, PairWriterAbStatsResponse, PairWriterAbTrialResponse,
    PairWriterPromptsResponse, PendingAbComparison, PendingAbComparisonResponse,
    PendingReviewAbComparison, PendingReviewAbComparisonResponse, Problem, ProblemCode, PromptMode,
    PromptSource, ThreadTurnChoiceResponse, TurnList,
};
use writer_provider_scripted::{
    DEFAULT_SCRIPTED_MODEL, ScriptedConfig, ScriptedMode, ScriptedProvider,
};
use writer_storage::AgentStore;
use writer_storage_fs::FilesystemStore;

const DOC_MARKER: &str = "SYNTHETIC-AB-DOC-CANARY-7f41c8";
const MSG_MARKER: &str = "SYNTHETIC-AB-MSG-CANARY-3a90e2";
const PROMPT_BODY_MARKER: &str = "SYNTHETIC-AB-PROMPT-BODY-CANARY-5c82d1";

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

fn assert_no_canaries_in_logs() {
    let logs = String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned();
    for marker in [DOC_MARKER, MSG_MARKER, PROMPT_BODY_MARKER] {
        assert!(
            !logs.contains(marker),
            "captured log contained canary {marker}:\n{logs}"
        );
    }
}

fn fast_scripted_with_models(default_model: &str, available: Vec<&str>) -> Arc<dyn ModelProvider> {
    Arc::new(ScriptedProvider::new(ScriptedConfig {
        first_token_delay: Duration::from_millis(2),
        per_1000_words_delay: Duration::ZERO,
        followup_first_token_delay: Duration::from_millis(1),
        tokens_per_second: 0,
        review_delay: Duration::from_millis(1),
        mode: ScriptedMode::Ready,
        model: default_model.to_owned(),
        available_models: available.into_iter().map(str::to_owned).collect(),
    }))
}

async fn setup_router(
    provider: Arc<dyn ModelProvider>,
    prompts: PromptRegistry,
    memory_gb: Option<u32>,
    power: RawPowerReading,
) -> (TempDir, Arc<FilesystemStore>, Arc<AgentCoordinator>, Router) {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let coordinator = Arc::new(AgentCoordinator::new_with_monitors(
        store.clone(),
        store.clone(),
        provider,
        prompts,
        Arc::new(FixedPowerMonitor::new(power)),
        Arc::new(FixedMemoryMonitor::new(memory_gb)),
    ));
    let router = writer_api::router_with_agent(
        store.clone(),
        store.clone(),
        AgentServices::from_coordinator(coordinator.clone()),
    );
    (dir, store, coordinator, router)
}

async fn send_json(
    router: &Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn parse_sse(body: &str) -> Vec<(String, String)> {
    let mut events = Vec::new();
    let mut event_name = String::new();
    let mut data_lines = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            if !event_name.is_empty() || !data_lines.is_empty() {
                events.push((std::mem::take(&mut event_name), data_lines.join("\n")));
                data_lines.clear();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_owned());
        }
    }
    if !event_name.is_empty() || !data_lines.is_empty() {
        events.push((event_name, data_lines.join("\n")));
    }
    events
}

async fn create_doc_and_thread(router: &Router, doc_id: &str, thread_id: &str) {
    let (status, _) = send_json(
        router,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": format!("The brass lantern swung over the stone quay beside {DOC_MARKER}.\n")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = send_json(
        router,
        "POST",
        "/api/v1/threads",
        Some(json!({
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": "Harbor Scene"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn prompt_catalog_lists_embedded_and_dir_templates_and_persists_runtime_switch() {
    let prompts_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        prompts_dir.path().join("conversation-grounded.txt"),
        "[system]\nBase grounded prompt.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
    )
    .unwrap();
    std::fs::write(
        prompts_dir.path().join("conversation-editorial.txt"),
        format!(
            "[system]\nEditorial craft prompt with {PROMPT_BODY_MARKER}.\n[user]\n{{{{documents}}}}\n{{{{selection}}}}\nThe writer asks: {{{{request}}}}\n"
        ),
    )
    .unwrap();

    let registry = PromptRegistry::from_dir(prompts_dir.path()).unwrap();
    let provider = fast_scripted_with_models(DEFAULT_SCRIPTED_MODEL, vec![DEFAULT_SCRIPTED_MODEL]);
    let (dir, store, _coord, router) = setup_router(
        provider.clone(),
        registry.clone(),
        Some(48),
        RawPowerReading::default(),
    )
    .await;

    let (status, body) = send_json(&router, "GET", "/api/v1/pair-writer/prompts", None).await;
    assert_eq!(status, StatusCode::OK);
    // Prompt body text is never exposed in the catalog API.
    assert!(!body.contains(PROMPT_BODY_MARKER));

    let resp: PairWriterPromptsResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(resp.settings.conversation.prompt, "conversation-grounded");
    assert!(!resp.settings.conversation.customized);
    assert!(resp.items.iter().any(|p| {
        p.name == "conversation-editorial"
            && p.mode == PromptMode::Conversation
            && p.source == PromptSource::Directory
            && p.version.starts_with("conversation-editorial@")
    }));
    assert!(resp.items.iter().any(|p| p.name == "conversation-concise"));
    assert!(resp.items.iter().any(|p| p.name == "conversation-sharp"));

    // Reject unknown prompt or wrong-mode prompt.
    let (status, err_body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/prompts",
        Some(json!({ "conversation": "pause-combined-focused" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Problem = serde_json::from_str(&err_body).unwrap();
    assert_eq!(problem.code, ProblemCode::ValidationFailed);
    assert_eq!(problem.errors[0].pointer, "/conversation");

    // Switch conversation prompt at runtime.
    let (status, body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/prompts",
        Some(json!({ "conversation": "conversation-editorial" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated: PairWriterPromptsResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(
        updated.settings.conversation.prompt,
        "conversation-editorial"
    );
    assert!(updated.settings.conversation.customized);

    // Persists across store reopen and coordinator re-initialization.
    drop(router);
    drop(_coord);
    drop(store);
    let reopened = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let persisted = reopened.get_settings().await.unwrap();
    assert_eq!(
        persisted.conversation_prompt.as_deref(),
        Some("conversation-editorial")
    );
    let new_coord = Arc::new(AgentCoordinator::new(
        reopened.clone(),
        reopened.clone(),
        provider,
        registry,
    ));
    new_coord.initialize_settings(&persisted);
    assert_eq!(
        new_coord.prompt_settings().conversation,
        "conversation-editorial"
    );
    assert_no_canaries_in_logs();
}

#[tokio::test]
async fn ab_trial_refuses_two_model_pair_exceeding_memory_but_allows_prompt_only_same_model() {
    let provider = fast_scripted_with_models(
        "gemma4:31b-mlx",
        vec!["gemma4:31b-mlx", "muse-glimmer:30b-mlx"],
    );
    // 32 GB host -> 20.0 GB budget. gemma4:31b-mlx (18.3 GB) fits alone,
    // but gemma4:31b-mlx + muse-glimmer:30b-mlx (35.6 GB) exceeds 20.0 GB.
    let (_dir, _store, _coord, router) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(32),
        RawPowerReading {
            source: writer_agent::PowerSource::Battery,
            battery_percent: Some(72),
            low_power_mode: false,
        },
    )
    .await;

    let (status, err_body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerModel": "muse-glimmer:30b-mlx",
            "samplingPercent": 100,
            "maxSamples": 5
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Problem = serde_json::from_str(&err_body).unwrap();
    assert_eq!(problem.code, ProblemCode::ValidationFailed);
    assert_eq!(problem.errors[0].pointer, "/challengerModel");
    assert!(problem.errors[0].detail.contains("35.6 GB"));

    // Prompt-only trial on the same resident model succeeds on the 32 GB host!
    let (status, body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerPrompt": "conversation-concise",
            "samplingPercent": 100,
            "maxSamples": 4
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let resp: PairWriterAbTrialResponse = serde_json::from_str(&body).unwrap();
    let trial = resp.trial.expect("trial configured");
    assert_eq!(trial.varies, AbTrialVariation::Prompt);
    assert!(!trial.cost_estimate.requires_second_model_memory);
    assert!(trial.cost_estimate.on_battery);
    assert!(trial.cost_estimate.battery_note.contains("battery"));
    assert!(
        trial
            .cost_estimate
            .estimated_extra_seconds_per_sample
            .is_some()
    );
}

#[tokio::test]
async fn sampled_chat_ab_trials_stay_blind_commit_only_chosen_reply_stop_at_cap_and_store_zero_prose()
 {
    let prompts_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        prompts_dir.path().join("conversation-grounded.txt"),
        "[system]\nGrounded base.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
    )
    .unwrap();
    std::fs::write(
        prompts_dir.path().join("conversation-canary.txt"),
        format!(
            "[system]\nChallenger prompt {PROMPT_BODY_MARKER}.\n[user]\n{{{{documents}}}}\n{{{{selection}}}}\nThe writer asks: {{{{request}}}}\n"
        ),
    )
    .unwrap();
    let registry = PromptRegistry::from_dir(prompts_dir.path()).unwrap();

    // 48 GB host fits both gemma4:31b-mlx (18.3 GB) and qwen3.8:27b-mlx (15.0 GB) = 33.3 GB <= 36.0 GB.
    let provider =
        fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx", "qwen3.8:27b-mlx"]);
    let (dir, _store, _coord, router) =
        setup_router(provider, registry, Some(48), RawPowerReading::default()).await;

    let doc_id = "11111111-1111-4111-8111-111111111111";
    let thread_id = "22222222-2222-4222-8222-222222222222";
    create_doc_and_thread(&router, doc_id, thread_id).await;

    // Start a combined model-and-prompt trial capped at 2 samples.
    let (status, body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerModel": "qwen3.8:27b-mlx",
            "challengerPrompt": "conversation-canary",
            "samplingPercent": 100,
            "maxSamples": 2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let configured: PairWriterAbTrialResponse = serde_json::from_str(&body).unwrap();
    let trial = configured.trial.unwrap();
    assert_eq!(trial.varies, AbTrialVariation::Both);
    assert!(trial.cost_estimate.requires_second_model_memory);

    // Turn 1: sampled blind A/B turn.
    let turn1_id = "33333333-3333-4333-8333-333333333301";
    let (status, sse_body) = send_json(
        &router,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": turn1_id,
            "message": format!("How can I sharpen this opening with {MSG_MARKER}?"),
            "document": {
                "title": "Harbor Scene",
                "content": format!("The brass lantern swung over the stone quay beside {DOC_MARKER}.\n")
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Blindness check: SSE stream must NEVER contain model names, prompt names, or prompt digests!
    for secret in [
        "gemma4:31b-mlx",
        "qwen3.8:27b-mlx",
        "conversation-grounded",
        "conversation-canary",
        &trial.baseline.prompt_digest,
        &trial.challenger.prompt_digest,
        PROMPT_BODY_MARKER,
    ] {
        assert!(
            !sse_body.contains(secret),
            "blind SSE stream leaked '{secret}':\n{sse_body}"
        );
    }

    let events = parse_sse(&sse_body);
    let mut seen_a = false;
    let mut seen_b = false;
    let mut saw_b_before_a = false;
    let mut ready: Option<PendingAbComparison> = None;
    for (ev, data) in &events {
        if ev == "abDelta" {
            let delta: AbTurnDeltaEvent = serde_json::from_str(data).unwrap();
            match delta.slot {
                AbSlot::A => {
                    if seen_b {
                        // A must finish completely before B starts (sequential execution).
                        panic!("received slot A delta after slot B delta");
                    }
                    seen_a = true;
                }
                AbSlot::B => {
                    if !seen_a {
                        saw_b_before_a = true;
                    }
                    seen_b = true;
                }
            }
        } else if ev == "abReady" {
            ready = Some(serde_json::from_str(data).unwrap());
        }
    }
    assert!(seen_a && seen_b && !saw_b_before_a);
    let pending = ready.expect("abReady emitted");
    assert_eq!(pending.turn_id, turn1_id);
    assert_ne!(pending.reply_a, pending.reply_b);

    // Pending comparison endpoint also returns blind replies without identity.
    let (status, pend_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/threads/{thread_id}/pending-comparison"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!pend_body.contains("gemma4:31b-mlx"));
    assert!(!pend_body.contains("qwen3.8:27b-mlx"));
    let pend_resp: PendingAbComparisonResponse = serde_json::from_str(&pend_body).unwrap();
    assert_eq!(pend_resp.comparison.as_ref().unwrap().turn_id, turn1_id);

    // Choose Option B for Turn 1.
    let (status, choice_body) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/threads/{thread_id}/turns/{turn1_id}/choice"),
        Some(json!({ "choice": "b" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let choice_resp: ThreadTurnChoiceResponse = serde_json::from_str(&choice_body).unwrap();
    assert_eq!(choice_resp.turn.assistant_reply, pending.reply_b);
    assert_ne!(choice_resp.turn.assistant_reply, pending.reply_a);
    assert!(choice_resp.trial_active);
    assert!(!choice_resp.trial_completed);

    // Persisted thread history holds ONLY Option B (the chosen reply), never Option A!
    let (status, turns_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/threads/{thread_id}/turns"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert_eq!(turns.items.len(), 1);
    assert_eq!(turns.items[0].assistant_reply, pending.reply_b);
    assert!(!turns_body.contains(&pending.reply_a));

    // Turn 2: sampled turn resolved as Tie -> commits baseline reply and completes the 2-sample trial!
    let turn2_id = "33333333-3333-4333-8333-333333333302";
    let (status, sse2) = send_json(
        &router,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": turn2_id,
            "message": "Follow-up question about pacing.",
            "document": {
                "title": "Harbor Scene",
                "content": format!("The brass lantern swung over the stone quay beside {DOC_MARKER}.\n")
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events2 = parse_sse(&sse2);
    assert!(events2.iter().any(|(ev, _)| ev == "abReady"));

    let (status, tie_body) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/threads/{thread_id}/turns/{turn2_id}/choice"),
        Some(json!({ "choice": "tie" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tie_resp: ThreadTurnChoiceResponse = serde_json::from_str(&tie_body).unwrap();
    assert_eq!(tie_resp.outcome, AbOutcome::Tie);
    // Tie commits baseline variant into thread history.
    assert_eq!(tie_resp.turn.what_it_read.model, "gemma4:31b-mlx");
    assert!(tie_resp.trial_completed);
    assert!(!tie_resp.trial_active);

    // Turn 3: trial has ended (countReached), so next turn runs normal single-reply mode!
    let turn3_id = "33333333-3333-4333-8333-333333333303";
    let (status, sse3) = send_json(
        &router,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": turn3_id,
            "message": "One more craft note.",
            "document": {
                "title": "Harbor Scene",
                "content": format!("The brass lantern swung over the stone quay beside {DOC_MARKER}.\n")
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events3 = parse_sse(&sse3);
    assert!(events3.iter().any(|(ev, _)| ev == "done"));
    assert!(!events3.iter().any(|(ev, _)| ev == "abReady"));

    // Verify trial status reports countReached.
    let (status, trial_body) =
        send_json(&router, "GET", "/api/v1/pair-writer/ab-trial", None).await;
    assert_eq!(status, StatusCode::OK);
    let trial_state: PairWriterAbTrialResponse = serde_json::from_str(&trial_body).unwrap();
    let ended = trial_state.trial.unwrap();
    assert!(!ended.active);
    assert_eq!(ended.completed_samples, 2);
    assert_eq!(ended.ended_reason, Some(AbTrialEndedReason::CountReached));

    // Verify zero-prose statistics and evals export.
    let (status, stats_body) =
        send_json(&router, "GET", "/api/v1/pair-writer/ab-stats", None).await;
    assert_eq!(status, StatusCode::OK);
    let stats: PairWriterAbStatsResponse = serde_json::from_str(&stats_body).unwrap();
    assert_eq!(stats.total_samples, 2);
    assert_eq!(stats.variants.len(), 2);
    assert_eq!(stats.matchups.len(), 1);
    assert_eq!(stats.matchups[0].ties, 1);
    assert_eq!(
        stats.matchups[0].baseline_wins + stats.matchups[0].challenger_wins,
        1
    );
    assert!(stats.matchups[0].baseline_mean_first_token_ms.is_some());
    assert!(stats.matchups[0].challenger_mean_total_ms.is_some());

    let (status, export_body) =
        send_json(&router, "GET", "/api/v1/pair-writer/ab-stats/export", None).await;
    assert_eq!(status, StatusCode::OK);
    let exported: AbStatsExport = serde_json::from_str(&export_body).unwrap();
    assert_eq!(exported.kind, AbStatsExportKind::AbTrials);
    assert_eq!(exported.schema_version, 1);
    assert_eq!(exported.total_samples, 2);

    // Zero-prose invariant across API responses, on-disk stats/settings, and logs!
    let stats_disk =
        std::fs::read_to_string(dir.path().join("workspace/.writer/agent/ab-stats.json")).unwrap();
    let settings_disk =
        std::fs::read_to_string(dir.path().join("workspace/.writer/agent/settings.json")).unwrap();
    for payload in [&stats_body, &export_body, &stats_disk, &settings_disk] {
        for forbidden in [
            DOC_MARKER,
            MSG_MARKER,
            PROMPT_BODY_MARKER,
            "brass lantern",
            "Harbor Scene",
            &pending.reply_a,
            &pending.reply_b,
        ] {
            assert!(
                !payload.contains(forbidden),
                "zero-prose invariant broken; found '{forbidden}' in:\n{payload}"
            );
        }
    }
    assert_no_canaries_in_logs();
}

#[tokio::test]
async fn ab_trial_stops_when_period_ends_and_randomizes_ab_order() {
    let provider =
        fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx", "qwen3.8:27b-mlx"]);
    let (_dir, store, coord, router) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(48),
        RawPowerReading::default(),
    )
    .await;

    let doc_id = "44444444-4444-4444-8444-444444444444";
    let thread_id = "55555555-5555-4555-8555-555555555555";
    create_doc_and_thread(&router, doc_id, thread_id).await;

    // 1. Configuring a trial with a past endsAt is rejected with 422.
    let (status, err_body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerModel": "qwen3.8:27b-mlx",
            "samplingPercent": 100,
            "endsAt": "2020-01-01T00:00:00Z"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let err_problem: Problem = serde_json::from_str(&err_body).unwrap();
    assert_eq!(err_problem.code, ProblemCode::ValidationFailed);
    assert_eq!(err_problem.errors[0].pointer, "/endsAt");

    // Seed an active trial whose period already elapsed -> first turn ends it with periodEnded.
    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerModel": "qwen3.8:27b-mlx",
            "samplingPercent": 100,
            "endsAt": "2099-01-01T00:00:00Z"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut settings = store.get_settings().await.unwrap();
    settings.active_ab_trial.as_mut().unwrap().ends_at = Some("2020-01-01T00:00:00.000000Z".into());
    store.replace_settings(settings.clone()).await.unwrap();
    coord.initialize_settings(&settings);

    let (status, sse_expired) = send_json(
        &router,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": "66666666-6666-4666-8666-666666666601",
            "message": "Check opening beat.",
            "document": {
                "title": "Harbor Scene",
                "content": "The fog drifted past the bell buoy.\n"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events_exp = parse_sse(&sse_expired);
    assert!(events_exp.iter().any(|(ev, _)| ev == "done"));
    assert!(!events_exp.iter().any(|(ev, _)| ev == "abReady"));

    let (_, trial_after) = send_json(&router, "GET", "/api/v1/pair-writer/ab-trial", None).await;
    let parsed_after: PairWriterAbTrialResponse = serde_json::from_str(&trial_after).unwrap();
    assert!(!parsed_after.trial.as_ref().unwrap().active);
    assert_eq!(
        parsed_after.trial.as_ref().unwrap().ended_reason,
        Some(AbTrialEndedReason::PeriodEnded)
    );

    // 2. Run a 20-sample model-only trial and pick Option A each time to verify randomized A/B order.
    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerModel": "qwen3.8:27b-mlx",
            "samplingPercent": 100,
            "maxSamples": 20
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let mut outcomes_for_a = BTreeSet::new();
    for i in 1..=20u32 {
        let tid = format!("77777777-7777-4777-8777-{i:012x}");
        let (st, sse) = send_json(
            &router,
            "POST",
            &format!("/api/v1/threads/{thread_id}/turns"),
            Some(json!({
                "turnId": tid,
                "message": "Check sentence cadence.",
                "document": {
                    "title": "Harbor Scene",
                    "content": "The fog drifted past the bell buoy.\n"
                }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(parse_sse(&sse).iter().any(|(ev, _)| ev == "abReady"));

        let (cst, cbody) = send_json(
            &router,
            "PUT",
            &format!("/api/v1/threads/{thread_id}/turns/{tid}/choice"),
            Some(json!({ "choice": AbChoice::A })),
        )
        .await;
        assert_eq!(cst, StatusCode::OK);
        let cresp: ThreadTurnChoiceResponse = serde_json::from_str(&cbody).unwrap();
        outcomes_for_a.insert(format!("{:?}", cresp.outcome));
        if outcomes_for_a.len() == 2 {
            break;
        }
    }
    assert_eq!(
        outcomes_for_a.len(),
        2,
        "randomized A/B ordering should place both baseline and challenger in slot A across trials"
    );
}

#[tokio::test]
async fn changing_baseline_or_prompt_digest_stops_trial_and_stop_preserves_blindness() {
    let prompts_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        prompts_dir.path().join("conversation-grounded.txt"),
        "[system]\nBase grounded prompt.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
    )
    .unwrap();
    std::fs::write(
        prompts_dir.path().join("conversation-alt.txt"),
        "[system]\nAlt prompt v1.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
    )
    .unwrap();
    let registry_v1 = PromptRegistry::from_dir(prompts_dir.path()).unwrap();

    // Review catalog excludes non-interchangeable extraction prompts (story-notes, timeline).
    assert!(
        !registry_v1
            .list_catalog()
            .iter()
            .any(|p| p.name == "story-notes-focused" || p.name == "timeline-focused")
    );

    let provider =
        fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx", "qwen3.8:27b-mlx"]);
    let (dir, _store, _coord, router) = setup_router(
        provider.clone(),
        registry_v1,
        Some(48),
        RawPowerReading::default(),
    )
    .await;

    let doc_id = "88888888-8888-4888-8888-888888888881";
    let thread_id = "88888888-8888-4888-8888-888888888882";
    create_doc_and_thread(&router, doc_id, thread_id).await;

    // Start a model trial, then change the active conversation model -> ends with baselineChanged.
    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerModel": "qwen3.8:27b-mlx",
            "samplingPercent": 100,
            "maxSamples": 5
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/models",
        Some(json!({ "conversation": "qwen3.8:27b-mlx" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, trial_body) = send_json(&router, "GET", "/api/v1/pair-writer/ab-trial", None).await;
    let trial_after_model: PairWriterAbTrialResponse = serde_json::from_str(&trial_body).unwrap();
    assert!(!trial_after_model.trial.as_ref().unwrap().active);
    assert_eq!(
        trial_after_model.trial.as_ref().unwrap().ended_reason,
        Some(AbTrialEndedReason::BaselineChanged)
    );

    // Start a prompt trial, then switch conversation prompt -> ends with baselineChanged.
    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerPrompt": "conversation-alt",
            "samplingPercent": 100,
            "maxSamples": 5
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/prompts",
        Some(json!({ "conversation": "conversation-concise" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, trial_body) = send_json(&router, "GET", "/api/v1/pair-writer/ab-trial", None).await;
    let trial_after_prompt: PairWriterAbTrialResponse = serde_json::from_str(&trial_body).unwrap();
    assert!(!trial_after_prompt.trial.as_ref().unwrap().active);
    assert_eq!(
        trial_after_prompt.trial.as_ref().unwrap().ended_reason,
        Some(AbTrialEndedReason::BaselineChanged)
    );

    // Start a new prompt trial, generate a pending comparison, then Stop it -> neutral WhatItRead.
    let (status, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "challengerPrompt": "conversation-alt",
            "samplingPercent": 100,
            "maxSamples": 5
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, sse) = send_json(
        &router,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": "88888888-8888-4888-8888-888888888803",
            "message": "Check cadence before stopping.",
            "document": {
                "title": "Harbor Scene",
                "content": "The fog drifted past the bell buoy.\n"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(parse_sse(&sse).iter().any(|(ev, _)| ev == "abReady"));

    let (status, _) = send_json(
        &router,
        "DELETE",
        &format!("/api/v1/threads/{thread_id}/stream"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, turns_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/threads/{thread_id}/turns"),
        None,
    )
    .await;
    let turns: TurnList = serde_json::from_str(&turns_body).unwrap();
    assert_eq!(turns.items.len(), 1);
    assert_eq!(turns.items[0].what_it_read.model, "pending-ab-choice");
    assert_eq!(turns.items[0].what_it_read.prompt_version, None);

    // Simulate restart after editing conversation-alt.txt on disk -> persisted trial expires cleanly
    // instead of running the new body under the old digest.
    drop(router);
    drop(_coord);
    drop(_store);
    std::fs::write(
        prompts_dir.path().join("conversation-alt.txt"),
        "[system]\nAlt prompt v2 modified body.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
    )
    .unwrap();
    let registry_v2 = PromptRegistry::from_dir(prompts_dir.path()).unwrap();
    let reopened = Arc::new(FilesystemStore::open(dir.path()).await.unwrap());
    let persisted = reopened.get_settings().await.unwrap();
    let new_coord = Arc::new(AgentCoordinator::new_with_monitors(
        reopened.clone(),
        reopened.clone(),
        provider,
        registry_v2,
        Arc::new(FixedPowerMonitor::ac()),
        Arc::new(FixedMemoryMonitor::new(Some(48))),
    ));
    new_coord.initialize_settings(&persisted);
    let router2 = writer_api::router_with_agent(
        reopened.clone(),
        reopened.clone(),
        AgentServices::from_coordinator(new_coord.clone()),
    );

    let (status, sse_after_edit) = send_json(
        &router2,
        "POST",
        &format!("/api/v1/threads/{thread_id}/turns"),
        Some(json!({
            "turnId": "88888888-8888-4888-8888-888888888804",
            "message": "Check after prompt file changed.",
            "document": {
                "title": "Harbor Scene",
                "content": "The fog drifted past the bell buoy.\n"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events_after = parse_sse(&sse_after_edit);
    assert!(events_after.iter().any(|(ev, _)| ev == "done"));
    assert!(!events_after.iter().any(|(ev, _)| ev == "abReady"));

    let (_, trial_after_restart) =
        send_json(&router2, "GET", "/api/v1/pair-writer/ab-trial", None).await;
    let parsed_restart: PairWriterAbTrialResponse =
        serde_json::from_str(&trial_after_restart).unwrap();
    assert!(!parsed_restart.trial.as_ref().unwrap().active);
    assert_eq!(
        parsed_restart.trial.as_ref().unwrap().ended_reason,
        Some(AbTrialEndedReason::Stopped)
    );
}

fn long_scene_with_weak_prose(marker: &str) -> String {
    let mut paragraphs = vec![
        format!(
            "Elena stepped onto the wet timber pier beside {marker} while the morning tide slapped the pilings. The harbor felt very dark beneath the low timber pier when she saw the unlatched brass locker resting on the stone sill."
        ),
        "She checked the hemp mooring line along the eastern cleat and watched three trawlers ease past the breakwater. None of the skippers looked toward the customs shed, and the bell buoy answered the swell with a flat metallic ring."
            .to_owned(),
        "Inside the shed, the ledger lay open to a dry October entry written in fading iron ink. Salt crusted the brass hinges of the chart table, and a half-burned tallow stub leaned inside a tin saucer beside the window."
            .to_owned(),
    ];
    for i in 1..=6 {
        paragraphs.push(format!(
            "Harbor watch log beat {i}: the tide gauge climbed another inch along the granite wall while gulls wheeled above the pilings and wind rattled the tarpaulin lashed over the spare oars and coiled chain."
        ));
    }
    paragraphs.join("\n\n") + "\n"
}

#[tokio::test]
async fn pause_review_ab_trials_support_model_prompt_combined_blind_choice_and_memory_limits() {
    let provider = fast_scripted_with_models(
        "gemma4:31b-mlx",
        vec!["gemma4:31b-mlx", "muse-glimmer:30b-mlx", "qwen3.8:27b-mlx"],
    );
    // 32 GB machine (20 GB model budget) on battery to exercise memory guard + battery cost notes.
    let (dir, _store, _coord, router) = setup_router(
        provider.clone(),
        PromptRegistry::embedded(),
        Some(32),
        RawPowerReading {
            source: writer_agent::PowerSource::Battery,
            battery_percent: Some(65),
            low_power_mode: false,
        },
    )
    .await;

    let doc_id = "99999999-9999-4999-8999-999999999901";
    let prose = long_scene_with_weak_prose(DOC_MARKER);
    let (status, _) = send_json(
        &router,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": prose
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // 1. Two-model pauseReview trial exceeding 32 GB machine's 20 GB budget is refused.
    let (status, body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "mode": "pauseReview",
            "challengerModel": "muse-glimmer:30b-mlx",
            "samplingPercent": 100,
            "maxSamples": 3
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Problem = serde_json::from_str(&body).unwrap();
    assert_eq!(problem.code, ProblemCode::ValidationFailed);
    assert_eq!(problem.errors[0].pointer, "/challengerModel");

    // 2. Same-model prompt-only pauseReview trial is allowed on 32 GB and reports battery cost.
    let (status, body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "mode": "pauseReview",
            "challengerPrompt": "pause-combined-strict",
            "samplingPercent": 100,
            "maxSamples": 1
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let trial_resp: PairWriterAbTrialResponse = serde_json::from_str(&body).unwrap();
    let trial = trial_resp.trial.unwrap();
    assert_eq!(trial.mode, AbTrialMode::PauseReview);
    assert_eq!(trial.varies, AbTrialVariation::Prompt);
    assert!(!trial.cost_estimate.requires_second_model_memory);
    assert!(trial.cost_estimate.on_battery);
    assert!(trial.cost_estimate.battery_note.contains("On battery"));

    // 3. Trigger pause review -> streams `abReady` (zero `finding` events, zero persisted findings yet!).
    let (status, sse) = send_json(
        &router,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": "Harbor Scene",
            "content": prose
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = parse_sse(&sse);
    assert!(
        !events.iter().any(|(ev, _)| ev == "finding"),
        "sampled pause-review A/B must not emit colliding editor underlines before choice"
    );
    let ab_raw = events
        .iter()
        .find(|(ev, _)| ev == "abReady")
        .map(|(_, data)| data.clone())
        .expect("expected abReady SSE event");
    // Blind view must never reveal model or prompt identity.
    assert!(!ab_raw.contains("gemma4:31b-mlx"));
    assert!(!ab_raw.contains("pause-combined-focused"));
    assert!(!ab_raw.contains("pause-combined-strict"));
    let blind: PendingReviewAbComparison = serde_json::from_str(&ab_raw).unwrap();
    assert_eq!(blind.mode, AbTrialMode::PauseReview);
    assert!(!blind.findings_a.is_empty());
    assert!(!blind.findings_b.is_empty());
    assert_ne!(blind.findings_a[0].note, blind.findings_b[0].note);

    // Zero active findings persisted while comparison is pending.
    let (f_st, f_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/findings"),
        None,
    )
    .await;
    assert_eq!(f_st, StatusCode::OK);
    let before_choice: DocumentFindings = serde_json::from_str(&f_body).unwrap();
    assert!(before_choice.items.is_empty());

    // GET /documents/{docId}/review-ab returns the same blind comparison.
    let (p_st, p_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/review-ab"),
        None,
    )
    .await;
    assert_eq!(p_st, StatusCode::OK);
    let pending_resp: PendingReviewAbComparisonResponse = serde_json::from_str(&p_body).unwrap();
    assert_eq!(
        pending_resp.comparison.as_ref().unwrap().comparison_id,
        blind.comparison_id
    );

    // 4. Submit blind choice (A) -> activates ONLY Option A's findings and completes 1-sample trial.
    let chosen_note = blind.findings_a[0].note.clone();
    let (c_st, c_body) = send_json(
        &router,
        "PUT",
        &format!(
            "/api/v1/documents/{doc_id}/review-ab/{}/choice",
            blind.comparison_id
        ),
        Some(json!({ "choice": "a" })),
    )
    .await;
    assert_eq!(c_st, StatusCode::OK, "{c_body}");
    let choice_resp: DocumentReviewAbChoiceResponse = serde_json::from_str(&c_body).unwrap();
    assert!(choice_resp.trial_completed);
    assert!(!choice_resp.trial_active);
    assert_eq!(choice_resp.findings.len(), blind.findings_a.len());
    assert_eq!(choice_resp.findings[0].note, chosen_note);

    // Persisted findings contain ONLY the chosen set.
    let (_, after_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/findings"),
        None,
    )
    .await;
    let after_choice: DocumentFindings = serde_json::from_str(&after_body).unwrap();
    assert_eq!(after_choice.items.len(), blind.findings_a.len());
    assert_eq!(after_choice.items[0].note, chosen_note);

    // 5. On a 64 GB machine, verify model-only and combined (model + prompt) trials + randomization.
    let (_dir64, _store64, _coord64, router64) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(64),
        RawPowerReading::default(),
    )
    .await;
    let (st, _) = send_json(
        &router64,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": prose
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Combined trial (different model + different prompt).
    let (st, body) = send_json(
        &router64,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "mode": "pauseReview",
            "challengerModel": "muse-glimmer:30b-mlx",
            "challengerPrompt": "pause-combined-strict",
            "samplingPercent": 100,
            "maxSamples": 20
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let comb: PairWriterAbTrialResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(comb.trial.as_ref().unwrap().varies, AbTrialVariation::Both);
    assert!(
        comb.trial
            .as_ref()
            .unwrap()
            .cost_estimate
            .requires_second_model_memory
    );

    // Verify randomized A/B ordering places both baseline and challenger in slot A.
    let mut outcomes = BTreeSet::new();
    for _ in 0..20 {
        let (st, sse_loop) = send_json(
            &router64,
            "POST",
            &format!("/api/v1/documents/{doc_id}/reviews"),
            Some(json!({ "title": "Harbor Scene", "content": prose })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let raw = parse_sse(&sse_loop)
            .into_iter()
            .find(|(ev, _)| ev == "abReady")
            .unwrap()
            .1;
        let b: PendingReviewAbComparison = serde_json::from_str(&raw).unwrap();
        let (cst, cb) = send_json(
            &router64,
            "PUT",
            &format!(
                "/api/v1/documents/{doc_id}/review-ab/{}/choice",
                b.comparison_id
            ),
            Some(json!({ "choice": "a" })),
        )
        .await;
        assert_eq!(cst, StatusCode::OK);
        let cr: DocumentReviewAbChoiceResponse = serde_json::from_str(&cb).unwrap();
        outcomes.insert(format!("{:?}", cr.outcome));
        if outcomes.len() == 2 {
            break;
        }
    }
    assert_eq!(outcomes.len(), 2, "blind slot assignment must randomize");

    // Zero prose in stats and on disk.
    let ab_disk =
        std::fs::read_to_string(dir.path().join("workspace/.writer/agent/ab-stats.json")).unwrap();
    assert!(!ab_disk.contains(DOC_MARKER));
    assert!(!ab_disk.contains("blood ran cold"));
    assert_no_canaries_in_logs();
}

#[tokio::test]
async fn chapter_review_ab_trial_compares_continuity_sets_blindly_and_activates_winner() {
    let provider =
        fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx", "qwen3.8:27b-mlx"]);
    let (dir, _store, coord, router) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(64),
        RawPowerReading::default(),
    )
    .await;

    let book_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaa01";
    let ch1_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaa02";
    let ch2_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaa03";

    let (st, _) = send_json(
        &router,
        "POST",
        "/api/v1/folders",
        Some(json!({
            "folderId": book_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Novel"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let filler = "The harbor wind carried salt across the granite seawall while fishing boats creaked beside the old customs pier and lanterns flickered through the grey mist along the narrow quay. ".repeat(30);
    let ch1_text = format!(
        "Mara had bright green eyes and carried a weathered brass compass beside {DOC_MARKER}.\n\n{filler}\n"
    );
    let ch2_text = format!(
        "Mara had dark brown eyes when she crossed the eastern footbridge at dawn.\n\n{filler}\n"
    );

    for (id, title, md) in [
        (ch1_id, "Chapter 1", &ch1_text),
        (ch2_id, "Chapter 2", &ch2_text),
    ] {
        let (st, _) = send_json(
            &router,
            "POST",
            "/api/v1/documents",
            Some(json!({
                "documentId": id,
                "parentId": book_id,
                "beforeId": null,
                "title": title,
                "markdown": md
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Settle Chapter 1 first without an A/B trial so Story notes capture Mara's green eyes.
    let ch1_item = writer_domain::ItemId::parse(ch1_id).unwrap();
    assert!(coord.settle_document_now(ch1_item, true).await);

    // Start a chapter-settled review A/B trial (varying both model and prompt).
    let (st, body) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "mode": "review",
            "challengerModel": "qwen3.8:27b-mlx",
            "challengerPrompt": "continuity-strict",
            "samplingPercent": 100,
            "maxSamples": 3
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let tr: PairWriterAbTrialResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(tr.trial.as_ref().unwrap().mode, AbTrialMode::Review);
    assert_eq!(tr.trial.as_ref().unwrap().varies, AbTrialVariation::Both);

    // Settle Chapter 2 -> creates a blind side-by-side continuity comparison without persisting findings yet.
    let ch2_item = writer_domain::ItemId::parse(ch2_id).unwrap();
    assert!(coord.settle_document_now(ch2_item, true).await);

    let (_, f_before) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/findings"),
        None,
    )
    .await;
    let before: DocumentFindings = serde_json::from_str(&f_before).unwrap();
    assert!(
        before.items.is_empty(),
        "continuity findings stay inactive until blind choice"
    );

    let (p_st, p_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/review-ab"),
        None,
    )
    .await;
    assert_eq!(p_st, StatusCode::OK);
    assert!(!p_body.contains("gemma4:31b-mlx"));
    assert!(!p_body.contains("qwen3.8:27b-mlx"));
    assert!(!p_body.contains("continuity-focused"));
    assert!(!p_body.contains("continuity-strict"));
    let pending: PendingReviewAbComparisonResponse = serde_json::from_str(&p_body).unwrap();
    let cmp = pending.comparison.expect("expected review comparison");
    assert_eq!(cmp.mode, AbTrialMode::Review);
    assert!(!cmp.findings_a.is_empty());
    assert!(!cmp.findings_b.is_empty());
    assert_ne!(cmp.findings_a[0].note, cmp.findings_b[0].note);

    // Pick Tie -> keeps baseline finding set active and records a Review tie.
    let (c_st, c_body) = send_json(
        &router,
        "PUT",
        &format!(
            "/api/v1/documents/{ch2_id}/review-ab/{}/choice",
            cmp.comparison_id
        ),
        Some(json!({ "choice": "tie" })),
    )
    .await;
    assert_eq!(c_st, StatusCode::OK, "{c_body}");
    let cr: DocumentReviewAbChoiceResponse = serde_json::from_str(&c_body).unwrap();
    assert_eq!(cr.outcome, AbOutcome::Tie);
    assert!(!cr.findings.is_empty());
    assert_eq!(cr.findings[0].agent, BackgroundAgent::Continuity);

    let (_, stats_body) = send_json(&router, "GET", "/api/v1/pair-writer/ab-stats", None).await;
    let stats: PairWriterAbStatsResponse = serde_json::from_str(&stats_body).unwrap();
    assert_eq!(stats.matchups.len(), 1);
    assert_eq!(stats.matchups[0].mode, AbTrialMode::Review);
    assert_eq!(stats.matchups[0].ties, 1);

    let ab_disk =
        std::fs::read_to_string(dir.path().join("workspace/.writer/agent/ab-stats.json")).unwrap();
    assert!(!ab_disk.contains(DOC_MARKER));
    assert!(!ab_disk.contains("Mara"));
    assert_no_canaries_in_logs();
}

#[tokio::test]
async fn implicit_outcomes_track_finding_act_dismiss_and_suggestion_adoption_with_zero_prose() {
    let provider = fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx"]);
    let (dir, _store, _coord, router) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(48),
        RawPowerReading::default(),
    )
    .await;

    let doc_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb01";
    let thread_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb02";

    // Two distinct paragraphs with detectable weak prose so we get two findings to act vs dismiss.
    let filler = "The harbor watch kept steady count along the timber jetty as grey clouds drifted past the iron lighthouse tower and cold tide water rose against the granite pilings. ".repeat(12);
    let prose = format!(
        "The harbor felt very dark beneath the low pier beside {DOC_MARKER}.\n\nThe salt wind felt very cold across the wet timber deck.\n\n{filler}\n"
    );

    let (st, doc_body) = send_json(
        &router,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Watch",
            "markdown": prose
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let created_doc: Document = serde_json::from_str(&doc_body).unwrap();

    // Run normal (non-A/B) pause review for WeakProse to produce two findings to act vs dismiss.
    let (st, _) = send_json(
        &router,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": "Harbor Watch",
            "content": prose,
            "agents": ["weakProse"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, f_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/findings"),
        None,
    )
    .await;
    let df: DocumentFindings = serde_json::from_str(&f_body).unwrap();
    assert_eq!(df.items.len(), 2, "expected 2 weak-prose findings");
    let f_act = &df.items[0];
    let f_dismiss = &df.items[1];

    // Act on finding 1 via PUT /findings/{id}/outcome (idempotent) AND save edited passage.
    let (st, _) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/findings/{}/outcome", f_act.id),
        Some(json!({ "outcome": "acted" })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // Repeat call + saving edited document must not double-count.
    let (st, _) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/findings/{}/outcome", f_act.id),
        Some(json!({ "outcome": "acted" })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let edited_prose = prose.replace(
        "The harbor felt very dark beneath the low pier",
        "Black tidewater lapped beneath the tarred pilings",
    );
    let (st, _) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": edited_prose,
            "baseRevision": created_doc.revision
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Dismiss finding 2, then undo the dismissal -> dismissed count must survive undo!
    let dis_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb09";
    let (st, _) = send_json(
        &router,
        "POST",
        &format!("/api/v1/documents/{doc_id}/dismissals"),
        Some(json!({
            "dismissalId": dis_id,
            "agent": f_dismiss.agent,
            "quote": f_dismiss.passages[0].quote
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = send_json(
        &router,
        "DELETE",
        &format!("/api/v1/documents/{doc_id}/dismissals/{dis_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Create a chat thread and complete 3 turns to record kept, edited, and discarded outcomes.
    let (st, _) = send_json(
        &router,
        "POST",
        "/api/v1/threads",
        Some(json!({
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": "Harbor Watch"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let turn_ids = [
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb11",
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb12",
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb13",
    ];
    for (idx, tid) in turn_ids.iter().enumerate() {
        let (st, sse) = send_json(
            &router,
            "POST",
            &format!("/api/v1/threads/{thread_id}/turns"),
            Some(json!({
                "turnId": tid,
                "message": format!("Check beat {idx} beside {MSG_MARKER}."),
                "document": {
                    "title": "Harbor Watch",
                    "content": edited_prose
                }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(parse_sse(&sse).iter().any(|(ev, _)| ev == "done"));
    }

    // Turn 1: kept; Turn 2: kept -> edited transition; Turn 3: discarded.
    for (tid, outcome) in [
        (turn_ids[0], "kept"),
        (turn_ids[1], "kept"),
        (turn_ids[1], "edited"),
        (turn_ids[2], "discarded"),
    ] {
        let (st, _) = send_json(
            &router,
            "PUT",
            &format!("/api/v1/threads/{thread_id}/turns/{tid}/suggestion-outcome"),
            Some(json!({ "outcome": outcome })),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }

    // Delete both the thread and the document -> durable zero-prose counters must survive!
    let (st, _) = send_json(
        &router,
        "DELETE",
        &format!("/api/v1/threads/{thread_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = send_json(
        &router,
        "DELETE",
        &format!("/api/v1/documents/{doc_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Check /ab-stats and /ab-stats/export for exact rates and ZERO prose.
    let (st, stats_body) = send_json(&router, "GET", "/api/v1/pair-writer/ab-stats", None).await;
    assert_eq!(st, StatusCode::OK);
    let stats: PairWriterAbStatsResponse = serde_json::from_str(&stats_body).unwrap();
    assert_eq!(stats.finding_outcomes.len(), 1);
    assert_eq!(stats.finding_outcomes[0].mode, AbTrialMode::PauseReview);
    assert_eq!(stats.finding_outcomes[0].agent, BackgroundAgent::WeakProse);
    assert_eq!(stats.finding_outcomes[0].acted, 1);
    assert_eq!(stats.finding_outcomes[0].dismissed, 1);
    assert_eq!(stats.finding_outcomes[0].act_rate, Some(0.5));
    assert_eq!(stats.finding_outcomes[0].dismiss_rate, Some(0.5));

    assert_eq!(stats.suggestion_outcomes.len(), 1);
    assert_eq!(stats.suggestion_outcomes[0].mode, AbTrialMode::Conversation);
    assert_eq!(stats.suggestion_outcomes[0].kept, 1);
    assert_eq!(stats.suggestion_outcomes[0].edited, 1);
    assert_eq!(stats.suggestion_outcomes[0].discarded, 1);
    assert_eq!(stats.suggestion_outcomes[0].total, 3);

    let (st, export_body) =
        send_json(&router, "GET", "/api/v1/pair-writer/ab-stats/export", None).await;
    assert_eq!(st, StatusCode::OK);
    let export: AbStatsExport = serde_json::from_str(&export_body).unwrap();
    assert_eq!(export.kind, AbStatsExportKind::AbTrials);
    assert_eq!(export.finding_outcomes.len(), 1);
    assert_eq!(export.suggestion_outcomes.len(), 1);

    let ab_disk =
        std::fs::read_to_string(dir.path().join("workspace/.writer/agent/ab-stats.json")).unwrap();
    for payload in [&stats_body, &export_body, &ab_disk] {
        for forbidden in [DOC_MARKER, MSG_MARKER, "blood ran cold", "Harbor Watch"] {
            assert!(
                !payload.contains(forbidden),
                "zero-prose invariant violated: found `{forbidden}` in:\n{payload}"
            );
        }
    }
    assert_no_canaries_in_logs();
}

#[tokio::test]
async fn stale_pending_review_comparison_is_invalidated_by_edits_and_newer_reviews() {
    let provider =
        fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx", "qwen3.8:27b-mlx"]);
    let (_dir, _store, _coord, router) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(48),
        RawPowerReading::default(),
    )
    .await;

    let doc_id = "cccccccc-cccc-4ccc-8ccc-cccccccccc01";
    let prose_v1 = long_scene_with_weak_prose(DOC_MARKER);
    let (st, doc_body) = send_json(
        &router,
        "POST",
        "/api/v1/documents",
        Some(json!({
            "documentId": doc_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Scene",
            "markdown": prose_v1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let doc_v1: Document = serde_json::from_str(&doc_body).unwrap();

    // Start a pause-review prompt-only A/B trial at 100% sampling.
    let (st, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "mode": "pauseReview",
            "challengerPrompt": "pause-combined-strict",
            "samplingPercent": 100,
            "maxSamples": 5
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1. Sampled pause review creates a pending comparison.
    let (st, sse1) = send_json(
        &router,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({ "title": "Harbor Scene", "content": prose_v1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cmp1: PendingReviewAbComparison = serde_json::from_str(
        &parse_sse(&sse1)
            .into_iter()
            .find(|(ev, _)| ev == "abReady")
            .expect("expected abReady")
            .1,
    )
    .unwrap();

    // An autosave of the exact same text must NOT cancel the freshly created comparison.
    let (st, same_save_body) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": prose_v1,
            "baseRevision": doc_v1.revision
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let doc_same: Document = serde_json::from_str(&same_save_body).unwrap();
    let (_, still_pending_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/review-ab"),
        None,
    )
    .await;
    let still_pending: PendingReviewAbComparisonResponse =
        serde_json::from_str(&still_pending_body).unwrap();
    assert_eq!(
        still_pending
            .comparison
            .as_ref()
            .map(|c| c.comparison_id.as_str()),
        Some(cmp1.comparison_id.as_str())
    );

    // Saving edited content invalidates the stale comparison so choosing later returns 404.
    let prose_v2 =
        format!("{prose_v1}\nThe salt wind felt very cold across the wet timber deck.\n");
    let (st, _) = send_json(
        &router,
        "PUT",
        &format!("/api/v1/documents/{doc_id}/content"),
        Some(json!({
            "markdown": prose_v2,
            "baseRevision": doc_same.revision
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, after_edit_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/review-ab"),
        None,
    )
    .await;
    let after_edit: PendingReviewAbComparisonResponse =
        serde_json::from_str(&after_edit_body).unwrap();
    assert!(after_edit.comparison.is_none());

    let (st, _) = send_json(
        &router,
        "PUT",
        &format!(
            "/api/v1/documents/{doc_id}/review-ab/{}/choice",
            cmp1.comparison_id
        ),
        Some(json!({ "choice": "a" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 2. Sampled pause review ignored -> trial stopped -> newer non-sampled review persists
    //    findings on edited text -> choosing on the old comparison returns 404 and preserves
    //    the newer findings.
    let (st, sse2) = send_json(
        &router,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({ "title": "Harbor Scene", "content": prose_v2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cmp2: PendingReviewAbComparison = serde_json::from_str(
        &parse_sse(&sse2)
            .into_iter()
            .find(|(ev, _)| ev == "abReady")
            .expect("expected second abReady")
            .1,
    )
    .unwrap();

    let (st, _) = send_json(&router, "DELETE", "/api/v1/pair-writer/ab-trial", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let prose_v3 = format!("{prose_v2}\nHer heart felt very heavy beside the iron bollard.\n");
    let (st, _) = send_json(
        &router,
        "POST",
        &format!("/api/v1/documents/{doc_id}/reviews"),
        Some(json!({
            "title": "Harbor Scene",
            "content": prose_v3,
            "agents": ["weakProse"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, findings_before_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/findings"),
        None,
    )
    .await;
    let findings_before: DocumentFindings = serde_json::from_str(&findings_before_body).unwrap();
    assert!(
        findings_before.items.len() >= 2,
        "expected newer non-sampled findings to be persisted"
    );

    let (st, _) = send_json(
        &router,
        "PUT",
        &format!(
            "/api/v1/documents/{doc_id}/review-ab/{}/choice",
            cmp2.comparison_id
        ),
        Some(json!({ "choice": "a" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (_, findings_after_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{doc_id}/findings"),
        None,
    )
    .await;
    let findings_after: DocumentFindings = serde_json::from_str(&findings_after_body).unwrap();
    assert_eq!(findings_after.items.len(), findings_before.items.len());
}

#[tokio::test]
async fn chapter_review_ab_choice_displaces_or_skips_sibling_owned_continuity_findings() {
    let provider =
        fast_scripted_with_models("gemma4:31b-mlx", vec!["gemma4:31b-mlx", "qwen3.8:27b-mlx"]);
    let (_dir, _store, coord, router) = setup_router(
        provider,
        PromptRegistry::embedded(),
        Some(64),
        RawPowerReading::default(),
    )
    .await;

    let book_id = "dddddddd-dddd-4ddd-8ddd-dddddddddd01";
    let ch1_id = "dddddddd-dddd-4ddd-8ddd-dddddddddd02";
    let ch2_id = "dddddddd-dddd-4ddd-8ddd-dddddddddd03";

    let (st, _) = send_json(
        &router,
        "POST",
        "/api/v1/folders",
        Some(json!({
            "folderId": book_id,
            "parentId": null,
            "beforeId": null,
            "title": "Harbor Novel"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let filler = "The harbor wind carried salt across the granite seawall while fishing boats creaked beside the old customs pier and lanterns flickered through the grey mist along the narrow quay. ".repeat(30);
    let ch1_text =
        format!("Mara had bright green eyes and carried a weathered brass compass.\n\n{filler}\n");
    let ch2_text = format!(
        "Mara had dark brown eyes when she crossed the eastern footbridge at dawn.\n\n{filler}\n"
    );
    for (id, title, md) in [
        (ch1_id, "Chapter 1", &ch1_text),
        (ch2_id, "Chapter 2", &ch2_text),
    ] {
        let (st, _) = send_json(
            &router,
            "POST",
            "/api/v1/documents",
            Some(json!({
                "documentId": id,
                "parentId": book_id,
                "beforeId": null,
                "title": title,
                "markdown": md
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
    }

    // Settle Chapter 2 first, then Chapter 1 (no trial) -> Chapter 1 initially owns the continuity finding.
    let ch1_item = writer_domain::ItemId::parse(ch1_id).unwrap();
    let ch2_item = writer_domain::ItemId::parse(ch2_id).unwrap();
    assert!(coord.settle_document_now(ch2_item.clone(), true).await);
    assert!(coord.settle_document_now(ch1_item.clone(), true).await);

    let (_, ch1_before_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/findings"),
        None,
    )
    .await;
    let ch1_before: DocumentFindings = serde_json::from_str(&ch1_before_body).unwrap();
    assert_eq!(ch1_before.items.len(), 1);
    let shared_finding_id = ch1_before.items[0].id.clone();

    // Start a chapter-review A/B trial and settle Chapter 2 -> pending comparison must NOT displace
    // Chapter 1 yet before the writer chooses.
    let (st, _) = send_json(
        &router,
        "PUT",
        "/api/v1/pair-writer/ab-trial",
        Some(json!({
            "mode": "review",
            "challengerPrompt": "continuity-strict",
            "samplingPercent": 100,
            "maxSamples": 5
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    assert!(coord.settle_document_now(ch2_item.clone(), true).await);

    let (_, ch1_while_pending_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/findings"),
        None,
    )
    .await;
    let ch1_while_pending: DocumentFindings =
        serde_json::from_str(&ch1_while_pending_body).unwrap();
    assert_eq!(
        ch1_while_pending.items.len(),
        1,
        "sibling chapter finding must remain untouched until A/B choice"
    );

    let (_, pending_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/review-ab"),
        None,
    )
    .await;
    let pending: PendingReviewAbComparisonResponse = serde_json::from_str(&pending_body).unwrap();
    let cmp = pending
        .comparison
        .expect("expected pending chapter comparison");
    assert!(!cmp.findings_a.is_empty());

    // Choosing A activates the finding on Chapter 2 and displaces Chapter 1's copy (zero duplicates).
    let (st, choice_body) = send_json(
        &router,
        "PUT",
        &format!(
            "/api/v1/documents/{ch2_id}/review-ab/{}/choice",
            cmp.comparison_id
        ),
        Some(json!({ "choice": "a" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{choice_body}");
    let choice_resp: DocumentReviewAbChoiceResponse = serde_json::from_str(&choice_body).unwrap();
    assert_eq!(choice_resp.findings.len(), 1);
    assert_eq!(choice_resp.findings[0].id, shared_finding_id);

    let (_, ch1_after_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/findings"),
        None,
    )
    .await;
    let ch1_after: DocumentFindings = serde_json::from_str(&ch1_after_body).unwrap();
    assert!(
        ch1_after.items.is_empty(),
        "Chapter 1's duplicate copy must be displaced once Chapter 2's A/B choice is persisted"
    );

    // Re-settling earlier Chapter 1 under the review A/B trial must skip the Chapter 2-owned finding
    // rather than duplicating it back onto Chapter 1.
    assert!(coord.settle_document_now(ch1_item, true).await);
    let (_, ch1_cmp_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/review-ab"),
        None,
    )
    .await;
    let ch1_cmp: PendingReviewAbComparisonResponse = serde_json::from_str(&ch1_cmp_body).unwrap();
    if let Some(cmp1) = ch1_cmp.comparison {
        assert!(cmp1.findings_a.is_empty());
        assert!(cmp1.findings_b.is_empty());
        let (st, _) = send_json(
            &router,
            "PUT",
            &format!(
                "/api/v1/documents/{ch1_id}/review-ab/{}/choice",
                cmp1.comparison_id
            ),
            Some(json!({ "choice": "a" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (_, ch1_final_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch1_id}/findings"),
        None,
    )
    .await;
    let ch1_final: DocumentFindings = serde_json::from_str(&ch1_final_body).unwrap();
    assert!(ch1_final.items.is_empty());

    let (_, ch2_final_body) = send_json(
        &router,
        "GET",
        &format!("/api/v1/documents/{ch2_id}/findings"),
        None,
    )
    .await;
    let ch2_final: DocumentFindings = serde_json::from_str(&ch2_final_body).unwrap();
    assert_eq!(ch2_final.items.len(), 1);
    assert_eq!(ch2_final.items[0].id, shared_finding_id);
}
