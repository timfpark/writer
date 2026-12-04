//! Per-mode model settings, ADR 0010 measured model catalog, and host memory
//! sizing without `unsafe` code (ADR 0010 and ADR 0013).

use std::sync::{Arc, OnceLock, RwLock};

use writer_domain::AgentSettings;

use crate::ollama::model_matches;
use crate::{AgentFuture, ModeReadiness, PairWriterIssue};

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

/// Active per-mode model choices held behind `Arc<RwLock<ModelSettings>>` in
/// [`crate::AgentCoordinator`] (ADR 0013).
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

/// Model metadata reported by a provider's model listing (for example Ollama
/// `/api/tags`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModel {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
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
/// `evals/results/2026-11-2{2,3,4}-*.json` (`gemma4-12b-q4`, `gemma4-26b-a4b-q4`,
/// `gemma4-31b-{mlx,q4,q8}`, `gpt-oss-120b`, `mistral-medium-3.5-q4`,
/// `muse-glimmer-30b-{bf16,mlx,q4,q4-dflash,q8,q8-dflash}`, `qwen3.5-{9b,122b-a10b}-q4`,
/// `qwen3.6-35b-a3b-q4`, and `qwen3.8-27b-{mlx,q4,q8}`). Update this table when
/// ADR 0010's Quality and speed measurements change.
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
///
/// This reproduces every tier in ADR 0010:
/// * 16 GB machine -> 9.6 GB budget (`qwen3.5:9b-q4_K_M` at 8.8 GB fits; 12B at 14.1 GB warns)
/// * 24 GB machine -> 14.4 GB budget (`gemma4:12b-it-q4_K_M` at 14.1 GB fits; 31B at 18.3 GB warns)
/// * 32 GB machine -> 20.0 GB budget (`gemma4:31b-mlx` alone at 18.3 GB fits; pair at 35.6 GB warns)
/// * 48 GB machine -> 36.0 GB budget (MLX pair at 35.6 GB fits)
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

/// One pulled model enriched with ADR 0010 measured data and machine fit.
#[derive(Debug, Clone, PartialEq)]
pub struct AvailableModelInfo {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
    pub measured: Option<MeasuredModelMetrics>,
    pub estimated_memory_gb: Option<f64>,
    pub exceeds_machine_memory: bool,
}

/// Current configuration, readiness, and memory warning for one mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeModelInfo {
    pub model: Option<String>,
    pub default_model: Option<String>,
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
    pub machine_memory_gb: Option<u32>,
    pub available_model_memory_gb: Option<f64>,
    pub settings: ModeSettingsView,
    pub combined_memory_warning: Option<String>,
    pub items: Vec<AvailableModelInfo>,
}

/// Failure when validating a runtime model switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelUpdateError {
    EmptyUpdate,
    InvalidModelName { mode: ModelMode },
    ModelNotPulled { mode: ModelMode, provider: String },
    Unavailable { detail: String },
}

/// Builds a [`PairWriterModelsSnapshot`] from current provider state,
/// configured models, pulled models, and detected machine memory.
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
    installed: Option<Vec<InstalledModel>>,
    machine_memory_gb: Option<u32>,
) -> PairWriterModelsSnapshot {
    let budget_gb = machine_memory_gb.map(available_model_memory_gb);
    let runtime_reachable = installed.is_some();

    let items: Vec<AvailableModelInfo> = installed
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            let measured = lookup_measured_model(&entry.name);
            let estimated = estimate_model_memory_gb(entry.size_bytes, measured);
            let exceeds = match (estimated, budget_gb) {
                (Some(need), Some(budget)) => need > budget,
                _ => false,
            };
            AvailableModelInfo {
                name: entry.name,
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

    let estimate_for_name = |model: &str| -> (Option<f64>, Option<u32>) {
        if let Some(found) = items.iter().find(|i| model_matches(&i.name, model)) {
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
            _ => false,
        };
        let memory_warning = match (active_model, machine_memory_gb, budget_gb) {
            (Some(model), Some(total_gb), Some(budget)) => {
                let (est, rec) = estimate_for_name(model);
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
        };
        ModeModelInfo {
            model: active_model.map(str::to_owned),
            default_model: default_model.map(str::to_owned),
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

    // Check combined memory footprint when multiple distinct models are configured
    // across modes (ADR 0010: two models loaded together need 48 GB+; 32 GB runs one model).
    let combined_memory_warning = match (machine_memory_gb, budget_gb) {
        (Some(total_gb), Some(budget)) => {
            let mut distinct: Vec<&str> = Vec::new();
            for model in [
                active.conversation.as_deref(),
                active.pause_review.as_deref(),
                active.review.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if !distinct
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
                    if let (Some(est), _) = estimate_for_name(model) {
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

/// Deterministic memory monitor for scripted mode and tests.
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

/// Reads host physical memory via `/usr/sbin/sysctl -n hw.memsize` on macOS or
/// `/proc/meminfo` on Linux with zero `unsafe` code, caching the result once.
#[derive(Debug, Default)]
pub struct OsMemoryMonitor {
    cached: OnceLock<Option<u32>>,
}

impl OsMemoryMonitor {
    pub fn new() -> Self {
        Self::default()
    }
}

impl HostMemoryMonitor for OsMemoryMonitor {
    fn total_memory_gb(&self) -> AgentFuture<'_, Option<u32>> {
        Box::pin(async move {
            if let Some(value) = self.cached.get() {
                return *value;
            }
            let detected = detect_os_memory_gb().await;
            let _ = self.cached.set(detected);
            detected
        })
    }
}

#[cfg(target_os = "macos")]
async fn detect_os_memory_gb() -> Option<u32> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    parse_bytes_to_gb(&text)
}

#[cfg(target_os = "linux")]
async fn detect_os_memory_gb() -> Option<u32> {
    tokio::task::spawn_blocking(|| {
        let content = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_proc_meminfo_gb(&content)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn detect_os_memory_gb() -> Option<u32> {
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_bytes_to_gb(raw: &str) -> Option<u32> {
    let bytes: u64 = raw.trim().parse().ok()?;
    if bytes == 0 {
        return None;
    }
    let gib = (bytes.saturating_add(536_870_912)) / 1_073_741_824;
    u32::try_from(gib.max(1)).ok()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_meminfo_gb(content: &str) -> Option<u32> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            if kb == 0 {
                return None;
            }
            let gib = (kb.saturating_add(524_288)) / 1_048_576;
            return u32::try_from(gib.max(1)).ok();
        }
    }
    None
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
        // 16 GB machine: qwen3.5:9b-q4_K_M (8.8 GB) fits, gemma4:12b (14.1 GB) exceeds.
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

        // 24 GB machine: gemma4:12b (14.1 GB) fits, gemma4:31b-mlx (18.3 GB) exceeds.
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

        // 32 GB machine: gemma4:31b-mlx alone (18.3 GB) fits, MLX pair (35.6 GB) exceeds.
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

        // 48 GB machine: MLX pair (35.6 GB) fits.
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
    fn memory_parsers_handle_macos_and_linux_outputs() {
        assert_eq!(parse_bytes_to_gb("137438953472\n"), Some(128));
        assert_eq!(parse_bytes_to_gb("17179869184"), Some(16));
        assert_eq!(parse_bytes_to_gb("0"), None);
        assert_eq!(parse_bytes_to_gb("invalid"), None);

        let meminfo = "MemTotal:       32891008 kB\nMemFree:        123456 kB\n";
        assert_eq!(parse_proc_meminfo_gb(meminfo), Some(31));
        assert_eq!(parse_proc_meminfo_gb("MemTotal: 16777216 kB\n"), Some(16));
        assert_eq!(parse_proc_meminfo_gb("MemFree: 100 kB\n"), None);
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
            },
            InstalledModel {
                name: "muse-glimmer:30b-mlx".to_owned(),
                size_bytes: None,
                family: None,
                parameter_size: None,
                quantization: None,
            },
        ];

        // On a 32 GB machine: each 30B MLX model fits alone, but both together trigger combined warning.
        let snap32 = build_models_snapshot(
            Some("ollama".to_owned()),
            &defaults,
            &defaults,
            ready_mode("gemma4:31b-mlx"),
            ready_mode("gemma4:31b-mlx"),
            ready_mode("muse-glimmer:30b-mlx"),
            None,
            None,
            Some(installed.clone()),
            Some(32),
        );
        assert!(snap32.settings.conversation.memory_warning.is_none());
        assert!(snap32.settings.review.memory_warning.is_none());
        assert!(snap32.combined_memory_warning.is_some());

        // On a 16 GB machine: each 30B MLX model warns individually too.
        let snap16 = build_models_snapshot(
            Some("ollama".to_owned()),
            &defaults,
            &defaults,
            ready_mode("gemma4:31b-mlx"),
            ready_mode("gemma4:31b-mlx"),
            ready_mode("muse-glimmer:30b-mlx"),
            None,
            None,
            Some(installed),
            Some(16),
        );
        assert!(snap16.settings.conversation.memory_warning.is_some());
        assert!(snap16.items[0].exceeds_machine_memory);
    }
}
