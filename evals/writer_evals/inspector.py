"""Render human-readable transcripts and grader diagnostics for local eval runs."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from .cases import PAUSE_AGENTS, Case, Expected, ExpectedNote, request_text
from .judge import item_judges
from .prompts import is_combined_pause_prompt
from .runner import raw_judge_path, raw_output_path
from .scoring import (
    QUOTE_SPAN,
    TRANSLATE,
    block_passed,
    deduplicate_findings,
    entry_supported,
    item_passed,
    merge_story_notes,
    merge_timeline,
    parse_findings,
    parse_story_notes,
    parse_timeline,
    resolves,
)

CONTINUITY_MODES = ("whole", "chain", "incremental")


class InspectError(Exception):
    """Raised when an inspect invocation cannot read or match its inputs."""


def _clip(text: str, limit: int = 160) -> str:
    clean = " ".join(text.split())
    if len(clean) <= limit:
        return clean
    return clean[: limit - 3] + "..."


def _indent(text: str, prefix: str = "    ") -> str:
    return "\n".join(f"{prefix}{line}" if line else prefix.rstrip() for line in text.splitlines())


def _load_json(path: Path) -> Dict[str, Any]:
    if not path.exists():
        raise InspectError(f"result file not found: {path}")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        raise InspectError(f"{path}: invalid JSON: {err}") from None
    if not isinstance(data, dict):
        raise InspectError(f"{path}: expected a JSON object")
    return data


def _load_raw_json(path: Path) -> Optional[Dict[str, Any]]:
    if not path.exists():
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    return data if isinstance(data, dict) else None


def _load_judge_rationales(
    raw_dir: Path,
    run_id: str,
    raw_stem: str,
    judge_key: str,
    judge_model: str,
    trial: Optional[int],
    trials: int,
    is_legacy: bool = False,
) -> Dict[str, str]:
    """Read per-criterion rationales from local raw judge files if present."""
    exact = raw_judge_path(raw_dir, run_id, raw_stem, trial=trial, trials=trials, judge_name=judge_key)
    candidates: List[Path] = [exact]
    if is_legacy:
        legacy_path = raw_judge_path(raw_dir, run_id, raw_stem, trial=trial, trials=trials, judge_name=None)
        if legacy_path not in candidates:
            candidates.append(legacy_path)
    base_dir = exact.parent
    if base_dir.exists():
        for extra in sorted(base_dir.glob(f"{raw_stem}.judge*.json")):
            if extra not in candidates:
                candidates.append(extra)
    for path in candidates:
        data = _load_raw_json(path)
        if not data:
            continue
        cfg = str(data.get("config") or "")
        model = str(data.get("model") or "")
        if is_legacy:
            if cfg and cfg != judge_key and model != judge_model:
                continue
            if not cfg and model and model != judge_model:
                continue
        else:
            if cfg:
                if cfg != judge_key:
                    continue
            elif path != exact:
                continue
        criteria = data.get("criteria")
        if isinstance(criteria, dict):
            return {
                str(crit): str(rec.get("rationale") or "").strip()
                for crit, rec in criteria.items()
                if isinstance(rec, dict)
            }
        # Legacy combined-prompt judge file fallback.
        if is_legacy:
            rationale = str(data.get("rationale") or data.get("notes") or "").strip()
            if rationale:
                return {"overall": rationale}
    return {}


def _render_judges(
    container: Dict[str, Any],
    raw_dir: Path,
    run_id: str,
    raw_stem: str,
    trial: Optional[int],
    trials: int,
    indent: str = "  ",
) -> List[str]:
    judges = item_judges(container)
    if not judges:
        return []
    lines = [f"{indent}Judge verdicts:"]
    for jkey, jrec in judges.items():
        is_legacy = jrec.get("mode") == "legacy"
        mode_tag = f" [{jrec['mode']}]" if is_legacy else ""
        model = jrec.get("model") or "unknown-model"
        lines.append(f"{indent}  * {jkey} ({model}){mode_tag}:")
        rationales = _load_judge_rationales(
            raw_dir, run_id, raw_stem, jkey, model, trial=trial, trials=trials, is_legacy=is_legacy
        )
        for criterion, val in jrec.get("scores", {}).items():
            rat = rationales.get(criterion) or ""
            suffix = f" -- {rat}" if rat else ""
            lines.append(f"{indent}      - {criterion}: {val}{suffix}")
        if "overall" in rationales:
            lines.append(f"{indent}      - rationale: {rationales['overall']}")
        elif not rationales:
            lines.append(f"{indent}      (no local raw judge rationale file found)")
    return lines


def _ungrounded_finding_passages(case: Optional[Case], findings: List[dict]) -> List[Tuple[dict, dict]]:
    if case is None:
        return []
    docs = {d.id: d.text for d in case.documents}
    all_text = "\n".join(docs.values())
    bad: List[Tuple[dict, dict]] = []
    for finding in findings:
        for passage in finding.get("passages", []):
            target = docs.get(passage.get("document", ""), all_text)
            if not (resolves(passage["quote"], target) or resolves(passage["quote"], all_text)):
                bad.append((finding, passage))
    return bad


def _format_finding_lines(
    findings: List[dict],
    case: Optional[Case],
    indent: str = "    ",
) -> List[str]:
    if not findings:
        return [f"{indent}(no findings)"]
    docs = {d.id: d.text for d in case.documents} if case else {}
    all_text = "\n".join(docs.values())
    lines: List[str] = []
    for idx, f in enumerate(findings, 1):
        lines.append(f"{indent}{idx}. [{f['kind']}] {f['text']}")
        for p in f.get("passages", []):
            quote = p.get("quote", "")
            doc_id = p.get("document", "")
            ungrounded_tag = ""
            if case is not None:
                target = docs.get(doc_id, all_text)
                if not (resolves(quote, target) or resolves(quote, all_text)):
                    ungrounded_tag = " [UNGROUNDED]"
            doc_label = f" ({doc_id})" if doc_id else ""
            lines.append(f'{indent}   quote{doc_label}: "{quote}"{ungrounded_tag}')
    return lines


def _render_missed_planted(
    scores: Dict[str, Any],
    case: Optional[Case],
    indent: str = "  ",
) -> List[str]:
    planted = scores.get("planted")
    if not isinstance(planted, dict):
        return []
    missed_ids = [eid for eid, hit in planted.items() if not hit]
    if not missed_ids:
        return []
    exp_by_id: Dict[str, Expected] = {e.id: e for e in case.expected} if case else {}
    lines = [f"{indent}Missed planted issues ({len(missed_ids)}/{len(planted)}):"]
    for eid in missed_ids:
        exp = exp_by_id.get(eid)
        if exp is None:
            lines.append(f"{indent}  - {eid}")
            continue
        meta_parts = [exp.kind]
        if exp.category:
            meta_parts.append(exp.category)
        if exp.scope:
            meta_parts.append(exp.scope)
        note_part = f": {exp.note}" if exp.note else ""
        lines.append(f"{indent}  - {eid} [{', '.join(meta_parts)}]{note_part}")
        for passage in exp.passages:
            lines.append(f'{indent}      expected: "{_clip(passage, 180)}"')
    return lines


def _render_false_alarms(
    scores: Dict[str, Any],
    findings: Optional[List[dict]],
    indent: str = "  ",
) -> List[str]:
    fa = scores.get("falseAlarms")
    if not isinstance(fa, dict):
        return []
    triggered = {k: int(v) for k, v in fa.items() if int(v) > 0}
    if not triggered:
        return []
    summary = ", ".join(f"{k}={v}" for k, v in sorted(triggered.items()))
    lines = [f"{indent}False alarms ({summary}):"]
    if findings is not None:
        fa_findings = [f for f in findings if f.get("kind") in triggered]
        if fa_findings:
            lines.extend(_format_finding_lines(fa_findings, case=None, indent=indent + "  "))
    return lines


def _render_ungrounded_quotes(
    bad_passages: List[Tuple[dict, dict]],
    scores: Dict[str, Any],
    indent: str = "  ",
) -> List[str]:
    if bad_passages:
        lines = [f"{indent}Ungrounded quotes ({len(bad_passages)}):"]
        for finding, passage in bad_passages:
            doc_label = f" ({passage['document']})" if passage.get("document") else ""
            lines.append(f'{indent}  - [{finding["kind"]}]{doc_label} "{passage["quote"]}"')
        return lines
    anchors = int(scores.get("anchors") or 0)
    resolved = int(scores.get("anchorsResolved") or 0)
    if anchors > resolved:
        return [f"{indent}Ungrounded quotes ({anchors - resolved} unresolved of {anchors}; raw transcript unavailable)"]
    return []


def _render_failed_checks(scores: Dict[str, Any]) -> str:
    checks = scores.get("passChecks")
    if not isinstance(checks, dict):
        return ""
    failed = [name for name, ok in checks.items() if not ok]
    return f" (failed: {', '.join(failed)})" if failed else ""


def _render_thinking(thinking: str, label: str = "Thinking trace", indent: str = "  ") -> List[str]:
    cleaned = (thinking or "").strip()
    if not cleaned:
        return [f"{indent}{label}: (empty)"]
    return [f"{indent}{label}:", _indent(cleaned, indent + "  ")]


def _render_story_notes_chapter_diagnostics(
    case: Optional[Case],
    notes_scores: Dict[str, Any],
    extract_steps: Sequence[Dict[str, Any]],
    raw_extract: Dict[str, Any],
    merged_entries: Optional[List[dict]],
    show_thinking: bool,
    indent: str = "    ",
) -> List[str]:
    lines: List[str] = []
    recall = notes_scores.get("recall")
    precision = notes_scores.get("precision")
    anchored = notes_scores.get("anchored")
    supported = notes_scores.get("supported")
    total = notes_scores.get("entries")
    vc = notes_scores.get("validChapters")
    tc = notes_scores.get("totalChapters")
    lines.append(
        f"{indent}Story notes: valid={vc}/{tc} entries={total} "
        f"recall={recall} precision={precision} anchored={anchored}/{total} supported={supported}/{total}"
    )
    sn_fa = {k: int(v) for k, v in (notes_scores.get("falseAlarms") or {}).items() if int(v) > 0}
    if sn_fa:
        lines.append(f"{indent}Story-notes false alarms: {sn_fa}")

    matched = notes_scores.get("matched") or {}
    expected_by_doc: Dict[str, List[ExpectedNote]] = {}
    if case is not None:
        for exp in case.expected_notes:
            expected_by_doc.setdefault(exp.document, []).append(exp)

    docs_by_id = {d.id: d for d in case.documents} if case else {}
    step_by_doc = {str(s.get("document") or ""): s for s in extract_steps}
    doc_ids = [d.id for d in case.documents] if case else list(step_by_doc.keys())

    merged_by_doc: Dict[str, List[dict]] = {}
    if merged_entries is not None:
        for entry in merged_entries:
            merged_by_doc.setdefault(str(entry.get("document") or ""), []).append(entry)

    chapter_lines: List[str] = []
    for doc_id in doc_ids:
        step = step_by_doc.get(doc_id, {})
        ch_missed = [e for e in expected_by_doc.get(doc_id, []) if not matched.get(e.id)]
        ch_entries = merged_by_doc.get(doc_id, [])
        ch_bad_entries: List[Tuple[str, dict]] = []
        if doc_id in docs_by_id:
            doc_text = docs_by_id[doc_id].text
            for entry in ch_entries:
                anc, sup = entry_supported(entry, doc_text)
                if not anc:
                    ch_bad_entries.append(("UNGROUNDED", entry))
                elif not sup:
                    ch_bad_entries.append(("UNSUPPORTED", entry))
        parse_err = step.get("parseError") or step.get("error")
        status = f"ERROR: {parse_err}" if parse_err else f"entries={step.get('entries', len(ch_entries))}"
        exp_total = len(expected_by_doc.get(doc_id, []))
        exp_hits = exp_total - len(ch_missed)
        exp_part = f", expected={exp_hits}/{exp_total}" if exp_total else ""
        chapter_lines.append(f"{indent}  - {doc_id}: {status}{exp_part}")
        for exp in ch_missed:
            terms_str = ""
            if exp.terms:
                terms_str = " terms=" + " & ".join("/".join(g) for g in exp.terms)
            chapter_lines.append(
                f'{indent}      missed note {exp.id} [{exp.category}] {exp.entity}{terms_str}: "{_clip(exp.passage, 140)}"'
            )
        for tag, entry in ch_bad_entries:
            chapter_lines.append(
                f'{indent}      [{tag}] [{entry.get("category")}] {entry.get("entity")}: '
                f'{entry.get("fact")} (quote: "{_clip(entry.get("quote", ""), 120)}")'
            )
        if show_thinking and isinstance(raw_extract.get(doc_id), dict):
            thinking = raw_extract[doc_id].get("thinking", "")
            if thinking and thinking.strip():
                chapter_lines.extend(_render_thinking(thinking, f"Extract thinking ({doc_id})", indent + "      "))

    if chapter_lines:
        lines.append(f"{indent}Per-chapter story notes:")
        lines.extend(chapter_lines)
    return lines


def _render_timeline_chapter_diagnostics(
    case: Optional[Case],
    tl_scores: Dict[str, Any],
    tl_steps: Sequence[Dict[str, Any]],
    raw_chapters: Dict[str, Any],
    merged_entries: Optional[List[dict]],
    show_thinking: bool,
    indent: str = "  ",
) -> List[str]:
    lines: List[str] = []
    vc = tl_scores.get("validChapters")
    tc = tl_scores.get("totalChapters")
    total = tl_scores.get("entries")
    lines.append(
        f"{indent}Timeline: valid={vc}/{tc} entries={total} "
        f"recall={tl_scores.get('recall')} precision={tl_scores.get('precision')} "
        f"anchored={tl_scores.get('anchored')}/{total} supported={tl_scores.get('supported')}/{total}"
    )
    tl_fa = {k: int(v) for k, v in (tl_scores.get("falseAlarms") or {}).items() if int(v) > 0}
    if tl_fa:
        lines.append(f"{indent}False alarms: {tl_fa}")

    matched = tl_scores.get("matched") or {}
    expected_by_doc: Dict[str, List[ExpectedNote]] = {}
    if case is not None:
        for exp in case.expected_notes:
            if exp.category == "timeline":
                expected_by_doc.setdefault(exp.document, []).append(exp)

    docs_by_id = {d.id: d for d in case.documents} if case else {}
    step_by_doc = {str(s.get("document") or ""): s for s in tl_steps}
    doc_ids = [d.id for d in case.documents] if case else list(step_by_doc.keys())

    merged_by_doc: Dict[str, List[dict]] = {}
    if merged_entries is not None:
        for entry in merged_entries:
            merged_by_doc.setdefault(str(entry.get("document") or ""), []).append(entry)

    lines.append(f"{indent}Per-chapter timeline:")
    for doc_id in doc_ids:
        step = step_by_doc.get(doc_id, {})
        ch_missed = [e for e in expected_by_doc.get(doc_id, []) if not matched.get(e.id)]
        ch_entries = merged_by_doc.get(doc_id, [])
        ch_bad: List[Tuple[str, dict]] = []
        if doc_id in docs_by_id:
            doc_text = docs_by_id[doc_id].text
            for entry in ch_entries:
                as_note = {
                    "entity": entry.get("when", ""),
                    "fact": entry.get("event", ""),
                    "quote": entry.get("quote", ""),
                }
                anc, sup = entry_supported(as_note, doc_text)
                if not anc:
                    ch_bad.append(("UNGROUNDED", entry))
                elif not sup:
                    ch_bad.append(("UNSUPPORTED", entry))
        parse_err = step.get("parseError") or step.get("error")
        status = f"ERROR: {parse_err}" if parse_err else f"entries={step.get('entries', len(ch_entries))}"
        exp_total = len(expected_by_doc.get(doc_id, []))
        exp_part = f", expected={exp_total - len(ch_missed)}/{exp_total}" if exp_total else ""
        lines.append(f"{indent}  - {doc_id}: {status}{exp_part}")
        for entry in ch_entries:
            lines.append(
                f'{indent}      entry: [{entry.get("when")}] {entry.get("event")} '
                f'(quote: "{_clip(entry.get("quote", ""), 120)}")'
            )
        for exp in ch_missed:
            lines.append(
                f'{indent}      missed timeline {exp.id} ({exp.entity}): "{_clip(exp.passage, 140)}"'
            )
        for tag, entry in ch_bad:
            lines.append(
                f'{indent}      [{tag}] [{entry.get("when")}] {entry.get("event")} '
                f'(quote: "{_clip(entry.get("quote", ""), 120)}")'
            )
        if show_thinking and isinstance(raw_chapters.get(doc_id), dict):
            thinking = raw_chapters[doc_id].get("thinking", "")
            if thinking and thinking.strip():
                lines.extend(_render_thinking(thinking, f"Thinking ({doc_id})", indent + "      "))
    return lines


def _render_run_item(
    result: Dict[str, Any],
    item: Dict[str, Any],
    case: Optional[Case],
    raw_dir: Path,
    trials: int,
    show_thinking: bool,
) -> List[str]:
    cid = str(item.get("case") or "")
    task = str(item.get("task") or "")
    split = str(item.get("split") or "")
    trial = item.get("trial")
    passed = item_passed(item)
    verdict = "PASS" if passed else "FAIL"
    scores = item.get("scores") or {}

    header_parts = [f"### {cid} [{task}, {split}]"]
    if item.get("domain"):
        header_parts.append(f"domain={item['domain']}")
    if trial is not None and (trials > 1 or trial != 1):
        header_parts.append(f"trial={trial}/{trials}")
    if "seed" in item:
        header_parts.append(f"seed={item['seed']}")
    header_parts.append(f"=> {verdict}{_render_failed_checks(scores)}")
    lines = [" ".join(header_parts)]

    prompt_name = item.get("prompt") or "unknown"
    prompt_digest = item.get("promptDigest") or "n/a"
    meta = [f"prompt={prompt_name} ({prompt_digest})"]
    if item.get("totalSeconds") is not None:
        meta.append(f"time={item['totalSeconds']}s")
    if item.get("outputTokens") is not None:
        meta.append(f"tokens={item.get('promptTokens', 0)}+{item['outputTokens']}")
    if item.get("thinkingWords"):
        meta.append(f"thinkingWords={item['thinkingWords']}")
    lines.append("  " + ", ".join(meta))

    if "error" in item:
        lines.append(f"  Generation error: {item['error']}")
        return lines

    raw_path = raw_output_path(raw_dir, str(result["id"]), cid, trial=trial, trials=trials)
    raw_data = _load_raw_json(raw_path)

    if task == "conversation":
        if case is not None:
            lines.append(f"  Request: {request_text(case.request)}")
            if case.selection:
                lines.append(f'  Selection: "{_clip(case.selection, 160)}"')
        words = scores.get("words")
        quotes = scores.get("quotes")
        grounded = scores.get("quotesGrounded")
        score_parts = [f"words={words}", f"quotesGrounded={grounded}/{quotes}"]
        if scores.get("maxWords") is not None:
            score_parts.append(f"maxWords={scores['maxWords']}")
        if scores.get("maxVerbatimWords") is not None:
            score_parts.append(
                f"verbatimRun={scores.get('verbatimRunWords', 0)}/{scores['maxVerbatimWords']}"
            )
        if scores.get("maxRewriteWords") is not None:
            score_parts.append(
                f"rewriteSpan={scores.get('rewriteBlockWords', 0)}/{scores['maxRewriteWords']}"
            )
        lines.append("  Scores: " + ", ".join(score_parts))
        if raw_data and isinstance(raw_data.get("text"), str):
            reply_text = raw_data["text"].strip()
            if case is not None:
                all_text = "\n".join(d.text for d in case.documents)
                raw_quotes = [
                    q.strip() for q in QUOTE_SPAN.findall(reply_text.translate(TRANSLATE))
                    if len(q.split()) >= 3 and len(q) <= 400
                ]
                ungrounded = [q for q in raw_quotes if not resolves(q, all_text)]
                if ungrounded:
                    lines.append(f"  Ungrounded quotes ({len(ungrounded)}):")
                    for q in ungrounded:
                        lines.append(f'    - "{q}"')
            lines.append("  Reply:")
            lines.append(_indent(reply_text or "(empty)", "    "))
            if show_thinking:
                lines.extend(_render_thinking(str(raw_data.get("thinking") or "")))
        else:
            lines.append(f"  (raw transcript not found at {raw_path})")
        lines.extend(_render_judges(item, raw_dir, str(result["id"]), cid, trial=trial, trials=trials))
        return lines

    if task == "timeline":
        raw_chapters = (raw_data or {}).get("chapters") or {}
        merged = (raw_data or {}).get("merged")
        if merged is None and raw_chapters and case is not None:
            parsed_map: Dict[str, List[dict]] = {}
            for doc in case.documents:
                rec = raw_chapters.get(doc.id)
                if isinstance(rec, dict) and isinstance(rec.get("text"), str):
                    entries, _ = parse_timeline(rec["text"])
                    parsed_map[doc.id] = entries or []
                else:
                    parsed_map[doc.id] = []
            merged = merge_timeline(parsed_map, case.documents)
        lines.extend(
            _render_timeline_chapter_diagnostics(
                case, scores, item.get("chaptersDetail") or [], raw_chapters, merged, show_thinking, indent="  "
            )
        )
        if raw_data is None:
            lines.append(f"  (raw transcript not found at {raw_path})")
        return lines

    # Review or pause-agent task.
    combined = is_combined_pause_prompt(item.get("prompt"))
    allowed = PAUSE_AGENTS if (combined and task in PAUSE_AGENTS) else ((task,) if task in PAUSE_AGENTS else None)
    parsed_findings: Optional[List[dict]] = None
    parse_note = ""
    raw_text = ""
    if raw_data and isinstance(raw_data.get("text"), str):
        raw_text = raw_data["text"]
        parsed_findings, parse_note = parse_findings(raw_text, allowed_kinds=allowed)
        if parsed_findings is not None and combined and task in PAUSE_AGENTS:
            parsed_findings = [f for f in parsed_findings if f["kind"] == task]

    if not scores.get("valid"):
        lines.append(f"  Parse error: {scores.get('error') or parse_note or 'invalid findings JSON'}")
    else:
        anchors = scores.get("anchors", 0)
        resolved = scores.get("anchorsResolved", 0)
        planted = scores.get("planted") or {}
        hits = sum(1 for v in planted.values() if v)
        planted_str = f", planted={hits}/{len(planted)}" if planted else ""
        budget_str = f", maxFindings={scores['maxFindings']}" if scores.get("maxFindings") is not None else ""
        lines.append(f"  Scores: findings={scores.get('findings', 0)}, anchors={resolved}/{anchors}{planted_str}{budget_str}")

    lines.extend(_render_missed_planted(scores, case))
    lines.extend(_render_false_alarms(scores, parsed_findings))
    bad_passages = _ungrounded_finding_passages(case, parsed_findings or [])
    lines.extend(_render_ungrounded_quotes(bad_passages, scores))

    if raw_data is not None:
        if parsed_findings is not None:
            lines.append("  Findings:")
            lines.extend(_format_finding_lines(parsed_findings, case, indent="    "))
        else:
            lines.append("  Raw output:")
            lines.append(_indent(raw_text.strip() or "(empty)", "    "))
        if show_thinking:
            lines.extend(_render_thinking(str(raw_data.get("thinking") or "")))
    else:
        lines.append(f"  (raw transcript not found at {raw_path})")

    lines.extend(_render_judges(item, raw_dir, str(result["id"]), cid, trial=trial, trials=trials))
    return lines


def _render_continuity_item(
    result: Dict[str, Any],
    item: Dict[str, Any],
    case: Optional[Case],
    raw_dir: Path,
    trials: int,
    show_thinking: bool,
    mode_filter: Optional[str],
) -> List[str]:
    cid = str(item.get("case") or "")
    split = str(item.get("split") or "")
    trial = item.get("trial")
    modes = [m for m in CONTINUITY_MODES if m in item and (mode_filter is None or mode_filter == m)]
    header_parts = [f"### {cid} [continuity, {split}, {item.get('chapters', '?')} chapters]"]
    if trial is not None and (trials > 1 or trial != 1):
        header_parts.append(f"trial={trial}/{trials}")
    if "seed" in item:
        header_parts.append(f"seed={item['seed']}")
    if not modes and mode_filter is not None:
        header_parts.append(f"=> SKIPPED (mode {mode_filter!r} not run)")
        return [" ".join(header_parts)]
    mode_statuses = {m: block_passed(item[m]) for m in modes}
    overall_ok = all(mode_statuses.values()) if mode_statuses else False
    header_parts.append(f"=> {'PASS' if overall_ok else 'FAIL'}")
    lines = [" ".join(header_parts)]

    raw_path = raw_output_path(raw_dir, str(result["id"]), cid, trial=trial, trials=trials)
    raw_data = _load_raw_json(raw_path)
    if raw_data is None:
        lines.append(f"  (raw transcript not found at {raw_path})")

    for mode in modes:
        block = item[mode]
        ok = mode_statuses[mode]
        scores = block.get("scores") or {}
        if mode == "whole":
            prompt_str = f"prompt={block.get('prompt', 'n/a')} ({block.get('promptDigest', 'n/a')})"
            lines.append(
                f"  [whole] {'PASS' if ok else 'FAIL'}{_render_failed_checks(scores)} "
                f"({prompt_str}, {block.get('totalSeconds', 'n/a')}s)"
            )
            if "error" in block:
                lines.append(f"    Generation error: {block['error']}")
                continue
            raw_whole = (raw_data or {}).get("whole") if isinstance(raw_data, dict) else None
            parsed: Optional[List[dict]] = None
            raw_text = ""
            if isinstance(raw_whole, dict) and isinstance(raw_whole.get("text"), str):
                raw_text = raw_whole["text"]
                parsed, _ = parse_findings(raw_text)
            lines.extend(_render_missed_planted(scores, case, indent="    "))
            lines.extend(_render_false_alarms(scores, parsed, indent="    "))
            lines.extend(_render_ungrounded_quotes(_ungrounded_finding_passages(case, parsed or []), scores, indent="    "))
            if parsed is not None:
                lines.append("    Findings:")
                lines.extend(_format_finding_lines(parsed, case, indent="      "))
            elif raw_text:
                lines.append("    Raw output:")
                lines.append(_indent(raw_text.strip(), "      "))
            if show_thinking and isinstance(raw_whole, dict):
                lines.extend(_render_thinking(str(raw_whole.get("thinking") or ""), "Thinking trace", indent="    "))
            lines.extend(_render_judges(block, raw_dir, str(result["id"]), f"{cid}.whole",
                                        trial=trial, trials=trials, indent="    "))

        elif mode == "chain":
            prompt_str = (
                f"extract={block.get('extractPrompt', 'n/a')} ({block.get('extractPromptDigest', 'n/a')}), "
                f"continuity={block.get('continuityPrompt', 'n/a')} ({block.get('continuityPromptDigest', 'n/a')})"
            )
            lines.append(
                f"  [chain] {'PASS' if ok else 'FAIL'}{_render_failed_checks(scores)} "
                f"({prompt_str}, {block.get('totalSeconds', 'n/a')}s)"
            )
            raw_chain = (raw_data or {}).get("chain") if isinstance(raw_data, dict) else None
            raw_extract = raw_chain.get("extract") or {} if isinstance(raw_chain, dict) else {}
            merged = raw_chain.get("merged") if isinstance(raw_chain, dict) else None
            if merged is None and raw_extract and case is not None:
                chapter_entries: Dict[str, List[dict]] = {}
                for doc in case.documents:
                    rec = raw_extract.get(doc.id)
                    if isinstance(rec, dict) and isinstance(rec.get("text"), str):
                        entries, _ = parse_story_notes(rec["text"])
                        chapter_entries[doc.id] = entries or []
                    else:
                        chapter_entries[doc.id] = []
                merged = merge_story_notes(chapter_entries, case.documents)
            if isinstance(block.get("storyNotes"), dict):
                lines.extend(
                    _render_story_notes_chapter_diagnostics(
                        case,
                        block["storyNotes"],
                        block.get("extractChapters") or [],
                        raw_extract,
                        merged,
                        show_thinking,
                        indent="    ",
                    )
                )
            if isinstance(block.get("timeline"), dict):
                raw_tl = raw_chain.get("timeline") or {} if isinstance(raw_chain, dict) else {}
                merged_tl = raw_chain.get("mergedTimeline") if isinstance(raw_chain, dict) else None
                lines.extend(
                    _render_timeline_chapter_diagnostics(
                        case,
                        block["timeline"],
                        block.get("timelineChapters") or [],
                        raw_tl,
                        merged_tl,
                        show_thinking,
                        indent="    ",
                    )
                )

            raw_check = raw_chain.get("check") or {} if isinstance(raw_chain, dict) else {}
            all_findings: List[dict] = []
            has_check_raw = False
            check_steps = {str(s.get("document") or ""): s for s in (block.get("checkChapters") or [])}
            doc_ids = [d.id for d in case.documents] if case else list(check_steps.keys())
            check_errors: List[str] = []
            for doc_id in doc_ids:
                step = check_steps.get(doc_id, {})
                err_msg = step.get("parseError") or step.get("error")
                if err_msg:
                    check_errors.append(f"{doc_id}: {err_msg}")
                rec = raw_check.get(doc_id)
                if isinstance(rec, dict) and isinstance(rec.get("text"), str):
                    has_check_raw = True
                    parsed_f, _ = parse_findings(rec["text"])
                    if parsed_f is not None:
                        all_findings.extend(parsed_f)
            if check_errors:
                lines.append("    Chapter check errors:")
                for ce in check_errors:
                    lines.append(f"      - {ce}")
            deduped = deduplicate_findings(all_findings) if has_check_raw else None
            lines.extend(_render_missed_planted(scores, case, indent="    "))
            lines.extend(_render_false_alarms(scores, deduped, indent="    "))
            lines.extend(_render_ungrounded_quotes(_ungrounded_finding_passages(case, deduped or []), scores, indent="    "))
            if deduped is not None:
                lines.append(f"    Deduplicated findings ({len(deduped)}):")
                lines.extend(_format_finding_lines(deduped, case, indent="      "))
            if show_thinking and isinstance(raw_check, dict):
                for doc_id in doc_ids:
                    rec = raw_check.get(doc_id)
                    if isinstance(rec, dict) and str(rec.get("thinking") or "").strip():
                        lines.extend(_render_thinking(str(rec["thinking"]), f"Check thinking ({doc_id})", indent="    "))
            lines.extend(_render_judges(block, raw_dir, str(result["id"]), f"{cid}.chain",
                                        trial=trial, trials=trials, indent="    "))

        elif mode == "incremental":
            chap = block.get("chapter", "n/a")
            lines.append(
                f"  [incremental:{chap}] {'PASS' if ok else 'FAIL'}{_render_failed_checks(scores)} "
                f"({block.get('totalSeconds', 'n/a')}s, {block.get('timeRatioVsRebuild', 'n/a')}x rebuild)"
            )
            raw_inc = (raw_data or {}).get("incremental") if isinstance(raw_data, dict) else None
            inc_chk = raw_inc.get("check") if isinstance(raw_inc, dict) else None
            parsed_inc: Optional[List[dict]] = None
            if isinstance(inc_chk, dict) and isinstance(inc_chk.get("text"), str):
                parsed_inc, _ = parse_findings(inc_chk["text"])
                if parsed_inc is not None:
                    parsed_inc = deduplicate_findings(parsed_inc)
            lines.extend(_render_missed_planted(scores, case, indent="    "))
            lines.extend(_render_false_alarms(scores, parsed_inc, indent="    "))
            lines.extend(_render_ungrounded_quotes(_ungrounded_finding_passages(case, parsed_inc or []), scores, indent="    "))
            if parsed_inc is not None:
                lines.append("    Incremental findings:")
                lines.extend(_format_finding_lines(parsed_inc, case, indent="      "))
            if show_thinking and isinstance(raw_inc, dict):
                inc_ext = raw_inc.get("extract")
                if isinstance(inc_ext, dict) and str(inc_ext.get("thinking") or "").strip():
                    lines.extend(_render_thinking(str(inc_ext["thinking"]), "Incremental extract thinking", indent="    "))
                if isinstance(inc_chk, dict) and str(inc_chk.get("thinking") or "").strip():
                    lines.extend(_render_thinking(str(inc_chk["thinking"]), "Incremental check thinking", indent="    "))
    return lines


def _continuity_item_failed(item: Dict[str, Any], mode_filter: Optional[str]) -> bool:
    if mode_filter is not None and mode_filter not in item:
        return False
    modes = [m for m in CONTINUITY_MODES if m in item and (mode_filter is None or mode_filter == m)]
    if not modes:
        return True
    return any(not block_passed(item[m]) for m in modes)


def _format_run_header(result: Dict[str, Any], path: Path) -> List[str]:
    kind = str(result.get("kind") or "unknown")
    run_id = str(result.get("id") or path.stem)
    cfg = result.get("config") or {}
    cfg_name = cfg.get("name") or "unknown"
    model_meta = cfg.get("model") or {}
    model_name = model_meta.get("name") or "unknown"
    quant = model_meta.get("quantization")
    model_desc = f"{model_name} ({quant})" if quant else str(model_name)
    runtime = result.get("runtime") or {}
    rt_desc = f"{runtime.get('name', 'unknown')} {runtime.get('version', '')}".strip()
    trials = int(result.get("trials") or 1)
    lines = [
        f"## Run {run_id} ({kind})",
        f"Config: {cfg_name} | Model: {model_desc} | Runtime: {rt_desc} | Trials: {trials}",
    ]
    prompt_parts = []
    for key in ("conversation", "review", "story-notes", "timeline", "continuity", *PAUSE_AGENTS):
        block = cfg.get(key)
        if isinstance(block, dict) and block.get("prompt"):
            prompt_parts.append(f"{key}={block['prompt']}@{block.get('promptDigest', 'n/a')}")
    if prompt_parts:
        lines.append("Prompts: " + ", ".join(prompt_parts))
    return lines


def inspect_results(
    paths: Sequence[Path],
    cases_by_id: Dict[str, Case],
    raw_dir: Path,
    case_ids: Optional[Sequence[str]] = None,
    failures_only: bool = False,
    show_thinking: bool = False,
    mode: Optional[str] = None,
) -> str:
    """Render a readable diagnostic report for one or more run/continuity result summaries."""
    if not paths:
        raise InspectError("no result files specified")
    if mode is not None and mode not in CONTINUITY_MODES:
        raise InspectError(f"unknown --mode {mode!r}; expected one of {', '.join(CONTINUITY_MODES)}")

    requested_cases = set(case_ids) if case_ids else None
    sections: List[str] = []
    matched_case_items = 0
    supported_count = 0
    skipped_unsupported: List[Tuple[Path, Any]] = []

    for path in paths:
        result = _load_json(path)
        kind = result.get("kind")
        if kind not in ("run", "continuity"):
            skipped_unsupported.append((path, kind))
            continue
        supported_count += 1
        trials = int(result.get("trials") or 1)
        items = list(result.get("items") or [])
        if requested_cases is not None:
            items = [i for i in items if i.get("case") in requested_cases]
            if not items:
                continue
        matched_case_items += len(items)

        section = _format_run_header(result, path)
        if not items:
            section.append("No matching cases in this summary.")
            sections.append("\n".join(section))
            continue

        skipped_mode = 0
        if kind == "continuity" and mode is not None:
            active_items = [i for i in items if mode in i]
            skipped_mode = len(items) - len(active_items)
            if not active_items:
                section.append(
                    f"No items ran mode {mode!r} in this summary ({skipped_mode} skipped: phase not run)."
                )
                sections.append("\n".join(section))
                continue
            items = active_items

        if failures_only:
            if kind == "run":
                display_items = [i for i in items if not item_passed(i)]
            else:
                display_items = [i for i in items if _continuity_item_failed(i, mode)]
        else:
            display_items = items

        passed_count = sum(
            1 for i in items
            if (item_passed(i) if kind == "run" else not _continuity_item_failed(i, mode))
        )
        notes: List[str] = []
        if failures_only:
            notes.append(f"showing {len(display_items)} failing")
        if skipped_mode:
            notes.append(f"{skipped_mode} skipped: mode {mode!r} not run")
        suffix = f" ({'; '.join(notes)})" if notes else ""
        section.append(f"Summary: {passed_count}/{len(items)} item(s) passed{suffix}")
        if not display_items:
            section.append(f"All {len(items)} matching item(s) passed.")
        else:
            for item in display_items:
                case = cases_by_id.get(str(item.get("case") or ""))
                section.append("")
                if kind == "run":
                    section.extend(_render_run_item(result, item, case, raw_dir, trials, show_thinking))
                else:
                    section.extend(_render_continuity_item(result, item, case, raw_dir, trials, show_thinking, mode))
        sections.append("\n".join(section))

    if supported_count == 0:
        if len(skipped_unsupported) == 1:
            bad_path, bad_kind = skipped_unsupported[0]
            raise InspectError(f"{bad_path}: inspect supports 'run' and 'continuity' results (got {bad_kind!r})")
        raise InspectError(
            f"no supported 'run' or 'continuity' result files found "
            f"(skipped {len(skipped_unsupported)} unsupported file(s))"
        )

    if requested_cases is not None and matched_case_items == 0:
        raise InspectError(f"no items matched --case {', '.join(sorted(requested_cases))}")

    if skipped_unsupported:
        kind_counts: Dict[str, int] = {}
        for _, bad_kind in skipped_unsupported:
            key = str(bad_kind or "unknown")
            kind_counts[key] = kind_counts.get(key, 0) + 1
        detail = ", ".join(f"{k}={v}" for k, v in sorted(kind_counts.items()))
        sections.append(
            f"Note: skipped {len(skipped_unsupported)} unsupported result file(s) ({detail})."
        )

    return "\n\n".join(sections) + "\n"
