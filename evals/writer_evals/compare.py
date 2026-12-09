"""Compare candidate evaluation summaries against pinned baselines and flag regressions."""

from __future__ import annotations

import json
import statistics
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple

from .cases import PAUSE_AGENTS, item_suite
from .formatting import markdown_table
from .scoring import _primary_judge_mean, result_trials, summarize_case_trials

CONTINUITY_PHASES = ("whole", "chain", "incremental")
_EPS = 1e-9


class CompareError(Exception):
    """Raised when comparison inputs are missing, malformed, or incompatible."""


@dataclass
class CompareThresholds:
    """Configurable regression gates for baseline-vs-candidate comparisons."""

    max_pass_rate_drop: float = 0.05
    max_pass_pow_k_drop: float = 0.05
    max_case_pass_to_fail: int = 0
    max_recall_drop: float = 0.05
    max_false_alarm_increase: float = 0.0
    max_anchor_drop: float = 0.02
    max_grounded_drop: float = 0.02
    max_judge_drop: float = 0.2
    max_latency_ratio: float = 1.25
    max_token_ratio: float = 1.25

    def validate(self) -> None:
        for name in (
            "max_pass_rate_drop",
            "max_pass_pow_k_drop",
            "max_recall_drop",
            "max_false_alarm_increase",
            "max_anchor_drop",
            "max_grounded_drop",
            "max_judge_drop",
        ):
            val = getattr(self, name)
            if val < 0:
                raise CompareError(f"{name} must be >= 0 (got {val})")
        if (
            not isinstance(self.max_case_pass_to_fail, int)
            or isinstance(self.max_case_pass_to_fail, bool)
            or self.max_case_pass_to_fail < 0
        ):
            raise CompareError(
                f"max_case_pass_to_fail must be an integer >= 0 (got {self.max_case_pass_to_fail!r})"
            )
        for name in ("max_latency_ratio", "max_token_ratio"):
            val = getattr(self, name)
            if val < 1.0:
                raise CompareError(f"{name} must be >= 1.0 (got {val})")

    @classmethod
    def from_dict(cls, data: Optional[Dict[str, Any]]) -> "CompareThresholds":
        if not data:
            return cls()
        mapping = {
            "maxPassRateDrop": "max_pass_rate_drop",
            "maxPassPowKDrop": "max_pass_pow_k_drop",
            "maxRecallDrop": "max_recall_drop",
            "maxFalseAlarmIncrease": "max_false_alarm_increase",
            "maxAnchorDrop": "max_anchor_drop",
            "maxGroundedDrop": "max_grounded_drop",
            "maxJudgeDrop": "max_judge_drop",
            "maxLatencyRatio": "max_latency_ratio",
            "maxTokenRatio": "max_token_ratio",
        }
        kwargs: Dict[str, Any] = {}
        for json_key, field_name in mapping.items():
            if json_key in data and data[json_key] is not None:
                val = data[json_key]
                if not isinstance(val, (int, float)) or isinstance(val, bool):
                    raise CompareError(f"threshold {json_key!r} must be numeric (got {val!r})")
                kwargs[field_name] = float(val)
        if "maxCasePassToFail" in data and data["maxCasePassToFail"] is not None:
            val = data["maxCasePassToFail"]
            if not isinstance(val, int) or isinstance(val, bool):
                raise CompareError(
                    f"threshold 'maxCasePassToFail' must be an integer (got {val!r})"
                )
            kwargs["max_case_pass_to_fail"] = val
        thresholds = cls(**kwargs)
        thresholds.validate()
        return thresholds


def load_baselines(path: Path) -> Dict[str, Any]:
    """Load the committed baselines registry (evals/baselines.json)."""
    if not path.exists():
        raise CompareError(f"baselines file not found: {path}")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        raise CompareError(f"{path}: invalid JSON: {err}") from None
    if not isinstance(data, dict) or not isinstance(data.get("baselines"), dict):
        raise CompareError(f"{path}: expected an object with a 'baselines' mapping")
    return data


def resolve_baseline(
    spec: str,
    baselines_path: Optional[Path] = None,
) -> Tuple[Path, Optional[Dict[str, Any]], Optional[Dict[str, Any]]]:
    """Resolve a baseline CLI argument as either a result file path or a named baseline.

    Returns (resolved_path, baseline_entry, default_thresholds_dict).
    """
    direct = Path(spec)
    if direct.exists():
        default_thresholds = None
        if baselines_path is not None and baselines_path.exists():
            try:
                default_thresholds = load_baselines(baselines_path).get("defaultThresholds")
            except CompareError:
                default_thresholds = None
        return direct, None, default_thresholds
    if baselines_path is not None and baselines_path.exists():
        reg = load_baselines(baselines_path)
        entry = reg["baselines"].get(spec)
        if isinstance(entry, dict):
            rel = entry.get("result")
            if not isinstance(rel, str) or not rel:
                raise CompareError(f"baseline {spec!r} in {baselines_path} lacks a 'result' path")
            resolved = Path(rel)
            if not resolved.is_absolute():
                resolved = baselines_path.parent / resolved
            if not resolved.exists():
                raise CompareError(
                    f"baseline {spec!r} points to missing result file: {resolved}"
                )
            return resolved, entry, reg.get("defaultThresholds")
    raise CompareError(f"baseline not found: {spec}")


def _load_result(path: Path, label: str) -> Dict[str, Any]:
    if not path.exists():
        raise CompareError(f"{label} file not found: {path}")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        raise CompareError(f"{label} ({path}): invalid JSON: {err}") from None
    if not isinstance(data, dict) or not isinstance(data.get("items"), list):
        raise CompareError(f"{label} ({path}): expected a result summary with an 'items' list")
    kind = data.get("kind")
    if kind not in ("run", "continuity"):
        raise CompareError(
            f"{label} ({path}): unsupported result kind {kind!r}; expected 'run' or 'continuity'"
        )
    return data


def _task_matches(item_task: str, task: Optional[str]) -> bool:
    if task is None:
        return True
    if task == "pause-agents":
        return item_task in PAUSE_AGENTS
    return item_task == task


def _filter_items(
    result: Dict[str, Any],
    split: Optional[str] = None,
    suite: Optional[str] = None,
    task: Optional[str] = None,
    case_suites: Optional[Dict[str, str]] = None,
) -> List[Dict[str, Any]]:
    kind = result.get("kind")
    out: List[Dict[str, Any]] = []
    for item in result.get("items", []):
        if split is not None and item.get("split") != split:
            continue
        if suite is not None and item_suite(item, case_suites) != suite:
            continue
        item_task = str(item.get("task") or ("continuity" if kind == "continuity" else ""))
        if not _task_matches(item_task, task):
            continue
        out.append(item)
    return out


def _group_by_case(items: Sequence[Dict[str, Any]]) -> Dict[str, List[Dict[str, Any]]]:
    grouped: Dict[str, List[Dict[str, Any]]] = {}
    for item in items:
        cid = str(item.get("case") or "")
        if cid:
            grouped.setdefault(cid, []).append(item)
    return grouped


def _mean(values: Iterable[Optional[float]]) -> Optional[float]:
    clean = [float(v) for v in values if isinstance(v, (int, float)) and not isinstance(v, bool)]
    return statistics.mean(clean) if clean else None


def _median(values: Iterable[Optional[float]]) -> Optional[float]:
    clean = [float(v) for v in values if isinstance(v, (int, float)) and not isinstance(v, bool)]
    return statistics.median(clean) if clean else None


def _per_case_mean_sum(groups: Dict[str, List[Dict[str, Any]]], fn: Callable[[Dict[str, Any]], Optional[float]]) -> float:
    total = 0.0
    for recs in groups.values():
        vals = [fn(r) for r in recs]
        clean = [float(v) for v in vals if isinstance(v, (int, float)) and not isinstance(v, bool)]
        if clean:
            total += statistics.mean(clean)
    return total


def _per_case_medians(groups: Dict[str, List[Dict[str, Any]]], fn: Callable[[Dict[str, Any]], Optional[float]]) -> List[float]:
    medians: List[float] = []
    for recs in groups.values():
        vals = [fn(r) for r in recs]
        clean = [float(v) for v in vals if isinstance(v, (int, float)) and not isinstance(v, bool)]
        if clean:
            medians.append(statistics.median(clean))
    return medians


def _block_false_alarms(block: Dict[str, Any]) -> float:
    total = 0.0
    scores = block.get("scores")
    if isinstance(scores, dict) and scores.get("valid"):
        fa = scores.get("falseAlarms") or {}
        if isinstance(fa, dict):
            total += sum(float(v) for v in fa.values())
    for subkey in ("storyNotes", "timeline"):
        sub = block.get(subkey)
        if isinstance(sub, dict):
            fa = sub.get("falseAlarms") or {}
            if isinstance(fa, dict):
                total += sum(float(v) for v in fa.values())
    return total


def _run_metrics(items: List[Dict[str, Any]]) -> Tuple[Dict[str, Optional[float]], Dict[str, Dict[str, Any]]]:
    case_summaries = summarize_case_trials(items, kind="run")
    by_case_summary = {str(cs["case"]): cs for cs in case_summaries}
    ok_items = [i for i in items if "error" not in i]
    errors = len(items) - len(ok_items)

    ok_groups = _group_by_case(ok_items)
    findings_groups = {
        cid: [r for r in recs if r.get("task") != "conversation" and isinstance(r.get("scores"), dict)]
        for cid, recs in ok_groups.items()
    }
    findings_groups = {cid: recs for cid, recs in findings_groups.items() if recs}

    planted_total = 0
    planted_hits = 0.0
    for recs in findings_groups.values():
        case_total = max((len(r["scores"].get("planted") or {}) for r in recs), default=0)
        if case_total > 0:
            planted_total += case_total
            planted_hits += statistics.mean(
                sum(1.0 for v in (r["scores"].get("planted") or {}).values() if v)
                for r in recs
            )
    planted_recall = (planted_hits / planted_total) if planted_total > 0 else None

    valid_findings_groups = {
        cid: [r for r in recs if r["scores"].get("valid")]
        for cid, recs in findings_groups.items()
    }
    valid_findings_groups = {cid: recs for cid, recs in valid_findings_groups.items() if recs}
    has_expect_none = any(
        bool(r["scores"].get("falseAlarms"))
        for recs in valid_findings_groups.values()
        for r in recs
    )
    false_alarms: Optional[float] = (
        _per_case_mean_sum(
            valid_findings_groups,
            lambda r: sum(float(v) for v in (r["scores"].get("falseAlarms") or {}).values()),
        )
        if (valid_findings_groups or has_expect_none)
        else None
    )

    anchors = sum(
        int(r["scores"].get("anchors") or 0)
        for recs in valid_findings_groups.values()
        for r in recs
    )
    resolved = sum(
        int(r["scores"].get("anchorsResolved") or 0)
        for recs in valid_findings_groups.values()
        for r in recs
    )
    anchor_rate = (resolved / anchors) if anchors > 0 else None

    conv_items = [i for i in ok_items if i.get("task") == "conversation"]
    quote_rates = [
        i["scores"]["quotesGrounded"] / i["scores"]["quotes"]
        for i in conv_items
        if isinstance(i.get("scores"), dict) and i["scores"].get("quotes")
    ]
    quote_grounded = statistics.mean(quote_rates) if quote_rates else None

    conv_groups = _group_by_case(conv_items)
    ttft_s = _median(_per_case_medians(conv_groups, lambda i: i.get("ttftSeconds"))) if conv_groups else None
    latency_s = _median(_per_case_medians(ok_groups, lambda i: i.get("totalSeconds"))) if ok_groups else None
    output_tokens = _median(_per_case_medians(ok_groups, lambda i: i.get("outputTokens"))) if ok_groups else None
    judge_mean = _mean(_primary_judge_mean(i) for i in ok_items)

    metrics: Dict[str, Optional[float]] = {
        "errors": float(errors),
        "passRate": _mean(cs.get("passRate") for cs in case_summaries),
        "passAtK": _mean(cs.get("passAtK") for cs in case_summaries),
        "passPowK": _mean(cs.get("passPowK") for cs in case_summaries),
        "plantedRecall": planted_recall,
        "falseAlarms": false_alarms,
        "anchorRate": anchor_rate,
        "quoteGroundedRate": quote_grounded,
        "judgeMean": judge_mean,
        "ttftSeconds": ttft_s,
        "latencySeconds": latency_s,
        "tokens": output_tokens,
    }
    return metrics, by_case_summary


def _continuity_phase_metrics(
    items: List[Dict[str, Any]],
    phase: str,
) -> Tuple[Dict[str, Optional[float]], Dict[str, Dict[str, Any]]]:
    case_summaries = summarize_case_trials(items, kind="continuity")
    by_case_phase: Dict[str, Dict[str, Any]] = {}
    for cs in case_summaries:
        block_summary = cs.get(phase)
        if isinstance(block_summary, dict):
            by_case_phase[str(cs["case"])] = block_summary

    blocks_by_case: Dict[str, List[Dict[str, Any]]] = {}
    ok_by_case: Dict[str, List[Dict[str, Any]]] = {}
    errors = 0
    for item in items:
        cid = str(item.get("case") or "")
        block = item.get(phase)
        if not cid or not isinstance(block, dict):
            continue
        blocks_by_case.setdefault(cid, []).append(block)
        if "error" in block:
            errors += 1
        else:
            ok_by_case.setdefault(cid, []).append(block)

    planted_total = 0
    planted_hits = 0.0
    for recs in ok_by_case.values():
        scored = [b["scores"] for b in recs if isinstance(b.get("scores"), dict)]
        if not scored:
            continue
        case_total = max((len(s.get("planted") or {}) for s in scored), default=0)
        if case_total > 0:
            planted_total += case_total
            planted_hits += statistics.mean(
                sum(1.0 for v in (s.get("planted") or {}).values() if v)
                for s in scored
            )
    planted_recall = (planted_hits / planted_total) if planted_total > 0 else None

    notes_recall: Optional[float] = None
    if phase == "chain":
        notes_tot = 0
        notes_hit = 0.0
        for recs in ok_by_case.values():
            notes_list = [b["storyNotes"] for b in recs if isinstance(b.get("storyNotes"), dict)]
            if not notes_list:
                continue
            ctot = max((int(n.get("expectedTotal") or 0) for n in notes_list), default=0)
            if ctot > 0:
                notes_tot += ctot
                notes_hit += statistics.mean(float(n.get("expectedMatched") or 0) for n in notes_list)
        if notes_tot > 0:
            notes_recall = notes_hit / notes_tot

    false_alarms = _per_case_mean_sum(ok_by_case, _block_false_alarms) if ok_by_case else None

    anchors = sum(
        int(b["scores"].get("anchors") or 0)
        for recs in ok_by_case.values()
        for b in recs
        if isinstance(b.get("scores"), dict) and b["scores"].get("valid")
    )
    resolved = sum(
        int(b["scores"].get("anchorsResolved") or 0)
        for recs in ok_by_case.values()
        for b in recs
        if isinstance(b.get("scores"), dict) and b["scores"].get("valid")
    )
    anchor_rate = (resolved / anchors) if anchors > 0 else None

    all_ok_blocks = [b for recs in ok_by_case.values() for b in recs]
    judge_mean = _mean(_primary_judge_mean(b) for b in all_ok_blocks)

    lat_medians = _per_case_medians(ok_by_case, lambda b: b.get("totalSeconds"))
    latency_s = sum(lat_medians) if lat_medians else None

    def _phase_tokens(b: Dict[str, Any]) -> Optional[float]:
        if isinstance(b.get("totalTokens"), (int, float)):
            return float(b["totalTokens"])
        pt, ot = b.get("promptTokens"), b.get("outputTokens")
        if isinstance(pt, (int, float)) or isinstance(ot, (int, float)):
            return float((pt or 0) + (ot or 0))
        return None

    tok_medians = _per_case_medians(ok_by_case, _phase_tokens)
    tokens = sum(tok_medians) if tok_medians else None

    phase_summaries = list(by_case_phase.values())
    metrics: Dict[str, Optional[float]] = {
        "errors": float(errors),
        "passRate": _mean(ps.get("passRate") for ps in phase_summaries),
        "passAtK": _mean(ps.get("passAtK") for ps in phase_summaries),
        "passPowK": _mean(ps.get("passPowK") for ps in phase_summaries),
        "plantedRecall": planted_recall,
        "storyNotesRecall": notes_recall,
        "falseAlarms": false_alarms,
        "anchorRate": anchor_rate,
        "judgeMean": judge_mean,
        "latencySeconds": latency_s,
        "tokens": tokens,
    }
    return metrics, by_case_phase


def _fmt_val(kind: str, value: Optional[float]) -> str:
    if value is None:
        return "n/a"
    if kind == "pct":
        return f"{value * 100:.1f}%"
    if kind == "score":
        return f"{value:.2f}"
    if kind == "seconds":
        return f"{value:.2f}s"
    if kind == "tokens":
        return f"{value:.0f}"
    if kind == "count":
        return f"{int(round(value))}" if abs(value - round(value)) < 1e-6 else f"{value:.2f}"
    return f"{value:.2f}"


def _fmt_delta(kind: str, base: Optional[float], cand: Optional[float]) -> str:
    if base is None or cand is None:
        return "n/a"
    diff = cand - base
    if kind == "pct":
        return f"{diff * 100:+.1f} pp"
    if kind == "score":
        return f"{diff:+.2f}"
    if kind == "seconds":
        ratio = f" ({cand / base:.2f}x)" if base > 0 else ""
        return f"{diff:+.2f}s{ratio}"
    if kind == "tokens":
        ratio = f" ({cand / base:.2f}x)" if base > 0 else ""
        return f"{diff:+.0f}{ratio}"
    if kind == "count":
        if abs(diff - round(diff)) < 1e-6:
            return f"{int(round(diff)):+d}"
        return f"{diff:+.2f}"
    return f"{diff:+.2f}"


def _case_pass_to_fail_flips(
    shared_ids: Sequence[str],
    base_cases: Dict[str, Dict[str, Any]],
    cand_cases: Dict[str, Dict[str, Any]],
) -> List[str]:
    """Return case IDs that passed in the baseline and failed (in whole or in part) in the candidate."""
    flips: List[str] = []
    for cid in shared_ids:
        b = base_cases.get(cid)
        c = cand_cases.get(cid)
        if not isinstance(b, dict) or not isinstance(c, dict):
            continue
        b_pr, c_pr = b.get("passRate"), c.get("passRate")
        if not isinstance(b_pr, (int, float)) or not isinstance(c_pr, (int, float)):
            continue
        if (b_pr >= 1.0 - _EPS and c_pr < 1.0 - _EPS) or (b_pr > _EPS and c_pr <= _EPS):
            flips.append(cid)
    return flips


def _evaluate_metrics(
    base: Dict[str, Optional[float]],
    cand: Dict[str, Optional[float]],
    thresholds: CompareThresholds,
    section_label: str = "",
    case_flips: Sequence[str] = (),
    allow_unjudged: bool = False,
) -> Tuple[List[Dict[str, Any]], List[str], List[str]]:
    """Evaluate all metrics against thresholds; return (rows, regression_messages, warnings)."""
    specs = [
        ("errors", "Errors", "count", "max_inc", 0.0),
        ("passRate", "Pass rate", "pct", "max_drop", thresholds.max_pass_rate_drop),
        ("casePassToFail", "Case pass->fail", "count", "case_flips", float(thresholds.max_case_pass_to_fail)),
        ("passAtK", "pass@k", "pct", "info", None),
        ("passPowK", "pass^k", "pct", "max_drop", thresholds.max_pass_pow_k_drop),
        ("plantedRecall", "Planted recall", "pct", "max_drop", thresholds.max_recall_drop),
        ("storyNotesRecall", "Story notes recall", "pct", "max_drop", thresholds.max_recall_drop),
        ("falseAlarms", "False alarms", "count", "max_inc", thresholds.max_false_alarm_increase),
        ("anchorRate", "Quote anchoring", "pct", "max_drop", thresholds.max_anchor_drop),
        ("quoteGroundedRate", "Quotes grounded", "pct", "max_drop", thresholds.max_grounded_drop),
        ("judgeMean", "Judge mean", "score", "max_drop", thresholds.max_judge_drop),
        ("ttftSeconds", "TTFT (median)", "seconds", "max_ratio", thresholds.max_latency_ratio),
        ("latencySeconds", "Latency", "seconds", "max_ratio", thresholds.max_latency_ratio),
        ("tokens", "Tokens", "tokens", "max_ratio", thresholds.max_token_ratio),
    ]
    rows: List[Dict[str, Any]] = []
    regressions: List[str] = []
    warnings: List[str] = []
    prefix = f"[{section_label}] " if section_label else ""

    for key, label, fmt_kind, rule, limit in specs:
        if rule == "case_flips":
            if base.get("passRate") is None:
                continue
            bval: Optional[float] = 0.0
            cval: Optional[float] = float(len(case_flips))
            threshold_str = f"<=+{thresholds.max_case_pass_to_fail}"
            regressed = len(case_flips) > thresholds.max_case_pass_to_fail
            status = "REGRESSION" if regressed else "OK"
            delta_str = _fmt_delta("count", bval, cval)
            rows.append({
                "metric": key,
                "label": label,
                "baseline": bval,
                "candidate": cval,
                "baselineFormatted": _fmt_val("count", bval),
                "candidateFormatted": _fmt_val("count", cval),
                "deltaFormatted": delta_str,
                "threshold": threshold_str,
                "status": status,
                "regressed": regressed,
            })
            if regressed:
                regressions.append(
                    f"{prefix}{label}: {len(case_flips)} case(s) flipped "
                    f"({', '.join(case_flips)}; limit {threshold_str})"
                )
            continue

        bval = base.get(key)
        cval = cand.get(key)
        if bval is None and cval is None:
            continue
        regressed = False
        unjudged_missing = False
        threshold_str = "info"
        if rule == "max_drop" and limit is not None:
            threshold_str = f">=-{limit * 100:.1f} pp" if fmt_kind == "pct" else f">=-{limit:.2f}"
            if key == "judgeMean" and bval is not None and cval is None:
                if allow_unjudged:
                    warnings.append(
                        f"{prefix}Candidate is unjudged (baseline judge mean {_fmt_val(fmt_kind, bval)}); "
                        "judge-score gate skipped (--allow-unjudged)."
                    )
                else:
                    regressed = True
                    unjudged_missing = True
            elif bval is not None and cval is not None and (cval - bval) < -limit - _EPS:
                regressed = True
        elif rule == "max_inc" and limit is not None:
            threshold_str = f"<=+{_fmt_val('count', limit)}"
            if bval is not None and cval is not None and (cval - bval) > limit + _EPS:
                regressed = True
        elif rule == "max_ratio" and limit is not None:
            threshold_str = f"<={limit:.2f}x"
            if bval is not None and cval is not None and bval > 0 and (cval / bval) > limit + _EPS:
                regressed = True

        status = "REGRESSION" if regressed else ("n/a" if bval is None or cval is None else "OK")
        delta_str = _fmt_delta(fmt_kind, bval, cval)
        rows.append({
            "metric": key,
            "label": label,
            "baseline": bval,
            "candidate": cval,
            "baselineFormatted": _fmt_val(fmt_kind, bval),
            "candidateFormatted": _fmt_val(fmt_kind, cval),
            "deltaFormatted": delta_str,
            "threshold": threshold_str,
            "status": status,
            "regressed": regressed,
        })
        if unjudged_missing:
            regressions.append(
                f"{prefix}{label}: {_fmt_val(fmt_kind, bval)} -> n/a "
                "(candidate is unjudged; run judge before compare or pass --allow-unjudged)"
            )
        elif regressed:
            regressions.append(
                f"{prefix}{label}: {_fmt_val(fmt_kind, bval)} -> {_fmt_val(fmt_kind, cval)} "
                f"({delta_str}, limit {threshold_str})"
            )
    return rows, regressions, warnings


def _case_regressions(
    shared_ids: Sequence[str],
    base_cases: Dict[str, Dict[str, Any]],
    cand_cases: Dict[str, Dict[str, Any]],
    phase: Optional[str] = None,
) -> List[Dict[str, Any]]:
    flagged: List[Dict[str, Any]] = []
    for cid in shared_ids:
        b = base_cases.get(cid)
        c = cand_cases.get(cid)
        if not isinstance(b, dict) or not isinstance(c, dict):
            continue
        reasons: List[str] = []
        b_pr, c_pr = b.get("passRate"), c.get("passRate")
        if isinstance(b_pr, (int, float)) and isinstance(c_pr, (int, float)) and c_pr < b_pr - _EPS:
            reasons.append(f"passRate {b_pr * 100:.0f}% -> {c_pr * 100:.0f}%")
        b_pk, c_pk = b.get("passPowK"), c.get("passPowK")
        if isinstance(b_pk, (int, float)) and isinstance(c_pk, (int, float)) and c_pk < b_pk - _EPS:
            if not reasons or b_pk != b_pr or c_pk != c_pr:
                reasons.append(f"pass^k {b_pk * 100:.0f}% -> {c_pk * 100:.0f}%")
        b_rec = (b.get("plantedRecall") or {}).get("mean")
        c_rec = (c.get("plantedRecall") or {}).get("mean")
        if isinstance(b_rec, (int, float)) and isinstance(c_rec, (int, float)) and c_rec < b_rec - _EPS:
            reasons.append(f"recall {b_rec * 100:.0f}% -> {c_rec * 100:.0f}%")
        b_fa = (b.get("falseAlarms") or {}).get("mean")
        c_fa = (c.get("falseAlarms") or {}).get("mean")
        if isinstance(b_fa, (int, float)) and isinstance(c_fa, (int, float)) and c_fa > b_fa + _EPS:
            reasons.append(f"falseAlarms {b_fa:.2f} -> {c_fa:.2f}")
        b_anc = (b.get("anchorRate") or {}).get("mean")
        c_anc = (c.get("anchorRate") or {}).get("mean")
        if isinstance(b_anc, (int, float)) and isinstance(c_anc, (int, float)) and c_anc < b_anc - _EPS:
            reasons.append(f"anchored {b_anc * 100:.0f}% -> {c_anc * 100:.0f}%")
        b_grd = (b.get("quoteGroundedRate") or {}).get("mean")
        c_grd = (c.get("quoteGroundedRate") or {}).get("mean")
        if isinstance(b_grd, (int, float)) and isinstance(c_grd, (int, float)) and c_grd < b_grd - _EPS:
            reasons.append(f"grounded {b_grd * 100:.0f}% -> {c_grd * 100:.0f}%")
        b_err = int(b.get("trials", 0)) - int(b.get("completed", 0))
        c_err = int(c.get("trials", 0)) - int(c.get("completed", 0))
        if c_err > b_err:
            reasons.append(f"errors {b_err} -> {c_err}")
        if reasons:
            flagged.append({
                "case": cid,
                "phase": phase,
                "reasons": reasons,
            })
    return flagged


def compare_results(
    baseline_path: Path,
    candidate_path: Path,
    *,
    split: Optional[str] = None,
    suite: Optional[str] = None,
    task: Optional[str] = None,
    mode: Optional[str] = None,
    case_suites: Optional[Dict[str, str]] = None,
    thresholds: Optional[CompareThresholds] = None,
    allow_partial: bool = False,
    allow_unjudged: bool = False,
) -> Dict[str, Any]:
    """Compare a candidate result summary against a baseline summary."""
    th = thresholds or CompareThresholds()
    th.validate()
    base_res = _load_result(baseline_path, "baseline")
    cand_res = _load_result(candidate_path, "candidate")
    if base_res["kind"] != cand_res["kind"]:
        raise CompareError(
            f"cannot compare {base_res['kind']!r} baseline ({baseline_path}) "
            f"with {cand_res['kind']!r} candidate ({candidate_path})"
        )
    kind = base_res["kind"]
    if mode is not None and kind != "continuity":
        raise CompareError("--mode applies only to continuity result summaries")
    if mode is not None and mode not in CONTINUITY_PHASES:
        raise CompareError(f"unknown --mode {mode!r}; expected one of {', '.join(CONTINUITY_PHASES)}")

    base_filtered = _filter_items(base_res, split=split, suite=suite, task=task, case_suites=case_suites)
    cand_filtered = _filter_items(cand_res, split=split, suite=suite, task=task, case_suites=case_suites)
    base_ids = {str(i.get("case") or "") for i in base_filtered if i.get("case")}
    cand_ids = {str(i.get("case") or "") for i in cand_filtered if i.get("case")}
    shared_ids = sorted(base_ids & cand_ids)
    if not shared_ids:
        raise CompareError("no overlapping cases between baseline and candidate after filtering")

    shared_set = set(shared_ids)
    baseline_only = sorted(base_ids - shared_set)
    candidate_only = sorted(cand_ids - shared_set)
    base_shared = [i for i in base_filtered if str(i.get("case") or "") in shared_set]
    cand_shared = [i for i in cand_filtered if str(i.get("case") or "") in shared_set]

    base_trials = result_trials(base_res, base_shared)
    cand_trials = result_trials(cand_res, cand_shared)

    sections: List[Dict[str, Any]] = []
    all_regressions: List[str] = []
    all_warnings: List[str] = []
    all_case_regressions: List[Dict[str, Any]] = []

    if base_trials != cand_trials:
        all_warnings.append(
            f"Trial count differs (baseline k={base_trials}, candidate k={cand_trials}); "
            "pass@k and pass^k depend on k."
        )

    if baseline_only:
        if allow_partial:
            all_warnings.append(
                f"Partial comparison (--allow-partial): {len(baseline_only)} baseline case(s) "
                f"absent from candidate ({', '.join(baseline_only)})."
            )
        else:
            all_regressions.append(
                f"Missing baseline cases: {len(baseline_only)} baseline case(s) absent from candidate "
                f"({', '.join(baseline_only)}); pass --allow-partial to compare shared cases only"
            )

    if kind == "run":
        b_metrics, b_cases = _run_metrics(base_shared)
        c_metrics, c_cases = _run_metrics(cand_shared)
        flips = _case_pass_to_fail_flips(shared_ids, b_cases, c_cases)
        rows, regs, warns = _evaluate_metrics(
            b_metrics, c_metrics, th, case_flips=flips, allow_unjudged=allow_unjudged
        )
        c_regs = _case_regressions(shared_ids, b_cases, c_cases)
        sections.append({"name": "run", "metrics": rows})
        all_regressions.extend(regs)
        all_warnings.extend(warns)
        all_case_regressions.extend(c_regs)
    else:
        phases = [mode] if mode else [
            ph for ph in CONTINUITY_PHASES
            if any(isinstance(i.get(ph), dict) for i in base_shared)
            and any(isinstance(i.get(ph), dict) for i in cand_shared)
        ]
        if not phases:
            raise CompareError("no overlapping continuity phases between baseline and candidate")
        for ph in phases:
            b_metrics, b_cases = _continuity_phase_metrics(base_shared, ph)
            c_metrics, c_cases = _continuity_phase_metrics(cand_shared, ph)
            flips = _case_pass_to_fail_flips(shared_ids, b_cases, c_cases)
            rows, regs, warns = _evaluate_metrics(
                b_metrics, c_metrics, th, section_label=ph, case_flips=flips, allow_unjudged=allow_unjudged
            )
            c_regs = _case_regressions(shared_ids, b_cases, c_cases, phase=ph)
            sections.append({"name": ph, "metrics": rows})
            all_regressions.extend(regs)
            all_warnings.extend(warns)
            all_case_regressions.extend(c_regs)

    base_cfg = base_res.get("config") or {}
    cand_cfg = cand_res.get("config") or {}
    return {
        "kind": kind,
        "passed": not all_regressions,
        "baseline": {
            "path": str(baseline_path),
            "id": base_res.get("id"),
            "config": base_cfg.get("name"),
            "trials": base_trials,
            "casesDigest": (base_res.get("cases") or {}).get("digest"),
        },
        "candidate": {
            "path": str(candidate_path),
            "id": cand_res.get("id"),
            "config": cand_cfg.get("name"),
            "trials": cand_trials,
            "casesDigest": (cand_res.get("cases") or {}).get("digest"),
        },
        "filters": {"split": split, "suite": suite, "task": task, "mode": mode},
        "options": {"allowPartial": allow_partial, "allowUnjudged": allow_unjudged},
        "sharedCases": shared_ids,
        "baselineOnlyCases": baseline_only,
        "candidateOnlyCases": candidate_only,
        "thresholds": asdict(th),
        "sections": sections,
        "warnings": all_warnings,
        "regressions": all_regressions,
        "caseRegressions": all_case_regressions,
    }


def format_comparison(comparison: Dict[str, Any]) -> str:
    """Render a comparison result as concise Markdown tables and a pass/fail verdict."""
    base = comparison["baseline"]
    cand = comparison["candidate"]
    lines: List[str] = [
        f"Compare ({comparison['kind']}): baseline={base['config']} ({base['id']}) "
        f"vs candidate={cand['config']} ({cand['id']})",
    ]
    filter_parts = [f"{k}={v}" for k, v in comparison["filters"].items() if v is not None]
    scope_bits = [f"shared cases={len(comparison['sharedCases'])}"]
    if comparison["baselineOnlyCases"]:
        scope_bits.append(f"baseline-only={len(comparison['baselineOnlyCases'])}")
    if comparison["candidateOnlyCases"]:
        scope_bits.append(f"candidate-only={len(comparison['candidateOnlyCases'])}")
    if filter_parts:
        scope_bits.append(", ".join(filter_parts))
    lines.append("Scope: " + "; ".join(scope_bits))
    if base.get("casesDigest") and cand.get("casesDigest") and base["casesDigest"] != cand["casesDigest"]:
        lines.append(
            f"Note: cases digest changed ({base['casesDigest']} -> {cand['casesDigest']}); "
            "deltas cover shared case ids only."
        )
    for warning in comparison.get("warnings") or []:
        lines.append(f"Note: {warning}")

    blocks: List[str] = ["\n".join(lines)]
    for section in comparison["sections"]:
        header = ["Metric", "Baseline", "Candidate", "Delta", "Threshold", "Status"]
        rows = [
            [
                str(r["label"]),
                str(r["baselineFormatted"]),
                str(r["candidateFormatted"]),
                str(r["deltaFormatted"]),
                str(r["threshold"]),
                str(r["status"]),
            ]
            for r in section["metrics"]
        ]
        table = markdown_table(header, rows)
        if comparison["kind"] == "continuity":
            blocks.append(f"Phase: {section['name']}\n{table}")
        else:
            blocks.append(table)

    if comparison["caseRegressions"]:
        has_phase = any(cr.get("phase") for cr in comparison["caseRegressions"])
        if has_phase:
            c_rows = [
                [str(cr["phase"] or ""), str(cr["case"]), "; ".join(cr["reasons"])]
                for cr in comparison["caseRegressions"]
            ]
            blocks.append("Case regressions:\n" + markdown_table(["Phase", "Case", "Regressions"], c_rows))
        else:
            c_rows = [
                [str(cr["case"]), "; ".join(cr["reasons"])]
                for cr in comparison["caseRegressions"]
            ]
            blocks.append("Case regressions:\n" + markdown_table(["Case", "Regressions"], c_rows))

    if comparison["passed"]:
        blocks.append("PASS: no regressions detected.")
    else:
        reg_lines = [f"FAIL: {len(comparison['regressions'])} regression(s) detected:"]
        for msg in comparison["regressions"]:
            reg_lines.append(f"  - {msg}")
        blocks.append("\n".join(reg_lines))
    return "\n\n".join(blocks) + "\n"
