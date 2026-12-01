---
title: Review finished chapters
description: When a chapter settles, review it for scene purpose and pacing, character voice, and a simulated reader's reaction using story notes and the reverse outline, and show the results beside the chapter.
author: Tim Park
ms.date: 2026-11-30
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 2
---

## Story

As a writer, I want a fuller review once I have finished a chapter, of its
pacing, its characters' voices, and how a first reader might react, so that
I get an editor's view of the whole chapter without asking.

## Context

[ADR 0011](../adrs/0011-background-agents-ux.md) ships three chapter-settled
review agents here (`Scene purpose and pacing`, `Character voice`, and
`Reader reaction`), defines what counts as a chapter settling, makes
`Reader reaction` a collapsible chapter card inside the `Findings` tab
rather than inline underlines, and defers anachronisms and facts until
after per-book settings ([backlog 54](./0054-agent-settings-tree.md)) and
stronger factual grounding. To stay within
[ADR 0010](../adrs/0010-pair-writing-models.md)'s cost bounds and avoid
noise, `Character voice` reads story notes from
[backlog 49](./0049-story-notes-continuity.md) and `Scene purpose and
pacing` reads the reverse outline from
[backlog 50](./0050-threads-and-outline.md).
[Backlog 63](./0063-remaining-background-agent-evals.md) measures them,
[backlog 35](./0035-service-background-review.md) and
[backlog 36](./0036-background-findings-view.md) provide the review
plumbing and findings view, and
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) chains these
checks onto backlog 49's chapter-settled queue and entity-aware sibling
rechecks.

## Scope

* Plug into backlog 49's chapter-settled trigger and job queue in
  `AgentCoordinator` (respecting the 400-word chapter floor, document-shape
  gate, and battery deferral), reviewing each settled chapter once for each
  shipping agent and enqueuing `Character voice` sibling rechecks when
  voice traits change in `Story notes`.
* Raise `Scene purpose and pacing` findings (reading the reverse outline)
  and `Character voice` findings (reading story notes, skipped on
  chapters without dialogue) anchored to passages through backlog 36's
  view.
* Generate `Reader reaction` (engagement, confusion, predictions) as a
  chapter-level living artifact persisted in `AgentStore`
  ([ADR 0014](../adrs/0014-agent-conversations.md)), returned on
  `GET /api/v1/documents/{documentId}/findings`, and shown in a collapsible
  card inside the `Findings` tab, with no inline underlines on the writing
  surface.
* Tune each agent's prompt on backlog 63's cases, as backlog 35 tunes its
  agents, and amend [ADR 0010](../adrs/0010-pair-writing-models.md) with
  the chosen prompts. Add the prompts and cases, and extend the fake
  provider.

## Acceptance criteria

* [ ] For a synthetic chapter with planted pacing and voice issues, each
  agent reports them and shows the collapsible reader reaction once the
  chapter settles, and not before.
* [ ] Editing the chapter again later does not repeat dismissed results for
  unchanged text.
* [ ] No document text appears in a log line or error response.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Keep story notes and check continuity](./0049-story-notes-continuity.md)
* [Track open threads and keep a reverse outline](./0050-threads-and-outline.md)
