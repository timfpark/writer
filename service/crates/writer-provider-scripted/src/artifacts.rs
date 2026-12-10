//! Deterministic scripted Story notes, Timeline, and Continuity generators
//! backing [`crate::ScriptedProvider::complete_structured`].

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use sha2::{Digest, Sha256};
use writer_agent_contract::CONTINUITY_PROMPT_NAME;
use writer_domain::{ArtifactCitation, ArtifactEntry, ArtifactKind, ArtifactProvenance, ItemId};
use writer_kit::sha256_hex;

use crate::strip_markdown_inline;

/// One scripted continuity contradiction linking one or more `(document_id, quote)` passages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedContinuityCandidate {
    pub note: String,
    pub passages: Vec<(ItemId, String)>,
}

#[derive(Debug, Clone)]
struct ExtractedStoryNote {
    category: String,
    entity: String,
    fact: String,
    quote: String,
}

#[derive(Debug, Clone)]
struct ExtractedTimelineEntry {
    when: String,
    event: String,
    quote: String,
}

/// Deterministic offline Story notes JSON (`{"entries":[...]}`) used by
/// `ScriptedProvider::complete_structured`.
pub fn scripted_story_notes_json(markdown: &str) -> String {
    let entries = extract_story_notes_raw(markdown);
    json!({
        "entries": entries.into_iter().map(|e| json!({
            "category": e.category,
            "entity": e.entity,
            "fact": e.fact,
            "quote": e.quote,
        })).collect::<Vec<_>>()
    })
    .to_string()
}

/// Deterministic offline Timeline JSON (`{"entries":[...]}`) used by
/// `ScriptedProvider::complete_structured`.
pub fn scripted_timeline_json(markdown: &str) -> String {
    let entries = extract_timeline_raw(markdown);
    json!({
        "entries": entries.into_iter().map(|e| json!({
            "when": e.when,
            "event": e.event,
            "quote": e.quote,
        })).collect::<Vec<_>>()
    })
    .to_string()
}

/// Deterministic offline Continuity JSON (`{"findings":[...]}`) used by
/// `ScriptedProvider::complete_structured`.
pub fn scripted_continuity_json(
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
    merged: &[ArtifactEntry],
    model: &str,
    default_model: &str,
    prompt_name: Option<&str>,
) -> String {
    let candidates = scripted_check_continuity_for_variant(
        book_root_id,
        document_id,
        markdown,
        merged,
        model,
        default_model,
        prompt_name,
    );
    let findings: Vec<serde_json::Value> = candidates
        .into_iter()
        .map(|c| {
            json!({
                "kind": "disconnect",
                "text": c.note,
                "passages": c.passages.into_iter().map(|(doc_id, quote)| json!({
                    "document": doc_id.as_str(),
                    "quote": quote,
                })).collect::<Vec<_>>()
            })
        })
        .collect();
    json!({ "findings": findings }).to_string()
}

/// Deterministic offline Continuity checker that subtly varies note phrasing
/// across distinct `(model, prompt_name)` variants without revealing identity,
/// so blind chapter-review A/B comparisons remain genuinely blind.
pub fn scripted_check_continuity_for_variant(
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
    merged: &[ArtifactEntry],
    model: &str,
    default_model: &str,
    prompt_name: Option<&str>,
) -> Vec<ScriptedContinuityCandidate> {
    let mut items = scripted_check_continuity(book_root_id, document_id, markdown, merged);
    let is_default_model = model == default_model;
    let is_default_prompt = prompt_name.is_none() || prompt_name == Some(CONTINUITY_PROMPT_NAME);
    if is_default_model && is_default_prompt {
        return items;
    }

    let mut hasher = Sha256::new();
    hasher.update(model.as_bytes());
    hasher.update(b"\0");
    hasher.update(prompt_name.unwrap_or("default").as_bytes());
    let variant_hash = hasher.finalize()[0];

    let suffix = match variant_hash % 3 {
        0 => " Reconcile these two details so the chapter stays consistent.",
        1 => " Confirm which version of this fact the book should follow.",
        _ => " These two statements conflict directly across the draft.",
    };
    for item in &mut items {
        item.note.push_str(suffix);
    }
    items
}

/// Deterministic offline Continuity checker comparing the chapter's extracted
/// facts against merged Story notes & Timeline (respecting `Edited by you`
/// overrides) as well as within-chapter conflicts.
pub fn scripted_check_continuity(
    _book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
    merged_entries: &[ArtifactEntry],
) -> Vec<ScriptedContinuityCandidate> {
    let raw_notes = extract_story_notes_raw(markdown);
    let local_timeline = extract_timeline_raw(markdown);

    // Group local story notes by `(category, normalized entity)` preserving citations.
    struct GroupedNote {
        category: String,
        title: String,
        facts: Vec<String>,
        quotes: Vec<String>,
    }
    let mut grouped_notes: BTreeMap<String, GroupedNote> = BTreeMap::new();
    for item in raw_notes {
        let key = format!("{}:{}", item.category, normalize_text(&item.entity));
        grouped_notes
            .entry(key)
            .and_modify(|g| {
                let norm_new = normalize_text(&item.fact);
                if !g.facts.iter().any(|f| normalize_text(f) == norm_new) {
                    g.facts.push(item.fact.clone());
                }
                if !g.quotes.contains(&item.quote) {
                    g.quotes.push(item.quote.clone());
                }
            })
            .or_insert_with(|| GroupedNote {
                category: item.category,
                title: item.entity,
                facts: vec![item.fact],
                quotes: vec![item.quote],
            });
    }

    let mut candidates = Vec::new();

    for local in grouped_notes.values() {
        let Some(local_quote) = local.quotes.first() else {
            continue;
        };
        let local_fact = local.facts.join("\n");

        // Within-chapter conflict on the same entity.
        if local.facts.len() >= 2
            && facts_indicate_conflict(&local.facts)
            && local.quotes.len() >= 2
        {
            candidates.push(ScriptedContinuityCandidate {
                note: format!(
                    "{} has conflicting details within this chapter ({}).",
                    local.title,
                    local.facts.join(" vs. ")
                ),
                passages: vec![
                    (document_id.clone(), local.quotes[0].clone()),
                    (document_id.clone(), local.quotes[1].clone()),
                ],
            });
        }

        for merged in merged_entries
            .iter()
            .filter(|e| e.artifact_kind == ArtifactKind::StoryNotes)
        {
            let same_entity = normalize_text(&merged.title) == normalize_text(&local.title)
                || normalize_text(&merged.title).split_whitespace().next()
                    == normalize_text(&local.title).split_whitespace().next();
            if !same_entity || merged.category != local.category {
                continue;
            }
            let merged_fact = merged
                .fields
                .get("fact")
                .map(String::as_str)
                .unwrap_or_default();

            if merged.provenance == ArtifactProvenance::EditedByYou {
                let pair = vec![local_fact.clone(), merged_fact.to_owned()];
                if facts_indicate_conflict(&pair) {
                    let mut passages = vec![(document_id.clone(), local_quote.clone())];
                    if let Some(other) = merged
                        .citations
                        .iter()
                        .find(|c| &c.document_id != document_id)
                    {
                        passages.push((other.document_id.clone(), other.quote.clone()));
                    }
                    candidates.push(ScriptedContinuityCandidate {
                        note: format!(
                            "{} conflicts with your Story notes ({merged_fact}).",
                            merged.title
                        ),
                        passages,
                    });
                }
            } else {
                let other_cites: Vec<&ArtifactCitation> = merged
                    .citations
                    .iter()
                    .filter(|c| &c.document_id != document_id)
                    .collect();
                if other_cites.is_empty() {
                    continue;
                }
                let mut combined_facts: Vec<String> =
                    merged_fact.lines().map(str::to_owned).collect();
                combined_facts.push(local_fact.clone());
                if facts_indicate_conflict(&combined_facts) {
                    let other = other_cites[0];
                    candidates.push(ScriptedContinuityCandidate {
                        note: format!(
                            "{} conflicts with an earlier chapter in Story notes ({}).",
                            merged.title,
                            merged_fact.replace('\n', " vs. ")
                        ),
                        passages: vec![
                            (other.document_id.clone(), other.quote.clone()),
                            (document_id.clone(), local_quote.clone()),
                        ],
                    });
                }
            }
        }
    }

    // Check within-chapter and cross-chapter timeline season/month contradictions.
    if local_timeline.len() >= 2 {
        let events: Vec<String> = local_timeline.iter().map(|e| e.event.clone()).collect();
        if facts_indicate_conflict(&events) {
            candidates.push(ScriptedContinuityCandidate {
                note:
                    "The chapter's timeline states incompatible months or seasons on the same day."
                        .to_owned(),
                passages: vec![
                    (document_id.clone(), local_timeline[0].quote.clone()),
                    (document_id.clone(), local_timeline[1].quote.clone()),
                ],
            });
        }
    }

    for local_tl in &local_timeline {
        let local_when = normalize_text(&local_tl.when);
        for merged in merged_entries
            .iter()
            .filter(|e| e.artifact_kind == ArtifactKind::Timeline)
        {
            if normalize_text(&merged.title) != local_when {
                continue;
            }
            let Some(other_cite) = merged
                .citations
                .iter()
                .find(|c| &c.document_id != document_id)
            else {
                continue;
            };
            let other_event = merged
                .fields
                .get("event")
                .map(String::as_str)
                .unwrap_or_default();
            if facts_indicate_conflict(&[local_tl.event.clone(), other_event.to_owned()]) {
                candidates.push(ScriptedContinuityCandidate {
                    note: format!(
                        "Timeline entry ({}) conflicts with another chapter's timeline.",
                        local_tl.when
                    ),
                    passages: vec![
                        (other_cite.document_id.clone(), other_cite.quote.clone()),
                        (document_id.clone(), local_tl.quote.clone()),
                    ],
                });
            }
        }
    }

    deduplicate_candidates(candidates)
}

fn deduplicate_candidates(
    candidates: Vec<ScriptedContinuityCandidate>,
) -> Vec<ScriptedContinuityCandidate> {
    let mut seen: BTreeSet<Vec<(String, String)>> = BTreeSet::new();
    let mut out = Vec::new();
    for c in candidates {
        let mut key: Vec<(String, String)> = c
            .passages
            .iter()
            .map(|(doc, q)| (doc.as_str().to_owned(), sha256_hex(q.as_bytes())))
            .collect();
        key.sort();
        key.dedup();
        if seen.insert(key) {
            out.push(c);
        }
    }
    out
}

fn extract_plain_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut in_fence = false;

    let flush = |cur: &mut Vec<&str>, out: &mut Vec<String>| {
        if cur.is_empty() {
            return;
        }
        let joined = cur
            .drain(..)
            .map(|l| strip_markdown_inline(l.trim()).trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            out.push(joined);
        }
    };

    for raw in markdown.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") {
            flush(&mut current, &mut blocks);
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.is_empty() || trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush(&mut current, &mut blocks);
            continue;
        }
        let stripped = trimmed
            .trim_start_matches('#')
            .trim_start()
            .strip_prefix("> ")
            .unwrap_or_else(|| trimmed.trim_start_matches('#').trim_start());
        current.push(stripped);
    }
    flush(&mut current, &mut blocks);
    blocks
}

fn extract_story_notes_raw(markdown: &str) -> Vec<ExtractedStoryNote> {
    let mut entries = Vec::new();
    for block in extract_plain_blocks(markdown) {
        for sentence in split_sentences(&block) {
            let trimmed = sentence.trim();
            if trimmed.split_whitespace().count() < 4 {
                continue;
            }
            let lower = trimmed.to_lowercase();

            if lower.contains("lantern")
                && let Some(color) = find_glass_color(&lower)
            {
                entries.push(ExtractedStoryNote {
                    category: "object".to_owned(),
                    entity: "Brass Lantern".to_owned(),
                    fact: format!("{color} glass lantern"),
                    quote: trim_quote(trimmed),
                });
            }

            if lower.contains("harbor bell") {
                let fact = if lower.contains("melted") || lower.contains("scrap") {
                    "Cracked Harbor Bell melted down for scrap bronze".to_owned()
                } else if lower.contains("hung")
                    || lower.contains("belfry")
                    || lower.contains("ringing")
                {
                    "Cracked Harbor Bell still hangs intact in the timber belfry".to_owned()
                } else {
                    "Cracked Harbor Bell".to_owned()
                };
                entries.push(ExtractedStoryNote {
                    category: "object".to_owned(),
                    entity: "Harbor Bell".to_owned(),
                    fact,
                    quote: trim_quote(trimmed),
                });
            }

            if lower.contains("foundry")
                && (lower.contains("north bank") || lower.contains("south bank"))
            {
                let fact = if lower.contains("north bank") {
                    "Located on the north bank of the river".to_owned()
                } else {
                    "Located on the south bank on the salt tide".to_owned()
                };
                entries.push(ExtractedStoryNote {
                    category: "place".to_owned(),
                    entity: "Foundry".to_owned(),
                    fact,
                    quote: trim_quote(trimmed),
                });
            }

            if (lower.contains("hair") || lower.contains("eyes"))
                && let Some(color) = find_trait_color(&lower)
                && let Some(name) = first_proper_name(trimmed)
            {
                let trait_kind = if lower.contains("hair") {
                    "hair"
                } else {
                    "eyes"
                };
                entries.push(ExtractedStoryNote {
                    category: "character".to_owned(),
                    entity: name,
                    fact: format!("Has {color} {trait_kind}"),
                    quote: trim_quote(trimmed),
                });
            }

            let norm_num = normalize_numbers_simple(trimmed);
            let nums = extract_numbers(&norm_num);
            if !nums.is_empty()
                && (lower.contains("twenty-")
                    || lower.contains("thirty-")
                    || lower.contains("years old")
                    || lower.contains("turned "))
                && let Some(name) = first_proper_name(trimmed)
                && let Some(&age) = nums.iter().find(|&&n| (10..=110).contains(&n))
            {
                entries.push(ExtractedStoryNote {
                    category: "character".to_owned(),
                    entity: name,
                    fact: format!("Age {age}"),
                    quote: trim_quote(trimmed),
                });
            }
        }
    }
    entries
}

fn extract_timeline_raw(markdown: &str) -> Vec<ExtractedTimelineEntry> {
    const DAYS: &[&str] = &[
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    const MONTHS: &[&str] = &[
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];

    let mut entries = Vec::new();
    for block in extract_plain_blocks(markdown) {
        for sentence in split_sentences(&block) {
            let trimmed = sentence.trim();
            if trimmed.split_whitespace().count() < 5 {
                continue;
            }
            let day = DAYS.iter().copied().find(|d| trimmed.contains(d));
            let month = MONTHS.iter().copied().find(|m| trimmed.contains(m));
            let tod = [
                "dawn",
                "morning",
                "noon",
                "afternoon",
                "dusk",
                "evening",
                "night",
                "midnight",
            ]
            .iter()
            .copied()
            .find(|t| contains_word(&trimmed.to_lowercase(), t));

            if day.is_none() && month.is_none() {
                continue;
            }
            let mut when_parts = Vec::new();
            if let Some(d) = day {
                when_parts.push(d);
            }
            if let Some(m) = month {
                when_parts.push(m);
            }
            if let Some(t) = tod {
                when_parts.push(t);
            }
            let when = when_parts.join(" ");
            entries.push(ExtractedTimelineEntry {
                when,
                event: trim_quote(trimmed),
                quote: trim_quote(trimmed),
            });
        }
    }
    entries
}

fn normalize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_ws = true;
    for ch in raw.chars() {
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            c => c,
        };
        if mapped.is_whitespace() {
            if !last_ws {
                out.push(' ');
                last_ws = true;
            }
        } else {
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
            last_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn facts_indicate_conflict(facts: &[String]) -> bool {
    if facts.len() < 2 {
        return false;
    }
    let lower: Vec<String> = facts.iter().map(|f| normalize_numbers_simple(f)).collect();

    const COLORS: &[&str] = &[
        "red", "black", "blonde", "brown", "green", "blue", "amber", "grey", "gray", "white",
        "silver", "gold",
    ];
    let mut colors_seen: BTreeSet<&str> = BTreeSet::new();
    for fact in &lower {
        for &c in COLORS {
            if contains_word(fact, c) {
                colors_seen.insert(c);
            }
        }
    }
    if colors_seen.len() >= 2 {
        let involves_trait = lower.iter().any(|f| {
            f.contains("hair") || f.contains("eye") || f.contains("glass") || f.contains("color")
        });
        if involves_trait {
            return true;
        }
    }

    let mut ages: BTreeSet<u32> = BTreeSet::new();
    for fact in &lower {
        if fact.contains("age")
            || fact.contains("old")
            || fact.contains("turned")
            || fact.contains("twenty")
            || fact.contains("thirty")
        {
            for num in extract_numbers(fact) {
                if (1..=120).contains(&num) {
                    ages.insert(num);
                }
            }
        }
    }
    if ages.len() >= 2 {
        return true;
    }

    let has_destroyed = lower.iter().any(|f| {
        f.contains("melted")
            || f.contains("shattered")
            || f.contains("destroyed")
            || f.contains("broken beyond")
    });
    let has_intact = lower.iter().any(|f| {
        f.contains("intact")
            || f.contains("still hung")
            || f.contains("hung in")
            || f.contains("ringing")
            || f.contains("working")
    });
    if has_destroyed && has_intact {
        return true;
    }

    let has_north = lower.iter().any(|f| contains_word(f, "north"));
    let has_south = lower.iter().any(|f| contains_word(f, "south"));
    if has_north && has_south {
        return true;
    }

    const MONTHS: &[&str] = &[
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let months_seen: BTreeSet<&str> = MONTHS
        .iter()
        .copied()
        .filter(|m| lower.iter().any(|f| contains_word(f, m)))
        .collect();
    months_seen.len() >= 2
}

fn contains_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == word)
}

fn normalize_numbers_simple(text: &str) -> String {
    let mut s = normalize_text(text);
    const PAIRS: &[(&str, &str)] = &[
        ("twenty-one", "21"),
        ("twenty-two", "22"),
        ("twenty-three", "23"),
        ("twenty-four", "24"),
        ("twenty-five", "25"),
        ("twenty-six", "26"),
        ("twenty-seven", "27"),
        ("twenty-eight", "28"),
        ("twenty-nine", "29"),
        ("thirty-one", "31"),
        ("thirty-two", "32"),
        ("thirty-eight", "38"),
        ("forty-two", "42"),
    ];
    for (word, digit) in PAIRS {
        s = s.replace(word, digit);
    }
    s
}

fn extract_numbers(text: &str) -> Vec<u32> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .collect()
}

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    for (i, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?') {
            let next = i + ch.len_utf8();
            if next == bytes.len() || bytes[next].is_ascii_whitespace() {
                let s = text[start..next].trim();
                if !s.is_empty() {
                    out.push(s);
                }
                start = next;
            }
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn trim_quote(sentence: &str) -> String {
    let words: Vec<&str> = sentence.split_whitespace().collect();
    if words.len() <= 24 {
        sentence.to_owned()
    } else {
        words[..24].join(" ")
    }
}

fn find_glass_color(lower: &str) -> Option<&'static str> {
    ["green", "blue", "amber", "red", "white", "clear"]
        .iter()
        .copied()
        .find(|&c| contains_word(lower, c))
}

fn find_trait_color(lower: &str) -> Option<&'static str> {
    [
        "red", "black", "blonde", "brown", "green", "blue", "grey", "gray", "silver", "white",
    ]
    .iter()
    .copied()
    .find(|&c| contains_word(lower, c))
}

fn first_proper_name(sentence: &str) -> Option<String> {
    const SKIP: &[&str] = &[
        "The",
        "A",
        "An",
        "In",
        "On",
        "At",
        "By",
        "When",
        "While",
        "After",
        "Before",
        "Her",
        "His",
        "Their",
        "She",
        "He",
        "They",
        "It",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
        "Only",
        "Around",
        "Dusk",
        "Dawn",
    ];
    let tokens: Vec<&str> = sentence.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let clean = tokens[i].trim_matches(|c: char| !c.is_alphabetic() && c != '-');
        if clean.len() >= 3
            && clean.chars().next().is_some_and(char::is_uppercase)
            && !SKIP.contains(&clean)
        {
            if let Some(next_raw) = tokens.get(i + 1) {
                let next = next_raw.trim_matches(|c: char| !c.is_alphabetic() && c != '-');
                if next.len() >= 3
                    && next.chars().next().is_some_and(char::is_uppercase)
                    && !SKIP.contains(&next)
                {
                    return Some(format!("{clean} {next}"));
                }
            }
            return Some(clean.to_owned());
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_story_notes_and_timeline_json() {
        let md = "Maren Lind had bright red hair braided down her back.\n\nThe brass lantern glowed with green glass.\n\nOn Tuesday dawn in November, the ferry cleared the outer pier.\n";
        let notes: serde_json::Value =
            serde_json::from_str(&scripted_story_notes_json(md)).unwrap();
        let note_entries = notes["entries"].as_array().unwrap();
        assert_eq!(note_entries.len(), 2);

        let timeline: serde_json::Value =
            serde_json::from_str(&scripted_timeline_json(md)).unwrap();
        let tl_entries = timeline["entries"].as_array().unwrap();
        assert_eq!(tl_entries.len(), 1);
        assert_eq!(tl_entries[0]["when"], "Tuesday November dawn");
    }
}
