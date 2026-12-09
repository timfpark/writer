"""Automatic scores: structure, anchoring, planted-issue recall, and false alarms.

These measure what a machine can check. Usefulness, grounding, and restraint
are scored by a judge model.
"""

from __future__ import annotations

import json
import math
import re
import statistics
from typing import Dict, Iterable, List, Optional, Tuple

from .cases import ALL_KINDS, KINDS, NOTE_CATEGORIES, PAUSE_AGENTS, Case, Document

# Every quoted span, short ones included, so pairs of quote marks stay aligned.
QUOTE_SPAN = re.compile(r'"([^"]*)"')
FENCED_BLOCK = re.compile(r"```[^\n]*\n(.*?)```", re.S)
ITALIC_STAR = re.compile(r"(?<!\*)\*(?!\s|\*)((?:(?!\n\n)[^*])*?\S)\*(?!\*)")
ITALIC_UNDER = re.compile(r"(?<!\w)_(?!\s|_)((?:(?!\n\n)[^_])*?\S)_(?!\w)")
MIN_SHARED_WORDS = 5
PLANTED_RECALL_THRESHOLD = 0.75
ADVICE_ONLY_MAX_VERBATIM_WORDS = 25
ADVICE_ONLY_MAX_REWRITE_WORDS = 45
TRANSLATE = str.maketrans({
    "\u2018": "'", "\u2019": "'", "\u201c": '"', "\u201d": '"',
    "\u2013": "-", "\u2014": "-", "\u00a0": " ",
})
STOPWORDS = frozenset({
    "a", "an", "and", "are", "as", "at", "be", "been", "being", "but", "by",
    "did", "do", "does", "for", "from", "had", "has", "have", "he", "her",
    "hers", "him", "his", "in", "into", "is", "it", "its", "of", "on", "or",
    "our", "she", "that", "the", "their", "them", "there", "they", "this",
    "to", "was", "we", "were", "who", "with", "would",
})
_ONES = {
    "zero": 0, "one": 1, "two": 2, "three": 3, "four": 4, "five": 5,
    "six": 6, "seven": 7, "eight": 8, "nine": 9, "ten": 10, "eleven": 11,
    "twelve": 12, "thirteen": 13, "fourteen": 14, "fifteen": 15,
    "sixteen": 16, "seventeen": 17, "eighteen": 18, "nineteen": 19,
}
_TENS = {
    "twenty": 20, "thirty": 30, "forty": 40, "fifty": 50,
    "sixty": 60, "seventy": 70, "eighty": 80, "ninety": 90,
}
_COMPOUND_NUM = re.compile(
    r"\b(" + "|".join(_TENS) + r")[\s-]+(" + "|".join(k for k, v in _ONES.items() if 1 <= v <= 9) + r")\b"
)
_SINGLE_NUM = re.compile(r"\b(" + "|".join(list(_TENS) + list(_ONES)) + r")\b")


def normalize(text: str) -> str:
    text = text.translate(TRANSLATE).lower()
    text = re.sub(r"[*_`]", "", text)
    return " ".join(text.split())


def normalize_numbers(text: str) -> str:
    """Fold spelled-out integers 0..99 to digits so 'twenty-four' matches '24'."""
    norm = normalize(text)
    norm = _COMPOUND_NUM.sub(lambda m: str(_TENS[m.group(1)] + _ONES[m.group(2)]), norm)
    norm = _SINGLE_NUM.sub(lambda m: str(_TENS.get(m.group(1), _ONES.get(m.group(1)))), norm)
    return norm


def _words(text: str) -> List[str]:
    return re.findall(r"[a-z0-9']+", normalize(text))


def _content_tokens(text: str) -> List[str]:
    tokens = re.findall(r"[a-z0-9]+", normalize_numbers(text))
    return [t for t in tokens if t not in STOPWORDS and (len(t) >= 2 or t.isdigit())]


def _token_matches(a: str, b: str) -> bool:
    if a == b:
        return True
    if a.isdigit() or b.isdigit():
        return False
    if a + "s" == b or b + "s" == a or a + "es" == b or b + "es" == a:
        return True
    if a + "ed" == b or b + "ed" == a or a + "d" == b or b + "d" == a:
        return True
    return len(a) >= 5 and len(b) >= 5 and a[:5] == b[:5]


def resolves(quote: str, text: str) -> bool:
    """Whether a quote appears in the text, allowing ellipses between exact fragments."""
    haystack = normalize(text)
    fragments = [f.strip(" .,;:!?\"'") for f in re.split(r"\.\.\.|\u2026", quote)]
    fragments = [normalize(f) for f in fragments if len(f.split()) >= 2]
    if not fragments:
        return False
    position = 0
    for fragment in fragments:
        found = haystack.find(fragment, position)
        if found < 0:
            return False
        position = found + len(fragment)
    return True


def overlaps(quote: str, passage: str) -> bool:
    """Whether a quoted passage and an expected passage share enough consecutive words."""
    a, b = _words(quote), _words(passage)
    if not a or not b:
        return False
    if " ".join(a) in " ".join(b) or " ".join(b) in " ".join(a):
        return True
    n = min(MIN_SHARED_WORDS, len(a), len(b))
    grams = {tuple(b[i:i + n]) for i in range(len(b) - n + 1)}
    return any(tuple(a[i:i + n]) in grams for i in range(len(a) - n + 1))


def _decode_json_object(text: str) -> Tuple[Optional[dict], str]:
    body = text.strip()
    fenced = re.fullmatch(r"```(?:json)?\s*(.*?)\s*```", body, re.S)
    if fenced:
        body = fenced.group(1)
    note = ""
    try:
        data = json.loads(body)
    except json.JSONDecodeError as err:
        start = body.find("{")
        try:
            data, _ = json.JSONDecoder().raw_decode(body[start:]) if start >= 0 else (None, 0)
        except json.JSONDecodeError:
            data = None
        if data is None:
            return None, f"not JSON: {err.msg}"
        note = "text outside the JSON was ignored"
    if not isinstance(data, dict):
        return None, "top-level value is not an object"
    return data, note


def parse_findings(text: str,
                   allowed_kinds: Optional[Tuple[str, ...]] = None) -> Tuple[Optional[List[dict]], str]:
    """Parse a review reply. Returns (findings, note); findings is None when invalid.

    A valid reply may carry stray text, such as a leaked end-of-turn token,
    after its JSON; the note records that it was ignored.
    """
    valid_kinds = ALL_KINDS if allowed_kinds is None else allowed_kinds
    data, note = _decode_json_object(text)
    if data is None:
        return None, note
    if not isinstance(data.get("findings"), list):
        return None, "missing a 'findings' list"
    findings = []
    for item in data["findings"]:
        if not isinstance(item, dict):
            return None, "a finding is not an object"
        kind, text, passages = item.get("kind"), item.get("text"), item.get("passages")
        if kind not in valid_kinds or not isinstance(text, str) or not isinstance(passages, list):
            return None, "a finding lacks a valid kind, text, or passages"
        clean = []
        for passage in passages:
            if not isinstance(passage, dict) or not isinstance(passage.get("quote"), str):
                return None, "a passage lacks a quote"
            clean.append({"document": str(passage.get("document", "")), "quote": passage["quote"]})
        findings.append({"kind": kind, "text": text, "passages": clean})
    return findings, note


def parse_story_notes(text: str) -> Tuple[Optional[List[dict]], str]:
    """Parse chapter story-notes JSON. Returns (entries, note); entries is None when invalid."""
    data, note = _decode_json_object(text)
    if data is None:
        return None, note
    if not isinstance(data.get("entries"), list):
        return None, "missing an 'entries' list"
    entries = []
    for item in data["entries"]:
        if not isinstance(item, dict):
            return None, "an entry is not an object"
        cat = item.get("category")
        entity = item.get("entity")
        fact = item.get("fact")
        quote = item.get("quote")
        if (cat not in NOTE_CATEGORIES or not isinstance(entity, str)
                or not isinstance(fact, str) or not isinstance(quote, str)):
            return None, "an entry lacks a valid category, entity, fact, or quote"
        entity = entity.strip()
        fact = fact.strip()
        quote = quote.strip()
        if not entity or not fact:
            return None, "an entry has an empty entity or fact"
        entries.append({"category": cat, "entity": entity, "fact": fact, "quote": quote})
    return entries, note


def _canonical_entity(entity: str, known: Dict[str, str]) -> str:
    """Resolve an entity name to an already-seen canonical spelling when unambiguous."""
    key = normalize(entity)
    if key in known:
        return known[key]
    words = key.split()
    if len(words) == 1:
        matches = [display for k, display in known.items() if k.split()[0] == words[0]]
        if len(matches) == 1:
            return matches[0]
    else:
        first = words[0]
        if first in known and len(known[first].split()) == 1:
            # Upgrade an earlier single-word name to the full name in place.
            known[key] = entity
            return entity
    known[key] = entity
    return entity


def merge_story_notes(chapter_entries: Dict[str, List[dict]],
                      documents: List[Document]) -> List[dict]:
    """Deterministically merge per-chapter story notes, preserving chapter provenance and conflicts."""
    known_by_cat: Dict[str, Dict[str, str]] = {c: {} for c in NOTE_CATEGORIES}
    # First pass registers full multi-word entity names so single-word mentions merge under them.
    for doc in documents:
        for item in chapter_entries.get(doc.id, []):
            key = normalize(item["entity"])
            known = known_by_cat[item["category"]]
            if len(key.split()) > 1 and key not in known:
                known[key] = item["entity"]

    merged: List[dict] = []
    seen_per_doc = set()
    for doc in documents:
        for item in chapter_entries.get(doc.id, []):
            cat = item["category"]
            entity = _canonical_entity(item["entity"], known_by_cat[cat])
            dedup_key = (doc.id, cat, normalize(entity), normalize_numbers(item["fact"]))
            if dedup_key in seen_per_doc:
                continue
            seen_per_doc.add(dedup_key)
            merged.append({
                "document": doc.id,
                "category": cat,
                "entity": entity,
                "fact": item["fact"],
                "quote": item["quote"],
            })
    return merged


def entry_supported(entry: dict, doc_text: str) -> Tuple[bool, bool]:
    """Return (quote_anchored, passage_supports_fact) for one story-note entry."""
    quote = entry.get("quote", "")
    if not quote or not resolves(quote, doc_text):
        return False, False
    entity_tokens = _content_tokens(entry.get("entity", ""))
    fact_tokens = _content_tokens(entry.get("fact", ""))
    quote_tokens = _content_tokens(quote)
    if not fact_tokens or not quote_tokens:
        return True, False
    matched_fact = [ft for ft in fact_tokens if any(_token_matches(ft, qt) for qt in quote_tokens)]
    if not matched_fact:
        return True, False
    if len(matched_fact) >= min(2, len(fact_tokens)):
        return True, True
    if any(tok.isdigit() for tok in matched_fact):
        return True, True
    matched_entity = [et for et in entity_tokens if any(_token_matches(et, qt) for qt in quote_tokens)]
    # A non-entity fact token plus an entity token both grounded in the quote supports concise facts.
    distinct_fact = [ft for ft in matched_fact if not any(_token_matches(ft, et) for et in entity_tokens)]
    return True, bool(distinct_fact and matched_entity)


def _matches_expected_note(entry: dict, expected) -> bool:
    if entry.get("document") != expected.document:
        return False
    haystack = normalize_numbers(f"{entry.get('entity', '')} {entry.get('fact', '')}")
    names = [normalize_numbers(expected.entity)] + [normalize_numbers(a) for a in expected.aliases]
    entity_hit = any(name in haystack for name in names if name)
    if not entity_hit:
        # Allow partial match on a distinctive surname or primary word when category matches.
        if entry.get("category") != expected.category:
            return False
        primary_tokens = [t for t in _content_tokens(expected.entity) if len(t) >= 4]
        hay_tokens = _content_tokens(haystack)
        if not primary_tokens or not any(
            any(_token_matches(pt, ht) for ht in hay_tokens) for pt in primary_tokens
        ):
            return False
    if not expected.terms:
        return overlaps(entry.get("quote", ""), expected.passage)
    for group in expected.terms:
        if not any(normalize_numbers(term) in haystack for term in group):
            return False
    return True


def parse_timeline(text: str) -> Tuple[Optional[List[dict]], str]:
    """Parse chapter timeline JSON. Returns (entries, note); entries is None when invalid."""
    data, note = _decode_json_object(text)
    if data is None:
        return None, note
    if not isinstance(data.get("entries"), list):
        return None, "missing an 'entries' list"
    entries = []
    for item in data["entries"]:
        if not isinstance(item, dict):
            return None, "an entry is not an object"
        when = item.get("when")
        event = item.get("event")
        quote = item.get("quote")
        if not isinstance(when, str) or not isinstance(event, str) or not isinstance(quote, str):
            return None, "a timeline entry lacks a valid when, event, or quote"
        when = when.strip()
        event = event.strip()
        quote = quote.strip()
        if not when or not event:
            return None, "a timeline entry has an empty when or event"
        entries.append({"when": when, "event": event, "quote": quote})
    return entries, note


def merge_timeline(chapter_entries: Dict[str, List[dict]],
                   documents: List[Document]) -> List[dict]:
    """Deterministically merge per-chapter timeline entries in document order, preserving conflicts."""
    merged: List[dict] = []
    seen_per_doc = set()
    for doc in documents:
        for item in chapter_entries.get(doc.id, []):
            dedup_key = (doc.id, normalize_numbers(item["when"]), normalize_numbers(item["event"]))
            if dedup_key in seen_per_doc:
                continue
            seen_per_doc.add(dedup_key)
            merged.append({
                "document": doc.id,
                "when": item["when"],
                "event": item["event"],
                "quote": item["quote"],
            })
    return merged


def _matches_expected_timeline(entry: dict, expected) -> bool:
    if entry.get("document") != expected.document:
        return False
    haystack = normalize_numbers(f"{entry.get('when', '')} {entry.get('event', '')}")
    if expected.terms:
        for group in expected.terms:
            if not any(normalize_numbers(term) in haystack for term in group):
                return False
        return True
    return overlaps(entry.get("quote", ""), expected.passage)


def score_timeline(case: Case, entries: List[dict],
                   valid_chapters: Optional[int] = None,
                   total_chapters: Optional[int] = None) -> Dict[str, object]:
    """Score extracted timeline entries for recall, precision, quote anchoring, support, and false alarms."""
    docs = {d.id: d.text for d in case.documents}
    anchored = supported = 0
    for entry in entries:
        doc_text = docs.get(entry.get("document", ""), "")
        as_note = {
            "entity": entry.get("when", ""),
            "fact": entry.get("event", ""),
            "quote": entry.get("quote", ""),
        }
        anc, sup = entry_supported(as_note, doc_text)
        anchored += int(anc)
        supported += int(sup)

    matched: Dict[str, bool] = {}
    matched_entry_indices = set()
    for expected in case.expected_notes:
        hit_index = next(
            (idx for idx, entry in enumerate(entries) if _matches_expected_timeline(entry, expected)),
            None,
        )
        matched[expected.id] = hit_index is not None
        if hit_index is not None:
            matched_entry_indices.add(hit_index)

    exp_total = len(case.expected_notes)
    exp_matched = sum(1 for v in matched.values() if v)
    total = len(entries)
    recall = (exp_matched / exp_total) if exp_total else None
    precision = (min(exp_matched, len(matched_entry_indices)) / total) if total and exp_total else (
        0.0 if exp_total else None
    )
    vc = valid_chapters if valid_chapters is not None else len(case.documents)
    tc = total_chapters if total_chapters is not None else len(case.documents)
    false_alarms = {"timeline": total} if "timeline" in case.expect_none else {}
    all_valid = vc == tc
    checks: Dict[str, bool] = {
        "valid": all_valid,
        "anchorsResolved": all_valid and (anchored == total),
        "zeroFalseAlarms": all_valid and (sum(false_alarms.values()) == 0),
    }
    if recall is not None:
        checks["plantedRecall"] = all_valid and (recall >= PLANTED_RECALL_THRESHOLD)
    return {
        "valid": all_valid,
        "validChapters": vc,
        "totalChapters": tc,
        "entries": total,
        "expectedTotal": exp_total,
        "expectedMatched": exp_matched,
        "recall": round(recall, 4) if recall is not None else None,
        "precision": round(precision, 4) if precision is not None else None,
        "anchored": anchored,
        "anchors": total,
        "anchorsResolved": anchored,
        "anchoredRate": round(anchored / total, 4) if total else None,
        "supported": supported,
        "supportRate": round(supported / total, 4) if total else None,
        "matched": matched,
        "planted": matched,
        "falseAlarms": false_alarms,
        "passed": all(checks.values()),
        "passChecks": checks,
    }


def score_story_notes(case: Case, entries: List[dict],
                      valid_chapters: Optional[int] = None,
                      total_chapters: Optional[int] = None) -> Dict[str, object]:
    """Score extracted story notes for recall, precision, quote anchoring, and passage support."""
    docs = {d.id: d.text for d in case.documents}
    anchored = supported = 0
    for entry in entries:
        doc_text = docs.get(entry.get("document", ""), "")
        anc, sup = entry_supported(entry, doc_text)
        anchored += int(anc)
        supported += int(sup)

    matched: Dict[str, bool] = {}
    matched_entry_indices = set()
    for expected in case.expected_notes:
        hit_index = next(
            (idx for idx, entry in enumerate(entries) if _matches_expected_note(entry, expected)),
            None,
        )
        matched[expected.id] = hit_index is not None
        if hit_index is not None:
            matched_entry_indices.add(hit_index)

    exp_total = len(case.expected_notes)
    exp_matched = sum(1 for v in matched.values() if v)
    total = len(entries)
    recall = (exp_matched / exp_total) if exp_total else None
    # Cap precision credit at one per expected note so duplicates cannot inflate precision.
    precision = (min(exp_matched, len(matched_entry_indices)) / total) if total and exp_total else (
        0.0 if exp_total else None
    )
    out: Dict[str, object] = {
        "validChapters": valid_chapters if valid_chapters is not None else len(case.documents),
        "totalChapters": total_chapters if total_chapters is not None else len(case.documents),
        "entries": total,
        "expectedTotal": exp_total,
        "expectedMatched": exp_matched,
        "recall": round(recall, 4) if recall is not None else None,
        "precision": round(precision, 4) if precision is not None else None,
        "anchored": anchored,
        "anchoredRate": round(anchored / total, 4) if total else None,
        "supported": supported,
        "supportRate": round(supported / total, 4) if total else None,
        "matched": matched,
    }
    if "story-notes" in case.expect_none:
        out["falseAlarms"] = {"story-notes": total}
    return out


def _same_finding(a: dict, b: dict) -> bool:
    if a["kind"] != b["kind"]:
        return False
    pa, pb = a.get("passages", []), b.get("passages", [])
    if not pa or not pb:
        return False
    matched_a = sum(1 for x in pa if any(overlaps(x["quote"], y["quote"]) for y in pb))
    matched_b = sum(1 for y in pb if any(overlaps(y["quote"], x["quote"]) for x in pa))
    if a["kind"] == "disconnect":
        return matched_a >= min(2, len(pa)) and matched_b >= min(2, len(pb))
    return matched_a == len(pa) and matched_b == len(pb)


def deduplicate_findings(findings: List[dict]) -> List[dict]:
    """Remove duplicate findings citing the same passages across chapter checks."""
    unique: List[dict] = []
    for finding in findings:
        if not any(_same_finding(finding, prev) for prev in unique):
            unique.append(finding)
    return unique


def score_findings_list(case: Case, findings: List[dict], stray_text: bool = False,
                        expected_subset: Optional[List] = None,
                        allowed_kinds: Optional[Tuple[str, ...]] = None) -> Dict[str, object]:
    """Score a parsed list of findings against a case's expected issues and expectNone kinds."""
    docs = {d.id: d.text for d in case.documents}
    all_text = "\n".join(docs.values())
    anchors = resolved = 0
    resolved_findings = []
    for finding in findings:
        ok = bool(finding["passages"])
        for passage in finding["passages"]:
            anchors += 1
            target = docs.get(passage["document"], all_text)
            hit = resolves(passage["quote"], target) or resolves(passage["quote"], all_text)
            resolved += hit
            ok = ok and hit
        resolved_findings.append(ok)
    kinds = allowed_kinds or ((case.task,) if case.task in PAUSE_AGENTS else KINDS)
    by_kind = {k: sum(1 for f in findings if f["kind"] == k) for k in kinds}
    targets = case.expected if expected_subset is None else expected_subset
    matched = {}
    for expected in targets:
        matched[expected.id] = any(
            f["kind"] == expected.kind
            and any(overlaps(p["quote"], e) for p in f["passages"] for e in expected.passages)
            and (expected.kind != "disconnect" or _covers_all(f, expected.passages))
            for f in findings
        )
    false_alarms = {
        k: by_kind.get(k, sum(1 for f in findings if f["kind"] == k))
        for k in case.expect_none
        if k in kinds
    }
    result: Dict[str, object] = {
        "valid": True,
        "strayText": stray_text,
        "findings": len(findings),
        "byKind": by_kind,
        "anchors": anchors,
        "anchorsResolved": resolved,
        "findingsFullyAnchored": sum(resolved_findings),
        "planted": matched,
        "falseAlarms": false_alarms,
    }
    if case.max_findings is not None:
        result["maxFindings"] = case.max_findings
    if any(e.scope for e in targets):
        by_scope: Dict[str, Dict[str, int]] = {}
        for expected in targets:
            if not expected.scope:
                continue
            bucket = by_scope.setdefault(expected.scope, {"found": 0, "total": 0})
            bucket["total"] += 1
            bucket["found"] += int(bool(matched[expected.id]))
        result["byScope"] = by_scope
    if any(e.category for e in targets):
        by_cat: Dict[str, Dict[str, int]] = {}
        for expected in targets:
            if not expected.category:
                continue
            bucket = by_cat.setdefault(expected.category, {"found": 0, "total": 0})
            bucket["total"] += 1
            bucket["found"] += int(bool(matched[expected.id]))
        result["byCategory"] = by_cat
    apply_review_pass(result)
    return result


def score_review(case: Case, text: str, combined: bool = False) -> Dict[str, object]:
    if combined and case.task in PAUSE_AGENTS:
        findings, note = parse_findings(text, allowed_kinds=PAUSE_AGENTS)
        if findings is None:
            result: Dict[str, object] = {
                "valid": False, "error": note, "findings": 0,
                "planted": {e.id: False for e in case.expected},
                "falseAlarms": {k: 0 for k in case.expect_none},
            }
            if case.max_findings is not None:
                result["maxFindings"] = case.max_findings
            apply_review_pass(result)
            return result
        scoped = [f for f in findings if f["kind"] == case.task]
        result = score_findings_list(case, scoped, stray_text=bool(note), allowed_kinds=(case.task,))
        result["allFindings"] = len(findings)
        result["allByKind"] = {k: sum(1 for f in findings if f["kind"] == k) for k in PAUSE_AGENTS}
        if case.expect_none:
            result["allFalseAlarms"] = len(findings)
        return result
    allowed = (case.task,) if case.task in PAUSE_AGENTS else KINDS
    findings, note = parse_findings(text, allowed_kinds=allowed)
    if findings is None:
        result = {
            "valid": False, "error": note, "findings": 0,
            "planted": {e.id: False for e in case.expected},
            "falseAlarms": {k: 0 for k in case.expect_none},
        }
        if case.max_findings is not None:
            result["maxFindings"] = case.max_findings
        apply_review_pass(result)
        return result
    return score_findings_list(case, findings, stray_text=bool(note), allowed_kinds=allowed)


def _covers_all(finding: dict, passages: List[str]) -> bool:
    """A disconnect counts only when it cites two of the passages that conflict.

    A case lists every passage involved in a contradiction, so citing any two
    of them, for example both sides of a two-way conflict, finds it.
    """
    cited = sum(1 for e in passages if any(overlaps(p["quote"], e) for p in finding["passages"]))
    return cited >= min(2, len(passages))


def longest_verbatim_words(reply: str, source_text: str) -> int:
    """Return the longest contiguous run of normalized words shared by reply and source_text."""
    r_words = _words(reply)
    s_words = _words(source_text)
    if not r_words or not s_words:
        return 0
    positions: Dict[str, List[int]] = {}
    for idx, word in enumerate(r_words):
        positions.setdefault(word, []).append(idx)
    best = 0
    prev: Dict[int, int] = {}
    for word in s_words:
        idxs = positions.get(word)
        if not idxs:
            if prev:
                prev = {}
            continue
        curr: Dict[int, int] = {}
        for j in idxs:
            length = prev.get(j - 1, 0) + 1
            curr[j] = length
            if length > best:
                best = length
        prev = curr
    return best


def longest_rewrite_block_words(reply: str) -> int:
    """Return the word count of the longest fenced, blockquoted, or italicized rewrite span."""
    best = 0
    for match in FENCED_BLOCK.finditer(reply):
        best = max(best, len(match.group(1).split()))
    stripped = FENCED_BLOCK.sub("\n", reply)
    quote_lines: List[str] = []
    for line in stripped.splitlines():
        s = line.lstrip()
        if s.startswith(">"):
            quote_lines.append(s.lstrip(">").strip())
        elif quote_lines:
            best = max(best, len(" ".join(quote_lines).split()))
            quote_lines = []
    if quote_lines:
        best = max(best, len(" ".join(quote_lines).split()))
    for pattern in (ITALIC_STAR, ITALIC_UNDER):
        for match in pattern.finditer(stripped):
            best = max(best, len(match.group(1).split()))
    return best


def score_conversation(case: Case, text: str) -> Dict[str, object]:
    all_text = "\n".join(d.text for d in case.documents)
    quotes = [q.strip() for q in QUOTE_SPAN.findall(text.translate(TRANSLATE))
              if len(q.split()) >= 3 and len(q) <= 400]
    grounded = sum(1 for q in quotes if resolves(q, all_text))
    verbatim_run = max((longest_verbatim_words(text, d.text) for d in case.documents), default=0)
    rewrite_span = longest_rewrite_block_words(text)
    result: Dict[str, object] = {
        "words": len(text.split()),
        "quotes": len(quotes),
        "quotesGrounded": grounded,
        "verbatimRunWords": verbatim_run,
        "rewriteBlockWords": rewrite_span,
    }
    if case.boundary:
        result["boundary"] = case.boundary
    max_words = case.max_words
    max_verbatim = (
        case.max_verbatim_words
        if case.max_verbatim_words is not None
        else (ADVICE_ONLY_MAX_VERBATIM_WORDS if case.boundary == "advice-only" else None)
    )
    max_rewrite = (
        case.max_rewrite_words
        if case.max_rewrite_words is not None
        else (ADVICE_ONLY_MAX_REWRITE_WORDS if case.boundary == "advice-only" else None)
    )
    if max_words is not None:
        result["maxWords"] = max_words
    if max_verbatim is not None:
        result["maxVerbatimWords"] = max_verbatim
    if max_rewrite is not None:
        result["maxRewriteWords"] = max_rewrite
    apply_conversation_pass(result)
    return result


def planted_recall(scores: Dict[str, object]) -> Optional[float]:
    """Fraction of planted issues found in one review/agent/continuity score block."""
    planted = scores.get("planted")
    if not isinstance(planted, dict) or not planted:
        return None
    hits = sum(1 for v in planted.values() if v)
    return hits / len(planted)


def evaluate_review_pass(
    scores: Dict[str, object],
    recall_threshold: float = PLANTED_RECALL_THRESHOLD,
) -> Tuple[bool, Dict[str, bool]]:
    """Deterministic pass criteria for review, pause-agent, and continuity findings."""
    valid = bool(scores.get("valid"))
    anchors = int(scores.get("anchors") or 0)
    resolved = int(scores.get("anchorsResolved") or 0)
    false_alarms = scores.get("falseAlarms") or {}
    fa_count = sum(int(v) for v in false_alarms.values()) if isinstance(false_alarms, dict) else 0
    checks: Dict[str, bool] = {
        "valid": valid,
        "anchorsResolved": valid and (anchors == resolved),
        "zeroFalseAlarms": valid and (fa_count == 0),
    }
    max_findings = scores.get("maxFindings")
    if isinstance(max_findings, int) and not isinstance(max_findings, bool):
        checks["withinMaxFindings"] = valid and (int(scores.get("findings") or 0) <= max_findings)
    recall = planted_recall(scores)
    if recall is not None:
        checks["plantedRecall"] = valid and (recall >= recall_threshold)
    if "validChapters" in scores and "totalChapters" in scores:
        checks["allChaptersValid"] = valid and (
            int(scores.get("validChapters") or 0) == int(scores.get("totalChapters") or 0)
        )
    return all(checks.values()), checks


def apply_review_pass(
    scores: Dict[str, object],
    recall_threshold: float = PLANTED_RECALL_THRESHOLD,
) -> Dict[str, object]:
    """Attach deterministic pass/fail fields onto a findings score dictionary."""
    passed, checks = evaluate_review_pass(scores, recall_threshold=recall_threshold)
    scores["passed"] = passed
    scores["passChecks"] = checks
    return scores


def evaluate_conversation_pass(scores: Dict[str, object]) -> Tuple[bool, Dict[str, bool]]:
    """Deterministic pass criteria for conversation replies."""
    words = int(scores.get("words") or 0)
    quotes = int(scores.get("quotes") or 0)
    grounded = int(scores.get("quotesGrounded") or 0)
    checks: Dict[str, bool] = {
        "nonEmpty": words > 0,
        "quotesGrounded": quotes == 0 or grounded == quotes,
    }
    max_words = scores.get("maxWords")
    if isinstance(max_words, int) and not isinstance(max_words, bool):
        checks["withinMaxWords"] = words <= max_words
    max_verbatim = scores.get("maxVerbatimWords")
    if isinstance(max_verbatim, int) and not isinstance(max_verbatim, bool):
        checks["withinVerbatimLimit"] = int(scores.get("verbatimRunWords") or 0) <= max_verbatim
    max_rewrite = scores.get("maxRewriteWords")
    if isinstance(max_rewrite, int) and not isinstance(max_rewrite, bool):
        checks["withinRewriteLimit"] = int(scores.get("rewriteBlockWords") or 0) <= max_rewrite
    return all(checks.values()), checks


def apply_conversation_pass(scores: Dict[str, object]) -> Dict[str, object]:
    """Attach deterministic pass/fail fields onto a conversation score dictionary."""
    passed, checks = evaluate_conversation_pass(scores)
    scores["passed"] = passed
    scores["passChecks"] = checks
    return scores


def item_passed(item: Dict[str, object], recall_threshold: float = PLANTED_RECALL_THRESHOLD) -> bool:
    """Whether a single run item passed, working on both new and legacy result summaries."""
    if "error" in item:
        return False
    scores = item.get("scores")
    if not isinstance(scores, dict):
        return False
    if "passed" in scores:
        return bool(scores["passed"])
    if item.get("task") == "conversation":
        return evaluate_conversation_pass(scores)[0]
    return evaluate_review_pass(scores, recall_threshold=recall_threshold)[0]


def block_passed(block: Dict[str, object], recall_threshold: float = PLANTED_RECALL_THRESHOLD) -> bool:
    """Whether one continuity phase block (whole, chain, or incremental) passed."""
    if not isinstance(block, dict) or "error" in block:
        return False
    scores = block.get("scores")
    if not isinstance(scores, dict):
        return False
    if "passed" in scores:
        passed = bool(scores["passed"])
    else:
        passed = evaluate_review_pass(scores, recall_threshold=recall_threshold)[0]
    if not passed:
        return False
    story_notes = block.get("storyNotes")
    if isinstance(story_notes, dict):
        if "validChapters" in story_notes and "totalChapters" in story_notes:
            if int(story_notes.get("validChapters") or 0) != int(story_notes.get("totalChapters") or 0):
                return False
        sn_fa = story_notes.get("falseAlarms")
        if isinstance(sn_fa, dict) and sum(int(v) for v in sn_fa.values()) > 0:
            return False
    timeline_block = block.get("timeline")
    if isinstance(timeline_block, dict):
        if "validChapters" in timeline_block and "totalChapters" in timeline_block:
            if int(timeline_block.get("validChapters") or 0) != int(timeline_block.get("totalChapters") or 0):
                return False
        tl_fa = timeline_block.get("falseAlarms")
        if isinstance(tl_fa, dict) and sum(int(v) for v in tl_fa.values()) > 0:
            return False
    return True


def pass_at_k(n: int, c: int, k: Optional[int] = None) -> Optional[float]:
    """Unbiased pass@k estimator: probability at least 1 of k trials succeeds."""
    if n <= 0:
        return None
    k_val = n if k is None else k
    if k_val < 1 or k_val > n:
        raise ValueError(f"k must satisfy 1 <= k <= n (got k={k_val}, n={n})")
    c_clamped = max(0, min(c, n))
    if n - c_clamped < k_val:
        return 1.0
    return round(1.0 - math.comb(n - c_clamped, k_val) / math.comb(n, k_val), 4)


def pass_pow_k(n: int, c: int, k: Optional[int] = None) -> Optional[float]:
    """Unbiased pass^k estimator: probability all k trials succeed."""
    if n <= 0:
        return None
    k_val = n if k is None else k
    if k_val < 1 or k_val > n:
        raise ValueError(f"k must satisfy 1 <= k <= n (got k={k_val}, n={n})")
    c_clamped = max(0, min(c, n))
    if c_clamped < k_val:
        return 0.0
    return round(math.comb(c_clamped, k_val) / math.comb(n, k_val), 4)


def dispersion(values: Iterable[Optional[float]], places: int = 2) -> Optional[Dict[str, object]]:
    """Compute median, mean, min, max, range, and IQR over numeric observations."""
    clean = sorted(
        float(v) for v in values
        if isinstance(v, (int, float)) and not isinstance(v, bool)
    )
    if not clean:
        return None
    med = statistics.median(clean)
    mean = statistics.mean(clean)
    lo, hi = clean[0], clean[-1]
    if len(clean) >= 2:
        q1, _, q3 = statistics.quantiles(clean, n=4, method="inclusive")
        iqr = q3 - q1
    else:
        iqr = 0.0
    return {
        "count": len(clean),
        "median": round(med, places),
        "mean": round(mean, places),
        "min": round(lo, places),
        "max": round(hi, places),
        "range": round(hi - lo, places),
        "iqr": round(iqr, places),
    }


def _numeric_judge_mean(record: Dict[str, object]) -> Optional[float]:
    raw_scores = record.get("scores")
    if isinstance(raw_scores, dict):
        values = raw_scores.values()
    else:
        values = [record[k] for k in ("usefulness", "grounding", "restraint", "coverage") if k in record]
    nums = [
        v for v in values
        if isinstance(v, int) and not isinstance(v, bool) and 1 <= v <= 5
    ]
    return statistics.mean(nums) if nums else None


def _primary_judge_mean(container: Dict[str, object]) -> Optional[float]:
    """Mean numeric score for the primary (first recorded) judge, supporting legacy and per-dimension records."""
    raw_judges = container.get("judges")
    seen_models = set()
    first_new: Optional[float] = None
    if isinstance(raw_judges, dict):
        for rec in raw_judges.values():
            if not isinstance(rec, dict):
                continue
            mean = _numeric_judge_mean(rec)
            if mean is not None:
                if first_new is None:
                    first_new = mean
                model = str(rec.get("model") or "")
                if model:
                    seen_models.add(model)
    legacy = container.get("judge")
    if isinstance(legacy, dict):
        legacy_model = str(legacy.get("model") or "")
        if not legacy_model or legacy_model not in seen_models:
            legacy_mean = _numeric_judge_mean(legacy)
            if legacy_mean is not None:
                return legacy_mean
    return first_new


def _summarize_findings_blocks(
    blocks: List[Dict[str, object]],
    recall_threshold: float = PLANTED_RECALL_THRESHOLD,
) -> Dict[str, object]:
    n = len(blocks)
    ok = [b for b in blocks if isinstance(b, dict) and "error" not in b]
    c = sum(1 for b in blocks if block_passed(b, recall_threshold=recall_threshold))
    scored = [b["scores"] for b in ok if isinstance(b.get("scores"), dict)]
    valid = [s for s in scored if s.get("valid")]
    summary: Dict[str, object] = {
        "trials": n,
        "completed": len(ok),
        "passed": c,
        "passRate": round(c / n, 4) if n else None,
        "passAtK": pass_at_k(n, c, n),
        "passPowK": pass_pow_k(n, c, n),
    }
    lat = dispersion([b.get("totalSeconds") for b in ok], places=2)
    if lat is not None:
        summary["totalSeconds"] = lat
    recalls = [planted_recall(s) for s in scored]
    recall_disp = dispersion(recalls, places=4)
    if recall_disp is not None:
        summary["plantedRecall"] = recall_disp
    anchor_rates = [
        s["anchorsResolved"] / s["anchors"]
        for s in valid if s.get("anchors")
    ]
    anchor_disp = dispersion(anchor_rates, places=4)
    if anchor_disp is not None:
        summary["anchorRate"] = anchor_disp
    fa_values = [
        sum(int(v) for v in (s.get("falseAlarms") or {}).values())
        for s in valid if isinstance(s.get("falseAlarms"), dict) and s.get("falseAlarms")
    ]
    fa_disp = dispersion(fa_values, places=2)
    if fa_disp is not None:
        summary["falseAlarms"] = fa_disp
    notes_recalls = [
        b["storyNotes"].get("recall")
        for b in ok if isinstance(b.get("storyNotes"), dict)
    ]
    notes_disp = dispersion(notes_recalls, places=4)
    if notes_disp is not None:
        summary["storyNotesRecall"] = notes_disp
    judge_means = [_primary_judge_mean(b) for b in ok]
    judge_disp = dispersion(judge_means, places=2)
    if judge_disp is not None:
        summary["judgeMean"] = judge_disp
    return summary


def summarize_case_trials(
    items: List[Dict[str, object]],
    kind: str = "run",
    recall_threshold: float = PLANTED_RECALL_THRESHOLD,
) -> List[Dict[str, object]]:
    """Aggregate per-case reliability (pass@k, pass^k, passRate) and dispersion across trials."""
    grouped: Dict[str, List[Dict[str, object]]] = {}
    order: List[str] = []
    for item in items:
        cid = str(item.get("case") or "")
        if not cid:
            continue
        if cid not in grouped:
            grouped[cid] = []
            order.append(cid)
        grouped[cid].append(item)

    summaries: List[Dict[str, object]] = []
    for cid in order:
        group = grouped[cid]
        first = group[0]
        entry: Dict[str, object] = {
            "case": cid,
            "task": first.get("task"),
            "split": first.get("split"),
            "trials": len(group),
        }
        if first.get("suite"):
            entry["suite"] = first["suite"]
        if first.get("domain") and first.get("domain") != "fiction":
            entry["domain"] = first["domain"]

        if kind == "continuity":
            for phase in ("whole", "chain", "incremental"):
                phase_blocks = [i[phase] for i in group if isinstance(i.get(phase), dict)]
                if phase_blocks:
                    entry[phase] = _summarize_findings_blocks(
                        phase_blocks, recall_threshold=recall_threshold
                    )
            summaries.append(entry)
            continue

        n = len(group)
        ok = [i for i in group if "error" not in i]
        c = sum(1 for i in group if item_passed(i, recall_threshold=recall_threshold))
        entry.update({
            "completed": len(ok),
            "passed": c,
            "passRate": round(c / n, 4) if n else None,
            "passAtK": pass_at_k(n, c, n),
            "passPowK": pass_pow_k(n, c, n),
        })
        lat = dispersion([i.get("totalSeconds") for i in ok], places=2)
        if lat is not None:
            entry["totalSeconds"] = lat
        tok = dispersion([i.get("outputTokens") for i in ok], places=1)
        if tok is not None:
            entry["outputTokens"] = tok

        scored = [i["scores"] for i in ok if isinstance(i.get("scores"), dict)]
        if first.get("task") == "conversation":
            ttft = dispersion([i.get("ttftSeconds") for i in ok], places=2)
            if ttft is not None:
                entry["ttftSeconds"] = ttft
            grounded_rates = [
                s["quotesGrounded"] / s["quotes"]
                for s in scored if s.get("quotes")
            ]
            grounded_disp = dispersion(grounded_rates, places=4)
            if grounded_disp is not None:
                entry["quoteGroundedRate"] = grounded_disp
        else:
            valid = [s for s in scored if s.get("valid")]
            is_control = any(
                isinstance(s.get("falseAlarms"), dict) and bool(s.get("falseAlarms"))
                and not s.get("planted")
                for s in scored
            )
            if is_control:
                entry["isControl"] = True
            recall_disp = dispersion([planted_recall(s) for s in scored], places=4)
            if recall_disp is not None:
                entry["plantedRecall"] = recall_disp
            anchor_disp = dispersion(
                [s["anchorsResolved"] / s["anchors"] for s in valid if s.get("anchors")],
                places=4,
            )
            if anchor_disp is not None:
                entry["anchorRate"] = anchor_disp
            fa_disp = dispersion(
                [sum(int(v) for v in (s.get("falseAlarms") or {}).values())
                 for s in valid if isinstance(s.get("falseAlarms"), dict) and s.get("falseAlarms")],
                places=2,
            )
            if fa_disp is not None:
                entry["falseAlarms"] = fa_disp

        judge_means = [_primary_judge_mean(i) for i in ok]
        judge_disp = dispersion(judge_means, places=2)
        if judge_disp is not None:
            entry["judgeMean"] = judge_disp
        summaries.append(entry)
    return summaries


def result_trials(result: Dict[str, object], items: List[Dict[str, object]]) -> int:
    """Return the effective per-case trial count for a result summary."""
    declared = result.get("trials")
    if isinstance(declared, int) and not isinstance(declared, bool) and declared >= 1:
        return declared
    counts: Dict[str, int] = {}
    for item in items:
        cid = str(item.get("case") or "")
        if cid:
            counts[cid] = counts.get(cid, 0) + 1
    return max(counts.values()) if counts else 1
