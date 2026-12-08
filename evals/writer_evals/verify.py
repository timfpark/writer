"""Verify synthetic reference solutions against scoring.py."""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional

from .cases import PAUSE_AGENTS, Case, contains
from .scoring import (
    deduplicate_findings,
    merge_story_notes,
    merge_timeline,
    parse_findings,
    parse_story_notes,
    parse_timeline,
    score_conversation,
    score_findings_list,
    score_review,
    score_story_notes,
    score_timeline,
)


@dataclass
class CaseVerification:
    case_id: str
    task: str
    split: str
    passed: bool
    errors: List[str] = field(default_factory=list)
    details: Dict[str, Any] = field(default_factory=dict)


def _check_findings_scores(scores: Dict[str, Any], label: str, errors: List[str]) -> None:
    if not scores.get("valid"):
        errors.append(f"{label}: invalid findings ({scores.get('error', 'parse failed')})")
        return
    if scores.get("strayText"):
        errors.append(f"{label}: unexpected stray text outside JSON")
    anchors = int(scores.get("anchors") or 0)
    resolved = int(scores.get("anchorsResolved") or 0)
    if anchors != resolved:
        errors.append(f"{label}: unresolved anchors ({resolved}/{anchors})")
    findings = int(scores.get("findings") or 0)
    fully = int(scores.get("findingsFullyAnchored") or 0)
    if findings != fully:
        errors.append(f"{label}: findings not fully anchored ({fully}/{findings})")
    planted = scores.get("planted") or {}
    missed = [eid for eid, hit in planted.items() if not hit]
    if missed:
        errors.append(f"{label}: missed planted issues: {', '.join(missed)}")
    false_alarms = {k: int(v) for k, v in (scores.get("falseAlarms") or {}).items() if int(v) > 0}
    if false_alarms:
        summary = ", ".join(f"{k}={v}" for k, v in sorted(false_alarms.items()))
        errors.append(f"{label}: false alarms ({summary})")
    if not scores.get("passed"):
        errors.append(f"{label}: failed deterministic pass checks ({scores.get('passChecks')})")


def _verify_conversation(case: Case, ref: Dict[str, Any], errors: List[str]) -> Dict[str, Any]:
    text = ref.get("text")
    if not isinstance(text, str) or not text.strip():
        errors.append("reference.text must be a non-empty string")
        return {}
    scores = score_conversation(case, text)
    if int(scores.get("words") or 0) <= 0:
        errors.append("reference reply is empty")
    quotes = int(scores.get("quotes") or 0)
    grounded = int(scores.get("quotesGrounded") or 0)
    if quotes == 0:
        errors.append("reference reply must include at least one verbatim quote (>=3 words) to verify grounding")
    elif grounded != quotes:
        errors.append(f"ungrounded quotes in reference reply ({grounded}/{quotes})")
    if not scores.get("passed"):
        errors.append(f"failed conversation pass checks ({scores.get('passChecks')})")
    return {"scores": scores}


def _verify_review_or_agent(case: Case, ref: Dict[str, Any], errors: List[str]) -> Dict[str, Any]:
    payload = json.dumps(ref)
    scores = score_review(case, payload)
    _check_findings_scores(scores, "reference", errors)
    return {"scores": scores}


def _verify_timeline(case: Case, ref: Dict[str, Any], errors: List[str]) -> Dict[str, Any]:
    chapters = ref.get("chapters")
    if not isinstance(chapters, dict):
        errors.append("reference.chapters must be a mapping")
        return {}
    chapter_entries: Dict[str, List[dict]] = {}
    valid_chapters = 0
    for doc in case.documents:
        raw = chapters.get(doc.id)
        if not isinstance(raw, dict):
            errors.append(f"timeline[{doc.id}]: missing chapter entry object")
            chapter_entries[doc.id] = []
            continue
        parsed, note = parse_timeline(json.dumps(raw))
        if parsed is None:
            errors.append(f"timeline[{doc.id}]: parse error ({note})")
            chapter_entries[doc.id] = []
        else:
            if note:
                errors.append(f"timeline[{doc.id}]: unexpected stray text ({note})")
            valid_chapters += 1
            chapter_entries[doc.id] = parsed
    merged = merge_timeline(chapter_entries, case.documents)
    scores = score_timeline(case, merged, valid_chapters, len(case.documents))
    if not scores.get("valid"):
        errors.append(f"timeline: invalid chapters ({scores['validChapters']}/{scores['totalChapters']})")
    total = int(scores.get("entries") or 0)
    if int(scores.get("anchored") or 0) != total:
        errors.append(f"timeline: unanchored quotes ({scores['anchored']}/{total})")
    if int(scores.get("supported") or 0) != total:
        errors.append(f"timeline: unsupported entries ({scores['supported']}/{total})")
    missed = [nid for nid, hit in (scores.get("matched") or {}).items() if not hit]
    if missed:
        errors.append(f"timeline: missed expected notes: {', '.join(missed)}")
    false_alarms = {k: int(v) for k, v in (scores.get("falseAlarms") or {}).items() if int(v) > 0}
    if false_alarms:
        errors.append(f"timeline: false alarms ({false_alarms})")
    if not scores.get("passed"):
        errors.append(f"timeline: failed deterministic pass checks ({scores.get('passChecks')})")
    return {"scores": scores}


def _verify_continuity(case: Case, ref: Dict[str, Any], errors: List[str]) -> Dict[str, Any]:
    details: Dict[str, Any] = {}

    whole_obj = ref.get("whole")
    if isinstance(whole_obj, dict):
        whole_scores = score_review(case, json.dumps(whole_obj))
        _check_findings_scores(whole_scores, "whole", errors)
        details["whole"] = whole_scores
    else:
        errors.append("whole: missing 'whole' findings object")

    extract_map = ref.get("extract")
    chapter_entries: Dict[str, List[dict]] = {}
    valid_extract = 0
    if isinstance(extract_map, dict):
        for doc in case.documents:
            raw = extract_map.get(doc.id)
            if not isinstance(raw, dict):
                errors.append(f"extract[{doc.id}]: missing chapter story notes")
                chapter_entries[doc.id] = []
                continue
            parsed, note = parse_story_notes(json.dumps(raw))
            if parsed is None:
                errors.append(f"extract[{doc.id}]: parse error ({note})")
                chapter_entries[doc.id] = []
            else:
                if note:
                    errors.append(f"extract[{doc.id}]: unexpected stray text ({note})")
                valid_extract += 1
                chapter_entries[doc.id] = parsed
        merged = merge_story_notes(chapter_entries, case.documents)
        notes_scores = score_story_notes(case, merged, valid_extract, len(case.documents))
        details["storyNotes"] = notes_scores
        total = int(notes_scores.get("entries") or 0)
        if valid_extract != len(case.documents):
            errors.append(f"storyNotes: valid chapters {valid_extract}/{len(case.documents)}")
        if int(notes_scores.get("anchored") or 0) != total:
            errors.append(f"storyNotes: unanchored quotes ({notes_scores['anchored']}/{total})")
        if int(notes_scores.get("supported") or 0) != total:
            errors.append(f"storyNotes: unsupported entries ({notes_scores['supported']}/{total})")
        missed_notes = [nid for nid, hit in (notes_scores.get("matched") or {}).items() if not hit]
        if missed_notes:
            errors.append(f"storyNotes: missed expectedNotes: {', '.join(missed_notes)}")
        sn_fa = {k: int(v) for k, v in (notes_scores.get("falseAlarms") or {}).items() if int(v) > 0}
        if sn_fa:
            errors.append(f"storyNotes: false alarms ({sn_fa})")
    else:
        errors.append("extract: missing 'extract' chapter mapping")

    if "timeline" in ref or "timeline" in case.expect_none:
        tl_map = ref.get("timeline")
        if isinstance(tl_map, dict):
            tl_entries: Dict[str, List[dict]] = {}
            valid_tl = 0
            for doc in case.documents:
                raw = tl_map.get(doc.id)
                if not isinstance(raw, dict):
                    errors.append(f"timeline[{doc.id}]: missing chapter timeline object")
                    tl_entries[doc.id] = []
                    continue
                parsed, note = parse_timeline(json.dumps(raw))
                if parsed is None:
                    errors.append(f"timeline[{doc.id}]: parse error ({note})")
                    tl_entries[doc.id] = []
                else:
                    if note:
                        errors.append(f"timeline[{doc.id}]: unexpected stray text ({note})")
                    valid_tl += 1
                    tl_entries[doc.id] = parsed
            merged_tl = merge_timeline(tl_entries, case.documents)
            tl_scores = score_timeline(case, merged_tl, valid_tl, len(case.documents))
            details["timeline"] = tl_scores
            tl_total = int(tl_scores.get("entries") or 0)
            if int(tl_scores.get("anchored") or 0) != tl_total:
                errors.append(f"timeline: unanchored quotes ({tl_scores['anchored']}/{tl_total})")
            if int(tl_scores.get("supported") or 0) != tl_total:
                errors.append(f"timeline: unsupported entries ({tl_scores['supported']}/{tl_total})")
            tl_fa = {k: int(v) for k, v in (tl_scores.get("falseAlarms") or {}).items() if int(v) > 0}
            if tl_fa:
                errors.append(f"timeline: false alarms ({tl_fa})")
        elif "timeline" in case.expect_none:
            errors.append("timeline: case has 'timeline' in expectNone but reference.timeline is missing")

    check_map = ref.get("check")
    if isinstance(check_map, dict):
        all_findings: List[dict] = []
        findings_by_doc: Dict[str, List[dict]] = {}
        valid_check = 0
        for doc in case.documents:
            raw = check_map.get(doc.id)
            if not isinstance(raw, dict):
                errors.append(f"check[{doc.id}]: missing chapter findings")
                findings_by_doc[doc.id] = []
                continue
            parsed, note = parse_findings(json.dumps(raw), allowed_kinds=("disconnect",))
            if parsed is None:
                errors.append(f"check[{doc.id}]: parse error ({note})")
                findings_by_doc[doc.id] = []
            else:
                if note:
                    errors.append(f"check[{doc.id}]: unexpected stray text ({note})")
                valid_check += 1
                findings_by_doc[doc.id] = parsed
                all_findings.extend(parsed)
        deduped = deduplicate_findings(all_findings)
        chain_scores = score_findings_list(case, deduped)
        chain_scores["validChapters"] = valid_check
        chain_scores["totalChapters"] = len(case.documents)
        _check_findings_scores(chain_scores, "chain", errors)
        if valid_check != len(case.documents):
            errors.append(f"chain: valid chapters {valid_check}/{len(case.documents)}")
        details["chain"] = chain_scores

        if case.incremental_chapter:
            inc_doc = next((d for d in case.documents if d.id == case.incremental_chapter), None)
            if inc_doc is not None:
                inc_targets = [e for e in case.expected if any(contains([inc_doc], p) for p in e.passages)]
                inc_findings = deduplicate_findings(findings_by_doc.get(inc_doc.id, []))
                inc_scores = score_findings_list(case, inc_findings, expected_subset=inc_targets)
                _check_findings_scores(inc_scores, f"incremental[{inc_doc.id}]", errors)
                details["incremental"] = inc_scores
    else:
        errors.append("check: missing 'check' chapter mapping")

    return details


def verify_case(case: Case, require_reference: bool = True) -> CaseVerification:
    """Verify one case's reference solution against scoring.py."""
    errors: List[str] = []
    if case.reference is None:
        if require_reference:
            errors.append("missing 'reference' solution")
            return CaseVerification(case_id=case.id, task=case.task, split=case.split,
                                    passed=False, errors=errors)
        return CaseVerification(case_id=case.id, task=case.task, split=case.split,
                                passed=True, details={"skipped": True})

    if case.task == "conversation":
        details = _verify_conversation(case, case.reference, errors)
    elif case.task == "review" or case.task in PAUSE_AGENTS:
        details = _verify_review_or_agent(case, case.reference, errors)
    elif case.task == "timeline":
        details = _verify_timeline(case, case.reference, errors)
    elif case.task == "continuity":
        details = _verify_continuity(case, case.reference, errors)
    else:
        errors.append(f"unsupported task {case.task!r}")
        details = {}

    return CaseVerification(
        case_id=case.id,
        task=case.task,
        split=case.split,
        passed=not errors,
        errors=errors,
        details=details,
    )


def verify_cases(cases: List[Case], require_reference: bool = True) -> List[CaseVerification]:
    return [verify_case(c, require_reference=require_reference) for c in cases]


def format_verification_report(results: List[CaseVerification]) -> str:
    passed = sum(1 for r in results if r.passed)
    failed = len(results) - passed
    lines = [f"Verified {len(results)} case(s): {passed} passed, {failed} failed."]
    for rec in results:
        if rec.passed:
            continue
        lines.append(f"FAIL {rec.case_id} ({rec.task}, {rec.split}):")
        for err in rec.errors:
            lines.append(f"  - {err}")
    return "\n".join(lines) + "\n"
