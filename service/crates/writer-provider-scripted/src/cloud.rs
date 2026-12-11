//! Scripted cloud proxy provider for offline browser and integration tests
//! (ADR 0017), supporting simulated `ready`, `unreachable`, `authFailed`, and
//! `budgetExceeded` proxy states without running LiteLLM or contacting Azure.

use std::time::Duration;

use tokio::sync::mpsc;
use writer_agent_contract::{
    ADR_0017_CLOUD_MODELS, AgentFuture, CloudConsentSnapshot, InstalledModel, ModeReadiness,
    ModelChatRequest, ModelProvider, ModelReplyStream, ModelSettings, ModelStreamEvent,
    ModelStructuredRequest, PairWriterIssue, PairWriterModes, PairWriterRuntimes, PairWriterStatus,
    RawPowerReading, ReplyError, ReplyErrorKind, ReplyMetrics, RuntimeReadiness,
    ScriptedStructuredHint, StructuredCompletion, enrich_cloud_model, lookup_cloud_model,
};
use writer_domain::ModelLocality;

use crate::{
    DEFAULT_SCRIPTED_MODEL, ScriptedConfig, ScriptedMode, compose_scripted_reply_for_variant,
    scripted_continuity_json, scripted_review_json, scripted_story_notes_json,
    scripted_timeline_json, sleep_or_closed, tokenize_for_stream,
};

/// Simulated cloud proxy behavior in `WRITER_PAIR_WRITER=scripted` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptedCloudMode {
    /// Cloud proxy is ready and serves the configured scripted cloud aliases.
    #[default]
    Ready,
    /// Cloud proxy is stopped / unreachable (`runtimeUnreachable`, HTTP 503).
    Unreachable,
    /// Cloud proxy rejects credentials (`authFailed`, HTTP 502).
    AuthFailed,
    /// Cloud proxy is reachable for model discovery, but model calls return
    /// HTTP 429 (`budgetExceeded`).
    BudgetExceeded,
}

/// Configuration for [`ScriptedCloudProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedCloudConfig {
    pub mode: ScriptedCloudMode,
    pub available_models: Vec<String>,
    pub first_token_delay: Duration,
    pub tokens_per_second: u32,
    pub review_delay: Duration,
}

impl Default for ScriptedCloudConfig {
    fn default() -> Self {
        Self {
            mode: ScriptedCloudMode::Ready,
            available_models: ADR_0017_CLOUD_MODELS
                .iter()
                .map(|m| m.alias.to_owned())
                .collect(),
            first_token_delay: Duration::from_millis(20),
            tokens_per_second: 0,
            review_delay: Duration::from_millis(20),
        }
    }
}

/// Deterministic scripted cloud proxy provider implementing [`ModelProvider`]
/// with `ModelLocality::Cloud`.
#[derive(Debug, Clone)]
pub struct ScriptedCloudProvider {
    config: ScriptedCloudConfig,
}

impl ScriptedCloudProvider {
    pub fn new(config: ScriptedCloudConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ScriptedCloudConfig {
        &self.config
    }

    fn effective_models(&self) -> Vec<InstalledModel> {
        self.config
            .available_models
            .iter()
            .map(|alias| enrich_cloud_model(alias))
            .collect()
    }

    fn mode_readiness(&self, model: Option<&str>) -> ModeReadiness {
        let Some(alias) = model.filter(|m| !m.trim().is_empty()) else {
            return ModeReadiness {
                ready: false,
                model: None,
                locality: ModelLocality::Cloud,
                provider: Some("proxy".to_owned()),
                sku: None,
                issue: Some(PairWriterIssue::ModelMissing),
                detail: Some("No cloud model alias is selected.".to_owned()),
            };
        };
        let meta = lookup_cloud_model(alias);
        let provider = meta
            .map(|m| m.provider.to_owned())
            .or_else(|| Some("proxy".to_owned()));
        let sku = meta.map(|m| m.sku.to_owned());

        match self.config.mode {
            ScriptedCloudMode::Unreachable => ModeReadiness {
                ready: false,
                model: Some(alias.to_owned()),
                locality: ModelLocality::Cloud,
                provider,
                sku,
                issue: Some(PairWriterIssue::RuntimeUnreachable),
                detail: Some(
                    "Cannot reach the local cloud proxy. Run proxy/start or switch this mode to a local model."
                        .to_owned(),
                ),
            },
            ScriptedCloudMode::AuthFailed => ModeReadiness {
                ready: false,
                model: Some(alias.to_owned()),
                locality: ModelLocality::Cloud,
                provider,
                sku,
                issue: Some(PairWriterIssue::AuthFailed),
                detail: Some(
                    "The local cloud proxy rejected WRITER_PROXY_API_KEY. Check WRITER_PROXY_API_KEY and az login."
                        .to_owned(),
                ),
            },
            ScriptedCloudMode::Ready | ScriptedCloudMode::BudgetExceeded => {
                if self.config.available_models.iter().any(|m| m == alias) {
                    ModeReadiness {
                        ready: true,
                        model: Some(alias.to_owned()),
                        locality: ModelLocality::Cloud,
                        provider,
                        sku,
                        issue: None,
                        detail: None,
                    }
                } else {
                    ModeReadiness {
                        ready: false,
                        model: Some(alias.to_owned()),
                        locality: ModelLocality::Cloud,
                        provider,
                        sku,
                        issue: Some(PairWriterIssue::ModelMissing),
                        detail: Some(format!(
                            "Cloud model alias '{alias}' is not served by the local proxy."
                        )),
                    }
                }
            }
        }
    }

    fn simulated_cost(alias: &str, prompt_tokens: u64, output_tokens: u64) -> Option<f64> {
        let meta = lookup_cloud_model(alias)?;
        #[allow(clippy::cast_precision_loss)]
        let cost = (prompt_tokens as f64 / 1_000_000.0) * meta.pricing.input_per_million_usd
            + (output_tokens as f64 / 1_000_000.0) * meta.pricing.output_per_million_usd;
        Some((cost * 1_000_000.0).round() / 1_000_000.0)
    }

    fn check_call_error(&self, model: &str) -> Result<(), ReplyError> {
        match self.config.mode {
            ScriptedCloudMode::Unreachable => Err(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "Cannot reach the local cloud proxy. Run proxy/start or switch this mode to a local model."
                    .to_owned(),
            }),
            ScriptedCloudMode::AuthFailed => Err(ReplyError {
                kind: ReplyErrorKind::UpstreamFailed,
                detail: "The local cloud proxy rejected credentials or Azure authentication failed. Check WRITER_PROXY_API_KEY and az login."
                    .to_owned(),
            }),
            ScriptedCloudMode::BudgetExceeded => Err(ReplyError {
                kind: ReplyErrorKind::BudgetExceeded,
                detail: "The local cloud proxy spending cap was reached. Raise the proxy spending cap or switch this mode to a local model."
                    .to_owned(),
            }),
            ScriptedCloudMode::Ready => {
                if !self.config.available_models.iter().any(|m| m == model) {
                    return Err(ReplyError {
                        kind: ReplyErrorKind::Unavailable,
                        detail: format!(
                            "Cloud model alias '{model}' is not served by the local proxy."
                        ),
                    });
                }
                Ok(())
            }
        }
    }
}

impl ModelProvider for ScriptedCloudProvider {
    fn provider_name(&self) -> Option<&'static str> {
        Some("proxy")
    }

    fn locality(&self) -> ModelLocality {
        ModelLocality::Cloud
    }

    fn default_models(&self) -> ModelSettings {
        ModelSettings::default()
    }

    fn runtime_readiness(&self) -> AgentFuture<'_, RuntimeReadiness> {
        let mode = self.config.mode;
        let has_models = !self.config.available_models.is_empty();
        Box::pin(async move {
            match mode {
                ScriptedCloudMode::Unreachable => RuntimeReadiness::unreachable(
                    "Cannot reach the local cloud proxy. Run proxy/start to use cloud models.",
                ),
                ScriptedCloudMode::AuthFailed => RuntimeReadiness::auth_failed(
                    "The local cloud proxy rejected WRITER_PROXY_API_KEY. Check WRITER_PROXY_API_KEY and az login.",
                ),
                ScriptedCloudMode::Ready | ScriptedCloudMode::BudgetExceeded => {
                    if has_models {
                        RuntimeReadiness::ready()
                    } else {
                        RuntimeReadiness::model_missing(
                            "The local cloud proxy is running, but no cloud model aliases are configured.",
                        )
                    }
                }
            }
        })
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        let models = ModelSettings::default();
        Box::pin(async move { self.status_for(&models).await })
    }

    fn status_for<'a>(&'a self, models: &'a ModelSettings) -> AgentFuture<'a, PairWriterStatus> {
        let models = models.clone();
        Box::pin(async move {
            let proxy_readiness = self.runtime_readiness().await;
            let conversation = self.mode_readiness(models.conversation.as_deref());
            let pause_review = self.mode_readiness(models.pause_review.as_deref());
            let review = self.mode_readiness(models.review.as_deref());
            PairWriterStatus {
                ready: conversation.ready,
                provider: Some("proxy".to_owned()),
                model: conversation.model.clone(),
                issue: conversation.issue,
                detail: conversation.detail.clone(),
                modes: PairWriterModes {
                    conversation,
                    pause_review,
                    review,
                },
                runtimes: PairWriterRuntimes {
                    ollama: RuntimeReadiness::not_configured(
                        "Local Ollama runtime is not configured.",
                    ),
                    proxy: proxy_readiness,
                },
                cloud_consent: CloudConsentSnapshot::ungranted(),
                paused: false,
                resume_anyway: false,
                power: RawPowerReading::default().evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async move {
            let models = self.list_installed_models().await?;
            Ok(models.into_iter().map(|m| m.name).collect())
        })
    }

    fn list_installed_models(&self) -> AgentFuture<'_, Result<Vec<InstalledModel>, ReplyError>> {
        let mode = self.config.mode;
        let models = self.effective_models();
        Box::pin(async move {
            match mode {
                ScriptedCloudMode::Unreachable => Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail:
                        "Cannot reach the local cloud proxy. Run proxy/start to use cloud models."
                            .to_owned(),
                }),
                ScriptedCloudMode::AuthFailed => Err(ReplyError {
                    kind: ReplyErrorKind::UpstreamFailed,
                    detail: "The local cloud proxy rejected WRITER_PROXY_API_KEY. Check WRITER_PROXY_API_KEY and az login."
                        .to_owned(),
                }),
                ScriptedCloudMode::Ready | ScriptedCloudMode::BudgetExceeded => Ok(models),
            }
        })
    }

    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        let config = self.config.clone();
        let this = self.clone();
        Box::pin(async move {
            let model = request
                .model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "foundry-gpt-6-luna".to_owned());
            this.check_call_error(&model)?;

            let reply_text = match request.scripted_hint {
                Some(hint) => compose_scripted_reply_for_variant(
                    &hint.message,
                    &hint.reading,
                    &model,
                    DEFAULT_SCRIPTED_MODEL,
                    hint.prompt_name.as_deref(),
                ),
                None => "1. Tighten the opening beat so the scene lands faster.\n".to_owned(),
            };
            let first_wait = request
                .scripted_override
                .and_then(|o| o.first_token_delay)
                .unwrap_or(config.first_token_delay);
            let tps = request
                .scripted_override
                .and_then(|o| o.tokens_per_second)
                .unwrap_or(config.tokens_per_second);
            let interval = ScriptedConfig {
                mode: ScriptedMode::Ready,
                tokens_per_second: tps,
                ..ScriptedConfig::default()
            }
            .token_interval();

            let (tx, rx) = mpsc::channel(32);
            tokio::spawn(async move {
                if !sleep_or_closed(&tx, first_wait).await {
                    return;
                }
                let chunks = tokenize_for_stream(&reply_text);
                let output_tokens = u64::try_from(chunks.len()).unwrap_or(0);
                let prompt_tokens = 250u64;
                for (index, chunk) in chunks.into_iter().enumerate() {
                    if index > 0 && !sleep_or_closed(&tx, interval).await {
                        return;
                    }
                    if tx.send(ModelStreamEvent::Delta(chunk)).await.is_err() {
                        return;
                    }
                }
                let cost_usd = Self::simulated_cost(&model, prompt_tokens, output_tokens);
                let _ = tx
                    .send(ModelStreamEvent::Done {
                        model,
                        metrics: Some(ReplyMetrics {
                            first_token_ms: Some(
                                u64::try_from(first_wait.as_millis()).unwrap_or(0),
                            ),
                            total_ms: Some(u64::try_from(first_wait.as_millis()).unwrap_or(0) + 20),
                            load_ms: None,
                            prompt_eval_ms: None,
                            eval_ms: None,
                            prompt_tokens: Some(prompt_tokens),
                            output_tokens: Some(output_tokens),
                            cost_usd,
                        }),
                    })
                    .await;
            });

            Ok(ModelReplyStream::from_receiver(rx))
        })
    }

    fn complete_structured(
        &self,
        request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
        let config = self.config.clone();
        let this = self.clone();
        Box::pin(async move {
            let model = request
                .model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "foundry-gpt-6-luna".to_owned());
            this.check_call_error(&model)?;

            if !config.review_delay.is_zero() {
                tokio::time::sleep(config.review_delay).await;
            }

            let content = match request.scripted_hint {
                Some(ScriptedStructuredHint::PauseReview {
                    request: rev_req,
                    prompt_name,
                }) => scripted_review_json(
                    &rev_req,
                    &model,
                    DEFAULT_SCRIPTED_MODEL,
                    prompt_name.as_deref(),
                ),
                Some(ScriptedStructuredHint::StoryNotes { markdown, .. }) => {
                    scripted_story_notes_json(&markdown)
                }
                Some(ScriptedStructuredHint::Timeline { markdown, .. }) => {
                    scripted_timeline_json(&markdown)
                }
                Some(ScriptedStructuredHint::Continuity {
                    book_root_id,
                    document_id,
                    markdown,
                    merged_entries,
                    prompt_name,
                }) => scripted_continuity_json(
                    &book_root_id,
                    &document_id,
                    &markdown,
                    &merged_entries,
                    &model,
                    DEFAULT_SCRIPTED_MODEL,
                    prompt_name.as_deref(),
                ),
                None => "{\"findings\":[]}".to_owned(),
            };
            let prompt_tokens = 400u64;
            let output_tokens = 80u64;
            let cost_usd = Self::simulated_cost(&model, prompt_tokens, output_tokens);
            Ok(StructuredCompletion {
                content,
                model,
                metrics: Some(ReplyMetrics {
                    first_token_ms: Some(
                        u64::try_from(config.review_delay.as_millis()).unwrap_or(0),
                    ),
                    total_ms: Some(u64::try_from(config.review_delay.as_millis()).unwrap_or(0)),
                    load_ms: None,
                    prompt_eval_ms: None,
                    eval_ms: None,
                    prompt_tokens: Some(prompt_tokens),
                    output_tokens: Some(output_tokens),
                    cost_usd,
                }),
            })
        })
    }

    fn uses_prompt_template(&self) -> bool {
        false
    }
}
