"""Summarize result files as Markdown tables for ADRs and pull requests."""

from __future__ import annotations

import json
import statistics
from pathlib import Path
from typing import Dict, Iterable, List, Optional

from .cases import BASE_RUN_TASKS, PAUSE_AGENTS, item_suite as _item_suite
from .calibration import inter_judge_agreement, iter_judged_units
from .formatting import markdown_table as _table
from .judge import CRITERIA, UNKNOWN, item_judges, record_numeric_mean
from .scoring import result_trials as _result_trials, summarize_case_trials


def _container_judge_mean(container: Dict) -> Optional[float]:
    judges = item_judges(container)
    if not judges:
        return None
    # Use the primary (first recorded) judge so adding a cross-family audit judge
    # does not shift headline judge columns; per-judge scores appear in the detail table.
    primary = next(iter(judges.values()))
    return record_numeric_mean(primary["scores"])


def _median(values: Iterable[Optional[float]]) -> Optional[float]:
    clean = [v for v in values if isinstance(v, (int, float))]
    return statistics.median(clean) if clean else None


def _mean(values: Iterable[Optional[float]]) -> Optional[float]:
    clean = [v for v in values if isinstance(v, (int, float))]
    return statistics.mean(clean) if clean else None


def _fmt(value: Optional[float], places: int = 1) -> str:
    return "n/a" if value is None else f"{value:.{places}f}"


def _pct(value: Optional[float], places: int = 0) -> str:
    return _fmt(value * 100 if value is not None else None, places)


def _group_by_case(records: List[Dict], case_key: str = "case") -> List[List[Dict]]:
    grouped: Dict[str, List[Dict]] = {}
    for rec in records:
        cid = str(rec.get(case_key) or "")
        if cid:
            grouped.setdefault(cid, []).append(rec)
    return list(grouped.values())


def _per_case_mean_sum(groups: List[List[Dict]], fn) -> float:
    total = 0.0
    for grp in groups:
        vals = [fn(r) for r in grp]
        vals = [v for v in vals if v is not None]
        if vals:
            total += statistics.mean(vals)
    return total


def _fmt_ratio_count(hits: float, total: int, trials: int) -> str:
    if trials > 1:
        return f"{hits:.1f}/{total}"
    return f"{int(round(hits))}/{total}"


def _fmt_count(value: float, trials: int, places: int = 2) -> str:
    if trials > 1:
        return f"{value:.{places}f}"
    return str(int(round(value)))


def _primary_score_metric(summary: Dict) -> tuple:
    for key, label in (
        ("plantedRecall", "recall"),
        ("falseAlarms", "falseAlarms"),
        ("quoteGroundedRate", "grounded"),
        ("anchorRate", "anchored"),
        ("judgeMean", "judge"),
    ):
        disp = summary.get(key)
        if isinstance(disp, dict):
            return label, disp
    return "n/a", None


def _case_reliability_rows(cfg_name: str, case_summaries: List[Dict],
                           mode: Optional[str] = None) -> List[List[str]]:
    rows: List[List[str]] = []
    for cs in case_summaries:
        block = cs.get(mode) if mode else cs
        if not isinstance(block, dict):
            continue
        lat = block.get("totalSeconds") or {}
        metric, score_disp = _primary_score_metric(block)
        prefix = [cfg_name, mode, str(cs["case"])] if mode else [cfg_name, str(cs["case"]), str(cs.get("task") or "")]
        rows.append(prefix + [
            str(block.get("trials", cs.get("trials", 1))),
            _pct(block.get("passRate"), 0),
            _pct(block.get("passAtK"), 0),
            _pct(block.get("passPowK"), 0),
            _fmt(lat.get("median"), 2),
            _fmt(lat.get("range"), 2),
            _fmt(lat.get("iqr"), 2),
            metric,
            _fmt(score_disp.get("median") if score_disp else None, 2),
            _fmt(score_disp.get("iqr") if score_disp else None, 2),
        ])
    return rows


def _item_prompt(result: Dict, item: Dict) -> str:
    if item.get("prompt"):
        return str(item["prompt"])
    task = item.get("task", "")
    return str(result.get("config", {}).get(task, {}).get("prompt") or task)


def _item_prompt_digest(result: Dict, item: Dict) -> str:
    if item.get("promptDigest"):
        return str(item["promptDigest"])
    task = item.get("task", "")
    prompt_name = _item_prompt(result, item)
    return str(
        result.get("config", {}).get(task, {}).get("promptDigest")
        or result.get("prompts", {}).get(prompt_name, "")
    )


def summarize_run(result: Dict, split: Optional[str] = None,
                  task: Optional[str] = None, suite: Optional[str] = None,
                  case_suites: Optional[Dict[str, str]] = None) -> Optional[Dict[str, object]]:
    raw_items = [
        i for i in result.get("items", [])
        if (split is None or i.get("split") == split)
        and (suite is None or _item_suite(i, case_suites) == suite)
        and (
            (task is None and i.get("task") in BASE_RUN_TASKS)
            or (task is not None and i.get("task") == task)
        )
    ]
    if not raw_items:
        return None
    items = [i for i in raw_items if "error" not in i]
    conv = [i for i in items if i["task"] == "conversation"]
    review = [i for i in items if i["task"] == "review"]
    scored = [i["scores"] for i in review]
    valid = [s for s in scored if s.get("valid")]
    anchors = sum(s.get("anchors", 0) for s in valid)
    resolved = sum(s.get("anchorsResolved", 0) for s in valid)
    prompts = sorted({_item_prompt(result, i) for i in raw_items})
    prompt_digests = sorted({d for d in (_item_prompt_digest(result, i) for i in raw_items) if d})
    trials = _result_trials(result, raw_items)
    case_summaries = summarize_case_trials(raw_items, kind="run")
    if trials > 1:
        review_groups = _group_by_case(review)
        valid_hits = _per_case_mean_sum(review_groups, lambda i: 1.0 if i["scores"].get("valid") else 0.0)
        valid_str = _fmt_ratio_count(valid_hits, len(review_groups), trials)
        planted_hits = _per_case_mean_sum(
            review_groups, lambda i: sum(1 for v in i["scores"].get("planted", {}).values() if v)
        )
        planted_total = sum(max(len(i["scores"].get("planted", {})) for i in grp) for grp in review_groups)
        planted_str = _fmt_ratio_count(planted_hits, planted_total, trials)
        valid_review_groups = _group_by_case([i for i in review if i["scores"].get("valid")])
        false_alarms: float = _per_case_mean_sum(
            valid_review_groups, lambda i: sum(i["scores"].get("falseAlarms", {}).values())
        )
        cases_count = len({i["case"] for i in items})
    else:
        valid_str = f"{len(valid)}/{len(scored)}"
        planted_total = sum(len(s.get("planted", {})) for s in scored)
        planted_hits = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
        planted_str = f"{planted_hits}/{planted_total}"
        false_alarms = sum(sum(s.get("falseAlarms", {}).values()) for s in valid)
        cases_count = len(items)

    def by_length(length: str) -> Optional[float]:
        return _median(i.get("totalSeconds") for i in review if i["length"] == length)

    def judged(only_task: Optional[str] = None) -> Optional[float]:
        scores = [
            _container_judge_mean(i)
            for i in items
            if only_task is None or i["task"] == only_task
        ]
        return _mean(scores)

    model = result["config"]["model"]
    return {
        "config": result["config"]["name"],
        "prompt": ", ".join(prompts) if prompts else "",
        "promptDigest": ", ".join(prompt_digests) if prompt_digests else "",
        "quant": model.get("quantization") or model.get("runner") or "",
        "load": result.get("coldLoadSeconds"),
        "runnerGb": max(((i.get("resources") or {}).get("maxRunnerGb") or 0 for i in items), default=None) or None,
        "ttft": _median(i.get("ttftSeconds") for i in conv),
        "ttftIqr": _median((cs.get("ttftSeconds") or {}).get("iqr") for cs in case_summaries),
        "tps": _median(i.get("tokensPerSecond") for i in items),
        "tokensPerReply": _median(i.get("outputTokens") for i in conv),
        "wordsPerReply": _median((i.get("scores") or {}).get("words") for i in conv),
        "scene": by_length("scene"), "chapter": by_length("chapter"), "manuscript": by_length("manuscript"),
        "valid": valid_str,
        "anchored": (resolved / anchors) if anchors else None,
        "planted": planted_str,
        "falseAlarms": false_alarms,
        "grounded": _mean((i["scores"]["quotesGrounded"] / i["scores"]["quotes"]) for i in conv
                          if i["scores"].get("quotes")),
        "judgeConv": judged("conversation"), "judgeReview": judged("review"),
        "watts": _median((i.get("resources") or {}).get("meanWatts") for i in items),
        "costUsd": (
            round(sum(float(i["costUsd"]) for i in items if isinstance(i.get("costUsd"), (int, float))), 6)
            if any(isinstance(i.get("costUsd"), (int, float)) for i in items)
            else None
        ),
        "errors": len(raw_items) - len(items),
        "hasReview": bool(review),
        "cases": cases_count,
        "trials": trials,
        "passRate": _mean(cs.get("passRate") for cs in case_summaries),
        "passAtK": _mean(cs.get("passAtK") for cs in case_summaries),
        "passPowK": _mean(cs.get("passPowK") for cs in case_summaries),
        "totalSecondsIqr": _median((cs.get("totalSeconds") or {}).get("iqr") for cs in case_summaries),
        "caseSummaries": case_summaries,
    }


def battery_used_wh(result: Dict) -> Optional[float]:
    """Charge drawn from the battery during a run, at the pack's mean voltage."""
    start, end = result.get("chargeStart"), result.get("chargeEnd")
    if not start or not end:
        return None
    return (start["mAh"] - end["mAh"]) * (start["mV"] + end["mV"]) / 2 / 1e6


def _continuity_sections(results: List[Dict], split: Optional[str] = None,
                         suite: Optional[str] = None,
                         case_suites: Optional[Dict[str, str]] = None) -> List[str]:
    comp_rows: List[List[str]] = []
    notes_rows: List[List[str]] = []
    inc_rows: List[List[str]] = []
    reliability_rows: List[List[str]] = []

    filtered = []
    for result in results:
        items = [
            i for i in result.get("items", [])
            if (split is None or i.get("split") == split)
            and (suite is None or _item_suite(i, case_suites) == suite)
        ]
        if items:
            filtered.append((result, items, _result_trials(result, items)))
    if not filtered:
        return []
    multi_trial = any(t > 1 for _, _, t in filtered)
    has_cost = any(
        isinstance(i.get(phase), dict) and isinstance(i[phase].get("costUsd"), (int, float))
        for _, items, _ in filtered
        for i in items
        for phase in ("whole", "chain")
    )

    def _per_case_median_sum(grouped_blocks: List[List[Dict]], fn) -> Optional[float]:
        medians = []
        for grp in grouped_blocks:
            vals = [fn(b) for b in grp if fn(b) is not None]
            if vals:
                medians.append(statistics.median(vals))
        return sum(medians) if medians else None

    for result, items, trials in filtered:
        cfg_name = result["config"]["name"]
        case_summaries = summarize_case_trials(items, kind="continuity")

        def mode_row(label: str, phase: str, time_key: str, tok_fn, energy_fn) -> Optional[List[str]]:
            blocks = [i[phase] for i in items if isinstance(i.get(phase), dict) and "error" not in i[phase]]
            if not blocks:
                return None
            grouped: Dict[str, List[Dict]] = {}
            for i in items:
                if isinstance(i.get(phase), dict) and "error" not in i[phase]:
                    grouped.setdefault(str(i["case"]), []).append(i[phase])
            scored = [b["scores"] for b in blocks if "scores" in b]
            anchors = sum(s.get("anchors", 0) for s in scored)
            resolved = sum(s.get("anchorsResolved", 0) for s in scored)
            judge_mean = _mean(_container_judge_mean(b) for b in blocks)
            if trials > 1:
                scored_groups = [
                    [b["scores"] for b in grp if "scores" in b]
                    for grp in grouped.values()
                ]
                scored_groups = [g for g in scored_groups if g]
                planted_hits = _per_case_mean_sum(
                    scored_groups, lambda s: sum(1 for v in s.get("planted", {}).values() if v)
                )
                planted_tot = sum(max(len(s.get("planted", {})) for s in g) for g in scored_groups)
                within_h = _per_case_mean_sum(
                    scored_groups, lambda s: (s.get("byScope") or {}).get("within-chapter", {}).get("found", 0)
                )
                within_t = sum(
                    max((s.get("byScope") or {}).get("within-chapter", {}).get("total", 0) for s in g)
                    for g in scored_groups
                )
                cross_h = _per_case_mean_sum(
                    scored_groups, lambda s: (s.get("byScope") or {}).get("cross-chapter", {}).get("found", 0)
                )
                cross_t = sum(
                    max((s.get("byScope") or {}).get("cross-chapter", {}).get("total", 0) for s in g)
                    for g in scored_groups
                )
                false_alarms = _per_case_mean_sum(
                    scored_groups, lambda s: sum((s.get("falseAlarms") or {}).values())
                )
                tot_time = _per_case_median_sum(list(grouped.values()), lambda b: b.get(time_key))
                tot_tok = _per_case_median_sum(list(grouped.values()), tok_fn)
                tot_energy = _per_case_median_sum(list(grouped.values()), energy_fn)
                tot_cost = _per_case_median_sum(list(grouped.values()), lambda b: b.get("costUsd"))
                case_count = len(grouped)
            else:
                planted_hits = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
                planted_tot = sum(len(s.get("planted", {})) for s in scored)
                within_h = sum((s.get("byScope") or {}).get("within-chapter", {}).get("found", 0) for s in scored)
                within_t = sum((s.get("byScope") or {}).get("within-chapter", {}).get("total", 0) for s in scored)
                cross_h = sum((s.get("byScope") or {}).get("cross-chapter", {}).get("found", 0) for s in scored)
                cross_t = sum((s.get("byScope") or {}).get("cross-chapter", {}).get("total", 0) for s in scored)
                false_alarms = sum(sum((s.get("falseAlarms") or {}).values()) for s in scored)
                times = [b.get(time_key) for b in blocks if isinstance(b.get(time_key), (int, float))]
                toks = [tok_fn(b) for b in blocks if tok_fn(b) is not None]
                energies = [energy_fn(b) for b in blocks if energy_fn(b) is not None]
                costs = [b.get("costUsd") for b in blocks if isinstance(b.get("costUsd"), (int, float))]
                tot_time = sum(times) if times else None
                tot_tok = sum(toks) if toks else None
                tot_energy = sum(energies) if energies else None
                tot_cost = sum(costs) if costs else None
                case_count = len(blocks)
            row = [
                cfg_name, label, str(case_count),
                _fmt_ratio_count(planted_hits, planted_tot, trials),
                _fmt_ratio_count(within_h, within_t, trials) if within_t else "n/a",
                _fmt_ratio_count(cross_h, cross_t, trials) if cross_t else "n/a",
                _fmt_count(false_alarms, trials, places=2),
                _fmt((resolved / anchors) * 100 if anchors else None, 0),
                _fmt(tot_time, 1),
                str(int(round(tot_tok))) if tot_tok is not None else "n/a",
                _fmt(tot_energy, 3),
                _fmt(judge_mean, 1),
            ]
            if has_cost:
                row.append(_fmt(tot_cost, 4))
            if multi_trial:
                phase_summaries = [cs[phase] for cs in case_summaries if isinstance(cs.get(phase), dict)]
                row.extend([
                    str(trials),
                    _pct(_mean(ps.get("passRate") for ps in phase_summaries), 0),
                    _pct(_mean(ps.get("passAtK") for ps in phase_summaries), 0),
                    _pct(_mean(ps.get("passPowK") for ps in phase_summaries), 0),
                    _fmt(_median((ps.get("totalSeconds") or {}).get("iqr") for ps in phase_summaries), 2),
                ])
            return row

        whole_row = mode_row(
            "whole", "whole", "totalSeconds",
            lambda b: (b.get("promptTokens") or 0) + (b.get("outputTokens") or 0)
            if b.get("promptTokens") is not None or b.get("outputTokens") is not None else None,
            lambda b: (b.get("resources") or {}).get("energyWh"),
        )
        if whole_row is not None:
            comp_rows.append(whole_row)
            if trials > 1:
                reliability_rows.extend(_case_reliability_rows(cfg_name, case_summaries, mode="whole"))

        chain_row = mode_row(
            "chain", "chain", "totalSeconds",
            lambda b: b.get("totalTokens"),
            lambda b: b.get("totalEnergyWh"),
        )
        if chain_row is not None:
            comp_rows.append(chain_row)
            if trials > 1:
                reliability_rows.extend(_case_reliability_rows(cfg_name, case_summaries, mode="chain"))
            chains = [i["chain"] for i in items if isinstance(i.get("chain"), dict)]
            notes = [c["storyNotes"] for c in chains if "storyNotes" in c]
            entries = sum(n.get("entries", 0) for n in notes)
            exp_tot = sum(n.get("expectedTotal", 0) for n in notes)
            exp_hit = sum(n.get("expectedMatched", 0) for n in notes)
            anc = sum(n.get("anchored", 0) for n in notes)
            sup = sum(n.get("supported", 0) for n in notes)
            if trials > 1:
                notes_by_case: Dict[str, List[Dict]] = {}
                for i in items:
                    if isinstance(i.get("chain"), dict) and "storyNotes" in i["chain"]:
                        notes_by_case.setdefault(str(i["case"]), []).append(i["chain"]["storyNotes"])
                notes_case_count = len(notes_by_case)
                entries_str = _fmt_count(
                    _per_case_mean_sum(list(notes_by_case.values()), lambda n: n.get("entries", 0)),
                    trials, places=1,
                )
            else:
                notes_case_count = len(notes)
                entries_str = str(entries)
            notes_rows.append([
                cfg_name, str(notes_case_count), entries_str,
                _fmt((exp_hit / exp_tot) * 100 if exp_tot else None, 0),
                _fmt((exp_hit / entries) * 100 if entries and exp_tot else None, 0),
                _fmt((anc / entries) * 100 if entries else None, 0),
                _fmt((sup / entries) * 100 if entries else None, 0),
            ])
        incs = [(i["case"], i["chain"], i["incremental"]) for i in items
                if isinstance(i.get("chain"), dict) and isinstance(i.get("incremental"), dict)]
        if incs:
            if trials > 1:
                by_case_c: Dict[str, List[Dict]] = {}
                by_case_n: Dict[str, List[Dict]] = {}
                for cid, c, n in incs:
                    by_case_c.setdefault(str(cid), []).append(c)
                    by_case_n.setdefault(str(cid), []).append(n)
                reb_s = _per_case_median_sum(list(by_case_c.values()), lambda b: b.get("totalSeconds")) or 0.0
                inc_s = _per_case_median_sum(list(by_case_n.values()), lambda b: b.get("totalSeconds")) or 0.0
                reb_tok = int(round(_per_case_median_sum(list(by_case_c.values()), lambda b: b.get("totalTokens")) or 0))
                inc_tok = int(round(_per_case_median_sum(list(by_case_n.values()), lambda b: b.get("totalTokens")) or 0))
                reb_wh = _per_case_median_sum(list(by_case_c.values()), lambda b: b.get("totalEnergyWh"))
                inc_wh = _per_case_median_sum(list(by_case_n.values()), lambda b: b.get("totalEnergyWh"))
                inc_case_count = len(by_case_c)
            else:
                reb_s = sum(c["totalSeconds"] for _, c, _ in incs if isinstance(c.get("totalSeconds"), (int, float)))
                inc_s = sum(n["totalSeconds"] for _, _, n in incs if isinstance(n.get("totalSeconds"), (int, float)))
                reb_tok = sum(c.get("totalTokens") or 0 for _, c, _ in incs)
                inc_tok = sum(n.get("totalTokens") or 0 for _, _, n in incs)
                reb_wh_vals = [c.get("totalEnergyWh") for _, c, _ in incs if isinstance(c.get("totalEnergyWh"), (int, float))]
                inc_wh_vals = [n.get("totalEnergyWh") for _, _, n in incs if isinstance(n.get("totalEnergyWh"), (int, float))]
                reb_wh = sum(reb_wh_vals) if reb_wh_vals else None
                inc_wh = sum(inc_wh_vals) if inc_wh_vals else None
                inc_case_count = len(incs)
            inc_rows.append([
                cfg_name, str(inc_case_count),
                _fmt(reb_s, 1), _fmt(inc_s, 1),
                _fmt((inc_s / reb_s) * 100 if reb_s else None, 0),
                str(reb_tok), str(inc_tok),
                _fmt((inc_tok / reb_tok) * 100 if reb_tok else None, 0),
                _fmt(reb_wh, 3), _fmt(inc_wh, 3),
                _fmt((inc_wh / reb_wh) * 100 if reb_wh and inc_wh is not None else None, 0),
            ])

    sections: List[str] = []
    if comp_rows:
        header = ["Config", "Mode", "Cases", "Disconnects", "Within-ch", "Cross-ch", "False alarms",
                  "Anchored %", "Total s", "Tokens", "Energy Wh", "Judge"]
        if has_cost:
            header.append("Cost $")
        if multi_trial:
            header.extend(["Trials", "Pass rate %", "pass@k %", "pass^k %", "IQR s"])
        sections.append(_table(header, comp_rows))
    if notes_rows:
        sections.append(_table(
            ["Config", "Cases", "Notes", "Recall %", "Precision %", "Quoted %", "Supported %"],
            notes_rows))
    if inc_rows:
        sections.append(_table(
            ["Config", "Cases", "Rebuild s", "Inc s", "Time %", "Rebuild tok", "Inc tok", "Tok %",
             "Rebuild Wh", "Inc Wh", "Energy %"], inc_rows))
    if reliability_rows:
        sections.append(_table(
            ["Config", "Mode", "Case", "Trials", "Pass rate %", "pass@k %", "pass^k %",
             "Med s", "Range s", "IQR s", "Metric", "Score med", "Score IQR"],
            reliability_rows))
    return sections


def _pause_agent_sections(runs: List[Dict], split: Optional[str] = None,
                          task: Optional[str] = None, suite: Optional[str] = None,
                          case_suites: Optional[Dict[str, str]] = None) -> List[str]:
    extra_agents = sorted({
        str(i.get("task"))
        for r in runs
        for i in r.get("items", [])
        if i.get("task") and i.get("task") not in BASE_RUN_TASKS and i.get("task") not in PAUSE_AGENTS
    })
    if task == "pause-agents":
        target_agents = list(PAUSE_AGENTS)
    elif task is not None and task not in BASE_RUN_TASKS:
        target_agents = [task]
    else:
        target_agents = list(PAUSE_AGENTS) + extra_agents
    agent_rows: List[List[str]] = []
    rollup_rows: List[List[str]] = []
    reliability_rows: List[List[str]] = []

    filtered = []
    for result in runs:
        cfg_items = [
            i for i in result.get("items", [])
            if i.get("task") in target_agents
            and (split is None or i.get("split") == split)
            and (suite is None or _item_suite(i, case_suites) == suite)
        ]
        if cfg_items:
            filtered.append((result, cfg_items, _result_trials(result, cfg_items)))
    if not filtered:
        return []
    multi_trial = any(t > 1 for _, _, t in filtered)
    has_cost = any(
        isinstance(i.get("costUsd"), (int, float))
        for _, cfg_items, _ in filtered
        for i in cfg_items
    )

    def _pause_counts(items: List[Dict], trials: int) -> tuple:
        scored = [i["scores"] for i in items if "scores" in i]
        valid = [s for s in scored if s.get("valid")]
        anchors = sum(s.get("anchors", 0) for s in valid)
        resolved = sum(s.get("anchorsResolved", 0) for s in valid)
        if trials > 1:
            case_count = len({i["case"] for i in items})
            scored_groups = _group_by_case([i for i in items if "scores" in i])
            valid_hits = _per_case_mean_sum(scored_groups, lambda i: 1.0 if i["scores"].get("valid") else 0.0)
            valid_str = _fmt_ratio_count(valid_hits, len(scored_groups), trials)
            planted_hit = _per_case_mean_sum(
                scored_groups, lambda i: sum(1 for v in i["scores"].get("planted", {}).values() if v)
            )
            planted_tot = sum(max(len(i["scores"].get("planted", {})) for i in grp) for grp in scored_groups)
            planted_str = _fmt_ratio_count(planted_hit, planted_tot, trials)
            fiction_groups = _group_by_case([
                i for i in items
                if i.get("domain", "fiction") == "fiction" and i.get("scores", {}).get("valid")
            ])
            tech_groups = _group_by_case([
                i for i in items
                if i.get("domain") == "technical-nonfiction" and i.get("scores", {}).get("valid")
            ])
            coherent_fa_str = _fmt_count(
                _per_case_mean_sum(fiction_groups, lambda i: sum((i["scores"].get("falseAlarms") or {}).values())),
                trials, places=2,
            )
            tech_fa_str = _fmt_count(
                _per_case_mean_sum(tech_groups, lambda i: sum((i["scores"].get("falseAlarms") or {}).values())),
                trials, places=2,
            )
        else:
            case_count = len(items)
            valid_str = f"{len(valid)}/{len(scored)}"
            planted_tot = sum(len(s.get("planted", {})) for s in scored)
            planted_hit = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
            planted_str = f"{planted_hit}/{planted_tot}"
            coherent_fa = sum(
                sum((i["scores"].get("falseAlarms") or {}).values())
                for i in items
                if i.get("domain", "fiction") == "fiction" and i.get("scores", {}).get("valid")
            )
            tech_fa = sum(
                sum((i["scores"].get("falseAlarms") or {}).values())
                for i in items
                if i.get("domain") == "technical-nonfiction" and i.get("scores", {}).get("valid")
            )
            coherent_fa_str = str(coherent_fa)
            tech_fa_str = str(tech_fa)
        return case_count, valid_str, anchors, resolved, planted_str, coherent_fa_str, tech_fa_str

    for result, cfg_items, trials in filtered:
        cfg_name = result["config"]["name"]
        present_agents = [a for a in target_agents if any(i.get("task") == a for i in cfg_items)]
        per_agent_med_s: List[float] = []
        per_agent_med_wh: List[float] = []

        for agent in present_agents:
            raw_items = [i for i in cfg_items if i.get("task") == agent]
            items = [i for i in raw_items if "error" not in i]
            case_summaries = summarize_case_trials(raw_items, kind="run")
            case_count, valid_str, anchors, resolved, planted_str, coherent_fa_str, tech_fa_str = (
                _pause_counts(items, trials)
            )
            med_s = _median(i.get("totalSeconds") for i in items)
            med_tok = _median(i.get("outputTokens") for i in items)
            mean_w = _mean((i.get("resources") or {}).get("meanWatts") for i in items)
            med_wh = _median((i.get("resources") or {}).get("energyWh") for i in items)
            if med_s is not None:
                per_agent_med_s.append(med_s)
            if med_wh is not None:
                per_agent_med_wh.append(med_wh)
            judge_scores = [_container_judge_mean(i) for i in items]
            prompts = sorted({_item_prompt(result, i) for i in raw_items})
            cost_vals = [float(i["costUsd"]) for i in items if isinstance(i.get("costUsd"), (int, float))]
            agent_cost = sum(cost_vals) if cost_vals else None
            row = [
                cfg_name, agent, ", ".join(prompts),
                str(case_count),
                valid_str,
                _fmt((resolved / anchors) * 100 if anchors else None, 0),
                planted_str,
                coherent_fa_str, tech_fa_str,
                _fmt(med_s, 1), _fmt(med_tok, 0), _fmt(mean_w, 1), _fmt(med_wh, 4),
                _fmt(_mean(judge_scores), 1),
            ]
            if has_cost:
                row.append(_fmt(agent_cost, 4))
            if multi_trial:
                controls = [cs for cs in case_summaries if cs.get("isControl")]
                row.extend([
                    str(trials),
                    _pct(_mean(cs.get("passRate") for cs in case_summaries), 0),
                    _pct(_mean(cs.get("passAtK") for cs in case_summaries), 0),
                    _pct(_mean(cs.get("passPowK") for cs in case_summaries), 0),
                    _pct(_mean(cs.get("passPowK") for cs in controls), 0),
                    _fmt(_median((cs.get("totalSeconds") or {}).get("iqr") for cs in case_summaries), 2),
                ])
            agent_rows.append(row)
            if trials > 1:
                reliability_rows.extend(_case_reliability_rows(cfg_name, case_summaries))

        if len(present_agents) > 1:
            items = [i for i in cfg_items if "error" not in i]
            all_case_summaries = summarize_case_trials(cfg_items, kind="run")
            case_count, valid_str, anchors, resolved, planted_str, coherent_fa_str, tech_fa_str = (
                _pause_counts(items, trials)
            )
            mean_w = _mean((i.get("resources") or {}).get("meanWatts") for i in items)
            judge_scores = [_container_judge_mean(i) for i in items]
            rollup_cost_vals = [float(i["costUsd"]) for i in items if isinstance(i.get("costUsd"), (int, float))]
            rollup_cost = sum(rollup_cost_vals) if rollup_cost_vals else None
            row = [
                cfg_name, str(len(present_agents)),
                str(case_count),
                valid_str,
                _fmt((resolved / anchors) * 100 if anchors else None, 0),
                planted_str,
                coherent_fa_str, tech_fa_str,
                _fmt(sum(per_agent_med_s) if per_agent_med_s else None, 1),
                _fmt(mean_w, 1),
                _fmt(sum(per_agent_med_wh) if per_agent_med_wh else None, 4),
                _fmt(_mean(judge_scores), 1),
            ]
            if has_cost:
                row.append(_fmt(rollup_cost, 4))
            if multi_trial:
                controls = [cs for cs in all_case_summaries if cs.get("isControl")]
                row.extend([
                    str(trials),
                    _pct(_mean(cs.get("passRate") for cs in all_case_summaries), 0),
                    _pct(_mean(cs.get("passAtK") for cs in all_case_summaries), 0),
                    _pct(_mean(cs.get("passPowK") for cs in all_case_summaries), 0),
                    _pct(_mean(cs.get("passPowK") for cs in controls), 0),
                    _fmt(_median((cs.get("totalSeconds") or {}).get("iqr") for cs in all_case_summaries), 2),
                ])
            rollup_rows.append(row)

    sections: List[str] = []
    if agent_rows:
        header = ["Config", "Agent", "Prompt", "Cases", "Valid", "Anchored %", "Planted",
                  "Coherent FA findings", "Tech NF FA findings", "Med s", "Med tok", "Mean W", "Med Wh", "Judge"]
        if has_cost:
            header.append("Cost $")
        if multi_trial:
            header.extend(["Trials", "Pass rate %", "pass@k %", "pass^k %", "Control pass^k %", "IQR s"])
        sections.append(_table(header, agent_rows))
    if rollup_rows:
        header = ["Config", "Agents", "Cases", "Valid", "Anchored %", "Planted",
                  "Coherent FA findings", "Tech NF FA findings", "Pause s", "Mean W", "Pause Wh", "Judge"]
        if has_cost:
            header.append("Cost $")
        if multi_trial:
            header.extend(["Trials", "Pass rate %", "pass@k %", "pass^k %", "Control pass^k %", "IQR s"])
        sections.append(_table(header, rollup_rows))
    if reliability_rows:
        sections.append(_table(
            ["Config", "Case", "Task", "Trials", "Pass rate %", "pass@k %", "pass^k %",
             "Med s", "Range s", "IQR s", "Metric", "Score med", "Score IQR"],
            reliability_rows))
    return sections


def _judge_sections(results: List[Dict], split: Optional[str] = None,
                    task: Optional[str] = None, suite: Optional[str] = None,
                    case_suites: Optional[Dict[str, str]] = None) -> List[str]:
    units = iter_judged_units(results, split=split, task=task, suite=suite, case_suites=case_suites)
    if not units:
        return []
    grouped: Dict[tuple, List[Dict]] = {}
    for unit in units:
        for jkey, jrec in unit["judges"].items():
            mode = jrec.get("mode") or "per-dimension"
            grouped.setdefault((unit["config"], unit["displayTask"], jkey, mode), []).append({
                "candidateFamily": unit["candidateFamily"],
                "record": jrec,
            })
    dim_rows: List[List[str]] = []
    for (cfg_name, display_task, jkey, mode), entries in sorted(grouped.items()):
        jrec0 = entries[0]["record"]
        j_family = jrec0["family"]
        same_family = any(
            e["candidateFamily"] == j_family and j_family not in ("", "unknown")
            for e in entries
        )
        fam_label = f"{j_family} (same)" if same_family else j_family
        judge_label = f"{jkey} (legacy)" if mode == "legacy" else jkey
        dim_cells: List[str] = []
        unk_parts: List[str] = []
        unk_total = 0
        for criterion in CRITERIA:
            vals = [e["record"]["scores"].get(criterion) for e in entries if criterion in e["record"]["scores"]]
            nums = [v for v in vals if isinstance(v, int) and not isinstance(v, bool)]
            unks = sum(1 for v in vals if v == UNKNOWN)
            unk_total += unks
            if unks:
                unk_parts.append(f"{criterion}:{unks}")
            dim_cells.append(_fmt(_mean(nums), 1))
        item_means = [record_numeric_mean(e["record"]["scores"]) for e in entries]
        unk_label = f"{unk_total} ({', '.join(unk_parts)})" if unk_total else "0"
        dim_rows.append([
            cfg_name, display_task, judge_label, fam_label, str(len(entries)),
            *dim_cells, _fmt(_mean(item_means), 1), unk_label,
        ])

    sections: List[str] = []
    if dim_rows:
        sections.append(_table(
            ["Config", "Task", "Judge", "Family", "Items",
             "Usefulness", "Grounding", "Restraint", "Coverage", "Mean", "Unknowns"],
            dim_rows,
        ))

    agreement_rows, family_rows = inter_judge_agreement(units)
    if agreement_rows:
        rows = [
            [
                str(r["judgeA"]), str(r["judgeB"]), str(r["dimension"]),
                str(r["pairs"]), str(r["unknownEither"]),
                "n/a" if r["exact"] is None else f"{r['exact'] * 100:.0f}%",
                "n/a" if r["adjacent"] is None else f"{r['adjacent'] * 100:.0f}%",
                _fmt(r["spearman"], 2),
                _fmt(r["mae"], 2),
                "n/a" if r["bias"] is None else f"{r['bias']:+.2f}",
            ]
            for r in agreement_rows
        ]
        sections.append(_table(
            ["Judge A", "Judge B", "Dimension", "Pairs", "Unknowns",
             "Exact %", "Adj (+/-1) %", "Spearman", "MAE", "Bias (A-B)"],
            rows,
        ))
    if family_rows:
        f_rows = [
            [
                str(r["judgeA"]), str(r["judgeB"]), str(r["relation"]),
                str(r["pairs"]), str(r["unknownEither"]),
                "n/a" if r["exact"] is None else f"{r['exact'] * 100:.0f}%",
                "n/a" if r["adjacent"] is None else f"{r['adjacent'] * 100:.0f}%",
                _fmt(r["mae"], 2),
                "n/a" if r["bias"] is None else f"{r['bias']:+.2f}",
            ]
            for r in family_rows
        ]
        sections.append(_table(
            ["Judge A", "Judge B", "Family relation", "Pairs", "Unknowns",
             "Exact %", "Adj (+/-1) %", "MAE", "Bias (A-B)"],
            f_rows,
        ))
    return sections


def _ms_to_s(value: Optional[float]) -> str:
    if not isinstance(value, (int, float)):
        return "n/a"
    return _fmt(float(value) / 1000.0, 2)


def _ab_mode_matches_task(mode: str, task: Optional[str], agent: Optional[str] = None) -> bool:
    if task is None:
        return True
    if task == mode:
        return True
    if mode == "pauseReview" and task in ("pause-review", "pause-agents"):
        return True
    if mode == "review" and task == "continuity":
        return True
    if agent is not None:
        norm_agent = agent.lower().replace("-", "")
        norm_task = task.lower().replace("-", "")
        if norm_agent == norm_task:
            return True
    return False


def _ab_trial_sections(exports: List[Dict], task: Optional[str] = None) -> List[str]:
    variant_rows: List[List[str]] = []
    matchup_rows: List[List[str]] = []
    finding_outcome_rows: List[List[str]] = []
    suggestion_outcome_rows: List[List[str]] = []
    for data in exports:
        for v in data.get("variants", []):
            mode = str(v.get("mode") or "conversation")
            if not _ab_mode_matches_task(mode, task):
                continue
            win_rate = v.get("winRate")
            variant_rows.append([
                mode,
                str(v.get("model") or ""),
                str(v.get("promptName") or ""),
                str(v.get("promptDigest") or ""),
                str(v.get("samples", 0)),
                str(v.get("wins", 0)),
                str(v.get("losses", 0)),
                str(v.get("ties", 0)),
                _pct(win_rate if isinstance(win_rate, (int, float)) else None, 0),
                _ms_to_s(v.get("meanFirstTokenMs")),
                _ms_to_s(v.get("meanTotalMs")),
            ])
        for m in data.get("matchups", []):
            mode = str(m.get("mode") or "conversation")
            if not _ab_mode_matches_task(mode, task):
                continue
            base = m.get("baseline") or {}
            chal = m.get("challenger") or {}
            base_label = f"{base.get('model', '')} ({base.get('promptVersion') or base.get('promptName', '')})"
            chal_label = f"{chal.get('model', '')} ({chal.get('promptVersion') or chal.get('promptName', '')})"
            base_rate = m.get("baselineWinRate")
            chal_rate = m.get("challengerWinRate")
            matchup_rows.append([
                mode,
                str(m.get("varies") or ""),
                base_label,
                chal_label,
                str(m.get("samples", 0)),
                str(m.get("baselineWins", 0)),
                str(m.get("challengerWins", 0)),
                str(m.get("ties", 0)),
                _pct(base_rate if isinstance(base_rate, (int, float)) else None, 0),
                _pct(chal_rate if isinstance(chal_rate, (int, float)) else None, 0),
                _ms_to_s(m.get("baselineMeanFirstTokenMs")),
                _ms_to_s(m.get("challengerMeanFirstTokenMs")),
                _ms_to_s(m.get("baselineMeanTotalMs")),
                _ms_to_s(m.get("challengerMeanTotalMs")),
            ])
        for fo in data.get("findingOutcomes", []):
            mode = str(fo.get("mode") or "pauseReview")
            agent = str(fo.get("agent") or "")
            if not _ab_mode_matches_task(mode, task, agent=agent):
                continue
            act_rate = fo.get("actRate")
            dismiss_rate = fo.get("dismissRate")
            finding_outcome_rows.append([
                mode,
                agent,
                str(fo.get("model") or ""),
                str(fo.get("promptName") or ""),
                str(fo.get("promptDigest") or ""),
                str(fo.get("total", 0)),
                str(fo.get("acted", 0)),
                str(fo.get("dismissed", 0)),
                _pct(act_rate if isinstance(act_rate, (int, float)) else None, 0),
                _pct(dismiss_rate if isinstance(dismiss_rate, (int, float)) else None, 0),
            ])
        for so in data.get("suggestionOutcomes", []):
            mode = str(so.get("mode") or "conversation")
            if not _ab_mode_matches_task(mode, task):
                continue
            kept_rate = so.get("keptRate")
            edited_rate = so.get("editedRate")
            discarded_rate = so.get("discardedRate")
            suggestion_outcome_rows.append([
                mode,
                str(so.get("model") or ""),
                str(so.get("promptName") or ""),
                str(so.get("promptDigest") or ""),
                str(so.get("total", 0)),
                str(so.get("kept", 0)),
                str(so.get("edited", 0)),
                str(so.get("discarded", 0)),
                _pct(kept_rate if isinstance(kept_rate, (int, float)) else None, 0),
                _pct(edited_rate if isinstance(edited_rate, (int, float)) else None, 0),
                _pct(discarded_rate if isinstance(discarded_rate, (int, float)) else None, 0),
            ])

    sections: List[str] = []
    if variant_rows:
        sections.append(_table(
            ["Mode", "Model", "Prompt", "Digest", "Samples", "Wins", "Losses", "Ties",
             "Win rate %", "Mean TTFT s", "Mean total s"],
            variant_rows,
        ))
    if matchup_rows:
        sections.append(_table(
            ["Mode", "Varies", "Baseline", "Challenger", "Samples", "Base W", "Chal W", "Ties",
             "Base %", "Chal %", "Base TTFT s", "Chal TTFT s", "Base total s", "Chal total s"],
            matchup_rows,
        ))
    if finding_outcome_rows:
        sections.append(_table(
            ["Mode", "Agent", "Model", "Prompt", "Digest", "Total", "Acted", "Dismissed",
             "Act %", "Dismiss %"],
            finding_outcome_rows,
        ))
    if suggestion_outcome_rows:
        sections.append(_table(
            ["Mode", "Model", "Prompt", "Digest", "Total", "Kept", "Edited", "Discarded",
             "Kept %", "Edited %", "Discarded %"],
            suggestion_outcome_rows,
        ))
    return sections


def report(paths: List[Path], split: Optional[str] = None,
           task: Optional[str] = None, suite: Optional[str] = None,
           case_suites: Optional[Dict[str, str]] = None) -> str:
    runs, pairs, sustained, continuity, ab_trials = [], [], [], [], []
    for path in sorted(paths):
        result = json.loads(path.read_text(encoding="utf-8"))
        {"run": runs, "pair": pairs, "sustained": sustained,
         "continuity": continuity, "abTrials": ab_trials}.get(result.get("kind"), []).append(result)
    sections = []
    if runs and (task is None or task in BASE_RUN_TASKS):
        summaries = [
            s for s in (summarize_run(r, split=split, task=task, suite=suite, case_suites=case_suites) for r in runs)
            if s is not None
        ]
        if summaries:
            conv_only = all(not s["hasReview"] for s in summaries)
            multi_trial = any(int(s["trials"]) > 1 for s in summaries)
            has_cost = any(s.get("costUsd") is not None for s in summaries)
            if conv_only:
                header = ["Config", "Prompt", "Digest", "Quant", "Cases", "Peak GB", "TTFT s",
                          "Tok/s", "Tok/reply", "Quotes grounded %", "Judge chat"]
                if has_cost:
                    header.append("Cost $")
                if multi_trial:
                    header.extend(["Trials", "Pass rate %", "pass@k %", "pass^k %", "TTFT IQR s"])
                rows = []
                for s in summaries:
                    row = [
                        str(s["config"]), str(s["prompt"]), str(s["promptDigest"]),
                        str(s["quant"]), str(s["cases"]), _fmt(s["runnerGb"]),
                        _fmt(s["ttft"]), _fmt(s["tps"]), _fmt(s["tokensPerReply"], 0),
                        _fmt(s["grounded"] * 100 if s["grounded"] is not None else None, 0),
                        _fmt(s["judgeConv"]),
                    ]
                    if has_cost:
                        row.append(_fmt(s.get("costUsd"), 4))
                    if multi_trial:
                        row.extend([
                            str(s["trials"]),
                            _pct(s["passRate"], 0),
                            _pct(s["passAtK"], 0),
                            _pct(s["passPowK"], 0),
                            _fmt(s["ttftIqr"], 2),
                        ])
                    rows.append(row)
                sections.append(_table(header, rows))
            else:
                header = ["Config", "Prompt", "Quant", "Load s", "Peak GB", "TTFT s", "Tok/s",
                          "Tok/reply", "Scene s", "Chapter s", "Manuscript s", "Valid", "Anchored %",
                          "Planted", "False alarms", "Quotes grounded %", "Judge chat", "Judge review",
                          "Watts"]
                if has_cost:
                    header.append("Cost $")
                if multi_trial:
                    header.extend(["Trials", "Pass rate %", "pass@k %", "pass^k %", "IQR s"])
                rows = []
                for s in summaries:
                    row = [
                        str(s["config"]), str(s["prompt"]), str(s["quant"]),
                        _fmt(s["load"]), _fmt(s["runnerGb"]), _fmt(s["ttft"]),
                        _fmt(s["tps"]), _fmt(s["tokensPerReply"], 0),
                        _fmt(s["scene"], 0), _fmt(s["chapter"], 0), _fmt(s["manuscript"], 0),
                        str(s["valid"]), _fmt(s["anchored"] * 100 if s["anchored"] is not None else None, 0),
                        str(s["planted"]), _fmt_count(float(s["falseAlarms"]), int(s["trials"]), places=2),
                        _fmt(s["grounded"] * 100 if s["grounded"] is not None else None, 0),
                        _fmt(s["judgeConv"]), _fmt(s["judgeReview"]), _fmt(s["watts"], 0),
                    ]
                    if has_cost:
                        row.append(_fmt(s.get("costUsd"), 4))
                    if multi_trial:
                        row.extend([
                            str(s["trials"]),
                            _pct(s["passRate"], 0),
                            _pct(s["passAtK"], 0),
                            _pct(s["passPowK"], 0),
                            _fmt(s["totalSecondsIqr"], 2),
                        ])
                    rows.append(row)
                sections.append(_table(header, rows))
            if multi_trial:
                rel_rows: List[List[str]] = []
                for s in summaries:
                    if int(s["trials"]) > 1:
                        rel_rows.extend(_case_reliability_rows(str(s["config"]), s["caseSummaries"]))
                if rel_rows:
                    sections.append(_table(
                        ["Config", "Case", "Task", "Trials", "Pass rate %", "pass@k %", "pass^k %",
                         "Med s", "Range s", "IQR s", "Metric", "Score med", "Score IQR"],
                        rel_rows))
    if runs and (task is None or task == "pause-agents" or task not in BASE_RUN_TASKS):
        sections.extend(_pause_agent_sections(runs, split=split, task=task, suite=suite, case_suites=case_suites))
    if pairs and split is None and task is None and suite is None:
        rows = []
        for result in pairs:
            idle = [i for i in result["items"] if i.get("phase") == "idle" and "error" not in i]
            busy = [i for i in result["items"] if i.get("phase") == "duringReview" and "error" not in i]
            reviews = [i for i in result["items"] if i.get("phase") == "review" and "error" not in i]
            rows.append([
                result["config"]["chat"]["name"], result["config"]["reviewer"]["name"],
                "yes" if result.get("bothLoaded") else "no",
                _fmt(max(((i.get("resources") or {}).get("maxRunnerGb") or 0 for i in result["items"]), default=None) or None),
                _fmt(_median(i.get("ttftSeconds") for i in idle)), _fmt(_median(i.get("ttftSeconds") for i in busy)),
                _fmt(_median(i.get("tokensPerSecond") for i in idle)), _fmt(_median(i.get("tokensPerSecond") for i in busy)),
                str(len(reviews)),
            ])
        sections.append(_table(["Chat model", "Reviewer", "Both loaded", "Peak GB", "TTFT idle s",
                                "TTFT during review s", "Tok/s idle", "Tok/s during review", "Reviews"], rows))
    if sustained and split is None and task is None and suite is None:
        rows = []
        for result in sustained:
            res = result.get("resources") or {}
            rows.append([
                result["config"]["name"], _fmt(result.get("minutes"), 0), str(len(result.get("items", []))),
                _fmt(res.get("meanWatts")), _fmt(res.get("maxWatts")),
                _fmt(res.get("minCpuSpeedLimit"), 0), _fmt(res.get("maxThermalWarning"), 0),
                "battery" if result.get("onBattery") else "AC",
                _fmt((result["batteryStart"] - result["batteryEnd"]) if result.get("onBattery")
                     and result.get("batteryStart") is not None and result.get("batteryEnd") is not None
                     else None, 0),
                _fmt(battery_used_wh(result) if result.get("onBattery") else None),
            ])
        sections.append(_table(["Config", "Minutes", "Reviews", "Mean W", "Max W", "Min CPU speed limit",
                                "Max thermal warning", "Power", "Battery used %", "Battery used Wh"], rows))
    if continuity and (task is None or task == "continuity"):
        sections.extend(_continuity_sections(continuity, split=split, suite=suite, case_suites=case_suites))
    if runs or continuity:
        sections.extend(_judge_sections(runs + continuity, split=split, task=task, suite=suite, case_suites=case_suites))
    if ab_trials and suite is None:
        sections.extend(_ab_trial_sections(ab_trials, task=task))
    return ("\n\n".join(sections) + "\n") if sections else ""
