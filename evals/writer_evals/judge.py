"""Score outputs with per-dimension judge prompts, blind to candidate identity."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple, Union

from .cases import PAUSE_AGENTS, Case
from .prompts import (JUDGE_CRITERIA, JUDGE_DIMENSION_SCHEMA, case_values, is_combined_pause_prompt,
                      judge_criteria_for_task, judge_template_name)
from .runner import Config, Environment, context_for, raw_judge_path, raw_output_path, resolve_think
from .scoring import apply_review_pass, deduplicate_findings, parse_findings, summarize_case_trials

CRITERIA = JUDGE_CRITERIA
LEGACY_CRITERIA = ("usefulness", "grounding", "restraint")
UNKNOWN = "unknown"

ScoreValue = Union[int, str]


def model_family(model_name: str, reported_family: str = "") -> str:
    """Normalize a model's architecture family so cross-family checks stay consistent."""
    sources = [reported_family, model_name]
    if (reported_family or "").strip().lower() == "fake":
        sources = [model_name, reported_family]
    for source in sources:
        text = (source or "").strip().lower()
        if not text:
            continue
        if "qwen" in text:
            return "qwen"
        if "gemma" in text:
            return "gemma"
        if "muse" in text:
            return "muse-glimmer"
        if "gpt-oss" in text or "gpt_oss" in text:
            return "gpt-oss"
        if "deepseek" in text:
            return "deepseek"
        if text.startswith("gpt") or "-gpt" in text or "/gpt" in text or "_gpt" in text:
            return "gpt"
        if "mistral" in text:
            return "mistral"
        if "claude" in text:
            return "claude"
        if "llama" in text:
            return "llama"
        if "fake" in text:
            return "fake"
        head = text.split(":", 1)[0].split("-", 1)[0].split("_", 1)[0]
        if head:
            return head
    return "unknown"


def parse_dimension_score(value: Any) -> ScoreValue:
    """Validate a single criterion score: integer 1..5 or the literal 'unknown'."""
    if isinstance(value, bool):
        raise ValueError(f"invalid score {value!r}")
    if isinstance(value, int):
        if 1 <= value <= 5:
            return value
        raise ValueError(f"score {value} out of range 1..5")
    if isinstance(value, str):
        cleaned = value.strip().lower()
        if cleaned == UNKNOWN:
            return UNKNOWN
        if cleaned in ("1", "2", "3", "4", "5"):
            return int(cleaned)
    raise ValueError(f"invalid score {value!r}")


def record_numeric_mean(scores: Dict[str, Any]) -> Optional[float]:
    """Mean of numeric scores in a criterion map, ignoring 'unknown' entries."""
    nums = [v for v in scores.values() if isinstance(v, int) and not isinstance(v, bool)]
    return (sum(nums) / len(nums)) if nums else None


def normalize_judge_record(record: Dict[str, Any], fallback_key: str = "") -> Dict[str, Any]:
    """Normalize either a per-dimension judge record or a legacy flat judge block."""
    model = str(record.get("model") or "")
    config = str(record.get("config") or fallback_key or model or "judge")
    family = model_family(model, str(record.get("family") or ""))
    if isinstance(record.get("scores"), dict):
        scores: Dict[str, ScoreValue] = {}
        for criterion, raw_val in record["scores"].items():
            try:
                scores[criterion] = parse_dimension_score(raw_val)
            except ValueError:
                continue
        mode = str(record.get("mode") or "per-dimension")
    else:
        scores = {}
        for criterion in CRITERIA:
            if criterion in record:
                try:
                    scores[criterion] = parse_dimension_score(record[criterion])
                except ValueError:
                    continue
        mode = "legacy"
    unknown_count = sum(1 for v in scores.values() if v == UNKNOWN)
    return {
        "key": config,
        "config": config,
        "model": model,
        "family": family,
        "digest": str(record.get("digest") or ""),
        "mode": mode,
        "scores": scores,
        "unknownCount": unknown_count,
    }


def item_judges(container: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    """Return all normalized judge records attached to an item or continuity mode block."""
    found: Dict[str, Dict[str, Any]] = {}
    seen_models = set()
    new_records: List[Dict[str, Any]] = []
    raw_judges = container.get("judges")
    if isinstance(raw_judges, dict):
        for key, rec in raw_judges.items():
            if not isinstance(rec, dict):
                continue
            norm = normalize_judge_record(rec, fallback_key=str(key))
            if norm["scores"]:
                new_records.append(norm)
                if norm["model"]:
                    seen_models.add(norm["model"])
    legacy = container.get("judge")
    if isinstance(legacy, dict):
        norm = normalize_judge_record(legacy, fallback_key=str(legacy.get("config") or legacy.get("model") or "judge"))
        if norm["scores"] and (not norm["model"] or norm["model"] not in seen_models):
            found[norm["key"]] = norm
    for norm in new_records:
        found[norm["key"]] = norm
    return found


def _already_judged(container: Dict[str, Any], judge: Config) -> bool:
    for key, rec in item_judges(container).items():
        if key == judge.name or (rec["model"] and rec["model"] == judge.model):
            return True
    return False


def _rescore_continuity_item(case: Case, item: dict, raw_data: dict) -> int:
    from .cases import contains
    from .scoring import (merge_story_notes, parse_story_notes,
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
                if case.max_findings is not None:
                    inc_scores["maxFindings"] = case.max_findings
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
                    score_conversation(case, text)
                    if case.task == "conversation"
                    else score_review(case, text, combined=combined)
                )
                count += 1
        if result.get("kind") in ("run", "continuity") and (trials > 1 or "caseSummaries" in result):
            result["caseSummaries"] = summarize_case_trials(result.get("items", []), kind=result["kind"])
        result.setdefault("cases", {})["scoredWith"] = env.cases_digest
        path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return count


def _format_findings(findings: List[dict]) -> str:
    if not findings:
        return "(no findings)"
    lines = []
    for n, finding in enumerate(findings, 1):
        quotes = "; ".join(f'"{p["quote"]}" ({p["document"]})' for p in finding["passages"])
        lines.append(f"{n}. [{finding['kind']}] {finding['text']}\n   Passages: {quotes}")
    return "\n".join(lines)


def render_output(case: Case, text: str, combined: bool = False,
                  only_kind: Optional[str] = None) -> str:
    """Render raw model output cleanly for judge prompts and blind spot-checks."""
    if case.task == "conversation":
        return text.strip()
    if case.task == "review":
        allowed = None
    elif combined and case.task in PAUSE_AGENTS:
        allowed = PAUSE_AGENTS
    elif case.task in PAUSE_AGENTS:
        allowed = (case.task,)
    else:
        allowed = None
    findings, _ = parse_findings(text, allowed_kinds=allowed)
    if findings is None:
        return text.strip() or "(no findings)"
    target_kind = only_kind or (case.task if (combined and case.task in PAUSE_AGENTS) else None)
    if target_kind:
        findings = [f for f in findings if f["kind"] == target_kind]
    return _format_findings(findings)


def render_continuity_output(case: Case, raw_data: Dict[str, Any], mode: str) -> Optional[str]:
    """Render continuity disconnect findings for 'whole' or 'chain' mode, blind to pipeline."""
    if mode == "whole":
        whole = raw_data.get("whole")
        if not isinstance(whole, dict) or "text" not in whole:
            return None
        findings, _ = parse_findings(whole["text"])
        if findings is None:
            return whole["text"].strip() or "(no findings)"
        disconnects = [f for f in findings if f["kind"] == "disconnect"]
        return _format_findings(disconnects)
    if mode == "chain":
        chain = raw_data.get("chain")
        if not isinstance(chain, dict):
            return None
        raw_check = chain.get("check") or {}
        all_findings: List[dict] = []
        any_text = False
        any_valid = False
        unparsed_parts: List[str] = []
        for doc in case.documents:
            rec = raw_check.get(doc.id)
            if isinstance(rec, dict) and "text" in rec:
                any_text = True
                findings, _ = parse_findings(rec["text"])
                if findings is not None:
                    any_valid = True
                    all_findings.extend(f for f in findings if f["kind"] == "disconnect")
                elif rec["text"].strip():
                    unparsed_parts.append(rec["text"].strip())
        if not any_text:
            return None
        if not any_valid and unparsed_parts:
            return "\n\n".join(unparsed_parts)
        return _format_findings(deduplicate_findings(all_findings))
    return None


def _extract_json_object(text: str) -> Dict[str, Any]:
    body = text.strip()
    start = body.find("{")
    if start < 0:
        raise ValueError("no JSON object found")
    obj = json.JSONDecoder().raw_decode(body[start:])[0]
    if not isinstance(obj, dict):
        raise ValueError("expected JSON object")
    return obj


def _judge_one_dimension(
    env: Environment,
    judge: Config,
    info: Any,
    case: Case,
    task: str,
    criterion: str,
    values: Dict[str, str],
) -> Tuple[ScoreValue, str, str]:
    template = env.templates[judge_template_name(task, criterion)]
    options = dict(judge.task("review")["options"])
    # The judge's tokenizer may count more tokens than the candidate's, so
    # leave generous room for the documents, the output, and the verdict.
    options.update({
        "temperature": 0,
        "num_ctx": context_for(case, 8192, info.context_length),
        "num_predict": 4096,
    })
    last_error = ""
    for _ in range(2):
        try:
            gen = env.runtime.chat(
                judge.model,
                template.render(values),
                options=options,
                think=resolve_think("lowest", info),
                fmt=JUDGE_DIMENSION_SCHEMA,
            )
            verdict = _extract_json_object(gen.text)
            score = parse_dimension_score(verdict["score"])
            rationale = str(verdict.get("rationale") or "").strip()
            return score, rationale, template.digest
        except Exception as err:  # retried once; a second failure aborts this item
            last_error = str(err)[:120]
    raise RuntimeError(f"{criterion}: {last_error}")


def _judge_target(
    env: Environment,
    judge: Config,
    info: Any,
    judge_family: str,
    case: Case,
    task: str,
    rendered_output: str,
    run_id: str,
    raw_stem: str,
    trial: Optional[int] = None,
    trials: int = 1,
) -> Optional[Dict[str, Any]]:
    criteria = judge_criteria_for_task(task)
    values = dict(case_values(case), output=rendered_output)
    scores: Dict[str, ScoreValue] = {}
    prompts: Dict[str, str] = {}
    verdicts: Dict[str, Dict[str, Any]] = {}
    trial_suffix = f" (trial {trial})" if trials > 1 and trial is not None else ""
    for criterion in criteria:
        try:
            score, rationale, digest = _judge_one_dimension(
                env, judge, info, case, task, criterion, values
            )
        except RuntimeError as err:
            env.log(f"  {run_id}/{raw_stem}{trial_suffix}: judge failed on {err}")
            return None
        scores[criterion] = score
        prompts[criterion] = digest
        verdicts[criterion] = {"score": score, "rationale": rationale, "prompt": digest}
    record = {
        "config": judge.name,
        "model": judge.model,
        "family": judge_family,
        "digest": info.digest[:12],
        "mode": "per-dimension",
        "scores": scores,
        "prompts": prompts,
        "unknownCount": sum(1 for v in scores.values() if v == UNKNOWN),
    }
    note_path = raw_judge_path(
        env.raw_dir, run_id, raw_stem, trial=trial, trials=trials, judge_name=judge.name
    )
    note_path.parent.mkdir(parents=True, exist_ok=True)
    note_path.write_text(
        json.dumps(
            {
                "config": judge.name,
                "model": judge.model,
                "family": judge_family,
                "criteria": verdicts,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return record


def _store_judge_record(container: Dict[str, Any], judge: Config, record: Dict[str, Any]) -> None:
    judges = container.setdefault("judges", {})
    judges[judge.name] = record
    legacy = container.get("judge")
    if isinstance(legacy, dict) and legacy.get("model") == judge.model:
        del container["judge"]


def judge_results(env: Environment, judge: Config, paths: List[Path], cases: Dict[str, Case],
                  force: bool = False) -> int:
    """Add per-dimension judge scores to every scorable run and continuity output."""
    info = env.runtime.info(judge.model)
    judge_family = model_family(judge.model, info.family)
    env.runtime.unload_all()
    env.runtime.load(judge.model)
    judged = 0
    for path in paths:
        result = json.loads(path.read_text(encoding="utf-8"))
        kind = result.get("kind")
        if kind not in ("run", "continuity"):
            continue
        candidate_model = ((result.get("config") or {}).get("model") or {}).get("name") or ""
        if candidate_model and candidate_model == judge.model:
            env.log(f"  {result['id']}: skipped (judge model '{judge.model}' matches candidate model)")
            continue
        trials = int(result.get("trials") or 1)
        changed = False
        for item in result.get("items", []):
            case = cases.get(item.get("case"))
            if case is None:
                continue
            trial = item.get("trial")
            trial_suffix = f" (trial {trial})" if trials > 1 and trial is not None else ""
            raw = raw_output_path(env.raw_dir, result["id"], case.id, trial=trial, trials=trials)
            if kind == "run":
                if "error" in item or "outputDigest" not in item:
                    continue
                if not force and _already_judged(item, judge):
                    continue
                if not raw.exists():
                    env.log(f"  {result['id']}/{case.id}{trial_suffix}: raw output missing, skipped")
                    continue
                text = json.loads(raw.read_text(encoding="utf-8"))["text"]
                combined = is_combined_pause_prompt(item.get("prompt"))
                rendered = render_output(case, text, combined=combined)
                record = _judge_target(
                    env, judge, info, judge_family, case, case.task, rendered,
                    result["id"], case.id, trial=trial, trials=trials,
                )
                if record is None:
                    continue
                _store_judge_record(item, judge, record)
                judged += 1
                changed = True
                env.log(f"  {result['id']}/{case.id}{trial_suffix} ({judge.name}): {record['scores']}")
            elif kind == "continuity":
                if not raw.exists():
                    env.log(f"  {result['id']}/{case.id}{trial_suffix}: raw output missing, skipped")
                    continue
                raw_data = json.loads(raw.read_text(encoding="utf-8"))
                for mode in ("whole", "chain"):
                    block = item.get(mode)
                    if not isinstance(block, dict) or "error" in block:
                        continue
                    if not force and _already_judged(block, judge):
                        continue
                    rendered = render_continuity_output(case, raw_data, mode)
                    if rendered is None:
                        env.log(f"  {result['id']}/{case.id}/{mode}{trial_suffix}: raw output missing, skipped")
                        continue
                    record = _judge_target(
                        env, judge, info, judge_family, case, "continuity", rendered,
                        result["id"], f"{case.id}.{mode}", trial=trial, trials=trials,
                    )
                    if record is None:
                        continue
                    _store_judge_record(block, judge, record)
                    judged += 1
                    changed = True
                    env.log(f"  {result['id']}/{case.id}/{mode}{trial_suffix} ({judge.name}): {record['scores']}")
        if changed:
            if trials > 1 or "caseSummaries" in result:
                result["caseSummaries"] = summarize_case_trials(result.get("items", []), kind=kind)
            path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return judged
