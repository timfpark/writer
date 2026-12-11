//! JSON serialization DTOs and pure aggregation helpers shared by SQL
//! backends for ADR 0014 agent columns.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use writer_domain::{
    AbLatencyTotals, AbMatchupStats, AbOutcome, AbStats, AbTrialConfig, AbTrialEndedReason,
    AbTrialMode, AbVariant, AbVariantStats, AgentSettings, ArtifactCitation, ArtifactEntryId,
    ArtifactSliceEntry, AuditErrorCode, AuditOutcome, AuditRecord, BackgroundAgent, BlockKind,
    CloudConsent, FindingId, FindingOutcomeStats, FindingPassage, ItemId, LEGACY_DEFAULT_PROVIDER,
    ModelLocality, NewAbOutcome, PinnedFinding, PinnedPassage, ReadSource, ReadSourceKind,
    ReadingScope, ReplyMetrics, SnapshotId, SuggestionOutcome, SuggestionOutcomeStats,
    SuppressedCitation, Title, TriggerKind, TurnAddedDocument, TurnInitiator, TurnSelection,
    TurnStatus, WhatItRead, utc_rfc3339_now,
};

pub(crate) fn bump_rfc3339_micros(ts: &str) -> String {
    if ts.len() == 27
        && ts.ends_with('Z')
        && ts.as_bytes()[19] == b'.'
        && let Ok(micros) = ts[20..26].parse::<u32>()
        && micros < 999_999
    {
        return format!("{}.{:06}Z", &ts[..19], micros + 1);
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
    utc_rfc3339_now()
}

pub(crate) fn initiator_to_str(initiator: TurnInitiator) -> &'static str {
    match initiator {
        TurnInitiator::Writer => "writer",
        TurnInitiator::FindingHandoff => "findingHandoff",
    }
}

pub(crate) fn initiator_from_str(raw: &str) -> Option<TurnInitiator> {
    match raw {
        "writer" => Some(TurnInitiator::Writer),
        "findingHandoff" => Some(TurnInitiator::FindingHandoff),
        _ => None,
    }
}

pub(crate) fn turn_status_to_str(status: TurnStatus) -> &'static str {
    match status {
        TurnStatus::Streaming => "streaming",
        TurnStatus::Completed => "completed",
        TurnStatus::Stopped => "stopped",
        TurnStatus::Failed => "failed",
    }
}

pub(crate) fn turn_status_from_str(raw: &str) -> Option<TurnStatus> {
    match raw {
        "streaming" => Some(TurnStatus::Streaming),
        "completed" => Some(TurnStatus::Completed),
        "stopped" => Some(TurnStatus::Stopped),
        "failed" => Some(TurnStatus::Failed),
        _ => None,
    }
}

pub(crate) fn error_code_to_str(code: AuditErrorCode) -> &'static str {
    match code {
        AuditErrorCode::MalformedRequest => "malformedRequest",
        AuditErrorCode::ConsentRequired => "consentRequired",
        AuditErrorCode::NotFound => "notFound",
        AuditErrorCode::MethodNotAllowed => "methodNotAllowed",
        AuditErrorCode::Conflict => "conflict",
        AuditErrorCode::PayloadTooLarge => "payloadTooLarge",
        AuditErrorCode::UnsupportedMediaType => "unsupportedMediaType",
        AuditErrorCode::ValidationFailed => "validationFailed",
        AuditErrorCode::BudgetExceeded => "budgetExceeded",
        AuditErrorCode::InternalError => "internalError",
        AuditErrorCode::UpstreamFailed => "upstreamFailed",
        AuditErrorCode::Unavailable => "unavailable",
        AuditErrorCode::UpstreamTimeout => "upstreamTimeout",
    }
}

pub(crate) fn error_code_from_str(raw: &str) -> Option<AuditErrorCode> {
    match raw {
        "malformedRequest" => Some(AuditErrorCode::MalformedRequest),
        "consentRequired" => Some(AuditErrorCode::ConsentRequired),
        "notFound" => Some(AuditErrorCode::NotFound),
        "methodNotAllowed" => Some(AuditErrorCode::MethodNotAllowed),
        "conflict" => Some(AuditErrorCode::Conflict),
        "payloadTooLarge" => Some(AuditErrorCode::PayloadTooLarge),
        "unsupportedMediaType" => Some(AuditErrorCode::UnsupportedMediaType),
        "validationFailed" => Some(AuditErrorCode::ValidationFailed),
        "budgetExceeded" => Some(AuditErrorCode::BudgetExceeded),
        "internalError" => Some(AuditErrorCode::InternalError),
        "upstreamFailed" => Some(AuditErrorCode::UpstreamFailed),
        "unavailable" => Some(AuditErrorCode::Unavailable),
        "upstreamTimeout" => Some(AuditErrorCode::UpstreamTimeout),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredPinnedPassage {
    pub document_id: String,
    pub content_hash: String,
    pub block_kind: String,
    pub quote: String,
    pub snapshot_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredPinnedFinding {
    pub finding_id: String,
    pub agent: String,
    pub quote: String,
    pub note: String,
    pub passages: Vec<StoredPinnedPassage>,
}

impl StoredPinnedFinding {
    pub fn from_domain(finding: &PinnedFinding) -> Self {
        Self {
            finding_id: finding.finding_id.as_str().to_owned(),
            agent: finding.agent.clone(),
            quote: finding.quote.clone(),
            note: finding.note.clone(),
            passages: finding
                .passages
                .iter()
                .map(|p| StoredPinnedPassage {
                    document_id: p.document_id.as_str().to_owned(),
                    content_hash: p.content_hash.clone(),
                    block_kind: p.block_kind.clone(),
                    quote: p.quote.clone(),
                    snapshot_id: p.snapshot_id.as_ref().map(|id| id.as_str().to_owned()),
                })
                .collect(),
        }
    }

    pub fn to_domain(&self) -> Option<PinnedFinding> {
        let mut passages = Vec::with_capacity(self.passages.len());
        for p in &self.passages {
            passages.push(PinnedPassage {
                document_id: ItemId::parse(&p.document_id).ok()?,
                content_hash: p.content_hash.clone(),
                block_kind: p.block_kind.clone(),
                quote: p.quote.clone(),
                snapshot_id: p
                    .snapshot_id
                    .as_deref()
                    .map(SnapshotId::parse)
                    .transpose()
                    .ok()?,
            });
        }
        Some(PinnedFinding {
            finding_id: FindingId::parse(&self.finding_id).ok()?,
            agent: self.agent.clone(),
            quote: self.quote.clone(),
            note: self.note.clone(),
            passages,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredTurnSelection {
    pub text: String,
}

impl StoredTurnSelection {
    pub fn from_domain(selection: &TurnSelection) -> Self {
        Self {
            text: selection.text.clone(),
        }
    }

    pub fn to_domain(&self) -> TurnSelection {
        TurnSelection {
            text: self.text.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredTurnAddedDocument {
    pub document_id: String,
    pub title: String,
    pub snapshot_id: String,
    pub word_count: u32,
}

impl StoredTurnAddedDocument {
    pub fn from_domain(doc: &TurnAddedDocument) -> Self {
        Self {
            document_id: doc.document_id.as_str().to_owned(),
            title: doc.title.as_str().to_owned(),
            snapshot_id: doc.snapshot_id.as_str().to_owned(),
            word_count: doc.word_count,
        }
    }

    pub fn to_domain(&self) -> Option<TurnAddedDocument> {
        Some(TurnAddedDocument {
            document_id: ItemId::parse(&self.document_id).ok()?,
            title: Title::parse(self.title.clone()).ok()?,
            snapshot_id: SnapshotId::parse(&self.snapshot_id).ok()?,
            word_count: self.word_count,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StoredReadingScope {
    Whole,
    AroundSelection,
    AroundCursor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StoredReadSourceKind {
    Document,
    Selection,
    Finding,
    ContextDocument,
    LivingArtifact,
    History,
    Diff,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredReadSource {
    pub kind: StoredReadSourceKind,
    pub document_id: Option<String>,
    pub title: Option<String>,
    pub scope: Option<StoredReadingScope>,
    pub snapshot_id: Option<String>,
    pub artifact_kind: Option<String>,
    pub word_count: u32,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StoredTriggerKind {
    WriterMessage,
    FindingHandoff,
    TypingPause,
    ChapterSettled,
    ArtifactEdited,
    SessionIdle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StoredModelLocality {
    #[default]
    Local,
    Cloud,
}

impl StoredModelLocality {
    pub fn from_domain(locality: ModelLocality) -> Self {
        match locality {
            ModelLocality::Local => Self::Local,
            ModelLocality::Cloud => Self::Cloud,
        }
    }

    pub fn to_domain(self) -> ModelLocality {
        match self {
            Self::Local => ModelLocality::Local,
            Self::Cloud => ModelLocality::Cloud,
        }
    }
}

fn default_legacy_provider() -> String {
    LEGACY_DEFAULT_PROVIDER.to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredWhatItRead {
    pub sources: Vec<StoredReadSource>,
    pub reason: String,
    pub trigger: StoredTriggerKind,
    pub model: String,
    pub prompt_version: Option<String>,
    pub total_words: u32,
    pub dropped_history_turns: u32,
    #[serde(default)]
    pub locality: StoredModelLocality,
    #[serde(default = "default_legacy_provider")]
    pub provider: String,
    #[serde(default)]
    pub sku: Option<String>,
}

impl StoredWhatItRead {
    pub fn from_domain(wir: &WhatItRead) -> Self {
        Self {
            sources: wir
                .sources
                .iter()
                .map(|src| StoredReadSource {
                    kind: match src.kind {
                        ReadSourceKind::Document => StoredReadSourceKind::Document,
                        ReadSourceKind::Selection => StoredReadSourceKind::Selection,
                        ReadSourceKind::Finding => StoredReadSourceKind::Finding,
                        ReadSourceKind::ContextDocument => StoredReadSourceKind::ContextDocument,
                        ReadSourceKind::LivingArtifact => StoredReadSourceKind::LivingArtifact,
                        ReadSourceKind::History => StoredReadSourceKind::History,
                        ReadSourceKind::Diff => StoredReadSourceKind::Diff,
                    },
                    document_id: src.document_id.as_ref().map(|id| id.as_str().to_owned()),
                    title: src.title.clone(),
                    scope: src.scope.map(|s| match s {
                        ReadingScope::Whole => StoredReadingScope::Whole,
                        ReadingScope::AroundSelection => StoredReadingScope::AroundSelection,
                        ReadingScope::AroundCursor => StoredReadingScope::AroundCursor,
                    }),
                    snapshot_id: src.snapshot_id.as_ref().map(|id| id.as_str().to_owned()),
                    artifact_kind: src.artifact_kind.clone(),
                    word_count: src.word_count,
                    label: src.label.clone(),
                })
                .collect(),
            reason: wir.reason.clone(),
            trigger: match wir.trigger {
                TriggerKind::WriterMessage => StoredTriggerKind::WriterMessage,
                TriggerKind::FindingHandoff => StoredTriggerKind::FindingHandoff,
                TriggerKind::TypingPause => StoredTriggerKind::TypingPause,
                TriggerKind::ChapterSettled => StoredTriggerKind::ChapterSettled,
                TriggerKind::ArtifactEdited => StoredTriggerKind::ArtifactEdited,
                TriggerKind::SessionIdle => StoredTriggerKind::SessionIdle,
            },
            model: wir.model.clone(),
            prompt_version: wir.prompt_version.clone(),
            total_words: wir.total_words,
            dropped_history_turns: wir.dropped_history_turns,
            locality: StoredModelLocality::from_domain(wir.locality),
            provider: wir.provider.clone(),
            sku: wir.sku.clone(),
        }
    }

    pub fn to_domain(&self) -> Option<WhatItRead> {
        let mut sources = Vec::with_capacity(self.sources.len());
        for src in &self.sources {
            sources.push(ReadSource {
                kind: match src.kind {
                    StoredReadSourceKind::Document => ReadSourceKind::Document,
                    StoredReadSourceKind::Selection => ReadSourceKind::Selection,
                    StoredReadSourceKind::Finding => ReadSourceKind::Finding,
                    StoredReadSourceKind::ContextDocument => ReadSourceKind::ContextDocument,
                    StoredReadSourceKind::LivingArtifact => ReadSourceKind::LivingArtifact,
                    StoredReadSourceKind::History => ReadSourceKind::History,
                    StoredReadSourceKind::Diff => ReadSourceKind::Diff,
                },
                document_id: src
                    .document_id
                    .as_deref()
                    .map(ItemId::parse)
                    .transpose()
                    .ok()?,
                title: src.title.clone(),
                scope: src.scope.map(|s| match s {
                    StoredReadingScope::Whole => ReadingScope::Whole,
                    StoredReadingScope::AroundSelection => ReadingScope::AroundSelection,
                    StoredReadingScope::AroundCursor => ReadingScope::AroundCursor,
                }),
                snapshot_id: src
                    .snapshot_id
                    .as_deref()
                    .map(SnapshotId::parse)
                    .transpose()
                    .ok()?,
                artifact_kind: src.artifact_kind.clone(),
                word_count: src.word_count,
                label: src.label.clone(),
            });
        }
        Some(WhatItRead {
            sources,
            reason: self.reason.clone(),
            trigger: match self.trigger {
                StoredTriggerKind::WriterMessage => TriggerKind::WriterMessage,
                StoredTriggerKind::FindingHandoff => TriggerKind::FindingHandoff,
                StoredTriggerKind::TypingPause => TriggerKind::TypingPause,
                StoredTriggerKind::ChapterSettled => TriggerKind::ChapterSettled,
                StoredTriggerKind::ArtifactEdited => TriggerKind::ArtifactEdited,
                StoredTriggerKind::SessionIdle => TriggerKind::SessionIdle,
            },
            model: self.model.clone(),
            prompt_version: self.prompt_version.clone(),
            total_words: self.total_words,
            dropped_history_turns: self.dropped_history_turns,
            locality: self.locality.to_domain(),
            provider: self.provider.clone(),
            sku: self.sku.clone(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StoredAuditOutcome {
    Completed,
    Stopped,
    Preempted,
    Paused,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StoredErrorCode {
    MalformedRequest,
    ConsentRequired,
    NotFound,
    MethodNotAllowed,
    Conflict,
    PayloadTooLarge,
    UnsupportedMediaType,
    ValidationFailed,
    BudgetExceeded,
    InternalError,
    UpstreamFailed,
    Unavailable,
    UpstreamTimeout,
}

impl StoredErrorCode {
    pub fn from_domain(code: AuditErrorCode) -> Self {
        match code {
            AuditErrorCode::MalformedRequest => Self::MalformedRequest,
            AuditErrorCode::ConsentRequired => Self::ConsentRequired,
            AuditErrorCode::NotFound => Self::NotFound,
            AuditErrorCode::MethodNotAllowed => Self::MethodNotAllowed,
            AuditErrorCode::Conflict => Self::Conflict,
            AuditErrorCode::PayloadTooLarge => Self::PayloadTooLarge,
            AuditErrorCode::UnsupportedMediaType => Self::UnsupportedMediaType,
            AuditErrorCode::ValidationFailed => Self::ValidationFailed,
            AuditErrorCode::BudgetExceeded => Self::BudgetExceeded,
            AuditErrorCode::InternalError => Self::InternalError,
            AuditErrorCode::UpstreamFailed => Self::UpstreamFailed,
            AuditErrorCode::Unavailable => Self::Unavailable,
            AuditErrorCode::UpstreamTimeout => Self::UpstreamTimeout,
        }
    }

    pub fn to_domain(self) -> AuditErrorCode {
        match self {
            Self::MalformedRequest => AuditErrorCode::MalformedRequest,
            Self::ConsentRequired => AuditErrorCode::ConsentRequired,
            Self::NotFound => AuditErrorCode::NotFound,
            Self::MethodNotAllowed => AuditErrorCode::MethodNotAllowed,
            Self::Conflict => AuditErrorCode::Conflict,
            Self::PayloadTooLarge => AuditErrorCode::PayloadTooLarge,
            Self::UnsupportedMediaType => AuditErrorCode::UnsupportedMediaType,
            Self::ValidationFailed => AuditErrorCode::ValidationFailed,
            Self::BudgetExceeded => AuditErrorCode::BudgetExceeded,
            Self::InternalError => AuditErrorCode::InternalError,
            Self::UpstreamFailed => AuditErrorCode::UpstreamFailed,
            Self::Unavailable => AuditErrorCode::Unavailable,
            Self::UpstreamTimeout => AuditErrorCode::UpstreamTimeout,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredReplyMetrics {
    pub first_token_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub load_ms: Option<u64>,
    pub prompt_eval_ms: Option<u64>,
    pub eval_ms: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl StoredReplyMetrics {
    pub fn from_domain(m: &ReplyMetrics) -> Self {
        Self {
            first_token_ms: m.first_token_ms,
            total_ms: m.total_ms,
            load_ms: m.load_ms,
            prompt_eval_ms: m.prompt_eval_ms,
            eval_ms: m.eval_ms,
            prompt_tokens: m.prompt_tokens,
            output_tokens: m.output_tokens,
        }
    }

    pub fn to_domain(&self) -> ReplyMetrics {
        ReplyMetrics {
            first_token_ms: self.first_token_ms,
            total_ms: self.total_ms,
            load_ms: self.load_ms,
            prompt_eval_ms: self.prompt_eval_ms,
            eval_ms: self.eval_ms,
            prompt_tokens: self.prompt_tokens,
            output_tokens: self.output_tokens,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAuditRecord {
    pub what_it_read: StoredWhatItRead,
    pub prompt_digest: Option<String>,
    pub outcome: StoredAuditOutcome,
    pub error_code: Option<StoredErrorCode>,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub metrics: Option<StoredReplyMetrics>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

impl StoredAuditRecord {
    pub fn from_domain(audit: &AuditRecord) -> Self {
        Self {
            what_it_read: StoredWhatItRead::from_domain(&audit.what_it_read),
            prompt_digest: audit.prompt_digest.clone(),
            outcome: match audit.outcome {
                AuditOutcome::Completed => StoredAuditOutcome::Completed,
                AuditOutcome::Stopped => StoredAuditOutcome::Stopped,
                AuditOutcome::Preempted => StoredAuditOutcome::Preempted,
                AuditOutcome::Paused => StoredAuditOutcome::Paused,
                AuditOutcome::Failed => StoredAuditOutcome::Failed,
            },
            error_code: audit.error_code.map(StoredErrorCode::from_domain),
            started_at: audit.started_at.clone(),
            completed_at: audit.completed_at.clone(),
            metrics: audit.metrics.as_ref().map(StoredReplyMetrics::from_domain),
            cost_usd: audit.cost_usd,
        }
    }

    pub fn to_domain(&self) -> Option<AuditRecord> {
        Some(AuditRecord {
            what_it_read: self.what_it_read.to_domain()?,
            prompt_digest: self.prompt_digest.clone(),
            outcome: match self.outcome {
                StoredAuditOutcome::Completed => AuditOutcome::Completed,
                StoredAuditOutcome::Stopped => AuditOutcome::Stopped,
                StoredAuditOutcome::Preempted => AuditOutcome::Preempted,
                StoredAuditOutcome::Paused => AuditOutcome::Paused,
                StoredAuditOutcome::Failed => AuditOutcome::Failed,
            },
            error_code: self.error_code.map(StoredErrorCode::to_domain),
            started_at: self.started_at.clone(),
            completed_at: self.completed_at.clone(),
            metrics: self.metrics.as_ref().map(StoredReplyMetrics::to_domain),
            cost_usd: self.cost_usd,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredFindingPassage {
    pub document_id: String,
    pub content_hash: String,
    pub block_kind: String,
    pub quote: String,
    pub snapshot_id: String,
}

impl StoredFindingPassage {
    pub fn from_domain(p: &FindingPassage) -> Self {
        Self {
            document_id: p.document_id.as_str().to_owned(),
            content_hash: p.content_hash.clone(),
            block_kind: p.block_kind.as_str().to_owned(),
            quote: p.quote.clone(),
            snapshot_id: p.snapshot_id.as_str().to_owned(),
        }
    }

    pub fn to_domain(&self) -> Option<FindingPassage> {
        Some(FindingPassage {
            document_id: ItemId::parse(&self.document_id).ok()?,
            content_hash: self.content_hash.clone(),
            block_kind: BlockKind::parse(&self.block_kind)?,
            quote: self.quote.clone(),
            snapshot_id: SnapshotId::parse(&self.snapshot_id).ok()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredArtifactCitation {
    pub document_id: String,
    pub content_hash: String,
    pub quote: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredArtifactSliceEntry {
    pub entry_id: String,
    pub entry_key: String,
    pub category: String,
    pub title: String,
    pub fields: BTreeMap<String, String>,
    pub citations: Vec<StoredArtifactCitation>,
}

impl StoredArtifactSliceEntry {
    pub fn from_domain(e: &ArtifactSliceEntry) -> Self {
        Self {
            entry_id: e.entry_id.as_str().to_owned(),
            entry_key: e.entry_key.clone(),
            category: e.category.clone(),
            title: e.title.clone(),
            fields: e.fields.clone(),
            citations: e
                .citations
                .iter()
                .map(|c| StoredArtifactCitation {
                    document_id: c.document_id.as_str().to_owned(),
                    content_hash: c.content_hash.clone(),
                    quote: c.quote.clone(),
                })
                .collect(),
        }
    }

    pub fn to_domain(&self) -> Option<ArtifactSliceEntry> {
        let mut citations = Vec::with_capacity(self.citations.len());
        for c in &self.citations {
            citations.push(ArtifactCitation {
                document_id: ItemId::parse(&c.document_id).ok()?,
                content_hash: c.content_hash.clone(),
                quote: c.quote.clone(),
            });
        }
        Some(ArtifactSliceEntry {
            entry_id: ArtifactEntryId::parse(&self.entry_id).ok()?,
            entry_key: self.entry_key.clone(),
            category: self.category.clone(),
            title: self.title.clone(),
            fields: self.fields.clone(),
            citations,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredSuppressedCitation {
    pub document_id: String,
    pub content_hash: String,
    pub quote_sha256: String,
    pub quote: String,
}

impl StoredSuppressedCitation {
    pub fn from_domain(c: &SuppressedCitation) -> Self {
        Self {
            document_id: c.document_id.as_str().to_owned(),
            content_hash: c.content_hash.clone(),
            quote_sha256: c.quote_sha256.clone(),
            quote: c.quote.clone(),
        }
    }

    pub fn to_domain(&self) -> Option<SuppressedCitation> {
        Some(SuppressedCitation {
            document_id: ItemId::parse(&self.document_id).ok()?,
            content_hash: self.content_hash.clone(),
            quote_sha256: self.quote_sha256.clone(),
            quote: self.quote.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAbVariant {
    pub model: String,
    pub prompt_name: String,
    pub prompt_digest: String,
}

impl StoredAbVariant {
    fn from_domain(v: &AbVariant) -> Self {
        Self {
            model: v.model.clone(),
            prompt_name: v.prompt_name.clone(),
            prompt_digest: v.prompt_digest.clone(),
        }
    }

    fn to_domain(&self) -> AbVariant {
        AbVariant {
            model: self.model.clone(),
            prompt_name: self.prompt_name.clone(),
            prompt_digest: self.prompt_digest.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAbTrialConfig {
    pub trial_id: String,
    pub mode: String,
    pub baseline: StoredAbVariant,
    pub challenger: StoredAbVariant,
    #[serde(default)]
    pub baseline_locality: Option<StoredModelLocality>,
    #[serde(default)]
    pub challenger_locality: Option<StoredModelLocality>,
    pub sampling_percent: u8,
    #[serde(default)]
    pub max_samples: Option<u32>,
    #[serde(default)]
    pub ends_at: Option<String>,
    #[serde(default)]
    pub completed_samples: u32,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub ended_reason: Option<String>,
    pub started_at: String,
    #[serde(default)]
    pub ended_at: Option<String>,
}

impl StoredAbTrialConfig {
    fn from_domain(c: &AbTrialConfig) -> Self {
        Self {
            trial_id: c.trial_id.clone(),
            mode: c.mode.as_str().to_owned(),
            baseline: StoredAbVariant::from_domain(&c.baseline),
            challenger: StoredAbVariant::from_domain(&c.challenger),
            baseline_locality: c.baseline_locality.map(StoredModelLocality::from_domain),
            challenger_locality: c.challenger_locality.map(StoredModelLocality::from_domain),
            sampling_percent: c.sampling_percent,
            max_samples: c.max_samples,
            ends_at: c.ends_at.clone(),
            completed_samples: c.completed_samples,
            active: c.active,
            ended_reason: c.ended_reason.map(|r| r.as_str().to_owned()),
            started_at: c.started_at.clone(),
            ended_at: c.ended_at.clone(),
        }
    }

    fn to_domain(&self) -> Option<AbTrialConfig> {
        Some(AbTrialConfig {
            trial_id: self.trial_id.clone(),
            mode: AbTrialMode::parse(&self.mode)?,
            baseline: self.baseline.to_domain(),
            challenger: self.challenger.to_domain(),
            baseline_locality: self.baseline_locality.map(StoredModelLocality::to_domain),
            challenger_locality: self.challenger_locality.map(StoredModelLocality::to_domain),
            sampling_percent: self.sampling_percent,
            max_samples: self.max_samples,
            ends_at: self.ends_at.clone(),
            completed_samples: self.completed_samples,
            active: self.active,
            ended_reason: match self.ended_reason.as_deref() {
                Some(raw) => Some(AbTrialEndedReason::parse(raw)?),
                None => None,
            },
            started_at: self.started_at.clone(),
            ended_at: self.ended_at.clone(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredCloudConsent {
    #[serde(default)]
    pub granted: bool,
    #[serde(default)]
    pub disclosure_version: u32,
    #[serde(default)]
    pub granted_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

impl StoredCloudConsent {
    pub fn from_domain(c: &CloudConsent) -> Self {
        Self {
            granted: c.granted,
            disclosure_version: c.disclosure_version,
            granted_at: c.granted_at.clone(),
            revoked_at: c.revoked_at.clone(),
        }
    }

    pub fn to_domain(&self) -> CloudConsent {
        CloudConsent {
            granted: self.granted,
            disclosure_version: self.disclosure_version,
            granted_at: self.granted_at.clone(),
            revoked_at: self.revoked_at.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAgentSettings {
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub conversation_model: Option<String>,
    #[serde(default)]
    pub pause_review_model: Option<String>,
    #[serde(default)]
    pub review_model: Option<String>,
    #[serde(default)]
    pub conversation_locality: Option<StoredModelLocality>,
    #[serde(default)]
    pub pause_review_locality: Option<StoredModelLocality>,
    #[serde(default)]
    pub review_locality: Option<StoredModelLocality>,
    #[serde(default)]
    pub conversation_prompt: Option<String>,
    #[serde(default)]
    pub pause_review_prompt: Option<String>,
    #[serde(default)]
    pub review_prompt: Option<String>,
    #[serde(default)]
    pub active_ab_trial: Option<StoredAbTrialConfig>,
    #[serde(default)]
    pub cloud_consent: StoredCloudConsent,
}

impl StoredAgentSettings {
    pub fn from_domain(s: &AgentSettings) -> Self {
        Self {
            paused: s.paused,
            conversation_model: s.conversation_model.clone(),
            pause_review_model: s.pause_review_model.clone(),
            review_model: s.review_model.clone(),
            conversation_locality: s
                .conversation_locality
                .map(StoredModelLocality::from_domain),
            pause_review_locality: s
                .pause_review_locality
                .map(StoredModelLocality::from_domain),
            review_locality: s.review_locality.map(StoredModelLocality::from_domain),
            conversation_prompt: s.conversation_prompt.clone(),
            pause_review_prompt: s.pause_review_prompt.clone(),
            review_prompt: s.review_prompt.clone(),
            active_ab_trial: s
                .active_ab_trial
                .as_ref()
                .map(StoredAbTrialConfig::from_domain),
            cloud_consent: StoredCloudConsent::from_domain(&s.cloud_consent),
        }
    }

    pub fn to_domain(&self) -> Option<AgentSettings> {
        Some(AgentSettings {
            paused: self.paused,
            conversation_model: self.conversation_model.clone(),
            pause_review_model: self.pause_review_model.clone(),
            review_model: self.review_model.clone(),
            conversation_locality: self
                .conversation_locality
                .map(StoredModelLocality::to_domain),
            pause_review_locality: self
                .pause_review_locality
                .map(StoredModelLocality::to_domain),
            review_locality: self.review_locality.map(StoredModelLocality::to_domain),
            conversation_prompt: self.conversation_prompt.clone(),
            pause_review_prompt: self.pause_review_prompt.clone(),
            review_prompt: self.review_prompt.clone(),
            active_ab_trial: match &self.active_ab_trial {
                Some(t) => Some(t.to_domain()?),
                None => None,
            },
            cloud_consent: self.cloud_consent.to_domain(),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAbLatencyTotals {
    #[serde(default)]
    pub sum_ms: u64,
    #[serde(default)]
    pub count: u64,
}

impl StoredAbLatencyTotals {
    fn from_domain(t: AbLatencyTotals) -> Self {
        Self {
            sum_ms: t.sum_ms,
            count: t.count,
        }
    }

    fn to_domain(self) -> AbLatencyTotals {
        AbLatencyTotals {
            sum_ms: self.sum_ms,
            count: self.count,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAbVariantStats {
    pub mode: String,
    pub variant: StoredAbVariant,
    #[serde(default)]
    pub wins: u64,
    #[serde(default)]
    pub losses: u64,
    #[serde(default)]
    pub ties: u64,
    #[serde(default)]
    pub samples: u64,
    #[serde(default)]
    pub first_token_ms: StoredAbLatencyTotals,
    #[serde(default)]
    pub total_ms: StoredAbLatencyTotals,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAbMatchupStats {
    pub mode: String,
    pub baseline: StoredAbVariant,
    pub challenger: StoredAbVariant,
    #[serde(default)]
    pub baseline_wins: u64,
    #[serde(default)]
    pub challenger_wins: u64,
    #[serde(default)]
    pub ties: u64,
    #[serde(default)]
    pub samples: u64,
    #[serde(default)]
    pub baseline_first_token_ms: StoredAbLatencyTotals,
    #[serde(default)]
    pub baseline_total_ms: StoredAbLatencyTotals,
    #[serde(default)]
    pub challenger_first_token_ms: StoredAbLatencyTotals,
    #[serde(default)]
    pub challenger_total_ms: StoredAbLatencyTotals,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredFindingOutcomeStats {
    pub mode: String,
    pub agent: String,
    pub variant: StoredAbVariant,
    #[serde(default)]
    pub acted: u64,
    #[serde(default)]
    pub dismissed: u64,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredSuggestionOutcomeStats {
    pub mode: String,
    pub variant: StoredAbVariant,
    #[serde(default)]
    pub kept: u64,
    #[serde(default)]
    pub edited: u64,
    #[serde(default)]
    pub discarded: u64,
    pub first_recorded_at: String,
    pub last_recorded_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredAbStats {
    #[serde(default)]
    pub variants: Vec<StoredAbVariantStats>,
    #[serde(default)]
    pub matchups: Vec<StoredAbMatchupStats>,
    #[serde(default)]
    pub finding_outcomes: Vec<StoredFindingOutcomeStats>,
    #[serde(default)]
    pub suggestion_outcomes: Vec<StoredSuggestionOutcomeStats>,
}

impl StoredAbStats {
    pub fn from_domain(s: &AbStats) -> Self {
        Self {
            variants: s
                .variants
                .iter()
                .map(|v| StoredAbVariantStats {
                    mode: v.mode.as_str().to_owned(),
                    variant: StoredAbVariant::from_domain(&v.variant),
                    wins: v.wins,
                    losses: v.losses,
                    ties: v.ties,
                    samples: v.samples,
                    first_token_ms: StoredAbLatencyTotals::from_domain(v.first_token_ms),
                    total_ms: StoredAbLatencyTotals::from_domain(v.total_ms),
                })
                .collect(),
            matchups: s
                .matchups
                .iter()
                .map(|m| StoredAbMatchupStats {
                    mode: m.mode.as_str().to_owned(),
                    baseline: StoredAbVariant::from_domain(&m.baseline),
                    challenger: StoredAbVariant::from_domain(&m.challenger),
                    baseline_wins: m.baseline_wins,
                    challenger_wins: m.challenger_wins,
                    ties: m.ties,
                    samples: m.samples,
                    baseline_first_token_ms: StoredAbLatencyTotals::from_domain(
                        m.baseline_first_token_ms,
                    ),
                    baseline_total_ms: StoredAbLatencyTotals::from_domain(m.baseline_total_ms),
                    challenger_first_token_ms: StoredAbLatencyTotals::from_domain(
                        m.challenger_first_token_ms,
                    ),
                    challenger_total_ms: StoredAbLatencyTotals::from_domain(m.challenger_total_ms),
                    first_recorded_at: m.first_recorded_at.clone(),
                    last_recorded_at: m.last_recorded_at.clone(),
                })
                .collect(),
            finding_outcomes: s
                .finding_outcomes
                .iter()
                .map(|f| StoredFindingOutcomeStats {
                    mode: f.mode.as_str().to_owned(),
                    agent: f.agent.as_str().to_owned(),
                    variant: StoredAbVariant::from_domain(&f.variant),
                    acted: f.acted,
                    dismissed: f.dismissed,
                    first_recorded_at: f.first_recorded_at.clone(),
                    last_recorded_at: f.last_recorded_at.clone(),
                })
                .collect(),
            suggestion_outcomes: s
                .suggestion_outcomes
                .iter()
                .map(|sg| StoredSuggestionOutcomeStats {
                    mode: sg.mode.as_str().to_owned(),
                    variant: StoredAbVariant::from_domain(&sg.variant),
                    kept: sg.kept,
                    edited: sg.edited,
                    discarded: sg.discarded,
                    first_recorded_at: sg.first_recorded_at.clone(),
                    last_recorded_at: sg.last_recorded_at.clone(),
                })
                .collect(),
        }
    }

    pub fn to_domain(&self) -> Option<AbStats> {
        let mut variants = Vec::with_capacity(self.variants.len());
        for v in &self.variants {
            variants.push(AbVariantStats {
                mode: AbTrialMode::parse(&v.mode)?,
                variant: v.variant.to_domain(),
                wins: v.wins,
                losses: v.losses,
                ties: v.ties,
                samples: v.samples,
                first_token_ms: v.first_token_ms.to_domain(),
                total_ms: v.total_ms.to_domain(),
            });
        }
        let mut matchups = Vec::with_capacity(self.matchups.len());
        for m in &self.matchups {
            matchups.push(AbMatchupStats {
                mode: AbTrialMode::parse(&m.mode)?,
                baseline: m.baseline.to_domain(),
                challenger: m.challenger.to_domain(),
                baseline_wins: m.baseline_wins,
                challenger_wins: m.challenger_wins,
                ties: m.ties,
                samples: m.samples,
                baseline_first_token_ms: m.baseline_first_token_ms.to_domain(),
                baseline_total_ms: m.baseline_total_ms.to_domain(),
                challenger_first_token_ms: m.challenger_first_token_ms.to_domain(),
                challenger_total_ms: m.challenger_total_ms.to_domain(),
                first_recorded_at: m.first_recorded_at.clone(),
                last_recorded_at: m.last_recorded_at.clone(),
            });
        }
        let mut finding_outcomes = Vec::with_capacity(self.finding_outcomes.len());
        for f in &self.finding_outcomes {
            finding_outcomes.push(FindingOutcomeStats {
                mode: AbTrialMode::parse(&f.mode)?,
                agent: BackgroundAgent::parse(&f.agent)?,
                variant: f.variant.to_domain(),
                acted: f.acted,
                dismissed: f.dismissed,
                first_recorded_at: f.first_recorded_at.clone(),
                last_recorded_at: f.last_recorded_at.clone(),
            });
        }
        let mut suggestion_outcomes = Vec::with_capacity(self.suggestion_outcomes.len());
        for sg in &self.suggestion_outcomes {
            suggestion_outcomes.push(SuggestionOutcomeStats {
                mode: AbTrialMode::parse(&sg.mode)?,
                variant: sg.variant.to_domain(),
                kept: sg.kept,
                edited: sg.edited,
                discarded: sg.discarded,
                first_recorded_at: sg.first_recorded_at.clone(),
                last_recorded_at: sg.last_recorded_at.clone(),
            });
        }
        Some(AbStats {
            variants,
            matchups,
            finding_outcomes,
            suggestion_outcomes,
        })
    }
}

pub(crate) fn collect_what_it_read_snapshots(wir: &WhatItRead, out: &mut BTreeSet<SnapshotId>) {
    for src in &wir.sources {
        if let Some(ref s) = src.snapshot_id {
            out.insert(s.clone());
        }
    }
}

pub(crate) fn collect_finding_snapshots(
    passages: &[FindingPassage],
    wir: &WhatItRead,
    audit: &AuditRecord,
) -> BTreeSet<SnapshotId> {
    let mut ids = BTreeSet::new();
    for p in passages {
        ids.insert(p.snapshot_id.clone());
    }
    collect_what_it_read_snapshots(wir, &mut ids);
    collect_what_it_read_snapshots(&audit.what_it_read, &mut ids);
    ids
}

pub(crate) fn update_finding_outcome_stats(
    outcomes: &mut Vec<FindingOutcomeStats>,
    mode: AbTrialMode,
    agent: BackgroundAgent,
    variant: &AbVariant,
    acted_delta: u64,
    dismissed_delta: u64,
    now: &str,
) {
    if let Some(existing) = outcomes
        .iter_mut()
        .find(|o| o.mode == mode && o.agent == agent && o.variant == *variant)
    {
        existing.acted = existing.acted.saturating_add(acted_delta);
        existing.dismissed = existing.dismissed.saturating_add(dismissed_delta);
        existing.last_recorded_at = now.to_owned();
        return;
    }
    outcomes.push(FindingOutcomeStats {
        mode,
        agent,
        variant: variant.clone(),
        acted: acted_delta,
        dismissed: dismissed_delta,
        first_recorded_at: now.to_owned(),
        last_recorded_at: now.to_owned(),
    });
    outcomes.sort_by(|a, b| {
        a.mode
            .cmp(&b.mode)
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.variant.cmp(&b.variant))
    });
}

pub(crate) fn update_suggestion_outcome_stats(
    outcomes: &mut Vec<SuggestionOutcomeStats>,
    mode: AbTrialMode,
    variant: &AbVariant,
    previous: Option<SuggestionOutcome>,
    next: SuggestionOutcome,
    now: &str,
) {
    if let Some(existing) = outcomes
        .iter_mut()
        .find(|o| o.mode == mode && o.variant == *variant)
    {
        if let Some(prev) = previous {
            match prev {
                SuggestionOutcome::Kept => existing.kept = existing.kept.saturating_sub(1),
                SuggestionOutcome::Edited => existing.edited = existing.edited.saturating_sub(1),
                SuggestionOutcome::Discarded => {
                    existing.discarded = existing.discarded.saturating_sub(1);
                }
            }
        }
        match next {
            SuggestionOutcome::Kept => existing.kept = existing.kept.saturating_add(1),
            SuggestionOutcome::Edited => existing.edited = existing.edited.saturating_add(1),
            SuggestionOutcome::Discarded => {
                existing.discarded = existing.discarded.saturating_add(1);
            }
        }
        existing.last_recorded_at = now.to_owned();
        return;
    }
    let (kept, edited, discarded) = match next {
        SuggestionOutcome::Kept => (1, 0, 0),
        SuggestionOutcome::Edited => (0, 1, 0),
        SuggestionOutcome::Discarded => (0, 0, 1),
    };
    outcomes.push(SuggestionOutcomeStats {
        mode,
        variant: variant.clone(),
        kept,
        edited,
        discarded,
        first_recorded_at: now.to_owned(),
        last_recorded_at: now.to_owned(),
    });
    outcomes.sort_by(|a, b| a.mode.cmp(&b.mode).then_with(|| a.variant.cmp(&b.variant)));
}

#[expect(clippy::too_many_arguments, reason = "mirrors AbVariantStats fields")]
pub(crate) fn update_variant_stats(
    variants: &mut Vec<AbVariantStats>,
    mode: AbTrialMode,
    variant: &AbVariant,
    wins: u64,
    losses: u64,
    ties: u64,
    first_token_ms: Option<u64>,
    total_ms: Option<u64>,
) {
    if let Some(existing) = variants
        .iter_mut()
        .find(|v| v.mode == mode && v.variant == *variant)
    {
        existing.wins = existing.wins.saturating_add(wins);
        existing.losses = existing.losses.saturating_add(losses);
        existing.ties = existing.ties.saturating_add(ties);
        existing.samples = existing.samples.saturating_add(1);
        existing.first_token_ms.record(first_token_ms);
        existing.total_ms.record(total_ms);
        return;
    }
    let mut ft = AbLatencyTotals::default();
    ft.record(first_token_ms);
    let mut tot = AbLatencyTotals::default();
    tot.record(total_ms);
    variants.push(AbVariantStats {
        mode,
        variant: variant.clone(),
        wins,
        losses,
        ties,
        samples: 1,
        first_token_ms: ft,
        total_ms: tot,
    });
    variants.sort_by(|a, b| a.mode.cmp(&b.mode).then_with(|| a.variant.cmp(&b.variant)));
}

pub(crate) fn update_matchup_stats(
    matchups: &mut Vec<AbMatchupStats>,
    input: &NewAbOutcome,
    now: &str,
) {
    let (base_w, chal_w, ties) = match input.outcome {
        AbOutcome::Baseline => (1, 0, 0),
        AbOutcome::Challenger => (0, 1, 0),
        AbOutcome::Tie => (0, 0, 1),
    };
    if let Some(existing) = matchups.iter_mut().find(|m| {
        m.mode == input.mode && m.baseline == input.baseline && m.challenger == input.challenger
    }) {
        existing.baseline_wins = existing.baseline_wins.saturating_add(base_w);
        existing.challenger_wins = existing.challenger_wins.saturating_add(chal_w);
        existing.ties = existing.ties.saturating_add(ties);
        existing.samples = existing.samples.saturating_add(1);
        existing
            .baseline_first_token_ms
            .record(input.baseline_first_token_ms);
        existing.baseline_total_ms.record(input.baseline_total_ms);
        existing
            .challenger_first_token_ms
            .record(input.challenger_first_token_ms);
        existing
            .challenger_total_ms
            .record(input.challenger_total_ms);
        existing.last_recorded_at = now.to_owned();
        return;
    }
    let mut b_ft = AbLatencyTotals::default();
    b_ft.record(input.baseline_first_token_ms);
    let mut b_tot = AbLatencyTotals::default();
    b_tot.record(input.baseline_total_ms);
    let mut c_ft = AbLatencyTotals::default();
    c_ft.record(input.challenger_first_token_ms);
    let mut c_tot = AbLatencyTotals::default();
    c_tot.record(input.challenger_total_ms);
    matchups.push(AbMatchupStats {
        mode: input.mode,
        baseline: input.baseline.clone(),
        challenger: input.challenger.clone(),
        baseline_wins: base_w,
        challenger_wins: chal_w,
        ties,
        samples: 1,
        baseline_first_token_ms: b_ft,
        baseline_total_ms: b_tot,
        challenger_first_token_ms: c_ft,
        challenger_total_ms: c_tot,
        first_recorded_at: now.to_owned(),
        last_recorded_at: now.to_owned(),
    });
    matchups.sort_by(|a, b| {
        a.mode
            .cmp(&b.mode)
            .then_with(|| a.baseline.cmp(&b.baseline))
            .then_with(|| a.challenger.cmp(&b.challenger))
    });
}

#[cfg(test)]
mod tests {
    use writer_domain::ModelLocality;

    use super::{StoredAgentSettings, StoredAuditRecord, StoredWhatItRead};

    #[test]
    fn legacy_settings_and_audit_json_default_cloud_fields_cleanly() {
        let legacy_settings = r#"{"paused":true,"conversationModel":"gemma4:31b-mlx"}"#;
        let parsed_settings: StoredAgentSettings = serde_json::from_str(legacy_settings).unwrap();
        let domain_settings = parsed_settings.to_domain().unwrap();
        assert!(domain_settings.paused);
        assert_eq!(
            domain_settings.conversation_model.as_deref(),
            Some("gemma4:31b-mlx")
        );
        assert!(!domain_settings.cloud_consent.granted);
        assert_eq!(domain_settings.cloud_consent.disclosure_version, 0);
        assert_eq!(domain_settings.cloud_consent.granted_at, None);
        assert_eq!(domain_settings.cloud_consent.revoked_at, None);

        let legacy_wir = r#"{
            "sources": [],
            "reason": "Writer message",
            "trigger": "writerMessage",
            "model": "gemma4:31b-mlx",
            "promptVersion": null,
            "totalWords": 120,
            "droppedHistoryTurns": 0
        }"#;
        let parsed_wir: StoredWhatItRead = serde_json::from_str(legacy_wir).unwrap();
        let domain_wir = parsed_wir.to_domain().unwrap();
        assert_eq!(domain_wir.locality, ModelLocality::Local);
        assert_eq!(domain_wir.provider, "ollama");
        assert_eq!(domain_wir.sku, None);

        let legacy_audit = format!(
            r#"{{
                "whatItRead": {legacy_wir},
                "promptDigest": null,
                "outcome": "completed",
                "errorCode": null,
                "startedAt": "2026-12-01T00:00:00Z",
                "completedAt": "2026-12-01T00:00:01Z",
                "metrics": null
            }}"#
        );
        let parsed_audit: StoredAuditRecord = serde_json::from_str(&legacy_audit).unwrap();
        let domain_audit = parsed_audit.to_domain().unwrap();
        assert_eq!(domain_audit.what_it_read.locality, ModelLocality::Local);
        assert_eq!(domain_audit.what_it_read.provider, "ollama");
        assert_eq!(domain_audit.what_it_read.sku, None);
        assert_eq!(domain_audit.cost_usd, None);
    }
}
