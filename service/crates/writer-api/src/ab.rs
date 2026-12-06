//! Prompt catalog, runtime per-mode prompt selection, opt-in Chat A/B trial
//! configuration, and zero-prose A/B statistics & export endpoints.
//!
//! No manuscript, prompt-body, or message text is ever stored, returned,
//! exported, or logged by any handler here.

use axum::Json as AxumJson;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use writer_agent::{self as agent};
use writer_domain::{self as domain, utc_rfc3339_now};

use crate::AgentStoreHandle;
use crate::extract::Json;
use crate::pair_writer::Agent;
use crate::problem::{BodyProblems, Problem, ProblemCode, ProblemFieldError};

// --- Prompt catalog & runtime selection ---

/// Execution mode served by a prompt template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PromptMode {
    Conversation,
    PauseReview,
    Review,
}

impl From<agent::PromptMode> for PromptMode {
    fn from(mode: agent::PromptMode) -> Self {
        match mode {
            agent::PromptMode::Conversation => Self::Conversation,
            agent::PromptMode::PauseReview => Self::PauseReview,
            agent::PromptMode::Review => Self::Review,
        }
    }
}

/// Where a prompt template was loaded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum PromptSource {
    Embedded,
    Directory,
}

impl From<agent::PromptSource> for PromptSource {
    fn from(source: agent::PromptSource) -> Self {
        match source {
            agent::PromptSource::Embedded => Self::Embedded,
            agent::PromptSource::Directory => Self::Directory,
        }
    }
}

/// One available prompt template in the catalog (identifiers and digest only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AvailablePrompt {
    pub name: String,
    pub digest: String,
    pub version: String,
    pub mode: PromptMode,
    pub source: PromptSource,
    pub is_default: bool,
}

impl From<agent::AvailablePromptInfo> for AvailablePrompt {
    fn from(p: agent::AvailablePromptInfo) -> Self {
        Self {
            name: p.name,
            digest: p.digest,
            version: p.version,
            mode: p.mode.into(),
            source: p.source.into(),
            is_default: p.is_default,
        }
    }
}

/// Active prompt metadata for one pair-writer mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModePromptSetting {
    pub prompt: String,
    pub default_prompt: String,
    pub digest: String,
    pub version: String,
    pub customized: bool,
}

impl From<agent::ModePromptInfo> for ModePromptSetting {
    fn from(m: agent::ModePromptInfo) -> Self {
        Self {
            prompt: m.prompt,
            default_prompt: m.default_prompt,
            digest: m.digest,
            version: m.version,
            customized: m.customized,
        }
    }
}

/// Per-mode prompt settings for conversation, short-pause review, and chapter review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterPromptSettings {
    pub conversation: ModePromptSetting,
    pub pause_review: ModePromptSetting,
    pub review: ModePromptSetting,
}

impl From<agent::PromptSettingsView> for PairWriterPromptSettings {
    fn from(s: agent::PromptSettingsView) -> Self {
        Self {
            conversation: s.conversation.into(),
            pause_review: s.pause_review.into(),
            review: s.review.into(),
        }
    }
}

/// Response returned by `GET /api/v1/pair-writer/prompts` and
/// `PUT /api/v1/pair-writer/prompts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterPromptsResponse {
    pub settings: PairWriterPromptSettings,
    pub items: Vec<AvailablePrompt>,
}

impl From<agent::PairWriterPromptsSnapshot> for PairWriterPromptsResponse {
    fn from(s: agent::PairWriterPromptsSnapshot) -> Self {
        Self {
            settings: s.settings.into(),
            items: s.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// Request body for `PUT /api/v1/pair-writer/prompts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplacePairWriterPromptsRequest {
    /// Cataloged conversation prompt name to activate.
    #[serde(default)]
    #[schema(nullable = false)]
    pub conversation: Option<String>,
    /// Cataloged short-pause review prompt name to activate.
    #[serde(default)]
    #[schema(nullable = false)]
    pub pause_review: Option<String>,
    /// Cataloged chapter review prompt name to activate.
    #[serde(default)]
    #[schema(nullable = false)]
    pub review: Option<String>,
}

/// Payload of a `promptsChanged` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromptsChangedEvent {
    pub conversation: String,
    pub pause_review: String,
    pub review: String,
}

/// Payload of an `abTrialChanged` event on `GET /api/v1/pair-writer/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbTrialChangedEvent {
    pub active: bool,
}

// --- A/B trial configuration & zero-prose statistics ---

/// Execution mode covered by an A/B trial or implicit outcome counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbTrialMode {
    Conversation,
    PauseReview,
    Review,
}

impl From<domain::AbTrialMode> for AbTrialMode {
    fn from(mode: domain::AbTrialMode) -> Self {
        match mode {
            domain::AbTrialMode::Conversation => Self::Conversation,
            domain::AbTrialMode::PauseReview => Self::PauseReview,
            domain::AbTrialMode::Review => Self::Review,
        }
    }
}

impl From<AbTrialMode> for domain::AbTrialMode {
    fn from(mode: AbTrialMode) -> Self {
        match mode {
            AbTrialMode::Conversation => Self::Conversation,
            AbTrialMode::PauseReview => Self::PauseReview,
            AbTrialMode::Review => Self::Review,
        }
    }
}

/// Implicit writer action observed on a background finding (zero prose).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum FindingImplicitOutcome {
    Acted,
    Dismissed,
}

impl From<FindingImplicitOutcome> for domain::FindingImplicitOutcome {
    fn from(outcome: FindingImplicitOutcome) -> Self {
        match outcome {
            FindingImplicitOutcome::Acted => Self::Acted,
            FindingImplicitOutcome::Dismissed => Self::Dismissed,
        }
    }
}

/// Implicit writer adoption outcome observed on a conversation reply's suggestion (zero prose).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionOutcome {
    Kept,
    Edited,
    Discarded,
}

impl From<SuggestionOutcome> for domain::SuggestionOutcome {
    fn from(outcome: SuggestionOutcome) -> Self {
        match outcome {
            SuggestionOutcome::Kept => Self::Kept,
            SuggestionOutcome::Edited => Self::Edited,
            SuggestionOutcome::Discarded => Self::Discarded,
        }
    }
}

/// Which dimension(s) differ between baseline and challenger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbTrialVariation {
    Model,
    Prompt,
    Both,
}

impl From<domain::AbTrialVariation> for AbTrialVariation {
    fn from(v: domain::AbTrialVariation) -> Self {
        match v {
            domain::AbTrialVariation::Model => Self::Model,
            domain::AbTrialVariation::Prompt => Self::Prompt,
            domain::AbTrialVariation::Both => Self::Both,
        }
    }
}

/// Why an A/B trial stopped sampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbTrialEndedReason {
    Stopped,
    CountReached,
    PeriodEnded,
    BaselineChanged,
}

impl From<domain::AbTrialEndedReason> for AbTrialEndedReason {
    fn from(r: domain::AbTrialEndedReason) -> Self {
        match r {
            domain::AbTrialEndedReason::Stopped => Self::Stopped,
            domain::AbTrialEndedReason::CountReached => Self::CountReached,
            domain::AbTrialEndedReason::PeriodEnded => Self::PeriodEnded,
            domain::AbTrialEndedReason::BaselineChanged => Self::BaselineChanged,
        }
    }
}

/// Identifies one `(model, promptName, promptDigest)` variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbVariantInfo {
    pub model: String,
    pub prompt_name: String,
    pub prompt_digest: String,
    pub prompt_version: String,
}

impl From<domain::AbVariant> for AbVariantInfo {
    fn from(v: domain::AbVariant) -> Self {
        let prompt_version = v.prompt_version();
        Self {
            model: v.model,
            prompt_name: v.prompt_name,
            prompt_digest: v.prompt_digest,
            prompt_version,
        }
    }
}

/// Time, memory, and battery impact estimate for an A/B trial.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbTrialCostEstimate {
    pub requires_second_model_memory: bool,
    #[schema(required = true)]
    pub combined_memory_gb: Option<f64>,
    #[schema(required = true)]
    pub available_model_memory_gb: Option<f64>,
    #[schema(required = true)]
    pub estimated_extra_seconds_per_sample: Option<f64>,
    pub on_battery: bool,
    pub battery_note: String,
}

impl From<agent::AbTrialCostEstimate> for AbTrialCostEstimate {
    fn from(c: agent::AbTrialCostEstimate) -> Self {
        Self {
            requires_second_model_memory: c.requires_second_model_memory,
            combined_memory_gb: c.combined_memory_gb,
            available_model_memory_gb: c.available_model_memory_gb,
            estimated_extra_seconds_per_sample: c.estimated_extra_seconds_per_sample,
            on_battery: c.on_battery,
            battery_note: c.battery_note,
        }
    }
}

/// Active or recently ended A/B trial configuration and progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbTrial {
    pub trial_id: String,
    pub mode: AbTrialMode,
    pub baseline: AbVariantInfo,
    pub challenger: AbVariantInfo,
    pub varies: AbTrialVariation,
    pub sampling_percent: u8,
    #[schema(required = true)]
    pub max_samples: Option<u32>,
    #[schema(required = true)]
    pub ends_at: Option<String>,
    pub completed_samples: u32,
    pub active: bool,
    #[schema(required = true)]
    pub ended_reason: Option<AbTrialEndedReason>,
    pub started_at: String,
    #[schema(required = true)]
    pub ended_at: Option<String>,
    pub cost_estimate: AbTrialCostEstimate,
}

impl From<agent::AbTrialView> for AbTrial {
    fn from(v: agent::AbTrialView) -> Self {
        Self {
            trial_id: v.config.trial_id,
            mode: v.config.mode.into(),
            baseline: v.config.baseline.into(),
            challenger: v.config.challenger.into(),
            varies: v.varies.into(),
            sampling_percent: v.config.sampling_percent,
            max_samples: v.config.max_samples,
            ends_at: v.config.ends_at,
            completed_samples: v.config.completed_samples,
            active: v.config.active,
            ended_reason: v.config.ended_reason.map(Into::into),
            started_at: v.config.started_at,
            ended_at: v.config.ended_at,
            cost_estimate: v.cost_estimate.into(),
        }
    }
}

/// Response returned by `GET /api/v1/pair-writer/ab-trial` and
/// `PUT /api/v1/pair-writer/ab-trial`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterAbTrialResponse {
    #[schema(required = true)]
    pub trial: Option<AbTrial>,
    #[schema(required = true)]
    pub machine_memory_gb: Option<u32>,
    #[schema(required = true)]
    pub available_model_memory_gb: Option<f64>,
}

impl From<agent::PairWriterAbTrialSnapshot> for PairWriterAbTrialResponse {
    fn from(s: agent::PairWriterAbTrialSnapshot) -> Self {
        Self {
            trial: s.trial.map(Into::into),
            machine_memory_gb: s.machine_memory_gb,
            available_model_memory_gb: s.available_model_memory_gb,
        }
    }
}

/// Request body for `PUT /api/v1/pair-writer/ab-trial`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplacePairWriterAbTrialRequest {
    /// Execution mode to trial (`conversation`, `pauseReview`, or `review`). Defaults to `conversation`.
    #[serde(default)]
    #[schema(nullable = false)]
    pub mode: Option<AbTrialMode>,
    /// Challenger model tag (omit to keep the active mode's model for a prompt-only trial).
    #[serde(default)]
    #[schema(nullable = false)]
    pub challenger_model: Option<String>,
    /// Challenger prompt name for the chosen mode (omit to keep the active prompt for a model-only trial).
    #[serde(default)]
    #[schema(nullable = false)]
    pub challenger_prompt: Option<String>,
    /// Share of eligible turns or reviews sampled for blind comparison (1 to 100).
    pub sampling_percent: u8,
    /// Optional cap on sampled comparisons (1 to 50).
    #[serde(default)]
    #[schema(nullable = false)]
    pub max_samples: Option<u32>,
    /// Optional trial period in hours (1 to 168).
    #[serde(default)]
    #[schema(nullable = false)]
    pub duration_hours: Option<u32>,
    /// Optional explicit UTC RFC 3339 end timestamp.
    #[serde(default)]
    #[schema(nullable = false)]
    pub ends_at: Option<String>,
}

/// Zero-prose aggregate statistics for one `(model, promptName, promptDigest)` variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbVariantStatsView {
    pub mode: AbTrialMode,
    pub model: String,
    pub prompt_name: String,
    pub prompt_digest: String,
    pub prompt_version: String,
    pub wins: u64,
    pub losses: u64,
    pub ties: u64,
    pub samples: u64,
    #[schema(required = true)]
    pub win_rate: Option<f64>,
    #[schema(required = true)]
    pub mean_first_token_ms: Option<u64>,
    #[schema(required = true)]
    pub mean_total_ms: Option<u64>,
}

impl From<domain::AbVariantStats> for AbVariantStatsView {
    fn from(v: domain::AbVariantStats) -> Self {
        let win_rate = v.win_rate().map(round_four);
        let prompt_version = v.variant.prompt_version();
        Self {
            mode: v.mode.into(),
            model: v.variant.model,
            prompt_name: v.variant.prompt_name,
            prompt_digest: v.variant.prompt_digest,
            prompt_version,
            wins: v.wins,
            losses: v.losses,
            ties: v.ties,
            samples: v.samples,
            win_rate,
            mean_first_token_ms: v.first_token_ms.mean_ms(),
            mean_total_ms: v.total_ms.mean_ms(),
        }
    }
}

/// Zero-prose head-to-head aggregate statistics for one baseline vs challenger matchup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbMatchupStatsView {
    pub mode: AbTrialMode,
    pub varies: AbTrialVariation,
    pub baseline: AbVariantInfo,
    pub challenger: AbVariantInfo,
    pub baseline_wins: u64,
    pub challenger_wins: u64,
    pub ties: u64,
    pub samples: u64,
    #[schema(required = true)]
    pub baseline_win_rate: Option<f64>,
    #[schema(required = true)]
    pub challenger_win_rate: Option<f64>,
    #[schema(required = true)]
    pub baseline_mean_first_token_ms: Option<u64>,
    #[schema(required = true)]
    pub baseline_mean_total_ms: Option<u64>,
    #[schema(required = true)]
    pub challenger_mean_first_token_ms: Option<u64>,
    #[schema(required = true)]
    pub challenger_mean_total_ms: Option<u64>,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

impl From<domain::AbMatchupStats> for AbMatchupStatsView {
    fn from(m: domain::AbMatchupStats) -> Self {
        let varies = domain::AbTrialVariation::between(&m.baseline, &m.challenger)
            .unwrap_or(domain::AbTrialVariation::Prompt);
        let baseline_win_rate = m.baseline_win_rate().map(round_four);
        let challenger_win_rate = m.challenger_win_rate().map(round_four);
        Self {
            mode: m.mode.into(),
            varies: varies.into(),
            baseline: m.baseline.into(),
            challenger: m.challenger.into(),
            baseline_wins: m.baseline_wins,
            challenger_wins: m.challenger_wins,
            ties: m.ties,
            samples: m.samples,
            baseline_win_rate,
            challenger_win_rate,
            baseline_mean_first_token_ms: m.baseline_first_token_ms.mean_ms(),
            baseline_mean_total_ms: m.baseline_total_ms.mean_ms(),
            challenger_mean_first_token_ms: m.challenger_first_token_ms.mean_ms(),
            challenger_mean_total_ms: m.challenger_total_ms.mean_ms(),
            first_recorded_at: m.first_recorded_at,
            last_recorded_at: m.last_recorded_at,
        }
    }
}

/// Durable zero-prose implicit finding act/dismiss statistics per `(mode, agent, variant)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FindingOutcomeStatsView {
    pub mode: AbTrialMode,
    pub agent: crate::reviews::BackgroundAgent,
    pub agent_label: String,
    pub model: String,
    pub prompt_name: String,
    pub prompt_digest: String,
    pub prompt_version: String,
    pub acted: u64,
    pub dismissed: u64,
    pub total: u64,
    #[schema(required = true)]
    pub act_rate: Option<f64>,
    #[schema(required = true)]
    pub dismiss_rate: Option<f64>,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

impl From<domain::FindingOutcomeStats> for FindingOutcomeStatsView {
    fn from(f: domain::FindingOutcomeStats) -> Self {
        let total = f.total();
        let act_rate = f.act_rate().map(round_four);
        let dismiss_rate = f.dismiss_rate().map(round_four);
        let prompt_version = f.variant.prompt_version();
        Self {
            mode: f.mode.into(),
            agent: f.agent.into(),
            agent_label: f.agent.label().to_owned(),
            model: f.variant.model,
            prompt_name: f.variant.prompt_name,
            prompt_digest: f.variant.prompt_digest,
            prompt_version,
            acted: f.acted,
            dismissed: f.dismissed,
            total,
            act_rate,
            dismiss_rate,
            first_recorded_at: f.first_recorded_at,
            last_recorded_at: f.last_recorded_at,
        }
    }
}

/// Durable zero-prose implicit conversation suggestion outcomes per `(mode, variant)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionOutcomeStatsView {
    pub mode: AbTrialMode,
    pub model: String,
    pub prompt_name: String,
    pub prompt_digest: String,
    pub prompt_version: String,
    pub kept: u64,
    pub edited: u64,
    pub discarded: u64,
    pub total: u64,
    #[schema(required = true)]
    pub kept_rate: Option<f64>,
    #[schema(required = true)]
    pub edited_rate: Option<f64>,
    #[schema(required = true)]
    pub discarded_rate: Option<f64>,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

impl From<domain::SuggestionOutcomeStats> for SuggestionOutcomeStatsView {
    fn from(s: domain::SuggestionOutcomeStats) -> Self {
        let total = s.total();
        let kept_rate = s.kept_rate().map(round_four);
        let edited_rate = s.edited_rate().map(round_four);
        let discarded_rate = s.discarded_rate().map(round_four);
        let prompt_version = s.variant.prompt_version();
        Self {
            mode: s.mode.into(),
            model: s.variant.model,
            prompt_name: s.variant.prompt_name,
            prompt_digest: s.variant.prompt_digest,
            prompt_version,
            kept: s.kept,
            edited: s.edited,
            discarded: s.discarded,
            total,
            kept_rate,
            edited_rate,
            discarded_rate,
            first_recorded_at: s.first_recorded_at,
            last_recorded_at: s.last_recorded_at,
        }
    }
}

/// Zero-prose A/B and implicit outcome statistics returned by `GET /api/v1/pair-writer/ab-stats`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairWriterAbStatsResponse {
    pub total_samples: u64,
    pub variants: Vec<AbVariantStatsView>,
    pub matchups: Vec<AbMatchupStatsView>,
    pub finding_outcomes: Vec<FindingOutcomeStatsView>,
    pub suggestion_outcomes: Vec<SuggestionOutcomeStatsView>,
}

impl From<domain::AbStats> for PairWriterAbStatsResponse {
    fn from(stats: domain::AbStats) -> Self {
        let total_samples = stats.total_samples();
        Self {
            total_samples,
            variants: stats.variants.into_iter().map(Into::into).collect(),
            matchups: stats.matchups.into_iter().map(Into::into).collect(),
            finding_outcomes: stats.finding_outcomes.into_iter().map(Into::into).collect(),
            suggestion_outcomes: stats
                .suggestion_outcomes
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// Kind marker for `evals/` `report` ingestion of zero-prose real-use A/B stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum AbStatsExportKind {
    AbTrials,
}

/// Strictly zero-prose JSON export readable by `evals/`'s `report` command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AbStatsExport {
    pub kind: AbStatsExportKind,
    pub schema_version: u32,
    pub exported_at: String,
    pub total_samples: u64,
    pub variants: Vec<AbVariantStatsView>,
    pub matchups: Vec<AbMatchupStatsView>,
    pub finding_outcomes: Vec<FindingOutcomeStatsView>,
    pub suggestion_outcomes: Vec<SuggestionOutcomeStatsView>,
}

fn round_four(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

// --- Handlers ---

/// List available prompt templates (embedded plus `WRITER_PROMPTS_DIR`) with
/// their `<name>@<digest>` versions and active per-mode selections.
#[utoipa::path(
    get,
    path = "/pair-writer/prompts",
    operation_id = "listPairWriterPrompts",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Available prompt templates and active per-mode prompt selections.",
            body = PairWriterPromptsResponse
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn list_pair_writer_prompts(
    State(agent): State<Agent>,
) -> AxumJson<PairWriterPromptsResponse> {
    AxumJson(agent.prompts_snapshot().into())
}

/// Switch the active prompt template for one or more pair-writer modes at run
/// time, persisting the selection in workspace settings.
#[utoipa::path(
    put,
    path = "/pair-writer/prompts",
    operation_id = "replacePairWriterPrompts",
    tag = "pair-writer",
    request_body = ReplacePairWriterPromptsRequest,
    responses(
        (
            status = 200,
            description = "Updated per-mode prompt settings and prompt catalog.",
            body = PairWriterPromptsResponse
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        BodyProblems,
    )
)]
pub(crate) async fn replace_pair_writer_prompts(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Json(body): Json<ReplacePairWriterPromptsRequest>,
) -> Result<AxumJson<PairWriterPromptsResponse>, Problem> {
    let update = agent::PromptSettingsUpdate {
        conversation: body.conversation,
        pause_review: body.pause_review,
        review: body.review,
    };

    let normalized = agent
        .validate_prompt_update(&update)
        .map_err(|err| match err {
            agent::PromptUpdateError::EmptyUpdate => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: String::new(),
                    detail: "Specify at least one mode prompt to update.".to_owned(),
                }])
            }
            agent::PromptUpdateError::InvalidPromptName { mode } => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: mode.json_pointer().to_owned(),
                    detail: "Prompt name must be a non-empty identifier without whitespace."
                        .to_owned(),
                }])
            }
            agent::PromptUpdateError::PromptNotFound { mode } => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: mode.json_pointer().to_owned(),
                    detail: "The selected prompt is not in the prompt catalog.".to_owned(),
                }])
            }
            agent::PromptUpdateError::WrongMode { mode } => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: mode.json_pointer().to_owned(),
                    detail: "The selected prompt does not match this execution mode.".to_owned(),
                }])
            }
        })?;

    {
        let _guard = agent.lock_settings().await;
        let mut persisted = agent_store.get_settings().await?;
        agent
            .default_prompts()
            .apply_persisted_update(&mut persisted, &normalized);
        let active_models = agent.model_settings();
        let mut next_prompts = agent.prompt_settings();
        if let Some(ref conv) = normalized.conversation {
            next_prompts.conversation = conv.clone();
        }
        if let Some(ref pause) = normalized.pause_review {
            next_prompts.pause_review = pause.clone();
        }
        if let Some(ref rev) = normalized.review {
            next_prompts.review = rev.clone();
        }
        let next_prompt_view = agent.prompts_snapshot_for(&next_prompts).settings;
        let ended_trial = agent::end_ab_trial_if_baseline_changed(
            &mut persisted,
            &active_models,
            &next_prompt_view,
        );
        let updated_trial = persisted.active_ab_trial.clone();
        agent_store.replace_settings(persisted).await?;
        agent.apply_prompt_update(&normalized);
        if ended_trial {
            agent.set_ab_trial_config(updated_trial);
        }
    }

    Ok(AxumJson(agent.prompts_snapshot().into()))
}

/// Inspect the current opt-in Chat A/B trial configuration, progress, and
/// time/memory/battery cost estimate.
#[utoipa::path(
    get,
    path = "/pair-writer/ab-trial",
    operation_id = "getPairWriterAbTrial",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Current Chat A/B trial configuration and cost estimate.",
            body = PairWriterAbTrialResponse
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_pair_writer_ab_trial(
    State(agent): State<Agent>,
) -> AxumJson<PairWriterAbTrialResponse> {
    AxumJson(agent.ab_trial_snapshot().await.into())
}

/// Configure and start an opt-in blind Chat A/B trial varying the model, the
/// prompt, or both. Refuses two-model pairs that exceed host memory while
/// allowing same-model prompt-only trials.
#[utoipa::path(
    put,
    path = "/pair-writer/ab-trial",
    operation_id = "replacePairWriterAbTrial",
    tag = "pair-writer",
    request_body = ReplacePairWriterAbTrialRequest,
    responses(
        (
            status = 200,
            description = "Configured Chat A/B trial and cost estimate.",
            body = PairWriterAbTrialResponse
        ),
        (
            status = 503,
            description = "The model runtime is unconfigured or unreachable.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
        BodyProblems,
    )
)]
pub(crate) async fn replace_pair_writer_ab_trial(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
    Json(body): Json<ReplacePairWriterAbTrialRequest>,
) -> Result<AxumJson<PairWriterAbTrialResponse>, Problem> {
    let req = agent::AbTrialConfigureRequest {
        mode: body
            .mode
            .map(Into::into)
            .unwrap_or(domain::AbTrialMode::Conversation),
        challenger_model: body.challenger_model,
        challenger_prompt: body.challenger_prompt,
        sampling_percent: body.sampling_percent,
        max_samples: body.max_samples,
        duration_hours: body.duration_hours,
        ends_at: body.ends_at,
    };

    let trial = agent
        .validate_ab_trial_config(&req)
        .await
        .map_err(|err| match err {
            agent::AbTrialConfigureError::Unavailable { detail } => {
                Problem::new(ProblemCode::Unavailable, detail)
            }
            agent::AbTrialConfigureError::Validation { pointer, detail } => {
                Problem::validation_failed(vec![ProblemFieldError {
                    pointer: pointer.to_owned(),
                    detail,
                }])
            }
        })?;

    {
        let _guard = agent.lock_settings().await;
        let mut persisted = agent_store.get_settings().await?;
        persisted.active_ab_trial = Some(trial.clone());
        agent_store.replace_settings(persisted).await?;
        agent.set_ab_trial_config(Some(trial));
    }

    Ok(AxumJson(agent.ab_trial_snapshot().await.into()))
}

/// Stop the active Chat A/B trial so subsequent turns return to single-reply
/// mode while preserving accumulated zero-prose statistics.
#[utoipa::path(
    delete,
    path = "/pair-writer/ab-trial",
    operation_id = "deletePairWriterAbTrial",
    tag = "pair-writer",
    responses(
        (status = 204, description = "Stopped the active Chat A/B trial (idempotent)."),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn delete_pair_writer_ab_trial(
    State(agent): State<Agent>,
    State(agent_store): State<AgentStoreHandle>,
) -> Result<StatusCode, Problem> {
    let _guard = agent.lock_settings().await;
    let mut persisted = agent_store.get_settings().await?;
    if let Some(ref mut trial) = persisted.active_ab_trial
        && trial.active
    {
        trial.active = false;
        trial.ended_reason = Some(domain::AbTrialEndedReason::Stopped);
        trial.ended_at = Some(utc_rfc3339_now());
    }
    let updated_trial = persisted.active_ab_trial.clone();
    agent_store.replace_settings(persisted).await?;
    agent.set_ab_trial_config(updated_trial);
    Ok(StatusCode::NO_CONTENT)
}

/// Return accumulated zero-prose A/B statistics per `(model, prompt)` variant
/// and per head-to-head matchup.
#[utoipa::path(
    get,
    path = "/pair-writer/ab-stats",
    operation_id = "getPairWriterAbStats",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Zero-prose per-variant and head-to-head A/B trial statistics.",
            body = PairWriterAbStatsResponse
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn get_pair_writer_ab_stats(
    State(agent_store): State<AgentStoreHandle>,
) -> Result<AxumJson<PairWriterAbStatsResponse>, Problem> {
    let stats = agent_store.get_ab_stats().await?;
    Ok(AxumJson(stats.into()))
}

/// Export zero-prose A/B statistics in the JSON format read by `evals/`'s
/// `report` command beside synthetic evaluation runs.
#[utoipa::path(
    get,
    path = "/pair-writer/ab-stats/export",
    operation_id = "exportPairWriterAbStats",
    tag = "pair-writer",
    responses(
        (
            status = 200,
            description = "Zero-prose A/B statistics export readable by `evals/` `report`.",
            body = AbStatsExport
        ),
        (
            status = 500,
            description = "The service failed unexpectedly.",
            body = Problem,
            content_type = "application/problem+json"
        ),
    )
)]
pub(crate) async fn export_pair_writer_ab_stats(
    State(agent_store): State<AgentStoreHandle>,
) -> Result<AxumJson<AbStatsExport>, Problem> {
    let stats = agent_store.get_ab_stats().await?;
    let total_samples = stats.total_samples();
    Ok(AxumJson(AbStatsExport {
        kind: AbStatsExportKind::AbTrials,
        schema_version: 1,
        exported_at: utc_rfc3339_now(),
        total_samples,
        variants: stats.variants.into_iter().map(Into::into).collect(),
        matchups: stats.matchups.into_iter().map(Into::into).collect(),
        finding_outcomes: stats.finding_outcomes.into_iter().map(Into::into).collect(),
        suggestion_outcomes: stats
            .suggestion_outcomes
            .into_iter()
            .map(Into::into)
            .collect(),
    }))
}
