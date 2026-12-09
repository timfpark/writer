"""Command line: python3 -m writer_evals <command> from the evals/ folder."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path
from typing import List, Optional

from . import cases as cases_mod
from .calibration import CalibrationError, export_spot_check, score_spot_check
from .compare import (CONTINUITY_PHASES, CompareError, CompareThresholds, compare_results,
                      format_comparison, resolve_baseline)
from .inspector import CONTINUITY_MODES, InspectError, inspect_results
from .judge import judge_results, rescore
from .prompts import PromptError, load_templates
from .report import report
from .runner import (CONFIG_TASKS, ConfigError, Environment, load_configs, resolve_seed_offsets,
                     run_config, run_continuity, run_pair, run_sustained, validate_config_prompts)
from .runtimes import (GenerationFailed, OllamaRuntime, ProxyRuntime, RuntimeUnavailable,
                       ServiceRuntime, ollama_url_from_env, proxy_api_key_from_env,
                       proxy_url_from_env, service_url_from_env)
from .verify import format_verification_report, verify_cases

EVALS = Path(__file__).resolve().parent.parent
REPO = EVALS.parent


def _parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="writer_evals", description="Score models and prompts on Writer's synthetic cases.")
    p.add_argument("--ollama-url", default=None, help="Ollama's address (default: OLLAMA_HOST or http://127.0.0.1:11434)")
    p.add_argument("--service-url", default=None, help="Writer service address (default: WRITER_SERVICE_URL or http://127.0.0.1:8888)")
    p.add_argument("--proxy-url", default=None, help="Local cloud model proxy address (default: WRITER_PROXY_URL or http://127.0.0.1:4100)")
    p.add_argument("--configs", type=Path, default=EVALS / "configs.json")
    p.add_argument("--baselines", type=Path, default=EVALS / "baselines.json")
    p.add_argument("--cases-dir", type=Path, default=EVALS / "cases")
    p.add_argument("--prompts-dir", type=Path, default=EVALS / "prompts")
    p.add_argument("--results-dir", type=Path, default=EVALS / "results")
    p.add_argument("--raw-dir", type=Path, default=REPO / ".local" / "evals" / "raw")
    sub = p.add_subparsers(dest="command", required=True)

    ls = sub.add_parser("list", help="list configurations and cases")
    ls.add_argument("--suite", choices=cases_mod.SUITES)
    ls.add_argument("--split", choices=cases_mod.SPLITS)
    ls.add_argument("--task", choices=cases_mod.TASKS + ("pause-agents",))
    run = sub.add_parser("run", help="run configurations over cases")
    run.add_argument("config", nargs="+")
    run.add_argument("--case", action="append", dest="case_ids")
    run.add_argument("--task", choices=cases_mod.RUN_TASKS + ("pause-agents",))
    run.add_argument("--split", choices=cases_mod.SPLITS)
    run.add_argument("--suite", choices=cases_mod.SUITES)
    run.add_argument("--prompt", action="append", dest="prompts",
                     help="override a task prompt (NAME when running one task, or TASK=NAME)")
    run.add_argument("--think", choices=("lowest", "highest", "true", "false"), default=None,
                     help="override the think level for all tasks in this run")
    run.add_argument("--trials", type=int, default=1,
                     help="number of trials per case (default: 1)")
    run.add_argument("--seed-step", type=int, default=None,
                     help="deterministic seed increment between trials (default: 1)")
    run.add_argument("--seed-offsets", default=None,
                     help="comma-separated per-trial seed offsets from base seed (e.g. 0,17,42)")

    cont = sub.add_parser("continuity", help="compare whole-manuscript review with story-notes continuity chaining")
    cont.add_argument("config", nargs="+")
    cont.add_argument("--case", action="append", dest="case_ids")
    cont.add_argument("--split", choices=cases_mod.SPLITS)
    cont.add_argument("--suite", choices=cases_mod.SUITES)
    cont.add_argument("--extract-prompt", dest="extract_prompt",
                      help="override the story-notes extraction prompt")
    cont.add_argument("--timeline-prompt", dest="timeline_prompt",
                      help="override the timeline extraction prompt")
    cont.add_argument("--continuity-prompt", dest="continuity_prompt",
                      help="override the continuity check prompt")
    cont.add_argument("--review-prompt", dest="review_prompt",
                      help="override the whole-manuscript baseline review prompt")
    cont.add_argument("--include-timeline", action="store_true",
                      help="extract per-chapter timeline entries alongside story notes and pass them into continuity checking")
    cont.add_argument("--skip-whole", action="store_true",
                      help="skip the whole-manuscript review baseline")
    cont.add_argument("--skip-incremental", action="store_true",
                      help="skip the one-chapter incremental update measurement")
    cont.add_argument("--trials", type=int, default=1,
                      help="number of trials per case (default: 1)")
    cont.add_argument("--seed-step", type=int, default=None,
                      help="deterministic seed increment between trials (default: 1)")
    cont.add_argument("--seed-offsets", default=None,
                      help="comma-separated per-trial seed offsets from base seed (e.g. 0,17,42)")

    pair = sub.add_parser("pair", help="keep a chat model and a reviewer loaded together")
    pair.add_argument("chat")
    pair.add_argument("reviewer")
    pair.add_argument("--review-case", required=True)

    sus = sub.add_parser("sustained", help="review one case repeatedly while sampling power and heat")
    sus.add_argument("config")
    sus.add_argument("--case", required=True)
    sus.add_argument("--minutes", type=float, default=10)

    judge = sub.add_parser("judge", help="score result outputs with a judge configuration")
    judge.add_argument("config")
    judge.add_argument("results", nargs="+", type=Path)
    judge.add_argument("--force", action="store_true")

    resc = sub.add_parser("rescore", help="recompute automatic scores from raw output")
    resc.add_argument("results", nargs="+", type=Path)

    rep = sub.add_parser("report", help="summarize result files as Markdown tables")
    rep.add_argument("results", nargs="*", type=Path)
    rep.add_argument("--split", choices=cases_mod.SPLITS)
    rep.add_argument("--suite", choices=cases_mod.SUITES)
    rep.add_argument("--task", choices=cases_mod.TASKS + ("pause-agents",))

    cmp_p = sub.add_parser("compare", help="diff a candidate result summary against a baseline and flag regressions")
    cmp_p.add_argument("baseline", help="baseline result JSON path or named baseline from baselines.json")
    cmp_p.add_argument("candidate", type=Path, help="candidate result JSON path")
    cmp_p.add_argument("--split", choices=cases_mod.SPLITS)
    cmp_p.add_argument("--suite", choices=cases_mod.SUITES)
    cmp_p.add_argument("--task", choices=cases_mod.TASKS + ("pause-agents",))
    cmp_p.add_argument("--mode", choices=CONTINUITY_PHASES, default=None,
                       help="filter continuity comparison to one phase (whole, chain, or incremental)")
    cmp_p.add_argument("--max-pass-rate-drop", type=float, default=None,
                       help="maximum allowed pass-rate drop (0..1, default: 0.05)")
    cmp_p.add_argument("--max-pass-pow-k-drop", type=float, default=None,
                       help="maximum allowed pass^k drop (0..1, default: 0.05)")
    cmp_p.add_argument("--max-case-pass-to-fail", type=int, default=None,
                       help="maximum allowed baseline-passing cases flipping to fail (default: 0)")
    cmp_p.add_argument("--max-recall-drop", type=float, default=None,
                       help="maximum allowed planted-recall drop (0..1, default: 0.05)")
    cmp_p.add_argument("--max-false-alarm-increase", type=float, default=None,
                       help="maximum allowed false-alarm increase (default: 0)")
    cmp_p.add_argument("--max-anchor-drop", type=float, default=None,
                       help="maximum allowed quote-anchoring drop (0..1, default: 0.02)")
    cmp_p.add_argument("--max-grounded-drop", type=float, default=None,
                       help="maximum allowed conversation quote-grounding drop (0..1, default: 0.02)")
    cmp_p.add_argument("--max-judge-drop", type=float, default=None,
                       help="maximum allowed judge-mean drop on the 1..5 scale (default: 0.2)")
    cmp_p.add_argument("--max-latency-ratio", type=float, default=None,
                       help="maximum allowed candidate/baseline latency ratio (default: 1.25)")
    cmp_p.add_argument("--max-token-ratio", type=float, default=None,
                       help="maximum allowed candidate/baseline token ratio (default: 1.25)")
    cmp_p.add_argument("--allow-partial", action="store_true",
                       help="allow comparing when the candidate omits some baseline cases")
    cmp_p.add_argument("--allow-unjudged", action="store_true",
                       help="skip the judge-score gate when comparing an unjudged candidate against a judged baseline")
    cmp_p.add_argument("--json", action="store_true", dest="as_json",
                       help="emit machine-readable JSON instead of Markdown tables")

    insp = sub.add_parser("inspect", help="render local raw transcripts and grader diagnostics for result files")
    insp.add_argument("results", nargs="+", type=Path)
    insp.add_argument("--case", action="append", dest="case_ids",
                      help="filter to one or more case ids (repeatable)")
    insp.add_argument("--failures-only", action="store_true",
                      help="show only items that failed deterministic pass checks")
    insp.add_argument("--thinking", action="store_true",
                      help="include raw model thinking traces when present")
    insp.add_argument("--mode", choices=CONTINUITY_MODES, default=None,
                      help="filter continuity runs to one phase (whole, chain, or incremental)")

    ver = sub.add_parser("verify-cases", help="verify every case's synthetic reference solution against scoring.py")
    ver.add_argument("--case", action="append", dest="case_ids",
                     help="verify only the named case id(s)")
    ver.add_argument("--task", choices=cases_mod.TASKS + ("pause-agents",))
    ver.add_argument("--split", choices=cases_mod.SPLITS)
    ver.add_argument("--suite", choices=cases_mod.SUITES)

    cal = sub.add_parser("calibrate", help="export blind spot-check samples and compute human-to-judge agreement")
    cal_sub = cal.add_subparsers(dest="cal_command", required=True)
    cal_exp = cal_sub.add_parser("export", help="export a small blind sample of local outputs to .local/evals/calibration/")
    cal_exp.add_argument("results", nargs="+", type=Path)
    cal_exp.add_argument("--sample", type=int, default=8, help="maximum outputs in the blind sample (default: 8)")
    cal_exp.add_argument("--seed", type=int, default=66, help="shuffle seed for reproducible sampling")
    cal_exp.add_argument("--split", choices=cases_mod.SPLITS)
    cal_exp.add_argument("--task", choices=cases_mod.TASKS + ("pause-agents",))
    cal_exp.add_argument("--out-dir", type=Path, default=REPO / ".local" / "evals" / "calibration")
    cal_exp.add_argument("--name", default=None, help="optional filename slug for the blind sheet and key")

    cal_score = cal_sub.add_parser("score", help="compute human-to-judge agreement from a filled blind sheet or JSON ratings")
    cal_score.add_argument("ratings", type=Path)
    cal_score.add_argument("--key", type=Path, default=None, help="companion *-key.json path (inferred by default)")
    cal_score.add_argument("--json-out", type=Path, default=None, help="optional path to write sanitized agreement JSON")
    return p


def _parse_seed_args(trials: int, seed_step: Optional[int],
                     seed_offsets_raw: Optional[str]) -> Optional[List[int]]:
    if seed_step is not None and seed_offsets_raw is not None:
        raise ConfigError("use either --seed-step or --seed-offsets, not both")
    offsets: Optional[List[int]] = None
    if seed_offsets_raw is not None:
        parts = [p.strip() for p in seed_offsets_raw.split(",") if p.strip()]
        if not parts:
            raise ConfigError("--seed-offsets must be a comma-separated list of integers")
        try:
            offsets = [int(p) for p in parts]
        except ValueError:
            raise ConfigError(f"invalid --seed-offsets {seed_offsets_raw!r}: expected integers") from None
    resolve_seed_offsets(trials, seed_step=1 if seed_step is None else seed_step, seed_offsets=offsets)
    return offsets


def _parse_prompt_overrides(specs: Optional[List[str]], chosen: List[cases_mod.Case],
                            explicit_task: Optional[str], templates) -> dict:
    overrides = {}
    tasks = sorted({c.task for c in chosen})
    for spec in specs or []:
        if "=" in spec:
            task_name, prompt_name = spec.split("=", 1)
            if task_name == "pause-agents":
                if prompt_name not in templates:
                    raise ConfigError(
                        f"unknown prompt {prompt_name!r}; available: {', '.join(sorted(templates))}"
                    )
                for agent_task in cases_mod.PAUSE_AGENTS:
                    overrides[agent_task] = prompt_name
                continue
            if task_name not in cases_mod.TASKS:
                raise ConfigError(f"unknown task {task_name!r} in --prompt {spec!r}")
        else:
            single_task = explicit_task if explicit_task and explicit_task != "pause-agents" else ""
            task_name = single_task or (tasks[0] if len(tasks) == 1 else "")
            if not task_name:
                raise ConfigError(
                    f"--prompt {spec!r} is ambiguous across tasks {', '.join(tasks)}; "
                    f"use --task or --prompt TASK={spec}"
                )
            prompt_name = spec
        if prompt_name not in templates:
            raise ConfigError(
                f"unknown prompt {prompt_name!r}; available: {', '.join(sorted(templates))}"
            )
        overrides[task_name] = prompt_name
    return overrides


def main(argv: Optional[List[str]] = None, runtime=None, out=None, err=None) -> int:
    out = out or print
    err = err or (lambda message: print(message, file=sys.stderr))
    args = _parser().parse_args(argv)
    try:
        all_cases = cases_mod.load_cases(args.cases_dir)
        by_id = {c.id: c for c in all_cases}
        templates = load_templates(args.prompts_dir)
        configs = load_configs(args.configs)
        validate_config_prompts(configs, templates)
    except (cases_mod.CaseError, PromptError, ConfigError) as error:
        err(f"writer_evals: {error}")
        return 2

    def config(name: str):
        if name not in configs:
            raise ConfigError(f"unknown config '{name}'; see: python3 -m writer_evals list")
        return configs[name]

    case_suites = {c.id: c.suite for c in all_cases}

    if args.command == "list":
        for c in configs.values():
            prompts = ", ".join(f"{t}={c.task(t)['prompt']}" for t in CONFIG_TASKS)
            out(f"config {c.name}: {c.model} ({prompts})")
        for t in templates.values():
            out(f"prompt {t.name}: {t.digest}")
        listed = cases_mod.select(all_cases, task=args.task, split=args.split, suite=args.suite)
        for c in listed:
            out(f"case {c.id}: {c.task}, {c.length}, {c.words} words, {c.split}, {c.suite}")
        return 0
    if args.command == "report":
        paths = args.results or sorted(args.results_dir.glob("*.json"))
        if not paths:
            err("writer_evals: no result files")
            return 2
        text = report(
            paths, split=args.split, task=args.task, suite=args.suite, case_suites=case_suites
        ).rstrip("\n")
        if not text:
            err("writer_evals: no matching results")
            return 2
        out(text)
        return 0
    if args.command == "compare":
        try:
            baseline_path, baseline_entry, default_th = resolve_baseline(args.baseline, args.baselines)
            merged_th: dict = {}
            if isinstance(default_th, dict):
                merged_th.update(default_th)
            if isinstance(baseline_entry, dict) and isinstance(baseline_entry.get("thresholds"), dict):
                merged_th.update(baseline_entry["thresholds"])
            thresholds = CompareThresholds.from_dict(merged_th)
            cli_overrides = {
                "max_pass_rate_drop": args.max_pass_rate_drop,
                "max_pass_pow_k_drop": args.max_pass_pow_k_drop,
                "max_case_pass_to_fail": args.max_case_pass_to_fail,
                "max_recall_drop": args.max_recall_drop,
                "max_false_alarm_increase": args.max_false_alarm_increase,
                "max_anchor_drop": args.max_anchor_drop,
                "max_grounded_drop": args.max_grounded_drop,
                "max_judge_drop": args.max_judge_drop,
                "max_latency_ratio": args.max_latency_ratio,
                "max_token_ratio": args.max_token_ratio,
            }
            for field_name, val in cli_overrides.items():
                if val is not None:
                    setattr(thresholds, field_name, val)
            eff_suite = args.suite or (
                baseline_entry.get("suite") if isinstance(baseline_entry, dict) else None
            )
            eff_split = args.split or (
                baseline_entry.get("split") if isinstance(baseline_entry, dict) else None
            )
            eff_task = args.task or (
                baseline_entry.get("task") if isinstance(baseline_entry, dict) else None
            )
            eff_mode = args.mode or (
                baseline_entry.get("mode") if isinstance(baseline_entry, dict) else None
            )
            comparison = compare_results(
                baseline_path,
                args.candidate,
                split=eff_split,
                suite=eff_suite,
                task=eff_task,
                mode=eff_mode,
                case_suites=case_suites,
                thresholds=thresholds,
                allow_partial=args.allow_partial,
                allow_unjudged=args.allow_unjudged,
            )
        except CompareError as error:
            err(f"writer_evals: {error}")
            return 2
        if args.as_json:
            import json
            out(json.dumps(comparison, indent=2))
        else:
            out(format_comparison(comparison).rstrip("\n"))
        return 0 if comparison["passed"] else 1
    if args.command == "rescore":
        env = Environment(runtime=None, templates=templates,
                          cases_digest=cases_mod.tree_digest(args.cases_dir), results_dir=args.results_dir,
                          raw_dir=args.raw_dir, repo_root=REPO, log=out)
        out(f"rescored {rescore(env, args.results, by_id)} outputs")
        return 0
    if args.command == "inspect":
        try:
            text = inspect_results(
                args.results,
                by_id,
                args.raw_dir,
                case_ids=args.case_ids,
                failures_only=args.failures_only,
                show_thinking=args.thinking,
                mode=args.mode,
            )
        except InspectError as error:
            err(f"writer_evals: {error}")
            return 2
        out(text.rstrip("\n"))
        return 0
    if args.command == "verify-cases":
        try:
            chosen = cases_mod.select(all_cases, args.case_ids, args.task, args.split, args.suite)
        except cases_mod.CaseError as error:
            err(f"writer_evals: {error}")
            return 2
        if not chosen:
            err("writer_evals: no cases match")
            return 2
        verifications = verify_cases(chosen, require_reference=True)
        out(format_verification_report(verifications).rstrip("\n"))
        return 0 if all(v.passed for v in verifications) else 1
    if args.command == "calibrate":
        try:
            if args.cal_command == "export":
                blind_path, key_path = export_spot_check(
                    args.results, by_id, args.raw_dir, args.out_dir,
                    sample_size=args.sample, seed=args.seed,
                    split=args.split, task=args.task, name=args.name,
                )
                out(f"wrote blind sheet {blind_path}")
                out(f"wrote key {key_path}")
            elif args.cal_command == "score":
                out(score_spot_check(args.ratings, key_path=args.key, json_out=args.json_out).rstrip("\n"))
        except CalibrationError as error:
            err(f"writer_evals: {error}")
            return 2
        return 0

    def make_env(cfg_runtime: str) -> Environment:
        chosen_runtime = runtime
        if chosen_runtime is None:
            if cfg_runtime == "service":
                chosen_runtime = ServiceRuntime(args.service_url or service_url_from_env())
            elif cfg_runtime == "proxy":
                chosen_runtime = ProxyRuntime(
                    args.proxy_url or proxy_url_from_env(),
                    api_key=proxy_api_key_from_env(),
                )
            else:
                chosen_runtime = OllamaRuntime(args.ollama_url or ollama_url_from_env())
        return Environment(runtime=chosen_runtime, templates=templates,
                           cases_digest=cases_mod.tree_digest(args.cases_dir),
                           results_dir=args.results_dir, raw_dir=args.raw_dir, repo_root=REPO, log=out)

    try:
        if args.command == "run":
            chosen = cases_mod.select(all_cases, args.case_ids, args.task, args.split, args.suite)
            if not args.case_ids and not args.task:
                chosen = [c for c in chosen if c.task in cases_mod.BASE_RUN_TASKS]
            if not chosen:
                err("writer_evals: no cases match")
                return 2
            overrides = _parse_prompt_overrides(args.prompts, chosen, args.task, templates)
            seed_offsets = _parse_seed_args(args.trials, args.seed_step, args.seed_offsets)
            think_override = {"true": True, "false": False}.get(args.think, args.think)
            for name in args.config:
                cfg = config(name).with_prompts(overrides, think_override=think_override)
                out(f"wrote {run_config(make_env(cfg.runtime), cfg, chosen, trials=args.trials, seed_step=args.seed_step, seed_offsets=seed_offsets)}")
        elif args.command == "continuity":
            chosen = cases_mod.select(all_cases, args.case_ids, "continuity", args.split, args.suite)
            if not chosen:
                err("writer_evals: no continuity cases match")
                return 2
            overrides = {}
            for task_name, prompt_name in (
                ("story-notes", args.extract_prompt),
                ("timeline", args.timeline_prompt),
                ("continuity", args.continuity_prompt),
                ("review", args.review_prompt),
            ):
                if prompt_name:
                    if prompt_name not in templates:
                        raise ConfigError(
                            f"unknown prompt {prompt_name!r}; available: {', '.join(sorted(templates))}"
                        )
                    overrides[task_name] = prompt_name
            include_timeline = bool(args.include_timeline or args.timeline_prompt)
            seed_offsets = _parse_seed_args(args.trials, args.seed_step, args.seed_offsets)
            for name in args.config:
                cfg = config(name).with_prompts(overrides)
                out(f"wrote {run_continuity(make_env(cfg.runtime), cfg, chosen, include_whole=not args.skip_whole, include_incremental=not args.skip_incremental, include_timeline=include_timeline, trials=args.trials, seed_step=args.seed_step, seed_offsets=seed_offsets)}")
        elif args.command == "pair":
            chat_cases = cases_mod.select(all_cases, task="conversation", split="tune")
            chat_cfg = config(args.chat)
            out(f"wrote {run_pair(make_env(chat_cfg.runtime), chat_cfg, config(args.reviewer), chat_cases, by_id[args.review_case])}")
        elif args.command == "sustained":
            cfg = config(args.config)
            out(f"wrote {run_sustained(make_env(cfg.runtime), cfg, by_id[args.case], args.minutes)}")
        elif args.command == "judge":
            cfg = config(args.config)
            out(f"judged {judge_results(make_env(cfg.runtime), cfg, args.results, by_id, args.force)} outputs")
    except (ConfigError, RuntimeUnavailable, cases_mod.CaseError) as error:
        err(f"writer_evals: {error}")
        return 2
    except KeyError as error:
        err(f"writer_evals: unknown case {error}")
        return 2
    except GenerationFailed as error:
        err(f"writer_evals: {error}")
        return 1
    return 0

