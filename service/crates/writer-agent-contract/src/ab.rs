//! Opt-in blind A/B trial DTOs, comparison records, choice resolution types,
//! and configuration error contracts.

use writer_domain::{
    AbOutcome, AbTrialConfig, AbTrialEndedReason, AbTrialMode, AbTrialVariation, AbVariant,
    BackgroundAgent, Finding, FindingCategory, FindingWithAudit, ItemId, Markdown, ReplyMetrics,
    ReviewedPassageHash, SnapshotId, ThreadId, Turn, TurnId, WhatItRead,
};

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

/// The writer's blind preference on a sampled turn or review.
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

/// Validation or persistence failure when configuring an A/B trial.
#[derive(Debug, Clone, PartialEq)]
pub enum AbTrialConfigureError {
    ConsentRequired {
        detail: String,
    },
    Unavailable {
        detail: String,
    },
    Validation {
        pointer: &'static str,
        detail: String,
    },
    Internal,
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
    pub cost_usd_a: Option<f64>,
    pub cost_usd_b: Option<f64>,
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

/// Result of recording a blind chat choice and committing the winning reply.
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
    pub fn from_finding(finding: &Finding) -> Self {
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

/// Result of recording a blind review A/B choice and activating the winning
/// finding set.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewAbChoiceResolution {
    pub findings: Vec<Finding>,
    pub outcome: AbOutcome,
    pub trial_completed: bool,
    pub trial_active: bool,
}

/// Whether an eligible conversation turn or background review should sample an
/// A/B comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleDecision {
    Sample,
    Skip,
    Expired(AbTrialEndedReason),
}
