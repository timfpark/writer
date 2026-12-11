//! Low-level [`ModelProvider`] transport trait, request/response types, and
//! trivial [`UnconfiguredProvider`] null-object stub (ADR 0013).

use std::time::Duration;

use tokio::sync::mpsc;
use writer_domain::{ArtifactEntry, ItemId, ModelLocality};

use crate::models::{InstalledModel, ModelSettings};
use crate::power::RawPowerReading;
use crate::prompt::PromptMessage;
use crate::review::ReviewRequest;
use crate::{
    AgentFuture, AssembledReading, CloudConsentSnapshot, ModeReadiness, PairWriterIssue,
    PairWriterModes, PairWriterRuntimes, PairWriterStatus, ReplyError, ReplyErrorKind,
    ReplyMetrics, RuntimeReadiness,
};

/// Context passed alongside rendered prompt messages so scripted providers can
/// synthesize deterministic replies without parsing XML prompt blocks.
#[derive(Debug, Clone)]
pub struct ScriptedChatHint {
    pub message: String,
    pub reading: AssembledReading,
    pub prompt_name: Option<String>,
}

/// Optional per-request streaming pacing override honored only by scripted
/// providers (ignored by Ollama and unconfigured providers) so mid-stream stop
/// and concurrent-streaming tests can keep one turn in flight without slowing
/// the rest of the browser test suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptedStreamOverride {
    pub first_token_delay: Option<Duration>,
    pub tokens_per_second: Option<u32>,
}

/// Context passed alongside structured completion messages so scripted
/// providers can synthesize deterministic schema-conformant JSON without
/// parsing XML prompt blocks.
#[derive(Debug, Clone)]
pub enum ScriptedStructuredHint {
    PauseReview {
        request: ReviewRequest,
        prompt_name: Option<String>,
    },
    StoryNotes {
        book_root_id: ItemId,
        document_id: ItemId,
        markdown: String,
    },
    Timeline {
        book_root_id: ItemId,
        document_id: ItemId,
        markdown: String,
    },
    Continuity {
        book_root_id: ItemId,
        document_id: ItemId,
        markdown: String,
        merged_entries: Vec<ArtifactEntry>,
        prompt_name: Option<String>,
    },
}

/// Low-level chat completion request sent by a coordinator to a [`ModelProvider`].
#[derive(Debug, Clone)]
pub struct ModelChatRequest {
    pub model: Option<String>,
    pub messages: Vec<PromptMessage>,
    pub num_ctx: u32,
    pub max_completion_tokens: Option<u32>,
    pub run_id: Option<String>,
    pub scripted_hint: Option<ScriptedChatHint>,
    pub scripted_override: Option<ScriptedStreamOverride>,
}

/// Events emitted by a [`ModelProvider::stream_chat`] call.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelStreamEvent {
    Delta(String),
    Done {
        model: String,
        metrics: Option<ReplyMetrics>,
    },
    Error(ReplyError),
}

/// Stream of [`ModelStreamEvent`] items that cancels upstream generation on drop.
pub struct ModelReplyStream {
    rx: mpsc::Receiver<ModelStreamEvent>,
}

impl ModelReplyStream {
    pub fn from_receiver(rx: mpsc::Receiver<ModelStreamEvent>) -> Self {
        Self { rx }
    }

    pub async fn recv(&mut self) -> Option<ModelStreamEvent> {
        self.rx.recv().await
    }
}

/// Low-level schema-constrained JSON completion request sent to a [`ModelProvider`].
#[derive(Debug, Clone)]
pub struct ModelStructuredRequest {
    pub model: Option<String>,
    pub messages: Vec<PromptMessage>,
    pub schema: serde_json::Value,
    pub num_ctx: u32,
    pub num_predict: u32,
    pub think_override: Option<serde_json::Value>,
    pub run_id: Option<String>,
    pub scripted_hint: Option<ScriptedStructuredHint>,
}

/// Completed schema-constrained JSON response and runtime metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct StructuredCompletion {
    pub content: String,
    pub model: String,
    pub metrics: Option<ReplyMetrics>,
}

/// Low-level model runtime transport (ADR 0013 / ADR 0017), decoupled from
/// prompt loading, reading assembly, GPU scheduling, and conversation storage.
pub trait ModelProvider: Send + Sync {
    /// Short provider identifier (`"ollama"`, `"proxy"`, `"scripted"`, or `None` when unconfigured).
    fn provider_name(&self) -> Option<&'static str> {
        None
    }

    /// Whether this provider executes locally or via a cloud proxy (ADR 0017).
    fn locality(&self) -> ModelLocality {
        ModelLocality::Local
    }

    /// Initial per-mode default model names for this provider.
    fn default_models(&self) -> ModelSettings {
        ModelSettings::default()
    }

    /// Checks whether the provider can answer turns right now.
    fn status(&self) -> AgentFuture<'_, PairWriterStatus>;

    /// Checks per-mode readiness against the active [`ModelSettings`].
    fn status_for<'a>(&'a self, _models: &'a ModelSettings) -> AgentFuture<'a, PairWriterStatus> {
        self.status()
    }

    /// Reports this runtime's independent readiness (`ready`, `notConfigured`,
    /// `runtimeUnreachable`, `authFailed`, or `modelMissing`).
    fn runtime_readiness(&self) -> AgentFuture<'_, RuntimeReadiness> {
        Box::pin(async move {
            let status = self.status().await;
            if status.ready {
                RuntimeReadiness::ready()
            } else {
                let detail = status
                    .detail
                    .unwrap_or_else(|| "Model runtime is unavailable.".to_owned());
                match status.issue {
                    Some(PairWriterIssue::NotConfigured) => {
                        RuntimeReadiness::not_configured(detail)
                    }
                    Some(PairWriterIssue::AuthFailed) => RuntimeReadiness::auth_failed(detail),
                    Some(PairWriterIssue::ModelMissing) => RuntimeReadiness::model_missing(detail),
                    Some(PairWriterIssue::RuntimeUnreachable) | None => {
                        RuntimeReadiness::unreachable(detail)
                    }
                }
            }
        })
    }

    /// Lists models available on this runtime (for readiness and settings).
    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>>;

    /// Lists pulled or exposed models with runtime metadata.
    fn list_installed_models(&self) -> AgentFuture<'_, Result<Vec<InstalledModel>, ReplyError>> {
        let locality = self.locality();
        let provider = self.provider_name().map(str::to_owned);
        Box::pin(async move {
            let names = self.list_models().await?;
            Ok(names
                .into_iter()
                .map(|name| InstalledModel {
                    name,
                    size_bytes: None,
                    family: None,
                    parameter_size: None,
                    quantization: None,
                    locality,
                    provider: provider.clone(),
                    tier: None,
                    sku: None,
                    data_boundary: None,
                    pricing: None,
                    recommended: false,
                    note: None,
                })
                .collect())
        })
    }

    /// Clears cached model capability/thinking metadata (such as Ollama
    /// `/api/show`) when a mode's active model switches at runtime (ADR 0013).
    fn clear_model_metadata_cache(&self, _models: &[&str]) {}

    /// Starts streaming a chat completion. Errors detected before the stream
    /// starts return `Err`. Dropping the returned [`ModelReplyStream`] cancels
    /// generation immediately.
    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>>;

    /// Runs a schema-constrained JSON completion (Ollama `/api/chat` `format`,
    /// or deterministic JSON for scripted providers). Dropping the returned
    /// future cancels generation immediately.
    fn complete_structured(
        &self,
        request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>>;

    /// Whether this provider renders the product prompt template (true for
    /// Ollama and real LLM providers, false for scripted/unconfigured).
    fn uses_prompt_template(&self) -> bool {
        true
    }
}

/// Used when no pair-writer provider is configured; the service starts cleanly
/// and reports the pair writer as not ready.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredProvider;

impl ModelProvider for UnconfiguredProvider {
    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        Box::pin(async {
            let detail = "No pair-writer provider is configured. Set WRITER_PAIR_WRITER=scripted to try the scripted pair writer.".to_owned();
            let mode = ModeReadiness {
                ready: false,
                model: None,
                locality: ModelLocality::Local,
                provider: None,
                sku: None,
                issue: Some(PairWriterIssue::NotConfigured),
                detail: Some(detail.clone()),
            };
            PairWriterStatus {
                ready: false,
                provider: None,
                model: None,
                issue: Some(PairWriterIssue::NotConfigured),
                detail: Some(detail),
                modes: PairWriterModes {
                    conversation: mode.clone(),
                    pause_review: mode.clone(),
                    review: mode,
                },
                runtimes: PairWriterRuntimes::unconfigured(),
                cloud_consent: CloudConsentSnapshot::ungranted(),
                paused: false,
                resume_anyway: false,
                power: RawPowerReading::default().evaluate_policy(false, false, false),
            }
        })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        Box::pin(async {
            Err(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn stream_chat(
        &self,
        _request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        Box::pin(async {
            Err(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn complete_structured(
        &self,
        _request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
        Box::pin(async {
            Err(ReplyError {
                kind: ReplyErrorKind::Unavailable,
                detail: "No pair-writer provider is configured.".to_owned(),
            })
        })
    }

    fn uses_prompt_template(&self) -> bool {
        false
    }
}
