---
title: Review documents in the background in the service
description: Add background review that runs the first paragraph- and scene-level background agents on a document, with prompts tuned on their evaluation cases, and returns findings anchored to the passages they concern.
author: Tim Park
ms.date: 2026-11-27
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 3
---

## Story

As a writer, I want the pair writer to read my text while I work and come
back with findings I did not think to ask for, such as weak prose, slips in
point of view, unclear passages, and questions that open other directions,
so that I get help without stopping to ask.

## Context

[ADR 0011](../adrs/0011-background-agents-ux.md) picks the five
pause-triggered agents that ship first (`Weak prose`, `Clarity`, `Open
questions`, `Point of view and tense`, and `Repetition`), with their short
typing-pause trigger, structural quietness gates, per-scene and per-chapter
finding density caps, global Pause cancellation, and OS power-state battery
cadence. [ADR 0012](../adrs/0012-pair-writing-experience.md) sets the
targets for latency, memory, battery, and typing, amends ADR 0011's trigger
so a keystroke cancels a review only when it changes the text under review,
stops review while a chat reply streams, and requires `What it read` facts,
findings persisted with their quoted text, and dismissals keyed by agent
and exact text. [ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) defines the
dual-layer passage anchors (`documentId`, `passageId`, `blockKind`,
`contentHash`, UTF-16 offsets, and multi-document exact `quote`), Ollama
`format` JSON Schema structured output, `AgentCoordinator`'s single GPU
permit and chat preemption, SSE pause reviews plus
`GET /api/v1/pair-writer/events`, `PowerMonitor` OS power-state reporting
(`/usr/bin/pmset` / sysfs), structural quietness gates, and density caps.
[ADR 0014](../adrs/0014-agent-conversations.md) keeps background findings,
dismissals, and reviewed-passage hashes as first-class peer collections in
`AgentStore` (rather than chat threads), sharing the same content-addressed
SHA-256 `snapshots` store and `AuditRecord` schema, finalizing
`POST /api/v1/documents/{documentId}/reviews` and the `findings` and
`dismissals` resources. Backlog 60 and
backlog 61 built the agent crate, its scripted
provider, and `service/prompts/`,
backlog 62 added scripted findings behind a
provisional review endpoint, and
backlog 12 aligned them with the agent
ADR and added the conversation cases in `evals/`, all of which this story
extends. Item 48
([ADR 0010](../adrs/0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02))
wrote cases and a first prompt for each agent this story ships, confirmed all
five are feasible on local models with zero technical nonfiction false alarms,
provisionally selected `gemma4:31b-mlx` for short-pause checks (split into
`WRITER_PAUSE_REVIEW_MODEL` in ADR 0013 pending this story's prompt sweep and
[backlog 65](./0065-multi-trial-eval-reliability.md)'s multi-trial runs), and
[evals/README.md](../../evals/README.md#sweeping-prompt-variants) documents
how to sweep prompt variants in the harness. [ADR 0004](../adrs/0004-api-conventions.md) sets the endpoint
conventions. Living artifacts such as story notes, and chapter-level and
session agents, follow in backlog 49 to 53 on this plumbing, and each tunes
its own prompts the way this story does. If building reveals a flaw in the
agent ADR, amend it in the same pull request.

## Scope

* Tune a prompt for each agent this story ships, starting from item 48's
  first prompt and sweeping variants on its tuning cases as
  [evals/README.md](../../evals/README.md#sweeping-prompt-variants)
  documents, at least:
  * Separate passes per agent instead of one combined pass (to test whether
    grouping closes the gap to ADR 0012's 20 s full-pass AC target)
  * Worked examples of a good finding and a false alarm
  * Different caps on the number of findings, and wording that asks for
    fewer, stronger findings
  * Brief reasoning before a pass, on models that offer it
* Run the finalists once on the holdout cases, score them with automatic
  metrics and the judge, measure each variant's time and tokens per review,
  confirm or revise ADR 0010's provisional `gemma4:31b-mlx` short-pause model
  choice, and amend [ADR 0010](../adrs/0010-pair-writing-models.md) with the
  chosen prompts and any agent still not good enough.
* Add the chosen prompts to `service/prompts/`.
* Run item 48's evaluation cases for each shipping agent against the
  review endpoint, as the agent ADR decides, and add cases for anything the
  endpoint adds. Include coherent documents that should produce no finding
  of a kind, so the cases catch false alarms as well as misses.
* Add ADR 0013 and ADR 0014's SSE pause-review stream on
  `POST /api/v1/documents/{documentId}/reviews` (serving `text/event-stream`
  and ending preempted or paused streams with a `done` status event),
  `GET /api/v1/pair-writer/events`, `PUT /api/v1/pair-writer/pause`,
  `GET /api/v1/documents/{documentId}/findings`,
  `GET`/`POST`/`DELETE` dismissals under
  `/api/v1/documents/{documentId}/dismissals`,
  `GET /api/v1/findings/{findingId}/audit`, and
  `DELETE /api/v1/findings/{findingId}`, extending `OllamaProvider` with
  schema-constrained `/api/chat` `format` JSON output and `AgentCoordinator`
  with the single GPU permit, chat preemption (`tokio::sync::watch` /
  `JoinHandle::abort`), and `PowerMonitor` (`/usr/bin/pmset` via Tokio's
  `process` feature / sysfs), returning advice-only findings with their
  agent, text, dual-layer passage anchors (`documentId`, `blockKind`, UTF-16
  offsets, and exact quoted text), `WhatItRead` facts with `snapshotId`s,
  and separate `AuditRecord` timing and tokens. Regenerate
  `service/openapi.json` and the webapp's client, keeping backlog 62's
  provisional JSON `POST /api/v1/pair-writer/reviews` endpoint working until
  backlog 36 moves the webapp onto the new SSE stream and removes it.
* Enforce [ADR 0011](../adrs/0011-background-agents-ux.md)'s triggers as
  ADR 0012 amends them, its zero-cost structural quietness gates, finding
  density caps, and battery policy, and ADR 0012's targets in the service
  as ADR 0013 decides: skip text whose `ReviewedPassageHash` is already
  persisted, cancel a review only when its text changes, stop review while a
  chat reply streams and resume it at the next pause after, and cap reviews
  per document and per period.
* Cancel in-flight reviews and stop sending text for review while the
  writer has paused background work (`PUT /api/v1/pair-writer/pause`,
  persisted in `AgentStore`) or low-battery auto-pause is active
  (unless resumed), as ADR 0011 specifies, and expose OS power policy state
  to the webapp on `GET /api/v1/pair-writer`.
* Add pause-review's model (`WRITER_PAUSE_REVIEW_MODEL`, provisionally
  defaulting to `gemma4:31b-mlx` per ADR 0010 and ADR 0013) to the settings
  from [backlog 57](./0057-model-settings.md) if it has landed.
* Persist active findings (with `passages[]`, `snapshotId`, `whatItRead`,
  and `AuditRecord`), dismissals keyed by `(documentId, agent, exactQuote)`,
  and `ReviewedPassageHash` entries through `AgentStore` (extending
  `agent_conformance_tests!`), pruning superseded review-only snapshots
  immediately as ADR 0014 specifies.
* Keep the scripted provider returning findings of each shipped agent, so
  tests run without a model.
* Extend the `service/README.md` walkthrough to review a synthetic document.

## Acceptance criteria

* [ ] Result summaries for each shipped agent's baseline and finalist
  prompts are committed, with holdout scores reported separately, and ADR
  0010 names the chosen prompts.
* [ ] Following the walkthrough with ADR 0010's models returns findings of
  each shipped agent for a synthetic document written to contain them, and
  each anchor resolves to the passage it names.
* [ ] The evaluation cases run as the agent ADR decides and include coherent
  documents that must produce no finding of a kind.
* [ ] Reviewing unchanged text again makes no model call, and a test proves
  it with the scripted provider.
* [ ] An edit outside the text under review leaves the review running, an
  edit inside it cancels it, and a chat turn stops review until its reply
  ends, and tests with the scripted provider prove each.
* [ ] No document or finding text appears in a log line or error response,
  and a test with a synthetic marker proves it.
* [ ] `tools/check` exits 0 without provider credentials or network access to
  model providers.

## Prerequisites

None.
