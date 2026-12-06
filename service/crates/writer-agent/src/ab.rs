//! Opt-in blind Chat A/B trial configuration, host-memory checks, sampling,
//! randomization, and time/battery cost estimation.
//!
//! Nothing here stores or logs manuscript, prompt-body, or message text.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use writer_domain::{
    AbOutcome, AbTrialConfig, AbTrialEndedReason, AbTrialMode, AbTrialVariation, AbVariant,
    AgentSettings, BackgroundAgent, FindingCategory, FindingWithAudit, ItemId, Markdown,
    ReplyMetrics, ReviewedPassageHash, SnapshotId, ThreadId, Turn, TurnId, WhatItRead,
    format_utc_rfc3339, utc_rfc3339_now,
};

use crate::models::{
    InstalledModel, ModelSettings, available_model_memory_gb, estimate_model_memory_gb,
    lookup_measured_model, normalize_requested_model, recommended_machine_gb_for,
};
use crate::ollama::model_matches;
use crate::power::{PowerPolicyStatus, PowerSource};
use crate::prompt::{PromptMode, PromptRegistry, PromptSettingsView};

/// Maximum sample cap allowed on a single A/B trial so trials stay short.
pub const MAX_TRIAL_SAMPLES: u32 = 50;

/// Maximum duration in hours allowed on a single A/B trial (7 days).
pub const MAX_TRIAL_DURATION_HOURS: u32 = 168;

/// Which blind side-by-side slot a candidate occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbSlot {
    A,
    B,
}

/// The writer's blind preference on a sampled turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbChoice {
    A,
    B,
    Tie,
}

/// Request to configure and start an opt-in A/B trial for conversation or
/// background review (`pauseReview` or `review`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbTrialConfigureRequest {
    pub mode: AbTrialMode,
    pub challenger_model: Option<String>,
    pub challenger_prompt: Option<String>,
    pub sampling_percent: u8,
    pub max_samples: Option<u32>,
    pub duration_hours: Option<u32>,
    pub ends_at: Option<String>,
}

/// Validation failure when configuring an A/B trial.
#[derive(Debug, Clone, PartialEq)]
pub enum AbTrialConfigureError {
    Unavailable {
        detail: String,
    },
    Validation {
        pointer: &'static str,
        detail: String,
    },
}

/// Estimated time, memory, and battery impact of an A/B trial.
#[derive(Debug, Clone, PartialEq)]
pub struct AbTrialCostEstimate {
    pub requires_second_model_memory: bool,
    pub combined_memory_gb: Option<f64>,
    pub available_model_memory_gb: Option<f64>,
    pub estimated_extra_seconds_per_sample: Option<f64>,
    pub on_battery: bool,
    pub battery_note: String,
}

/// Configured A/B trial enriched with variation type and cost estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct AbTrialView {
    pub config: AbTrialConfig,
    pub varies: AbTrialVariation,
    pub cost_estimate: AbTrialCostEstimate,
}

/// Full snapshot returned by `GET /api/v1/pair-writer/ab-trial` and
/// `PUT /api/v1/pair-writer/ab-trial`.
#[derive(Debug, Clone, PartialEq)]
pub struct PairWriterAbTrialSnapshot {
    pub trial: Option<AbTrialView>,
    pub machine_memory_gb: Option<u32>,
    pub available_model_memory_gb: Option<f64>,
}

/// Blind candidate pair sent to the UI while awaiting the writer's choice.
/// Deliberately omits model names, prompt names, and prompt digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAbComparison {
    pub comparison_id: String,
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub reply_a: String,
    pub reply_b: String,
}

/// Server-side state for an awaiting blind comparison; never serialized to
/// statistics or exposed before choice.
#[derive(Debug, Clone)]
pub struct PendingAbComparisonRecord {
    pub comparison_id: String,
    pub trial_id: Option<String>,
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub slot_a_is_baseline: bool,
    pub baseline: AbVariant,
    pub challenger: AbVariant,
    pub reply_a: String,
    pub reply_b: String,
    pub pending_what_it_read: WhatItRead,
    pub what_it_read_a: WhatItRead,
    pub what_it_read_b: WhatItRead,
    pub prompt_digest_a: Option<String>,
    pub prompt_digest_b: Option<String>,
    pub metrics_a: Option<ReplyMetrics>,
    pub metrics_b: Option<ReplyMetrics>,
    pub document_snapshot_id: SnapshotId,
    pub draft_snapshot_id: SnapshotId,
}

impl PendingAbComparisonRecord {
    pub fn blind_view(&self) -> PendingAbComparison {
        PendingAbComparison {
            comparison_id: self.comparison_id.clone(),
            thread_id: self.thread_id.clone(),
            turn_id: self.turn_id.clone(),
            reply_a: self.reply_a.clone(),
            reply_b: self.reply_b.clone(),
        }
    }

    pub fn resolve_outcome(&self, choice: AbChoice) -> AbOutcome {
        match choice {
            AbChoice::Tie => AbOutcome::Tie,
            AbChoice::A => {
                if self.slot_a_is_baseline {
                    AbOutcome::Baseline
                } else {
                    AbOutcome::Challenger
                }
            }
            AbChoice::B => {
                if self.slot_a_is_baseline {
                    AbOutcome::Challenger
                } else {
                    AbOutcome::Baseline
                }
            }
        }
    }

    /// Picks the winning slot to commit into thread history: the chosen slot
    /// on A/B, or the baseline slot on a tie.
    pub fn winning_slot(&self, choice: AbChoice) -> AbSlot {
        match choice {
            AbChoice::A => AbSlot::A,
            AbChoice::B => AbSlot::B,
            AbChoice::Tie => {
                if self.slot_a_is_baseline {
                    AbSlot::A
                } else {
                    AbSlot::B
                }
            }
        }
    }
}

/// Result of recording a blind choice and committing the winning reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbChoiceResolution {
    pub turn: Turn,
    pub outcome: AbOutcome,
    pub trial_completed: bool,
    pub trial_active: bool,
}

/// One passage reference shown on a blind background-review finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlindReviewPassage {
    pub document_id: ItemId,
    pub quote: String,
}

/// One background-review finding presented blindly during an A/B comparison.
/// Deliberately omits model name, prompt name, prompt digest, and `WhatItRead`.
#[derive(Debug, Clone, PartialEq)]
pub struct BlindReviewFinding {
    pub agent: BackgroundAgent,
    pub category: FindingCategory,
    pub quote: String,
    pub note: String,
    pub passages: Vec<BlindReviewPassage>,
}

impl BlindReviewFinding {
    pub fn from_finding(finding: &writer_domain::Finding) -> Self {
        let quote = finding
            .passages
            .first()
            .map(|p| p.quote.clone())
            .unwrap_or_default();
        let passages = finding
            .passages
            .iter()
            .map(|p| BlindReviewPassage {
                document_id: p.document_id.clone(),
                quote: p.quote.clone(),
            })
            .collect();
        Self {
            agent: finding.agent,
            category: finding.category,
            quote,
            note: finding.note.clone(),
            passages,
        }
    }
}

/// Blind side-by-side finding sets awaiting writer choice on one document.
/// Deliberately omits model names, prompt names, and prompt digests.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingReviewAbComparison {
    pub comparison_id: String,
    pub document_id: ItemId,
    pub mode: AbTrialMode,
    pub findings_a: Vec<BlindReviewFinding>,
    pub findings_b: Vec<BlindReviewFinding>,
}

/// Server-side state for an awaiting blind background-review comparison; never
/// serialized to statistics or exposed before the writer picks A, B, or tie.
#[derive(Debug, Clone)]
pub struct PendingReviewAbComparisonRecord {
    pub comparison_id: String,
    pub trial_id: Option<String>,
    pub document_id: ItemId,
    pub mode: AbTrialMode,
    pub slot_a_is_baseline: bool,
    pub baseline: AbVariant,
    pub challenger: AbVariant,
    pub findings_a: Vec<FindingWithAudit>,
    pub findings_b: Vec<FindingWithAudit>,
    pub snapshots_a: Vec<Markdown>,
    pub snapshots_b: Vec<Markdown>,
    pub replaced_agents: Vec<BackgroundAgent>,
    pub replaced_passage_hashes: Option<Vec<String>>,
    pub active_passage_hashes: Option<Vec<String>>,
    /// Exact block-hash sequence of the document snapshot when this review ran,
    /// used to invalidate stale comparisons after edits or newer reviews.
    pub document_passage_hashes: Vec<String>,
    pub reviewed_hashes_a: Vec<ReviewedPassageHash>,
    pub reviewed_hashes_b: Vec<ReviewedPassageHash>,
    pub total_ms_a: Option<u64>,
    pub total_ms_b: Option<u64>,
}

impl PendingReviewAbComparisonRecord {
    pub fn blind_view(&self) -> PendingReviewAbComparison {
        PendingReviewAbComparison {
            comparison_id: self.comparison_id.clone(),
            document_id: self.document_id.clone(),
            mode: self.mode,
            findings_a: self
                .findings_a
                .iter()
                .map(|entry| BlindReviewFinding::from_finding(&entry.finding))
                .collect(),
            findings_b: self
                .findings_b
                .iter()
                .map(|entry| BlindReviewFinding::from_finding(&entry.finding))
                .collect(),
        }
    }

    pub fn resolve_outcome(&self, choice: AbChoice) -> AbOutcome {
        match choice {
            AbChoice::Tie => AbOutcome::Tie,
            AbChoice::A => {
                if self.slot_a_is_baseline {
                    AbOutcome::Baseline
                } else {
                    AbOutcome::Challenger
                }
            }
            AbChoice::B => {
                if self.slot_a_is_baseline {
                    AbOutcome::Challenger
                } else {
                    AbOutcome::Baseline
                }
            }
        }
    }

    /// Picks the winning finding set to activate in the document: the chosen
    /// slot on A/B, or the baseline slot on a tie.
    pub fn winning_slot(&self, choice: AbChoice) -> AbSlot {
        match choice {
            AbChoice::A => AbSlot::A,
            AbChoice::B => AbSlot::B,
            AbChoice::Tie => {
                if self.slot_a_is_baseline {
                    AbSlot::A
                } else {
                    AbSlot::B
                }
            }
        }
    }
}

/// Whether an eligible conversation turn or background review should sample an
/// A/B comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleDecision {
    Sample,
    Skip,
    Expired(AbTrialEndedReason),
}

/// If `persisted.active_ab_trial` is active and its baseline no longer matches
/// the active `(model, prompt_name, prompt_digest)` for `trial.mode`, ends the
/// trial with [`AbTrialEndedReason::BaselineChanged`] and returns `true`.
pub fn end_ab_trial_if_baseline_changed(
    persisted: &mut AgentSettings,
    active_models: &ModelSettings,
    active_prompts: &PromptSettingsView,
) -> bool {
    let Some(ref mut trial) = persisted.active_ab_trial else {
        return false;
    };
    if !trial.active {
        return false;
    }
    let (active_model, active_prompt) = match trial.mode {
        AbTrialMode::Conversation => (
            active_models.conversation.as_deref(),
            &active_prompts.conversation,
        ),
        AbTrialMode::PauseReview => (
            active_models.pause_review.as_deref(),
            &active_prompts.pause_review,
        ),
        AbTrialMode::Review => (active_models.review.as_deref(), &active_prompts.review),
    };
    let model_same = active_model.is_some_and(|active| {
        model_matches(active, &trial.baseline.model) || model_matches(&trial.baseline.model, active)
    });
    let prompt_same = trial.baseline.prompt_name == active_prompt.prompt
        && trial.baseline.prompt_digest == active_prompt.digest;
    if model_same && prompt_same {
        return false;
    }
    trial.active = false;
    trial.ended_reason = Some(AbTrialEndedReason::BaselineChanged);
    trial.ended_at = Some(utc_rfc3339_now());
    true
}

/// Evaluates whether `trial` is still active and whether the current turn is
/// sampled under `sampling_percent`.
pub fn evaluate_trial_sampling(trial: &AbTrialConfig, now: &str) -> SampleDecision {
    if !trial.active {
        return SampleDecision::Skip;
    }
    if trial
        .max_samples
        .is_some_and(|max| trial.completed_samples >= max)
    {
        return SampleDecision::Expired(AbTrialEndedReason::CountReached);
    }
    if trial.ends_at.as_deref().is_some_and(|ends| now >= ends) {
        return SampleDecision::Expired(AbTrialEndedReason::PeriodEnded);
    }
    if trial.sampling_percent >= 100 {
        return SampleDecision::Sample;
    }
    if trial.sampling_percent == 0 {
        return SampleDecision::Skip;
    }
    if random_percent() < trial.sampling_percent {
        SampleDecision::Sample
    } else {
        SampleDecision::Skip
    }
}

/// Validates and builds a new [`AbTrialConfig`] against the active baseline,
/// pulled models, prompt registry, and host memory budget.
#[allow(clippy::too_many_arguments)]
pub fn validate_and_build_ab_trial(
    request: &AbTrialConfigureRequest,
    baseline_model: Option<&str>,
    baseline_prompt_name: &str,
    provider_name: Option<&str>,
    installed: &[InstalledModel],
    prompts: &PromptRegistry,
    machine_memory_gb: Option<u32>,
) -> Result<AbTrialConfig, AbTrialConfigureError> {
    let mode_label = match request.mode {
        AbTrialMode::Conversation => "conversation",
        AbTrialMode::PauseReview => "short-pause review",
        AbTrialMode::Review => "chapter review",
    };
    let expected_prompt_mode = match request.mode {
        AbTrialMode::Conversation => PromptMode::Conversation,
        AbTrialMode::PauseReview => PromptMode::PauseReview,
        AbTrialMode::Review => PromptMode::Review,
    };

    let Some(base_model) = baseline_model.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(AbTrialConfigureError::Unavailable {
            detail: format!("Configure a {mode_label} model before starting an A/B trial."),
        });
    };

    if !(1..=100).contains(&request.sampling_percent) {
        return Err(AbTrialConfigureError::Validation {
            pointer: "/samplingPercent",
            detail: "Sampling share must be between 1 and 100 percent.".to_owned(),
        });
    }

    if let Some(max) = request.max_samples
        && !(1..=MAX_TRIAL_SAMPLES).contains(&max)
    {
        return Err(AbTrialConfigureError::Validation {
            pointer: "/maxSamples",
            detail: format!("Trial sample count must be between 1 and {MAX_TRIAL_SAMPLES}."),
        });
    }

    if let Some(hours) = request.duration_hours
        && !(1..=MAX_TRIAL_DURATION_HOURS).contains(&hours)
    {
        return Err(AbTrialConfigureError::Validation {
            pointer: "/durationHours",
            detail: format!("Trial period must be between 1 and {MAX_TRIAL_DURATION_HOURS} hours."),
        });
    }

    if request.duration_hours.is_some() && request.ends_at.is_some() {
        return Err(AbTrialConfigureError::Validation {
            pointer: "/endsAt",
            detail: "Specify either durationHours or endsAt, not both.".to_owned(),
        });
    }

    if request.max_samples.is_none()
        && request.duration_hours.is_none()
        && request.ends_at.is_none()
    {
        return Err(AbTrialConfigureError::Validation {
            pointer: "/maxSamples",
            detail: "Keep trials short by setting a sample count or a trial period.".to_owned(),
        });
    }

    let now = utc_rfc3339_now();
    let ends_at = if let Some(hours) = request.duration_hours {
        Some(utc_rfc3339_after_secs(u64::from(hours) * 3_600))
    } else if let Some(ref raw_end) = request.ends_at {
        let trimmed = raw_end.trim();
        let Some(normalized) = normalize_rfc3339_utc(trimmed) else {
            return Err(AbTrialConfigureError::Validation {
                pointer: "/endsAt",
                detail: "Trial end time must be a valid UTC RFC 3339 timestamp.".to_owned(),
            });
        };
        if normalized.as_str() <= now.as_str() {
            return Err(AbTrialConfigureError::Validation {
                pointer: "/endsAt",
                detail: "Trial end time must be in the future.".to_owned(),
            });
        }
        Some(normalized)
    } else {
        None
    };

    let challenger_model = match request.challenger_model.as_deref() {
        Some(raw) => {
            let Some(clean) = normalize_requested_model(raw) else {
                return Err(AbTrialConfigureError::Validation {
                    pointer: "/challengerModel",
                    detail: "Model name must be a non-empty tag without whitespace.".to_owned(),
                });
            };
            if !installed
                .iter()
                .any(|entry| model_matches(&entry.name, &clean))
            {
                let detail = if provider_name == Some("ollama") {
                    "The challenger model is not pulled in Ollama. Pull it with `ollama pull` first."
                        .to_owned()
                } else {
                    "The challenger model is not available in the active provider.".to_owned()
                };
                return Err(AbTrialConfigureError::Validation {
                    pointer: "/challengerModel",
                    detail,
                });
            }
            clean
        }
        None => base_model.to_owned(),
    };

    let base_prompt_tpl = match request.mode {
        AbTrialMode::Conversation => prompts.resolve_conversation(baseline_prompt_name),
        AbTrialMode::PauseReview => prompts.resolve_pause_review(baseline_prompt_name),
        AbTrialMode::Review => prompts.resolve_continuity(baseline_prompt_name),
    };
    let challenger_prompt_tpl = match request.challenger_prompt.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(AbTrialConfigureError::Validation {
                    pointer: "/challengerPrompt",
                    detail: "Prompt name must not be empty.".to_owned(),
                });
            }
            let Some(entry) = prompts.get(trimmed) else {
                return Err(AbTrialConfigureError::Validation {
                    pointer: "/challengerPrompt",
                    detail: "The selected challenger prompt is not in the prompt catalog."
                        .to_owned(),
                });
            };
            if entry.mode != expected_prompt_mode {
                return Err(AbTrialConfigureError::Validation {
                    pointer: "/challengerPrompt",
                    detail: format!(
                        "A {mode_label} A/B trial requires a {mode_label} prompt template."
                    ),
                });
            }
            &entry.template
        }
        None => base_prompt_tpl,
    };

    let same_model = model_matches(base_model, &challenger_model)
        || model_matches(&challenger_model, base_model);
    let same_prompt = base_prompt_tpl.name == challenger_prompt_tpl.name
        && base_prompt_tpl.digest == challenger_prompt_tpl.digest;

    if same_model && same_prompt {
        return Err(AbTrialConfigureError::Validation {
            pointer: "",
            detail: "Choose a different challenger model, a different challenger prompt, or both."
                .to_owned(),
        });
    }

    // Two-model trials must fit in host memory together; prompt-only trials on
    // the same resident model never require memory for a second model.
    if !same_model && let Some(total_gb) = machine_memory_gb {
        let budget_gb = available_model_memory_gb(total_gb);
        let base_gb = estimate_model_gb_from_catalog(base_model, installed);
        let chal_gb = estimate_model_gb_from_catalog(&challenger_model, installed);
        match (base_gb, chal_gb) {
            (Some(b), Some(c)) => {
                let combined_gb = round_tenths(b + c);
                if combined_gb > budget_gb {
                    let tier = recommended_machine_gb_for(combined_gb);
                    return Err(AbTrialConfigureError::Validation {
                        pointer: "/challengerModel",
                        detail: format!(
                            "{base_model} and {challenger_model} together need about {combined_gb:.1} GB (recommended for {tier} GB+ machines), exceeding this {total_gb} GB machine's ~{budget_gb:.1} GB model budget. Run a prompt-only trial on the same model or pick a smaller pair."
                        ),
                    });
                }
            }
            _ if provider_name == Some("ollama") => {
                return Err(AbTrialConfigureError::Validation {
                    pointer: "/challengerModel",
                    detail: format!(
                        "Could not verify combined memory for {base_model} and {challenger_model} because model size metadata is unavailable. Run a prompt-only trial on the same model or pick models with reported sizes."
                    ),
                });
            }
            _ => {}
        }
    }

    let baseline = AbVariant {
        model: base_model.to_owned(),
        prompt_name: base_prompt_tpl.name.clone(),
        prompt_digest: base_prompt_tpl.digest.clone(),
    };
    let challenger = AbVariant {
        model: if same_model {
            base_model.to_owned()
        } else {
            challenger_model
        },
        prompt_name: challenger_prompt_tpl.name.clone(),
        prompt_digest: challenger_prompt_tpl.digest.clone(),
    };

    Ok(AbTrialConfig {
        trial_id: random_uuid_v4(),
        mode: request.mode,
        baseline,
        challenger,
        sampling_percent: request.sampling_percent,
        max_samples: request.max_samples,
        ends_at,
        completed_samples: 0,
        active: true,
        ended_reason: None,
        started_at: now,
        ended_at: None,
    })
}

/// Computes time, memory, and battery cost estimates for a configured A/B trial.
pub fn build_trial_cost_estimate(
    trial: &AbTrialConfig,
    installed: &[InstalledModel],
    machine_memory_gb: Option<u32>,
    power: PowerPolicyStatus,
) -> AbTrialCostEstimate {
    let same_model = model_matches(&trial.baseline.model, &trial.challenger.model)
        || model_matches(&trial.challenger.model, &trial.baseline.model);
    let available_gb = machine_memory_gb.map(available_model_memory_gb);

    let combined_memory_gb = if same_model {
        estimate_model_gb_from_catalog(&trial.baseline.model, installed)
    } else {
        match (
            estimate_model_gb_from_catalog(&trial.baseline.model, installed),
            estimate_model_gb_from_catalog(&trial.challenger.model, installed),
        ) {
            (Some(b), Some(c)) => Some(round_tenths(b + c)),
            _ => None,
        }
    };

    // Estimate extra time for the second sequential pass.
    let estimated_extra_seconds_per_sample =
        lookup_measured_model(&trial.challenger.model).map(|m| {
            let (default_ttft, est_tokens, fallback_gen) = match trial.mode {
                AbTrialMode::Conversation => (2.0, 200.0, 6.0),
                AbTrialMode::PauseReview => (2.0, 160.0, 5.0),
                AbTrialMode::Review => (2.5, 350.0, 10.0),
            };
            let ttft = m.ttft_seconds.unwrap_or(default_ttft);
            let generation_secs = if m.tokens_per_second > 0 {
                est_tokens / f64::from(m.tokens_per_second)
            } else {
                fallback_gen
            };
            round_tenths(ttft + generation_secs)
        });

    let unit_noun = match trial.mode {
        AbTrialMode::Conversation => "chat turn",
        AbTrialMode::PauseReview => "short-pause review",
        AbTrialMode::Review => "chapter review",
    };
    let on_battery = power.source == PowerSource::Battery;
    let memory_unverified = !same_model && (available_gb.is_none() || combined_memory_gb.is_none());
    let mut battery_note = if on_battery {
        if same_model {
            format!(
                "On battery: each sampled {unit_noun} runs two sequential passes on the active model, roughly doubling GPU time and battery draw."
            )
        } else {
            format!(
                "On battery: each sampled {unit_noun} runs two different models sequentially, increasing GPU load, memory pressure, and battery draw."
            )
        }
    } else if same_model {
        format!(
            "Prompt-only trial reuses the active model in memory; each sampled {unit_noun} adds one sequential pass."
        )
    } else {
        format!(
            "Two-model trial keeps both models in memory and runs both passes sequentially on each sampled {unit_noun}."
        )
    };
    if memory_unverified {
        battery_note.push_str(
            " Host memory or model size was unavailable, so the two-model memory fit check was skipped.",
        );
    }

    AbTrialCostEstimate {
        requires_second_model_memory: !same_model,
        combined_memory_gb,
        available_model_memory_gb: available_gb,
        estimated_extra_seconds_per_sample,
        on_battery,
        battery_note,
    }
}

pub fn build_trial_view(
    trial: AbTrialConfig,
    installed: &[InstalledModel],
    machine_memory_gb: Option<u32>,
    power: PowerPolicyStatus,
) -> AbTrialView {
    let varies = AbTrialVariation::between(&trial.baseline, &trial.challenger)
        .unwrap_or(AbTrialVariation::Prompt);
    let cost_estimate = build_trial_cost_estimate(&trial, installed, machine_memory_gb, power);
    AbTrialView {
        config: trial,
        varies,
        cost_estimate,
    }
}

fn estimate_model_gb_from_catalog(model: &str, installed: &[InstalledModel]) -> Option<f64> {
    if let Some(found) = installed.iter().find(|i| model_matches(&i.name, model)) {
        let measured = lookup_measured_model(&found.name);
        return estimate_model_memory_gb(found.size_bytes, measured);
    }
    lookup_measured_model(model).map(|m| m.peak_memory_gb)
}

fn round_tenths(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn utc_rfc3339_after_secs(delta_secs: u64) -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc_rfc3339(
        duration.as_secs().saturating_add(delta_secs),
        duration.subsec_nanos(),
    )
}

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Validates a UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac]Z`) and
/// normalizes it to fixed 6-digit microsecond precision matching
/// `format_utc_rfc3339` so lexicographical comparisons match chronological order.
fn normalize_rfc3339_utc(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() < 20 || !raw.ends_with('Z') {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    if !digits(0..4)
        || bytes[4] != b'-'
        || !digits(5..7)
        || bytes[7] != b'-'
        || !digits(8..10)
        || bytes[10] != b'T'
        || !digits(11..13)
        || bytes[13] != b':'
        || !digits(14..16)
        || bytes[16] != b':'
        || !digits(17..19)
    {
        return None;
    }
    let year: u32 = raw[0..4].parse().ok()?;
    let month: u32 = raw[5..7].parse().ok()?;
    let day: u32 = raw[8..10].parse().ok()?;
    let hour: u32 = raw[11..13].parse().ok()?;
    let minute: u32 = raw[14..16].parse().ok()?;
    let second: u32 = raw[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let frac = &raw[19..raw.len() - 1];
    let micros = if frac.is_empty() {
        "000000".to_owned()
    } else {
        let rest = frac.strip_prefix('.')?;
        if rest.is_empty() || rest.len() > 9 || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut padded = rest.chars().take(6).collect::<String>();
        while padded.len() < 6 {
            padded.push('0');
        }
        padded
    };

    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{micros}Z"
    ))
}

static RNG_COUNTER: AtomicU64 = AtomicU64::new(1);

fn random_bytes_16() -> [u8; 16] {
    let mut hasher = Sha256::new();
    let seq = RNG_COUNTER.fetch_add(1, Ordering::Relaxed);
    hasher.update(seq.to_le_bytes());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    hasher.update(now.as_nanos().to_le_bytes());
    let rs = RandomState::new();
    let mut h = rs.build_hasher();
    h.write_u64(seq);
    hasher.update(h.finish().to_le_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Uniform random coin flip used to blind-assign baseline vs challenger to A/B.
pub fn random_bool() -> bool {
    (random_bytes_16()[0] & 1) == 0
}

/// Uniform random integer in `0..100` for trial sampling share.
pub fn random_percent() -> u8 {
    let bytes = random_bytes_16();
    let value = u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes"));
    (value % 100) as u8
}

/// Generates a lowercase hyphenated RFC 4122 v4 UUID without extra crates.
pub fn random_uuid_v4() -> String {
    let mut bytes = random_bytes_16();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed_pair() -> Vec<InstalledModel> {
        vec![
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
            InstalledModel {
                name: "qwen3.5:9b-q4_K_M".to_owned(),
                size_bytes: None,
                family: None,
                parameter_size: None,
                quantization: None,
            },
        ]
    }

    #[test]
    fn refuses_two_model_trial_exceeding_host_memory_but_allows_prompt_only_on_same_model() {
        let prompts = PromptRegistry::embedded();
        let installed = installed_pair();

        // 32 GB machine -> 20.0 GB budget.
        // gemma4:31b-mlx (18.3 GB) + muse-glimmer:30b-mlx (17.3 GB) = 35.6 GB > 20.0 GB -> refused!
        let two_model_req = AbTrialConfigureRequest {
            mode: AbTrialMode::Conversation,
            challenger_model: Some("muse-glimmer:30b-mlx".to_owned()),
            challenger_prompt: None,
            sampling_percent: 100,
            max_samples: Some(5),
            duration_hours: None,
            ends_at: None,
        };
        let err = validate_and_build_ab_trial(
            &two_model_req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            Some(32),
        )
        .unwrap_err();
        match err {
            AbTrialConfigureError::Validation { pointer, detail } => {
                assert_eq!(pointer, "/challengerModel");
                assert!(detail.contains("35.6 GB"));
                assert!(detail.contains("20.0 GB"));
            }
            other => panic!("unexpected error: {other:?}"),
        }

        // Same 32 GB machine, prompt-only trial on gemma4:31b-mlx (18.3 GB <= 20.0 GB) -> allowed!
        let prompt_only_req = AbTrialConfigureRequest {
            mode: AbTrialMode::Conversation,
            challenger_model: Some("gemma4:31b-mlx".to_owned()),
            challenger_prompt: Some("conversation-concise".to_owned()),
            sampling_percent: 100,
            max_samples: Some(5),
            duration_hours: None,
            ends_at: None,
        };
        let config = validate_and_build_ab_trial(
            &prompt_only_req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            Some(32),
        )
        .expect("prompt-only trial should not require memory for a second model");
        assert_eq!(
            AbTrialVariation::between(&config.baseline, &config.challenger),
            Some(AbTrialVariation::Prompt)
        );

        // 48 GB machine (36.0 GB budget): gemma4:31b-mlx + muse-glimmer:30b-mlx (35.6 GB) fits!
        let fitted = validate_and_build_ab_trial(
            &two_model_req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            Some(48),
        )
        .expect("48 GB machine fits 35.6 GB pair");
        assert_eq!(
            AbTrialVariation::between(&fitted.baseline, &fitted.challenger),
            Some(AbTrialVariation::Model)
        );
    }

    #[test]
    fn sampling_stops_when_count_or_period_ends() {
        let prompts = PromptRegistry::embedded();
        let installed = installed_pair();
        let req = AbTrialConfigureRequest {
            mode: AbTrialMode::Conversation,
            challenger_model: None,
            challenger_prompt: Some("conversation-sharp".to_owned()),
            sampling_percent: 100,
            max_samples: Some(2),
            duration_hours: None,
            ends_at: Some("2099-12-06T00:00:00Z".to_owned()),
        };
        let mut config = validate_and_build_ab_trial(
            &req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            Some(32),
        )
        .unwrap();
        // endsAt is normalized to 6-digit microsecond precision for exact lexical comparison.
        assert_eq!(
            config.ends_at.as_deref(),
            Some("2099-12-06T00:00:00.000000Z")
        );
        assert_eq!(
            evaluate_trial_sampling(&config, "2099-12-05T12:00:00.000000Z"),
            SampleDecision::Sample
        );
        // Sub-second past period end expires immediately without lexical skew.
        assert_eq!(
            evaluate_trial_sampling(&config, "2099-12-06T00:00:00.000001Z"),
            SampleDecision::Expired(AbTrialEndedReason::PeriodEnded)
        );
        // Count reached -> Expired(CountReached).
        config.completed_samples = 2;
        assert_eq!(
            evaluate_trial_sampling(&config, "2099-12-05T12:00:00.000000Z"),
            SampleDecision::Expired(AbTrialEndedReason::CountReached)
        );
    }

    #[test]
    fn validates_ends_at_rejects_past_and_invalid_dates_and_normalizes_fractions() {
        assert_eq!(
            normalize_rfc3339_utc("2099-03-04T05:06:07Z").as_deref(),
            Some("2099-03-04T05:06:07.000000Z")
        );
        assert_eq!(
            normalize_rfc3339_utc("2099-03-04T05:06:07.25Z").as_deref(),
            Some("2099-03-04T05:06:07.250000Z")
        );
        assert_eq!(normalize_rfc3339_utc("2099-13-01T00:00:00Z"), None);
        assert_eq!(normalize_rfc3339_utc("2099-02-29T00:00:00Z"), None);
        assert!(normalize_rfc3339_utc("2096-02-29T23:59:59Z").is_some());

        let prompts = PromptRegistry::embedded();
        let installed = installed_pair();
        let past_req = AbTrialConfigureRequest {
            mode: AbTrialMode::Conversation,
            challenger_model: None,
            challenger_prompt: Some("conversation-sharp".to_owned()),
            sampling_percent: 100,
            max_samples: None,
            duration_hours: None,
            ends_at: Some("2020-01-01T00:00:00Z".to_owned()),
        };
        let err = validate_and_build_ab_trial(
            &past_req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            Some(32),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            AbTrialConfigureError::Validation {
                pointer: "/endsAt",
                ..
            }
        ));
    }

    #[test]
    fn refuses_ollama_two_model_trial_when_sizes_unknown_and_notes_unverified_host_memory() {
        let prompts = PromptRegistry::embedded();
        let installed = vec![
            InstalledModel {
                name: "gemma4:31b-mlx".to_owned(),
                size_bytes: None,
                family: None,
                parameter_size: None,
                quantization: None,
            },
            InstalledModel {
                name: "custom-unmeasured:latest".to_owned(),
                size_bytes: None,
                family: None,
                parameter_size: None,
                quantization: None,
            },
        ];
        let req = AbTrialConfigureRequest {
            mode: AbTrialMode::Conversation,
            challenger_model: Some("custom-unmeasured:latest".to_owned()),
            challenger_prompt: None,
            sampling_percent: 100,
            max_samples: Some(3),
            duration_hours: None,
            ends_at: None,
        };
        let err = validate_and_build_ab_trial(
            &req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            Some(48),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            AbTrialConfigureError::Validation {
                pointer: "/challengerModel",
                ..
            }
        ));

        // When host memory is unknown, configuration proceeds and cost estimate states check was skipped.
        let cfg = validate_and_build_ab_trial(
            &req,
            Some("gemma4:31b-mlx"),
            "conversation-grounded",
            Some("ollama"),
            &installed,
            &prompts,
            None,
        )
        .unwrap();
        let power = crate::power::RawPowerReading::default().evaluate_policy(false, false, false);
        let cost = build_trial_cost_estimate(&cfg, &installed, None, power);
        assert!(cost.battery_note.contains("memory fit check was skipped"));
    }
}
