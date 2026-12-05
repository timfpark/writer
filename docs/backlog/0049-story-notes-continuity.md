---
title: Keep story notes and check continuity
description: Maintain story notes and a timeline from the writer's documents in the background, let the writer read and correct them, and flag contradictions against them.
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

As a writer of long work, I want the pair writer to keep track of my
characters, places, objects, and timeline, and tell me when my text
contradicts them, so that I catch continuity errors without keeping notes
myself.

## Context

[ADR 0011](../adrs/0011-background-agents-ux.md) defines story notes',
timeline's, and continuity check's shapes, chapter-settled triggers,
book-scoped `Reference` tab with full-width `Expand`, plain `Save` with
`Edited by you` provenance and `Revert to extracted`, and immediate
downstream continuity re-evaluation. Item 56
([ADR 0010](../adrs/0010-pair-writing-models.md#story-notes-and-continuity-chaining-2026-11-28))
already validated the story notes and continuity chain on local models.
Because this story is prioritized ahead of
[backlog 63](./0063-remaining-background-agent-evals.md), it also adds
synthetic timeline cases, a first timeline prompt, and technical nonfiction
false-alarm checks alongside prompt tuning. The service's
background review from backlog 35 and
the findings view from backlog 36
provide the review plumbing and the way findings appear.
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) specifies
`AgentCoordinator`'s chapter-settled job queue, deterministic code-side
merging in Rust over per-chapter slices, entity-aware sibling chapter
rechecks, cross-document continuity deduplication, and
`GET /api/v1/pair-writer/events` updates, while
[ADR 0014](../adrs/0014-agent-conversations.md) defines how book-scoped
per-chapter living-artifact slices, writer overlays, suppressions, and
staleness are persisted behind `AgentStore` and exposed under
`/api/v1/artifacts`.

## Scope

* Add `AgentCoordinator`'s chapter-settled trigger and bounded job queue
  (document switch or 5 minutes after substantive edits on AC above the
  400-word chapter floor, deferred to AC or extended idle on battery,
  cancelling on newer edits to the chapter, re-enqueuing after chat
  preemption, and recovering across restarts from chapter content hashes),
  running only on documents that pass ADR 0013's document-shape quietness
  gate.
* Extract per-chapter story notes and timeline slices on chapter settle with
  Ollama `format` JSON Schema enforcement, each citing verbatim passages
  (`documentId`, passage `contentHash`, `quote`) and updating only chapters
  whose chapter revision changed, and fold per-chapter slices across the
  active book subtree with ADR 0013's deterministic code-side merge in Rust
  (canonicalizing names while preserving conflicting entries verbatim with
  `Conflict` provenance, applying `Edited by you` overrides, and suppressing
  deleted entries until their citing passage hashes change).
* Persist per-chapter `ArtifactSlice`s, `ArtifactOverride`s (`Edited by
  you`), and `ArtifactSuppression`s (keyed to citing passage hashes and
  verbatim quotes so unrelated chapter edits do not lift suppressions) in
  `AgentStore` with opaque SHA-256 `entryId`s as ADR 0013 and ADR 0014
  decide, wire `WorkspaceStore::place` and external-move reconciliation to
  `AgentStore::on_items_moved` (covering book-root changes and folder merges
  in `agent_conformance_tests!`), mark entries `stale` only when a cited
  passage changes, expose `GET /api/v1/artifacts`,
  `PUT /api/v1/artifacts/{entryId}/override`,
  `DELETE /api/v1/artifacts/{entryId}/override` (`204`), and
  `DELETE /api/v1/artifacts/{entryId}` (`204`) under
  [ADR 0004](../adrs/0004-api-conventions.md), and push chapter-settled
  finding and living-artifact refreshes over
  `GET /api/v1/pair-writer/events` backed by REST `GET` snapshots.
* Add the Assistant pane's `Reference` tab and show story notes and the
  timeline in it (scoped to the active book subtree, with an `Expand` action
  for full-width tables in the center region), keyboard operable and
  accessible, and let the writer edit (`Save` -> `Edited by you`), `Revert
  to extracted`, or delete an entry so later extractions keep the
  correction and immediately re-evaluate continuity findings.
* Add the active book's story notes and timeline to what each `Chat` turn
  reads, the reading shown above the composer, and the `What it read`
  sources, as
  [ADR 0012](../adrs/0012-pair-writing-experience.md#what-the-agent-reads)
  decides, so a conversation knows other chapters' facts without rereading
  them.
* Check settled chapters against merged story notes and timeline, enqueue
  entity-aware sibling chapter rechecks whenever a chapter extraction or
  writer edit changes facts for an entity, deduplicate cross-document
  continuity findings by sorted `(documentId, normalizedQuote)` pair into
  one finding carrying both entries in `passages[]`, and surface them
  through backlog 36's view.
* Add synthetic timeline cases (including holdout cases and item 48's
  technical nonfiction controls) and a first timeline prompt in `evals/`,
  measure false alarms for story notes, timeline, and continuity on
  technical nonfiction, tune all three prompts on item 56's and the new
  timeline cases as backlog 35 tunes its agents, and amend
  [ADR 0010](../adrs/0010-pair-writing-models.md) with the timeline
  measurements and chosen prompts. Add the prompts and cases, and extend the
  fake provider for tests.

## Acceptance criteria

* [ ] For a synthetic manuscript, story notes and the timeline list the
  expected entries, each linked to its passages.
* [ ] A contradiction planted in a new chapter is flagged with both passages.
* [ ] A writer's correction to an entry survives later extractions.
* [ ] A chat message about one chapter carries the active book's story notes
  and timeline, and `What it read` lists them.
* [ ] Synthetic timeline cases (including holdout and technical nonfiction
  controls) and tuned story-notes, timeline, and continuity prompts are
  committed in `evals/` and `service/prompts/`, with results recorded in
  [ADR 0010](../adrs/0010-pair-writing-models.md).
* [ ] No document text appears in a log line or error response.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
