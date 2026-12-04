"""Summarize result files as Markdown tables for ADRs and pull requests."""

from __future__ import annotations

import json
import statistics
from pathlib import Path
from typing import Dict, Iterable, List, Optional

from .cases import BASE_RUN_TASKS, PAUSE_AGENTS
from .calibration import inter_judge_agreement, iter_judged_units
from .judge import CRITERIA, UNKNOWN, item_judges, record_numeric_mean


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


def _table(header: List[str], rows: List[List[str]]) -> str:
    widths = [max(len(header[i]), *(len(r[i]) for r in rows)) if rows else len(header[i])
              for i in range(len(header))]
    line = lambda cells: "| " + " | ".join(c.ljust(w) for c, w in zip(cells, widths)) + " |"  # noqa: E731
    return "\n".join([line(header), "|" + "|".join("-" * (w + 2) for w in widths) + "|",
                      *(line(r) for r in rows)])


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
                  task: Optional[str] = None) -> Optional[Dict[str, object]]:
    raw_items = [
        i for i in result.get("items", [])
        if (split is None or i.get("split") == split)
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
    planted_total = sum(len(s.get("planted", {})) for s in scored)
    planted_hits = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
    false_alarms = sum(sum(s.get("falseAlarms", {}).values()) for s in valid)
    anchors = sum(s.get("anchors", 0) for s in valid)
    resolved = sum(s.get("anchorsResolved", 0) for s in valid)
    prompts = sorted({_item_prompt(result, i) for i in raw_items})
    prompt_digests = sorted({d for d in (_item_prompt_digest(result, i) for i in raw_items) if d})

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
        "tps": _median(i.get("tokensPerSecond") for i in items),
        "tokensPerReply": _median(i.get("outputTokens") for i in conv),
        "wordsPerReply": _median((i.get("scores") or {}).get("words") for i in conv),
        "scene": by_length("scene"), "chapter": by_length("chapter"), "manuscript": by_length("manuscript"),
        "valid": f"{len(valid)}/{len(scored)}",
        "anchored": (resolved / anchors) if anchors else None,
        "planted": f"{planted_hits}/{planted_total}",
        "falseAlarms": false_alarms,
        "grounded": _mean((i["scores"]["quotesGrounded"] / i["scores"]["quotes"]) for i in conv
                          if i["scores"].get("quotes")),
        "judgeConv": judged("conversation"), "judgeReview": judged("review"),
        "watts": _median((i.get("resources") or {}).get("meanWatts") for i in items),
        "errors": len(raw_items) - len(items),
        "hasReview": bool(review),
        "cases": len(items),
    }


def battery_used_wh(result: Dict) -> Optional[float]:
    """Charge drawn from the battery during a run, at the pack's mean voltage."""
    start, end = result.get("chargeStart"), result.get("chargeEnd")
    if not start or not end:
        return None
    return (start["mAh"] - end["mAh"]) * (start["mV"] + end["mV"]) / 2 / 1e6


def _continuity_sections(results: List[Dict], split: Optional[str] = None) -> List[str]:
    comp_rows: List[List[str]] = []
    notes_rows: List[List[str]] = []
    inc_rows: List[List[str]] = []

    for result in results:
        items = [i for i in result.get("items", []) if split is None or i.get("split") == split]
        if not items:
            continue
        cfg_name = result["config"]["name"]

        def mode_row(label: str, blocks: List[Dict], time_key: str, tok_fn, energy_fn) -> List[str]:
            scored = [b["scores"] for b in blocks if "scores" in b]
            planted_hits = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
            planted_tot = sum(len(s.get("planted", {})) for s in scored)
            within_h = sum((s.get("byScope") or {}).get("within-chapter", {}).get("found", 0) for s in scored)
            within_t = sum((s.get("byScope") or {}).get("within-chapter", {}).get("total", 0) for s in scored)
            cross_h = sum((s.get("byScope") or {}).get("cross-chapter", {}).get("found", 0) for s in scored)
            cross_t = sum((s.get("byScope") or {}).get("cross-chapter", {}).get("total", 0) for s in scored)
            false_alarms = sum(sum((s.get("falseAlarms") or {}).values()) for s in scored)
            anchors = sum(s.get("anchors", 0) for s in scored)
            resolved = sum(s.get("anchorsResolved", 0) for s in scored)
            times = [b.get(time_key) for b in blocks if isinstance(b.get(time_key), (int, float))]
            toks = [tok_fn(b) for b in blocks if tok_fn(b) is not None]
            energies = [energy_fn(b) for b in blocks if energy_fn(b) is not None]
            judge_mean = _mean(_container_judge_mean(b) for b in blocks)
            return [
                cfg_name, label, str(len(blocks)),
                f"{planted_hits}/{planted_tot}",
                f"{within_h}/{within_t}" if within_t else "n/a",
                f"{cross_h}/{cross_t}" if cross_t else "n/a",
                str(false_alarms),
                _fmt((resolved / anchors) * 100 if anchors else None, 0),
                _fmt(sum(times) if times else None, 1),
                str(sum(toks)) if toks else "n/a",
                _fmt(sum(energies) if energies else None, 3),
                _fmt(judge_mean, 1),
            ]

        wholes = [i["whole"] for i in items if isinstance(i.get("whole"), dict) and "error" not in i["whole"]]
        if wholes:
            comp_rows.append(mode_row(
                "whole", wholes, "totalSeconds",
                lambda b: (b.get("promptTokens") or 0) + (b.get("outputTokens") or 0)
                if b.get("promptTokens") is not None or b.get("outputTokens") is not None else None,
                lambda b: (b.get("resources") or {}).get("energyWh"),
            ))
        chains = [i["chain"] for i in items if isinstance(i.get("chain"), dict)]
        if chains:
            comp_rows.append(mode_row(
                "chain", chains, "totalSeconds",
                lambda b: b.get("totalTokens"),
                lambda b: b.get("totalEnergyWh"),
            ))
            notes = [c["storyNotes"] for c in chains if "storyNotes" in c]
            entries = sum(n.get("entries", 0) for n in notes)
            exp_tot = sum(n.get("expectedTotal", 0) for n in notes)
            exp_hit = sum(n.get("expectedMatched", 0) for n in notes)
            anc = sum(n.get("anchored", 0) for n in notes)
            sup = sum(n.get("supported", 0) for n in notes)
            notes_rows.append([
                cfg_name, str(len(notes)), str(entries),
                _fmt((exp_hit / exp_tot) * 100 if exp_tot else None, 0),
                _fmt((exp_hit / entries) * 100 if entries and exp_tot else None, 0),
                _fmt((anc / entries) * 100 if entries else None, 0),
                _fmt((sup / entries) * 100 if entries else None, 0),
            ])
        incs = [(i["chain"], i["incremental"]) for i in items
                if isinstance(i.get("chain"), dict) and isinstance(i.get("incremental"), dict)]
        if incs:
            reb_s = sum(c["totalSeconds"] for c, _ in incs if isinstance(c.get("totalSeconds"), (int, float)))
            inc_s = sum(n["totalSeconds"] for _, n in incs if isinstance(n.get("totalSeconds"), (int, float)))
            reb_tok = sum(c.get("totalTokens") or 0 for c, _ in incs)
            inc_tok = sum(n.get("totalTokens") or 0 for _, n in incs)
            reb_wh_vals = [c.get("totalEnergyWh") for c, _ in incs if isinstance(c.get("totalEnergyWh"), (int, float))]
            inc_wh_vals = [n.get("totalEnergyWh") for _, n in incs if isinstance(n.get("totalEnergyWh"), (int, float))]
            reb_wh = sum(reb_wh_vals) if reb_wh_vals else None
            inc_wh = sum(inc_wh_vals) if inc_wh_vals else None
            inc_rows.append([
                cfg_name, str(len(incs)),
                _fmt(reb_s, 1), _fmt(inc_s, 1),
                _fmt((inc_s / reb_s) * 100 if reb_s else None, 0),
                str(reb_tok), str(inc_tok),
                _fmt((inc_tok / reb_tok) * 100 if reb_tok else None, 0),
                _fmt(reb_wh, 3), _fmt(inc_wh, 3),
                _fmt((inc_wh / reb_wh) * 100 if reb_wh and inc_wh is not None else None, 0),
            ])

    sections: List[str] = []
    if comp_rows:
        sections.append(_table(
            ["Config", "Mode", "Cases", "Disconnects", "Within-ch", "Cross-ch", "False alarms",
             "Anchored %", "Total s", "Tokens", "Energy Wh", "Judge"], comp_rows))
    if notes_rows:
        sections.append(_table(
            ["Config", "Cases", "Notes", "Recall %", "Precision %", "Quoted %", "Supported %"],
            notes_rows))
    if inc_rows:
        sections.append(_table(
            ["Config", "Cases", "Rebuild s", "Inc s", "Time %", "Rebuild tok", "Inc tok", "Tok %",
             "Rebuild Wh", "Inc Wh", "Energy %"], inc_rows))
    return sections


def _pause_agent_sections(runs: List[Dict], split: Optional[str] = None,
                          task: Optional[str] = None) -> List[str]:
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

    for result in runs:
        cfg_name = result["config"]["name"]
        cfg_items = [
            i for i in result.get("items", [])
            if i.get("task") in target_agents
            and (split is None or i.get("split") == split)
        ]
        if not cfg_items:
            continue
        present_agents = [a for a in target_agents if any(i.get("task") == a for i in cfg_items)]
        per_agent_med_s: List[float] = []
        per_agent_med_wh: List[float] = []

        for agent in present_agents:
            raw_items = [i for i in cfg_items if i.get("task") == agent]
            items = [i for i in raw_items if "error" not in i]
            scored = [i["scores"] for i in items if "scores" in i]
            valid = [s for s in scored if s.get("valid")]
            planted_tot = sum(len(s.get("planted", {})) for s in scored)
            planted_hit = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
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
            anchors = sum(s.get("anchors", 0) for s in valid)
            resolved = sum(s.get("anchorsResolved", 0) for s in valid)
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
            agent_rows.append([
                cfg_name, agent, ", ".join(prompts), str(len(items)),
                f"{len(valid)}/{len(scored)}",
                _fmt((resolved / anchors) * 100 if anchors else None, 0),
                f"{planted_hit}/{planted_tot}",
                str(coherent_fa), str(tech_fa),
                _fmt(med_s, 1), _fmt(med_tok, 0), _fmt(mean_w, 1), _fmt(med_wh, 4),
                _fmt(_mean(judge_scores), 1),
            ])

        if len(present_agents) > 1:
            items = [i for i in cfg_items if "error" not in i]
            scored = [i["scores"] for i in items if "scores" in i]
            valid = [s for s in scored if s.get("valid")]
            planted_tot = sum(len(s.get("planted", {})) for s in scored)
            planted_hit = sum(sum(1 for v in s.get("planted", {}).values() if v) for s in scored)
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
            anchors = sum(s.get("anchors", 0) for s in valid)
            resolved = sum(s.get("anchorsResolved", 0) for s in valid)
            mean_w = _mean((i.get("resources") or {}).get("meanWatts") for i in items)
            judge_scores = [_container_judge_mean(i) for i in items]
            rollup_rows.append([
                cfg_name, str(len(present_agents)), str(len(items)),
                f"{len(valid)}/{len(scored)}",
                _fmt((resolved / anchors) * 100 if anchors else None, 0),
                f"{planted_hit}/{planted_tot}",
                str(coherent_fa), str(tech_fa),
                _fmt(sum(per_agent_med_s) if per_agent_med_s else None, 1),
                _fmt(mean_w, 1),
                _fmt(sum(per_agent_med_wh) if per_agent_med_wh else None, 4),
                _fmt(_mean(judge_scores), 1),
            ])

    sections: List[str] = []
    if agent_rows:
        sections.append(_table(
            ["Config", "Agent", "Prompt", "Cases", "Valid", "Anchored %", "Planted",
             "Coherent FA findings", "Tech NF FA findings", "Med s", "Med tok", "Mean W", "Med Wh", "Judge"],
            agent_rows,
        ))
    if rollup_rows:
        sections.append(_table(
            ["Config", "Agents", "Cases", "Valid", "Anchored %", "Planted",
             "Coherent FA findings", "Tech NF FA findings", "Pause s", "Mean W", "Pause Wh", "Judge"],
            rollup_rows,
        ))
    return sections


def _judge_sections(results: List[Dict], split: Optional[str] = None,
                    task: Optional[str] = None) -> List[str]:
    units = iter_judged_units(results, split=split, task=task)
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


def report(paths: List[Path], split: Optional[str] = None,
           task: Optional[str] = None) -> str:
    runs, pairs, sustained, continuity = [], [], [], []
    for path in sorted(paths):
        result = json.loads(path.read_text(encoding="utf-8"))
        {"run": runs, "pair": pairs, "sustained": sustained,
         "continuity": continuity}.get(result.get("kind"), []).append(result)
    sections = []
    if runs and (task is None or task in BASE_RUN_TASKS):
        summaries = [s for s in (summarize_run(r, split=split, task=task) for r in runs) if s is not None]
        if summaries:
            conv_only = all(not s["hasReview"] for s in summaries)
            if conv_only:
                rows = [
                    [
                        str(s["config"]), str(s["prompt"]), str(s["promptDigest"]),
                        str(s["quant"]), str(s["cases"]), _fmt(s["runnerGb"]),
                        _fmt(s["ttft"]), _fmt(s["tps"]), _fmt(s["tokensPerReply"], 0),
                        _fmt(s["grounded"] * 100 if s["grounded"] is not None else None, 0),
                        _fmt(s["judgeConv"]),
                    ]
                    for s in summaries
                ]
                sections.append(_table(
                    ["Config", "Prompt", "Digest", "Quant", "Cases", "Peak GB", "TTFT s",
                     "Tok/s", "Tok/reply", "Quotes grounded %", "Judge chat"], rows))
            else:
                rows = [
                    [
                        str(s["config"]), str(s["prompt"]), str(s["quant"]),
                        _fmt(s["load"]), _fmt(s["runnerGb"]), _fmt(s["ttft"]),
                        _fmt(s["tps"]), _fmt(s["tokensPerReply"], 0),
                        _fmt(s["scene"], 0), _fmt(s["chapter"], 0), _fmt(s["manuscript"], 0),
                        str(s["valid"]), _fmt(s["anchored"] * 100 if s["anchored"] is not None else None, 0),
                        str(s["planted"]), str(s["falseAlarms"]),
                        _fmt(s["grounded"] * 100 if s["grounded"] is not None else None, 0),
                        _fmt(s["judgeConv"]), _fmt(s["judgeReview"]), _fmt(s["watts"], 0),
                    ]
                    for s in summaries
                ]
                sections.append(_table(
                    ["Config", "Prompt", "Quant", "Load s", "Peak GB", "TTFT s", "Tok/s",
                     "Tok/reply", "Scene s", "Chapter s", "Manuscript s", "Valid", "Anchored %",
                     "Planted", "False alarms", "Quotes grounded %", "Judge chat", "Judge review",
                     "Watts"], rows))
    if runs and (task is None or task == "pause-agents" or task not in BASE_RUN_TASKS):
        sections.extend(_pause_agent_sections(runs, split=split, task=task))
    if pairs and split is None and task is None:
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
    if sustained and split is None and task is None:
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
        sections.extend(_continuity_sections(continuity, split=split))
    if runs or continuity:
        sections.extend(_judge_sections(runs + continuity, split=split, task=task))
    return ("\n\n".join(sections) + "\n") if sections else ""
