//! Deterministic scripted pair-writer provider for tests and demonstrations.
//!
//! Derives advice-only numbered chat notes and schema-conformant structured
//! JSON completions (pause review, story notes, timeline, and continuity)
//! without requiring a live model runtime.

pub mod artifacts;
pub mod cloud;
pub mod review;

use std::cmp::Reverse;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;
use writer_agent_contract::{
    AgentFuture, AssembledReading, CONVERSATION_GROUNDED_NAME, CloudConsentSnapshot,
    InstalledModel, ModeReadiness, ModelChatRequest, ModelProvider, ModelReplyStream,
    ModelSettings, ModelStreamEvent, ModelStructuredRequest, PairWriterIssue, PairWriterModes,
    PairWriterRuntimes, PairWriterStatus, RawPowerReading, ReplyError, ReplyErrorKind,
    RuntimeReadiness, ScriptedStructuredHint, StructuredCompletion, agent_prompt_slug,
    model_matches,
};
use writer_domain::ModelLocality;

pub use artifacts::{
    ScriptedContinuityCandidate, scripted_check_continuity, scripted_check_continuity_for_variant,
    scripted_continuity_json, scripted_story_notes_json, scripted_timeline_json,
};
pub use cloud::{ScriptedCloudConfig, ScriptedCloudMode, ScriptedCloudProvider};
pub use review::{
    SCRIPTED_REVIEW_PROMPT_VERSION, scripted_review, scripted_review_for_variant,
    scripted_review_json,
};

/// Default model name reported in `What it read` by the scripted provider.
pub const DEFAULT_SCRIPTED_MODEL: &str = "scripted-pair-writer";

/// Behavior mode for [`ScriptedProvider`], allowing tests to exercise setup
/// and mid-stream failure states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptedMode {
    #[default]
    Ready,
    MissingModel,
    FailMidStream,
}

/// Pacing and mode configuration for [`ScriptedProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedConfig {
    /// Base delay before the first token on a first read (ADR 0010: ~2 s).
    pub first_token_delay: Duration,
    /// Additional delay per further 1,000 words on a first read (ADR 0010: ~3 s).
    pub per_1000_words_delay: Duration,
    /// Delay before the first token on a follow-up turn (ADR 0010: <1 s).
    pub followup_first_token_delay: Duration,
    /// Streaming rate in tokens per second (ADR 0010: ~30 tokens/s).
    pub tokens_per_second: u32,
    /// Delay before a scripted background review finishes (tests shorten this).
    pub review_delay: Duration,
    pub mode: ScriptedMode,
    pub model: String,
    /// Models advertised as available in scripted mode (tests and settings UI).
    pub available_models: Vec<String>,
}

impl Default for ScriptedConfig {
    fn default() -> Self {
        Self {
            first_token_delay: Duration::from_millis(2_000),
            per_1000_words_delay: Duration::from_millis(3_000),
            followup_first_token_delay: Duration::from_millis(450),
            tokens_per_second: 30,
            review_delay: Duration::from_millis(1_200),
            mode: ScriptedMode::Ready,
            model: DEFAULT_SCRIPTED_MODEL.to_owned(),
            available_models: vec![
                DEFAULT_SCRIPTED_MODEL.to_owned(),
                "gemma4:31b-mlx".to_owned(),
                "qwen3.8:27b-mlx".to_owned(),
                "muse-glimmer:30b-mlx".to_owned(),
            ],
        }
    }
}

impl ScriptedConfig {
    /// Returns the list of models currently advertised as installed.
    pub fn effective_available_models(&self) -> Vec<String> {
        if self.mode == ScriptedMode::MissingModel {
            return Vec::new();
        }
        let mut models = Vec::new();
        if !self.model.trim().is_empty() {
            models.push(self.model.clone());
        }
        for candidate in &self.available_models {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() && !models.iter().any(|existing| existing == trimmed) {
                models.push(trimmed.to_owned());
            }
        }
        models
    }

    fn mode_readiness(&self, model: &str, available: &[String]) -> ModeReadiness {
        if self.mode == ScriptedMode::MissingModel
            || !available.iter().any(|entry| model_matches(entry, model))
        {
            ModeReadiness {
                ready: false,
                model: Some(model.to_owned()),
                locality: ModelLocality::Local,
                provider: Some("scripted".to_owned()),
                sku: None,
                issue: Some(PairWriterIssue::ModelMissing),
                detail: Some(
                    "The configured pair-writer model is not installed. See service/README.md to configure the pair writer."
                        .to_owned(),
                ),
            }
        } else {
            ModeReadiness {
                ready: true,
                model: Some(model.to_owned()),
                locality: ModelLocality::Local,
                provider: Some("scripted".to_owned()),
                sku: None,
                issue: None,
                detail: None,
            }
        }
    }

    /// Computes the delay before the first token for a reading.
    pub fn first_token_wait(&self, total_words: usize, is_followup: bool) -> Duration {
        if is_followup {
            return self.followup_first_token_delay;
        }
        let extra_words = total_words.saturating_sub(1_000);
        let extra_ms =
            (extra_words as u128).saturating_mul(self.per_1000_words_delay.as_millis()) / 1_000;
        let extra_ms = u64::try_from(extra_ms).unwrap_or(u64::MAX);
        self.first_token_delay
            .saturating_add(Duration::from_millis(extra_ms))
    }

    pub(crate) fn token_interval(&self) -> Duration {
        Self::token_interval_for(self.tokens_per_second)
    }

    fn token_interval_for(tokens_per_second: u32) -> Duration {
        if tokens_per_second == 0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(1.0 / f64::from(tokens_per_second))
        }
    }
}

/// Deterministic scripted pair-writer provider.
#[derive(Debug, Clone)]
pub struct ScriptedProvider {
    config: ScriptedConfig,
    #[cfg(test)]
    active_generations: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ScriptedProvider {
    pub fn new(config: ScriptedConfig) -> Self {
        Self {
            config,
            #[cfg(test)]
            active_generations: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    pub fn config(&self) -> &ScriptedConfig {
        &self.config
    }

    #[cfg(test)]
    fn active_generations(&self) -> usize {
        self.active_generations
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
struct GenerationGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[cfg(test)]
impl Drop for GenerationGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ModelProvider for ScriptedProvider {
    fn provider_name(&self) -> Option<&'static str> {
        Some("scripted")
    }

    fn default_models(&self) -> ModelSettings {
        ModelSettings {
            conversation: Some(self.config.model.clone()),
            pause_review: Some(self.config.model.clone()),
            review: Some(self.config.model.clone()),
        }
    }

    fn status(&self) -> AgentFuture<'_, PairWriterStatus> {
        let defaults = self.default_models();
        let config = self.config.clone();
        Box::pin(async move { status_for_scripted(&config, &defaults) })
    }

    fn status_for<'a>(&'a self, models: &'a ModelSettings) -> AgentFuture<'a, PairWriterStatus> {
        let config = self.config.clone();
        let models = models.clone();
        Box::pin(async move { status_for_scripted(&config, &models) })
    }

    fn list_models(&self) -> AgentFuture<'_, Result<Vec<String>, ReplyError>> {
        let available = self.config.effective_available_models();
        Box::pin(async move { Ok(available) })
    }

    fn list_installed_models(&self) -> AgentFuture<'_, Result<Vec<InstalledModel>, ReplyError>> {
        let available = self.config.effective_available_models();
        Box::pin(async move {
            Ok(available
                .into_iter()
                .map(|name| InstalledModel {
                    name,
                    size_bytes: None,
                    family: None,
                    parameter_size: None,
                    quantization: None,
                    locality: ModelLocality::Local,
                    provider: Some("scripted".to_owned()),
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

    fn stream_chat(
        &self,
        request: ModelChatRequest,
    ) -> AgentFuture<'_, Result<ModelReplyStream, ReplyError>> {
        let config = self.config.clone();
        #[cfg(test)]
        let active_generations = std::sync::Arc::clone(&self.active_generations);
        Box::pin(async move {
            let model = request
                .model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| config.model.clone());
            let available = config.effective_available_models();
            if config.mode == ScriptedMode::MissingModel
                || !available.iter().any(|entry| model_matches(entry, &model))
            {
                return Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "The configured pair-writer model is not installed.".to_owned(),
                });
            }

            let (total_words, is_followup, reply_text) = match request.scripted_hint {
                Some(hint) => {
                    let is_followup = !hint.reading.history.is_empty();
                    let reply_text = compose_scripted_reply_for_variant(
                        &hint.message,
                        &hint.reading,
                        &model,
                        &config.model,
                        hint.prompt_name.as_deref(),
                    );
                    (hint.reading.total_words, is_followup, reply_text)
                }
                None => (
                    0,
                    request.messages.len() > 2,
                    "1. Consider tightening the opening beat to one concrete sensory detail."
                        .to_owned(),
                ),
            };
            let first_wait = request
                .scripted_override
                .and_then(|ov| ov.first_token_delay)
                .unwrap_or_else(|| config.first_token_wait(total_words, is_followup));
            let interval = request
                .scripted_override
                .and_then(|ov| ov.tokens_per_second)
                .map_or_else(
                    || config.token_interval(),
                    ScriptedConfig::token_interval_for,
                );
            let tokens = tokenize_for_stream(&reply_text);
            let fail_mid_stream = config.mode == ScriptedMode::FailMidStream;

            let (tx, rx) = mpsc::channel(16);
            #[cfg(test)]
            let _guard = {
                active_generations.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                GenerationGuard(active_generations)
            };
            tokio::spawn(async move {
                #[cfg(test)]
                let _task_guard = _guard;
                if !sleep_or_closed(&tx, first_wait).await {
                    return;
                }

                let fail_after = if fail_mid_stream {
                    Some(tokens.len().clamp(1, 4))
                } else {
                    None
                };

                for (index, token) in tokens.into_iter().enumerate() {
                    if tx.send(ModelStreamEvent::Delta(token)).await.is_err() {
                        return;
                    }
                    if fail_after == Some(index + 1) {
                        if !sleep_or_closed(&tx, interval).await {
                            return;
                        }
                        let _ = tx
                            .send(ModelStreamEvent::Error(ReplyError {
                                kind: ReplyErrorKind::UpstreamFailed,
                                detail:
                                    "The pair writer stopped responding before the reply finished."
                                        .to_owned(),
                            }))
                            .await;
                        return;
                    }
                    if !sleep_or_closed(&tx, interval).await {
                        return;
                    }
                }

                let _ = tx
                    .send(ModelStreamEvent::Done {
                        model,
                        metrics: None,
                    })
                    .await;
            });

            Ok(ModelReplyStream::from_receiver(rx))
        })
    }

    fn complete_structured(
        &self,
        request: ModelStructuredRequest,
    ) -> AgentFuture<'_, Result<StructuredCompletion, ReplyError>> {
        let config = self.config.clone();
        Box::pin(async move {
            let model = request
                .model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| config.model.clone());
            let available = config.effective_available_models();
            if config.mode == ScriptedMode::MissingModel
                || !available.iter().any(|entry| model_matches(entry, &model))
            {
                return Err(ReplyError {
                    kind: ReplyErrorKind::Unavailable,
                    detail: "The configured pair-writer model is not installed.".to_owned(),
                });
            }
            if !config.review_delay.is_zero() {
                tokio::time::sleep(config.review_delay).await;
            }
            if config.mode == ScriptedMode::FailMidStream {
                return Err(ReplyError {
                    kind: ReplyErrorKind::UpstreamFailed,
                    detail: "The pair writer stopped responding before the review finished."
                        .to_owned(),
                });
            }

            let content = match request.scripted_hint {
                Some(ScriptedStructuredHint::PauseReview {
                    request: review_req,
                    prompt_name,
                }) => {
                    scripted_review_json(&review_req, &model, &config.model, prompt_name.as_deref())
                }
                Some(ScriptedStructuredHint::StoryNotes { markdown, .. }) => {
                    scripted_story_notes_json(&markdown)
                }
                Some(ScriptedStructuredHint::Timeline { markdown, .. }) => {
                    scripted_timeline_json(&markdown)
                }
                Some(ScriptedStructuredHint::Continuity {
                    book_root_id,
                    document_id,
                    markdown,
                    merged_entries,
                    prompt_name,
                }) => scripted_continuity_json(
                    &book_root_id,
                    &document_id,
                    &markdown,
                    &merged_entries,
                    &model,
                    &config.model,
                    prompt_name.as_deref(),
                ),
                None => "{\"findings\":[]}".to_owned(),
            };

            Ok(StructuredCompletion {
                content,
                model,
                metrics: None,
            })
        })
    }

    fn uses_prompt_template(&self) -> bool {
        false
    }
}

fn status_for_scripted(config: &ScriptedConfig, models: &ModelSettings) -> PairWriterStatus {
    let available = config.effective_available_models();
    let conv_name = models
        .conversation
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&config.model);
    let pause_name = models
        .pause_review
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&config.model);
    let review_name = models
        .review
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&config.model);

    let conversation = config.mode_readiness(conv_name, &available);
    let pause_review = config.mode_readiness(pause_name, &available);
    let review = config.mode_readiness(review_name, &available);

    let ollama_readiness = if config.mode == ScriptedMode::MissingModel || available.is_empty() {
        RuntimeReadiness::model_missing(
            "The configured pair-writer model is not installed. See service/README.md to configure the pair writer.",
        )
    } else {
        RuntimeReadiness::ready()
    };

    PairWriterStatus {
        ready: conversation.ready,
        provider: Some("scripted".to_owned()),
        model: conversation.model.clone(),
        issue: conversation.issue,
        detail: conversation.detail.clone(),
        modes: PairWriterModes {
            conversation,
            pause_review,
            review,
        },
        runtimes: PairWriterRuntimes {
            ollama: ollama_readiness,
            proxy: RuntimeReadiness::not_configured(
                "Local cloud proxy is not configured. Set WRITER_PROXY_URL and WRITER_PROXY_API_KEY and run proxy/start to use cloud models.",
            ),
        },
        cloud_consent: CloudConsentSnapshot::ungranted(),
        paused: false,
        resume_anyway: false,
        power: RawPowerReading::default().evaluate_policy(false, false, false),
    }
}

pub(crate) async fn sleep_or_closed(tx: &mpsc::Sender<ModelStreamEvent>, delay: Duration) -> bool {
    if delay.is_zero() {
        return !tx.is_closed();
    }
    tokio::select! {
        biased;
        () = tx.closed() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

/// Strips simple Markdown inline emphasis/link markers so scripted quotes
/// match rendered editor plain text verbatim.
pub(crate) fn strip_markdown_inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '[' => {
                if let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']') {
                    let close_bracket = i + 1 + close_bracket;
                    if chars.get(close_bracket + 1) == Some(&'(')
                        && let Some(close_paren) =
                            chars[close_bracket + 2..].iter().position(|&c| c == ')')
                    {
                        let inner: String = chars[i + 1..close_bracket].iter().collect();
                        out.push_str(&strip_markdown_inline(&inner));
                        i = close_bracket + 2 + close_paren + 1;
                        continue;
                    }
                }
                out.push('[');
                i += 1;
            }
            '*' | '_' | '`' => {
                i += 1;
            }
            '\\' if i + 1 < chars.len() => {
                out.push(chars[i + 1]);
                i += 2;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// Formats a word count with ASCII comma grouping (e.g. `1,200 words`).
pub(crate) fn format_words(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        let remaining = digits.len() - idx;
        if idx > 0 && remaining.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if count == 1 {
        format!("{out} word")
    } else {
        format!("{out} words")
    }
}

/// Splits `text` into word-sized tokens while preserving exact whitespace and
/// newlines so concatenating every token reproduces `text` verbatim.
pub(crate) fn tokenize_for_stream(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut seen_non_ws = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            current.push(ch);
            if seen_non_ws {
                tokens.push(std::mem::take(&mut current));
                seen_non_ws = false;
            }
        } else {
            seen_non_ws = true;
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Extracts clean verbatim sentences from Markdown prose, stripping block and
/// inline formatting markers so each quote matches rendered editor text.
fn extract_sentences(markdown: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut in_code_fence = false;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence || trimmed.is_empty() || trimmed == "---" || trimmed == "***" {
            continue;
        }
        let cleaned = strip_block_prefix(trimmed);
        let plain = strip_markdown_inline(cleaned).trim().to_owned();
        if plain.is_empty() {
            continue;
        }

        for piece in split_sentences(&plain) {
            let candidate = piece.trim();
            if candidate.len() >= 12
                && !candidate.contains('"')
                && !sentences.iter().any(|existing| existing == candidate)
            {
                sentences.push(candidate.to_owned());
            }
        }
    }
    sentences
}

fn strip_block_prefix(line: &str) -> &str {
    let line = line.trim_start_matches('#').trim_start();
    let line = line.strip_prefix("> ").unwrap_or(line);
    let line = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .unwrap_or(line);
    line.trim()
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if (b == b'.' || b == b'!' || b == b'?')
            && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace())
        {
            result.push(text[start..=i].trim().to_owned());
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            start = i;
            continue;
        }
        i += 1;
    }
    if start < text.len() {
        let tail = text[start..].trim();
        if !tail.is_empty() {
            result.push(tail.to_owned());
        }
    }
    result
}

/// Builds a concise italicized alternative derived deterministically from a
/// quoted sentence without copying verbatim.
fn brief_alternative(sentence: &str, variant: usize) -> String {
    let words: Vec<&str> = sentence.split_whitespace().collect();
    let subject = words
        .iter()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
        .to_owned();
    let subject = if subject.is_empty() {
        "the opening beat".to_owned()
    } else {
        subject
    };
    match variant % 3 {
        0 => format!("*{subject}, pared back to one concrete detail*"),
        1 => format!("*{subject}, with the physical pause made explicit*"),
        _ => format!("*{subject}, held a beat longer before the turn*"),
    }
}

/// Derives a deterministic, advice-only numbered reply, subtly varying phrasing
/// across distinct `(model, prompt)` variants without ever naming the model or
/// prompt so blind A/B comparisons remain genuinely blind.
pub(crate) fn compose_scripted_reply_for_variant(
    message: &str,
    reading: &AssembledReading,
    model: &str,
    default_model: &str,
    prompt_name: Option<&str>,
) -> String {
    let is_default_model = model == default_model;
    let is_default_prompt =
        prompt_name.is_none() || prompt_name == Some(CONVERSATION_GROUNDED_NAME);
    if is_default_model && is_default_prompt {
        return compose_scripted_reply(message, reading);
    }

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(model.as_bytes());
    hasher.update(b"\0");
    hasher.update(prompt_name.unwrap_or("default").as_bytes());
    let digest = hasher.finalize();
    let style = digest[0] % 3;

    let doc_sentences = extract_sentences(&reading.document_text);
    let selection_sentences = reading
        .selection
        .as_deref()
        .map(extract_sentences)
        .unwrap_or_default();
    let quote = selection_sentences
        .first()
        .or_else(|| doc_sentences.first())
        .cloned();

    match (quote, style) {
        (Some(q), 0) => format!(
            "1. In \"{q}\", trim the explanatory beat and let the physical gesture carry the tension, such as {}.\n2. Hold the turn one sentence later so the scene's quieter pressure registers before the character reacts.",
            brief_alternative(&q, 1)
        ),
        (Some(q), 1) => format!(
            "1. Anchor the scene's pacing around \"{q}\" by contrasting its stillness with one sharper sensory detail, like {}.\n2. Test cutting the transitional phrase right after it so the dialogue or action lands directly.",
            brief_alternative(&q, 2)
        ),
        (Some(q), _) => format!(
            "1. \"{q}\" sets the register clearly; tighten the surrounding beat so that image carries the paragraph, for instance {}.\n2. Surface the unspoken stake in the next line rather than naming the feeling outright.",
            brief_alternative(&q, 0)
        ),
        (None, 0) => {
            "1. Open on one concrete physical action to establish the room before explaining the stake."
                .to_owned()
        }
        (None, 1) => {
            "1. Trim the setup sentence and start directly on the moment of friction.".to_owned()
        }
        (None, _) => {
            "1. Keep the scene grounded in a single sensory detail and let the subtext carry the turn."
                .to_owned()
        }
    }
}

/// Derives a deterministic, advice-only numbered reply from the writer's
/// message and the turn's reading.
pub fn compose_scripted_reply(message: &str, reading: &AssembledReading) -> String {
    let lower = message.to_lowercase();
    let selection_sentences = reading
        .selection
        .as_deref()
        .map(extract_sentences)
        .unwrap_or_default();
    let doc_sentences = extract_sentences(&reading.document_text);

    let mut quotes: Vec<String> = Vec::new();
    if let Some(ref sel) = reading.selection {
        let plain_sel = strip_markdown_inline(sel).trim().to_owned();
        if let Some(first) = selection_sentences.first() {
            quotes.push(first.clone());
        } else if !plain_sel.is_empty() && !plain_sel.contains('"') {
            quotes.push(plain_sel);
        }
    }
    for s in &doc_sentences {
        if quotes.len() >= 3 {
            break;
        }
        if !quotes.iter().any(|existing| existing == s) {
            quotes.push(s.clone());
        }
    }

    let mut notes = Vec::new();
    if let Some(ref pinned) = reading.finding {
        let pinned_quote = strip_markdown_inline(&pinned.quote).trim().to_owned();
        if !pinned_quote.is_empty() && !pinned_quote.contains('"') {
            let alt = brief_alternative(&pinned_quote, 0);
            notes.push(format!(
                "1. On the {} note for \"{pinned_quote}\", consider keeping the intent while trying a sharper turn such as {alt}.",
                pinned.agent
            ));
            notes.push(
                "2. Check how the sentence immediately before and after this passage sets up the rhythm before revising."
                    .to_owned(),
            );
        }
    }

    if !notes.is_empty() {
        // Finding-grounded notes already populated.
    } else if quotes.is_empty() {
        notes.push(
            "1. The draft is currently light on prose; try opening on one concrete sensory beat, such as *a door latch clicking shut before anyone speaks*."
                .to_owned(),
        );
        notes.push(
            "2. Once a first paragraph is on the page, select a line or ask again for tighter pacing and phrasing notes."
                .to_owned(),
        );
    } else if reading.selection.is_some() {
        let q1 = &quotes[0];
        let alt1 = brief_alternative(q1, 0);
        notes.push(format!(
            "1. In \"{q1}\", tightening the cadence around the main image keeps the focus sharp; for instance, {alt1}."
        ));
        if let Some(q2) = quotes.get(1) {
            let alt2 = brief_alternative(q2, 1);
            notes.push(format!(
                "2. Looking at how the passage connects to \"{q2}\", echoing one tactile detail across both lines strengthens the transition, such as {alt2}."
            ));
        } else {
            notes.push(
                "2. Check whether the sentence straight after this selection releases the tension too quickly or earns a brief pause."
                    .to_owned(),
            );
        }
    } else if lower.contains("develop") || lower.contains("further") {
        let q1 = &quotes[0];
        let alt1 = brief_alternative(q1, 1);
        notes.push(format!(
            "1. Around \"{q1}\", there is room to show what is at stake in the moment rather than moving past it quickly; consider a beat like {alt1}."
        ));
        if let Some(q2) = quotes.get(1) {
            let alt2 = brief_alternative(q2, 2);
            notes.push(format!(
                "2. Build out the consequence implied by \"{q2}\" so the reader feels the turn before the next paragraph, for example {alt2}."
            ));
        }
    } else if lower.contains("other ideas") || lower.contains("explore") {
        let q1 = &quotes[0];
        let alt1 = brief_alternative(q1, 2);
        notes.push(format!(
            "1. Starting from \"{q1}\", try testing the opposite expectation for what happens next, such as {alt1}."
        ));
        if let Some(q2) = quotes.get(1) {
            let alt2 = brief_alternative(q2, 0);
            notes.push(format!(
                "2. Revisit \"{q2}\" from a slightly tighter point of view to see what details change, for instance {alt2}."
            ));
        }
    } else {
        let q1 = &quotes[0];
        let alt1 = brief_alternative(q1, 0);
        notes.push(format!(
            "1. In \"{q1}\", trimming one modifier and grounding the action in a single physical detail would tighten the line; try {alt1}."
        ));
        if let Some(q2) = quotes.get(1) {
            let alt2 = brief_alternative(q2, 1);
            notes.push(format!(
                "2. Around \"{q2}\", check whether the rhythm speeds up too early; a firmer beat such as {alt2} keeps the scene steady."
            ));
        }
        if let Some(q3) = quotes.get(2) {
            let alt3 = brief_alternative(q3, 2);
            notes.push(format!(
                "3. For \"{q3}\", make sure the closing emphasis lands on the strongest noun, for example {alt3}."
            ));
        }
    }

    if !reading.context_documents.is_empty() {
        let titles: Vec<&str> = reading
            .context_documents
            .iter()
            .map(|doc| doc.title.as_str())
            .collect();
        let next_num = notes.len() + 1;
        notes.push(format!(
            "{next_num}. Comparing against {}, keep the shared details and timeline aligned before revising the transition; try *anchoring one recurring detail between both drafts*.",
            titles.join(", ")
        ));
    }

    notes.join("\n")
}

/// Serializes pause-review findings as schema-conformant JSON for
/// `ModelProvider::complete_structured`.
pub(crate) fn serialize_pause_findings(
    document_id: &str,
    mut items: Vec<writer_agent_contract::ReviewFinding>,
) -> String {
    items.sort_by_key(|item| Reverse(item.confidence));
    let findings: Vec<serde_json::Value> = items
        .into_iter()
        .map(|item| {
            json!({
                "kind": agent_prompt_slug(item.agent.background_agent()),
                "text": item.note,
                "passages": [{
                    "document": document_id,
                    "quote": item.anchor.quote,
                }],
            })
        })
        .collect();
    json!({ "findings": findings }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use writer_agent_contract::{
        HistoryMessage, HistoryRole, ReadingScope, ReviewPassageInput, ReviewRequest,
        ScriptedChatHint, ScriptedStreamOverride,
    };

    fn fast_config(mode: ScriptedMode) -> ScriptedConfig {
        ScriptedConfig {
            first_token_delay: Duration::from_millis(1),
            per_1000_words_delay: Duration::ZERO,
            followup_first_token_delay: Duration::from_millis(1),
            tokens_per_second: 0,
            review_delay: Duration::from_millis(1),
            mode,
            model: DEFAULT_SCRIPTED_MODEL.to_owned(),
            ..ScriptedConfig::default()
        }
    }

    fn sample_reading(selection: Option<String>, history: Vec<HistoryMessage>) -> AssembledReading {
        AssembledReading {
            document_id: "doc-1".to_owned(),
            document_title: "Chapter 1".to_owned(),
            document_text: "The keeper climbed the stairs twice before lighting the lamp.\n\nCold rain ticked against the glass while the harbor went dark.\n".to_owned(),
            document_scope: ReadingScope::Whole,
            document_words: 22,
            selection,
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history,
            revival_diff: None,
            dropped_history_turns: 0,
            sources: vec![],
            total_words: 22,
        }
    }

    fn sample_chat_request(
        selection: Option<String>,
        history: Vec<HistoryMessage>,
    ) -> ModelChatRequest {
        ModelChatRequest {
            model: None,
            messages: vec![],
            num_ctx: 8_192,
            max_completion_tokens: None,
            run_id: None,
            scripted_hint: Some(ScriptedChatHint {
                message: "Give me some ideas about how I can improve this text".to_owned(),
                reading: sample_reading(selection, history),
                prompt_name: None,
            }),
            scripted_override: None,
        }
    }

    #[tokio::test]
    async fn streams_deterministic_advice_quoting_the_document() {
        let provider = ScriptedProvider::new(fast_config(ScriptedMode::Ready));
        assert!(provider.status().await.ready);

        let mut stream = provider
            .stream_chat(sample_chat_request(None, vec![]))
            .await
            .unwrap();
        let mut text = String::new();
        let mut done_model = None;
        while let Some(event) = stream.recv().await {
            match event {
                ModelStreamEvent::Delta(chunk) => text.push_str(&chunk),
                ModelStreamEvent::Done { model, .. } => done_model = Some(model),
                ModelStreamEvent::Error(err) => panic!("unexpected error: {err:?}"),
            }
        }

        assert!(
            text.contains("\"The keeper climbed the stairs twice before lighting the lamp.\""),
            "reply: {text}"
        );
        assert!(
            text.contains("\"Cold rain ticked against the glass while the harbor went dark.\""),
            "reply: {text}"
        );
        assert!(
            text.contains('*'),
            "expected italicized alternative: {text}"
        );
        assert_eq!(done_model.as_deref(), Some(DEFAULT_SCRIPTED_MODEL));
    }

    #[tokio::test]
    async fn missing_model_mode_reports_not_ready_and_rejects_reply() {
        let provider = ScriptedProvider::new(fast_config(ScriptedMode::MissingModel));
        let status = provider.status().await;
        assert!(!status.ready);
        assert_eq!(status.issue, Some(PairWriterIssue::ModelMissing));

        let err = provider
            .stream_chat(sample_chat_request(None, vec![]))
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, ReplyErrorKind::Unavailable);
    }

    #[tokio::test]
    async fn fail_mid_stream_emits_deltas_then_error() {
        let provider = ScriptedProvider::new(fast_config(ScriptedMode::FailMidStream));
        let mut stream = provider
            .stream_chat(sample_chat_request(None, vec![]))
            .await
            .unwrap();
        let mut deltas = 0usize;
        let mut error = None;
        while let Some(event) = stream.recv().await {
            match event {
                ModelStreamEvent::Delta(_) => deltas += 1,
                ModelStreamEvent::Error(err) => error = Some(err),
                ModelStreamEvent::Done { .. } => panic!("expected error before done"),
            }
        }
        assert!(deltas >= 1);
        assert_eq!(error.unwrap().kind, ReplyErrorKind::UpstreamFailed);
    }

    #[test]
    fn default_pacing_matches_adr_0010_targets() {
        let config = ScriptedConfig::default();
        assert_eq!(
            config.first_token_wait(500, false),
            Duration::from_millis(2_000)
        );
        assert_eq!(
            config.first_token_wait(3_000, false),
            Duration::from_millis(8_000)
        );
        assert!(config.first_token_wait(5_000, true) < Duration::from_secs(1));
        assert_eq!(config.tokens_per_second, 30);
    }

    #[tokio::test]
    async fn dropping_stream_stops_generation_immediately() {
        let provider = ScriptedProvider::new(ScriptedConfig {
            first_token_delay: Duration::from_secs(60),
            ..ScriptedConfig::default()
        });
        let stream = provider
            .stream_chat(sample_chat_request(None, vec![]))
            .await
            .unwrap();
        assert_eq!(provider.active_generations(), 1);
        drop(stream);
        tokio::time::timeout(Duration::from_millis(500), async {
            while provider.active_generations() > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("producer task should exit immediately when stream is dropped");

        let mid_provider = ScriptedProvider::new(ScriptedConfig {
            first_token_delay: Duration::ZERO,
            per_1000_words_delay: Duration::ZERO,
            tokens_per_second: 1,
            ..ScriptedConfig::default()
        });
        let mut mid_stream = mid_provider
            .stream_chat(sample_chat_request(None, vec![]))
            .await
            .unwrap();
        assert!(matches!(
            mid_stream.recv().await,
            Some(ModelStreamEvent::Delta(_))
        ));
        assert_eq!(mid_provider.active_generations(), 1);
        drop(mid_stream);
        tokio::time::timeout(Duration::from_millis(500), async {
            while mid_provider.active_generations() > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("producer task should exit immediately when dropped mid-stream");
    }

    #[tokio::test]
    async fn followup_turn_uses_history_and_selection() {
        let provider = ScriptedProvider::new(fast_config(ScriptedMode::Ready));
        let mut stream = provider
            .stream_chat(sample_chat_request(
                Some("Cold rain ticked against the glass".to_owned()),
                vec![HistoryMessage {
                    role: HistoryRole::Writer,
                    text: "Earlier question".to_owned(),
                }],
            ))
            .await
            .unwrap();
        let mut text = String::new();
        while let Some(event) = stream.recv().await {
            if let ModelStreamEvent::Delta(chunk) = event {
                text.push_str(&chunk);
            }
        }
        assert!(
            text.contains("\"Cold rain ticked against the glass\""),
            "reply: {text}"
        );
    }

    #[tokio::test]
    async fn per_request_scripted_override_throttles_without_changing_defaults() {
        let base_config = fast_config(ScriptedMode::Ready);
        let provider = ScriptedProvider::new(base_config.clone());
        let mut throttled = provider
            .stream_chat(ModelChatRequest {
                model: None,
                messages: vec![],
                num_ctx: 4096,
                max_completion_tokens: None,
                run_id: None,
                scripted_hint: None,
                scripted_override: Some(ScriptedStreamOverride {
                    first_token_delay: Some(Duration::from_millis(60)),
                    tokens_per_second: Some(0),
                }),
            })
            .await
            .unwrap();
        let started = std::time::Instant::now();
        let first = throttled.recv().await;
        assert!(matches!(first, Some(ModelStreamEvent::Delta(_))));
        assert!(
            started.elapsed() >= Duration::from_millis(45),
            "expected per-request first-token delay override, elapsed {:?}",
            started.elapsed()
        );
        while throttled.recv().await.is_some() {}

        assert_eq!(
            provider.config.first_token_delay,
            base_config.first_token_delay
        );
        assert_eq!(
            provider.config.tokens_per_second,
            base_config.tokens_per_second
        );
        let mut unthrottled = provider
            .stream_chat(ModelChatRequest {
                model: None,
                messages: vec![],
                num_ctx: 4096,
                max_completion_tokens: None,
                run_id: None,
                scripted_hint: None,
                scripted_override: None,
            })
            .await
            .unwrap();
        let default_started = std::time::Instant::now();
        let first_default = unthrottled.recv().await;
        assert!(matches!(first_default, Some(ModelStreamEvent::Delta(_))));
        assert!(
            default_started.elapsed() < Duration::from_millis(45),
            "expected subsequent default request to stay unthrottled, elapsed {:?}",
            default_started.elapsed()
        );
    }

    #[tokio::test]
    async fn complete_structured_returns_schema_conformant_pause_review_json() {
        let provider = ScriptedProvider::new(fast_config(ScriptedMode::Ready));
        let completion = provider
            .complete_structured(ModelStructuredRequest {
                model: None,
                messages: vec![],
                schema: serde_json::json!({}),
                num_ctx: 4096,
                num_predict: 2048,
                think_override: None,
                run_id: None,
                scripted_hint: Some(ScriptedStructuredHint::PauseReview {
                    request: ReviewRequest {
                        document_id: "doc-1".to_owned(),
                        title: "Chapter 1".to_owned(),
                        passages: vec![ReviewPassageInput {
                            passage_id: "p1".to_owned(),
                            index: 0,
                            text: "The harbor felt very dark beneath the low pier.".to_owned(),
                            content_hash: "h-0".to_owned(),
                        }],
                        document_word_count: Some(9),
                    },
                    prompt_name: None,
                }),
            })
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&completion.content).unwrap();
        let findings = parsed["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["kind"], "weak-prose");
        assert_eq!(findings[0]["passages"][0]["quote"], "very dark");
    }
}
