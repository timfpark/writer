//! Structured pause-review JSON schema, response parsing, quote anchoring, and
//! Markdown block splitting (ADR 0011 and ADR 0013).
//!
//! Anchors use UTF-16 code-unit offsets within each passage's plain text
//! alongside exact verbatim quotes so the webapp can resolve them directly to
//! ProseMirror positions without UTF-8/UTF-16 skew.

use sha2::{Digest, Sha256};
use writer_agent_contract::agent_prompt_slug;
use writer_kit::sha256_hex;

pub(crate) fn byte_to_utf16(text: &str, byte_offset: usize) -> u32 {
    let count = text[..byte_offset]
        .chars()
        .map(char::len_utf16)
        .sum::<usize>();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Deterministic v5-style UUID derived from `(agent, passage_key, quote)`.
pub(crate) fn deterministic_uuid_v5(namespace: &str, key: &str, quote: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update([0]);
    hasher.update(key.as_bytes());
    hasher.update([0]);
    hasher.update(quote.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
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

/// Structured JSON Schema passed to Ollama `/api/chat` `format` for pause agents.
pub fn pause_findings_schema(agents: &[writer_domain::BackgroundAgent]) -> serde_json::Value {
    let kinds: Vec<&'static str> = agents.iter().copied().map(agent_prompt_slug).collect();
    serde_json::json!({
        "type": "object",
        "properties": {
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": kinds },
                        "text": { "type": "string" },
                        "passages": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "document": { "type": "string" },
                                    "quote": { "type": "string" }
                                },
                                "required": ["document", "quote"]
                            }
                        }
                    },
                    "required": ["kind", "text", "passages"]
                }
            }
        },
        "required": ["findings"]
    })
}

/// One parsed finding emitted by a structured model completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedModelFinding {
    pub agent: writer_domain::BackgroundAgent,
    pub text: String,
    pub quotes: Vec<(String, String)>,
}

/// Parses structured findings JSON from a model completion, tolerating optional
/// code fences and ignoring findings outside `allowed`.
pub fn parse_structured_findings(
    raw: &str,
    allowed: &[writer_domain::BackgroundAgent],
) -> Result<Vec<ParsedModelFinding>, String> {
    #[derive(serde::Deserialize)]
    struct WireDoc {
        findings: Vec<WireFinding>,
    }
    #[derive(serde::Deserialize)]
    struct WireFinding {
        kind: String,
        text: String,
        passages: Vec<WirePassage>,
    }
    #[derive(serde::Deserialize)]
    struct WirePassage {
        #[serde(default)]
        document: String,
        quote: String,
    }

    let trimmed = raw.trim();
    let body = if let Some(inner) = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
    {
        inner.trim()
    } else {
        trimmed
    };

    let parsed: WireDoc = serde_json::from_str(body)
        .or_else(|err| {
            // Fall back to decoding the first JSON object if trailing tokens exist.
            let start = body.find('{').ok_or_else(|| err.to_string())?;
            let mut deserializer = serde_json::Deserializer::from_str(&body[start..]);
            serde::Deserialize::deserialize(&mut deserializer).map_err(|e| e.to_string())
        })
        .map_err(|_| "invalid structured findings JSON".to_owned())?;

    let mut out = Vec::new();
    for item in parsed.findings {
        let Some(agent) = writer_domain::BackgroundAgent::parse(item.kind.trim()) else {
            continue;
        };
        if !allowed.contains(&agent) {
            continue;
        }
        let text = item.text.trim().to_owned();
        if text.is_empty() {
            continue;
        }
        let quotes: Vec<(String, String)> = item
            .passages
            .into_iter()
            .filter_map(|p| {
                let q = p.quote.trim().to_owned();
                if q.is_empty() {
                    None
                } else {
                    Some((p.document.trim().to_owned(), q))
                }
            })
            .collect();
        if quotes.is_empty() {
            continue;
        }
        out.push(ParsedModelFinding {
            agent,
            text,
            quotes,
        });
    }
    Ok(out)
}

/// Locates `quote` inside `haystack` (exact first, then typography- and
/// whitespace-normalized) and returns `(utf16_start, utf16_end, exact_slice)`.
pub fn resolve_quote_in_text(haystack: &str, quote: &str) -> Option<(u32, u32, String)> {
    let trimmed = quote.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(byte_start) = haystack.find(trimmed) {
        let byte_end = byte_start + trimmed.len();
        return Some((
            byte_to_utf16(haystack, byte_start),
            byte_to_utf16(haystack, byte_end),
            haystack[byte_start..byte_end].to_owned(),
        ));
    }

    // Typography- and whitespace-normalized search mapping back to exact byte indices.
    let (norm_hay, hay_map) = normalize_with_byte_map(haystack);
    let (norm_q, _) = normalize_with_byte_map(trimmed);
    if norm_q.is_empty() {
        return None;
    }
    let norm_start = norm_hay.find(&norm_q)?;
    let norm_end = norm_start + norm_q.len();
    let byte_start = *hay_map.get(norm_start)?;
    let byte_end = *hay_map.get(norm_end)?;
    if byte_start >= byte_end || byte_end > haystack.len() {
        return None;
    }
    Some((
        byte_to_utf16(haystack, byte_start),
        byte_to_utf16(haystack, byte_end),
        haystack[byte_start..byte_end].to_owned(),
    ))
}

fn normalize_with_byte_map(text: &str) -> (String, Vec<usize>) {
    let mut norm = String::with_capacity(text.len());
    // `map[i]` is the byte index in `text` where `norm.as_bytes()[i]` begins;
    // `map[norm.len()]` is the end byte offset of the last emitted character.
    let mut map: Vec<usize> = Vec::with_capacity(text.len() + 1);
    let mut prev_ws = true;
    let mut last_end = 0usize;

    for (idx, ch) in text.char_indices() {
        let ch_end = idx + ch.len_utf8();
        if ch.is_whitespace() || ch == '\u{00a0}' {
            if !prev_ws && !norm.is_empty() {
                norm.push(' ');
                map.push(idx);
                prev_ws = true;
                last_end = ch_end;
            }
            continue;
        }
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            other => other,
        };
        for lower in mapped.to_lowercase() {
            let start_len = norm.len();
            norm.push(lower);
            for _ in start_len..norm.len() {
                map.push(idx);
            }
        }
        prev_ws = false;
        last_end = ch_end;
    }

    if norm.ends_with(' ') {
        norm.pop();
        map.pop();
    }
    map.push(last_end);
    (norm, map)
}

/// One top-level block split out of Markdown for scene-wide anchoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentBlock {
    pub index: u32,
    pub scene_index: usize,
    pub block_kind: writer_domain::BlockKind,
    pub plain_text: String,
    pub content_hash: String,
}

fn is_thematic_break(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1usize;
    for ch in chars {
        if ch != first {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn strip_atx_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.is_empty() {
        return Some("");
    }
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let inner = rest.trim();
    let without_closing = inner.trim_end_matches('#');
    if without_closing.is_empty() {
        Some("")
    } else if without_closing.len() < inner.len() && without_closing.ends_with([' ', '\t']) {
        Some(without_closing.trim_end())
    } else {
        Some(inner)
    }
}

fn strip_list_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some(rest);
        }
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(after);
        }
    }
    None
}

fn strip_blockquote_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

/// Splits Markdown into top-level blocks matching ADR 0013's `BlockKind` and
/// the webapp's ProseMirror scene numbering (headings and horizontal rules
/// start a new scene when they are not the first top-level block).
pub fn split_document_blocks(markdown: &str) -> Vec<DocumentBlock> {
    let mut blocks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut in_fence = false;
    let mut fence_lines: Vec<&str> = Vec::new();
    let mut raw_index: u32 = 0;
    let mut scene_index: usize = 0;

    let flush_prose = |lines: &mut Vec<&str>,
                       blocks: &mut Vec<DocumentBlock>,
                       raw_index: &mut u32,
                       scene_index: usize| {
        if lines.is_empty() {
            return;
        }
        let non_empty: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if non_empty.is_empty() {
            lines.clear();
            return;
        }
        let (block_kind, raw_text) = if non_empty
            .iter()
            .all(|l| strip_blockquote_marker(l).is_some())
        {
            let stripped: Vec<&str> = non_empty
                .iter()
                .filter_map(|l| strip_blockquote_marker(l))
                .collect();
            (writer_domain::BlockKind::Other, stripped.join("\n"))
        } else if non_empty
            .first()
            .is_some_and(|l| strip_list_marker(l).is_some())
        {
            let stripped: Vec<&str> = non_empty
                .iter()
                .map(|l| strip_list_marker(l).unwrap_or_else(|| l.trim_start()))
                .collect();
            (writer_domain::BlockKind::Other, stripped.join("\n"))
        } else if non_empty[0].trim_start().starts_with('|') {
            (writer_domain::BlockKind::Other, non_empty.join("\n"))
        } else {
            (writer_domain::BlockKind::Paragraph, non_empty.join("\n"))
        };
        let plain_text = crate::reading::strip_markdown_inline(&raw_text)
            .trim()
            .to_owned();
        if !plain_text.is_empty() {
            let content_hash = sha256_hex(plain_text.as_bytes());
            blocks.push(DocumentBlock {
                index: *raw_index,
                scene_index,
                block_kind,
                plain_text,
                content_hash,
            });
            *raw_index = raw_index.saturating_add(1);
        }
        lines.clear();
    };

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if in_fence {
                let code = fence_lines.join("\n");
                let content_hash = sha256_hex(code.as_bytes());
                blocks.push(DocumentBlock {
                    index: raw_index,
                    scene_index,
                    block_kind: writer_domain::BlockKind::CodeBlock,
                    plain_text: code,
                    content_hash,
                });
                raw_index = raw_index.saturating_add(1);
                fence_lines.clear();
                in_fence = false;
            } else {
                flush_prose(&mut current, &mut blocks, &mut raw_index, scene_index);
                in_fence = true;
            }
            continue;
        }
        if in_fence {
            fence_lines.push(line);
            continue;
        }
        if trimmed.is_empty() {
            flush_prose(&mut current, &mut blocks, &mut raw_index, scene_index);
            continue;
        }
        // Thematic breaks (`---`, `***`, `___`, `* * *`, etc.) split scenes
        // like ProseMirror horizontal rules. A `---` immediately under text is
        // left to prose so setext headings are not misclassified.
        if is_thematic_break(trimmed) && (current.is_empty() || !trimmed.starts_with('-')) {
            flush_prose(&mut current, &mut blocks, &mut raw_index, scene_index);
            if raw_index > 0 {
                scene_index += 1;
            }
            raw_index = raw_index.saturating_add(1);
            continue;
        }
        if let Some(heading_raw) = strip_atx_heading(trimmed) {
            flush_prose(&mut current, &mut blocks, &mut raw_index, scene_index);
            if raw_index > 0 {
                scene_index += 1;
            }
            let plain_text = crate::reading::strip_markdown_inline(heading_raw)
                .trim()
                .to_owned();
            if !plain_text.is_empty() {
                let content_hash = sha256_hex(plain_text.as_bytes());
                blocks.push(DocumentBlock {
                    index: raw_index,
                    scene_index,
                    block_kind: writer_domain::BlockKind::Heading,
                    plain_text,
                    content_hash,
                });
            }
            raw_index = raw_index.saturating_add(1);
            continue;
        }
        current.push(line);
    }
    if in_fence && !fence_lines.is_empty() {
        let code = fence_lines.join("\n");
        let content_hash = sha256_hex(code.as_bytes());
        blocks.push(DocumentBlock {
            index: raw_index,
            scene_index,
            block_kind: writer_domain::BlockKind::CodeBlock,
            plain_text: code,
            content_hash,
        });
    } else {
        flush_prose(&mut current, &mut blocks, &mut raw_index, scene_index);
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_document_blocks_tracks_thematic_breaks_headings_and_webapp_hashes() {
        let md = "\
***

# Opening Harbor

First paragraph in scene zero.

***

Second scene after asterisk rule.

* * *

Third scene after spaced asterisk rule.

___

Fourth scene after underscore rule.

---

> Quoted line in fifth scene.

## Sixth Scene Heading

- First bullet
- Second bullet
";
        let blocks = split_document_blocks(md);
        let summary: Vec<(&str, writer_domain::BlockKind, usize)> = blocks
            .iter()
            .map(|b| (b.plain_text.as_str(), b.block_kind, b.scene_index))
            .collect();

        assert_eq!(
            summary,
            vec![
                ("Opening Harbor", writer_domain::BlockKind::Heading, 1),
                (
                    "First paragraph in scene zero.",
                    writer_domain::BlockKind::Paragraph,
                    1
                ),
                (
                    "Second scene after asterisk rule.",
                    writer_domain::BlockKind::Paragraph,
                    2
                ),
                (
                    "Third scene after spaced asterisk rule.",
                    writer_domain::BlockKind::Paragraph,
                    3
                ),
                (
                    "Fourth scene after underscore rule.",
                    writer_domain::BlockKind::Paragraph,
                    4
                ),
                (
                    "Quoted line in fifth scene.",
                    writer_domain::BlockKind::Other,
                    5
                ),
                ("Sixth Scene Heading", writer_domain::BlockKind::Heading, 6),
                (
                    "First bullet\nSecond bullet",
                    writer_domain::BlockKind::Other,
                    6
                ),
            ]
        );

        // Block hashes match the webapp's hashBlockContent (stripped of Markdown block markers).
        assert_eq!(blocks[0].content_hash, sha256_hex(b"Opening Harbor"));
        assert_eq!(
            blocks[5].content_hash,
            sha256_hex(b"Quoted line in fifth scene.")
        );
        assert_eq!(
            blocks[7].content_hash,
            sha256_hex(b"First bullet\nSecond bullet")
        );
    }

    #[test]
    fn leading_heading_stays_in_scene_zero() {
        let md = "# Chapter One\n\nOpening paragraph.\n\n***\n\nSecond scene.\n";
        let blocks = split_document_blocks(md);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].scene_index, 0);
        assert_eq!(blocks[0].index, 0);
        assert_eq!(blocks[1].scene_index, 0);
        assert_eq!(blocks[1].index, 1);
        // Thematic break occupies index 2 and advances to scene 1.
        assert_eq!(blocks[2].scene_index, 1);
        assert_eq!(blocks[2].index, 3);
    }
}
