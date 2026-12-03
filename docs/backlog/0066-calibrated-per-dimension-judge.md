---
title: Calibrate per-dimension LLM judges against human spot-checks
description: Split monolithic judge prompts into isolated per-dimension rubrics with concrete anchors and an unknown escape hatch, extend judging to continuity runs, add cross-family judge checks, and restore periodic human calibration.
author: Tim Park
ms.date: 2026-12-01
ms.topic: reference
subsystems:
  - evals
estimated_reading_time: 2
---

## Story

As the maintainer, I want LLM judges to grade one clearly anchored criterion
at a time, abstain when information is insufficient, cover continuity and
background-agent runs, and stay calibrated against human spot-checks, so that
automated sweeps do not optimize for uncalibrated judge biases.

## Context

[ADR 0010](../adrs/0010-pair-writing-models.md) documented that the
maintainer and the single judge model (`qwen3.8-flash-next:125b-mlx`) agreed
on little: the judge rewarded brevity and restraint, while the maintainer
valued coverage. Item 46 removed offline blind sheets in favor of LLM
judging during sweeps and deferred human feedback to in-app comparisons in
[backlog 55](./0055-compare-models-in-use.md), which lands only after all
fifteen background agents are measured and tuned (after item 48's first five
in [ADR 0010](../adrs/0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02))
in [backlog 35](./0035-service-background-review.md),
[backlog 63](./0063-remaining-background-agent-evals.md), and
[backlog 49](./0049-story-notes-continuity.md) through
[backlog 53](./0053-writer-rules.md).

In addition, [judge.py](../../evals/writer_evals/judge.py) currently grades
`usefulness`, `grounding`, and `restraint` in a single combined JSON call
using [judge-conversation.txt](../../evals/prompts/judge-conversation.txt)
and [judge-review.txt](../../evals/prompts/judge-review.txt), has no
abstain or `unknown` escape hatch, skips `kind == "continuity"` runs, and
relies on a single Qwen-family judge that may exhibit family self-preference
when scoring `qwen3.8-27b-mlx`.

## Scope

* Replace combined multi-criterion judge calls with isolated per-dimension
  judge prompts (one call per criterion such as `usefulness`, `grounding`,
  `restraint`, and coverage where applicable), with concrete behavioral
  anchors for every score level from 1 to 5 and an explicit `unknown`
  response when the judge cannot verify a criterion from the given context.
* Extend [judge.py](../../evals/writer_evals/judge.py) and
  [report.py](../../evals/writer_evals/report.py) to judge `continuity` runs
  and future per-agent review outputs alongside `run` results, recording
  per-dimension scores and `unknown` counts separately rather than collapsing
  them to one unweighted mean alone.
* Support running a second judge from a different model family (a non-Qwen
  local judge, or a cloud frontier judge once
  [backlog 45](./0045-cloud-model-proxy.md) runs) and reporting inter-judge
  agreement so family self-preference is visible.
* Add a lightweight human spot-check calibration workflow (exporting a small
  blind sample of outputs to `.local/evals/`, ingesting human ratings, and
  computing human-to-judge agreement metrics such as rank correlation and
  exact/adjacent agreement) without reintroducing full-corpus manual grading.
* Calibrate the updated judge prompts against a small maintainer spot-check
  on current conversation and review outputs, record the calibration result
  in [ADR 0010](../adrs/0010-pair-writing-models.md), and document the
  calibration cadence in [evals/README.md](../../evals/README.md).
* Add unit tests in [evals/tests/](../../evals/tests/) for per-dimension
  judging, `unknown` handling, continuity judging, agreement metrics, and
  backward compatibility with earlier committed summaries.

## Acceptance criteria

* [ ] Judge prompts score one criterion per call with explicit 1 to 5 rubric
  anchors and an `unknown` option, and `judge` works on both `run` and
  `continuity` summaries.
* [ ] `report` surfaces per-dimension judge scores, `unknown` counts, and
  multi-judge agreement when more than one judge has scored a run.
* [ ] A lightweight blind spot-check calibration command computes human and
  judge agreement locally without committing raw model output.
* [ ] A first calibration pass is documented in
  [ADR 0010](../adrs/0010-pair-writing-models.md), showing whether the
  revised rubrics align with maintainer expectations on coverage versus
  restraint.
* [ ] `tools/check` exits 0 without Ollama, models, or network access.

## Prerequisites

None.
