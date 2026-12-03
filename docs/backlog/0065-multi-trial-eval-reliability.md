---
title: Run multi-trial evals and report pass@k and pass^k
description: Extend the evaluation harness to run multiple trials per case across seeds, evaluate explicit pass thresholds, and report pass@k, pass^k, and metric variance.
author: Tim Park
ms.date: 2026-12-01
ms.topic: reference
subsystems:
  - evals
estimated_reading_time: 2
---

## Story

As the maintainer, I want the evaluation harness to run multiple trials per
case and report `pass@k` and `pass^k`, so that model and prompt comparisons
separate real gains from run-to-run variance and measure consistency where
writers expect zero false alarms.

## Context

[ADR 0010](../adrs/0010-pair-writing-models.md) measured every configuration
with a single trial per case (`k=1`) using a fixed `seed` of `39` in
[configs.json](../../evals/configs.json), and noted that repeating four
configurations moved throughput by up to 25 percent. Even with a fixed seed,
local GPU inference and cloud APIs are non-deterministic, and a single seed
hides whether a prompt wins by luck or holds up consistently.

In Writer's background review, a single false alarm on a coherent draft
erodes trust, so consistency across repeated trials (`pass^k`) matters
directly alongside capability (`pass@k`). Adding multi-trial execution ahead
of [backlog 35](./0035-service-background-review.md) and
[backlog 63](./0063-remaining-background-agent-evals.md) (after item 48's
single-trial baseline in
[ADR 0010](../adrs/0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02))
ensures the background agents are evaluated on reliable multi-trial signals
rather than single-run noise.

## Scope

* Add a `--trials <k>` flag (defaulting to `1` for fast iteration) and
  configurable per-trial seed offsets to `run` and `continuity` in
  [cli.py](../../evals/writer_evals/cli.py) and
  [runner.py](../../evals/writer_evals/runner.py).
* Isolate raw outputs per trial under `.local/evals/raw/<run-id>/` so
  [judge.py](../../evals/writer_evals/judge.py) and `rescore` can score and
  recompute every trial cleanly without overwriting earlier trials.
* Define explicit, deterministic per-case pass criteria in
  [scoring.py](../../evals/writer_evals/scoring.py) (for example: valid JSON,
  all anchors resolved, planted-issue recall threshold, and zero false alarms
  on `expectNone` controls) while preserving partial-credit metrics.
* Compute and record per-case `pass@k`, `pass^k`, trial pass rate, and
  latency/score dispersion (such as median and range or interquartile range)
  in result summaries and [report.py](../../evals/writer_evals/report.py),
  maintaining backward compatibility with existing single-trial summaries in
  [evals/results/](../../evals/results/).
* Document when to use `k=1` (fast prompt iteration) versus `k>=3` (finalist
  and holdout comparisons) in [evals/README.md](../../evals/README.md).
* Add unit tests in [evals/tests/](../../evals/tests/) covering multi-trial
  execution, seed variation, `pass@k` and `pass^k` math, rescoring, and
  backward-compatible reporting against `FakeRuntime`.

## Acceptance criteria

* [ ] `python3 -m writer_evals run` and `continuity` accept `--trials <k>`,
  vary seeds deterministically across trials, and store per-trial raw outputs
  without collisions.
* [ ] Result summaries and `python3 -m writer_evals report` display `pass@k`,
  `pass^k`, and variance metrics for multi-trial runs while continuing to
  render all existing committed single-trial summaries without error.
* [ ] Coherent control cases fail a trial on any `expectNone` false alarm,
  making `pass^k` directly reflect zero-false-alarm reliability.
* [ ] Unit tests in [evals/tests/](../../evals/tests/) verify multi-trial
  scoring, rescoring, and reporting offline.
* [ ] `tools/check` exits 0 without Ollama, models, or network access.

## Prerequisites

None.
