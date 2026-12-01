---
title: Add multi-turn and stateful service evals through ServiceRuntime
description: Extend ServiceRuntime evaluations beyond single-turn completions to test multi-turn conversations, 19,000-word reading and history budgets, finding-to-chat handoffs, edit and dismissal lifecycles, and clean per-trial isolation.
author: Tim Park
ms.date: 2026-12-01
ms.topic: reference
subsystems:
  - evals
  - service
estimated_reading_time: 3
---

## Story

As the maintainer, I want service-level evaluations that exercise multi-turn
conversations and stateful editing workflows through the real `writer-server`
API, so that evals test the agent harness and model working together under
the conditions writers actually experience.

## Context

[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) and
[backlog 12](./0012-first-pair-writing-agent.md) introduce a `ServiceRuntime`
HTTP/SSE adapter so [evals/](../../evals/) calls the real
service rather than Ollama directly, and
[backlog 35](./0035-service-background-review.md) adds pause-triggered
background review, quietness gates, density caps, and dismissals.

All seventeen existing conversation cases in
[evals/cases/](../../evals/cases/) are single-turn. Real pair writing in
Writer is multi-turn and stateful: writers ask follow-up questions in a
thread, push back on advice, add documents mid-thread, open chat from a
background finding, edit a chapter past the 19,000-word reading budget where
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) reserves 2,000
words for living artifacts and recent history, and dismiss findings that must
stay dismissed on unchanged passages while re-evaluating edited passages.
Evaluating those journeys through `ServiceRuntime` also requires strict
per-trial environment isolation so stored threads, findings, dismissals, or
cached prefixes never leak across trials.

## Scope

* Extend the case format in [cases.py](../../evals/writer_evals/cases.py) and
  `ServiceRuntime` in [runtimes.py](../../evals/writer_evals/runtimes.py) to
  run each trial against a fresh, isolated temporary workspace in
  `writer-server`, tearing down or resetting workspace state between trials
  so no threads, findings, artifacts, or dismissals carry over.
* Add multi-turn conversation cases (across `tune` and `holdout`) supporting
  both scripted multi-turn user follow-ups and an optional LLM-simulated
  writer persona with a bounded turn cap, evaluating:
  * Follow-up coherence and grounding across 3 to 5 turns without repeating
    prior points or contradicting earlier answers.
  * Handling pushback or clarification from the writer while keeping
    advice-only restraint.
  * Over-19,000-word manuscripts exercising ADR 0013's 2,000-word reserve for
    recent thread history and living artifacts.
  * Finding-to-chat handoffs where a writer opens a thread from a background
    finding and asks how to resolve it.
* Add stateful workflow eval cases through `ServiceRuntime` that verify final
  service state (outcomes) alongside transcript quality:
  * Editing a document to fix a planted issue clears the finding on re-review
    without breaking untouched passages.
  * Dismissing a finding keeps it suppressed when an unrelated paragraph is
    edited and re-reviewed.
  * Structural quietness gates and per-scene/per-chapter density caps hold
    under real model output rather than only under `ScriptedProvider`.
* Record full multi-turn transcripts and end-state checks locally under
  `.local/evals/raw/` and summarize turn counts, token totals, state-check
  pass rates, and judge scores in [report.py](../../evals/writer_evals/report.py).
* Add fake-service unit tests in [evals/tests/](../../evals/tests/) covering
  per-trial isolation, multi-turn execution, and state-outcome assertions.

## Acceptance criteria

* [ ] `ServiceRuntime` isolates every trial in a clean workspace with no
  cross-trial leakage of threads, findings, or dismissals.
* [ ] Committed `tune` and `holdout` multi-turn cases test follow-up threads,
  over-19,000-word history retention, and finding-to-chat handoffs through
  the real service HTTP/SSE endpoints.
* [ ] Stateful workflow cases verify end-state outcomes (edit-to-resolve,
  dismissal persistence, quietness gates, and density caps) alongside output
  quality.
* [ ] Unit tests in [evals/tests/](../../evals/tests/) verify multi-turn and
  stateful scoring against a fake HTTP/SSE server.
* [ ] `tools/check` exits 0 without Ollama, models, or network access.

## Prerequisites

* [Keep the pair writer's conversations in the service](./0012-first-pair-writing-agent.md)
* [Review documents in the background in the service](./0035-service-background-review.md)
