---
title: Track open threads and keep a reverse outline
description: Maintain a list of open threads and a reverse outline of the writer's scenes in the background, and show them in the Reference tab with full-width expand.
author: Tim Park
ms.date: 2026-11-27
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 2
---

## Story

As a writer, I want to see what each scene does and which setups I have not
paid off so that I can shape the structure of my work without rereading it.

## Context

[ADR 0011](../adrs/0011-background-agents-ux.md) defines the chapter-settled
triggers and `Reference` tab surface (with full-width `Expand` for wide
scene tables) for open threads and the reverse outline,
[ADR 0014](../adrs/0014-agent-conversations.md) defines their `AgentStore`
slices, overlays, and `PUT /api/v1/artifacts/{entryId}/thread-state`
endpoint for `intentionallyOpen`, and
[backlog 63](./0063-remaining-background-agent-evals.md) measures them. They are
book-scoped living artifacts like story notes from
[backlog 49](./0049-story-notes-continuity.md), and reuse their storage,
incremental updates, and corrections.

## Scope

* Summarize each scene's goal and what changes in it, and maintain the
  reverse outline across the workspace as documents change, persisting
  per-chapter `reverseOutline` and `openThreads` `ArtifactSlice`s in
  `AgentStore`.
* Track setups and payoffs, such as an object introduced and never used, and
  list open threads with their passages, adding
  `PUT /api/v1/artifacts/{entryId}/thread-state` and `OpenThreadState`
  conformance coverage so `intentionallyOpen` survives re-extraction.
* Show the reverse outline and open threads in the Assistant pane's
  `Reference` tab (scoped to the active book subtree, with `Expand` to a
  full-width view in the center region), linked to their passages, keyboard
  operable and accessible, and let the writer edit an entry or mark a
  thread as `Intentionally open`.
* Add the active book's reverse outline and open threads to what each
  `Chat` turn reads, the reading shown above the composer, and the `What it
  read` sources, as
  [ADR 0012](../adrs/0012-pair-writing-experience.md#what-the-agent-reads)
  decides.
* Tune the reverse outline and open threads prompts on backlog 63's cases,
  as backlog 35 tunes its agents, and amend
  [ADR 0010](../adrs/0010-pair-writing-models.md) with the chosen prompts.
  Add the prompts and cases, and extend the fake provider for tests.

## Acceptance criteria

* [ ] For a synthetic manuscript, the reverse outline summarizes every scene
  and the open threads include each planted setup without a payoff.
* [ ] A thread the writer marks as intentionally open stays closed after
  later updates.
* [ ] A chat message about one chapter carries the active book's reverse
  outline and open threads, and `What it read` lists them.
* [ ] No document text appears in a log line or error response.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Keep story notes and check continuity](./0049-story-notes-continuity.md)
