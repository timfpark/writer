"""Automatic scores: structure, anchoring, planted-issue recall, and false alarms.

These measure what a machine can check. Usefulness, grounding, and restraint
are scored by a judge model.
"""

from __future__ import annotations

import json
import re
from typing import Dict, List, Optional, Tuple

from .cases import ALL_KINDS, KINDS, NOTE_CATEGORIES, PAUSE_AGENTS, Case, Document

# Every quoted span, short ones included, so pairs of quote marks stay aligned.
QUOTE_SPAN = re.compile(r'"([^"]*)"')
MIN_SHARED_WORDS = 5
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
    return {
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
    false_alarms = {k: by_kind.get(k, sum(1 for f in findings if f["kind"] == k)) for k in case.expect_none}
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
    return result


def score_review(case: Case, text: str, combined: bool = False) -> Dict[str, object]:
    if combined and case.task in PAUSE_AGENTS:
        findings, note = parse_findings(text, allowed_kinds=PAUSE_AGENTS)
        if findings is None:
            return {"valid": False, "error": note, "findings": 0,
                    "planted": {e.id: False for e in case.expected}}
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
        return {"valid": False, "error": note, "findings": 0,
                "planted": {e.id: False for e in case.expected}}
    return score_findings_list(case, findings, stray_text=bool(note), allowed_kinds=allowed)


def _covers_all(finding: dict, passages: List[str]) -> bool:
    """A disconnect counts only when it cites two of the passages that conflict.

    A case lists every passage involved in a contradiction, so citing any two
    of them, for example both sides of a two-way conflict, finds it.
    """
    cited = sum(1 for e in passages if any(overlaps(p["quote"], e) for p in finding["passages"]))
    return cited >= min(2, len(passages))


def score_conversation(case: Case, text: str) -> Dict[str, object]:
    all_text = "\n".join(d.text for d in case.documents)
    quotes = [q.strip() for q in QUOTE_SPAN.findall(text.translate(TRANSLATE))
              if len(q.split()) >= 3 and len(q) <= 400]
    grounded = sum(1 for q in quotes if resolves(q, all_text))
    return {"words": len(text.split()), "quotes": len(quotes), "quotesGrounded": grounded}
