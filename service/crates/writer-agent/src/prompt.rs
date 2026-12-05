//! Product pair-writer prompt templates, registry, and prefix-cached message
//! assembly.
//!
//! Prompts live in `service/prompts/` (kept separate from coding-agent files)
//! and follow the `[system]` / `[user]` format used by `evals/prompts/`.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::reading::AssembledReading;
use crate::{HistoryRole, reading::strip_markdown_inline};

/// Name of ADR 0010's chosen conversation prompt.
pub const CONVERSATION_GROUNDED_NAME: &str = "conversation-grounded";

/// Name of ADR 0010's chosen short-pause background review prompt.
pub const PAUSE_REVIEW_PROMPT_NAME: &str = "pause-combined-focused";

/// Name of ADR 0010's chosen chapter-settled Story notes extraction prompt.
pub const STORY_NOTES_PROMPT_NAME: &str = "story-notes-focused";

/// Name of ADR 0010's chosen chapter-settled Timeline extraction prompt.
pub const TIMELINE_PROMPT_NAME: &str = "timeline-focused";

/// Name of ADR 0010's chosen chapter-settled Continuity check prompt.
pub const CONTINUITY_PROMPT_NAME: &str = "continuity-focused";

const CONVERSATION_GROUNDED_RAW: &str = include_str!("../../../prompts/conversation-grounded.txt");
const PAUSE_REVIEW_RAW: &str = include_str!("../../../prompts/pause-combined-focused.txt");
const STORY_NOTES_RAW: &str = include_str!("../../../prompts/story-notes-focused.txt");
const TIMELINE_RAW: &str = include_str!("../../../prompts/timeline-focused.txt");
const CONTINUITY_RAW: &str = include_str!("../../../prompts/continuity-focused.txt");

/// One message in a chat-completion request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptMessage {
    pub role: &'static str,
    pub content: String,
}

/// A parsed prompt template with its content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptTemplate {
    pub name: String,
    pub system: String,
    pub user: String,
    /// First 12 lowercase hex characters of the raw template file's SHA-256.
    pub digest: String,
    /// Full 64 lowercase hex characters of the raw template file's SHA-256.
    pub full_digest: String,
}

impl PromptTemplate {
    /// Parses a `[system]` + `[user]` template file and computes its 12-char
    /// and full 64-char SHA-256 digests over the exact raw UTF-8 bytes,
    /// matching `evals/`.
    pub fn parse(name: impl Into<String>, raw: &str) -> Result<Self, String> {
        let rest = raw
            .strip_prefix("[system]\n")
            .ok_or_else(|| "prompt must start with a [system] section".to_owned())?;
        let (system, user) = rest
            .split_once("\n[user]\n")
            .ok_or_else(|| "prompt must contain a [user] section after [system]".to_owned())?;

        let hash = Sha256::digest(raw.as_bytes());
        let mut full_digest = String::with_capacity(64);
        for byte in hash {
            let _ = write!(&mut full_digest, "{byte:02x}");
        }
        let digest = full_digest[..12].to_owned();

        Ok(Self {
            name: name.into(),
            system: system.trim().to_owned(),
            user: user.trim().to_owned(),
            digest,
            full_digest,
        })
    }

    /// Name and digest reported in `What it read` (`<name>@<digest>`).
    pub fn version(&self) -> String {
        format!("{}@{}", self.name, self.digest)
    }

    /// Renders `reading` and `request` into chat messages with the documents
    /// and living artifacts placed first so Ollama can reuse its KV cache on
    /// follow-up turns. Any revived-thread bounded diff is attached to the
    /// follow-up user message so later turns keep a byte-identical prefix.
    pub fn render_messages(&self, reading: &AssembledReading, request: &str) -> Vec<PromptMessage> {
        let documents = render_documents(reading);
        let selection_block = render_selection_finding_and_diff(
            reading.selection.as_deref(),
            reading.finding.as_ref(),
            reading.revival_diff.as_deref(),
        );
        let trimmed_request = request.trim();

        let mut messages = Vec::with_capacity(reading.history.len() + 2);
        messages.push(PromptMessage {
            role: "system",
            content: self.system.clone(),
        });

        if reading.history.is_empty() {
            messages.push(PromptMessage {
                role: "user",
                content: fill_user_template(
                    &self.user,
                    &documents,
                    &selection_block,
                    trimmed_request,
                ),
            });
            return messages;
        }

        // Place the open and added documents in the first user turn so the
        // entire `[system]` + `<document>` prefix stays byte-identical across
        // follow-up turns over an unchanged draft.
        let mut history = reading.history.iter().peekable();
        if history
            .peek()
            .is_some_and(|msg| msg.role == HistoryRole::Writer)
        {
            let first = history.next().expect("checked peek");
            messages.push(PromptMessage {
                role: "user",
                content: fill_user_template(&self.user, &documents, "", first.text.trim()),
            });
        } else {
            messages.push(PromptMessage {
                role: "user",
                content: format!("The writer is working on these documents:\n\n{documents}"),
            });
        }

        for msg in history {
            match msg.role {
                HistoryRole::Writer => messages.push(PromptMessage {
                    role: "user",
                    content: format!("The writer asks: {}", msg.text.trim()),
                }),
                HistoryRole::Assistant => messages.push(PromptMessage {
                    role: "assistant",
                    content: msg.text.clone(),
                }),
            }
        }

        let final_user = if selection_block.is_empty() {
            format!("The writer asks: {trimmed_request}")
        } else {
            format!(
                "{}\nThe writer asks: {trimmed_request}",
                selection_block.trim_start_matches('\n')
            )
        };
        messages.push(PromptMessage {
            role: "user",
            content: final_user,
        });

        messages
    }
    /// Renders a pause-triggered background review prompt with the document
    /// and changed paragraph(s) placed inside `<document>` and
    /// `<changed_paragraph>` blocks matching `evals/`.
    pub fn render_pause_review(
        &self,
        document_id: &str,
        title: &str,
        document_content: &str,
        changed_passages: &[&str],
    ) -> Vec<PromptMessage> {
        let documents = render_one_document(document_id, title, document_content);
        let changed_block = if changed_passages.is_empty() {
            String::new()
        } else {
            let joined = changed_passages
                .iter()
                .map(|p| strip_markdown_inline(p).trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            if joined.is_empty() {
                String::new()
            } else {
                format!(
                    "\nThe writer just edited this paragraph:\n<changed_paragraph>\n{joined}\n</changed_paragraph>\n"
                )
            }
        };
        let user = self
            .user
            .replace("{{documents}}", &documents)
            .replace("{{changed_paragraph}}", &changed_block);
        vec![
            PromptMessage {
                role: "system",
                content: self.system.clone(),
            },
            PromptMessage {
                role: "user",
                content: user,
            },
        ]
    }

    /// Renders a chapter-settled living-artifact extraction prompt (`story-notes`
    /// or `timeline`) with one `<document>` block.
    pub fn render_chapter_extraction(
        &self,
        document_id: &str,
        title: &str,
        document_content: &str,
    ) -> Vec<PromptMessage> {
        let document = render_one_document(document_id, title, document_content);
        let user = self
            .user
            .replace("{{document}}", &document)
            .replace("{{document_id}}", document_id)
            .replace("{{document_title}}", title);
        vec![
            PromptMessage {
                role: "system",
                content: self.system.clone(),
            },
            PromptMessage {
                role: "user",
                content: user,
            },
        ]
    }

    /// Renders the chapter-settled Continuity check prompt against merged Story
    /// notes and Timeline from the book.
    pub fn render_continuity_check(
        &self,
        document_id: &str,
        title: &str,
        document_content: &str,
        story_notes: &str,
        timeline: &str,
    ) -> Vec<PromptMessage> {
        let document = render_one_document(document_id, title, document_content);
        let user = self
            .user
            .replace("{{story_notes}}", story_notes)
            .replace("{{timeline}}", timeline)
            .replace("{{document}}", &document)
            .replace("{{document_id}}", document_id)
            .replace("{{document_title}}", title);
        vec![
            PromptMessage {
                role: "system",
                content: self.system.clone(),
            },
            PromptMessage {
                role: "user",
                content: user,
            },
        ]
    }
}

/// Central registry of product prompts (ADR 0013), embedded at compile time by
/// default and optionally overridden from `WRITER_PROMPTS_DIR` at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRegistry {
    conversation: PromptTemplate,
    pause_review: PromptTemplate,
    story_notes: PromptTemplate,
    timeline: PromptTemplate,
    continuity: PromptTemplate,
}

impl PromptRegistry {
    /// Loads every committed prompt template embedded via `include_str!`.
    pub fn embedded() -> Self {
        Self {
            conversation: conversation_grounded_prompt(),
            pause_review: pause_review_prompt(),
            story_notes: story_notes_prompt(),
            timeline: timeline_prompt(),
            continuity: continuity_prompt(),
        }
    }

    /// Loads and eagerly validates required prompts from `dir` (for
    /// `WRITER_PROMPTS_DIR`), returning a clear error naming the failing file
    /// if any template is missing, unreadable, or malformed.
    pub fn from_dir(dir: &Path) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!(
                "WRITER_PROMPTS_DIR '{}' is not a readable directory",
                dir.display()
            ));
        }
        let conversation = load_override_prompt(dir, CONVERSATION_GROUNDED_NAME)?;
        let load_optional = |name: &str, fallback: fn() -> PromptTemplate| {
            let path = dir.join(format!("{name}.txt"));
            if path.exists() {
                load_override_prompt(dir, name)
            } else {
                Ok(fallback())
            }
        };
        let pause_review = load_optional(PAUSE_REVIEW_PROMPT_NAME, pause_review_prompt)?;
        let story_notes = load_optional(STORY_NOTES_PROMPT_NAME, story_notes_prompt)?;
        let timeline = load_optional(TIMELINE_PROMPT_NAME, timeline_prompt)?;
        let continuity = load_optional(CONTINUITY_PROMPT_NAME, continuity_prompt)?;
        Ok(Self {
            conversation,
            pause_review,
            story_notes,
            timeline,
            continuity,
        })
    }

    /// The active conversation prompt template.
    pub fn conversation(&self) -> &PromptTemplate {
        &self.conversation
    }

    /// The active short-pause background review prompt template.
    pub fn pause_review(&self) -> &PromptTemplate {
        &self.pause_review
    }

    /// The active chapter-settled Story notes extraction prompt template.
    pub fn story_notes(&self) -> &PromptTemplate {
        &self.story_notes
    }

    /// The active chapter-settled Timeline extraction prompt template.
    pub fn timeline(&self) -> &PromptTemplate {
        &self.timeline
    }

    /// The active chapter-settled Continuity check prompt template.
    pub fn continuity(&self) -> &PromptTemplate {
        &self.continuity
    }
}

fn load_override_prompt(dir: &Path, name: &str) -> Result<PromptTemplate, String> {
    let path = dir.join(format!("{name}.txt"));
    let raw = fs::read_to_string(&path).map_err(|error| {
        format!(
            "WRITER_PROMPTS_DIR cannot read required prompt '{}': {error}",
            path.display()
        )
    })?;
    PromptTemplate::parse(name, &raw)
        .map_err(|reason| format!("invalid prompt '{}': {reason}", path.display()))
}

impl Default for PromptRegistry {
    fn default() -> Self {
        Self::embedded()
    }
}

/// Loads ADR 0010's built-in `conversation-grounded` prompt template.
pub fn conversation_grounded_prompt() -> PromptTemplate {
    PromptTemplate::parse(CONVERSATION_GROUNDED_NAME, CONVERSATION_GROUNDED_RAW)
        .expect("committed service/prompts/conversation-grounded.txt must be valid")
}

/// Loads ADR 0010's built-in short-pause background review prompt template.
pub fn pause_review_prompt() -> PromptTemplate {
    PromptTemplate::parse(PAUSE_REVIEW_PROMPT_NAME, PAUSE_REVIEW_RAW)
        .expect("committed service/prompts/pause-combined-focused.txt must be valid")
}

/// Loads ADR 0010's built-in chapter-settled Story notes prompt template.
pub fn story_notes_prompt() -> PromptTemplate {
    PromptTemplate::parse(STORY_NOTES_PROMPT_NAME, STORY_NOTES_RAW)
        .expect("committed service/prompts/story-notes-focused.txt must be valid")
}

/// Loads ADR 0010's built-in chapter-settled Timeline prompt template.
pub fn timeline_prompt() -> PromptTemplate {
    PromptTemplate::parse(TIMELINE_PROMPT_NAME, TIMELINE_RAW)
        .expect("committed service/prompts/timeline-focused.txt must be valid")
}

/// Loads ADR 0010's built-in chapter-settled Continuity check prompt template.
pub fn continuity_prompt() -> PromptTemplate {
    PromptTemplate::parse(CONTINUITY_PROMPT_NAME, CONTINUITY_RAW)
        .expect("committed service/prompts/continuity-focused.txt must be valid")
}

fn fill_user_template(template: &str, documents: &str, selection: &str, request: &str) -> String {
    template
        .replace("{{documents}}", documents)
        .replace("{{selection}}", selection)
        .replace("{{request}}", request)
}

fn render_documents(reading: &AssembledReading) -> String {
    let mut blocks =
        Vec::with_capacity(1 + reading.context_documents.len() + reading.artifacts.len());
    blocks.push(render_one_document(
        &reading.document_id,
        &reading.document_title,
        &reading.document_text,
    ));
    for doc in &reading.context_documents {
        blocks.push(render_one_document(
            &doc.document_id,
            &doc.title,
            &doc.content,
        ));
    }
    if !reading.artifacts.is_empty() {
        let mut inner = Vec::with_capacity(reading.artifacts.len());
        for artifact in &reading.artifacts {
            let safe_title = artifact.title.replace('"', "&quot;");
            let safe_kind = artifact.kind.replace('"', "&quot;");
            inner.push(format!(
                "<artifact kind=\"{safe_kind}\" title=\"{safe_title}\">\n{}\n</artifact>",
                artifact.content.trim()
            ));
        }
        blocks.push(format!("<artifacts>\n{}\n</artifacts>", inner.join("\n")));
    }
    blocks.join("\n\n")
}

fn render_one_document(id: &str, title: &str, text: &str) -> String {
    let safe_title = title.replace('"', "&quot;");
    let plain_text = strip_markdown_inline(text);
    format!(
        "<document id=\"{id}\" title=\"{safe_title}\">\n{}\n</document>",
        plain_text.trim()
    )
}

fn render_selection_finding_and_diff(
    selection: Option<&str>,
    finding: Option<&crate::FindingContext>,
    revival_diff: Option<&str>,
) -> String {
    let mut out = String::new();
    if let Some(pinned) = finding {
        out.push_str(&format!(
            "\nThe writer is discussing this {} finding:\n<finding>\nPassage: {}\nNote: {}\n</finding>\n",
            pinned.agent.trim(),
            pinned.quote.trim(),
            pinned.note.trim()
        ));
    }
    if let Some(diff) = revival_diff.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\n<draft-changes>\n{diff}\n</draft-changes>\n"));
    }
    if let Some(sel) = selection.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "\nThe writer has selected this passage:\n<selection>\n{sel}\n</selection>\n"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ChatTurnRequest, ContextDocument, DocumentInput, HistoryMessage, assemble_reading,
    };

    #[test]
    fn conversation_grounded_matches_adr_0010_digest() {
        let prompt = conversation_grounded_prompt();
        assert_eq!(prompt.name, "conversation-grounded");
        assert_eq!(prompt.digest, "c0a3c0b9f874");
        assert_eq!(prompt.version(), "conversation-grounded@c0a3c0b9f874");
        assert!(prompt.system.contains("Anchor every point to the draft"));
    }

    #[test]
    fn first_turn_renders_documents_selection_and_request() {
        let prompt = conversation_grounded_prompt();
        let req = ChatTurnRequest {
            message: "Give me some ideas about how I can improve this text".to_owned(),
            document: DocumentInput {
                document_id: "doc-1".to_owned(),
                title: "Chapter 1".to_owned(),
                content: "The lamp burned *low* above the harbor stones.\n".to_owned(),
                scope: None,
                cursor_offset: None,
            },
            selection: Some("The lamp burned low above the harbor stones.".to_owned()),
            finding: None,
            artifacts: vec![],
            context_documents: vec![ContextDocument {
                document_id: "doc-2".to_owned(),
                title: "Notes".to_owned(),
                content: "The ferry departs at dawn.".to_owned(),
            }],
            history: vec![],
            revival_diff: None,
        };
        let reading = assemble_reading(&req);
        let messages = prompt.render_messages(&reading, &req.message);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "system");
        assert_eq!(messages[1].role, "user");
        assert!(
            messages[1]
                .content
                .contains("<document id=\"doc-1\" title=\"Chapter 1\">\nThe lamp burned low above the harbor stones.\n</document>")
        );
        assert!(messages[1].content.contains(
            "<document id=\"doc-2\" title=\"Notes\">\nThe ferry departs at dawn.\n</document>"
        ));
        assert!(
            messages[1].content.contains(
                "<selection>\nThe lamp burned low above the harbor stones.\n</selection>"
            )
        );
        assert!(
            messages[1]
                .content
                .ends_with("The writer asks: Give me some ideas about how I can improve this text")
        );
    }

    #[test]
    fn followup_keeps_exact_first_turn_prefix_for_kv_cache_reuse() {
        let prompt = conversation_grounded_prompt();
        let doc = DocumentInput {
            document_id: "doc-1".to_owned(),
            title: "Chapter 1".to_owned(),
            content: "The lantern swayed above the harbor stones.".to_owned(),
            scope: None,
            cursor_offset: None,
        };

        let first_req = ChatTurnRequest {
            message: "How can I further develop this text?".to_owned(),
            document: doc.clone(),
            selection: None,
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history: vec![],
            revival_diff: None,
        };
        let first_reading = assemble_reading(&first_req);
        let first_messages = prompt.render_messages(&first_reading, &first_req.message);

        let followup_req = ChatTurnRequest {
            message: "What other ideas should I explore?".to_owned(),
            document: doc.clone(),
            selection: None,
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history: vec![
                HistoryMessage {
                    role: HistoryRole::Writer,
                    text: "How can I further develop this text?".to_owned(),
                },
                HistoryMessage {
                    role: HistoryRole::Assistant,
                    text: "1. Build on \"The lantern swayed above the harbor stones.\"".to_owned(),
                },
            ],
            revival_diff: None,
        };
        let followup_reading = assemble_reading(&followup_req);
        let followup_messages = prompt.render_messages(&followup_reading, &followup_req.message);

        assert_eq!(followup_messages.len(), 4);
        // System message and first user turn (holding the documents and first
        // question) are byte-for-byte identical, maximizing Ollama KV cache reuse.
        assert_eq!(followup_messages[0], first_messages[0]);
        assert_eq!(followup_messages[1], first_messages[1]);
        assert_eq!(followup_messages[2].role, "assistant");
        assert_eq!(
            followup_messages[3],
            PromptMessage {
                role: "user",
                content: "The writer asks: What other ideas should I explore?".to_owned(),
            }
        );

        // Revival diff attaches to the follow-up user message, keeping the
        // `[system]` + `<document>` initial prefix identical on later turns.
        let revived_req = ChatTurnRequest {
            revival_diff: Some(
                "Changes since the previous turn:\n+ Added paragraph: Fog rolled in.".to_owned(),
            ),
            ..followup_req
        };
        let revived_reading = assemble_reading(&revived_req);
        let revived_messages = prompt.render_messages(&revived_reading, &revived_req.message);
        assert_eq!(revived_messages[0], first_messages[0]);
        assert_eq!(revived_messages[1], first_messages[1]);
        assert!(revived_messages[3].content.contains("<draft-changes>"));
        assert!(revived_messages[3].content.contains("Fog rolled in."));
    }

    #[test]
    fn prompt_registry_loads_embedded_and_disk_overrides() {
        let embedded = PromptRegistry::embedded();
        assert_eq!(embedded.conversation().full_digest.len(), 64);
        assert_eq!(
            &embedded.conversation().full_digest[..12],
            embedded.conversation().digest
        );

        let dir = std::env::temp_dir().join(format!(
            "writer-prompt-registry-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("conversation-grounded.txt"),
            "[system]\nCustom system prompt.\n[user]\n{{documents}}\n{{selection}}\nThe writer asks: {{request}}\n",
        )
        .unwrap();

        let overridden = PromptRegistry::from_dir(&dir).unwrap();
        assert_eq!(overridden.conversation().system, "Custom system prompt.");
        assert_ne!(
            overridden.conversation().digest,
            embedded.conversation().digest
        );

        std::fs::write(dir.join("conversation-grounded.txt"), "not valid").unwrap();
        assert!(PromptRegistry::from_dir(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
