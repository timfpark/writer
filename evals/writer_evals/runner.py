"""Run a configuration over cases and write a committed result summary.

Raw model output goes to the ignored raw folder; the summary keeps only
measurements, scores, and digests, so it stays small and reviewable.
"""

from __future__ import annotations

import copy
import datetime as dt
import hashlib
import json
import secrets
import subprocess
import threading
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

from . import monitor
from .cases import PAUSE_AGENTS, Case, Document, contains, tree_digest
from .prompts import (CONTINUITY_SCHEMA, PAUSE_COMBINED_SCHEMA, REVIEW_SCHEMA, STORY_NOTES_SCHEMA,
                      TIMELINE_SCHEMA, Template, agent_schema, case_values, chapter_values,
                      continuity_values, is_combined_pause_prompt, render_story_notes,
                      render_timeline)
from .scoring import (apply_review_pass, deduplicate_findings, merge_story_notes, merge_timeline,
                      parse_findings, parse_story_notes, parse_timeline, score_conversation,
                      score_findings_list, score_review, score_story_notes, score_timeline,
                      summarize_case_trials)

SCHEMA_VERSION = 1
CONTEXTS = (8192, 16384, 32768, 65536, 131072)
TOKENS_PER_WORD = 1.5
PROMPT_OVERHEAD = 1500
CONFIG_TASKS = ("conversation", "review", "story-notes", "timeline", "continuity") + PAUSE_AGENTS


class ConfigError(Exception):
    pass


@dataclass
class Config:
    name: str
    runtime: str
    model: str
    hypothesis: str = ""
    options: Dict[str, Any] = field(default_factory=dict)
    tasks: Dict[str, Dict[str, Any]] = field(default_factory=dict)
    seed_step: int = 1
    seed_offsets: Optional[List[int]] = None

    def task(self, task: str) -> Dict[str, Any]:
        """The prompt, think setting, and options for one task, defaults merged under overrides."""
        settings = copy.deepcopy(self.tasks.get(task, {}))
        settings.setdefault("prompt", task)
        options = dict(self.options)
        options.update(settings.get("options", {}))
        settings["options"] = options
        return settings

    def with_prompts(self, overrides: Dict[str, str], think_override: Any = None) -> "Config":
        """Return a copy of this configuration with prompt and optional think overrides applied."""
        if not overrides and think_override is None:
            return self
        tasks = copy.deepcopy(self.tasks)
        for task_name, prompt_name in overrides.items():
            tasks.setdefault(task_name, {})["prompt"] = prompt_name
        if think_override is not None:
            for task_name in CONFIG_TASKS:
                tasks.setdefault(task_name, {})["think"] = think_override
        return Config(
            name=self.name, runtime=self.runtime, model=self.model,
            hypothesis=self.hypothesis, options=copy.deepcopy(self.options), tasks=tasks,
            seed_step=self.seed_step,
            seed_offsets=list(self.seed_offsets) if self.seed_offsets is not None else None,
        )


def prompt_for(config: Config, task: str, templates: Dict[str, Template]) -> Template:
    """Resolve the prompt template a configuration names for one task."""
    name = config.task(task).get("prompt") or task
    if not isinstance(name, str) or name not in templates:
        available = ", ".join(sorted(templates))
        raise ConfigError(
            f"config '{config.name}' names unknown {task} prompt {name!r}; available: {available}"
        )
    return templates[name]


def validate_config_prompts(configs: Dict[str, Config], templates: Dict[str, Template]) -> None:
    """Verify every configuration names existing prompt templates for every task."""
    for config in configs.values():
        for task in CONFIG_TASKS:
            prompt_for(config, task, templates)


def _merge(base: Dict[str, Any], over: Dict[str, Any]) -> Dict[str, Any]:
    merged = copy.deepcopy(base)
    for key, value in over.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = _merge(merged[key], value)
        else:
            merged[key] = copy.deepcopy(value)
    return merged


def load_configs(path: Path) -> Dict[str, Config]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        raise ConfigError(f"{path}: {err}") from None
    defaults = data.get("defaults", {})
    configs: Dict[str, Config] = {}
    for raw in data.get("configs", []):
        merged = _merge(defaults, raw)
        name = merged.get("name")
        if not name or name in configs:
            raise ConfigError(f"{path}: each config needs a unique 'name' (got {name!r})")
        if not merged.get("model") or merged.get("runtime") not in ("ollama", "service", "proxy", "fake"):
            raise ConfigError(f"{path}: config '{name}' needs a 'model' and runtime 'ollama', 'service', or 'proxy'")
        raw_step = merged.get("seedStep", 1)
        if not isinstance(raw_step, int) or isinstance(raw_step, bool) or raw_step < 1:
            raise ConfigError(f"{path}: config '{name}' seedStep must be an integer >= 1")
        raw_offsets = merged.get("seedOffsets")
        seed_offsets: Optional[List[int]] = None
        if raw_offsets is not None:
            if (not isinstance(raw_offsets, list) or not raw_offsets
                    or any(not isinstance(v, int) or isinstance(v, bool) for v in raw_offsets)):
                raise ConfigError(f"{path}: config '{name}' seedOffsets must be a non-empty list of integers")
            if len(set(raw_offsets)) != len(raw_offsets):
                raise ConfigError(f"{path}: config '{name}' seedOffsets must contain distinct integers")
            seed_offsets = list(raw_offsets)
        configs[name] = Config(
            name=name, runtime=merged["runtime"], model=merged["model"],
            hypothesis=merged.get("hypothesis", ""), options=merged.get("options", {}),
            tasks={t: merged.get(t, {}) for t in CONFIG_TASKS},
            seed_step=raw_step, seed_offsets=seed_offsets,
        )
    return configs


def resolve_seed_offsets(
    trials: int,
    seed_step: int = 1,
    seed_offsets: Optional[List[int]] = None,
) -> List[int]:
    """Compute per-trial integer seed offsets for a run of `trials` repetitions."""
    if not isinstance(trials, int) or isinstance(trials, bool) or trials < 1:
        raise ConfigError("--trials must be an integer >= 1")
    if seed_offsets is not None:
        if len(seed_offsets) < trials:
            raise ConfigError(
                f"--seed-offsets needs at least {trials} values (got {len(seed_offsets)})"
            )
        selected = [int(v) for v in seed_offsets[:trials]]
        if len(set(selected)) != len(selected):
            raise ConfigError("--seed-offsets must contain distinct values for the requested trials")
        return selected
    if not isinstance(seed_step, int) or isinstance(seed_step, bool) or seed_step < 1:
        raise ConfigError("--seed-step must be an integer >= 1")
    return [i * seed_step for i in range(trials)]


def _apply_seed_offset(options: Dict[str, Any], seed_offset: int, multi_trial: bool) -> Optional[int]:
    base_seed = options.get("seed")
    if isinstance(base_seed, int) and not isinstance(base_seed, bool):
        seed = base_seed + seed_offset
        if seed < 0:
            raise ConfigError(f"trial seed must be >= 0 (got {seed} from base seed {base_seed} + offset {seed_offset})")
        options["seed"] = seed
        return seed
    if multi_trial or seed_offset != 0:
        if seed_offset < 0:
            raise ConfigError(f"trial seed must be >= 0 (got {seed_offset})")
        options["seed"] = seed_offset
        return seed_offset
    return None


def _validate_trial_seeds(config: Config, tasks: List[str], offsets: List[int], multi_trial: bool) -> None:
    for task in tasks:
        base_options = config.task(task)["options"]
        for offset in offsets:
            _apply_seed_offset(dict(base_options), offset, multi_trial=multi_trial)


def raw_output_path(
    raw_dir: Path,
    run_id: str,
    case_id: str,
    trial: Optional[int] = None,
    trials: int = 1,
) -> Path:
    """Return the raw output file path, isolating multi-trial outputs per trial."""
    if trials > 1 and trial is not None:
        return raw_dir / run_id / f"trial-{trial}" / f"{case_id}.json"
    return raw_dir / run_id / f"{case_id}.json"


def raw_judge_path(
    raw_dir: Path,
    run_id: str,
    case_id: str,
    trial: Optional[int] = None,
    trials: int = 1,
    judge_name: Optional[str] = None,
) -> Path:
    """Return the raw judge verdict file path alongside its corresponding raw output."""
    suffix = f".judge.{judge_name}.json" if judge_name else ".judge.json"
    if trials > 1 and trial is not None:
        return raw_dir / run_id / f"trial-{trial}" / f"{case_id}{suffix}"
    return raw_dir / run_id / f"{case_id}{suffix}"


def resolve_think(requested: Any, info: Any) -> Any:
    """Map 'lowest' and 'highest' onto the levels the model offers; None omits the setting.

    A named level is preferred over False for 'lowest', because some models
    still reason with thinking off but hide it, which only delays the reply.
    """
    levels = list(getattr(info, "thinking", []) or [])
    if requested not in ("lowest", "highest"):
        return requested if levels or requested is None else None
    if not levels:
        return None
    named = [v for v in levels if isinstance(v, str)]
    if requested == "lowest":
        return named[0] if named else False
    return "high" if "high" in named else (named[-1] if named else True)


def context_for_words(words: int, num_predict: int, limit: Optional[int] = None) -> int:
    needed = int(words * TOKENS_PER_WORD) + PROMPT_OVERHEAD + num_predict
    for size in CONTEXTS:
        if size >= needed and (limit is None or size <= limit):
            return size
    return limit or CONTEXTS[-1]


def context_for(case: Case, num_predict: int, limit: Optional[int] = None) -> int:
    return context_for_words(case.words, num_predict, limit)


def git_commit(root: Path) -> str:
    try:
        head = subprocess.run(["git", "rev-parse", "--short=12", "HEAD"], cwd=root,
                              capture_output=True, text=True, check=True).stdout.strip()
        dirty = subprocess.run(["git", "status", "--porcelain", "--", "evals", ":!evals/results"], cwd=root,
                               capture_output=True, text=True, check=True).stdout.strip()
        return head + ("-dirty" if dirty else "")
    except (OSError, subprocess.CalledProcessError):
        return ""


def now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def _load_proxy_pricing(repo_root: Path, alias: str) -> Optional[Dict[str, Any]]:
    """Read published deployment pricing metadata from proxy/config.yaml (JSON subset) if present."""
    config_path = repo_root / "proxy" / "config.yaml"
    if not config_path.is_file():
        return None
    try:
        data = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    for entry in data.get("model_list") or []:
        if not isinstance(entry, dict) or entry.get("model_name") != alias:
            continue
        info = entry.get("model_info")
        if not isinstance(info, dict):
            return None
        inp = info.get("input_cost_per_token")
        out = info.get("output_cost_per_token")
        if not isinstance(inp, (int, float)) or not isinstance(out, (int, float)):
            return None
        return {
            "currency": "USD",
            "inputCostPerToken": float(inp),
            "outputCostPerToken": float(out),
            "pricingDate": str(info.get("pricing_date") or ""),
            "pricingSource": str(info.get("pricing_source") or ""),
            "provider": str(info.get("provider") or ""),
            "tier": str(info.get("writer_tier") or ""),
            "deployment": str(info.get("deployment") or ""),
            "modelVersion": str(info.get("model_version") or ""),
            "region": str(info.get("region") or ""),
            "sku": str(info.get("sku") or ""),
        }
    return None


def _round(value: Optional[float], places: int = 2) -> Optional[float]:
    return round(value, places) if isinstance(value, (int, float)) else None


@dataclass
class Environment:
    """Everything a run needs besides the configuration and cases."""

    runtime: Any
    templates: Dict[str, Template]
    cases_digest: str
    results_dir: Path
    raw_dir: Path
    repo_root: Path
    sampler: Callable[[], Any] = monitor.Sampler
    machine: Callable[[], Dict] = monitor.machine
    log: Callable[[str], None] = print


def _header(env: Environment, kind: str, slug: str) -> Dict[str, Any]:
    stamp = dt.datetime.now().strftime("%Y-%m-%d")
    return {
        "schema": SCHEMA_VERSION,
        "kind": kind,
        "id": f"{stamp}-{slug}-{secrets.token_hex(2)}",
        "started": now_iso(),
        "machine": env.machine(),
        "runtime": {"name": env.runtime.name, "version": env.runtime.version()},
        "harness": {"commit": git_commit(env.repo_root),
                    "digest": tree_digest(Path(__file__).resolve().parent)},
        "cases": {"digest": env.cases_digest},
        "prompts": {name: t.digest for name, t in sorted(env.templates.items())},
    }


def _task_summary(config: Config, task: str, templates: Dict[str, Template]) -> Dict[str, Any]:
    template = prompt_for(config, task, templates)
    settings = config.task(task)
    settings["prompt"] = template.name
    settings["promptDigest"] = template.digest
    return settings


def _messages(env: Environment, config: Config, case: Case) -> List[dict]:
    return prompt_for(config, case.task, env.templates).render(case_values(case))


def _parse_prompt_version(
    version: Optional[str], digest: Optional[str]
) -> Tuple[Optional[str], Optional[str]]:
    short_digest = digest[:12] if digest else None
    if version:
        if "@" in version:
            name, parsed_digest = version.split("@", 1)
            return name or None, parsed_digest or short_digest
        return version, short_digest
    return None, short_digest


def _generate_timeline(env: Environment, config: Config, case: Case, info: Any,
                       run_id: str, trial: Optional[int] = None, trials: int = 1,
                       seed_offset: int = 0) -> Dict[str, Any]:
    """Extract per-chapter timeline slices, merge deterministically, and score."""
    template = prompt_for(config, "timeline", env.templates)
    settings = config.task("timeline")
    fmt = TIMELINE_SCHEMA if settings.get("structured", True) else None
    trial_label = f" (trial {trial}/{trials})" if trials > 1 and trial is not None else ""
    chapter_entries: Dict[str, List[dict]] = {}
    steps: List[Dict[str, Any]] = []
    raw_chapters: Dict[str, Any] = {}
    valid_chapters = 0
    for doc in case.documents:
        msgs = template.render(chapter_values(doc))
        step = _call_step(
            env, config, "timeline", msgs, doc.words, info, fmt,
            seed_offset=seed_offset, multi_trial=trials > 1,
        )
        rec = _strip_gen(step)
        rec["document"] = doc.id
        if "error" not in step:
            gen = step["gen"]
            entries, note = parse_timeline(gen.text)
            raw_chapters[doc.id] = {"text": gen.text, "thinking": gen.thinking, "note": note}
            if entries is not None:
                valid_chapters += 1
                chapter_entries[doc.id] = entries
                rec["valid"] = True
                rec["entries"] = len(entries)
            else:
                chapter_entries[doc.id] = []
                rec["valid"] = False
                rec["parseError"] = note
        else:
            chapter_entries[doc.id] = []
            rec["valid"] = False
        steps.append(rec)
    t_merge = time.monotonic()
    merged = merge_timeline(chapter_entries, case.documents)
    merge_ms = round((time.monotonic() - t_merge) * 1000, 2)
    scores = score_timeline(case, merged, valid_chapters, len(case.documents))
    total_s = _sum_opt([s.get("totalSeconds") for s in steps])
    prompt_tok = sum(s.get("promptTokens") or 0 for s in steps)
    out_tok = sum(s.get("outputTokens") or 0 for s in steps)
    total_cost = _sum_opt([s.get("costUsd") for s in steps], places=8)
    item: Dict[str, Any] = {
        "case": case.id,
        "task": case.task,
        "split": case.split,
        "suite": case.suite,
        "length": case.length,
        "words": case.words,
        "chapters": len(case.documents),
        "prompt": template.name,
        "promptDigest": template.digest,
        "totalSeconds": total_s,
        "mergeMs": merge_ms,
        "promptTokens": prompt_tok,
        "outputTokens": out_tok,
        "chaptersDetail": steps,
        "scores": scores,
        "outputDigest": hashlib.sha256(
            json.dumps(merged, sort_keys=True).encode("utf-8")
        ).hexdigest()[:12],
    }
    if total_cost is not None:
        item["costUsd"] = total_cost
    if trial is not None:
        item["trial"] = trial
    if case.domain != "fiction":
        item["domain"] = case.domain
    raw = raw_output_path(env.raw_dir, run_id, case.id, trial=trial, trials=trials)
    raw.parent.mkdir(parents=True, exist_ok=True)
    raw.write_text(
        json.dumps({
            "case": case.id,
            "model": config.model,
            "prompt": template.name,
            "promptDigest": template.digest,
            "chapters": raw_chapters,
            "merged": merged,
        }, indent=2) + "\n",
        encoding="utf-8",
    )
    env.log(
        f"  {case.id}{trial_label}: timeline entries={scores['entries']} "
        f"R={scores['recall']} sup={scores['supportRate']} FA={scores['falseAlarms']}, "
        f"{total_s}s, {prompt_tok + out_tok} tok"
    )
    return item


def generate(env: Environment, config: Config, case: Case, info: Any,
             run_id: str, trial: Optional[int] = None, trials: int = 1,
             seed_offset: int = 0) -> Dict[str, Any]:
    """Run one case and return its result item; raw output goes to the raw folder."""
    if case.task == "timeline":
        return _generate_timeline(
            env, config, case, info, run_id,
            trial=trial, trials=trials, seed_offset=seed_offset,
        )
    via_service_chat = hasattr(env.runtime, "chat_case") and case.task == "conversation"
    via_service_review = hasattr(env.runtime, "review_case") and case.task in PAUSE_AGENTS
    via_service = via_service_chat or via_service_review
    trial_seed: Optional[int] = None
    if via_service:
        item: Dict[str, Any] = {
            "case": case.id, "task": case.task, "split": case.split, "suite": case.suite,
            "length": case.length, "words": case.words,
            "prompt": None, "promptDigest": None,
            "numCtx": None, "think": None,
        }
        if trial is not None:
            item["trial"] = trial
        if case.domain != "fiction":
            item["domain"] = case.domain
        if case.changed_paragraph:
            item["hasChangedParagraph"] = True
        raw_prompt: Optional[str] = None
        raw_digest: Optional[str] = None
    else:
        settings = config.task(case.task)
        template = prompt_for(config, case.task, env.templates)
        options = dict(settings["options"])
        trial_seed = _apply_seed_offset(options, seed_offset, multi_trial=trials > 1)
        options["num_ctx"] = context_for(case, int(options.get("num_predict", 2048)), info.context_length)
        think = resolve_think(settings.get("think"), info)
        if case.task == "review" and settings.get("structured", True):
            fmt = REVIEW_SCHEMA
        elif case.task in PAUSE_AGENTS and settings.get("structured", True):
            fmt = PAUSE_COMBINED_SCHEMA if is_combined_pause_prompt(template.name) else agent_schema(case.task)
        else:
            fmt = None
        item = {"case": case.id, "task": case.task, "split": case.split, "suite": case.suite,
                "length": case.length, "words": case.words,
                "prompt": template.name, "promptDigest": template.digest,
                "numCtx": options["num_ctx"], "think": think}
        if trial is not None:
            item["trial"] = trial
        if trial_seed is not None:
            item["seed"] = trial_seed
        if case.domain != "fiction":
            item["domain"] = case.domain
        if case.changed_paragraph:
            item["hasChangedParagraph"] = True
        raw_prompt = template.name
        raw_digest = template.digest
    trial_label = f" (trial {trial}/{trials})" if trials > 1 and trial is not None else ""
    with env.sampler() as sampler:
        try:
            if via_service_chat:
                gen = env.runtime.chat_case(case)
            elif via_service_review:
                gen = env.runtime.review_case(case)
            else:
                gen = env.runtime.chat(config.model, _messages(env, config, case), options=options,
                                       think=think, fmt=fmt)
        except Exception as err:  # a failed case is recorded, and the run continues
            item["error"] = str(err)[:300]
            env.log(f"  {case.id}{trial_label}: FAILED {item['error']}")
            return item
    if via_service:
        raw_prompt, raw_digest = _parse_prompt_version(gen.prompt_version, gen.prompt_digest)
        item["prompt"] = raw_prompt
        item["promptDigest"] = raw_digest
        if gen.model:
            item["model"] = gen.model
    # A speculative-decoding drafter loads as a second model, so count every
    # loaded model: run_config unloads all others first, and in a pair run
    # the total is both models together.
    own = env.runtime.loaded()
    item.update({
        "ttftSeconds": _round(gen.ttft_s),
        "firstTokenSeconds": _round(gen.first_token_s),
        "totalSeconds": _round(gen.total_s),
        "loadSeconds": _round(gen.load_s),
        "promptTokens": gen.prompt_tokens,
        "promptTokensPerSecond": _round(gen.prompt_tokens_per_s, 1),
        "outputTokens": gen.output_tokens,
        "tokensPerSecond": _round(gen.tokens_per_s, 1),
        "thinkingWords": len(gen.thinking.split()),
        "doneReason": gen.done_reason,
        "modelGb": _round(sum(m.size_bytes for m in own) / 2**30, 1) if own else None,
        "gpuGb": _round(sum(m.vram_bytes for m in own) / 2**30, 1) if own else None,
        "loadedModels": sorted(m.name for m in own),
        "resources": sampler.summary(),
        "outputDigest": hashlib.sha256(gen.text.encode("utf-8")).hexdigest()[:12],
    })
    if gen.cost_usd is not None:
        item["costUsd"] = round(float(gen.cost_usd), 8)
    combined = is_combined_pause_prompt(raw_prompt)
    item["scores"] = (
        score_review(case, gen.text, combined=combined)
        if case.task == "review" or case.task in PAUSE_AGENTS
        else score_conversation(case, gen.text)
    )
    raw = raw_output_path(env.raw_dir, run_id, case.id, trial=trial, trials=trials)
    raw.parent.mkdir(parents=True, exist_ok=True)
    raw_payload: Dict[str, Any] = {
        "case": case.id, "model": gen.model or config.model,
        "prompt": raw_prompt, "promptDigest": raw_digest,
        "text": gen.text, "thinking": gen.thinking,
    }
    if trial is not None:
        raw_payload["trial"] = trial
    if trial_seed is not None:
        raw_payload["seed"] = trial_seed
    raw.write_text(json.dumps(raw_payload, indent=2) + "\n", encoding="utf-8")
    cost_note = f", ${item['costUsd']:.6f}" if "costUsd" in item else ""
    env.log(f"  {case.id}{trial_label}: ttft {item['ttftSeconds']}s, {item['tokensPerSecond']} tok/s, "
            f"{item['outputTokens']} tok, total {item['totalSeconds']}s{cost_note}")
    return item


def _run_slug(config: Config, cases: List[Case]) -> str:
    tasks = sorted({c.task for c in cases})
    if len(tasks) == 1:
        task = tasks[0]
        prompt = config.task(task).get("prompt") or task
        if task in PAUSE_AGENTS:
            return f"{config.name}-{prompt}" if prompt not in config.name else config.name
        if prompt != task and prompt not in config.name:
            return f"{config.name}-{prompt}"
    elif tasks and all(t in PAUSE_AGENTS for t in tasks):
        return f"{config.name}-pause-agents"
    return config.name


def run_config(env: Environment, config: Config, cases: List[Case],
               trials: int = 1, seed_step: Optional[int] = None,
               seed_offsets: Optional[List[int]] = None) -> Path:
    effective_offsets = seed_offsets if seed_offsets is not None else (
        None if seed_step is not None else config.seed_offsets
    )
    offsets = resolve_seed_offsets(
        trials,
        seed_step=config.seed_step if seed_step is None else seed_step,
        seed_offsets=effective_offsets,
    )
    is_service = env.runtime.name == "service"
    if is_service:
        if seed_step is not None or seed_offsets is not None:
            env.log(
                f"{config.name}: warning: service runtime does not accept per-trial seeds; "
                f"ignoring --seed-step/--seed-offsets"
            )
    else:
        _validate_trial_seeds(config, sorted({c.task for c in cases}), offsets, multi_trial=trials > 1)
    info = env.runtime.info(config.model)
    result = _header(env, "run", _run_slug(config, cases))
    if hasattr(env.runtime, "set_run_id"):
        env.runtime.set_run_id(result["id"])
    result["trials"] = trials
    if not is_service:
        result["seedOffsets"] = offsets
    cfg_block: Dict[str, Any] = {
        "name": config.name, "model": asdict(info), "hypothesis": config.hypothesis,
        "conversation": _task_summary(config, "conversation", env.templates),
        "review": _task_summary(config, "review", env.templates),
    }
    for task in sorted({c.task for c in cases if c.task in PAUSE_AGENTS or c.task == "timeline"}):
        cfg_block[task] = _task_summary(config, task, env.templates)
    result["config"] = cfg_block
    if env.runtime.name == "proxy":
        pricing = _load_proxy_pricing(env.repo_root, config.model)
        if pricing is not None:
            result["pricing"] = pricing
    env.log(f"{config.name}: unloading models, then loading {config.model}")
    env.runtime.unload_all()
    first_ctx = min(context_for(c, int(config.task(c.task)["options"].get("num_predict", 2048)),
                                info.context_length) for c in cases)
    result["coldLoadSeconds"] = _round(env.runtime.load(config.model, {"num_ctx": first_ctx}))
    ordered = sorted(cases, key=lambda c: (context_for(c, 2048, info.context_length), c.task, c.id))
    items: List[Dict[str, Any]] = []
    # Sweep all cases per trial so repeated trials of a case do not hit a warm KV cache back-to-back.
    for trial_idx, offset in enumerate(offsets, 1):
        for case in ordered:
            items.append(generate(
                env, config, case, info, result["id"],
                trial=trial_idx, trials=trials, seed_offset=offset,
            ))
    result["items"] = items
    total_cost = _sum_opt([i.get("costUsd") for i in items], places=8)
    if total_cost is not None:
        result["totalCostUsd"] = total_cost
    result["caseSummaries"] = summarize_case_trials(items, kind="run")
    if env.runtime.name == "service":
        first_conv = next(
            (i for i in result["items"] if i.get("task") == "conversation" and "error" not in i),
            None,
        )
        result["config"]["conversation"] = {
            "prompt": first_conv.get("prompt") if first_conv else None,
            "promptDigest": first_conv.get("promptDigest") if first_conv else None,
        }
        if first_conv and first_conv.get("model"):
            result["config"]["model"]["name"] = first_conv["model"]
    result["finished"] = now_iso()
    return write_result(env.results_dir, result)


def write_result(folder: Path, result: Dict[str, Any]) -> Path:
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / f"{result['id']}.json"
    path.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return path


def run_pair(env: Environment, chat: Config, reviewer: Config, chat_cases: List[Case],
             review_case: Case) -> Path:
    """Keep a conversation model and a reviewer loaded together and measure contention."""
    chat_info, review_info = env.runtime.info(chat.model), env.runtime.info(reviewer.model)
    chat_prompt = prompt_for(chat, "conversation", env.templates)
    review_prompt = prompt_for(reviewer, "review", env.templates)
    result = _header(env, "pair", f"{chat.name}+{reviewer.name}")
    result["config"] = {
        "chat": {"name": chat.name, "model": asdict(chat_info),
                 "prompt": chat_prompt.name, "promptDigest": chat_prompt.digest},
        "reviewer": {"name": reviewer.name, "model": asdict(review_info),
                     "prompt": review_prompt.name, "promptDigest": review_prompt.digest},
    }
    env.runtime.unload_all()
    review_ctx = context_for(review_case, int(reviewer.task("review")["options"].get("num_predict", 2048)),
                             review_info.context_length)
    env.runtime.load(reviewer.model, {"num_ctx": review_ctx})
    env.runtime.load(chat.model, {"num_ctx": min(context_for(c, 2048, chat_info.context_length)
                                                  for c in chat_cases)})
    idle = [generate(env, chat, c, chat_info, result["id"]) for c in chat_cases]
    stop = threading.Event()
    reviews: List[Dict[str, Any]] = []

    def review_loop() -> None:
        while not stop.is_set():
            reviews.append(generate(env, reviewer, review_case, review_info, result["id"]))

    worker = threading.Thread(target=review_loop, daemon=True)
    worker.start()
    time.sleep(5)
    busy = [generate(env, chat, c, chat_info, result["id"]) for c in chat_cases]
    stop.set()
    worker.join()
    loaded = {m.name: m for m in env.runtime.loaded()}
    result["bothLoaded"] = chat.model in loaded and reviewer.model in loaded
    result["loadedGb"] = _round(sum(m.size_bytes for m in loaded.values()) / 2**30, 1)
    result["items"] = [dict(i, phase="idle") for i in idle] + [dict(i, phase="duringReview") for i in busy] \
        + [dict(i, phase="review") for i in reviews]
    result["finished"] = now_iso()
    return write_result(env.results_dir, result)


def run_sustained(env: Environment, config: Config, case: Case, minutes: float) -> Path:
    """Review one case repeatedly for a period, sampling power and thermal state throughout."""
    info = env.runtime.info(config.model)
    template = prompt_for(config, case.task, env.templates)
    result = _header(env, "sustained", config.name)
    result["config"] = {"name": config.name, "model": asdict(info),
                        "prompt": template.name, "promptDigest": template.digest}
    result["onBattery"] = monitor.on_battery()
    result["batteryStart"] = monitor.battery_percent()
    result["chargeStart"] = monitor.battery_charge()
    env.runtime.load(config.model)
    deadline = time.monotonic() + minutes * 60
    items = []
    with env.sampler() as sampler:
        while time.monotonic() < deadline:
            items.append(generate(env, config, case, info, result["id"]))
    result["minutes"] = minutes
    result["batteryEnd"] = monitor.battery_percent()
    result["chargeEnd"] = monitor.battery_charge()
    result["resources"] = sampler.summary()
    result["items"] = items
    result["finished"] = now_iso()
    return write_result(env.results_dir, result)


def _sum_opt(values: List[Optional[float]], places: int = 2) -> Optional[float]:
    clean = [v for v in values if isinstance(v, (int, float))]
    return round(sum(clean), places) if clean else None


def _max_opt(values: List[Optional[float]], places: int = 1) -> Optional[float]:
    clean = [v for v in values if isinstance(v, (int, float))]
    return round(max(clean), places) if clean else None


def _mean_opt(values: List[Optional[float]], places: int = 1) -> Optional[float]:
    clean = [v for v in values if isinstance(v, (int, float))]
    return round(sum(clean) / len(clean), places) if clean else None


def _ratio(part: Optional[float], whole: Optional[float], places: int = 3) -> Optional[float]:
    if isinstance(part, (int, float)) and isinstance(whole, (int, float)) and whole > 0:
        return round(part / whole, places)
    return None


def _call_step(env: Environment, config: Config, task: str, messages: List[dict],
               words: int, info: Any, fmt: Any, seed_offset: int = 0,
               multi_trial: bool = False) -> Dict[str, Any]:
    settings = config.task(task)
    options = dict(settings["options"])
    trial_seed = (
        None if env.runtime.name == "service"
        else _apply_seed_offset(options, seed_offset, multi_trial=multi_trial)
    )
    options["num_ctx"] = context_for_words(words, int(options.get("num_predict", 4000)), info.context_length)
    think = resolve_think(settings.get("think"), info)
    with env.sampler() as sampler:
        try:
            gen = env.runtime.chat(config.model, messages, options=options, think=think, fmt=fmt)
        except Exception as err:
            out: Dict[str, Any] = {"error": str(err)[:300], "numCtx": options["num_ctx"], "think": think}
            if trial_seed is not None:
                out["seed"] = trial_seed
            return out
    resources = sampler.summary()
    out = {
        "gen": gen,
        "numCtx": options["num_ctx"],
        "think": think,
        "ttftSeconds": _round(gen.ttft_s),
        "totalSeconds": _round(gen.total_s),
        "promptTokens": gen.prompt_tokens,
        "outputTokens": gen.output_tokens,
        "tokensPerSecond": _round(gen.tokens_per_s, 1),
        "thinkingWords": len(gen.thinking.split()),
        "doneReason": gen.done_reason,
        "resources": resources,
        "outputDigest": hashlib.sha256(gen.text.encode("utf-8")).hexdigest()[:12],
    }
    if gen.cost_usd is not None:
        out["costUsd"] = round(float(gen.cost_usd), 8)
    if trial_seed is not None:
        out["seed"] = trial_seed
    return out


def _strip_gen(step: Dict[str, Any]) -> Dict[str, Any]:
    return {k: v for k, v in step.items() if k != "gen"}


def _expected_touching_doc(case: Case, doc: Document) -> List:
    return [e for e in case.expected if any(contains([doc], p) for p in e.passages)]


def _continuity_slug(config: Config) -> str:
    parts = [config.name, "continuity"]
    ext = config.task("story-notes").get("prompt") or "story-notes"
    chk = config.task("continuity").get("prompt") or "continuity"
    if ext != "story-notes":
        parts.append(ext)
    if chk != "continuity":
        parts.append(chk)
    return "-".join(parts)


def run_continuity(env: Environment, config: Config, cases: List[Case],
                   include_whole: bool = True, include_incremental: bool = True,
                   include_timeline: bool = False,
                   trials: int = 1, seed_step: Optional[int] = None,
                   seed_offsets: Optional[List[int]] = None) -> Path:
    """Compare whole-manuscript review against chapter-by-chapter story-notes continuity checking."""
    effective_offsets = seed_offsets if seed_offsets is not None else (
        None if seed_step is not None else config.seed_offsets
    )
    offsets = resolve_seed_offsets(
        trials,
        seed_step=config.seed_step if seed_step is None else seed_step,
        seed_offsets=effective_offsets,
    )
    review_tpl = prompt_for(config, "review", env.templates)
    extract_tpl = prompt_for(config, "story-notes", env.templates)
    timeline_tpl = prompt_for(config, "timeline", env.templates)
    check_tpl = prompt_for(config, "continuity", env.templates)
    use_timeline = include_timeline or ("{{timeline}}" in check_tpl.user)
    active_tasks = (
        (("review",) if include_whole else ())
        + ("story-notes",)
        + (("timeline",) if use_timeline else ())
        + ("continuity",)
    )
    is_service = env.runtime.name == "service"
    if is_service:
        if seed_step is not None or seed_offsets is not None:
            env.log(
                f"{config.name}: warning: service runtime does not accept per-trial seeds; "
                f"ignoring --seed-step/--seed-offsets"
            )
    else:
        _validate_trial_seeds(config, list(active_tasks), offsets, multi_trial=trials > 1)
    info = env.runtime.info(config.model)
    result = _header(env, "continuity", _continuity_slug(config))
    if hasattr(env.runtime, "set_run_id"):
        env.runtime.set_run_id(result["id"])
    result["trials"] = trials
    if not is_service:
        result["seedOffsets"] = offsets
    result["config"] = {
        "name": config.name,
        "model": asdict(info),
        "hypothesis": config.hypothesis,
        "review": _task_summary(config, "review", env.templates),
        "story-notes": _task_summary(config, "story-notes", env.templates),
        "continuity": _task_summary(config, "continuity", env.templates),
    }
    if use_timeline:
        result["config"]["timeline"] = _task_summary(config, "timeline", env.templates)
    if env.runtime.name == "proxy":
        pricing = _load_proxy_pricing(env.repo_root, config.model)
        if pricing is not None:
            result["pricing"] = pricing
    env.log(f"{config.name}: unloading models, then loading {config.model} for continuity")
    env.runtime.unload_all()
    max_ctx = max(context_for(c, int(config.task("review")["options"].get("num_predict", 4000)),
                              info.context_length) for c in cases)
    result["coldLoadSeconds"] = _round(env.runtime.load(config.model, {"num_ctx": max_ctx}))

    ordered = sorted(cases, key=lambda c: (c.split, c.id))
    items: List[Dict[str, Any]] = []
    # Sweep all cases per trial so repeated trials of a case do not share back-to-back KV cache state.
    for trial_idx, offset in enumerate(offsets, 1):
        task_seeds: Dict[str, Optional[int]] = {}
        if not is_service:
            task_seeds = {
                t: _apply_seed_offset(dict(config.task(t)["options"]), offset, multi_trial=trials > 1)
                for t in active_tasks
            }
        resolved_seeds = {t: s for t, s in task_seeds.items() if s is not None}
        unique_seeds = set(resolved_seeds.values())
        for case in ordered:
            trial_label = f", trial {trial_idx}/{trials}" if trials > 1 else ""
            env.log(f"  case {case.id} ({case.split}, {len(case.documents)} chapters, {case.words} words{trial_label})")
            item: Dict[str, Any] = {
                "case": case.id,
                "task": case.task,
                "split": case.split,
                "suite": case.suite,
                "length": case.length,
                "words": case.words,
                "chapters": len(case.documents),
                "incrementalChapter": case.incremental_chapter,
                "trial": trial_idx,
            }
            raw_case: Dict[str, Any] = {"case": case.id, "model": config.model, "trial": trial_idx}
            if len(unique_seeds) == 1 and len(resolved_seeds) == len(active_tasks):
                single_seed = next(iter(unique_seeds))
                item["seed"] = single_seed
                raw_case["seed"] = single_seed
            elif resolved_seeds:
                item["seeds"] = resolved_seeds
                raw_case["seeds"] = resolved_seeds

            if include_whole:
                whole_msgs = review_tpl.render(case_values(case))
                fmt = REVIEW_SCHEMA if config.task("review").get("structured", True) else None
                step = _call_step(
                    env, config, "review", whole_msgs, case.words, info, fmt,
                    seed_offset=offset, multi_trial=trials > 1,
                )
                whole_out = _strip_gen(step)
                whole_out.update({"prompt": review_tpl.name, "promptDigest": review_tpl.digest})
                if "error" not in step:
                    gen = step["gen"]
                    whole_out["scores"] = score_review(case, gen.text)
                    raw_case["whole"] = {
                        "prompt": review_tpl.name, "promptDigest": review_tpl.digest,
                        "text": gen.text, "thinking": gen.thinking,
                    }
                    found = sum(1 for v in whole_out["scores"].get("planted", {}).values() if v)
                    total_p = len(whole_out["scores"].get("planted", {}))
                    fa = sum(whole_out["scores"].get("falseAlarms", {}).values())
                    env.log(f"    whole: {found}/{total_p} disconnects, {fa} false alarms, "
                            f"{whole_out['totalSeconds']}s, "
                            f"{(whole_out['promptTokens'] or 0) + (whole_out['outputTokens'] or 0)} tok")
                else:
                    env.log(f"    whole: FAILED {step['error']}")
                item["whole"] = whole_out

            # Chain phase: extract chapter by chapter, merge deterministically, check each chapter.
            chapter_entries: Dict[str, List[dict]] = {}
            extract_steps: List[Dict[str, Any]] = []
            raw_extract: Dict[str, Any] = {}
            valid_extract = 0
            extract_fmt = STORY_NOTES_SCHEMA if config.task("story-notes").get("structured", True) else None
            for doc in case.documents:
                msgs = extract_tpl.render(chapter_values(doc))
                step = _call_step(
                    env, config, "story-notes", msgs, doc.words, info, extract_fmt,
                    seed_offset=offset, multi_trial=trials > 1,
                )
                rec = _strip_gen(step)
                rec["document"] = doc.id
                if "error" not in step:
                    gen = step["gen"]
                    entries, note = parse_story_notes(gen.text)
                    raw_extract[doc.id] = {"text": gen.text, "thinking": gen.thinking, "note": note}
                    if entries is not None:
                        valid_extract += 1
                        chapter_entries[doc.id] = entries
                        rec["valid"] = True
                        rec["entries"] = len(entries)
                    else:
                        chapter_entries[doc.id] = []
                        rec["valid"] = False
                        rec["parseError"] = note
                else:
                    chapter_entries[doc.id] = []
                    rec["valid"] = False
                extract_steps.append(rec)

            t_merge = time.monotonic()
            merged = merge_story_notes(chapter_entries, case.documents)
            merge_ms = round((time.monotonic() - t_merge) * 1000, 2)
            notes_scores = score_story_notes(case, merged, valid_extract, len(case.documents))
            merged_words = len(render_story_notes(merged).split())

            timeline_entries: Dict[str, List[dict]] = {}
            timeline_steps: List[Dict[str, Any]] = []
            raw_timeline: Dict[str, Any] = {}
            valid_timeline = 0
            merged_timeline: List[dict] = []
            timeline_scores: Optional[Dict[str, Any]] = None
            timeline_words = 0
            if use_timeline:
                tl_fmt = TIMELINE_SCHEMA if config.task("timeline").get("structured", True) else None
                for doc in case.documents:
                    tl_msgs = timeline_tpl.render(chapter_values(doc))
                    tl_step = _call_step(
                        env, config, "timeline", tl_msgs, doc.words, info, tl_fmt,
                        seed_offset=offset, multi_trial=trials > 1,
                    )
                    tl_rec = _strip_gen(tl_step)
                    tl_rec["document"] = doc.id
                    if "error" not in tl_step:
                        tl_gen = tl_step["gen"]
                        tl_parsed, tl_note = parse_timeline(tl_gen.text)
                        raw_timeline[doc.id] = {
                            "text": tl_gen.text, "thinking": tl_gen.thinking, "note": tl_note,
                        }
                        if tl_parsed is not None:
                            valid_timeline += 1
                            timeline_entries[doc.id] = tl_parsed
                            tl_rec["valid"] = True
                            tl_rec["entries"] = len(tl_parsed)
                        else:
                            timeline_entries[doc.id] = []
                            tl_rec["valid"] = False
                            tl_rec["parseError"] = tl_note
                    else:
                        timeline_entries[doc.id] = []
                        tl_rec["valid"] = False
                    timeline_steps.append(tl_rec)
                merged_timeline = merge_timeline(timeline_entries, case.documents)
                timeline_scores = score_timeline(case, merged_timeline, valid_timeline, len(case.documents))
                timeline_words = len(render_timeline(merged_timeline).split())

            check_steps: List[Dict[str, Any]] = []
            raw_check: Dict[str, Any] = {}
            all_findings: List[dict] = []
            valid_check = 0
            any_stray = False
            check_fmt = CONTINUITY_SCHEMA if config.task("continuity").get("structured", True) else None
            for doc in case.documents:
                msgs = check_tpl.render(continuity_values(doc, merged, merged_timeline))
                step = _call_step(
                    env, config, "continuity", msgs, doc.words + merged_words + timeline_words, info, check_fmt,
                    seed_offset=offset, multi_trial=trials > 1,
                )
                rec = _strip_gen(step)
                rec["document"] = doc.id
                if "error" not in step:
                    gen = step["gen"]
                    findings, note = parse_findings(gen.text)
                    raw_check[doc.id] = {"text": gen.text, "thinking": gen.thinking, "note": note}
                    if findings is not None:
                        valid_check += 1
                        any_stray = any_stray or bool(note)
                        all_findings.extend(findings)
                        rec["valid"] = True
                        rec["findings"] = len(findings)
                    else:
                        rec["valid"] = False
                        rec["parseError"] = note
                else:
                    rec["valid"] = False
                check_steps.append(rec)

            deduped = deduplicate_findings(all_findings)
            chain_scores = score_findings_list(case, deduped, stray_text=any_stray)
            chain_scores["validChapters"] = valid_check
            chain_scores["totalChapters"] = len(case.documents)
            chain_scores["rawFindingsBeforeDedup"] = len(all_findings)
            apply_review_pass(chain_scores)

            ext_s = _sum_opt([s.get("totalSeconds") for s in extract_steps + timeline_steps])
            chk_s = _sum_opt([s.get("totalSeconds") for s in check_steps])
            tot_s = _sum_opt([ext_s, chk_s])
            ext_pt = sum(s.get("promptTokens") or 0 for s in extract_steps + timeline_steps)
            ext_ot = sum(s.get("outputTokens") or 0 for s in extract_steps + timeline_steps)
            chk_pt = sum(s.get("promptTokens") or 0 for s in check_steps)
            chk_ot = sum(s.get("outputTokens") or 0 for s in check_steps)
            ext_ej = _sum_opt([(s.get("resources") or {}).get("energyJoules") for s in extract_steps + timeline_steps], 1)
            chk_ej = _sum_opt([(s.get("resources") or {}).get("energyJoules") for s in check_steps], 1)
            tot_ej = _sum_opt([ext_ej, chk_ej], 1)
            ext_ewh = round(ext_ej / 3600, 4) if ext_ej is not None else None
            chk_ewh = round(chk_ej / 3600, 4) if chk_ej is not None else None
            tot_ewh = round(tot_ej / 3600, 4) if tot_ej is not None else None
            all_steps = extract_steps + timeline_steps + check_steps
            ext_cost = _sum_opt([s.get("costUsd") for s in extract_steps + timeline_steps], places=8)
            chk_cost = _sum_opt([s.get("costUsd") for s in check_steps], places=8)
            tot_cost = _sum_opt([ext_cost, chk_cost], places=8)
            chain_block: Dict[str, Any] = {
                "extractPrompt": extract_tpl.name,
                "extractPromptDigest": extract_tpl.digest,
                "continuityPrompt": check_tpl.name,
                "continuityPromptDigest": check_tpl.digest,
                "extractSeconds": ext_s,
                "mergeMs": merge_ms,
                "checkSeconds": chk_s,
                "totalSeconds": tot_s,
                "extractPromptTokens": ext_pt,
                "extractOutputTokens": ext_ot,
                "checkPromptTokens": chk_pt,
                "checkOutputTokens": chk_ot,
                "totalPromptTokens": ext_pt + chk_pt,
                "totalOutputTokens": ext_ot + chk_ot,
                "totalTokens": ext_pt + ext_ot + chk_pt + chk_ot,
                "extractEnergyJoules": ext_ej,
                "extractEnergyWh": ext_ewh,
                "checkEnergyJoules": chk_ej,
                "checkEnergyWh": chk_ewh,
                "totalEnergyJoules": tot_ej,
                "totalEnergyWh": tot_ewh,
                "meanWatts": _mean_opt([(s.get("resources") or {}).get("meanWatts") for s in all_steps]),
                "maxWatts": _max_opt([(s.get("resources") or {}).get("maxWatts") for s in all_steps]),
                "maxRunnerGb": _max_opt([(s.get("resources") or {}).get("maxRunnerGb") for s in all_steps]),
                "storyNotes": notes_scores,
                "scores": chain_scores,
                "extractChapters": extract_steps,
                "checkChapters": check_steps,
            }
            if tot_cost is not None:
                chain_block["extractCostUsd"] = ext_cost
                chain_block["checkCostUsd"] = chk_cost
                chain_block["costUsd"] = tot_cost
            if use_timeline and timeline_scores is not None:
                chain_block["timelinePrompt"] = timeline_tpl.name
                chain_block["timelinePromptDigest"] = timeline_tpl.digest
                chain_block["timeline"] = timeline_scores
                chain_block["timelineChapters"] = timeline_steps
            item["chain"] = chain_block
            raw_case["chain"] = {
                "extractPrompt": extract_tpl.name, "extractPromptDigest": extract_tpl.digest,
                "continuityPrompt": check_tpl.name, "continuityPromptDigest": check_tpl.digest,
                "extract": raw_extract, "merged": merged, "check": raw_check,
            }
            if use_timeline:
                raw_case["chain"]["timelinePrompt"] = timeline_tpl.name
                raw_case["chain"]["timelinePromptDigest"] = timeline_tpl.digest
                raw_case["chain"]["timeline"] = raw_timeline
                raw_case["chain"]["mergedTimeline"] = merged_timeline
            found_c = sum(1 for v in chain_scores.get("planted", {}).values() if v)
            total_pc = len(chain_scores.get("planted", {}))
            fa_c = sum(chain_scores.get("falseAlarms", {}).values())
            env.log(f"    chain: {found_c}/{total_pc} disconnects, {fa_c} false alarms, "
                    f"notes R={notes_scores['recall']} P={notes_scores['precision']} sup={notes_scores['supportRate']}, "
                    f"{tot_s}s, {item['chain']['totalTokens']} tok")

            if include_incremental and case.incremental_chapter:
                inc_doc = next(d for d in case.documents if d.id == case.incremental_chapter)
                inc_ext_step = _call_step(
                    env, config, "story-notes", extract_tpl.render(chapter_values(inc_doc)),
                    inc_doc.words, info, extract_fmt,
                    seed_offset=offset, multi_trial=trials > 1,
                )
                inc_entries_map = {k: list(v) for k, v in chapter_entries.items()}
                inc_ext_raw: Dict[str, Any] = {}
                if "error" not in inc_ext_step:
                    inc_parsed, inc_note = parse_story_notes(inc_ext_step["gen"].text)
                    inc_ext_raw = {"text": inc_ext_step["gen"].text, "thinking": inc_ext_step["gen"].thinking,
                                   "note": inc_note}
                    inc_entries_map[inc_doc.id] = inc_parsed if inc_parsed is not None else []
                t_inc_merge = time.monotonic()
                inc_merged = merge_story_notes(inc_entries_map, case.documents)
                inc_merge_ms = round((time.monotonic() - t_inc_merge) * 1000, 2)
                inc_merged_words = len(render_story_notes(inc_merged).split())
                inc_chk_step = _call_step(
                    env, config, "continuity", check_tpl.render(continuity_values(inc_doc, inc_merged, merged_timeline)),
                    inc_doc.words + inc_merged_words + timeline_words, info, check_fmt,
                    seed_offset=offset, multi_trial=trials > 1,
                )
                inc_chk_raw: Dict[str, Any] = {}
                inc_findings: List[dict] = []
                inc_valid_chk = False
                inc_stray = False
                if "error" not in inc_chk_step:
                    parsed_f, f_note = parse_findings(inc_chk_step["gen"].text)
                    inc_chk_raw = {"text": inc_chk_step["gen"].text, "thinking": inc_chk_step["gen"].thinking,
                                   "note": f_note}
                    if parsed_f is not None:
                        inc_valid_chk = True
                        inc_stray = bool(f_note)
                        inc_findings = deduplicate_findings(parsed_f)
                inc_targets = _expected_touching_doc(case, inc_doc)
                if inc_valid_chk:
                    inc_scores = score_findings_list(
                        case, inc_findings, stray_text=inc_stray, expected_subset=inc_targets
                    )
                else:
                    inc_scores = {
                        "valid": False, "findings": 0,
                        "planted": {e.id: False for e in inc_targets},
                        "falseAlarms": {k: 0 for k in case.expect_none},
                    }
                    if case.max_findings is not None:
                        inc_scores["maxFindings"] = case.max_findings
                    apply_review_pass(inc_scores)
                inc_ext_s = inc_ext_step.get("totalSeconds")
                inc_chk_s = inc_chk_step.get("totalSeconds")
                inc_tot_s = _sum_opt([inc_ext_s, inc_chk_s])
                inc_pt = (inc_ext_step.get("promptTokens") or 0) + (inc_chk_step.get("promptTokens") or 0)
                inc_ot = (inc_ext_step.get("outputTokens") or 0) + (inc_chk_step.get("outputTokens") or 0)
                inc_tot_tok = inc_pt + inc_ot
                inc_ej = _sum_opt([
                    (inc_ext_step.get("resources") or {}).get("energyJoules"),
                    (inc_chk_step.get("resources") or {}).get("energyJoules"),
                ], 1)
                inc_ewh = round(inc_ej / 3600, 4) if inc_ej is not None else None
                inc_cost = _sum_opt([inc_ext_step.get("costUsd"), inc_chk_step.get("costUsd")], places=8)
                item["incremental"] = {
                    "chapter": inc_doc.id,
                    "extractSeconds": inc_ext_s,
                    "mergeMs": inc_merge_ms,
                    "checkSeconds": inc_chk_s,
                    "totalSeconds": inc_tot_s,
                    "totalPromptTokens": inc_pt,
                    "totalOutputTokens": inc_ot,
                    "totalTokens": inc_tot_tok,
                    "totalEnergyJoules": inc_ej,
                    "totalEnergyWh": inc_ewh,
                    "meanWatts": _mean_opt([
                        (inc_ext_step.get("resources") or {}).get("meanWatts"),
                        (inc_chk_step.get("resources") or {}).get("meanWatts"),
                    ]),
                    "maxRunnerGb": _max_opt([
                        (inc_ext_step.get("resources") or {}).get("maxRunnerGb"),
                        (inc_chk_step.get("resources") or {}).get("maxRunnerGb"),
                    ]),
                    "timeRatioVsRebuild": _ratio(inc_tot_s, tot_s),
                    "tokenRatioVsRebuild": _ratio(inc_tot_tok, item["chain"]["totalTokens"]),
                    "energyRatioVsRebuild": _ratio(inc_ej, tot_ej),
                    "scores": inc_scores,
                }
                if inc_cost is not None:
                    item["incremental"]["costUsd"] = inc_cost
                raw_case["incremental"] = {
                    "chapter": inc_doc.id, "extract": inc_ext_raw, "check": inc_chk_raw,
                }
                env.log(f"    incremental ({inc_doc.id}): {inc_tot_s}s "
                        f"({item['incremental']['timeRatioVsRebuild']}x rebuild), {inc_tot_tok} tok")

            raw = raw_output_path(env.raw_dir, result["id"], case.id, trial=trial_idx, trials=trials)
            raw.parent.mkdir(parents=True, exist_ok=True)
            raw.write_text(json.dumps(raw_case, indent=2) + "\n", encoding="utf-8")
            items.append(item)

    result["items"] = items
    total_cost = _sum_opt(
        [
            phase.get("costUsd")
            for it in items
            for phase in (it.get("whole"), it.get("chain"), it.get("incremental"))
            if isinstance(phase, dict)
        ],
        places=8,
    )
    if total_cost is not None:
        result["totalCostUsd"] = total_cost
    result["caseSummaries"] = summarize_case_trials(items, kind="continuity")
    result["finished"] = now_iso()
    return write_result(env.results_dir, result)
