//! Zero-cost structural quietness gates and finding density caps (ADR 0011 and
//! ADR 0013).
//!
//! Runs in pure Rust before any model call so short fragments and technical
//! nonfiction documents stay silent without wasting GPU time, and caps visible
//! findings at 3 per scene and 6 per chapter with no overlapping spans.

use std::collections::{HashMap, HashSet};

use writer_domain::BackgroundAgent;

use crate::reading::count_words;

/// Minimum document word count before scene-level pause agents run (ADR 0011 / ADR 0013).
pub const SCENE_MIN_WORDS: usize = 150;

/// Minimum document word count before chapter-settled agents run (ADR 0011 / ADR 0013).
pub const CHAPTER_MIN_WORDS: usize = 400;

/// Maximum pause-triggered findings kept per scene (ADR 0011 / ADR 0013).
pub const MAX_PAUSE_FINDINGS_PER_SCENE: usize = 3;

/// Maximum active findings kept per chapter/document overall (ADR 0011 / ADR 0013).
pub const MAX_FINDINGS_PER_CHAPTER: usize = 6;

/// Structural summary computed from a Markdown document without calling a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentShape {
    pub word_count: usize,
    pub has_code_blocks: bool,
    pub has_tables: bool,
    pub heading_count: usize,
    pub has_dialogue: bool,
    pub is_technical_nonfiction: bool,
}

/// Inspects Markdown structure to detect technical nonfiction and word counts.
pub fn detect_document_shape(markdown: &str) -> DocumentShape {
    let word_count = count_words(markdown);
    let mut has_code_blocks = false;
    let mut has_tables = false;
    let mut heading_count = 0usize;
    let mut in_fence = false;

    let lines: Vec<&str> = markdown.lines().collect();
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            has_code_blocks = true;
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.starts_with('#') {
            let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
            if hashes <= 6 && trimmed.as_bytes().get(hashes) == Some(&b' ') {
                heading_count += 1;
            }
        }
        if !has_tables && is_markdown_table_separator(trimmed) && idx > 0 {
            let prev = lines[idx - 1].trim();
            if prev.contains('|') {
                has_tables = true;
            }
        }
    }

    let has_dialogue = detect_narrative_dialogue(markdown);
    let has_expository_headings = heading_count >= 2 && !has_dialogue;
    let is_technical_nonfiction = has_code_blocks || has_tables || has_expository_headings;

    DocumentShape {
        word_count,
        has_code_blocks,
        has_tables,
        heading_count,
        has_dialogue,
        is_technical_nonfiction,
    }
}

fn is_markdown_table_separator(line: &str) -> bool {
    if !line.contains('|') || !line.contains('-') {
        return false;
    }
    let cells: Vec<&str> = line
        .trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect();
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let stripped = cell.trim_matches(':');
            stripped.len() >= 3 && stripped.bytes().all(|b| b == b'-')
        })
}

fn detect_narrative_dialogue(markdown: &str) -> bool {
    let mut in_fence = false;
    for raw in markdown.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if has_quoted_speech(trimmed, '"', '"')
            || has_quoted_speech(trimmed, '\u{201c}', '\u{201d}')
        {
            return true;
        }
    }
    false
}

fn has_quoted_speech(line: &str, open: char, close: char) -> bool {
    let mut rest = line;
    while let Some(start) = rest.find(open) {
        let after_open = &rest[start + open.len_utf8()..];
        let Some(end) = after_open.find(close) else {
            break;
        };
        let inside = &after_open[..end];
        if inside.split_whitespace().count() >= 3 {
            return true;
        }
        rest = &after_open[end + close.len_utf8()..];
    }
    false
}

/// Whether an agent is one of ADR 0011/0013's fiction-only agents skipped on
/// technical nonfiction documents by the zero-cost structural gate.
pub const fn is_fiction_only_agent(agent: BackgroundAgent) -> bool {
    matches!(
        agent,
        BackgroundAgent::PovAndTense
            | BackgroundAgent::Continuity
            | BackgroundAgent::ScenePurposeAndPacing
            | BackgroundAgent::CharacterVoice
    )
}

/// Returns `Some(reason)` when a pause-triggered agent should be skipped before
/// calling a model.
pub fn pause_quietness_skip_reason(
    shape: &DocumentShape,
    agent: BackgroundAgent,
    enforce_word_floor: bool,
) -> Option<&'static str> {
    if enforce_word_floor && shape.word_count < SCENE_MIN_WORDS {
        return Some("below 150-word floor");
    }
    if shape.is_technical_nonfiction && is_fiction_only_agent(agent) {
        return Some("technical nonfiction document shape");
    }
    None
}

/// A candidate finding positioned for ranking, deduplication, and density caps.
#[derive(Debug, Clone)]
pub struct CapCandidate<T> {
    pub agent: BackgroundAgent,
    pub quote_sha256: String,
    pub passage_key: String,
    pub scene_index: usize,
    pub passage_index: u32,
    pub start_offset: u32,
    pub end_offset: u32,
    pub confidence: f64,
    pub item: T,
}

/// Filters dismissed quotes, ranks by confidence then position, rejects
/// overlapping spans on the same passage, enforces `max_findings`, and returns
/// surviving items in reading order `(passage_index, start_offset)`.
pub fn apply_density_caps<T>(
    candidates: Vec<CapCandidate<T>>,
    dismissed: &HashSet<(BackgroundAgent, String)>,
    max_findings: usize,
) -> Vec<T> {
    apply_scene_density_caps(
        candidates,
        dismissed,
        max_findings,
        max_findings,
        &HashMap::new(),
    )
}

/// Enforces ADR 0011 and ADR 0013 density caps across scenes: drops dismissed
/// quotes, ranks by confidence then position, rejects overlapping spans on the
/// same passage, caps at `max_per_scene` per scene (accounting for
/// `existing_per_scene`) and `max_total` overall, and returns surviving items
/// in reading order `(passage_index, start_offset)`.
pub fn apply_scene_density_caps<T>(
    candidates: Vec<CapCandidate<T>>,
    dismissed: &HashSet<(BackgroundAgent, String)>,
    max_per_scene: usize,
    max_total: usize,
    existing_per_scene: &HashMap<usize, usize>,
) -> Vec<T> {
    let mut ranked: Vec<CapCandidate<T>> = candidates
        .into_iter()
        .filter(|c| !dismissed.contains(&(c.agent, c.quote_sha256.clone())))
        .collect();

    ranked.sort_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then_with(|| a.passage_index.cmp(&b.passage_index))
            .then_with(|| a.start_offset.cmp(&b.start_offset))
    });

    let mut per_scene = existing_per_scene.clone();
    let mut accepted: Vec<CapCandidate<T>> = Vec::new();
    for candidate in ranked {
        if accepted.len() >= max_total {
            break;
        }
        let scene_count = per_scene.get(&candidate.scene_index).copied().unwrap_or(0);
        if scene_count >= max_per_scene {
            continue;
        }
        let overlaps = accepted.iter().any(|existing| {
            existing.passage_key == candidate.passage_key
                && existing.start_offset < candidate.end_offset
                && candidate.start_offset < existing.end_offset
        });
        if !overlaps {
            *per_scene.entry(candidate.scene_index).or_insert(0) += 1;
            accepted.push(candidate);
        }
    }

    accepted.sort_by(|a, b| {
        a.passage_index
            .cmp(&b.passage_index)
            .then_with(|| a.start_offset.cmp(&b.start_offset))
    });
    accepted.into_iter().map(|c| c.item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_technical_nonfiction_by_code_blocks_tables_or_headings() {
        let code_doc = "## Storage\n\nEvery write goes through a staging file.\n\n```json\n{\"ok\": true}\n```\n";
        let shape = detect_document_shape(code_doc);
        assert!(shape.has_code_blocks);
        assert!(shape.is_technical_nonfiction);

        let table_doc = "## Limits\n\n| Field | Limit |\n|---|---|\n| Size | 1 MiB |\n";
        let shape = detect_document_shape(table_doc);
        assert!(shape.has_tables);
        assert!(shape.is_technical_nonfiction);

        let expository = "## Overview\n\nThe queue drains on shutdown.\n\n## Recovery\n\nStale entries are pruned on open.\n";
        let shape = detect_document_shape(expository);
        assert_eq!(shape.heading_count, 2);
        assert!(!shape.has_dialogue);
        assert!(shape.is_technical_nonfiction);
    }

    #[test]
    fn recognizes_fiction_scene_with_dialogue_as_not_technical() {
        let fiction = "## Chapter One\n\n\"Wait by the pier until the fog lifts,\" Mara said.\n\n## Scene Two\n\nThe lantern swung above the pilings as the ferry bell struck nine.\n";
        let shape = detect_document_shape(fiction);
        assert!(shape.has_dialogue);
        assert!(!shape.is_technical_nonfiction);
    }

    #[test]
    fn quietness_gates_enforce_word_floor_and_fiction_only_agents() {
        let short = detect_document_shape("A tiny fragment of ten words right here today.");
        assert!(pause_quietness_skip_reason(&short, BackgroundAgent::WeakProse, true).is_some());
        assert!(pause_quietness_skip_reason(&short, BackgroundAgent::WeakProse, false).is_none());

        let mut tech_text =
            "## Protocol\n\n| Key | Value |\n|---|---|\n| Mode | Sync |\n\n".to_owned();
        for _ in 0..40 {
            tech_text.push_str("Every delta record carries an opaque cursor token for recovery. ");
        }
        let tech = detect_document_shape(&tech_text);
        assert!(tech.word_count >= SCENE_MIN_WORDS);
        assert!(tech.is_technical_nonfiction);
        assert!(pause_quietness_skip_reason(&tech, BackgroundAgent::PovAndTense, true).is_some());
        assert!(pause_quietness_skip_reason(&tech, BackgroundAgent::WeakProse, true).is_none());
    }

    #[test]
    fn density_caps_suppress_dismissals_reject_overlaps_and_cap_count() {
        let mut dismissed = HashSet::new();
        dismissed.insert((BackgroundAgent::WeakProse, "sha-dismissed".to_owned()));

        let candidates = vec![
            CapCandidate {
                agent: BackgroundAgent::WeakProse,
                quote_sha256: "sha-dismissed".to_owned(),
                passage_key: "p1".to_owned(),
                scene_index: 0,
                passage_index: 0,
                start_offset: 0,
                end_offset: 20,
                confidence: 0.99,
                item: "dismissed",
            },
            CapCandidate {
                agent: BackgroundAgent::Clarity,
                quote_sha256: "sha-1".to_owned(),
                passage_key: "p1".to_owned(),
                scene_index: 0,
                passage_index: 0,
                start_offset: 10,
                end_offset: 40,
                confidence: 0.9,
                item: "high-overlap-winner",
            },
            CapCandidate {
                agent: BackgroundAgent::Repetition,
                quote_sha256: "sha-2".to_owned(),
                passage_key: "p1".to_owned(),
                scene_index: 0,
                passage_index: 0,
                start_offset: 20,
                end_offset: 50,
                confidence: 0.7,
                item: "lower-overlap-loser",
            },
            CapCandidate {
                agent: BackgroundAgent::OpenQuestions,
                quote_sha256: "sha-3".to_owned(),
                passage_key: "p2".to_owned(),
                scene_index: 0,
                passage_index: 1,
                start_offset: 0,
                end_offset: 30,
                confidence: 0.85,
                item: "second",
            },
            CapCandidate {
                agent: BackgroundAgent::PovAndTense,
                quote_sha256: "sha-4".to_owned(),
                passage_key: "p3".to_owned(),
                scene_index: 0,
                passage_index: 2,
                start_offset: 0,
                end_offset: 30,
                confidence: 0.8,
                item: "third",
            },
            CapCandidate {
                agent: BackgroundAgent::WeakProse,
                quote_sha256: "sha-5".to_owned(),
                passage_key: "p4".to_owned(),
                scene_index: 0,
                passage_index: 3,
                start_offset: 0,
                end_offset: 30,
                confidence: 0.6,
                item: "fourth-capped",
            },
        ];

        let kept = apply_density_caps(candidates, &dismissed, MAX_PAUSE_FINDINGS_PER_SCENE);
        assert_eq!(kept, vec!["high-overlap-winner", "second", "third"]);
    }

    #[test]
    fn scene_density_caps_allow_up_to_three_per_scene_and_six_per_chapter() {
        let dismissed = HashSet::new();
        let candidates = vec![
            CapCandidate {
                agent: BackgroundAgent::WeakProse,
                quote_sha256: "s0-1".to_owned(),
                passage_key: "p0".to_owned(),
                scene_index: 0,
                passage_index: 0,
                start_offset: 0,
                end_offset: 10,
                confidence: 0.95,
                item: "s0-1",
            },
            CapCandidate {
                agent: BackgroundAgent::Clarity,
                quote_sha256: "s0-2".to_owned(),
                passage_key: "p1".to_owned(),
                scene_index: 0,
                passage_index: 1,
                start_offset: 0,
                end_offset: 10,
                confidence: 0.90,
                item: "s0-2",
            },
            CapCandidate {
                agent: BackgroundAgent::OpenQuestions,
                quote_sha256: "s0-3".to_owned(),
                passage_key: "p2".to_owned(),
                scene_index: 0,
                passage_index: 2,
                start_offset: 0,
                end_offset: 10,
                confidence: 0.85,
                item: "s0-3",
            },
            CapCandidate {
                agent: BackgroundAgent::Repetition,
                quote_sha256: "s0-4".to_owned(),
                passage_key: "p3".to_owned(),
                scene_index: 0,
                passage_index: 3,
                start_offset: 0,
                end_offset: 10,
                confidence: 0.80,
                item: "s0-4-dropped",
            },
            CapCandidate {
                agent: BackgroundAgent::PovAndTense,
                quote_sha256: "s1-1".to_owned(),
                passage_key: "p4".to_owned(),
                scene_index: 1,
                passage_index: 4,
                start_offset: 0,
                end_offset: 10,
                confidence: 0.75,
                item: "s1-1",
            },
            CapCandidate {
                agent: BackgroundAgent::Repetition,
                quote_sha256: "s1-2".to_owned(),
                passage_key: "p5".to_owned(),
                scene_index: 1,
                passage_index: 5,
                start_offset: 0,
                end_offset: 10,
                confidence: 0.70,
                item: "s1-2",
            },
        ];

        let kept = apply_scene_density_caps(
            candidates,
            &dismissed,
            MAX_PAUSE_FINDINGS_PER_SCENE,
            MAX_FINDINGS_PER_CHAPTER,
            &HashMap::new(),
        );
        assert_eq!(kept, vec!["s0-1", "s0-2", "s0-3", "s1-1", "s1-2"]);
    }
}
