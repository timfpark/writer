//! Prompt catalog metadata, per-mode prompt selection DTOs, and validation
//! errors shared across agent contracts and implementations.

use writer_domain::AgentSettings;

/// Name of ADR 0010's chosen conversation prompt.
pub const CONVERSATION_GROUNDED_NAME: &str = "conversation-grounded";

/// Name of the concise conversation prompt template embedded in `service/prompts/`.
pub const CONVERSATION_CONCISE_NAME: &str = "conversation-concise";

/// Name of the sharp conversation prompt template embedded in `service/prompts/`.
pub const CONVERSATION_SHARP_NAME: &str = "conversation-sharp";

/// Name of ADR 0010's chosen short-pause background review prompt.
pub const PAUSE_REVIEW_PROMPT_NAME: &str = "pause-combined-focused";

/// Name of the stricter high-precision short-pause review prompt embedded in `service/prompts/`.
pub const PAUSE_REVIEW_STRICT_PROMPT_NAME: &str = "pause-combined-strict";

/// Name of ADR 0010's chosen chapter-settled Story notes extraction prompt.
pub const STORY_NOTES_PROMPT_NAME: &str = "story-notes-focused";

/// Name of ADR 0010's chosen chapter-settled Timeline extraction prompt.
pub const TIMELINE_PROMPT_NAME: &str = "timeline-focused";

/// Name of ADR 0010's chosen chapter-settled Continuity check prompt.
pub const CONTINUITY_PROMPT_NAME: &str = "continuity-focused";

/// Name of the stricter chapter-settled Continuity check prompt embedded in `service/prompts/`.
pub const CONTINUITY_STRICT_PROMPT_NAME: &str = "continuity-strict";

/// One message in a chat-completion request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptMessage {
    pub role: &'static str,
    pub content: String,
}

/// Execution mode that a prompt template serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PromptMode {
    Conversation,
    PauseReview,
    Review,
}

impl PromptMode {
    pub const fn json_pointer(self) -> &'static str {
        match self {
            Self::Conversation => "/conversation",
            Self::PauseReview => "/pauseReview",
            Self::Review => "/review",
        }
    }

    pub const fn default_name(self) -> &'static str {
        match self {
            Self::Conversation => CONVERSATION_GROUNDED_NAME,
            Self::PauseReview => PAUSE_REVIEW_PROMPT_NAME,
            Self::Review => CONTINUITY_PROMPT_NAME,
        }
    }
}

/// Where a cataloged prompt template was loaded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptSource {
    Embedded,
    Directory,
}

/// Zero-prose metadata for one available prompt template exposed via the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailablePromptInfo {
    pub name: String,
    pub digest: String,
    pub version: String,
    pub mode: PromptMode,
    pub source: PromptSource,
    pub is_default: bool,
}

/// Active per-mode prompt names held by the pair-writer coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSettings {
    pub conversation: String,
    pub pause_review: String,
    pub review: String,
}

impl Default for PromptSettings {
    fn default() -> Self {
        Self {
            conversation: CONVERSATION_GROUNDED_NAME.to_owned(),
            pause_review: PAUSE_REVIEW_PROMPT_NAME.to_owned(),
            review: CONTINUITY_PROMPT_NAME.to_owned(),
        }
    }
}

impl PromptSettings {
    pub fn for_mode(&self, mode: PromptMode) -> &str {
        match mode {
            PromptMode::Conversation => &self.conversation,
            PromptMode::PauseReview => &self.pause_review,
            PromptMode::Review => &self.review,
        }
    }

    pub fn set_mode(&mut self, mode: PromptMode, name: String) {
        match mode {
            PromptMode::Conversation => self.conversation = name,
            PromptMode::PauseReview => self.pause_review = name,
            PromptMode::Review => self.review = name,
        }
    }

    /// Updates persisted [`AgentSettings`] prompt overrides, clearing a mode
    /// back to `None` whenever it matches the default prompt.
    pub fn apply_persisted_update(
        &self,
        persisted: &mut AgentSettings,
        update: &PromptSettingsUpdate,
    ) {
        let override_value = |requested: &str, default: &str| -> Option<String> {
            if requested == default {
                None
            } else {
                Some(requested.to_owned())
            }
        };
        if let Some(ref prompt) = update.conversation {
            persisted.conversation_prompt = override_value(prompt, &self.conversation);
        }
        if let Some(ref prompt) = update.pause_review {
            persisted.pause_review_prompt = override_value(prompt, &self.pause_review);
        }
        if let Some(ref prompt) = update.review {
            persisted.review_prompt = override_value(prompt, &self.review);
        }
    }
}

/// Partial runtime prompt update submitted to `PUT /api/v1/pair-writer/prompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptSettingsUpdate {
    pub conversation: Option<String>,
    pub pause_review: Option<String>,
    pub review: Option<String>,
}

impl PromptSettingsUpdate {
    pub fn is_empty(&self) -> bool {
        self.conversation.is_none() && self.pause_review.is_none() && self.review.is_none()
    }

    pub fn iter(&self) -> impl Iterator<Item = (PromptMode, &str)> {
        [
            self.conversation
                .as_deref()
                .map(|p| (PromptMode::Conversation, p)),
            self.pause_review
                .as_deref()
                .map(|p| (PromptMode::PauseReview, p)),
            self.review.as_deref().map(|p| (PromptMode::Review, p)),
        ]
        .into_iter()
        .flatten()
    }
}

/// Active prompt metadata for one pair-writer mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModePromptInfo {
    pub prompt: String,
    pub default_prompt: String,
    pub digest: String,
    pub version: String,
    pub customized: bool,
}

/// All three modes' active prompt metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSettingsView {
    pub conversation: ModePromptInfo,
    pub pause_review: ModePromptInfo,
    pub review: ModePromptInfo,
}

/// Snapshot returned by `GET /api/v1/pair-writer/prompts` and
/// `PUT /api/v1/pair-writer/prompts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairWriterPromptsSnapshot {
    pub settings: PromptSettingsView,
    pub items: Vec<AvailablePromptInfo>,
}

/// Validation or persistence failure when updating active prompts at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptUpdateError {
    EmptyUpdate,
    InvalidPromptName { mode: PromptMode },
    PromptNotFound { mode: PromptMode },
    WrongMode { mode: PromptMode },
    Internal,
}
