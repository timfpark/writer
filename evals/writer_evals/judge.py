"""Score outputs with a judge model, blind to which configuration produced them."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Dict, List

from .cases import PAUSE_AGENTS, Case
from .prompts import JUDGE_SCHEMA, case_values, is_combined_pause_prompt
from .runner import Config, Environment, context_for, raw_judge_path, raw_output_path, resolve_think
from .scoring import apply_review_pass, parse_findings, summarize_case_trials

CRITERIA = ("usefulness", "grounding", "restraint")


def _rescore_continuity_item(case: Case, item: dict, raw_data: dict) -> int:
    from .cases import contains
    from .scoring import (deduplicate_findings, merge_story_notes, parse_findings, parse_story_notes,
                          score_findings_list, score_review, score_story_notes)

    count = 0
    if "whole" in item and isinstance(raw_data.get("whole"), dict) and "error" not in item["whole"]:
        item["whole"]["scores"] = score_review(case, raw_data["whole"]["text"])
        count += 1
    if "chain" in item and isinstance(raw_data.get("chain"), dict):
        raw_chain = raw_data["chain"]
        chapter_entries = {}
        valid_ext = 0
        for doc in case.documents:
            rec = (raw_chain.get("extract") or {}).get(doc.id)
            if rec and "text" in rec:
                entries, _ = parse_story_notes(rec["text"])
                if entries is not None:
                    valid_ext += 1
                    chapter_entries[doc.id] = entries
                else:
                    chapter_entries[doc.id] = []
            else:
                chapter_entries[doc.id] = []
        merged = merge_story_notes(chapter_entries, case.documents)
        item["chain"]["storyNotes"] = score_story_notes(case, merged, valid_ext, len(case.documents))
        all_findings = []
        valid_chk = 0
        any_stray = False
        for doc in case.documents:
            rec = (raw_chain.get("check") or {}).get(doc.id)
            if rec and "text" in rec:
                findings, note = parse_findings(rec["text"])
                if findings is not None:
                    valid_chk += 1
                    any_stray = any_stray or bool(note)
                    all_findings.extend(findings)
        deduped = deduplicate_findings(all_findings)
        chain_scores = score_findings_list(case, deduped, stray_text=any_stray)
        chain_scores["validChapters"] = valid_chk
        chain_scores["totalChapters"] = len(case.documents)
        chain_scores["rawFindingsBeforeDedup"] = len(all_findings)
        apply_review_pass(chain_scores)
        item["chain"]["scores"] = chain_scores
        count += 1
    if "incremental" in item and isinstance(raw_data.get("incremental"), dict):
        inc_raw = raw_data["incremental"]
        chap_id = item["incremental"].get("chapter", case.incremental_chapter)
        inc_doc = next((d for d in case.documents if d.id == chap_id), None)
        chk_rec = inc_raw.get("check") or {}
        if inc_doc is not None and "text" in chk_rec:
            parsed_f, f_note = parse_findings(chk_rec["text"])
            targets = [e for e in case.expected if any(contains([inc_doc], p) for p in e.passages)]
            if parsed_f is not None:
                item["incremental"]["scores"] = score_findings_list(
                    case, deduplicate_findings(parsed_f), stray_text=bool(f_note), expected_subset=targets
                )
            else:
                inc_scores = {
                    "valid": False, "findings": 0,
                    "planted": {e.id: False for e in targets},
                    "falseAlarms": {k: 0 for k in case.expect_none},
                }
                apply_review_pass(inc_scores)
                item["incremental"]["scores"] = inc_scores
            count += 1
    return count


def rescore(env: Environment, paths: List[Path], cases: Dict[str, Case]) -> int:
    """Recompute automatic scores from raw output, after the scoring rules change."""
    from .scoring import score_conversation, score_review

    count = 0
    for path in paths:
        result = json.loads(path.read_text(encoding="utf-8"))
        trials = int(result.get("trials") or 1)
        for item in result.get("items", []):
            case = cases.get(item.get("case"))
            if case is None or "error" in item:
                continue
            raw = raw_output_path(env.raw_dir, result["id"], case.id, trial=item.get("trial"), trials=trials)
            if not raw.exists():
                continue
            raw_data = json.loads(raw.read_text(encoding="utf-8"))
            if result.get("kind") == "continuity":
                count += _rescore_continuity_item(case, item, raw_data)
            else:
                text = raw_data["text"]
                combined = is_combined_pause_prompt(item.get("prompt"))
                item["scores"] = (
                    score_review(case, text, combined=combined)
                    if case.task == "review" or case.task in PAUSE_AGENTS
                    else score_conversation(case, text)
                )
                count += 1
        if result.get("kind") in ("run", "continuity") and (trials > 1 or "caseSummaries" in result):
            result["caseSummaries"] = summarize_case_trials(result.get("items", []), kind=result["kind"])
        result.setdefault("cases", {})["scoredWith"] = env.cases_digest
        path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return count


def _render_output(case: Case, text: str, combined: bool = False) -> str:
    if case.task != "review" and case.task not in PAUSE_AGENTS:
        return text.strip()
    allowed = PAUSE_AGENTS if (combined and case.task in PAUSE_AGENTS) else (
        (case.task,) if case.task in PAUSE_AGENTS else None
    )
    findings, _ = parse_findings(text, allowed_kinds=allowed)
    if findings is None:
        return text.strip() or "(no findings)"
    if combined and case.task in PAUSE_AGENTS:
        findings = [f for f in findings if f["kind"] == case.task]
    if not findings:
        return "(no findings)"
    lines = []
    for n, finding in enumerate(findings, 1):
        quotes = "; ".join(f'"{p["quote"]}" ({p["document"]})' for p in finding["passages"])
        lines.append(f"{n}. [{finding['kind']}] {finding['text']}\n   Passages: {quotes}")
    return "\n".join(lines)


def judge_results(env: Environment, judge: Config, paths: List[Path], cases: Dict[str, Case],
                  force: bool = False) -> int:
    """Add a 'judge' block to every scorable item; return how many items were judged."""
    info = env.runtime.info(judge.model)
    env.runtime.unload_all()
    env.runtime.load(judge.model)
    judged = 0
    for path in paths:
        result = json.loads(path.read_text(encoding="utf-8"))
        if result.get("kind") != "run":
            continue
        trials = int(result.get("trials") or 1)
        changed = False
        for item in result.get("items", []):
            case = cases.get(item.get("case"))
            if case is None or "error" in item or "outputDigest" not in item:
                continue
            if not force and item.get("judge", {}).get("model") == judge.model:
                continue
            trial = item.get("trial")
            label = f"{result['id']}/{case.id}" + (f" (trial {trial})" if trials > 1 and trial is not None else "")
            raw = raw_output_path(env.raw_dir, result["id"], case.id, trial=trial, trials=trials)
            if not raw.exists():
                env.log(f"  {label}: raw output missing, skipped")
                continue
            text = json.loads(raw.read_text(encoding="utf-8"))["text"]
            template = env.templates["judge-agent" if case.task in PAUSE_AGENTS else f"judge-{case.task}"]
            combined = is_combined_pause_prompt(item.get("prompt"))
            values = dict(case_values(case), output=_render_output(case, text, combined=combined))
            options = dict(judge.task("review")["options"])
            # The judge's tokenizer may count more tokens than the candidate's, so
            # leave generous room for the documents, the output, and the verdict.
            # Its light reasoning counts against num_predict, so leave room for both.
            options.update({"temperature": 0, "num_ctx": context_for(case, 8192, info.context_length),
                            "num_predict": 4096})
            verdict, error = None, ""
            for _ in range(2):
                try:
                    gen = env.runtime.chat(judge.model, template.render(values), options=options,
                                           think=resolve_think("lowest", info), fmt=JUDGE_SCHEMA)
                    body = gen.text.strip()
                    verdict = json.JSONDecoder().raw_decode(body[body.find("{"):])[0]
                    scores = {k: int(verdict[k]) for k in CRITERIA}
                    break
                except Exception as err:  # retried once; a second failure leaves the item unjudged
                    verdict, error = None, str(err)[:120]
            if verdict is None:
                env.log(f"  {label}: judge failed: {error}")
                continue
            item["judge"] = dict(scores, model=judge.model, digest=info.digest[:12],
                                 prompt=template.digest)
            note = raw_judge_path(env.raw_dir, result["id"], case.id, trial=trial, trials=trials)
            note.parent.mkdir(parents=True, exist_ok=True)
            note.write_text(json.dumps(verdict, indent=2) + "\n", encoding="utf-8")
            judged += 1
            changed = True
            env.log(f"  {label}: {scores}")
        if changed:
            if trials > 1 or "caseSummaries" in result:
                result["caseSummaries"] = summarize_case_trials(result.get("items", []), kind="run")
            path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return judged
