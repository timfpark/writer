//! OpenAI-compatible local cloud proxy provider (`ProxyProvider`) targeting
//! ADR 0016's host-loopback LiteLLM proxy (`WRITER_PROXY_URL`) over `reqwest`
//! (`.no_proxy()`).
//!
//! Sends `Authorization: Bearer $WRITER_PROXY_API_KEY` and non-prose
//! `X-Writer-Run-Id` (`writer-day-YYYY-MM-DD` by default), bounds concurrent
//! in-flight cloud calls with a small per-provider semaphore (default `3`),
//! cancels upstream requests immediately when a stream or future is dropped,
//! and never logs prompt, reply, or credential text.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, mpsc};
use writer_agent_contract::{
    AgentFuture, CloudConsentSnapshot, InstalledModel, ModeReadiness, ModelChatRequest,
    ModelProvider, ModelReplyStream, ModelSettings, ModelStreamEvent, ModelStructuredRequest,
    PairWriterIssue, PairWriterModes, PairWriterRuntimes, PairWriterStatus, PromptMessage,
    RawPowerReading, ReplyError, ReplyErrorKind, ReplyMetrics, RuntimeReadiness,
    StructuredCompletion, enrich_cloud_model, lookup_cloud_model,
};
use writer_domain::{ModelLocality, daily_writer_run_id};

pub use writer_kit::{DEFAULT_PROXY_URL, normalize_proxy_url, proxy_host_is_allowed};

/// Default per-provider concurrency ceiling bounding concurrent in-flight
/// cloud calls to limit pre-call spending-cap overshoot (ADR 0017).
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 3;

/// Default explicit `max_completion_tokens` for interactive chat replies (ADR 0017).
pub const DEFAULT_CHAT_MAX_COMPLETION_TOKENS: u32 = 2_000;

/// Default explicit `max_completion_tokens` for structured review/extraction calls (ADR 0017).
pub const DEFAULT_STRUCTURED_MAX_COMPLETION_TOKENS: u32 = 4_000;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_FIRST_CHUNK_TIMEOUT: Duration = Duration::from_secs(90);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const RUN_ID_HEADER: &str = "x-writer-run-id";
const COST_HEADER: &str = "x-litellm-response-cost";

/// Configuration for [`ProxyProvider`]. Redacts `api_key` in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    /// Loopback/Docker-host HTTP base URL (normalized via [`normalize_proxy_url`]).
    pub url: String,
    /// Host-local bearer key matching `LITELLM_MASTER_KEY` (never logged).
    pub api_key: String,
    /// Maximum concurrent in-flight cloud calls (default `3`, ADR 0017).
    pub max_concurrent_requests: usize,
    /// Timeout for establishing a TCP connection to the local proxy.
    pub connect_timeout: Duration,
    /// Timeout for `GET /v1/models` readiness and catalog discovery.
    pub readiness_timeout: Duration,
    /// Maximum wait for HTTP headers and first stream chunk.
    pub first_chunk_timeout: Duration,
    /// Maximum idle time between subsequent stream chunks before `upstreamTimeout`.
    pub idle_timeout: Duration,
    /// Default explicit `max_completion_tokens` for chat completions (`2_000`).
    pub default_chat_max_completion_tokens: u32,
    /// Default explicit `max_completion_tokens` for structured completions (`4_000`).
    pub default_structured_max_completion_tokens: u32,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("url", &self.url)
            .field("api_key", &"[REDACTED]")
            .field("max_concurrent_requests", &self.max_concurrent_requests)
            .field("connect_timeout", &self.connect_timeout)
            .field("readiness_timeout", &self.readiness_timeout)
            .field("first_chunk_timeout", &self.first_chunk_timeout)
            .field("idle_timeout", &self.idle_timeout)
            .field(
                "default_chat_max_completion_tokens",
                &self.default_chat_max_completion_tokens,
            )
            .field(
                "default_structured_max_completion_tokens",
                &self.default_structured_max_completion_tokens,
            )
            .finish()
    }
}

impl ProxyConfig {
    pub fn new(url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            api_key: api_key.into(),
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            first_chunk_timeout: DEFAULT_FIRST_CHUNK_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            default_chat_max_completion_tokens: DEFAULT_CHAT_MAX_COMPLETION_TOKENS,
            default_structured_max_completion_tokens: DEFAULT_STRUCTURED_MAX_COMPLETION_TOKENS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelsFetchError {
    AuthFailed,
    Unreachable,
}

/// Streams chat replies and runs schema-constrained JSON completions through
/// ADR 0016's local cloud proxy.
#[derive(Clone)]
pub struct ProxyProvider {
    config: ProxyConfig,
    client: reqwest::Client,
    concurrency: Arc<Semaphore>,
}

impl fmt::Debug for ProxyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyProvider")
            .field("config", &self.config)
            .field("available_permits", &self.concurrency.available_permits())
            .finish()
    }
}

impl ProxyProvider {
    /// Constructs a [`ProxyProvider`] with a `.no_proxy()` `reqwest` client
    /// and a per-provider concurrency semaphore.
    pub fn new(config: ProxyConfig) -> Result<Self, String> {
        let url = normalize_proxy_url(&config.url)?;
        let api_key = config.api_key.trim().to_owned();
        if api_key.is_empty() {
            return Err("WRITER_PROXY_API_KEY must not be empty".to_owned());
        }
        if config.max_concurrent_requests == 0 {
            return Err("proxy max_concurrent_requests must be at least 1".to_owned());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|_| "failed to construct HTTP client for local cloud proxy".to_owned())?;
        let concurrency = Arc::new(Semaphore::new(config.max_concurrent_requests));

        Ok(Self {
            config: ProxyConfig {
                url,
                api_key,
                ..config
            },
            client,
            concurrency,
        })
    }

    pub fn config(&self) -> &ProxyConfig {
        &self.config
    }

    pub fn url(&self) -> &str {
        &self.config.url
    }

    async fn fetch_models(&self) -> Result<Vec<InstalledModel>, ModelsFetchError> {
        let url = format!("{}/v1/models", self.config.url);
        let response = match tokio::time::timeout(
            self.config.readiness_timeout,
            self.client
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .bearer_auth(&self.config.api_key)
                .send(),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                tracing::debug!(
                    connect = error.is_connect(),
                    timeout = error.is_timeout(),
                    "cloud proxy /v1/models request failed"
                );
                return Err(ModelsFetchError::Unreachable);
            }
            Err(_) => {
                tracing::debug!("cloud proxy /v1/models request timed out");
                return Err(ModelsFetchError::Unreachable);
            }
        };

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            tracing::debug!(
                status = status.as_u16(),
                "cloud proxy /v1/models rejected credentials"
            );
            return Err(ModelsFetchError::AuthFailed);
        }
        if !status.is_success() {
            tracing::debug!(
                status = status.as_u16(),
                "cloud proxy /v1/models returned non-success status"
            );
            return Err(ModelsFetchError::Unreachable);
        }

        let payload: ModelsListResponse =
            match tokio::time::timeout(self.config.readiness_timeout, response.json()).await {
                Ok(Ok(payload)) => payload,
                _ => {
                    tracing::debug!("cloud proxy /v1/models returned unreadable JSON");
                    return Err(ModelsFetchError::Unreachable);
                }
            };

        let mut models = Vec::with_capacity(payload.data.len());
        for entry in payload.data {
            let trimmed = entry.id.trim();
            if trimmed.is_empty() || models.iter().any(|m: &InstalledModel| m.name == trimmed) {
                continue;
            }
            models.push(enrich_cloud_model(trimmed));
        }
        Ok(models)
    }

    fn readiness_from_result(
        result: &Result<Vec<InstalledModel>, ModelsFetchError>,
    ) -> RuntimeReadiness {
        match result {
            Ok(models) if !models.is_empty() => RuntimeReadiness::ready(),
            Ok(_) => RuntimeReadiness::model_missing(
                "The local cloud proxy is running, but no cloud model aliases are configured in proxy/config.yaml.",
            ),
            Err(ModelsFetchError::AuthFailed) => RuntimeReadiness::auth_failed(
                "The local cloud proxy rejected WRITER_PROXY_API_KEY. Verify it matches LITELLM_MASTER_KEY in .local/proxy/.env and that az login is active.",
            ),
            Err(ModelsFetchError::Unreachable) => RuntimeReadiness::unreachable(
                "Cannot reach the local cloud proxy. Run proxy/start to use cloud models.",
            ),
        }
    }

    fn mode_readiness_from_result(
        model: Option<&str>,
        result: &Result<Vec<InstalledModel>, ModelsFetchError>,
    ) -> ModeReadiness {
        let Some(alias) = model.filter(|m| !m.trim().is_empty()) else {
            return ModeReadiness {
                ready: false,
                model: None,
                locality: ModelLocality::Cloud,
                provider: Some("proxy".to_owned()),
                sku: None,
                issue: Some(PairWriterIssue::ModelMissing),
                detail: Some("No cloud model alias is selected for this mode.".to_owned()),
            };
        };
        let meta = lookup_cloud_model(alias);
        let provider = meta
            .map(|m| m.provider.to_owned())
            .or_else(|| Some("proxy".to_owned()));
        let sku = meta.map(|m| m.sku.to_owned());

        match result {
            Ok(models) if models.iter().any(|m| m.name == alias) => ModeReadiness {
                ready: true,
                model: Some(alias.to_owned()),
                locality: ModelLocality::Cloud,
                provider,
                sku,
                issue: None,
                detail: None,
            },
            Ok(_) => ModeReadiness {
                ready: false,
                model: Some(alias.to_owned()),
                locality: ModelLocality::Cloud,
                provider,
                sku,
                issue: Some(PairWriterIssue::ModelMissing),
                detail: Some(format!(
                    "Cloud model alias '{alias}' is not served by the local proxy."
                )),
            },
            Err(ModelsFetchError::AuthFailed) => ModeReadiness {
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
            Err(ModelsFetchError::Unreachable) => ModeReadiness {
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
        }
    }
}

impl ModelProvider for ProxyProvider {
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
        Box::pin(async move {
            let result = self.fetch_models().await;
            Self::readiness_from_result(&result)
        })
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        let models = ModelSettings::default();
        Box::pin(async move { self.status_for(&models).await })
    }

    fn status_for<'a>(&'a self, models: &'a ModelSettings) -> AgentFuture<'a, PairWriterStatus> {
        Box::pin(async move {
            let result = self.fetch_models().await;
            let proxy_readiness = Self::readiness_from_result(&result);
            let conversation =
                Self::mode_readiness_from_result(models.conversation.as_deref(), &result);
            let pause_review =
                Self::mode_readiness_from_result(models.pause_review.as_deref(), &result);
            let review = Self::mode_readiness_from_result(models.review.as_deref(), &result);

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
        Box::pin(async move {
            self.fetch_models().await.map_err(|err| match err {
                ModelsFetchError::AuthFailed => ReplyError {
                    kind: ReplyErrorKind::UpstreamFailed,
                    detail: "The local cloud proxy rejected WRITER_PROXY_API_KEY. Check WRITER_PROXY_API_KEY and az login."
                        .to_owned(),
                },
                ModelsFetchError::Unreachable => ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "Cannot reach the local cloud proxy. Run proxy/start to use cloud models."
                        .to_owned(),
                },
            })
        })
    }

    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        let client = self.client.clone();
        let config = self.config.clone();
        let concurrency = Arc::clone(&self.concurrency);
        Box::pin(async move {
            let model = request
                .model
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .ok_or_else(|| ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "No cloud model alias is configured for conversation.".to_owned(),
                })?;

            let run_id = sanitize_run_id(request.run_id.as_deref());
            let max_completion_tokens = request
                .max_completion_tokens
                .filter(|&n| n > 0)
                .unwrap_or(config.default_chat_max_completion_tokens);

            let permit = concurrency.acquire_owned().await.map_err(|_| ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "The local cloud proxy provider is shutting down.".to_owned(),
            })?;

            let url = format!("{}/v1/chat/completions", config.url);
            let body = ChatCompletionsRequest {
                model: model.clone(),
                messages: request
                    .messages
                    .into_iter()
                    .map(ChatMessagePayload::from)
                    .collect(),
                stream: true,
                stream_options: Some(StreamOptions {
                    include_usage: true,
                }),
                max_completion_tokens,
                response_format: None,
            };

            let started = Instant::now();
            let response = match tokio::time::timeout(
                config.first_chunk_timeout,
                client
                    .post(&url)
                    .header(reqwest::header::ACCEPT, "text/event-stream")
                    .header(RUN_ID_HEADER, &run_id)
                    .bearer_auth(&config.api_key)
                    .json(&body)
                    .send(),
            )
            .await
            {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    tracing::debug!(
                        connect = error.is_connect(),
                        timeout = error.is_timeout(),
                        "cloud proxy streaming chat request failed"
                    );
                    return Err(map_reqwest_error(&error));
                }
                Err(_) => {
                    tracing::debug!("cloud proxy streaming chat timed out waiting for response");
                    return Err(timeout_error());
                }
            };

            let status = response.status();
            if !status.is_success() {
                tracing::debug!(
                    status = status.as_u16(),
                    "cloud proxy streaming chat returned non-success status"
                );
                return Err(map_http_status(status));
            }

            let header_cost = parse_cost_header(response.headers());
            let (tx, rx) = mpsc::channel(32);

            tokio::spawn(async move {
                // Hold the concurrency permit for the entire stream lifetime;
                // dropping the stream cancels this task and releases the permit.
                let _permit = permit;
                stream_sse_response(
                    response,
                    model,
                    started,
                    header_cost,
                    config.first_chunk_timeout,
                    config.idle_timeout,
                    tx,
                )
                .await;
            });

            Ok(ModelReplyStream::from_receiver(rx))
        })
    }

    fn complete_structured(
        &self,
        request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
        let client = self.client.clone();
        let config = self.config.clone();
        let concurrency = Arc::clone(&self.concurrency);
        Box::pin(async move {
            let model = request
                .model
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .ok_or_else(|| ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "No cloud model alias is configured for review.".to_owned(),
                })?;

            let run_id = sanitize_run_id(request.run_id.as_deref());
            let max_completion_tokens = if request.num_predict > 0 {
                request.num_predict
            } else {
                config.default_structured_max_completion_tokens
            };

            let _permit = concurrency.acquire_owned().await.map_err(|_| ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "The local cloud proxy provider is shutting down.".to_owned(),
            })?;

            let url = format!("{}/v1/chat/completions", config.url);
            let body = ChatCompletionsRequest {
                model: model.clone(),
                messages: request
                    .messages
                    .into_iter()
                    .map(ChatMessagePayload::from)
                    .collect(),
                stream: false,
                stream_options: None,
                max_completion_tokens,
                response_format: Some(ResponseFormat::JsonSchema {
                    json_schema: JsonSchemaSpec {
                        name: "writer_structured_output".to_owned(),
                        schema: request.schema,
                    },
                }),
            };

            let started = Instant::now();
            let response = match tokio::time::timeout(
                config.first_chunk_timeout,
                client
                    .post(&url)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .header(RUN_ID_HEADER, &run_id)
                    .bearer_auth(&config.api_key)
                    .json(&body)
                    .send(),
            )
            .await
            {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    tracing::debug!(
                        connect = error.is_connect(),
                        timeout = error.is_timeout(),
                        "cloud proxy structured completion request failed"
                    );
                    return Err(map_reqwest_error(&error));
                }
                Err(_) => {
                    tracing::debug!("cloud proxy structured completion timed out");
                    return Err(timeout_error());
                }
            };

            let status = response.status();
            if !status.is_success() {
                tracing::debug!(
                    status = status.as_u16(),
                    "cloud proxy structured completion returned non-success status"
                );
                return Err(map_http_status(status));
            }

            let header_cost = parse_cost_header(response.headers());
            let parsed: ChatCompletionResponse =
                match tokio::time::timeout(config.idle_timeout, response.json()).await {
                    Ok(Ok(parsed)) => parsed,
                    Ok(Err(_)) => {
                        tracing::debug!(
                            "cloud proxy structured completion returned unreadable JSON"
                        );
                        return Err(ReplyError {
                            kind: ReplyErrorKind::UpstreamFailed,
                            detail: "The local cloud proxy returned an unreadable response."
                                .to_owned(),
                        });
                    }
                    Err(_) => {
                        tracing::debug!("cloud proxy structured completion body read timed out");
                        return Err(timeout_error());
                    }
                };

            let content = parsed
                .choices
                .into_iter()
                .next()
                .and_then(|c| c.message)
                .and_then(|m| m.content)
                .unwrap_or_default();

            let total_ms = u64::try_from(started.elapsed().as_millis()).ok();
            let (prompt_tokens, output_tokens, usage_cost) = extract_usage(parsed.usage);
            let cost_usd = usage_cost.or(header_cost);

            tracing::debug!(
                prompt_tokens = prompt_tokens.unwrap_or(0),
                output_tokens = output_tokens.unwrap_or(0),
                total_ms = total_ms.unwrap_or(0),
                "cloud proxy structured completion finished"
            );

            Ok(StructuredCompletion {
                content,
                model,
                metrics: Some(ReplyMetrics {
                    first_token_ms: total_ms,
                    total_ms,
                    load_ms: None,
                    prompt_eval_ms: None,
                    eval_ms: None,
                    prompt_tokens,
                    output_tokens,
                    cost_usd,
                }),
            })
        })
    }
}

fn sanitize_run_id(requested: Option<&str>) -> String {
    if let Some(raw) = requested {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && trimmed.len() <= 128
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
        {
            return trimmed.to_owned();
        }
    }
    daily_writer_run_id()
}

fn parse_cost_header(headers: &reqwest::header::HeaderMap) -> Option<f64> {
    let raw = headers.get(COST_HEADER)?.to_str().ok()?.trim();
    let val: f64 = raw.parse().ok()?;
    if val.is_finite() && val >= 0.0 {
        Some(val)
    } else {
        None
    }
}

fn extract_usage(usage: Option<UsagePayload>) -> (Option<u64>, Option<u64>, Option<f64>) {
    let Some(u) = usage else {
        return (None, None, None);
    };
    let prompt = u.prompt_tokens.or(u.input_tokens);
    let output = u.completion_tokens.or(u.output_tokens);
    let cost = u.cost.filter(|c| c.is_finite() && *c >= 0.0);
    (prompt, output, cost)
}

fn timeout_error() -> ReplyError {
    ReplyError {
        kind: ReplyErrorKind::UpstreamTimeout,
        detail: "The local cloud proxy timed out before completing the reply.".to_owned(),
    }
}

fn map_reqwest_error(error: &reqwest::Error) -> ReplyError {
    if error.is_timeout() {
        timeout_error()
    } else if error.is_connect() {
        ReplyError {
            kind: ReplyErrorKind::Unavailable,
            detail: "Cannot reach the local cloud proxy. Run proxy/start or switch this mode to a local model."
                .to_owned(),
        }
    } else {
        ReplyError {
            kind: ReplyErrorKind::UpstreamFailed,
            detail: "The request to the local cloud proxy failed.".to_owned(),
        }
    }
}

fn map_http_status(status: reqwest::StatusCode) -> ReplyError {
    match status.as_u16() {
        429 => ReplyError {
            kind: ReplyErrorKind::BudgetExceeded,
            detail: "The local cloud proxy spending cap was reached. Raise the proxy spending cap or switch this mode to a local model."
                .to_owned(),
        },
        503 => ReplyError {
            kind: ReplyErrorKind::Unavailable,
            detail: "The local cloud proxy or requested cloud model alias is unavailable. Run proxy/start or switch to a local model."
                .to_owned(),
        },
        401 | 403 => ReplyError {
            kind: ReplyErrorKind::UpstreamFailed,
            detail: "The local cloud proxy rejected credentials or Azure authentication failed. Check WRITER_PROXY_API_KEY and az login."
                .to_owned(),
        },
        400 => ReplyError {
            kind: ReplyErrorKind::UpstreamFailed,
            detail: "The local cloud proxy rejected the request.".to_owned(),
        },
        _ => ReplyError {
            kind: ReplyErrorKind::UpstreamFailed,
            detail: "The local cloud proxy returned an upstream error.".to_owned(),
        },
    }
}

async fn stream_sse_response(
    mut response: reqwest::Response,
    model: String,
    started: Instant,
    header_cost: Option<f64>,
    first_chunk_timeout: Duration,
    idle_timeout: Duration,
    tx: mpsc::Sender<ModelStreamEvent>,
) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut saw_first_chunk = false;
    let mut first_token_ms: Option<u64> = None;
    let mut prompt_tokens: Option<u64> = None;
    let mut output_tokens: Option<u64> = None;
    let mut usage_cost: Option<f64> = None;
    let mut done_seen = false;

    loop {
        let wait = if saw_first_chunk {
            idle_timeout
        } else {
            first_chunk_timeout
        };
        let next_chunk = tokio::select! {
            biased;
            () = tx.closed() => {
                // Receiver dropped: drop `response` immediately to abort TCP stream.
                tracing::debug!("cloud proxy stream cancelled by caller drop");
                return;
            }
            chunk = tokio::time::timeout(wait, response.chunk()) => chunk,
        };

        let bytes = match next_chunk {
            Ok(Ok(Some(bytes))) => {
                saw_first_chunk = true;
                bytes
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) => {
                tracing::debug!("cloud proxy stream interrupted by transport error");
                let _ = tx
                    .send(ModelStreamEvent::Error(ReplyError {
                        kind: ReplyErrorKind::UpstreamFailed,
                        detail: "The local cloud proxy stream ended unexpectedly.".to_owned(),
                    }))
                    .await;
                return;
            }
            Err(_) => {
                tracing::debug!("cloud proxy stream timed out waiting for next chunk");
                let _ = tx.send(ModelStreamEvent::Error(timeout_error())).await;
                return;
            }
        };

        buffer.extend_from_slice(&bytes);
        if buffer.len() > MAX_LINE_BYTES {
            tracing::debug!("cloud proxy SSE line exceeded size limit");
            let _ = tx
                .send(ModelStreamEvent::Error(ReplyError {
                    kind: ReplyErrorKind::UpstreamFailed,
                    detail: "The local cloud proxy returned an oversized stream event.".to_owned(),
                }))
                .await;
            return;
        }

        while let Some(newline_pos) = buffer.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = buffer.drain(..=newline_pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(':') {
                continue;
            }
            let Some(data) = trimmed.strip_prefix("data:") else {
                continue;
            };
            let payload = data.trim();
            if payload == "[DONE]" {
                done_seen = true;
                break;
            }
            let chunk: SseChunkPayload = match serde_json::from_str(payload) {
                Ok(parsed) => parsed,
                Err(_) => {
                    tracing::debug!("cloud proxy emitted unreadable SSE JSON chunk");
                    let _ = tx
                        .send(ModelStreamEvent::Error(ReplyError {
                            kind: ReplyErrorKind::UpstreamFailed,
                            detail: "The local cloud proxy emitted an unreadable stream event."
                                .to_owned(),
                        }))
                        .await;
                    return;
                }
            };

            if let Some(err) = chunk.error {
                let kind = if err.code.as_deref() == Some("budget_exceeded") {
                    ReplyErrorKind::BudgetExceeded
                } else {
                    ReplyErrorKind::UpstreamFailed
                };
                let detail = if kind == ReplyErrorKind::BudgetExceeded {
                    "The local cloud proxy spending cap was reached. Raise the proxy spending cap or switch this mode to a local model."
                        .to_owned()
                } else {
                    "The local cloud proxy reported an error while streaming.".to_owned()
                };
                tracing::debug!(?kind, "cloud proxy emitted SSE error payload");
                let _ = tx
                    .send(ModelStreamEvent::Error(ReplyError { kind, detail }))
                    .await;
                return;
            }

            if let Some(usage) = chunk.usage {
                let (p, o, c) = extract_usage(Some(usage));
                if p.is_some() {
                    prompt_tokens = p;
                }
                if o.is_some() {
                    output_tokens = o;
                }
                if c.is_some() {
                    usage_cost = c;
                }
            }

            for choice in chunk.choices {
                if let Some(delta) = choice.delta
                    && let Some(content) = delta.content
                    && !content.is_empty()
                {
                    if first_token_ms.is_none() {
                        first_token_ms = u64::try_from(started.elapsed().as_millis()).ok();
                    }
                    if tx.send(ModelStreamEvent::Delta(content)).await.is_err() {
                        return;
                    }
                }
            }
        }

        if done_seen {
            break;
        }
    }

    let total_ms = u64::try_from(started.elapsed().as_millis()).ok();
    let cost_usd = usage_cost.or(header_cost);
    tracing::debug!(
        prompt_tokens = prompt_tokens.unwrap_or(0),
        output_tokens = output_tokens.unwrap_or(0),
        total_ms = total_ms.unwrap_or(0),
        "cloud proxy streaming chat finished"
    );
    let _ = tx
        .send(ModelStreamEvent::Done {
            model,
            metrics: Some(ReplyMetrics {
                first_token_ms,
                total_ms,
                load_ms: None,
                prompt_eval_ms: None,
                eval_ms: None,
                prompt_tokens,
                output_tokens,
                cost_usd,
            }),
        })
        .await;
}

// --- OpenAI-compatible wire payloads ---

#[derive(Deserialize)]
struct ModelsListResponse {
    #[serde(default)]
    data: Vec<ModelListEntry>,
}

#[derive(Deserialize)]
struct ModelListEntry {
    id: String,
}

#[derive(Serialize)]
struct ChatMessagePayload {
    role: String,
    content: String,
}

impl From<PromptMessage> for ChatMessagePayload {
    fn from(msg: PromptMessage) -> Self {
        Self {
            role: msg.role.to_owned(),
            content: msg.content,
        }
    }
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ResponseFormat {
    JsonSchema { json_schema: JsonSchemaSpec },
}

#[derive(Serialize)]
struct JsonSchemaSpec {
    name: String,
    schema: serde_json::Value,
}

#[derive(Serialize)]
struct ChatCompletionsRequest {
    model: String,
    messages: Vec<ChatMessagePayload>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    max_completion_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ResponseFormat>,
}

#[derive(Deserialize)]
struct UsagePayload {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cost: Option<f64>,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    #[serde(default)]
    choices: Vec<NonStreamingChoice>,
    #[serde(default)]
    usage: Option<UsagePayload>,
}

#[derive(Deserialize)]
struct NonStreamingChoice {
    #[serde(default)]
    message: Option<NonStreamingMessage>,
}

#[derive(Deserialize)]
struct NonStreamingMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct SseChunkPayload {
    #[serde(default)]
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<UsagePayload>,
    #[serde(default)]
    error: Option<SseErrorPayload>,
}

#[derive(Deserialize)]
struct SseChoice {
    #[serde(default)]
    delta: Option<SseDelta>,
}

#[derive(Deserialize)]
struct SseDelta {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct SseErrorPayload {
    #[serde(default)]
    code: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Notify;
    use tracing_subscriber::fmt::MakeWriter;
    use writer_agent_contract::{
        CloudModelTier, ModelChatRequest, ModelProvider, ModelStreamEvent, ModelStructuredRequest,
        PromptMessage, ReplyErrorKind, RuntimeStatus,
    };
    use writer_domain::ModelLocality;

    use super::{
        DEFAULT_CHAT_MAX_COMPLETION_TOKENS, DEFAULT_MAX_CONCURRENT_REQUESTS,
        DEFAULT_STRUCTURED_MAX_COMPLETION_TOKENS, ProxyConfig, ProxyProvider,
    };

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
    struct CapturedRequest {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl CapturedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> CapturedRequest {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF reading request headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut lines = head.lines();
        let request_line = lines.next().unwrap();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap().to_owned();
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
        CapturedRequest {
            method,
            path,
            headers,
            body: String::from_utf8_lossy(&body[..content_length.min(body.len())]).into_owned(),
        }
    }

    async fn spawn_fake_proxy<F, Fut>(handler: F) -> (String, Arc<Mutex<Vec<CapturedRequest>>>)
    where
        F: Fn(CapturedRequest, tokio::net::TcpStream) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured);
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let captured = Arc::clone(&captured_clone);
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let req = read_http_request(&mut stream).await;
                    captured.lock().unwrap().push(req.clone());
                    handler(req, stream).await;
                });
            }
        });

        (format!("http://127.0.0.1:{}", addr.port()), captured)
    }

    #[test]
    fn debug_output_redacts_api_key() {
        let key = "sk-secret-canary-key-998877";
        let cfg = ProxyConfig::new("http://127.0.0.1:4100", key);
        assert!(!format!("{cfg:?}").contains(key));
        let provider = ProxyProvider::new(cfg).unwrap();
        assert!(!format!("{provider:?}").contains(key));
    }

    #[tokio::test]
    async fn lists_and_enriches_known_and_unknown_cloud_models() {
        let (url, captured) = spawn_fake_proxy(|_req, mut stream| async move {
            let body = json!({
                "data": [
                    {"id": "foundry-gpt-6-luna"},
                    {"id": "foundry-gpt-5.5"},
                    {"id": "foundry-deepseek-v4.1-flash"},
                    {"id": "foundry-unknown-preview"}
                ]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        })
        .await;

        let provider = ProxyProvider::new(ProxyConfig::new(url, "sk-test-proxy-key")).unwrap();
        assert_eq!(provider.locality(), ModelLocality::Cloud);
        assert_eq!(provider.provider_name(), Some("proxy"));

        let readiness = provider.runtime_readiness().await;
        assert_eq!(readiness.status, RuntimeStatus::Ready);
        assert!(readiness.ready);

        let models = provider.list_installed_models().await.unwrap();
        assert_eq!(models.len(), 4);

        let luna = models
            .iter()
            .find(|m| m.name == "foundry-gpt-6-luna")
            .unwrap();
        assert_eq!(luna.locality, ModelLocality::Cloud);
        assert_eq!(luna.provider.as_deref(), Some("OpenAI"));
        assert_eq!(luna.tier, Some(CloudModelTier::Inexpensive));
        assert_eq!(luna.sku.as_deref(), Some("DataZoneStandard"));
        assert!(luna.recommended);
        assert_eq!(luna.pricing.unwrap().input_per_million_usd, 0.11);

        let deepseek = models
            .iter()
            .find(|m| m.name == "foundry-deepseek-v4.1-flash")
            .unwrap();
        assert_eq!(deepseek.sku.as_deref(), Some("GlobalStandard"));
        assert!(!deepseek.recommended);

        let unknown = models
            .iter()
            .find(|m| m.name == "foundry-unknown-preview")
            .unwrap();
        assert_eq!(unknown.locality, ModelLocality::Cloud);
        assert_eq!(unknown.sku, None);
        assert_eq!(unknown.pricing, None);
        assert!(!unknown.recommended);
        assert!(
            unknown
                .data_boundary
                .as_deref()
                .unwrap_or_default()
                .contains("Unknown")
        );

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].path, "/v1/models");
        assert_eq!(
            reqs[0].header("authorization"),
            Some("Bearer sk-test-proxy-key")
        );
    }

    #[tokio::test]
    async fn streams_chat_with_auth_run_id_usage_cost_and_zero_prose_logs() {
        let prompt_canary = "CANARY_PROMPT_PROSE_7711";
        let reply_canary = "CANARY_REPLY_PROSE_8822";
        let key_canary = "sk-canary-key-3344";

        let (url, captured) = spawn_fake_proxy(move |_req, mut stream| async move {
            let chunk1 = json!({"choices": [{"delta": {"content": "Consider "}}]}).to_string();
            let chunk2 = json!({"choices": [{"delta": {"content": reply_canary}}]}).to_string();
            let chunk3 = json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 310,
                    "completion_tokens": 42,
                    "cost": 0.0000572
                }
            })
            .to_string();
            let body = format!(
                "data: {chunk1}\n\ndata: {chunk2}\n\ndata: {chunk3}\n\ndata: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        })
        .await;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(capture.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let provider = ProxyProvider::new(ProxyConfig::new(url, key_canary)).unwrap();
        let mut stream = provider
            .stream_chat(ModelChatRequest {
                model: Some("foundry-gpt-6-luna".to_owned()),
                messages: vec![PromptMessage {
                    role: "user",
                    content: format!("Review this line: {prompt_canary}"),
                }],
                num_ctx: 32_768,
                max_completion_tokens: None,
                run_id: None,
                scripted_hint: None,
                scripted_override: None,
            })
            .await
            .unwrap();

        let mut text = String::new();
        let mut metrics = None;
        while let Some(event) = stream.recv().await {
            match event {
                ModelStreamEvent::Delta(d) => text.push_str(&d),
                ModelStreamEvent::Done { model, metrics: m } => {
                    assert_eq!(model, "foundry-gpt-6-luna");
                    metrics = m;
                }
                ModelStreamEvent::Error(err) => panic!("unexpected error: {err:?}"),
            }
        }

        assert_eq!(text, format!("Consider {reply_canary}"));
        let m = metrics.expect("metrics present");
        assert_eq!(m.prompt_tokens, Some(310));
        assert_eq!(m.output_tokens, Some(42));
        assert_eq!(m.cost_usd, Some(0.0000572));

        let req = captured.lock().unwrap()[0].clone();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/chat/completions");
        assert_eq!(
            req.header("authorization"),
            Some(format!("Bearer {key_canary}").as_str())
        );
        let run_id = req.header("x-writer-run-id").expect("X-Writer-Run-Id sent");
        assert!(run_id.starts_with("writer-day-"), "got run_id={run_id}");
        assert_eq!(run_id.len(), "writer-day-YYYY-MM-DD".len());

        let body_json: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body_json["stream"], json!(true));
        assert_eq!(body_json["stream_options"]["include_usage"], json!(true));
        assert_eq!(
            body_json["max_completion_tokens"],
            json!(DEFAULT_CHAT_MAX_COMPLETION_TOKENS)
        );

        let logs = capture.contents();
        assert!(!logs.contains(prompt_canary), "prompt leaked into logs");
        assert!(!logs.contains(reply_canary), "reply leaked into logs");
        assert!(!logs.contains(key_canary), "api key leaked into logs");
    }

    #[tokio::test]
    async fn structured_completion_sends_json_schema_and_reads_cost_header_fallback() {
        let (url, captured) = spawn_fake_proxy(|_req, mut stream| async move {
            let body = json!({
                "choices": [{
                    "message": {
                        "content": "{\"findings\":[]}"
                    }
                }],
                "usage": {
                    "prompt_tokens": 900,
                    "completion_tokens": 15
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nx-litellm-response-cost: 0.00042\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        })
        .await;

        let provider = ProxyProvider::new(ProxyConfig::new(url, "sk-structured")).unwrap();
        let schema = json!({
            "type": "object",
            "properties": {"findings": {"type": "array"}},
            "required": ["findings"]
        });
        let result = provider
            .complete_structured(ModelStructuredRequest {
                model: Some("foundry-gpt-5.5".to_owned()),
                messages: vec![PromptMessage {
                    role: "user",
                    content: "Check continuity.".to_owned(),
                }],
                schema: schema.clone(),
                num_ctx: 32_768,
                num_predict: 0,
                think_override: None,
                run_id: Some("writer-day-2026-12-11".to_owned()),
                scripted_hint: None,
            })
            .await
            .unwrap();

        assert_eq!(result.content, "{\"findings\":[]}");
        assert_eq!(result.model, "foundry-gpt-5.5");
        let m = result.metrics.unwrap();
        assert_eq!(m.prompt_tokens, Some(900));
        assert_eq!(m.output_tokens, Some(15));
        assert_eq!(m.cost_usd, Some(0.00042));

        let req = captured.lock().unwrap()[0].clone();
        assert_eq!(req.header("x-writer-run-id"), Some("writer-day-2026-12-11"));
        let body_json: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body_json["stream"], json!(false));
        assert_eq!(
            body_json["max_completion_tokens"],
            json!(DEFAULT_STRUCTURED_MAX_COMPLETION_TOKENS)
        );
        assert_eq!(body_json["response_format"]["type"], json!("json_schema"));
        assert_eq!(
            body_json["response_format"]["json_schema"]["schema"],
            schema
        );
    }

    #[tokio::test]
    async fn maps_http_400_401_403_429_timeout_and_unreachable_errors() {
        for (status, expected_kind) in [
            ("400 Bad Request", ReplyErrorKind::UpstreamFailed),
            ("401 Unauthorized", ReplyErrorKind::UpstreamFailed),
            ("403 Forbidden", ReplyErrorKind::UpstreamFailed),
            ("429 Too Many Requests", ReplyErrorKind::BudgetExceeded),
            ("503 Service Unavailable", ReplyErrorKind::Unavailable),
            ("500 Internal Server Error", ReplyErrorKind::UpstreamFailed),
        ] {
            let upstream_secret = "UPSTREAM_SECRET_BODY_DO_NOT_ECHO";
            let (url, _) = spawn_fake_proxy(move |_req, mut stream| async move {
                let body = format!("{{\"error\":{{\"message\":\"{upstream_secret}\"}}}}");
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            })
            .await;

            let provider = ProxyProvider::new(ProxyConfig::new(url, "sk-err-test")).unwrap();
            if status.starts_with("401") || status.starts_with("403") {
                assert_eq!(
                    provider.runtime_readiness().await.status,
                    RuntimeStatus::AuthFailed
                );
            }
            let err = provider
                .stream_chat(ModelChatRequest {
                    model: Some("foundry-gpt-6-luna".to_owned()),
                    messages: vec![PromptMessage {
                        role: "user",
                        content: "Hi".to_owned(),
                    }],
                    num_ctx: 8_192,
                    max_completion_tokens: Some(500),
                    run_id: None,
                    scripted_hint: None,
                    scripted_override: None,
                })
                .await
                .err()
                .expect("expected error");
            assert_eq!(err.kind, expected_kind, "status={status}");
            assert!(
                !err.detail.contains(upstream_secret),
                "upstream body must never be echoed in detail"
            );
        }

        // Timeout maps to UpstreamTimeout.
        let (slow_url, _) = spawn_fake_proxy(|_req, stream| async move {
            let _keep = stream;
            tokio::time::sleep(Duration::from_secs(2)).await;
        })
        .await;
        let mut slow_cfg = ProxyConfig::new(slow_url, "sk-timeout");
        slow_cfg.first_chunk_timeout = Duration::from_millis(80);
        let slow_provider = ProxyProvider::new(slow_cfg).unwrap();
        let timeout_err = slow_provider
            .stream_chat(ModelChatRequest {
                model: Some("foundry-gpt-6-luna".to_owned()),
                messages: vec![PromptMessage {
                    role: "user",
                    content: "Hi".to_owned(),
                }],
                num_ctx: 8_192,
                max_completion_tokens: Some(500),
                run_id: None,
                scripted_hint: None,
                scripted_override: None,
            })
            .await
            .err()
            .unwrap();
        assert_eq!(timeout_err.kind, ReplyErrorKind::UpstreamTimeout);

        // Unreachable port maps to Unavailable / RuntimeUnreachable.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);
        let unreachable_provider = ProxyProvider::new(ProxyConfig::new(
            format!("http://127.0.0.1:{closed_port}"),
            "sk-down",
        ))
        .unwrap();
        assert_eq!(
            unreachable_provider.runtime_readiness().await.status,
            RuntimeStatus::RuntimeUnreachable
        );
        let down_err = unreachable_provider
            .stream_chat(ModelChatRequest {
                model: Some("foundry-gpt-6-luna".to_owned()),
                messages: vec![PromptMessage {
                    role: "user",
                    content: "Hi".to_owned(),
                }],
                num_ctx: 8_192,
                max_completion_tokens: Some(500),
                run_id: None,
                scripted_hint: None,
                scripted_override: None,
            })
            .await
            .err()
            .unwrap();
        assert_eq!(down_err.kind, ReplyErrorKind::Unavailable);
    }

    #[tokio::test]
    async fn dropping_stream_cancels_upstream_immediately_and_semaphore_bounds_concurrency() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let active_clone = Arc::clone(&active);
        let max_clone = Arc::clone(&max_seen);
        let release = Arc::new(Notify::new());
        let release_clone = Arc::clone(&release);

        let (url, _) = spawn_fake_proxy(move |_req, mut stream| {
            let active = Arc::clone(&active_clone);
            let max_seen = Arc::clone(&max_clone);
            let release = Arc::clone(&release_clone);
            async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen.fetch_max(current, Ordering::SeqCst);
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                    )
                    .await;
                let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
                let framed = format!("{:x}\r\n{}\r\n", chunk.len(), chunk);
                let _ = stream.write_all(framed.as_bytes()).await;

                // Wait until either the client disconnects (drop) or release is triggered.
                let mut probe = [0u8; 16];
                tokio::select! {
                    _ = release.notified() => {
                        let done = "data: [DONE]\n\n";
                        let done_framed = format!("{:x}\r\n{}\r\n0\r\n\r\n", done.len(), done);
                        let _ = stream.write_all(done_framed.as_bytes()).await;
                    }
                    _ = stream.read(&mut probe) => {}
                }
                active.fetch_sub(1, Ordering::SeqCst);
            }
        })
        .await;

        let provider = Arc::new(ProxyProvider::new(ProxyConfig::new(url, "sk-conc")).unwrap());
        assert_eq!(
            provider.config().max_concurrent_requests,
            DEFAULT_MAX_CONCURRENT_REQUESTS
        );

        // Start 4 concurrent streams against a default-3 concurrency semaphore.
        let mut streams = Vec::new();
        for _ in 0..3 {
            let mut s = provider
                .stream_chat(ModelChatRequest {
                    model: Some("foundry-gpt-6-luna".to_owned()),
                    messages: vec![PromptMessage {
                        role: "user",
                        content: "Hi".to_owned(),
                    }],
                    num_ctx: 8_192,
                    max_completion_tokens: Some(500),
                    run_id: None,
                    scripted_hint: None,
                    scripted_override: None,
                })
                .await
                .unwrap();
            assert!(matches!(s.recv().await, Some(ModelStreamEvent::Delta(_))));
            streams.push(s);
        }

        // 4th call must block behind the semaphore until one stream is dropped.
        let p4 = Arc::clone(&provider);
        let fourth = tokio::spawn(async move {
            p4.stream_chat(ModelChatRequest {
                model: Some("foundry-gpt-6-luna".to_owned()),
                messages: vec![PromptMessage {
                    role: "user",
                    content: "Hi".to_owned(),
                }],
                num_ctx: 8_192,
                max_completion_tokens: Some(500),
                run_id: None,
                scripted_hint: None,
                scripted_override: None,
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!fourth.is_finished(), "4th stream must wait for permit");
        assert_eq!(max_seen.load(Ordering::SeqCst), 3);

        // Drop one stream -> upstream cancels immediately and releases its permit.
        drop(streams.pop());
        let mut s4 = tokio::time::timeout(Duration::from_secs(2), fourth)
            .await
            .expect("4th stream unblocks after drop")
            .unwrap()
            .unwrap();
        assert!(matches!(s4.recv().await, Some(ModelStreamEvent::Delta(_))));
        assert_eq!(max_seen.load(Ordering::SeqCst), 3);

        // Drop remaining streams cleanly.
        drop(s4);
        drop(streams);
        release.notify_waiters();
    }
}
