---
title: Separate capability and regression suites with baseline diffing
description: Graduate saturated tasks into a pinned regression suite with automated baseline diffing, and add harder capability cases to restore headroom for measuring model and prompt improvements.
author: Tim Park
ms.date: 2026-12-01
ms.topic: reference
subsystems:
  - evals
estimated_reading_time: 2
---

## Story

As the maintainer, I want a regression suite that catches backsliding against
pinned baselines and a separate capability suite with harder tasks, so that
saturated evals do not mask real improvements or allow silent regressions.

## Context

[evals/cases/](../../evals/cases/) separates `tune` and `holdout` splits to
prevent prompt overfitting, but does not distinguish regression tasks
(expected to pass near 100 percent) from capability tasks (hard problems that
leave a hill to climb). Several existing tasks are already approaching or at
saturation in [ADR 0010](../adrs/0010-pair-writing-models.md): holdout
conversation judge scores reached 4.9 to 5.0 out of 5, quote grounding hit
100 percent on holdout, review JSON validity is 6/6 across nearly every
model, and four-chapter continuity chaining reached 12/12 disconnects on
`muse-glimmer-30b-mlx`.

Without graduating saturated cases into a regression gate and introducing
harder capability cases, new models and prompt iterations lose signal while
changes to `service/prompts/` or `writer-agent` lack an automated regression
diff against committed baselines.

## Scope

* Add a `suite` field (`regression` or `capability`) to the case schema in
  [cases.py](../../evals/writer_evals/cases.py) and `--suite` filtering to
  `list`, `run`, `continuity`, and `report` in
  [cli.py](../../evals/writer_evals/cli.py), preserving orthogonal `tune` and
  `holdout` splits.
* Graduate currently saturated tasks into the `regression` suite and record
  pinned baseline expectations (or reference summaries) for them.
* Add a `compare` subcommand to [cli.py](../../evals/writer_evals/cli.py)
  that compares candidate result summaries against a baseline summary, flags
  regressions in pass rate, `pass^k`, planted recall, false alarms, quote
  anchoring, judge scores, and latency/token budgets, and exits nonzero when
  a regression threshold is breached.
* Add harder synthetic `capability` cases across both `tune` and `holdout`
  splits where current local models still have headroom to improve, including
  a longer multi-chapter continuity manuscript (closer to 12,000 to 19,000
  words across 8 or more chapters), subtler cross-chapter contradictions
  (such as implied timeline arithmetic or indirect character knowledge), and
  deeper craft/subtext conversation questions.
* Document the graduation policy (when a capability case moves to
  `regression` and how saturation is monitored) in
  [evals/README.md](../../evals/README.md).
* Add unit tests in [evals/tests/](../../evals/tests/) for suite filtering
  and `compare` regression detection.

## Acceptance criteria

* [ ] Cases declare `suite` (`regression` or `capability`), and `list`,
  `run`, `continuity`, and `report` filter cleanly by `--suite`.
* [ ] `python3 -m writer_evals compare <baseline> <candidate>` reports metric
  deltas and exits nonzero on configured regressions in quality, false
  alarms, or latency/token budgets.
* [ ] New harder synthetic `capability` cases (including a longer
  multi-chapter continuity case and subtler contradictions) are committed
  with both `tune` and `holdout` coverage and verified reference solutions.
* [ ] `tools/check` exits 0 without Ollama, models, or network access.

## Prerequisites

* [Run multi-trial evals and report pass@k and pass^k](./0065-multi-trial-eval-reliability.md)
