//! Book-scoped living artifacts (`Story notes` and `Timeline`): schema-constrained
//! JSON extraction parsers, ADR 0013 deterministic code-side merging in Rust,
//! conflict detection, passage-anchored suppression and staleness, cross-document
//! continuity deduplication, prompt rendering for Continuity and Chat, and
//! deterministic scripted rules for offline tests.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use writer_domain::{
    ArtifactCitation, ArtifactEntry, ArtifactEntryId, ArtifactKind, ArtifactOverlays,
    ArtifactOverride, ArtifactProvenance, ArtifactSlice, ArtifactSliceEntry, ArtifactSuppression,
    ItemId, OpenThreadStatus, artifact_entry_id_preimage,
};

use crate::LivingArtifactInput;
use crate::review::{DocumentBlock, deterministic_uuid_v5, sha256_hex, split_document_blocks};

/// Computes ADR 0014's opaque 64-char SHA-256 `ArtifactEntryId`.
pub fn compute_entry_id(
    book_root_id: &ItemId,
    artifact_kind: ArtifactKind,
    entry_key: &str,
) -> ArtifactEntryId {
    let preimage = artifact_entry_id_preimage(book_root_id, artifact_kind, entry_key);
    let digest = Sha256::digest(&preimage);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    ArtifactEntryId::parse(&hex).expect("SHA-256 hex digest is 64 lowercase hex chars")
}

/// JSON Schema enforced via Ollama `/api/chat` `format` for Story notes extraction.
pub fn story_notes_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "entries": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "category": {
                            "type": "string",
                            "enum": ["character", "place", "object", "timeline"]
                        },
                        "entity": { "type": "string" },
                        "fact": { "type": "string" },
                        "quote": { "type": "string" }
                    },
                    "required": ["category", "entity", "fact", "quote"]
                }
            }
        },
        "required": ["entries"]
    })
}

/// JSON Schema enforced via Ollama `/api/chat` `format` for Timeline extraction.
pub fn timeline_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "entries": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "when": { "type": "string" },
                        "event": { "type": "string" },
                        "quote": { "type": "string" }
                    },
                    "required": ["when", "event", "quote"]
                }
            }
        },
        "required": ["entries"]
    })
}

/// JSON Schema enforced via Ollama `/api/chat` `format` for Continuity check.
pub fn continuity_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["disconnect"] },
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

/// Normalizes text for deterministic entity/quote key matching.
pub fn normalize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201c}' | '\u{201d}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            '\u{00a0}' => ' ',
            '*' | '_' | '`' => continue,
            other => other,
        };
        if mapped.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in mapped.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn normalize_entity_key(category: &str, entity: &str) -> String {
    let norm = normalize_text(entity);
    let trimmed = norm.trim_start_matches("the ").trim();
    format!(
        "{category}:{}",
        if trimmed.is_empty() { &norm } else { trimmed }
    )
}

fn normalize_timeline_key(when: &str) -> String {
    format!("timeline:{}", normalize_text(when))
}

fn strip_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        let after_nl = after_lang.trim_start_matches(['\r', '\n']);
        if let Some(end) = after_nl.rfind("```") {
            return after_nl[..end].trim();
        }
    }
    trimmed
}

fn decode_json_object<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, String> {
    let stripped = strip_json_fence(raw);
    if let Ok(parsed) = serde_json::from_str::<T>(stripped) {
        return Ok(parsed);
    }
    if let Some(start) = stripped.find('{') {
        let mut de = serde_json::Deserializer::from_str(&stripped[start..]);
        if let Ok(parsed) = T::deserialize(&mut de) {
            return Ok(parsed);
        }
    }
    Err("invalid structured JSON response".to_owned())
}

#[derive(Debug, Deserialize)]
struct RawStoryNotesPayload {
    entries: Vec<RawStoryNoteEntry>,
}

#[derive(Debug, Deserialize)]
struct RawStoryNoteEntry {
    category: String,
    entity: String,
    fact: String,
    quote: String,
}

#[derive(Debug, Deserialize)]
struct RawTimelinePayload {
    entries: Vec<RawTimelineEntry>,
}

#[derive(Debug, Deserialize)]
struct RawTimelineEntry {
    when: String,
    event: String,
    quote: String,
}

#[derive(Debug, Deserialize)]
struct RawContinuityPayload {
    findings: Vec<RawContinuityFinding>,
}

/// One parsed continuity finding before cross-chapter resolution and deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawContinuityFinding {
    pub kind: String,
    pub text: String,
    pub passages: Vec<RawContinuityPassage>,
}

/// One passage reference inside a [`RawContinuityFinding`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawContinuityPassage {
    pub document: String,
    pub quote: String,
}

/// Finds the passage block containing `quote` (exact or whitespace/typography-normalized)
/// and returns `(block_content_hash, verbatim_quote_from_block)`.
pub fn anchor_quote_in_blocks(quote: &str, blocks: &[DocumentBlock]) -> Option<(String, String)> {
    let trimmed = quote.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Exact substring match first.
    for block in blocks {
        if block.plain_text.contains(trimmed) {
            return Some((block.content_hash.clone(), trimmed.to_owned()));
        }
    }
    // Normalized typography/whitespace fallback, returning a verbatim slice of the block when found.
    let needle = normalize_text(trimmed);
    if needle.split_whitespace().count() < 2 {
        return None;
    }
    for block in blocks {
        let hay = normalize_text(&block.plain_text);
        if hay.contains(&needle) {
            // Try to locate the exact start/end tokens in the original block text so the stored quote stays verbatim.
            if let Some(exact) = extract_verbatim_span(&block.plain_text, trimmed) {
                return Some((block.content_hash.clone(), exact));
            }
            return Some((
                block.content_hash.clone(),
                block.plain_text.trim().to_owned(),
            ));
        }
    }
    None
}

fn extract_verbatim_span(block: &str, quote: &str) -> Option<String> {
    let words: Vec<&str> = quote.split_whitespace().collect();
    if words.len() < 2 {
        return None;
    }
    let first = words.first()?.trim_matches(|c: char| !c.is_alphanumeric());
    let last = words.last()?.trim_matches(|c: char| !c.is_alphanumeric());
    if first.is_empty() || last.is_empty() {
        return None;
    }
    let lower_block = block.to_lowercase();
    let start = lower_block.find(&first.to_lowercase())?;
    let end_rel = lower_block[start..].find(&last.to_lowercase())?;
    let end = start + end_rel + last.len();
    if end <= block.len() && block.is_char_boundary(start) && block.is_char_boundary(end) {
        Some(block[start..end].trim().to_owned())
    } else {
        None
    }
}

/// Parses a Story notes model response into anchored per-chapter slice entries.
pub fn parse_story_notes_response(
    raw: &str,
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
) -> Result<Vec<ArtifactSliceEntry>, String> {
    let payload: RawStoryNotesPayload = decode_json_object(raw)?;
    let blocks = split_document_blocks(markdown);
    let mut grouped: BTreeMap<String, ArtifactSliceEntry> = BTreeMap::new();

    for item in payload.entries {
        let cat = item.category.trim().to_lowercase();
        if !matches!(cat.as_str(), "character" | "place" | "object" | "timeline") {
            continue;
        }
        let entity = item.entity.trim();
        let fact = item.fact.trim();
        let quote = item.quote.trim();
        if entity.is_empty() || fact.is_empty() || quote.is_empty() {
            continue;
        }
        let Some((block_hash, exact_quote)) = anchor_quote_in_blocks(quote, &blocks) else {
            continue;
        };
        let entry_key = normalize_entity_key(&cat, entity);
        let entry_id = compute_entry_id(book_root_id, ArtifactKind::StoryNotes, &entry_key);
        let citation = ArtifactCitation {
            document_id: document_id.clone(),
            content_hash: block_hash,
            quote: exact_quote,
        };
        grouped
            .entry(entry_key.clone())
            .and_modify(|existing| {
                let existing_fact = existing.fields.entry("fact".to_owned()).or_default();
                let norm_new = normalize_text(fact);
                let already = existing_fact
                    .lines()
                    .any(|line| normalize_text(line) == norm_new);
                if !already {
                    if !existing_fact.is_empty() {
                        existing_fact.push('\n');
                    }
                    existing_fact.push_str(fact);
                }
                if !existing.citations.contains(&citation) {
                    existing.citations.push(citation.clone());
                }
            })
            .or_insert_with(|| {
                let mut fields = BTreeMap::new();
                fields.insert("fact".to_owned(), fact.to_owned());
                ArtifactSliceEntry {
                    entry_id,
                    entry_key,
                    category: cat,
                    title: entity.to_owned(),
                    fields,
                    citations: vec![citation],
                }
            });
    }
    Ok(grouped.into_values().collect())
}

/// Parses a Timeline model response into anchored per-chapter slice entries.
pub fn parse_timeline_response(
    raw: &str,
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
) -> Result<Vec<ArtifactSliceEntry>, String> {
    let payload: RawTimelinePayload = decode_json_object(raw)?;
    let blocks = split_document_blocks(markdown);
    let mut out = Vec::new();
    let mut key_counts: HashMap<String, usize> = HashMap::new();
    let mut seen_events: HashSet<(String, String)> = HashSet::new();

    for item in payload.entries {
        let when = item.when.trim();
        let event = item.event.trim();
        let quote = item.quote.trim();
        if when.is_empty() || event.is_empty() || quote.is_empty() {
            continue;
        }
        let Some((block_hash, exact_quote)) = anchor_quote_in_blocks(quote, &blocks) else {
            continue;
        };
        let dedup = (normalize_text(when), normalize_text(event));
        if !seen_events.insert(dedup) {
            continue;
        }
        let base_key = normalize_timeline_key(when);
        let short_hash = &block_hash[..block_hash.len().min(12)];
        let scoped_base = format!("{base_key}:{document_id}:{short_hash}");
        let count = key_counts.entry(scoped_base.clone()).or_insert(0);
        *count += 1;
        let entry_key = if *count == 1 {
            scoped_base
        } else {
            format!("{scoped_base}:{count}")
        };
        let entry_id = compute_entry_id(book_root_id, ArtifactKind::Timeline, &entry_key);
        let mut fields = BTreeMap::new();
        fields.insert("when".to_owned(), when.to_owned());
        fields.insert("event".to_owned(), event.to_owned());
        out.push(ArtifactSliceEntry {
            entry_id,
            entry_key,
            category: "timeline".to_owned(),
            title: when.to_owned(),
            fields,
            citations: vec![ArtifactCitation {
                document_id: document_id.clone(),
                content_hash: block_hash,
                quote: exact_quote,
            }],
        });
    }
    Ok(out)
}

/// Parses a Continuity check model response into raw continuity findings.
pub fn parse_continuity_response(raw: &str) -> Result<Vec<RawContinuityFinding>, String> {
    let payload: RawContinuityPayload = decode_json_object(raw)?;
    let mut out = Vec::new();
    for f in payload.findings {
        if f.kind != "disconnect" || f.text.trim().is_empty() || f.passages.is_empty() {
            continue;
        }
        let passages: Vec<RawContinuityPassage> = f
            .passages
            .into_iter()
            .filter(|p| !p.quote.trim().is_empty())
            .collect();
        if passages.is_empty() {
            continue;
        }
        out.push(RawContinuityFinding {
            kind: f.kind,
            text: f.text.trim().to_owned(),
            passages,
        });
    }
    Ok(out)
}

/// Deterministically folds per-chapter slices and writer overlays for one book
/// root in Rust (ADR 0013 / ADR 0014):
///
/// * Canonicalizes single-word character/place/object names under unambiguous
///   multi-word names while preserving conflicting facts verbatim with
///   `Conflict` provenance and both chapters' citations.
/// * Applies `Edited by you` overrides as authoritative without dropping source
///   citations.
/// * Suppresses deleted entries while any suppressed citation still appears
///   verbatim in its document or matches a re-extracted citation's passage hash
///   or quote SHA-256.
/// * Computes entry `stale` on the fast path via document revision equality,
///   reading document content only when a citing document's revision differs
///   from its slice's `content_hash`.
pub fn merge_book_artifacts<F>(
    book_root_id: &ItemId,
    slices: &[ArtifactSlice],
    overlays: &ArtifactOverlays,
    doc_order: &HashMap<ItemId, usize>,
    doc_revisions: &HashMap<ItemId, String>,
    mut read_doc_content: F,
) -> Vec<ArtifactEntry>
where
    F: FnMut(&ItemId) -> Option<String>,
{
    let mut ordered_slices: Vec<&ArtifactSlice> = slices.iter().collect();
    ordered_slices.sort_by(|a, b| {
        let ord_a = doc_order.get(&a.document_id).copied().unwrap_or(usize::MAX);
        let ord_b = doc_order.get(&b.document_id).copied().unwrap_or(usize::MAX);
        ord_a
            .cmp(&ord_b)
            .then_with(|| a.document_id.cmp(&b.document_id))
            .then_with(|| a.artifact_kind.cmp(&b.artifact_kind))
    });

    // Build canonical multi-word entity table per StoryNotes category.
    let mut full_names_by_cat: HashMap<String, BTreeMap<String, String>> = HashMap::new();
    for slice in &ordered_slices {
        if slice.artifact_kind != ArtifactKind::StoryNotes {
            continue;
        }
        for entry in &slice.entries {
            let norm = normalize_text(&entry.title);
            let stripped = norm.trim_start_matches("the ").trim().to_owned();
            if stripped.split_whitespace().count() > 1 {
                full_names_by_cat
                    .entry(entry.category.clone())
                    .or_default()
                    .entry(stripped)
                    .or_insert_with(|| entry.title.clone());
            }
        }
    }

    let canonicalize_story_note =
        |category: &str, title: &str, raw_key: &str| -> (String, String) {
            let norm = normalize_text(title);
            let stripped = norm.trim_start_matches("the ").trim();
            let words: Vec<&str> = stripped.split_whitespace().collect();
            if words.len() == 1
                && let Some(known) = full_names_by_cat.get(category)
            {
                let matches: Vec<(&String, &String)> = known
                    .iter()
                    .filter(|(k, _)| k.split_whitespace().next() == Some(words[0]))
                    .collect();
                if matches.len() == 1 {
                    let (canon_norm, canon_title) = matches[0];
                    return (format!("{category}:{canon_norm}"), canon_title.clone());
                }
            }
            (raw_key.to_owned(), title.to_owned())
        };

    // Map overrides, suppressions, and open-thread states by (kind, entry_key).
    let override_map: HashMap<(ArtifactKind, String), &ArtifactOverride> = overlays
        .overrides
        .iter()
        .map(|o| ((o.artifact_kind, o.entry_key.clone()), o))
        .collect();
    let suppression_map: HashMap<(ArtifactKind, String), &ArtifactSuppression> = overlays
        .suppressions
        .iter()
        .map(|s| ((s.artifact_kind, s.entry_key.clone()), s))
        .collect();
    let thread_state_map: HashMap<String, OpenThreadStatus> = overlays
        .open_thread_states
        .iter()
        .map(|s| (s.entry_key.clone(), s.status))
        .collect();

    // Cache lazily-read documents and their parsed blocks for staleness & suppression checks.
    let mut doc_blocks_cache: HashMap<ItemId, Option<(String, Vec<DocumentBlock>)>> =
        HashMap::new();

    struct Accumulator {
        artifact_kind: ArtifactKind,
        entry_key: String,
        alias_keys: BTreeSet<String>,
        category: String,
        title: String,
        fields_per_chapter: Vec<(ItemId, BTreeMap<String, String>)>,
        citations: Vec<ArtifactCitation>,
        slice_revisions: HashMap<ItemId, String>,
        first_order: usize,
    }

    let mut acc_order: Vec<(ArtifactKind, String)> = Vec::new();
    let mut acc_map: HashMap<(ArtifactKind, String), Accumulator> = HashMap::new();

    for (slice_idx, slice) in ordered_slices.iter().enumerate() {
        for entry in &slice.entries {
            let (canon_key, canon_title) = if slice.artifact_kind == ArtifactKind::StoryNotes {
                canonicalize_story_note(&entry.category, &entry.title, &entry.entry_key)
            } else {
                (entry.entry_key.clone(), entry.title.clone())
            };
            let map_key = (slice.artifact_kind, canon_key.clone());
            if !acc_map.contains_key(&map_key) {
                acc_order.push(map_key.clone());
                acc_map.insert(
                    map_key.clone(),
                    Accumulator {
                        artifact_kind: slice.artifact_kind,
                        entry_key: canon_key,
                        alias_keys: BTreeSet::new(),
                        category: entry.category.clone(),
                        title: canon_title.clone(),
                        fields_per_chapter: Vec::new(),
                        citations: Vec::new(),
                        slice_revisions: HashMap::new(),
                        first_order: slice_idx,
                    },
                );
            }
            let acc = acc_map.get_mut(&map_key).expect("inserted above");
            acc.alias_keys.insert(entry.entry_key.clone());
            // Prefer the longer display title (e.g., full name over first name).
            if canon_title.len() > acc.title.len() {
                acc.title = canon_title;
            }
            acc.fields_per_chapter
                .push((slice.document_id.clone(), entry.fields.clone()));
            acc.slice_revisions
                .insert(slice.document_id.clone(), slice.content_hash.clone());
            for cite in &entry.citations {
                if !acc.citations.contains(cite) {
                    acc.citations.push(cite.clone());
                }
            }
        }
    }

    let mut result = Vec::new();
    for map_key in acc_order {
        let Some(acc) = acc_map.remove(&map_key) else {
            continue;
        };

        // Locate matching override or suppression across canonical key or alias keys.
        let matching_override = override_map
            .get(&(acc.artifact_kind, acc.entry_key.clone()))
            .copied()
            .or_else(|| {
                acc.alias_keys
                    .iter()
                    .find_map(|k| override_map.get(&(acc.artifact_kind, k.clone())).copied())
            });
        let matching_suppression = suppression_map
            .get(&(acc.artifact_kind, acc.entry_key.clone()))
            .copied()
            .or_else(|| {
                acc.alias_keys.iter().find_map(|k| {
                    suppression_map
                        .get(&(acc.artifact_kind, k.clone()))
                        .copied()
                })
            });

        // Apply deletion suppression unless an explicit writer override exists.
        if matching_override.is_none()
            && let Some(sup) = matching_suppression
            && is_suppression_active(
                sup,
                &acc.citations,
                &mut doc_blocks_cache,
                &mut read_doc_content,
            )
        {
            continue;
        }

        // Compute entry_id under book_root_id and canonical key (or matched override key so
        // entryId stays stable across canonicalization).
        let effective_key = matching_override
            .map(|o| o.entry_key.as_str())
            .unwrap_or(&acc.entry_key);
        let entry_id = compute_entry_id(book_root_id, acc.artifact_kind, effective_key);

        // Compute merged fields and provenance.
        let (title, fields, provenance) = if let Some(ov) = matching_override {
            (
                ov.title.clone(),
                ov.fields.clone(),
                ArtifactProvenance::EditedByYou,
            )
        } else {
            let (merged_fields, has_conflict) = merge_chapter_fields(&acc.fields_per_chapter);
            let prov = if has_conflict {
                ArtifactProvenance::Conflict
            } else {
                ArtifactProvenance::Extracted
            };
            (acc.title, merged_fields, prov)
        };

        // Compute staleness: fast path via document revision equality; slow path inspects
        // cited passage block hash & verbatim quote presence only when revision differs.
        let stale = compute_entry_stale(
            &acc.citations,
            &acc.slice_revisions,
            doc_revisions,
            &mut doc_blocks_cache,
            &mut read_doc_content,
        );

        let thread_state = if acc.artifact_kind == ArtifactKind::OpenThreads {
            Some(
                thread_state_map
                    .get(&acc.entry_key)
                    .copied()
                    .unwrap_or(OpenThreadStatus::Open),
            )
        } else {
            None
        };

        let _ = acc.first_order;
        result.push(ArtifactEntry {
            entry_id,
            book_root_id: book_root_id.clone(),
            artifact_kind: acc.artifact_kind,
            category: acc.category,
            title,
            fields,
            provenance,
            stale,
            citations: acc.citations,
            thread_state,
        });
    }

    // Timeline entries stay distinct per chapter/passage; detect conflicts by
    // explicitly comparing entries that share the same normalized `when` anchor.
    let mut timeline_by_when: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, entry) in result.iter().enumerate() {
        if entry.artifact_kind == ArtifactKind::Timeline {
            timeline_by_when
                .entry(normalize_text(&entry.title))
                .or_default()
                .push(idx);
        }
    }
    for indices in timeline_by_when.values() {
        if indices.len() < 2 {
            continue;
        }
        let events: Vec<String> = indices
            .iter()
            .filter_map(|&idx| result[idx].fields.get("event").cloned())
            .collect();
        if facts_indicate_conflict(&events) {
            for &idx in indices {
                if result[idx].provenance != ArtifactProvenance::EditedByYou {
                    result[idx].provenance = ArtifactProvenance::Conflict;
                }
            }
        }
    }

    result
}

fn lookup_doc_blocks<'a, F>(
    doc_id: &ItemId,
    cache: &'a mut HashMap<ItemId, Option<(String, Vec<DocumentBlock>)>>,
    read_doc_content: &mut F,
) -> Option<&'a (String, Vec<DocumentBlock>)>
where
    F: FnMut(&ItemId) -> Option<String>,
{
    cache
        .entry(doc_id.clone())
        .or_insert_with(|| {
            read_doc_content(doc_id).map(|content| {
                let blocks = split_document_blocks(&content);
                (content, blocks)
            })
        })
        .as_ref()
}

fn is_suppression_active<F>(
    sup: &ArtifactSuppression,
    current_citations: &[ArtifactCitation],
    cache: &mut HashMap<ItemId, Option<(String, Vec<DocumentBlock>)>>,
    read_doc_content: &mut F,
) -> bool
where
    F: FnMut(&ItemId) -> Option<String>,
{
    for sc in &sup.suppressed_citations {
        // 1. Re-extracted citation matches the suppressed document + quote hash or block hash.
        if current_citations.iter().any(|c| {
            c.document_id == sc.document_id
                && (c.content_hash == sc.content_hash
                    || sha256_hex(c.quote.as_bytes()) == sc.quote_sha256)
        }) {
            return true;
        }
        // 2. Verbatim quote still appears in the document on disk.
        if let Some((content, _)) = lookup_doc_blocks(&sc.document_id, cache, read_doc_content)
            && content.contains(&sc.quote)
        {
            return true;
        }
    }
    false
}

fn compute_entry_stale<F>(
    citations: &[ArtifactCitation],
    slice_revisions: &HashMap<ItemId, String>,
    doc_revisions: &HashMap<ItemId, String>,
    cache: &mut HashMap<ItemId, Option<(String, Vec<DocumentBlock>)>>,
    read_doc_content: &mut F,
) -> bool
where
    F: FnMut(&ItemId) -> Option<String>,
{
    for cite in citations {
        let Some(current_rev) = doc_revisions.get(&cite.document_id) else {
            continue;
        };
        if slice_revisions
            .get(&cite.document_id)
            .is_some_and(|slice_rev| slice_rev == current_rev)
        {
            // Fast path: chapter revision unchanged -> zero content reads.
            continue;
        }
        // Slow path: document changed since slice extraction; check only the cited passage.
        let Some((_, blocks)) = lookup_doc_blocks(&cite.document_id, cache, read_doc_content)
        else {
            return true;
        };
        let still_valid = blocks
            .iter()
            .any(|b| b.content_hash == cite.content_hash && b.plain_text.contains(&cite.quote));
        if !still_valid {
            return true;
        }
    }
    false
}

fn merge_chapter_fields(
    per_chapter: &[(ItemId, BTreeMap<String, String>)],
) -> (BTreeMap<String, String>, bool) {
    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    for (_, fields) in per_chapter {
        for key in fields.keys() {
            all_keys.insert(key.as_str());
        }
    }
    let mut merged = BTreeMap::new();
    let mut conflict = false;

    for key in all_keys {
        let mut distinct_lines: Vec<String> = Vec::new();
        let mut distinct_norms: Vec<String> = Vec::new();
        let mut per_doc_values: Vec<(&ItemId, Vec<String>)> = Vec::new();

        for (doc_id, fields) in per_chapter {
            let Some(val) = fields.get(key) else {
                continue;
            };
            let mut doc_vals = Vec::new();
            for line in val.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let norm = normalize_text(line);
                if !distinct_norms.contains(&norm) {
                    distinct_norms.push(norm);
                    distinct_lines.push(line.to_owned());
                }
                doc_vals.push(line.to_owned());
            }
            if !doc_vals.is_empty() {
                per_doc_values.push((doc_id, doc_vals));
            }
        }

        if key != "when" && distinct_lines.len() >= 2 && facts_indicate_conflict(&distinct_lines) {
            conflict = true;
        }
        if !distinct_lines.is_empty() {
            merged.insert(key.to_owned(), distinct_lines.join("\n"));
        }
    }
    (merged, conflict)
}

/// Deterministic conflict detector across multiple extracted facts for the same entity:
/// catches incompatible ages/numbers, incompatible colors, destroyed/melted vs intact/hanging,
/// incompatible cardinal directions, or incompatible months/seasons.
pub fn facts_indicate_conflict(facts: &[String]) -> bool {
    if facts.len() < 2 {
        return false;
    }
    let lower: Vec<String> = facts.iter().map(|f| normalize_numbers_simple(f)).collect();

    // 1. Incompatible colors (hair/eyes/glass).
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
        // Distinguish compatible pairs (e.g. "brass lantern" isn't in COLORS) from color conflicts.
        let involves_trait = lower.iter().any(|f| {
            f.contains("hair") || f.contains("eye") || f.contains("glass") || f.contains("color")
        });
        if involves_trait {
            return true;
        }
    }

    // 2. Incompatible ages/years on the same entity.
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

    // 3. Incompatible object states (destroyed/melted/shattered vs intact/hanging/ringing).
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

    // 4. Incompatible banks/directions.
    let has_north = lower.iter().any(|f| contains_word(f, "north"));
    let has_south = lower.iter().any(|f| contains_word(f, "south"));
    if has_north && has_south {
        return true;
    }

    // 5. Incompatible seasons/months on the same timeline anchor.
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

/// Formats merged Story notes for the continuity check prompt, excluding entries
/// cited solely by `exclude_document_id` (unless overridden by the writer, since
/// an `Edited by you` fact is authoritative even for its own chapter!).
pub fn format_story_notes_for_prompt(
    entries: &[ArtifactEntry],
    exclude_document_id: Option<&ItemId>,
) -> String {
    let filtered: Vec<&ArtifactEntry> = entries
        .iter()
        .filter(|e| e.artifact_kind == ArtifactKind::StoryNotes)
        .filter(|e| match exclude_document_id {
            None => true,
            Some(doc_id) => {
                e.provenance == ArtifactProvenance::EditedByYou
                    || e.citations.iter().any(|c| &c.document_id != doc_id)
            }
        })
        .collect();
    if filtered.is_empty() {
        return "(no story notes extracted)".to_owned();
    }

    let mut by_cat: BTreeMap<&str, Vec<&ArtifactEntry>> = BTreeMap::new();
    for entry in filtered {
        by_cat.entry(&entry.category).or_default().push(entry);
    }
    let headings = [
        ("character", "Characters"),
        ("place", "Places"),
        ("object", "Objects"),
        ("timeline", "Timeline"),
    ];
    let mut blocks = Vec::new();
    for (cat, heading) in headings {
        let Some(items) = by_cat.get(cat) else {
            continue;
        };
        let mut lines = vec![format!("## {heading}")];
        for entry in items {
            let tag = if entry.provenance == ArtifactProvenance::EditedByYou {
                " [Edited by you — authoritative]"
            } else {
                ""
            };
            lines.push(format!("### {}{tag}", entry.title));
            let fact = entry
                .fields
                .get("fact")
                .map(String::as_str)
                .unwrap_or_default();
            let relevant_cites: Vec<&ArtifactCitation> = match exclude_document_id {
                Some(doc_id) if entry.provenance != ArtifactProvenance::EditedByYou => entry
                    .citations
                    .iter()
                    .filter(|c| &c.document_id != doc_id)
                    .collect(),
                _ => entry.citations.iter().collect(),
            };
            if relevant_cites.is_empty() {
                lines.push(format!("- {fact}"));
            } else {
                for cite in relevant_cites {
                    lines.push(format!(
                        "- [{}] {} (quote: \"{}\")",
                        cite.document_id,
                        fact.replace('\n', "; "),
                        cite.quote
                    ));
                }
            }
        }
        blocks.push(lines.join("\n"));
    }
    blocks.join("\n\n")
}

/// Formats merged Timeline entries for the continuity check prompt.
pub fn format_timeline_for_prompt(
    entries: &[ArtifactEntry],
    exclude_document_id: Option<&ItemId>,
) -> String {
    let filtered: Vec<&ArtifactEntry> = entries
        .iter()
        .filter(|e| e.artifact_kind == ArtifactKind::Timeline)
        .filter(|e| match exclude_document_id {
            None => true,
            Some(doc_id) => {
                e.provenance == ArtifactProvenance::EditedByYou
                    || e.citations.iter().any(|c| &c.document_id != doc_id)
            }
        })
        .collect();
    if filtered.is_empty() {
        return "(no timeline entries extracted)".to_owned();
    }
    let mut lines = Vec::new();
    for entry in filtered {
        let when = entry
            .fields
            .get("when")
            .map(String::as_str)
            .unwrap_or(&entry.title);
        let event = entry
            .fields
            .get("event")
            .map(String::as_str)
            .unwrap_or_default();
        let tag = if entry.provenance == ArtifactProvenance::EditedByYou {
            " [Edited by you]"
        } else {
            ""
        };
        if let Some(cite) = entry.citations.first() {
            lines.push(format!(
                "- [{}] {when}{tag}: {} (quote: \"{}\")",
                cite.document_id,
                event.replace('\n', "; "),
                cite.quote
            ));
        } else {
            lines.push(format!("- {when}{tag}: {}", event.replace('\n', "; ")));
        }
    }
    lines.join("\n")
}

/// Converts a book's merged Story notes and Timeline into compact [`LivingArtifactInput`]
/// blocks included in Chat turns and listed in `What it read` (ADR 0012).
pub fn living_artifacts_for_chat(entries: &[ArtifactEntry]) -> Vec<LivingArtifactInput> {
    let mut out = Vec::new();
    let story_notes: Vec<&ArtifactEntry> = entries
        .iter()
        .filter(|e| e.artifact_kind == ArtifactKind::StoryNotes)
        .collect();
    if !story_notes.is_empty() {
        let mut lines = Vec::new();
        for e in story_notes {
            let fact = e
                .fields
                .get("fact")
                .map(String::as_str)
                .unwrap_or_default()
                .replace('\n', "; ");
            let edited = if e.provenance == ArtifactProvenance::EditedByYou {
                " [Edited by you]"
            } else {
                ""
            };
            lines.push(format!("- {} ({}){edited}: {fact}", e.title, e.category));
        }
        out.push(LivingArtifactInput {
            kind: ArtifactKind::StoryNotes.as_str().to_owned(),
            title: "Story notes".to_owned(),
            content: lines.join("\n"),
        });
    }

    let timeline: Vec<&ArtifactEntry> = entries
        .iter()
        .filter(|e| e.artifact_kind == ArtifactKind::Timeline)
        .collect();
    if !timeline.is_empty() {
        let mut lines = Vec::new();
        for e in timeline {
            let when = e.fields.get("when").map(String::as_str).unwrap_or(&e.title);
            let event = e
                .fields
                .get("event")
                .map(String::as_str)
                .unwrap_or_default()
                .replace('\n', "; ");
            let edited = if e.provenance == ArtifactProvenance::EditedByYou {
                " [Edited by you]"
            } else {
                ""
            };
            lines.push(format!("- {when}{edited}: {event}"));
        }
        out.push(LivingArtifactInput {
            kind: ArtifactKind::Timeline.as_str().to_owned(),
            title: "Timeline".to_owned(),
            content: lines.join("\n"),
        });
    }
    out
}

/// One resolved continuity finding ready for cross-document deduplication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedContinuityCandidate {
    pub note: String,
    pub passages: Vec<(ItemId, String, String)>, // (document_id, block_content_hash, verbatim_quote)
}

/// Canonical deduplication key for a cross-document continuity finding: sorted
/// `(document_id, normalized_quote)` spans (ADR 0013).
pub fn continuity_dedup_key(passages: &[(ItemId, String, String)]) -> Vec<(String, String)> {
    let mut keys: Vec<(String, String)> = passages
        .iter()
        .map(|(doc_id, _, quote)| (doc_id.as_str().to_owned(), normalize_text(quote)))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Deterministic UUID v5 for a continuity finding derived from its sorted
/// `(document_id, normalized_quote)` pairs so checking from Chapter A or
/// Chapter B produces the exact same finding ID.
pub fn continuity_finding_id(passages: &[(ItemId, String, String)]) -> writer_domain::FindingId {
    let keys = continuity_dedup_key(passages);
    let mut raw = String::from("continuity:");
    for (doc, q) in keys {
        raw.push_str(&doc);
        raw.push(':');
        raw.push_str(&q);
        raw.push('|');
    }
    let uuid = deterministic_uuid_v5("continuity", "finding", &raw);
    writer_domain::FindingId::parse(&uuid).expect("deterministic UUID v5 is valid")
}

/// Deduplicates continuity findings across chapters by sorted
/// `(documentId, normalizedQuote)` pair into one finding carrying both entries
/// in `passages[]` (ADR 0013).
pub fn deduplicate_continuity_candidates(
    candidates: Vec<ResolvedContinuityCandidate>,
) -> Vec<ResolvedContinuityCandidate> {
    let mut seen: HashSet<Vec<(String, String)>> = HashSet::new();
    let mut out = Vec::new();
    for cand in candidates {
        let key = continuity_dedup_key(&cand.passages);
        if key.is_empty() {
            continue;
        }
        if seen.insert(key) {
            out.push(cand);
        }
    }
    out
}

// --- Deterministic scripted extraction and continuity rules for offline tests ---

/// Deterministic offline Story notes extractor used by `ScriptedProvider` for
/// tests and Playwright E2E runs without requiring Ollama.
pub fn scripted_extract_story_notes(
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
) -> Vec<ArtifactSliceEntry> {
    let blocks = split_document_blocks(markdown);
    let mut entries: Vec<RawStoryNoteEntry> = Vec::new();

    for block in &blocks {
        for sentence in split_sentences(&block.plain_text) {
            let trimmed = sentence.trim();
            if trimmed.split_whitespace().count() < 4 {
                continue;
            }
            let lower = trimmed.to_lowercase();

            // Detect brass lantern / lantern glass color (ADR 0011 canonical example).
            if lower.contains("lantern")
                && let Some(color) = find_glass_color(&lower)
            {
                entries.push(RawStoryNoteEntry {
                    category: "object".to_owned(),
                    entity: "Brass Lantern".to_owned(),
                    fact: format!("{color} glass lantern"),
                    quote: trim_quote(trimmed),
                });
            }

            // Detect Harbor Bell / bronze bell state.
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
                entries.push(RawStoryNoteEntry {
                    category: "object".to_owned(),
                    entity: "Harbor Bell".to_owned(),
                    fact,
                    quote: trim_quote(trimmed),
                });
            }

            // Detect foundry bank location.
            if lower.contains("foundry")
                && (lower.contains("north bank") || lower.contains("south bank"))
            {
                let fact = if lower.contains("north bank") {
                    "Located on the north bank of the river".to_owned()
                } else {
                    "Located on the south bank on the salt tide".to_owned()
                };
                entries.push(RawStoryNoteEntry {
                    category: "place".to_owned(),
                    entity: "Foundry".to_owned(),
                    fact,
                    quote: trim_quote(trimmed),
                });
            }

            // Detect explicit hair or eye color traits tied to a capitalized name.
            if (lower.contains("hair") || lower.contains("eyes"))
                && let Some(color) = find_trait_color(&lower)
                && let Some(name) = first_proper_name(trimmed)
            {
                let trait_kind = if lower.contains("hair") {
                    "hair"
                } else {
                    "eyes"
                };
                entries.push(RawStoryNoteEntry {
                    category: "character".to_owned(),
                    entity: name,
                    fact: format!("Has {color} {trait_kind}"),
                    quote: trim_quote(trimmed),
                });
            }

            // Detect explicit ages ("twenty-four", "thirty-one", "24 years old", etc.) tied to a name.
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
                entries.push(RawStoryNoteEntry {
                    category: "character".to_owned(),
                    entity: name,
                    fact: format!("Age {age}"),
                    quote: trim_quote(trimmed),
                });
            }
        }
    }

    let raw = serde_json::json!({ "entries": entries.iter().map(|e| json!({
        "category": e.category,
        "entity": e.entity,
        "fact": e.fact,
        "quote": e.quote,
    })).collect::<Vec<_>>() })
    .to_string();
    parse_story_notes_response(&raw, book_root_id, document_id, markdown).unwrap_or_default()
}

/// Deterministic offline Timeline extractor used by `ScriptedProvider`.
pub fn scripted_extract_timeline(
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
) -> Vec<ArtifactSliceEntry> {
    let blocks = split_document_blocks(markdown);
    let mut entries: Vec<serde_json::Value> = Vec::new();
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

    for block in &blocks {
        for sentence in split_sentences(&block.plain_text) {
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
            entries.push(json!({
                "when": when,
                "event": trim_quote(trimmed),
                "quote": trim_quote(trimmed),
            }));
        }
    }

    let raw = json!({ "entries": entries }).to_string();
    parse_timeline_response(&raw, book_root_id, document_id, markdown).unwrap_or_default()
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
) -> Vec<ResolvedContinuityCandidate> {
    let mut items = scripted_check_continuity(book_root_id, document_id, markdown, merged);
    let is_default_model = model == default_model;
    let is_default_prompt =
        prompt_name.is_none() || prompt_name == Some(crate::prompt::CONTINUITY_PROMPT_NAME);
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

/// Deterministic offline Continuity checker used by `ScriptedProvider`.
/// Compares the chapter's extracted facts against merged Story notes & Timeline
/// (strictly respecting `Edited by you` overrides!) and also checks within-chapter conflicts.
pub fn scripted_check_continuity(
    book_root_id: &ItemId,
    document_id: &ItemId,
    markdown: &str,
    merged_entries: &[ArtifactEntry],
) -> Vec<ResolvedContinuityCandidate> {
    let local_notes = scripted_extract_story_notes(book_root_id, document_id, markdown);
    let local_timeline = scripted_extract_timeline(book_root_id, document_id, markdown);
    let mut candidates = Vec::new();

    // 1. Check each local story-note fact against merged entries (both cross-chapter and overrides!).
    for local in &local_notes {
        let local_fact = local
            .fields
            .get("fact")
            .map(String::as_str)
            .unwrap_or_default();
        let Some(local_cite) = local.citations.first() else {
            continue;
        };

        // Within-chapter conflict on the same entity.
        let local_lines: Vec<String> = local_fact.lines().map(str::to_owned).collect();
        if local_lines.len() >= 2
            && facts_indicate_conflict(&local_lines)
            && local.citations.len() >= 2
        {
            candidates.push(ResolvedContinuityCandidate {
                note: format!(
                    "{} has conflicting details within this chapter ({}).",
                    local.title,
                    local_lines.join(" vs. ")
                ),
                passages: vec![
                    (
                        local.citations[0].document_id.clone(),
                        local.citations[0].content_hash.clone(),
                        local.citations[0].quote.clone(),
                    ),
                    (
                        local.citations[1].document_id.clone(),
                        local.citations[1].content_hash.clone(),
                        local.citations[1].quote.clone(),
                    ),
                ],
            });
        }

        // Compare against merged StoryNotes entries.
        for merged in merged_entries
            .iter()
            .filter(|e| e.artifact_kind == ArtifactKind::StoryNotes)
        {
            let same_entity = merged.entry_id == local.entry_id
                || normalize_text(&merged.title) == normalize_text(&local.title)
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
                // Compare this chapter's fact directly against the writer's authoritative override!
                let pair = vec![local_fact.to_owned(), merged_fact.to_owned()];
                if facts_indicate_conflict(&pair) {
                    let mut passages = vec![(
                        local_cite.document_id.clone(),
                        local_cite.content_hash.clone(),
                        local_cite.quote.clone(),
                    )];
                    if let Some(other) = merged
                        .citations
                        .iter()
                        .find(|c| &c.document_id != document_id)
                    {
                        passages.push((
                            other.document_id.clone(),
                            other.content_hash.clone(),
                            other.quote.clone(),
                        ));
                    }
                    candidates.push(ResolvedContinuityCandidate {
                        note: format!(
                            "{} conflicts with your Story notes ({merged_fact}).",
                            merged.title
                        ),
                        passages,
                    });
                }
            } else {
                // Cross-chapter comparison against citations from OTHER chapters.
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
                combined_facts.push(local_fact.to_owned());
                if facts_indicate_conflict(&combined_facts) {
                    let other = other_cites[0];
                    candidates.push(ResolvedContinuityCandidate {
                        note: format!(
                            "{} conflicts with an earlier chapter in Story notes ({}).",
                            merged.title,
                            merged_fact.replace('\n', " vs. ")
                        ),
                        passages: vec![
                            (
                                other.document_id.clone(),
                                other.content_hash.clone(),
                                other.quote.clone(),
                            ),
                            (
                                local_cite.document_id.clone(),
                                local_cite.content_hash.clone(),
                                local_cite.quote.clone(),
                            ),
                        ],
                    });
                }
            }
        }
    }

    // 2. Check within-chapter and cross-chapter timeline season/month contradictions
    //    (e.g. November frost vs August humidity on the same day).
    if local_timeline.len() >= 2 {
        let events: Vec<String> = local_timeline
            .iter()
            .filter_map(|e| e.fields.get("event").cloned())
            .collect();
        if facts_indicate_conflict(&events)
            && let (Some(c1), Some(c2)) = (
                local_timeline[0].citations.first(),
                local_timeline[1].citations.first(),
            )
        {
            candidates.push(ResolvedContinuityCandidate {
                note:
                    "The chapter's timeline states incompatible months or seasons on the same day."
                        .to_owned(),
                passages: vec![
                    (
                        c1.document_id.clone(),
                        c1.content_hash.clone(),
                        c1.quote.clone(),
                    ),
                    (
                        c2.document_id.clone(),
                        c2.content_hash.clone(),
                        c2.quote.clone(),
                    ),
                ],
            });
        }
    }
    for local_tl in &local_timeline {
        let Some(local_cite) = local_tl.citations.first() else {
            continue;
        };
        let local_event = local_tl
            .fields
            .get("event")
            .map(String::as_str)
            .unwrap_or_default();
        let local_when = normalize_text(&local_tl.title);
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
            if facts_indicate_conflict(&[local_event.to_owned(), other_event.to_owned()]) {
                candidates.push(ResolvedContinuityCandidate {
                    note: format!(
                        "Timeline entry ({}) conflicts with another chapter's timeline.",
                        local_tl.title
                    ),
                    passages: vec![
                        (
                            other_cite.document_id.clone(),
                            other_cite.content_hash.clone(),
                            other_cite.quote.clone(),
                        ),
                        (
                            local_cite.document_id.clone(),
                            local_cite.content_hash.clone(),
                            local_cite.quote.clone(),
                        ),
                    ],
                });
            }
        }
    }

    deduplicate_continuity_candidates(candidates)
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
            // Include an immediately following capitalized surname if present.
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
    use writer_domain::{AuditOutcome, AuditRecord, SuppressedCitation, TriggerKind, WhatItRead};

    fn id(n: u32) -> ItemId {
        ItemId::parse(&format!("a0000000-0000-4000-8000-{n:012x}")).unwrap()
    }

    fn make_slice(
        book: &ItemId,
        doc: &ItemId,
        kind: ArtifactKind,
        rev: &str,
        entries: Vec<ArtifactSliceEntry>,
    ) -> ArtifactSlice {
        let wir = WhatItRead {
            sources: vec![],
            reason: "Chapter settled".to_owned(),
            trigger: TriggerKind::ChapterSettled,
            model: "scripted".to_owned(),
            prompt_version: Some("story-notes-focused@test".to_owned()),
            total_words: 450,
            dropped_history_turns: 0,
        };
        ArtifactSlice {
            book_root_id: book.clone(),
            document_id: doc.clone(),
            artifact_kind: kind,
            content_hash: rev.to_owned(),
            extracted_at: "2026-12-04T00:00:00.000000Z".to_owned(),
            what_it_read: wir.clone(),
            audit: AuditRecord {
                what_it_read: wir,
                prompt_digest: None,
                outcome: AuditOutcome::Completed,
                error_code: None,
                started_at: "2026-12-04T00:00:00.000000Z".to_owned(),
                completed_at: Some("2026-12-04T00:00:01.000000Z".to_owned()),
                metrics: None,
            },
            entries,
        }
    }

    #[test]
    fn merge_canonicalizes_names_preserves_conflicts_and_applies_overrides() {
        let book = id(1);
        let ch1 = id(11);
        let ch2 = id(12);
        let md1 = "Maren Lind had bright red hair braided down her back.\n\nThe brass lantern glowed with green glass.\n";
        let md2 = "Maren tucked her jet-black hair behind her ear.\n\nThe brass lantern glowed with blue glass.\n";

        let s1 = make_slice(
            &book,
            &ch1,
            ArtifactKind::StoryNotes,
            "rev1",
            scripted_extract_story_notes(&book, &ch1, md1),
        );
        let s2 = make_slice(
            &book,
            &ch2,
            ArtifactKind::StoryNotes,
            "rev2",
            scripted_extract_story_notes(&book, &ch2, md2),
        );

        let order = HashMap::from([(ch1.clone(), 0), (ch2.clone(), 1)]);
        let revs = HashMap::from([
            (ch1.clone(), "rev1".to_owned()),
            (ch2.clone(), "rev2".to_owned()),
        ]);

        let merged = merge_book_artifacts(
            &book,
            &[s1.clone(), s2.clone()],
            &ArtifactOverlays::default(),
            &order,
            &revs,
            |_| None,
        );
        let maren = merged
            .iter()
            .find(|e| e.title == "Maren Lind")
            .expect("canonicalized Maren Lind");
        assert_eq!(maren.provenance, ArtifactProvenance::Conflict);
        assert_eq!(maren.citations.len(), 2);
        assert!(!maren.stale);

        let lantern = merged
            .iter()
            .find(|e| e.title == "Brass Lantern")
            .expect("Brass Lantern");
        assert_eq!(lantern.provenance, ArtifactProvenance::Conflict);

        // Writer override pins Brass Lantern to blue glass with EditedByYou provenance.
        let mut ov_fields = BTreeMap::new();
        ov_fields.insert("fact".to_owned(), "blue glass lantern".to_owned());
        let overlays = ArtifactOverlays {
            overrides: vec![ArtifactOverride {
                entry_id: lantern.entry_id.clone(),
                book_root_id: book.clone(),
                artifact_kind: ArtifactKind::StoryNotes,
                entry_key: "object:brass lantern".to_owned(),
                title: "Brass Lantern".to_owned(),
                fields: ov_fields,
                edited_at: "2026-12-04T00:01:00.000000Z".to_owned(),
            }],
            suppressions: vec![],
            open_thread_states: vec![],
        };
        let merged_with_ov =
            merge_book_artifacts(&book, &[s1, s2], &overlays, &order, &revs, |_| None);
        let lantern_ov = merged_with_ov
            .iter()
            .find(|e| e.title == "Brass Lantern")
            .unwrap();
        assert_eq!(lantern_ov.provenance, ArtifactProvenance::EditedByYou);
        assert_eq!(
            lantern_ov.fields.get("fact").map(String::as_str),
            Some("blue glass lantern")
        );

        // Continuity check against the override flags Chapter 1 (green) and clears Chapter 2 (blue)!
        let ch1_findings = scripted_check_continuity(&book, &ch1, md1, &merged_with_ov);
        assert!(
            ch1_findings
                .iter()
                .any(|f| f.note.contains("Brass Lantern"))
        );
        let ch2_findings = scripted_check_continuity(&book, &ch2, md2, &merged_with_ov);
        assert!(
            !ch2_findings
                .iter()
                .any(|f| f.note.contains("Brass Lantern"))
        );
    }

    #[test]
    fn suppression_holds_across_unrelated_chapter_edits_and_staleness_is_passage_scoped() {
        let book = id(1);
        let ch1 = id(11);
        let md1 =
            "The brass lantern glowed with green glass.\n\nRain tapped on the harbor window.\n";
        let md1_unrelated_edit = "The brass lantern glowed with green glass.\n\nHeavy rain tapped on the harbor window.\n";
        let md1_cited_edit =
            "The brass lantern glowed with amber glass.\n\nRain tapped on the harbor window.\n";

        let entries = scripted_extract_story_notes(&book, &ch1, md1);
        let lantern = &entries[0];
        let cite = &lantern.citations[0];
        let slice = make_slice(
            &book,
            &ch1,
            ArtifactKind::StoryNotes,
            "rev-old",
            entries.clone(),
        );
        let order = HashMap::from([(ch1.clone(), 0)]);
        let revs_changed = HashMap::from([(ch1.clone(), "rev-new".to_owned())]);

        // Unrelated edit elsewhere in ch1: entry is NOT stale!
        let merged_unrelated = merge_book_artifacts(
            &book,
            std::slice::from_ref(&slice),
            &ArtifactOverlays::default(),
            &order,
            &revs_changed,
            |_| Some(md1_unrelated_edit.to_owned()),
        );
        assert_eq!(merged_unrelated.len(), 1);
        assert!(!merged_unrelated[0].stale);

        // Edit to the cited passage itself: entry IS stale!
        let merged_cited_edit = merge_book_artifacts(
            &book,
            std::slice::from_ref(&slice),
            &ArtifactOverlays::default(),
            &order,
            &revs_changed,
            |_| Some(md1_cited_edit.to_owned()),
        );
        assert_eq!(merged_cited_edit.len(), 1);
        assert!(merged_cited_edit[0].stale);

        // Suppression holds across unrelated edits (quote still verbatim in doc),
        // and lifts only when the cited passage changes and a fresh slice re-extracts it.
        let sup_overlays = ArtifactOverlays {
            overrides: vec![],
            suppressions: vec![ArtifactSuppression {
                entry_id: lantern.entry_id.clone(),
                book_root_id: book.clone(),
                artifact_kind: ArtifactKind::StoryNotes,
                entry_key: lantern.entry_key.clone(),
                suppressed_citations: vec![SuppressedCitation {
                    document_id: ch1.clone(),
                    content_hash: cite.content_hash.clone(),
                    quote_sha256: sha256_hex(cite.quote.as_bytes()),
                    quote: cite.quote.clone(),
                }],
                deleted_at: "2026-12-04T00:02:00.000000Z".to_owned(),
            }],
            open_thread_states: vec![],
        };
        let still_suppressed = merge_book_artifacts(
            &book,
            std::slice::from_ref(&slice),
            &sup_overlays,
            &order,
            &revs_changed,
            |_| Some(md1_unrelated_edit.to_owned()),
        );
        assert!(still_suppressed.is_empty());

        let fresh_slice = make_slice(
            &book,
            &ch1,
            ArtifactKind::StoryNotes,
            "rev-new",
            scripted_extract_story_notes(&book, &ch1, md1_cited_edit),
        );
        let lifted = merge_book_artifacts(
            &book,
            &[fresh_slice],
            &sup_overlays,
            &order,
            &revs_changed,
            |_| Some(md1_cited_edit.to_owned()),
        );
        assert_eq!(lifted.len(), 1);
        assert_eq!(
            lifted[0].fields.get("fact").map(String::as_str),
            Some("amber glass lantern")
        );
    }

    #[test]
    fn cross_document_continuity_dedup_collapses_ab_and_ba() {
        let ch1 = id(1);
        let ch3 = id(3);
        let f_ab = ResolvedContinuityCandidate {
            note: "Age differs".to_owned(),
            passages: vec![
                (
                    ch1.clone(),
                    "h1".to_owned(),
                    "Soren, twenty-four".to_owned(),
                ),
                (
                    ch3.clone(),
                    "h3".to_owned(),
                    "Soren had just turned thirty-one".to_owned(),
                ),
            ],
        };
        let f_ba = ResolvedContinuityCandidate {
            note: "Soren age conflicts".to_owned(),
            passages: vec![
                (
                    ch3.clone(),
                    "h3".to_owned(),
                    "Soren had just turned thirty-one".to_owned(),
                ),
                (
                    ch1.clone(),
                    "h1".to_owned(),
                    "Soren, twenty-four".to_owned(),
                ),
            ],
        };
        assert_eq!(
            continuity_finding_id(&f_ab.passages),
            continuity_finding_id(&f_ba.passages)
        );
        let deduped = deduplicate_continuity_candidates(vec![f_ab, f_ba]);
        assert_eq!(deduped.len(), 1);
    }

    #[test]
    fn timeline_entries_with_matching_when_across_chapters_stay_separate_and_detect_explicit_conflicts()
     {
        let book = id(1);
        let ch1 = id(2);
        let ch2 = id(3);

        // Two distinct non-conflicting events sharing the label "Monday morning".
        let md1 = "Monday morning broke grey over the harbor pier as Maren opened the lockhouse.";
        let md2 = "Monday morning arrived while Jonah unloaded the timber crates along the wharf.";
        let slice1 = make_slice(
            &book,
            &ch1,
            ArtifactKind::Timeline,
            "rev1",
            scripted_extract_timeline(&book, &ch1, md1),
        );
        let slice2 = make_slice(
            &book,
            &ch2,
            ArtifactKind::Timeline,
            "rev2",
            scripted_extract_timeline(&book, &ch2, md2),
        );
        assert_eq!(slice1.entries.len(), 1);
        assert_eq!(slice2.entries.len(), 1);
        assert_ne!(slice1.entries[0].entry_key, slice2.entries[0].entry_key);
        assert_ne!(slice1.entries[0].entry_id, slice2.entries[0].entry_id);

        let mut order = HashMap::new();
        order.insert(ch1.clone(), 0);
        order.insert(ch2.clone(), 1);
        let mut revs = HashMap::new();
        revs.insert(ch1.clone(), "rev1".to_owned());
        revs.insert(ch2.clone(), "rev2".to_owned());

        let merged = merge_book_artifacts(
            &book,
            &[slice1.clone(), slice2.clone()],
            &ArtifactOverlays::default(),
            &order,
            &revs,
            |_| None,
        );
        assert_eq!(merged.len(), 2);
        assert!(
            merged
                .iter()
                .all(|e| e.provenance == ArtifactProvenance::Extracted)
        );
        assert_eq!(merged[0].citations.len(), 1);
        assert_eq!(merged[1].citations.len(), 1);

        // An override on Chapter 1's Monday morning entry leaves Chapter 2's untouched.
        let mut ov_fields = BTreeMap::new();
        ov_fields.insert("when".to_owned(), "Monday morning".to_owned());
        ov_fields.insert(
            "event".to_owned(),
            "Maren opened the south lockhouse.".to_owned(),
        );
        let overlays = ArtifactOverlays {
            overrides: vec![ArtifactOverride {
                entry_id: slice1.entries[0].entry_id.clone(),
                book_root_id: book.clone(),
                artifact_kind: ArtifactKind::Timeline,
                entry_key: slice1.entries[0].entry_key.clone(),
                title: "Monday morning".to_owned(),
                fields: ov_fields,
                edited_at: "2026-12-05T00:00:00.000000Z".to_owned(),
            }],
            suppressions: vec![],
            open_thread_states: vec![],
        };
        let with_ov =
            merge_book_artifacts(&book, &[slice1, slice2], &overlays, &order, &revs, |_| None);
        assert_eq!(with_ov.len(), 2);
        assert_eq!(with_ov[0].provenance, ArtifactProvenance::EditedByYou);
        assert_eq!(with_ov[1].provenance, ArtifactProvenance::Extracted);

        // Explicit conflict comparison: two entries on the same normalized `when`
        // stating incompatible months stay separate entries and are flagged Conflict.
        let raw_c1 = serde_json::json!({
            "entries": [{
                "when": "Monday morning",
                "event": "November frost glazed the stone steps before dawn.",
                "quote": "November frost glazed the stone steps before dawn."
            }]
        })
        .to_string();
        let raw_c2 = serde_json::json!({
            "entries": [{
                "when": "Monday morning",
                "event": "August heat shimmered across the dry harbor stones.",
                "quote": "August heat shimmered across the dry harbor stones."
            }]
        })
        .to_string();
        let c_md1 = "November frost glazed the stone steps before dawn.";
        let c_md2 = "August heat shimmered across the dry harbor stones.";
        let c_slice1 = make_slice(
            &book,
            &ch1,
            ArtifactKind::Timeline,
            "rev1",
            parse_timeline_response(&raw_c1, &book, &ch1, c_md1).unwrap(),
        );
        let c_slice2 = make_slice(
            &book,
            &ch2,
            ArtifactKind::Timeline,
            "rev2",
            parse_timeline_response(&raw_c2, &book, &ch2, c_md2).unwrap(),
        );
        let conflicted = merge_book_artifacts(
            &book,
            &[c_slice1, c_slice2],
            &ArtifactOverlays::default(),
            &order,
            &revs,
            |_| None,
        );
        assert_eq!(conflicted.len(), 2);
        assert!(
            conflicted
                .iter()
                .all(|e| e.provenance == ArtifactProvenance::Conflict)
        );
    }
}
