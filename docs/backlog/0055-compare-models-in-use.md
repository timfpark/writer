---
title: Compare conversation models and prompts while writing
description: Add a multi-prompt catalog, opt-in blind side-by-side Chat A/B trials varying the model, prompt, or both, zero-prose per-variant statistics, winner adoption, and evals export.
author: Tim Park
ms.date: 2026-12-04
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 3
---

## Story

As a writer, I want to run blind A/B trials on conversation replies that
vary the model, the prompt, or both on my own work and build statistics over
time, so that I can see which model and prompt combinations work best and
adopt the winners.

## Context

The [model ADR](../adrs/0010-pair-writing-models.md) chose the first models
and prompts from synthetic cases, a judge model, and a small blind sheet. It
is the first decision, not the last: open-weight models improve regularly,
prompts evolve as writers use the pair writer, and the `evals/` harness
reruns the same cases to screen candidates. Item 57 lets the writer switch
models by hand, and [ADR 0013](../adrs/0013-pair-writing-agent-architecture.md)
loads named `[system]` / `[user]` prompt templates from `service/prompts/`
or `WRITER_PROMPTS_DIR` with `<name>@<digest>` versions. Synthetic cases
alone cannot show how a model or prompt serves a writer's own work over
weeks, and the maintainer's blind scores found that writers may value
coverage more than the judge does.

Starting with explicit blind A/B comparisons in `Chat` delivers clean,
unambiguous preference data quickly while establishing the prompt catalog,
zero-prose statistics store, summary view, and `evals/` export. Extending
the same engine to background-review A/B trials and implicit act, dismiss,
and suggestion-adoption tracking follows in
[backlog 71](./0071-review-ab-and-implicit-outcomes.md).

[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) defines how
models and prompt templates are configured and how `writer-agent` runs them,
and [ADR 0014](../adrs/0014-agent-conversations.md) defines `AgentStore`,
`AgentSettings`, and the `AuditRecord` fields (`model` and `promptDigest`)
they attach to. Manuscript text never leaves the machine, and nothing here
commits or sends it.

## Scope

* Extend `PromptRegistry` and `AgentSettings` to discover and list available
  named `[system]` / `[user]` prompt templates (committed templates in
  `service/prompts/` plus any templates loaded from `WRITER_PROMPTS_DIR`)
  with their `<name>@<digest>` versions, and persist runtime per-mode prompt
  selection alongside item 57's model overrides.
* Add an opt-in A/B trial configuration for conversation replies: pair the
  active `(model, prompt)` baseline with a challenger that varies the model
  (from item 57's Ollama catalog), the prompt (from the prompt catalog), or
  both, over a writer-set sampling share, trial count, or period.
* On sampled chat turns, run both baseline and challenger sequentially under
  the GPU execution permit, show the two replies side by side in randomized
  A/B order without revealing model names or prompt names and digests, and
  record whether the writer prefers A, prefers B, or marks a tie (neither).
  Commit only the chosen reply (or the baseline on a tie) into thread
  history so follow-up turns stay coherent and KV-cached. Keep trials short,
  refuse a two-model trial whose models do not fit in host memory together,
  allow prompt-only trials on the same resident model without requiring
  memory for a second model, and show time and battery cost.
* Persist zero-prose A/B statistics in `AgentStore` (covered by
  `agent_conformance_tests!` and `AgentStateDump` copy/migration), keyed by
  `(model, promptName, promptDigest)` and head-to-head A/B matchup: blind
  trial wins, losses, ties, sample counts, win rates, and response latency
  (time to first token and total duration). Store only counts, identifiers,
  timings, and choices, never manuscript, prompt-body, or message text.
* Show a statistics summary in the webapp per `(model, prompt)` variant and
  per A/B trial (win/loss/tie counts, win rates, sample sizes, and speed),
  and let the writer adopt a winning model (through item 57's persisted
  settings) or winning prompt from the summary.
* Let the maintainer export the statistics summary, with no text, in a
  format the harness's `report` command can read beside its synthetic runs,
  so model and prompt decisions can cite real-use statistics.
* Document the cycle in `evals/README.md`: screen candidate models and
  prompts on the harness's cases, A/B trial the leaders in real use to build
  statistics, then amend the model ADR.
* Add service, webapp, and browser tests with the fake provider covering
  model-only, prompt-only, and combined model-and-prompt Chat A/B trials,
  randomized blind presentation, committing only the chosen reply into
  thread history, statistics aggregation, and assertions that no text is
  stored or exported with a preference or count.

## Acceptance criteria

* [ ] A writer can list available prompt templates, switch the active prompt
  at runtime, and configure an opt-in Chat A/B trial varying the model, the
  prompt, or both.
* [ ] Sampled chat turns show two blind replies side by side in randomized
  order, record the writer's choice (A, B, or tie), keep only the chosen
  reply in thread history, and stop when the trial share, count, or period
  ends.
* [ ] Prompt-only trials on the same model run without requiring memory for
  a second model, while two-model trials refuse pairs that exceed host
  memory.
* [ ] The summary reports head-to-head A/B wins, losses, ties, win rates,
  sample counts, and latency per `(model, prompt)` variant, lets the writer
  adopt a winning model or prompt, and exports zero document or message
  text.
* [ ] `evals/README.md` describes how candidate models and prompts are
  screened and A/B trialed.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
