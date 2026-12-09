"""Inter-judge agreement and lightweight blind human spot-check calibration."""

from __future__ import annotations

import datetime as dt
import json
import math
import random
import re
import secrets
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from .cases import PAUSE_AGENTS, Case, request_text
from .judge import (CRITERIA, UNKNOWN, item_judges, model_family, parse_dimension_score,
                    render_continuity_output, render_output)
from .prompts import AGENT_META, is_combined_pause_prompt, judge_criteria_for_task
from .runner import raw_output_path


class CalibrationError(Exception):
    """Raised when a calibration sheet, key, or rating file cannot be processed."""


def _average_ranks(values: Sequence[float]) -> List[float]:
    indexed = sorted(enumerate(values), key=lambda pair: pair[1])
    ranks = [0.0] * len(values)
    i = 0
    while i < len(indexed):
        j = i + 1
        while j < len(indexed) and indexed[j][1] == indexed[i][1]:
            j += 1
        avg_rank = (i + 1 + j) / 2.0
        for k in range(i, j):
            ranks[indexed[k][0]] = avg_rank
        i = j
    return ranks


def spearman(xs: Sequence[float], ys: Sequence[float]) -> Optional[float]:
    """Spearman rank correlation with average-rank tie handling; None if constant or <2."""
    if len(xs) != len(ys) or len(xs) < 2:
        return None
    rx = _average_ranks(xs)
    ry = _average_ranks(ys)
    mean_x = sum(rx) / len(rx)
    mean_y = sum(ry) / len(ry)
    dx = [v - mean_x for v in rx]
    dy = [v - mean_y for v in ry]
    denom_x = math.sqrt(sum(v * v for v in dx))
    denom_y = math.sqrt(sum(v * v for v in dy))
    if denom_x == 0.0 or denom_y == 0.0:
        return None
    return sum(a * b for a, b in zip(dx, dy)) / (denom_x * denom_y)


def agreement_stats(pairs: Sequence[Tuple[Any, Any]]) -> Dict[str, Any]:
    """Compute exact/adjacent agreement, MAE, bias (A-B), Spearman rho, and unknown counts."""
    xs: List[float] = []
    ys: List[float] = []
    unknown_a = 0
    unknown_b = 0
    unknown_either = 0
    for a, b in pairs:
        a_unk = a == UNKNOWN
        b_unk = b == UNKNOWN
        if a_unk:
            unknown_a += 1
        if b_unk:
            unknown_b += 1
        if a_unk or b_unk:
            unknown_either += 1
            continue
        if isinstance(a, (int, float)) and not isinstance(a, bool) and isinstance(b, (int, float)) and not isinstance(b, bool):
            xs.append(float(a))
            ys.append(float(b))
    n = len(xs)
    if n == 0:
        return {
            "total": len(pairs),
            "pairs": 0,
            "unknownA": unknown_a,
            "unknownB": unknown_b,
            "unknownEither": unknown_either,
            "exact": None,
            "adjacent": None,
            "mae": None,
            "bias": None,
            "spearman": None,
        }
    diffs = [a - b for a, b in zip(xs, ys)]
    abs_diffs = [abs(d) for d in diffs]
    return {
        "total": len(pairs),
        "pairs": n,
        "unknownA": unknown_a,
        "unknownB": unknown_b,
        "unknownEither": unknown_either,
        "exact": sum(1 for d in abs_diffs if d == 0.0) / n,
        "adjacent": sum(1 for d in abs_diffs if d <= 1.0) / n,
        "mae": sum(abs_diffs) / n,
        "bias": sum(diffs) / n,
        "spearman": spearman(xs, ys),
    }


def _task_matches(item_task: str, filter_task: Optional[str]) -> bool:
    if filter_task is None:
        return True
    if filter_task == "pause-agents":
        return item_task in PAUSE_AGENTS
    return item_task == filter_task


def _item_suite(item: Dict[str, Any], case_suites: Optional[Dict[str, str]] = None) -> Optional[str]:
    declared = item.get("suite")
    if isinstance(declared, str) and declared:
        return declared
    if case_suites is not None:
        return case_suites.get(str(item.get("case") or ""))
    return None


def iter_judged_units(
    results: Sequence[Dict[str, Any]],
    split: Optional[str] = None,
    task: Optional[str] = None,
    suite: Optional[str] = None,
    case_suites: Optional[Dict[str, str]] = None,
) -> List[Dict[str, Any]]:
    """Extract normalized judged units across run and continuity result summaries."""
    units: List[Dict[str, Any]] = []
    for result in results:
        kind = result.get("kind")
        if kind not in ("run", "continuity"):
            continue
        cfg = result.get("config") or {}
        cfg_name = str(cfg.get("name") or "")
        model_meta = cfg.get("model") or {}
        cand_model = str(model_meta.get("name") or "")
        cand_family = model_family(cand_model, str(model_meta.get("family") or ""))
        run_id = str(result.get("id") or "")
        for item in result.get("items", []):
            item_split = item.get("split")
            if split is not None and item_split != split:
                continue
            if suite is not None and _item_suite(item, case_suites) != suite:
                continue
            item_task = str(item.get("task") or ("continuity" if kind == "continuity" else ""))
            if not _task_matches(item_task, task):
                continue
            if kind == "run":
                if "error" in item:
                    continue
                judges = item_judges(item)
                if not judges:
                    continue
                units.append({
                    "runId": run_id,
                    "config": cfg_name,
                    "candidateModel": cand_model,
                    "candidateFamily": cand_family,
                    "case": str(item.get("case") or ""),
                    "task": item_task,
                    "displayTask": item_task,
                    "split": item_split,
                    "mode": None,
                    "judges": judges,
                })
            elif kind == "continuity":
                for mode in ("whole", "chain"):
                    block = item.get(mode)
                    if not isinstance(block, dict) or "error" in block:
                        continue
                    judges = item_judges(block)
                    if not judges:
                        continue
                    units.append({
                        "runId": run_id,
                        "config": cfg_name,
                        "candidateModel": cand_model,
                        "candidateFamily": cand_family,
                        "case": str(item.get("case") or ""),
                        "task": "continuity",
                        "displayTask": f"continuity ({mode})",
                        "split": item_split,
                        "mode": mode,
                        "judges": judges,
                    })
    return units


def inter_judge_agreement(units: Sequence[Dict[str, Any]]) -> Tuple[List[Dict[str, Any]], List[Dict[str, Any]]]:
    """Compute pairwise inter-judge agreement and family self-preference splits.

    Legacy combined-prompt judge records are excluded so agreement compares only
    judges scored under the per-dimension rubrics.
    Returns (agreement_rows, family_bias_rows).
    """
    filtered_units: List[Dict[str, Any]] = []
    for u in units:
        per_dim = {
            jkey: jrec for jkey, jrec in u["judges"].items()
            if jrec.get("mode") != "legacy"
        }
        if len(per_dim) >= 2:
            filtered_units.append({**u, "judges": per_dim})
    all_judges = sorted({j for u in filtered_units for j in u["judges"]})
    if len(all_judges) < 2:
        return [], []
    agreement_rows: List[Dict[str, Any]] = []
    family_rows: List[Dict[str, Any]] = []
    for idx, judge_a in enumerate(all_judges):
        for judge_b in all_judges[idx + 1:]:
            shared = [u for u in filtered_units if judge_a in u["judges"] and judge_b in u["judges"]]
            if not shared:
                continue
            all_pairs: List[Tuple[Any, Any]] = []
            for criterion in CRITERIA:
                crit_pairs = [
                    (u["judges"][judge_a]["scores"][criterion], u["judges"][judge_b]["scores"][criterion])
                    for u in shared
                    if criterion in u["judges"][judge_a]["scores"] and criterion in u["judges"][judge_b]["scores"]
                ]
                if not crit_pairs:
                    continue
                stats = agreement_stats(crit_pairs)
                agreement_rows.append({"judgeA": judge_a, "judgeB": judge_b, "dimension": criterion, **stats})
                all_pairs.extend(crit_pairs)
            if all_pairs:
                agreement_rows.append({"judgeA": judge_a, "judgeB": judge_b, "dimension": "all", **agreement_stats(all_pairs)})

            # Surface potential family self-preference when either judge matches some candidates' family.
            fam_buckets: Dict[str, List[Tuple[Any, Any]]] = {}
            for u in shared:
                fa = u["judges"][judge_a]["family"]
                fb = u["judges"][judge_b]["family"]
                cf = u["candidateFamily"]
                known_cf = cf not in ("", "unknown")
                same_a = known_cf and fa == cf
                same_b = known_cf and fb == cf
                if same_a and same_b:
                    bucket = f"same as both ({cf})"
                elif same_a:
                    bucket = f"same as {judge_a} ({cf})"
                elif same_b:
                    bucket = f"same as {judge_b} ({cf})"
                else:
                    bucket = "cross-family"
                for criterion in CRITERIA:
                    sa = u["judges"][judge_a]["scores"].get(criterion)
                    sb = u["judges"][judge_b]["scores"].get(criterion)
                    if sa is not None and sb is not None:
                        fam_buckets.setdefault(bucket, []).append((sa, sb))
            if any(b != "cross-family" for b in fam_buckets):
                for bucket in sorted(fam_buckets):
                    stats = agreement_stats(fam_buckets[bucket])
                    family_rows.append({
                        "judgeA": judge_a,
                        "judgeB": judge_b,
                        "relation": bucket,
                        **stats,
                    })
    return agreement_rows, family_rows


def _fmt_pct(value: Optional[float]) -> str:
    return "n/a" if value is None else f"{value * 100:.0f}%"


def _fmt_num(value: Optional[float], places: int = 2, signed: bool = False) -> str:
    if value is None:
        return "n/a"
    return f"{value:+.{places}f}" if signed else f"{value:.{places}f}"


def _table(header: List[str], rows: List[List[str]]) -> str:
    widths = [max(len(header[i]), *(len(r[i]) for r in rows)) if rows else len(header[i])
              for i in range(len(header))]
    line = lambda cells: "| " + " | ".join(c.ljust(w) for c, w in zip(cells, widths)) + " |"  # noqa: E731
    return "\n".join([line(header), "|" + "|".join("-" * (w + 2) for w in widths) + "|",
                      *(line(r) for r in rows)])


def _collect_candidates(
    result_paths: Sequence[Path],
    cases: Dict[str, Case],
    raw_dir: Path,
    split: Optional[str] = None,
    task: Optional[str] = None,
) -> List[Dict[str, Any]]:
    candidates: List[Dict[str, Any]] = []
    for path in sorted(result_paths):
        result = json.loads(path.read_text(encoding="utf-8"))
        kind = result.get("kind")
        if kind not in ("run", "continuity"):
            continue
        cfg = result.get("config") or {}
        cfg_name = str(cfg.get("name") or "")
        model_meta = cfg.get("model") or {}
        cand_model = str(model_meta.get("name") or "")
        cand_family = model_family(cand_model, str(model_meta.get("family") or ""))
        run_id = str(result.get("id") or "")
        trials = int(result.get("trials") or 1)
        for item in result.get("items", []):
            case = cases.get(item.get("case"))
            if case is None:
                continue
            if split is not None and item.get("split") != split:
                continue
            if not _task_matches(case.task, task):
                continue
            trial = item.get("trial")
            raw_path = raw_output_path(raw_dir, run_id, case.id, trial=trial, trials=trials)
            if not raw_path.exists():
                continue
            raw_data = json.loads(raw_path.read_text(encoding="utf-8"))
            if kind == "run":
                if "error" in item or "text" not in raw_data:
                    continue
                combined = is_combined_pause_prompt(item.get("prompt"))
                rendered = render_output(case, raw_data["text"], combined=combined)
                candidates.append({
                    "resultPath": str(path.resolve()),
                    "runId": run_id,
                    "kind": kind,
                    "config": cfg_name,
                    "model": cand_model,
                    "family": cand_family,
                    "case": case.id,
                    "trial": trial,
                    "task": case.task,
                    "split": case.split,
                    "mode": None,
                    "outputDigest": item.get("outputDigest") or "",
                    "rendered": rendered,
                    "judges": item_judges(item),
                })
            elif kind == "continuity":
                for mode in ("whole", "chain"):
                    block = item.get(mode)
                    if not isinstance(block, dict) or "error" in block:
                        continue
                    rendered = render_continuity_output(case, raw_data, mode)
                    if rendered is None:
                        continue
                    candidates.append({
                        "resultPath": str(path.resolve()),
                        "runId": run_id,
                        "kind": kind,
                        "config": cfg_name,
                        "model": cand_model,
                        "family": cand_family,
                        "case": case.id,
                        "trial": trial,
                        "task": "continuity",
                        "split": case.split,
                        "mode": mode,
                        "outputDigest": block.get("outputDigest") or "",
                        "rendered": rendered,
                        "judges": item_judges(block),
                    })
    return candidates


def _stratified_sample(
    candidates: List[Dict[str, Any]],
    sample_size: int,
    seed: int,
) -> List[Dict[str, Any]]:
    """Pick a small balanced sample across tasks and cases, preferring multi-model pairs."""
    if sample_size <= 0:
        raise CalibrationError("--sample must be at least 1")
    if len(candidates) <= sample_size:
        chosen = list(candidates)
        random.Random(seed).shuffle(chosen)
        return chosen
    rng = random.Random(seed)
    by_task: Dict[str, List[Dict[str, Any]]] = {}
    for cand in candidates:
        by_task.setdefault(cand["task"], []).append(cand)
    # Within each task, group by case and prefer cases that appear across multiple configs/modes
    # so the human sees comparable blind outputs side by side.
    queues: Dict[str, List[Dict[str, Any]]] = {}
    for task_name in sorted(by_task):
        by_case: Dict[str, List[Dict[str, Any]]] = {}
        for cand in by_task[task_name]:
            by_case.setdefault(cand["case"], []).append(cand)
        case_ids = sorted(by_case)
        rng.shuffle(case_ids)
        case_ids.sort(key=lambda cid: -len(by_case[cid]))
        ordered: List[Dict[str, Any]] = []
        for cid in case_ids:
            group = list(by_case[cid])
            rng.shuffle(group)
            ordered.extend(group[:2])
        for cid in case_ids:
            group = list(by_case[cid])
            rng.shuffle(group)
            for item in group:
                if item not in ordered:
                    ordered.append(item)
        queues[task_name] = ordered
    chosen = []
    task_names = sorted(queues)
    while len(chosen) < sample_size and any(queues.values()):
        for task_name in task_names:
            if len(chosen) >= sample_size:
                break
            if queues[task_name]:
                chosen.append(queues[task_name].pop(0))
    rng.shuffle(chosen)
    return chosen


def export_spot_check(
    result_paths: Sequence[Path],
    cases: Dict[str, Case],
    raw_dir: Path,
    out_dir: Path,
    sample_size: int = 8,
    seed: int = 66,
    split: Optional[str] = None,
    task: Optional[str] = None,
    name: Optional[str] = None,
) -> Tuple[Path, Path]:
    """Export a blind Markdown spot-check sheet and local key under .local/evals/calibration/."""
    candidates = _collect_candidates(result_paths, cases, raw_dir, split=split, task=task)
    if not candidates:
        raise CalibrationError(
            "no scorable outputs with local raw files match the requested results and filters"
        )
    sampled = _stratified_sample(candidates, sample_size=sample_size, seed=seed)
    out_dir.mkdir(parents=True, exist_ok=True)
    stamp = dt.datetime.now().strftime("%Y-%m-%d")
    slug = name or f"{stamp}-spotcheck-{secrets.token_hex(2)}"
    blind_path = out_dir / f"{slug}-blind.md"
    key_path = out_dir / f"{slug}-key.json"

    md_lines: List[str] = [
        f"# Blind calibration spot-check ({slug})",
        "",
        "Model, prompt, and pipeline names are hidden. Rate each item from 1 to 5 on",
        "each listed criterion, or write `unknown` if the context is insufficient to",
        "verify that criterion. Leave blank to skip a criterion.",
        "",
        "Scale quick guide:",
        "* 5: standout / zero issues",
        "* 4: strong / minor flaw only",
        "* 3: mixed or competent",
        "* 2: weak / mostly unhelpful or noisy",
        "* 1: poor / unhelpful, misread, or mostly false alarms",
        "* unknown: cannot verify from the provided text",
        "",
    ]
    key_items: List[Dict[str, Any]] = []
    for index, entry in enumerate(sampled, 1):
        blind_id = f"S{index:02d}"
        case = cases[entry["case"]]
        criteria = judge_criteria_for_task(entry["task"])
        md_lines.append(f"## {blind_id} ({entry['task']})")
        md_lines.append("")
        md_lines.append(f"Case: `{case.id}` ({case.length}, {case.domain})")
        if case.task in AGENT_META:
            meta = AGENT_META[case.task]
            md_lines.append(f"Agent: {meta['name']} ({meta['focus']})")
        if case.request:
            md_lines.append(f"Question: {request_text(case.request)}")
        if case.selection:
            md_lines.append("")
            md_lines.append("Selection:")
            _append_fenced(md_lines, case.selection.strip())
        if case.changed_paragraph:
            md_lines.append("")
            md_lines.append("Changed paragraph:")
            _append_fenced(md_lines, case.changed_paragraph.strip())
        md_lines.append("")
        for doc in case.documents:
            md_lines.append(f"### Document: {doc.title} (`{doc.id}`)")
            md_lines.append("")
            md_lines.append(doc.text.strip())
            md_lines.append("")
        md_lines.append("### Model output")
        md_lines.append("")
        _append_fenced(md_lines, entry["rendered"].strip() or "(empty)")
        md_lines.append("")
        md_lines.append("### Your ratings (1-5 or unknown)")
        for criterion in criteria:
            md_lines.append(f"- {criterion}: ")
        md_lines.append("- note: ")
        md_lines.append("")

        key_item: Dict[str, Any] = {
            "blindId": blind_id,
            "resultPath": entry["resultPath"],
            "runId": entry["runId"],
            "kind": entry["kind"],
            "config": entry["config"],
            "model": entry["model"],
            "family": entry["family"],
            "case": entry["case"],
            "task": entry["task"],
            "split": entry["split"],
            "mode": entry["mode"],
            "outputDigest": entry["outputDigest"],
            "criteria": list(criteria),
            "judges": entry["judges"],
        }
        if entry.get("trial") is not None:
            key_item["trial"] = entry["trial"]
        key_items.append(key_item)

    blind_path.write_text("\n".join(md_lines) + "\n", encoding="utf-8")
    key_payload = {
        "id": slug,
        "created": dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
        "seed": seed,
        "sampleSize": len(key_items),
        "items": key_items,
    }
    key_path.write_text(json.dumps(key_payload, indent=2) + "\n", encoding="utf-8")
    return blind_path, key_path


_BACKTICK_RUN_RE = re.compile(r"`+")
_HEADING_RE = re.compile(r"^##\s+(S\d+)\b")
_ANY_HEADING_RE = re.compile(r"^#{1,6}\s+")
_RATINGS_HEADING_RE = re.compile(r"^###\s+your ratings\b", re.IGNORECASE)
_FENCE_OPEN_RE = re.compile(r"^\s{0,3}(`{3,}|~{3,})")
_RATING_LINE_RE = re.compile(r"^\s*[-*]\s*([a-zA-Z0-9_-]+)\s*:\s*(.*)$")


def _fence_for(content: str) -> str:
    longest = max((len(m.group(0)) for m in _BACKTICK_RUN_RE.finditer(content)), default=0)
    return "`" * max(3, longest + 1)


def _append_fenced(lines: List[str], content: str, info: str = "text") -> None:
    fence = _fence_for(content)
    lines.append(f"{fence}{info}")
    lines.append(content)
    lines.append(fence)


def parse_ratings_file(path: Path) -> Dict[str, Dict[str, Any]]:
    """Parse human spot-check ratings from either a filled blind Markdown sheet or a JSON file."""
    if not path.exists():
        raise CalibrationError(f"ratings file not found: {path}")
    text = path.read_text(encoding="utf-8")
    if path.suffix.lower() == ".json":
        try:
            data = json.loads(text)
        except json.JSONDecodeError as err:
            raise CalibrationError(f"{path}: invalid JSON: {err}") from None
        raw_map = data.get("ratings", data) if isinstance(data, dict) else None
        if not isinstance(raw_map, dict):
            raise CalibrationError(f"{path}: expected a JSON object mapping blind IDs to ratings")
        parsed: Dict[str, Dict[str, Any]] = {}
        for blind_id, fields in raw_map.items():
            if not isinstance(fields, dict):
                continue
            scores: Dict[str, Any] = {}
            for criterion in CRITERIA:
                if criterion in fields and fields[criterion] not in (None, ""):
                    try:
                        scores[criterion] = parse_dimension_score(fields[criterion])
                    except ValueError as err:
                        raise CalibrationError(f"{path}: {blind_id}.{criterion}: {err}") from None
            entry: Dict[str, Any] = {"scores": scores}
            if fields.get("note"):
                entry["note"] = str(fields["note"]).strip()
            if scores or entry.get("note"):
                parsed[str(blind_id)] = entry
        return parsed

    parsed = {}
    current_id: Optional[str] = None
    in_ratings = False
    fence_char: Optional[str] = None
    fence_len = 0
    for lineno, line in enumerate(text.splitlines(), 1):
        if fence_char is not None:
            stripped = line.lstrip(" ")
            leading_spaces = len(line) - len(stripped)
            if leading_spaces <= 3 and stripped.startswith(fence_char * fence_len):
                rest = stripped.lstrip(fence_char)
                if not rest.strip():
                    fence_char = None
                    fence_len = 0
            continue
        fence_open = _FENCE_OPEN_RE.match(line)
        if fence_open:
            marker = fence_open.group(1)
            info = line[fence_open.end():]
            if marker[0] == "~" or "`" not in info:
                fence_char = marker[0]
                fence_len = len(marker)
                continue
        heading = _HEADING_RE.match(line)
        if heading:
            current_id = heading.group(1)
            in_ratings = False
            parsed.setdefault(current_id, {"scores": {}})
            continue
        if current_id is None:
            continue
        if _RATINGS_HEADING_RE.match(line):
            in_ratings = True
            continue
        if _ANY_HEADING_RE.match(line):
            in_ratings = False
            continue
        if not in_ratings:
            continue
        match = _RATING_LINE_RE.match(line)
        if not match:
            continue
        field_name = match.group(1).strip().lower()
        raw_val = match.group(2).strip()
        if not raw_val:
            continue
        if field_name == "note":
            parsed[current_id]["note"] = raw_val
        elif field_name in CRITERIA:
            try:
                parsed[current_id]["scores"][field_name] = parse_dimension_score(raw_val)
            except ValueError as err:
                raise CalibrationError(f"{path}:{lineno}: {current_id}.{field_name}: {err}") from None
    return {k: v for k, v in parsed.items() if v.get("scores")}


def _resolve_key_path(ratings_path: Path, explicit_key: Optional[Path]) -> Path:
    if explicit_key is not None:
        if not explicit_key.exists():
            raise CalibrationError(f"key file not found: {explicit_key}")
        return explicit_key
    name = ratings_path.name
    for suffix in ("-blind.md", "-ratings.json", ".md", ".json"):
        if name.endswith(suffix):
            candidate = ratings_path.with_name(name[:-len(suffix)] + "-key.json")
            if candidate.exists():
                return candidate
    raise CalibrationError(
        f"could not find companion *-key.json for {ratings_path}; pass --key PATH"
    )


def _refresh_item_judges(entry: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    """Reload current judge scores from the referenced result file when still available."""
    result_path = Path(entry.get("resultPath") or "")
    if result_path.exists():
        try:
            result = json.loads(result_path.read_text(encoding="utf-8"))
            for item in result.get("items", []):
                if item.get("case") != entry.get("case"):
                    continue
                if entry.get("trial") is not None and item.get("trial") != entry.get("trial"):
                    continue
                if entry.get("kind") == "continuity" and entry.get("mode"):
                    block = item.get(entry["mode"])
                    if isinstance(block, dict):
                        refreshed = item_judges(block)
                        if refreshed:
                            return refreshed
                else:
                    refreshed = item_judges(item)
                    if refreshed:
                        return refreshed
        except (OSError, json.JSONDecodeError):
            pass
    return entry.get("judges") or {}


def score_spot_check(
    ratings_path: Path,
    key_path: Optional[Path] = None,
    json_out: Optional[Path] = None,
) -> str:
    """Compare human spot-check ratings against all available LLM judges and render Markdown."""
    resolved_key = _resolve_key_path(ratings_path, key_path)
    key_data = json.loads(resolved_key.read_text(encoding="utf-8"))
    human_ratings = parse_ratings_file(ratings_path)
    if not human_ratings:
        raise CalibrationError(f"{ratings_path}: no human ratings found")

    items = key_data.get("items") or []
    resolved_items: List[Dict[str, Any]] = []
    judge_names: List[str] = []
    for entry in items:
        blind_id = entry["blindId"]
        if blind_id not in human_ratings:
            continue
        judges = _refresh_item_judges(entry)
        for jname in judges:
            if jname not in judge_names:
                judge_names.append(jname)
        resolved_items.append({
            **entry,
            "human": human_ratings[blind_id]["scores"],
            "note": human_ratings[blind_id].get("note", ""),
            "judges": judges,
        })
    if not resolved_items:
        raise CalibrationError("none of the rated blind IDs matched the key file")
    judge_names.sort()
    judge_labels: Dict[str, str] = {}
    for jname in judge_names:
        modes = {
            item["judges"][jname].get("mode") or "per-dimension"
            for item in resolved_items
            if jname in item["judges"]
        }
        judge_labels[jname] = f"{jname} (legacy)" if modes == {"legacy"} else jname

    sections: List[str] = []
    summary_json: Dict[str, Any] = {
        "id": key_data.get("id", ""),
        "ratedItems": len(resolved_items),
        "judges": {},
        "disagreements": [],
    }

    if judge_names:
        agg_rows: List[List[str]] = []
        for jname in judge_names:
            jlabel = judge_labels[jname]
            j_summary: Dict[str, Any] = {}
            all_pairs: List[Tuple[Any, Any]] = []
            for criterion in CRITERIA:
                pairs = []
                for item in resolved_items:
                    if criterion not in item["human"]:
                        continue
                    jrec = item["judges"].get(jname)
                    if not jrec or criterion not in jrec["scores"]:
                        continue
                    # Pairs are (judge, human) so bias = judge - human.
                    pairs.append((jrec["scores"][criterion], item["human"][criterion]))
                if not pairs:
                    continue
                stats = agreement_stats(pairs)
                j_summary[criterion] = stats
                all_pairs.extend(pairs)
                agg_rows.append([
                    jlabel, criterion, str(stats["pairs"]),
                    str(stats["unknownB"]), str(stats["unknownA"]),
                    _fmt_pct(stats["exact"]), _fmt_pct(stats["adjacent"]),
                    _fmt_num(stats["spearman"]), _fmt_num(stats["mae"]),
                    _fmt_num(stats["bias"], signed=True),
                ])
            if all_pairs:
                stats = agreement_stats(all_pairs)
                j_summary["all"] = stats
                agg_rows.append([
                    jlabel, "all", str(stats["pairs"]),
                    str(stats["unknownB"]), str(stats["unknownA"]),
                    _fmt_pct(stats["exact"]), _fmt_pct(stats["adjacent"]),
                    _fmt_num(stats["spearman"]), _fmt_num(stats["mae"]),
                    _fmt_num(stats["bias"], signed=True),
                ])
            summary_json["judges"][jname] = j_summary
        if agg_rows:
            sections.append("### Human vs. judge agreement\n\n" + _table(
                ["Judge", "Dimension", "Pairs", "Human unk", "Judge unk",
                 "Exact %", "Adj (+/-1) %", "Spearman", "MAE", "Bias (J-H)"],
                agg_rows,
            ))

    # Per-config comparison highlighting usefulness, coverage, and restraint alignment.
    by_cfg_task: Dict[Tuple[str, str], List[Dict[str, Any]]] = {}
    for item in resolved_items:
        label = f"{item['task']} ({item['mode']})" if item.get("mode") else item["task"]
        by_cfg_task.setdefault((item["config"], label), []).append(item)

    def _dim_mean(vals: List[Any]) -> Optional[float]:
        nums = [v for v in vals if isinstance(v, int) and not isinstance(v, bool)]
        return (sum(nums) / len(nums)) if nums else None

    cmp_rows: List[List[str]] = []
    for (cfg_name, task_label), group in sorted(by_cfg_task.items()):
        h_use = _dim_mean([g["human"].get("usefulness") for g in group])
        h_cov = _dim_mean([g["human"].get("coverage") for g in group])
        h_res = _dim_mean([g["human"].get("restraint") for g in group])
        if not judge_names:
            cmp_rows.append([
                cfg_name, task_label, str(len(group)), "human-only",
                _fmt_num(h_use, 1), "n/a",
                _fmt_num(h_cov, 1), "n/a",
                _fmt_num(h_res, 1), "n/a",
            ])
            continue
        for jname in judge_names:
            j_use = _dim_mean([g["judges"].get(jname, {}).get("scores", {}).get("usefulness") for g in group])
            j_cov = _dim_mean([g["judges"].get(jname, {}).get("scores", {}).get("coverage") for g in group])
            j_res = _dim_mean([g["judges"].get(jname, {}).get("scores", {}).get("restraint") for g in group])
            cmp_rows.append([
                cfg_name, task_label, str(len(group)), judge_labels[jname],
                _fmt_num(h_use, 1), _fmt_num(j_use, 1),
                _fmt_num(h_cov, 1), _fmt_num(j_cov, 1),
                _fmt_num(h_res, 1), _fmt_num(j_res, 1),
            ])
    if cmp_rows:
        sections.append("### Config alignment (usefulness, coverage, restraint)\n\n" + _table(
            ["Config", "Task", "Items", "Judge",
             "Human use", "Judge use", "Human cov", "Judge cov", "Human res", "Judge res"],
            cmp_rows,
        ))

    # Surface largest disagreements (|judge - human| >= 2 or unknown mismatch).
    dis_rows: List[List[str]] = []
    for item in resolved_items:
        for jname in judge_names:
            jrec = item["judges"].get(jname)
            if not jrec:
                continue
            for criterion in CRITERIA:
                if criterion not in item["human"] or criterion not in jrec["scores"]:
                    continue
                h_val = item["human"][criterion]
                j_val = jrec["scores"][criterion]
                if (h_val == UNKNOWN) != (j_val == UNKNOWN):
                    delta_str = "unk-mismatch"
                elif isinstance(h_val, int) and isinstance(j_val, int) and abs(j_val - h_val) >= 2:
                    delta_str = f"{j_val - h_val:+d}"
                else:
                    continue
                rec = {
                    "blindId": item["blindId"],
                    "config": item["config"],
                    "case": item["case"],
                    "judge": jname,
                    "dimension": criterion,
                    "human": h_val,
                    "judgeScore": j_val,
                    "delta": delta_str,
                }
                summary_json["disagreements"].append(rec)
                dis_rows.append([
                    item["blindId"], item["config"], item["case"], judge_labels[jname],
                    criterion, str(h_val), str(j_val), delta_str,
                ])
    if dis_rows:
        sections.append("### Notable disagreements (|delta| >= 2 or unknown mismatch)\n\n" + _table(
            ["Blind ID", "Config", "Case", "Judge", "Dimension", "Human", "Judge score", "Delta"],
            dis_rows,
        ))

    if json_out is not None:
        json_out.parent.mkdir(parents=True, exist_ok=True)
        json_out.write_text(json.dumps(summary_json, indent=2) + "\n", encoding="utf-8")

    return "\n\n".join(sections) + "\n"
