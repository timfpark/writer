---
title: Compare background reviews and track implicit outcomes
description: Extend blind A/B trials to background reviews varying the model, prompt, or both, and record durable zero-prose implicit act, dismiss, and suggestion-adoption statistics per variant.
author: Tim Park
ms.date: 2026-12-04
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 2
---

## Story

As a writer, I want to run blind A/B trials on background reviews (varying
the model, the prompt, or both) and gather passive act, dismiss, and
suggestion-adoption statistics across my work, so that real-use data covers
background agents as well as conversation without extra clicks.

## Context

[Backlog 55](./0055-compare-models-in-use.md) builds the multi-prompt
catalog, opt-in A/B trial engine, zero-prose statistics store in
`AgentStore`, webapp summary view, and `evals/` export, starting with
explicit blind A/B choices in `Chat`.

Background review adds two distinct needs that fit cleanly on top of that
foundation:

* Side-by-side blind comparison of two background-review finding sets
  without colliding passage underlines in the editor, keeping only the
  chosen set active once the writer picks A, B, or tie.
* Implicit real-use evidence collected continuously outside explicit A/B
  prompts: which background findings a writer acts on (edits the cited
  passage) versus dismisses, and how often a writer keeps, edits, or
  discards a conversation reply's suggestion, persisted as durable
  zero-prose counters keyed by `(model, promptName, promptDigest)` so counts
  survive finding cleanup and dismissal undo.

As with [backlog 55](./0055-compare-models-in-use.md) and
[ADR 0014](../adrs/0014-agent-conversations.md), manuscript and message
text never leave the machine and are never stored with statistics or
exports.

## Scope

* Extend backlog 55's opt-in A/B trial configuration and execution engine to
  background reviews (short-pause review and chapter-settled review),
  allowing the challenger to vary the model, the prompt, or both, enforcing
  host-memory limits for two-model pairs while allowing same-model
  prompt-only trials, and showing time and battery cost.
* Present sampled background-review results side by side in randomized blind
  order without revealing model or prompt identity and without overlapping
  editor underlines, record the writer's choice (A, B, or tie), and keep only
  the chosen finding set active in the document.
* Add durable zero-prose implicit outcome counters in `AgentStore` (covered
  by `agent_conformance_tests!` and `AgentStateDump` copy/migration), keyed
  by `(model, promptName, promptDigest)` and agent or mode: background
  findings acted on versus dismissed, and conversation suggestions kept,
  edited, or discarded.
* Extend backlog 55's webapp statistics summary and zero-prose `evals/`
  `report` export to include background-review A/B matchups, latency, act
  and dismiss rates, and conversation suggestion outcomes, and let the
  writer adopt a winning review model or prompt from the summary.
* Add service, webapp, and browser tests with the fake provider covering
  model-only, prompt-only, and combined background-review A/B trials,
  randomized blind presentation, implicit outcome tracking across finding
  lifecycles, and assertions that zero text is stored or exported.

## Acceptance criteria

* [ ] A writer can configure an opt-in background-review A/B trial varying
  the model, the prompt, or both; sampled reviews show two blind finding
  sets side by side in randomized order, record the writer's choice (A, B,
  or tie), and keep only the chosen set active.
* [ ] Durable zero-prose implicit counters record finding act versus dismiss
  counts and conversation suggestion keep, edit, or discard counts per
  `(model, prompt)` variant without storing document or message text.
* [ ] The statistics summary and zero-prose `evals/` export surface
  background-review A/B results alongside implicit outcome rates, and let
  the writer adopt a winning review model or prompt.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Compare conversation models and prompts while writing](./0055-compare-models-in-use.md)
