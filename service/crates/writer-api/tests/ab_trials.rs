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
use writer_agent::{
    AgentCoordinator, DEFAULT_SCRIPTED_MODEL, FixedMemoryMonitor, FixedPowerMonitor, ModelProvider,
    PromptRegistry, RawPowerReading, ScriptedConfig, ScriptedMode, ScriptedProvider,
};
use writer_api::{
    AbChoice, AbOutcome, AbSlot, AbStatsExport, AbStatsExportKind, AbTrialEndedReason,
    AbTrialVariation, AbTurnDeltaEvent, PairWriterAbStatsResponse, PairWriterAbTrialResponse,
    PairWriterPromptsResponse, PendingAbComparison, PendingAbComparisonResponse, Problem,
    ProblemCode, PromptMode, PromptSource, ThreadTurnChoiceResponse, TurnList,
};
use writer_storage::{AgentStore, FilesystemStore};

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
        provider,
        prompts,
        Arc::new(FixedPowerMonitor::new(power)),
        Arc::new(FixedMemoryMonitor::new(memory_gb)),
    ));
    let router = writer_api::router_with_agent(store.clone(), store.clone(), coordinator.clone());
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
    let new_coord = Arc::new(AgentCoordinator::new(provider, registry));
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
        provider,
        registry_v2,
        Arc::new(FixedPowerMonitor::ac()),
        Arc::new(FixedMemoryMonitor::new(Some(48))),
    ));
    new_coord.initialize_settings(&persisted);
    let router2 =
        writer_api::router_with_agent(reopened.clone(), reopened.clone(), new_coord.clone());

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
