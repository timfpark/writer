//! Background review request, anchor, finding, and SSE event contracts
//! (ADR 0011, ADR 0013, and ADR 0014).

use std::task::{Context, Poll};

use tokio::sync::mpsc;
use writer_domain::{BackgroundAgent, BlockKind, Finding, ItemId, Markdown, SnapshotId, Title};

use crate::ab::PendingReviewAbComparison;
use crate::{ReadSource, ReplyError};

/// One changed paragraph or scene sent for pause-triggered background review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPassageInput {
    pub passage_id: String,
    pub index: u32,
    pub text: String,
    pub content_hash: String,
}

/// Request to review changed paragraphs or scenes of one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    pub document_id: String,
    pub title: String,
    pub passages: Vec<ReviewPassageInput>,
    pub document_word_count: Option<u32>,
}

/// The five pause-triggered background agents from ADR 0011.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewAgentKind {
    WeakProse,
    Clarity,
    OpenQuestions,
    PovTense,
    Repetition,
}

impl ReviewAgentKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::WeakProse => "Weak prose",
            Self::Clarity => "Clarity",
            Self::OpenQuestions => "Open questions",
            Self::PovTense => "Point of view and tense",
            Self::Repetition => "Repetition",
        }
    }

    pub const fn category(self) -> FindingCategory {
        match self {
            Self::WeakProse | Self::Clarity | Self::PovTense | Self::Repetition => {
                FindingCategory::Prose
            }
            Self::OpenQuestions => FindingCategory::Questions,
        }
    }

    pub const fn background_agent(self) -> BackgroundAgent {
        match self {
            Self::WeakProse => BackgroundAgent::WeakProse,
            Self::Clarity => BackgroundAgent::Clarity,
            Self::OpenQuestions => BackgroundAgent::OpenQuestions,
            Self::PovTense => BackgroundAgent::PovAndTense,
            Self::Repetition => BackgroundAgent::Repetition,
        }
    }
}

/// Maps a [`BackgroundAgent`] to its eval/prompt wire slug.
pub const fn agent_prompt_slug(agent: BackgroundAgent) -> &'static str {
    match agent {
        BackgroundAgent::WeakProse => "weak-prose",
        BackgroundAgent::Clarity => "clarity",
        BackgroundAgent::OpenQuestions => "open-questions",
        BackgroundAgent::PovAndTense => "pov-tense",
        BackgroundAgent::Repetition => "repetition",
        BackgroundAgent::Continuity => "continuity",
        BackgroundAgent::ScenePurposeAndPacing => "scene-purpose-and-pacing",
        BackgroundAgent::CharacterVoice => "character-voice",
        BackgroundAgent::WriterRules => "writer-rules",
    }
}

/// Category filters defined in ADR 0011 for the Findings tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FindingCategory {
    Prose,
    Continuity,
    Questions,
    Chapter,
    Rules,
}

/// Provisional passage anchor pointing to an exact substring inside one
/// reviewed passage, using UTF-16 code-unit offsets for JS/ProseMirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingAnchor {
    pub passage_id: String,
    pub content_hash: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub quote: String,
}

/// Facts shown in a finding's collapsed `What it read` disclosure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingAudit {
    pub model: String,
    pub prompt_version: Option<String>,
    pub trigger: String,
    pub reason: String,
    pub sources: Vec<ReadSource>,
    pub total_words: u32,
}

/// One advice-only finding produced by background review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFinding {
    pub finding_id: String,
    pub agent: ReviewAgentKind,
    pub agent_label: String,
    pub category: FindingCategory,
    pub confidence: u32,
    pub note: String,
    pub anchor: FindingAnchor,
    pub audit: FindingAudit,
}

/// Findings returned by one review request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewResponse {
    pub items: Vec<ReviewFinding>,
    pub model: String,
    pub prompt_version: Option<String>,
}

/// One changed passage submitted to `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentReviewPassageInput {
    pub passage_id: String,
    pub index: u32,
    pub block_kind: BlockKind,
    pub text: String,
    pub content_hash: String,
}

/// Request to run a pause-triggered SSE background review on one document.
#[derive(Debug, Clone)]
pub struct StartDocumentReviewRequest {
    pub document_id: ItemId,
    pub title: Title,
    pub content: Markdown,
    pub passages: Vec<DocumentReviewPassageInput>,
    pub active_passage_hashes: Option<Vec<String>>,
    pub agents: Option<Vec<BackgroundAgent>>,
}

/// Live-session dual-layer passage anchor (ADR 0013): UTF-16 block offsets
/// plus durable `documentId`, `blockKind`, `contentHash`, `quote`, `snapshotId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFindingAnchor {
    pub document_id: ItemId,
    pub passage_id: Option<String>,
    pub block_kind: BlockKind,
    pub content_hash: String,
    pub start_offset: u32,
    pub end_offset: u32,
    pub quote: String,
    pub snapshot_id: SnapshotId,
}

/// One persisted finding paired with its live-session UTF-16 anchor.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveReviewFinding {
    pub finding: Finding,
    pub anchor: LiveFindingAnchor,
}

/// Terminal status of an SSE pause-review stream (ADR 0013 / ADR 0014).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentReviewDoneStatus {
    Completed,
    Preempted,
    Paused,
}

/// Events streamed by `POST /api/v1/documents/{documentId}/reviews`.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentReviewEvent {
    Finding(Box<LiveReviewFinding>),
    AbReady(Box<PendingReviewAbComparison>),
    Done {
        status: DocumentReviewDoneStatus,
        findings_count: usize,
    },
    Error(ReplyError),
}

/// SSE subscriber stream for one pause review; dropping it cancels any
/// in-flight model call immediately.
pub struct DocumentReviewStream {
    rx: mpsc::Receiver<DocumentReviewEvent>,
}

impl DocumentReviewStream {
    pub fn from_receiver(rx: mpsc::Receiver<DocumentReviewEvent>) -> Self {
        Self { rx }
    }

    pub async fn recv(&mut self) -> Option<DocumentReviewEvent> {
        self.rx.recv().await
    }

    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<DocumentReviewEvent>> {
        self.rx.poll_recv(cx)
    }
}
