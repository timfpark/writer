//! Assembles one turn's reading within ADR 0012's 19,000-word limit, reserving
//! up to 2,000 words for living artifacts and recent thread history whenever
//! the combined reading exceeds 19,000 words (ADR 0013).

use crate::{
    ChatTurnRequest, ContextDocument, FindingContext, HistoryMessage, LivingArtifactInput,
    ReadSource, ReadSourceKind, ReadingScope,
};

/// Maximum words read in a single turn, matching ADR 0010's measured context
/// and ADR 0012's reading limit.
pub const READING_LIMIT_WORDS: usize = 19_000;

/// Up to 2,000 words reserved for living artifacts and recent thread history
/// whenever the combined reading exceeds [`READING_LIMIT_WORDS`] (ADR 0013).
pub const RESERVE_WORDS: usize = 2_000;

/// The bounded reading produced from a [`ChatTurnRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledReading {
    pub document_id: String,
    pub document_title: String,
    pub document_text: String,
    pub document_scope: ReadingScope,
    pub document_words: usize,
    pub selection: Option<String>,
    pub finding: Option<FindingContext>,
    pub artifacts: Vec<LivingArtifactInput>,
    pub context_documents: Vec<ContextDocument>,
    pub history: Vec<HistoryMessage>,
    pub revival_diff: Option<String>,
    pub dropped_history_turns: usize,
    pub sources: Vec<ReadSource>,
    pub total_words: usize,
}

/// Counts whitespace-delimited words in `text`.
pub fn count_words(text: &str) -> usize {
    writer_domain::count_words(text)
}

/// Formats an integer with ASCII comma grouping (e.g. `19,000`).
pub fn format_words(count: usize) -> String {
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

/// Returns a slice of `text` of at most `max_words` words centered around the
/// UTF-8 character offset `focus_char_offset`, aligned to word boundaries.
pub fn window_around_char_offset(text: &str, focus_char_offset: usize, max_words: usize) -> String {
    if max_words == 0 {
        return String::new();
    }
    let spans = word_byte_spans(text);
    if spans.len() <= max_words {
        return text.to_owned();
    }

    let focus_byte = char_offset_to_byte(text, focus_char_offset);
    let focus_word = spans.partition_point(|&(start, _)| start <= focus_byte);
    let focus_word = focus_word.saturating_sub(1).min(spans.len() - 1);

    let half = max_words / 2;
    let mut start_word = focus_word.saturating_sub(half);
    let mut end_word = start_word + max_words;
    if end_word > spans.len() {
        end_word = spans.len();
        start_word = end_word.saturating_sub(max_words);
    }

    let start_byte = spans[start_word].0;
    let end_byte = spans[end_word - 1].1;
    text[start_byte..end_byte].to_owned()
}

fn word_byte_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                spans.push((s, idx));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        spans.push((s, text.len()));
    }
    spans
}

fn char_offset_to_byte(text: &str, char_offset: usize) -> usize {
    match text.char_indices().nth(char_offset) {
        Some((byte_idx, _)) => byte_idx,
        None => text.len(),
    }
}

fn scope_label(scope: ReadingScope) -> &'static str {
    match scope {
        ReadingScope::Whole => "whole",
        ReadingScope::AroundSelection => "around selection",
        ReadingScope::AroundCursor => "around cursor",
    }
}

/// Finds the UTF-8 character offset of the occurrence of `needle` (or its first
/// non-empty line when `needle` spans multiple lines) in `haystack` that is
/// nearest to `hint_char`, or the first occurrence when `hint_char` is `None`.
fn nearest_occurrence_char_offset(
    haystack: &str,
    needle: &str,
    hint_char: Option<usize>,
) -> Option<usize> {
    let find_best = |target: &str| -> Option<usize> {
        if target.is_empty() {
            return None;
        }
        let Some(hint) = hint_char else {
            return haystack
                .find(target)
                .map(|byte_idx| haystack[..byte_idx].chars().count());
        };
        let mut best: Option<(usize, usize)> = None;
        let mut search_from = 0usize;
        let mut prev_byte = 0usize;
        let mut prev_chars = 0usize;
        while let Some(rel) = haystack[search_from..].find(target) {
            let byte_idx = search_from + rel;
            prev_chars += haystack[prev_byte..byte_idx].chars().count();
            prev_byte = byte_idx;
            let distance = prev_chars.abs_diff(hint);
            if best.is_none_or(|(_, best_dist)| distance < best_dist) {
                best = Some((prev_chars, distance));
            }
            let step = haystack[byte_idx..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            search_from = byte_idx + step;
        }
        best.map(|(offset, _)| offset)
    };

    find_best(needle).or_else(|| {
        let first_line = needle
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())?;
        if first_line == needle {
            return None;
        }
        find_best(first_line)
    })
}

/// Assembles a turn's reading within [`READING_LIMIT_WORDS`]:
///
/// 1. When the combined reading (open document, living artifacts, added
///    context documents, thread history, and optional revival diff) exceeds
///    19,000 words, reserves up to [`RESERVE_WORDS`] (2,000 words) for living
///    artifacts and the newest thread turns (using only what they actually
///    need) and windows the open document around the selection (nearest to the
///    cursor) or cursor into the remaining words.
/// 2. Places living artifacts, then added context documents that fit without
///    starving reserved history, then newest thread turns (dropping oldest
///    turns first past the limit).
/// 3. Includes any revived-thread bounded diff only if it fits after recent
///    thread history (per ADR 0014, the diff drops before recent history when
///    the budget is tight).
pub fn assemble_reading(request: &ChatTurnRequest) -> AssembledReading {
    let selection = request
        .selection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let candidate_diff = request
        .revival_diff
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let raw_doc_words = count_words(&request.document.content);
    let total_artifact_words: usize = request
        .artifacts
        .iter()
        .map(|a| count_words(&a.content))
        .sum();
    let total_context_words: usize = request
        .context_documents
        .iter()
        .map(|d| count_words(&d.content))
        .sum();
    let total_history_words: usize = request.history.iter().map(|m| count_words(&m.text)).sum();
    let diff_words = candidate_diff.as_deref().map_or(0, count_words);

    let combined_words = raw_doc_words
        .saturating_add(total_artifact_words)
        .saturating_add(total_context_words)
        .saturating_add(total_history_words)
        .saturating_add(diff_words);

    // Compute how much of the 2,000-word reserve artifacts and newest history
    // turns actually need whenever the combined reading exceeds 19,000 words.
    let (doc_budget, reserved_history_words) = if combined_words > READING_LIMIT_WORDS {
        let mut reserve_artifacts = 0usize;
        for artifact in &request.artifacts {
            let w = count_words(&artifact.content);
            if reserve_artifacts.saturating_add(w) <= RESERVE_WORDS {
                reserve_artifacts += w;
            }
        }
        let history_reserve_cap = RESERVE_WORDS.saturating_sub(reserve_artifacts);
        let mut reserve_history = 0usize;
        for msg in request.history.iter().rev() {
            let w = count_words(&msg.text);
            if reserve_history.saturating_add(w) <= history_reserve_cap {
                reserve_history += w;
            } else {
                break;
            }
        }
        let reserve_needed = reserve_artifacts + reserve_history;
        (
            READING_LIMIT_WORDS.saturating_sub(reserve_needed),
            reserve_history,
        )
    } else {
        (READING_LIMIT_WORDS, 0)
    };

    let (document_text, document_scope) = if raw_doc_words > doc_budget {
        if let Some(ref sel) = selection {
            let focus_char = nearest_occurrence_char_offset(
                &request.document.content,
                sel.as_str(),
                request.document.cursor_offset,
            )
            .or(request.document.cursor_offset)
            .unwrap_or(0);
            (
                window_around_char_offset(&request.document.content, focus_char, doc_budget),
                ReadingScope::AroundSelection,
            )
        } else {
            let focus_char = request.document.cursor_offset.unwrap_or(0);
            (
                window_around_char_offset(&request.document.content, focus_char, doc_budget),
                ReadingScope::AroundCursor,
            )
        }
    } else {
        let scope = request.document.scope.unwrap_or(ReadingScope::Whole);
        (request.document.content.clone(), scope)
    };

    let document_words = count_words(&document_text);
    let mut used_words = document_words;

    // 2. Living artifacts (keeping space for reserved history).
    let mut artifacts = Vec::new();
    for artifact in &request.artifacts {
        let words = count_words(&artifact.content);
        if used_words
            .saturating_add(words)
            .saturating_add(reserved_history_words)
            <= READING_LIMIT_WORDS
        {
            used_words += words;
            artifacts.push(artifact.clone());
        }
    }

    // 3. Added context documents (never starving reserved history).
    let mut context_documents = Vec::new();
    for doc in &request.context_documents {
        let words = count_words(&doc.content);
        if used_words
            .saturating_add(words)
            .saturating_add(reserved_history_words)
            <= READING_LIMIT_WORDS
        {
            used_words += words;
            context_documents.push(doc.clone());
        }
    }

    // 4. Keep the newest history turns within the remaining word budget,
    // dropping the oldest turns first.
    let history_budget = READING_LIMIT_WORDS.saturating_sub(used_words);
    let mut kept_reversed = Vec::new();
    let mut history_words = 0usize;
    for msg in request.history.iter().rev() {
        let words = count_words(&msg.text);
        if history_words.saturating_add(words) <= history_budget {
            history_words += words;
            kept_reversed.push(msg.clone());
        } else {
            break;
        }
    }
    kept_reversed.reverse();
    let dropped_history_turns = request.history.len().saturating_sub(kept_reversed.len());
    used_words += history_words;

    // 5. Revived-thread bounded diff: drops before recent thread history if tight.
    let (revival_diff, included_diff_words) = match candidate_diff {
        Some(diff) if used_words.saturating_add(diff_words) <= READING_LIMIT_WORDS => {
            used_words += diff_words;
            (Some(diff), diff_words)
        }
        _ => (None, 0),
    };

    let mut sources = Vec::new();
    sources.push(ReadSource {
        kind: ReadSourceKind::Document,
        document_id: Some(request.document.document_id.clone()),
        title: Some(request.document.title.clone()),
        scope: Some(document_scope),
        artifact_kind: None,
        word_count: to_u32(document_words),
        label: format!(
            "{} · {} · {}",
            request.document.title,
            scope_label(document_scope),
            format_words(document_words)
        ),
    });

    if let Some(ref sel) = selection {
        let sel_words = count_words(sel);
        sources.push(ReadSource {
            kind: ReadSourceKind::Selection,
            document_id: Some(request.document.document_id.clone()),
            title: Some(request.document.title.clone()),
            scope: None,
            artifact_kind: None,
            word_count: to_u32(sel_words),
            label: format!("Selection · {}", format_words(sel_words)),
        });
    }

    let finding = request.finding.clone();
    if let Some(ref pinned) = finding {
        let finding_words = count_words(&pinned.quote) + count_words(&pinned.note);
        sources.push(ReadSource {
            kind: ReadSourceKind::Finding,
            document_id: Some(request.document.document_id.clone()),
            title: Some(request.document.title.clone()),
            scope: None,
            artifact_kind: None,
            word_count: to_u32(finding_words),
            label: format!(
                "Finding ({}) · {}",
                pinned.agent,
                format_words(finding_words)
            ),
        });
    }

    for artifact in &artifacts {
        let words = count_words(&artifact.content);
        sources.push(ReadSource {
            kind: ReadSourceKind::LivingArtifact,
            document_id: None,
            title: Some(artifact.title.clone()),
            scope: None,
            artifact_kind: Some(artifact.kind.clone()),
            word_count: to_u32(words),
            label: format!("{} · {}", artifact.title, format_words(words)),
        });
    }

    for doc in &context_documents {
        let words = count_words(&doc.content);
        sources.push(ReadSource {
            kind: ReadSourceKind::ContextDocument,
            document_id: Some(doc.document_id.clone()),
            title: Some(doc.title.clone()),
            scope: Some(ReadingScope::Whole),
            artifact_kind: None,
            word_count: to_u32(words),
            label: format!("{} · added · {}", doc.title, format_words(words)),
        });
    }

    if !kept_reversed.is_empty() {
        let count = kept_reversed.len();
        let noun = if count == 1 { "message" } else { "messages" };
        sources.push(ReadSource {
            kind: ReadSourceKind::History,
            document_id: None,
            title: None,
            scope: None,
            artifact_kind: None,
            word_count: to_u32(history_words),
            label: format!(
                "Thread history · {count} earlier {noun} · {}",
                format_words(history_words)
            ),
        });
    }

    if revival_diff.is_some() {
        sources.push(ReadSource {
            kind: ReadSourceKind::Diff,
            document_id: Some(request.document.document_id.clone()),
            title: Some(request.document.title.clone()),
            scope: None,
            artifact_kind: None,
            word_count: to_u32(included_diff_words),
            label: format!(
                "Draft changes since prior turn · {}",
                format_words(included_diff_words)
            ),
        });
    }

    AssembledReading {
        document_id: request.document.document_id.clone(),
        document_title: request.document.title.clone(),
        document_text,
        document_scope,
        document_words,
        selection,
        finding,
        artifacts,
        context_documents,
        history: kept_reversed,
        revival_diff,
        dropped_history_turns,
        sources,
        total_words: used_words,
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Strips simple inline Markdown syntax (`*`, `_`, `` ` ``, `[label](url)`) so
/// quoted sentences match rendered editor plain text verbatim.
pub fn strip_markdown_inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '[' => {
                // Handle `[label](url)` -> `label`.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocumentInput, HistoryRole};

    fn make_words(prefix: &str, count: usize) -> String {
        (0..count)
            .map(|i| format!("{prefix}{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn keeps_short_document_whole_and_records_sources() {
        let req = ChatTurnRequest {
            message: "How can I tighten this?".to_owned(),
            document: DocumentInput {
                document_id: "doc-1".to_owned(),
                title: "Chapter 1".to_owned(),
                content: "The lantern swayed above the harbor stones.".to_owned(),
                scope: None,
                cursor_offset: None,
            },
            selection: Some("lantern swayed".to_owned()),
            finding: None,
            artifacts: vec![],
            context_documents: vec![ContextDocument {
                document_id: "doc-2".to_owned(),
                title: "Notes".to_owned(),
                content: "Harbor tide arrives at dusk.".to_owned(),
            }],
            history: vec![HistoryMessage {
                role: HistoryRole::Writer,
                text: "First question".to_owned(),
            }],
            revival_diff: None,
        };

        let reading = assemble_reading(&req);
        assert_eq!(reading.document_scope, ReadingScope::Whole);
        assert_eq!(reading.document_words, 7);
        assert_eq!(reading.context_documents.len(), 1);
        assert_eq!(reading.history.len(), 1);
        assert_eq!(reading.dropped_history_turns, 0);
        assert_eq!(reading.total_words, 7 + 5 + 2);
        assert_eq!(reading.sources.len(), 4);
    }

    #[test]
    fn windows_long_document_around_cursor_or_selection() {
        let text = make_words("word", 22_000);
        let target = "word20000";
        let offset = text.find(target).unwrap();

        let by_cursor = assemble_reading(&ChatTurnRequest {
            message: "Review".to_owned(),
            document: DocumentInput {
                document_id: "doc-long".to_owned(),
                title: "Long Draft".to_owned(),
                content: text.clone(),
                scope: None,
                cursor_offset: Some(offset),
            },
            selection: None,
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history: vec![],
            revival_diff: None,
        });
        assert_eq!(by_cursor.document_scope, ReadingScope::AroundCursor);
        assert_eq!(by_cursor.document_words, READING_LIMIT_WORDS);
        assert!(by_cursor.document_text.contains(target));

        let by_selection = assemble_reading(&ChatTurnRequest {
            message: "Review".to_owned(),
            document: DocumentInput {
                document_id: "doc-long".to_owned(),
                title: "Long Draft".to_owned(),
                content: text,
                scope: None,
                cursor_offset: Some(0),
            },
            selection: Some(target.to_owned()),
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history: vec![],
            revival_diff: None,
        });
        assert_eq!(by_selection.document_scope, ReadingScope::AroundSelection);
        assert_eq!(by_selection.document_words, READING_LIMIT_WORDS);
        assert!(by_selection.document_text.contains(target));
    }

    #[test]
    fn reserves_up_to_2000_words_for_artifacts_and_history_past_19000_words() {
        // 18,500-word draft + 300-word artifact + 800-word history = 19,600 > 19,000.
        // Reserve uses exactly 1,100 words; document windows to 17,900 words.
        let doc_text = make_words("doc", 18_500);
        let req = ChatTurnRequest {
            message: "Now what?".to_owned(),
            document: DocumentInput {
                document_id: "doc-1".to_owned(),
                title: "Chapter".to_owned(),
                content: doc_text,
                scope: None,
                cursor_offset: Some(0),
            },
            selection: None,
            finding: None,
            artifacts: vec![LivingArtifactInput {
                kind: "storyNotes".to_owned(),
                title: "Story notes".to_owned(),
                content: make_words("note", 300),
            }],
            context_documents: vec![],
            history: vec![
                HistoryMessage {
                    role: HistoryRole::Writer,
                    text: make_words("q", 400),
                },
                HistoryMessage {
                    role: HistoryRole::Assistant,
                    text: make_words("a", 400),
                },
            ],
            revival_diff: None,
        };

        let reading = assemble_reading(&req);
        assert_eq!(reading.document_scope, ReadingScope::AroundCursor);
        assert_eq!(reading.document_words, 17_900);
        assert_eq!(reading.artifacts.len(), 1);
        assert_eq!(reading.history.len(), 2);
        assert_eq!(reading.dropped_history_turns, 0);
        assert_eq!(reading.total_words, READING_LIMIT_WORDS);
    }

    #[test]
    fn drops_oldest_history_first_beyond_2000_word_reserve() {
        let doc_text = make_words("doc", 20_000);
        let req = ChatTurnRequest {
            message: "Now what?".to_owned(),
            document: DocumentInput {
                document_id: "doc-1".to_owned(),
                title: "Chapter".to_owned(),
                content: doc_text,
                scope: None,
                cursor_offset: None,
            },
            selection: None,
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history: vec![
                HistoryMessage {
                    role: HistoryRole::Writer,
                    text: make_words("oldest", 900),
                },
                HistoryMessage {
                    role: HistoryRole::Assistant,
                    text: make_words("middle", 900),
                },
                HistoryMessage {
                    role: HistoryRole::Writer,
                    text: make_words("newest", 900),
                },
            ],
            revival_diff: Some(make_words("diff", 300)),
        };

        let reading = assemble_reading(&req);
        // Reserve caps at 2,000 words: fits newest (900) + middle (900) = 1,800 words.
        // Doc windows to 19,000 - 1,800 = 17,200 words. Total = 19,000; diff drops before history.
        assert_eq!(reading.document_words, 17_200);
        assert_eq!(reading.history.len(), 2);
        assert!(reading.history[0].text.starts_with("middle0"));
        assert!(reading.history[1].text.starts_with("newest0"));
        assert_eq!(reading.dropped_history_turns, 1);
        assert!(reading.revival_diff.is_none());
        assert_eq!(reading.total_words, READING_LIMIT_WORDS);
    }

    #[test]
    fn centers_repeated_and_formatted_selection_near_cursor_offset() {
        let repeated = "She did not answer.";
        let early = format!("{repeated} earlymarker");
        let middle = make_words("mid", 25_000);
        let late = format!("latemarker {repeated}");
        let full = format!("{early} {middle} {late}");
        let late_offset = full.rfind(repeated).unwrap();
        let late_char_offset = full[..late_offset].chars().count();

        let reading = assemble_reading(&ChatTurnRequest {
            message: "Check this beat".to_owned(),
            document: DocumentInput {
                document_id: "doc-long".to_owned(),
                title: "Long Novel".to_owned(),
                content: full,
                scope: None,
                cursor_offset: Some(late_char_offset),
            },
            selection: Some(repeated.to_owned()),
            finding: None,
            artifacts: vec![],
            context_documents: vec![],
            history: vec![],
            revival_diff: None,
        });
        assert_eq!(reading.document_scope, ReadingScope::AroundSelection);
        assert!(reading.document_text.contains("latemarker"));
        assert!(!reading.document_text.contains("earlymarker"));
    }

    #[test]
    fn strips_inline_markdown_cleanly() {
        assert_eq!(
            strip_markdown_inline("The lamp burned *low* in the [harbor](https://example.com)."),
            "The lamp burned low in the harbor."
        );
    }
}
