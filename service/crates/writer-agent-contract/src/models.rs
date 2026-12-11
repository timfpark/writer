//! Per-mode model settings, ADR 0010 measured model catalog, memory sizing
//! contracts, and deterministic [`FixedMemoryMonitor`] stub (ADR 0010 and ADR 0013).

use std::sync::{Arc, RwLock};

use writer_domain::{AgentSettings, ModelLocality};

use crate::{
    AgentFuture, CloudConsentSnapshot, ModeReadiness, PairWriterIssue, PairWriterRuntimes,
    model_matches,
};

/// Which pair-writer execution mode a model serves (ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelMode {
    Conversation,
    PauseReview,
    Review,
}

impl ModelMode {
    pub const ALL: [Self; 3] = [Self::Conversation, Self::PauseReview, Self::Review];

    pub const fn json_pointer(self) -> &'static str {
        match self {
            Self::Conversation => "/conversation",
            Self::PauseReview => "/pauseReview",
            Self::Review => "/review",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Conversation => "Conversation",
            Self::PauseReview => "Short-pause review",
            Self::Review => "Chapter review",
        }
    }
}

/// Active per-mode model choices held by the pair-writer coordinator (ADR 0013).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSettings {
    pub conversation: Option<String>,
    pub pause_review: Option<String>,
    pub review: Option<String>,
}

impl ModelSettings {
    pub fn for_mode(&self, mode: ModelMode) -> Option<&str> {
        match mode {
            ModelMode::Conversation => self.conversation.as_deref(),
            ModelMode::PauseReview => self.pause_review.as_deref(),
            ModelMode::Review => self.review.as_deref(),
        }
    }

    pub fn set_mode(&mut self, mode: ModelMode, model: Option<String>) {
        match mode {
            ModelMode::Conversation => self.conversation = model,
            ModelMode::PauseReview => self.pause_review = model,
            ModelMode::Review => self.review = model,
        }
    }

    /// Merges persisted [`AgentSettings`] overrides over startup defaults.
    pub fn with_persisted_overrides(&self, persisted: &AgentSettings) -> Self {
        let pick = |override_val: &Option<String>, default_val: &Option<String>| {
            if default_val.is_none() {
                return None;
            }
            override_val
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| default_val.clone())
        };
        Self {
            conversation: pick(&persisted.conversation_model, &self.conversation),
            pause_review: pick(&persisted.pause_review_model, &self.pause_review),
            review: pick(&persisted.review_model, &self.review),
        }
    }

    /// Updates persisted [`AgentSettings`] from a validated runtime model
    /// update, clearing a mode's override back to `None` whenever the writer
    /// chooses the startup default so future environment changes take effect.
    pub fn apply_persisted_update(
        &self,
        persisted: &mut AgentSettings,
        update: &ModelSettingsUpdate,
    ) {
        let override_value = |requested: &str, default: Option<&str>| -> Option<String> {
            let matches_default =
                default.is_some_and(|d| model_matches(requested, d) || model_matches(d, requested));
            if matches_default {
                None
            } else {
                Some(requested.to_owned())
            }
        };
        if let Some(ref model) = update.conversation {
            persisted.conversation_model = override_value(model, self.conversation.as_deref());
        }
        if let Some(ref model) = update.pause_review {
            persisted.pause_review_model = override_value(model, self.pause_review.as_deref());
        }
        if let Some(ref model) = update.review {
            persisted.review_model = override_value(model, self.review.as_deref());
        }
    }
}

/// Partial runtime update for one or more pair-writer modes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSettingsUpdate {
    pub conversation: Option<String>,
    pub pause_review: Option<String>,
    pub review: Option<String>,
}

impl ModelSettingsUpdate {
    pub fn is_empty(&self) -> bool {
        self.conversation.is_none() && self.pause_review.is_none() && self.review.is_none()
    }

    pub fn iter(&self) -> impl Iterator<Item = (ModelMode, &str)> {
        [
            self.conversation
                .as_deref()
                .map(|m| (ModelMode::Conversation, m)),
            self.pause_review
                .as_deref()
                .map(|m| (ModelMode::PauseReview, m)),
            self.review.as_deref().map(|m| (ModelMode::Review, m)),
        ]
        .into_iter()
        .flatten()
    }
}

/// Cost/quality tier of a cloud model exposed by the local proxy (ADR 0016 / ADR 0017).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloudModelTier {
    Inexpensive,
    Frontier,
}

impl CloudModelTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inexpensive => "inexpensive",
            Self::Frontier => "frontier",
        }
    }
}

/// Published per-1M-token USD pricing for a cloud model alias (ADR 0017).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CloudPricingInfo {
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
}

/// Static ADR 0017 metadata for a cloud alias aligned with `proxy/config.yaml`
/// and `evals/cloud-models.md` (item 43).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CloudModelCatalogEntry {
    pub alias: &'static str,
    pub provider: &'static str,
    pub tier: CloudModelTier,
    pub sku: &'static str,
    pub data_boundary: &'static str,
    pub pricing: CloudPricingInfo,
    pub recommended: bool,
    pub note: Option<&'static str>,
    pub ttft_seconds: Option<f64>,
    pub tokens_per_second: Option<u32>,
}

/// Canonical ADR 0017 cloud model catalog aligned with `proxy/config.yaml` and
/// item 43's measurements in `evals/cloud-models.md`.
pub const ADR_0017_CLOUD_MODELS: &[CloudModelCatalogEntry] = &[
    CloudModelCatalogEntry {
        alias: "foundry-gpt-6-luna",
        provider: "OpenAI",
        tier: CloudModelTier::Inexpensive,
        sku: "DataZoneStandard",
        data_boundary: "US Azure data zone (DataZoneStandard)",
        pricing: CloudPricingInfo {
            input_per_million_usd: 0.11,
            output_per_million_usd: 0.55,
        },
        recommended: true,
        note: Some(
            "Recommended inexpensive cloud choice; strong 8-chapter continuity, zero pause false alarms, and fast manuscript chat.",
        ),
        ttft_seconds: Some(3.16),
        tokens_per_second: Some(95),
    },
    CloudModelCatalogEntry {
        alias: "foundry-gpt-5.5",
        provider: "OpenAI",
        tier: CloudModelTier::Frontier,
        sku: "DataZoneStandard",
        data_boundary: "US Azure data zone (DataZoneStandard)",
        pricing: CloudPricingInfo {
            input_per_million_usd: 5.50,
            output_per_million_usd: 33.00,
        },
        recommended: true,
        note: Some(
            "Recommended frontier cloud ceiling; highest pause-review and continuity recall.",
        ),
        ttft_seconds: Some(0.81),
        tokens_per_second: Some(100),
    },
    CloudModelCatalogEntry {
        alias: "foundry-deepseek-v4.1-flash",
        provider: "DeepSeek",
        tier: CloudModelTier::Inexpensive,
        sku: "GlobalStandard",
        data_boundary: "Any Azure region (GlobalStandard)",
        pricing: CloudPricingInfo {
            input_per_million_usd: 0.375,
            output_per_million_usd: 1.50,
        },
        recommended: false,
        note: Some(
            "Not recommended on shared prompts: high continuity recall, but higher false-alarm rate; GlobalStandard may process in any Azure region.",
        ),
        ttft_seconds: Some(1.1),
        tokens_per_second: Some(110),
    },
    CloudModelCatalogEntry {
        alias: "foundry-gpt-5.4-nano",
        provider: "OpenAI",
        tier: CloudModelTier::Inexpensive,
        sku: "DataZoneStandard",
        data_boundary: "US Azure data zone (DataZoneStandard)",
        pricing: CloudPricingInfo {
            input_per_million_usd: 0.22,
            output_per_million_usd: 1.375,
        },
        recommended: false,
        note: Some(
            "Not recommended on shared prompts: very fast TTFT, but weak continuity recall and higher technical-nonfiction false alarms.",
        ),
        ttft_seconds: Some(0.71),
        tokens_per_second: Some(120),
    },
    CloudModelCatalogEntry {
        alias: "foundry-deepseek-v3.2",
        provider: "DeepSeek",
        tier: CloudModelTier::Inexpensive,
        sku: "GlobalStandard",
        data_boundary: "Any Azure region (GlobalStandard)",
        pricing: CloudPricingInfo {
            input_per_million_usd: 0.62,
            output_per_million_usd: 1.85,
        },
        recommended: false,
        note: Some(
            "Not recommended on shared prompts: lower conversation quote grounding and higher continuity false alarms; GlobalStandard may process in any Azure region.",
        ),
        ttft_seconds: Some(2.4),
        tokens_per_second: Some(60),
    },
    CloudModelCatalogEntry {
        alias: "foundry-deepseek-v4-pro",
        provider: "DeepSeek",
        tier: CloudModelTier::Frontier,
        sku: "DataZoneStandard",
        data_boundary: "US Azure data zone (DataZoneStandard)",
        pricing: CloudPricingInfo {
            input_per_million_usd: 1.925,
            output_per_million_usd: 3.828,
        },
        recommended: false,
        note: Some(
            "Not recommended on shared prompts: dropped manuscript review findings and trailed foundry-gpt-6-luna on continuity at higher cost.",
        ),
        ttft_seconds: Some(3.5),
        tokens_per_second: Some(70),
    },
];

/// Looks up ADR 0017 metadata for a cloud proxy alias.
pub fn lookup_cloud_model(alias: &str) -> Option<CloudModelCatalogEntry> {
    let trimmed = alias.trim();
    ADR_0017_CLOUD_MODELS
        .iter()
        .find(|entry| entry.alias == trimmed)
        .copied()
}

/// Builds an [`InstalledModel`] for a cloud proxy alias, enriching known
/// aliases from [`ADR_0017_CLOUD_MODELS`] and passing through unknown aliases
/// with conservative unknown-boundary disclosure (ADR 0017).
pub fn enrich_cloud_model(alias: &str) -> InstalledModel {
    let trimmed = alias.trim().to_owned();
    if let Some(meta) = lookup_cloud_model(&trimmed) {
        InstalledModel {
            name: trimmed,
            size_bytes: None,
            family: None,
            parameter_size: None,
            quantization: None,
            locality: ModelLocality::Cloud,
            provider: Some(meta.provider.to_owned()),
            tier: Some(meta.tier),
            sku: Some(meta.sku.to_owned()),
            data_boundary: Some(meta.data_boundary.to_owned()),
            pricing: Some(meta.pricing),
            recommended: meta.recommended,
            note: meta.note.map(str::to_owned),
        }
    } else {
        InstalledModel {
            name: trimmed,
            size_bytes: None,
            family: None,
            parameter_size: None,
            quantization: None,
            locality: ModelLocality::Cloud,
            provider: Some("proxy".to_owned()),
            tier: None,
            sku: None,
            data_boundary: Some(
                "Unknown data boundary / pricing (unrecognized proxy alias)".to_owned(),
            ),
            pricing: None,
            recommended: false,
            note: Some(
                "Unknown proxy alias: data boundary, pricing, and quality on Writer prompts are unverified."
                    .to_owned(),
            ),
        }
    }
}

/// Model metadata reported by a provider's model listing (for example Ollama
/// `/api/tags` or proxy `/v1/models`).
#[derive(Debug, Clone, PartialEq)]
pub struct InstalledModel {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
    pub locality: ModelLocality,
    pub provider: Option<String>,
    pub tier: Option<CloudModelTier>,
    pub sku: Option<String>,
    pub data_boundary: Option<String>,
    pub pricing: Option<CloudPricingInfo>,
    pub recommended: bool,
    pub note: Option<String>,
}

/// Measured memory and speed from ADR 0010's committed `evals/results/`
/// summaries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeasuredModelMetrics {
    /// Peak runner resident memory in GB (including manuscript context).
    pub peak_memory_gb: f64,
    /// Median time to first visible conversation token in seconds.
    pub ttft_seconds: Option<f64>,
    /// Median generation throughput in tokens per second.
    pub tokens_per_second: u32,
    /// Smallest machine memory tier in GB recommended by ADR 0010.
    pub recommended_machine_gb: u32,
}

/// Canonical ADR 0010 measurements compiled from `docs/adrs/0010-pair-writing-models.md`
/// ("Quality and speed") and the committed survey summaries under
/// `evals/results/2026-11-2{2,3,4}-*.json`. Update this table when ADR 0010's
/// Quality and speed measurements change.
const ADR_0010_MEASURED: &[(&str, MeasuredModelMetrics)] = &[
    (
        "gemma4:12b-it-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 14.1,
            ttft_seconds: Some(0.9),
            tokens_per_second: 71,
            recommended_machine_gb: 24,
        },
    ),
    (
        "gemma4:26b-a4b-it-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 21.1,
            ttft_seconds: Some(0.3),
            tokens_per_second: 103,
            recommended_machine_gb: 36,
        },
    ),
    (
        "gemma4:31b-mlx",
        MeasuredModelMetrics {
            peak_memory_gb: 18.3,
            ttft_seconds: Some(2.0),
            tokens_per_second: 38,
            recommended_machine_gb: 32,
        },
    ),
    (
        "gemma4:31b-it-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 31.1,
            ttft_seconds: Some(3.0),
            tokens_per_second: 22,
            recommended_machine_gb: 48,
        },
    ),
    (
        "gemma4:31b-it-q8_0",
        MeasuredModelMetrics {
            peak_memory_gb: 43.6,
            ttft_seconds: Some(3.0),
            tokens_per_second: 11,
            recommended_machine_gb: 64,
        },
    ),
    (
        "gpt-oss:120b",
        MeasuredModelMetrics {
            peak_memory_gb: 63.5,
            ttft_seconds: Some(0.6),
            tokens_per_second: 77,
            recommended_machine_gb: 96,
        },
    ),
    (
        "mistral-medium-3.5:128b-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 96.5,
            ttft_seconds: Some(1.3),
            tokens_per_second: 4,
            recommended_machine_gb: 128,
        },
    ),
    (
        "muse-glimmer:30b-bf16",
        MeasuredModelMetrics {
            peak_memory_gb: 54.9,
            ttft_seconds: Some(30.9),
            tokens_per_second: 9,
            recommended_machine_gb: 96,
        },
    ),
    (
        "muse-glimmer:30b-mlx",
        MeasuredModelMetrics {
            peak_memory_gb: 17.3,
            ttft_seconds: Some(7.5),
            tokens_per_second: 44,
            recommended_machine_gb: 32,
        },
    ),
    // ADR 0010 notes `muse-glimmer:30b-mlx` and `muse-glimmer:30b-nvfp4-dflash` are the same build.
    (
        "muse-glimmer:30b-nvfp4-dflash",
        MeasuredModelMetrics {
            peak_memory_gb: 17.3,
            ttft_seconds: Some(7.5),
            tokens_per_second: 44,
            recommended_machine_gb: 32,
        },
    ),
    (
        "muse-glimmer:30b-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 18.6,
            ttft_seconds: Some(17.0),
            tokens_per_second: 18,
            recommended_machine_gb: 32,
        },
    ),
    (
        "muse-glimmer:30b-q4_K_M-dflash",
        MeasuredModelMetrics {
            peak_memory_gb: 20.6,
            ttft_seconds: Some(14.0),
            tokens_per_second: 24,
            recommended_machine_gb: 36,
        },
    ),
    (
        "muse-glimmer:30b-q8_0",
        MeasuredModelMetrics {
            peak_memory_gb: 30.6,
            ttft_seconds: Some(21.4),
            tokens_per_second: 14,
            recommended_machine_gb: 48,
        },
    ),
    (
        "muse-glimmer:30b-q8_0-dflash",
        MeasuredModelMetrics {
            peak_memory_gb: 32.3,
            ttft_seconds: Some(14.2),
            tokens_per_second: 20,
            recommended_machine_gb: 48,
        },
    ),
    (
        "qwen3.5:122b-a10b-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 78.9,
            ttft_seconds: Some(1.4),
            tokens_per_second: 45,
            recommended_machine_gb: 96,
        },
    ),
    (
        "qwen3.5:9b-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 8.8,
            ttft_seconds: Some(0.6),
            tokens_per_second: 75,
            recommended_machine_gb: 16,
        },
    ),
    (
        "qwen3.6:35b-a3b-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 24.5,
            ttft_seconds: Some(0.3),
            tokens_per_second: 109,
            recommended_machine_gb: 48,
        },
    ),
    (
        "qwen3.8:27b-mlx",
        MeasuredModelMetrics {
            peak_memory_gb: 15.0,
            ttft_seconds: Some(15.1),
            tokens_per_second: 48,
            recommended_machine_gb: 32,
        },
    ),
    (
        "qwen3.8:27b-q4_K_M",
        MeasuredModelMetrics {
            peak_memory_gb: 22.5,
            ttft_seconds: Some(46.9),
            tokens_per_second: 18,
            recommended_machine_gb: 36,
        },
    ),
    (
        "qwen3.8:27b-q8_0",
        MeasuredModelMetrics {
            peak_memory_gb: 33.8,
            ttft_seconds: Some(77.6),
            tokens_per_second: 13,
            recommended_machine_gb: 48,
        },
    ),
];

/// Looks up ADR 0010 measured memory and speed for an Ollama model tag.
pub fn lookup_measured_model(name: &str) -> Option<MeasuredModelMetrics> {
    let trimmed = name.trim();
    ADR_0010_MEASURED
        .iter()
        .find(|(candidate, _)| {
            model_matches(trimmed, candidate) || model_matches(candidate, trimmed)
        })
        .map(|(_, metrics)| *metrics)
}

/// Computes the memory budget available for local models on a machine with
/// `machine_memory_gb` total memory, following ADR 0010's sizing rule:
/// reserve `min(12 GB, 40% of total RAM)` for the OS, browser, and Writer.
pub fn available_model_memory_gb(machine_memory_gb: u32) -> f64 {
    let total = f64::from(machine_memory_gb);
    let reserve = (total * 0.4).min(12.0);
    round_tenths((total - reserve).max(0.0))
}

/// Smallest standard machine memory tier (in GB) that comfortably holds a
/// model workload of `needed_gb` under ADR 0010's headroom rule.
pub fn recommended_machine_gb_for(needed_gb: f64) -> u32 {
    for tier in [16u32, 24, 32, 36, 48, 64, 96, 128, 192, 256, 512] {
        if needed_gb <= available_model_memory_gb(tier) {
            return tier;
        }
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        (needed_gb + 12.0).ceil() as u32
    }
}

/// Estimates a model's memory footprint in GB from ADR 0010's measured peak
/// memory, falling back to Ollama's reported on-disk `size_bytes`.
pub fn estimate_model_memory_gb(
    size_bytes: Option<u64>,
    measured: Option<MeasuredModelMetrics>,
) -> Option<f64> {
    if let Some(m) = measured {
        return Some(m.peak_memory_gb);
    }
    let bytes = size_bytes.filter(|&b| b > 0)?;
    #[expect(clippy::cast_precision_loss)]
    let gb = (bytes as f64) / 1_073_741_824.0;
    Some(round_tenths(gb))
}

fn round_tenths(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// One pulled or proxy-exposed model enriched with ADR 0010 / ADR 0017 metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct AvailableModelInfo {
    pub name: String,
    pub locality: ModelLocality,
    pub provider: Option<String>,
    pub tier: Option<CloudModelTier>,
    pub sku: Option<String>,
    pub data_boundary: Option<String>,
    pub pricing: Option<CloudPricingInfo>,
    pub recommended: bool,
    pub note: Option<String>,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
    pub measured: Option<MeasuredModelMetrics>,
    pub estimated_memory_gb: Option<f64>,
    pub exceeds_machine_memory: bool,
}

/// Current configuration, readiness, locality, and memory warning for one mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeModelInfo {
    pub model: Option<String>,
    pub default_model: Option<String>,
    pub locality: ModelLocality,
    pub provider: Option<String>,
    pub sku: Option<String>,
    pub customized: bool,
    pub ready: bool,
    pub issue: Option<PairWriterIssue>,
    pub detail: Option<String>,
    pub memory_warning: Option<String>,
}

/// All three modes' model settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeSettingsView {
    pub conversation: ModeModelInfo,
    pub pause_review: ModeModelInfo,
    pub review: ModeModelInfo,
}

/// Full snapshot returned by `GET /api/v1/pair-writer/models` and
/// `PUT /api/v1/pair-writer/models`.
#[derive(Debug, Clone, PartialEq)]
pub struct PairWriterModelsSnapshot {
    pub provider: Option<String>,
    pub runtime_reachable: bool,
    pub runtime_issue: Option<PairWriterIssue>,
    pub runtime_detail: Option<String>,
    pub runtimes: PairWriterRuntimes,
    pub cloud_consent: CloudConsentSnapshot,
    pub machine_memory_gb: Option<u32>,
    pub available_model_memory_gb: Option<f64>,
    pub settings: ModeSettingsView,
    pub combined_memory_warning: Option<String>,
    pub items: Vec<AvailableModelInfo>,
}

/// Failure when validating or persisting a runtime model switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelUpdateError {
    EmptyUpdate,
    ConsentRequired { detail: String },
    InvalidModelName { mode: ModelMode },
    ModelNotPulled { mode: ModelMode, provider: String },
    Unavailable { detail: String },
    Internal,
}

/// Builds a [`PairWriterModelsSnapshot`] from current provider state,
/// configured models, pulled/proxy models, independent runtime readiness,
/// cloud consent state, and detected machine memory.
#[expect(clippy::too_many_arguments)]
pub fn build_models_snapshot(
    provider: Option<String>,
    active: &ModelSettings,
    defaults: &ModelSettings,
    readiness_conversation: ModeReadiness,
    readiness_pause: ModeReadiness,
    readiness_review: ModeReadiness,
    runtime_issue: Option<PairWriterIssue>,
    runtime_detail: Option<String>,
    runtimes: PairWriterRuntimes,
    cloud_consent: CloudConsentSnapshot,
    installed: Option<Vec<InstalledModel>>,
    machine_memory_gb: Option<u32>,
) -> PairWriterModelsSnapshot {
    let budget_gb = machine_memory_gb.map(available_model_memory_gb);
    let runtime_reachable = installed.is_some();

    let items: Vec<AvailableModelInfo> = installed
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            let is_cloud = entry.locality == ModelLocality::Cloud;
            // Cloud models never attach local RAM estimates or warnings (ADR 0017).
            let (measured, estimated, exceeds) = if is_cloud {
                let cloud_measured = lookup_cloud_model(&entry.name).and_then(|meta| {
                    meta.tokens_per_second.map(|tps| MeasuredModelMetrics {
                        peak_memory_gb: 0.0,
                        ttft_seconds: meta.ttft_seconds,
                        tokens_per_second: tps,
                        recommended_machine_gb: 0,
                    })
                });
                (cloud_measured, None, false)
            } else {
                let measured = lookup_measured_model(&entry.name);
                let estimated = estimate_model_memory_gb(entry.size_bytes, measured);
                let exceeds = match (estimated, budget_gb) {
                    (Some(need), Some(budget)) => need > budget,
                    _ => false,
                };
                (measured, estimated, exceeds)
            };
            AvailableModelInfo {
                name: entry.name,
                locality: entry.locality,
                provider: entry.provider,
                tier: entry.tier,
                sku: entry.sku,
                data_boundary: entry.data_boundary,
                pricing: entry.pricing,
                recommended: entry.recommended,
                note: entry.note,
                size_bytes: entry.size_bytes,
                family: entry.family,
                parameter_size: entry.parameter_size,
                quantization: entry.quantization,
                measured,
                estimated_memory_gb: estimated,
                exceeds_machine_memory: exceeds,
            }
        })
        .collect();

    let estimate_for_local_name = |model: &str| -> (Option<f64>, Option<u32>) {
        if let Some(found) = items
            .iter()
            .find(|i| i.locality == ModelLocality::Local && model_matches(&i.name, model))
        {
            let rec = found
                .measured
                .map(|m| m.recommended_machine_gb)
                .or_else(|| found.estimated_memory_gb.map(recommended_machine_gb_for));
            return (found.estimated_memory_gb, rec);
        }
        let measured = lookup_measured_model(model);
        let est = measured.map(|m| m.peak_memory_gb);
        let rec = measured.map(|m| m.recommended_machine_gb);
        (est, rec)
    };

    let build_mode = |active_model: Option<&str>,
                      default_model: Option<&str>,
                      readiness: ModeReadiness|
     -> ModeModelInfo {
        let customized = match (active_model, default_model) {
            (Some(a), Some(d)) => !model_matches(a, d) && !model_matches(d, a),
            (Some(_), None) => true,
            _ => false,
        };
        let memory_warning = if readiness.locality == ModelLocality::Cloud {
            None
        } else {
            match (active_model, machine_memory_gb, budget_gb) {
                (Some(model), Some(total_gb), Some(budget)) => {
                    let (est, rec) = estimate_for_local_name(model);
                    match est {
                        Some(need) if need > budget => {
                            let tier = rec.unwrap_or_else(|| recommended_machine_gb_for(need));
                            Some(format!(
                                "{model} needs about {need:.1} GB (recommended for {tier} GB+ machines), which exceeds this {total_gb} GB machine's ~{budget:.1} GB model budget."
                            ))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        ModeModelInfo {
            model: active_model.map(str::to_owned),
            default_model: default_model.map(str::to_owned),
            locality: readiness.locality,
            provider: readiness.provider,
            sku: readiness.sku,
            customized,
            ready: readiness.ready,
            issue: readiness.issue,
            detail: readiness.detail,
            memory_warning,
        }
    };

    let conversation = build_mode(
        active.conversation.as_deref(),
        defaults.conversation.as_deref(),
        readiness_conversation,
    );
    let pause_review = build_mode(
        active.pause_review.as_deref(),
        defaults.pause_review.as_deref(),
        readiness_pause,
    );
    let review = build_mode(
        active.review.as_deref(),
        defaults.review.as_deref(),
        readiness_review,
    );

    let combined_memory_warning = match (machine_memory_gb, budget_gb) {
        (Some(total_gb), Some(budget)) => {
            let mut distinct: Vec<&str> = Vec::new();
            for mode_info in [&conversation, &pause_review, &review] {
                if mode_info.locality == ModelLocality::Cloud {
                    continue;
                }
                if let Some(model) = mode_info.model.as_deref()
                    && !distinct
                        .iter()
                        .any(|existing| model_matches(existing, model))
                {
                    distinct.push(model);
                }
            }
            if distinct.len() > 1 {
                let mut combined_gb = 0.0;
                let mut known_count = 0usize;
                for model in &distinct {
                    if let (Some(est), _) = estimate_for_local_name(model) {
                        combined_gb += est;
                        known_count += 1;
                    }
                }
                let combined_gb = round_tenths(combined_gb);
                if known_count > 1 && combined_gb > budget {
                    let tier = recommended_machine_gb_for(combined_gb);
                    Some(format!(
                        "Selected models together need about {combined_gb:.1} GB when loaded side by side (recommended for {tier} GB+ machines), exceeding this {total_gb} GB machine's ~{budget:.1} GB model budget. Choose one model for every mode to stay within memory."
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    };

    PairWriterModelsSnapshot {
        provider,
        runtime_reachable,
        runtime_issue,
        runtime_detail,
        runtimes,
        cloud_consent,
        machine_memory_gb,
        available_model_memory_gb: budget_gb,
        settings: ModeSettingsView {
            conversation,
            pause_review,
            review,
        },
        combined_memory_warning,
        items,
    }
}

/// Validates a model name submitted to `PUT /api/v1/pair-writer/models`.
pub fn normalize_requested_model(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Reads total host physical memory in GiB for ADR 0010's memory warnings.
pub trait HostMemoryMonitor: Send + Sync {
    fn total_memory_gb(&self) -> AgentFuture<'_, Option<u32>>;
}

/// Deterministic memory monitor for scripted mode and unit tests.
#[derive(Debug, Clone)]
pub struct FixedMemoryMonitor {
    memory_gb: Arc<RwLock<Option<u32>>>,
}

impl FixedMemoryMonitor {
    pub fn new(memory_gb: Option<u32>) -> Self {
        Self {
            memory_gb: Arc::new(RwLock::new(memory_gb)),
        }
    }

    pub fn set(&self, memory_gb: Option<u32>) {
        let mut guard = self
            .memory_gb
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = memory_gb;
    }
}

impl HostMemoryMonitor for FixedMemoryMonitor {
    fn total_memory_gb(&self) -> AgentFuture<'_, Option<u32>> {
        let gb = *self
            .memory_gb
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Box::pin(async move { gb })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adr_0010_measured_recommended_tiers_match_formula() {
        for (name, metrics) in ADR_0010_MEASURED {
            assert_eq!(
                metrics.recommended_machine_gb,
                recommended_machine_gb_for(metrics.peak_memory_gb),
                "recommended tier mismatch for {name}"
            );
        }
    }

    #[test]
    fn adr_0010_memory_tiers_match_budget_formula() {
        assert_eq!(available_model_memory_gb(16), 9.6);
        assert!(
            lookup_measured_model("qwen3.5:9b-q4_K_M")
                .unwrap()
                .peak_memory_gb
                <= 9.6
        );
        assert!(
            lookup_measured_model("gemma4:12b-it-q4_K_M")
                .unwrap()
                .peak_memory_gb
                > 9.6
        );

        assert_eq!(available_model_memory_gb(24), 14.4);
        assert!(
            lookup_measured_model("gemma4:12b-it-q4_K_M")
                .unwrap()
                .peak_memory_gb
                <= 14.4
        );
        assert!(
            lookup_measured_model("gemma4:31b-mlx")
                .unwrap()
                .peak_memory_gb
                > 14.4
        );

        assert_eq!(available_model_memory_gb(32), 20.0);
        assert!(
            lookup_measured_model("gemma4:31b-mlx")
                .unwrap()
                .peak_memory_gb
                <= 20.0
        );
        assert!(
            lookup_measured_model("gemma4:31b-mlx")
                .unwrap()
                .peak_memory_gb
                + lookup_measured_model("muse-glimmer:30b-mlx")
                    .unwrap()
                    .peak_memory_gb
                > 20.0
        );

        assert_eq!(available_model_memory_gb(48), 36.0);
        assert!(
            lookup_measured_model("gemma4:31b-mlx")
                .unwrap()
                .peak_memory_gb
                + lookup_measured_model("muse-glimmer:30b-mlx")
                    .unwrap()
                    .peak_memory_gb
                <= 36.0
        );
    }

    #[test]
    fn snapshot_warns_when_single_or_combined_models_exceed_memory() {
        let defaults = ModelSettings {
            conversation: Some("gemma4:31b-mlx".to_owned()),
            pause_review: Some("gemma4:31b-mlx".to_owned()),
            review: Some("muse-glimmer:30b-mlx".to_owned()),
        };
        let ready_mode = |m: &str| ModeReadiness {
            ready: true,
            model: Some(m.to_owned()),
            locality: ModelLocality::Local,
            provider: Some("ollama".to_owned()),
            sku: None,
            issue: None,
            detail: None,
        };
        let installed = vec![
            InstalledModel {
                name: "gemma4:31b-mlx".to_owned(),
                size_bytes: None,
                family: None,
                parameter_size: None,
                quantization: None,
                locality: ModelLocality::Local,
                provider: Some("ollama".to_owned()),
                tier: None,
                sku: None,
                data_boundary: None,
                pricing: None,
                recommended: false,
                note: None,
            },
            InstalledModel {
                name: "muse-glimmer:30b-mlx".to_owned(),
                size_bytes: None,
                family: None,
                parameter_size: None,
                quantization: None,
                locality: ModelLocality::Local,
                provider: Some("ollama".to_owned()),
                tier: None,
                sku: None,
                data_boundary: None,
                pricing: None,
                recommended: false,
                note: None,
            },
        ];

        let snap32 = build_models_snapshot(
            Some("ollama".to_owned()),
            &defaults,
            &defaults,
            ready_mode("gemma4:31b-mlx"),
            ready_mode("gemma4:31b-mlx"),
            ready_mode("muse-glimmer:30b-mlx"),
            None,
            None,
            PairWriterRuntimes::unconfigured(),
            CloudConsentSnapshot::ungranted(),
            Some(installed.clone()),
            Some(32),
        );
        assert!(snap32.settings.conversation.memory_warning.is_none());
        assert!(snap32.settings.review.memory_warning.is_none());
        assert!(snap32.combined_memory_warning.is_some());

        let snap16 = build_models_snapshot(
            Some("ollama".to_owned()),
            &defaults,
            &defaults,
            ready_mode("gemma4:31b-mlx"),
            ready_mode("gemma4:31b-mlx"),
            ready_mode("muse-glimmer:30b-mlx"),
            None,
            None,
            PairWriterRuntimes::unconfigured(),
            CloudConsentSnapshot::ungranted(),
            Some(installed),
            Some(16),
        );
        assert!(snap16.settings.conversation.memory_warning.is_some());
        assert!(snap16.items[0].exceeds_machine_memory);
    }

    #[test]
    fn cloud_models_never_emit_local_ram_warnings_and_unknown_aliases_fall_back_conservatively() {
        let luna = enrich_cloud_model("foundry-gpt-6-luna");
        assert_eq!(luna.locality, ModelLocality::Cloud);
        assert_eq!(luna.provider.as_deref(), Some("OpenAI"));
        assert_eq!(luna.sku.as_deref(), Some("DataZoneStandard"));
        assert!(luna.recommended);

        let unknown = enrich_cloud_model("foundry-custom-experimental");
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

        let active = ModelSettings {
            conversation: Some("foundry-gpt-6-luna".to_owned()),
            pause_review: Some("foundry-gpt-6-luna".to_owned()),
            review: Some("foundry-gpt-5.5".to_owned()),
        };
        let defaults = ModelSettings {
            conversation: Some("gemma4:31b-mlx".to_owned()),
            pause_review: Some("gemma4:31b-mlx".to_owned()),
            review: Some("muse-glimmer:30b-mlx".to_owned()),
        };
        let cloud_mode = |m: &str| ModeReadiness {
            ready: true,
            model: Some(m.to_owned()),
            locality: ModelLocality::Cloud,
            provider: Some("OpenAI".to_owned()),
            sku: Some("DataZoneStandard".to_owned()),
            issue: None,
            detail: None,
        };
        let snap8 = build_models_snapshot(
            Some("ollama".to_owned()),
            &active,
            &defaults,
            cloud_mode("foundry-gpt-6-luna"),
            cloud_mode("foundry-gpt-6-luna"),
            cloud_mode("foundry-gpt-5.5"),
            None,
            None,
            PairWriterRuntimes::unconfigured(),
            CloudConsentSnapshot::ungranted(),
            Some(vec![luna, enrich_cloud_model("foundry-gpt-5.5"), unknown]),
            Some(8),
        );
        assert!(snap8.settings.conversation.memory_warning.is_none());
        assert!(snap8.settings.review.memory_warning.is_none());
        assert!(snap8.combined_memory_warning.is_none());
        assert!(snap8.items.iter().all(|item| !item.exceeds_machine_memory));
        assert!(
            snap8
                .items
                .iter()
                .all(|item| item.estimated_memory_gb.is_none())
        );
    }
}
