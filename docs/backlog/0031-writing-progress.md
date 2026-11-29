---
title: Show writing progress over time
description: Compute words and characters added and removed per document and folder across commits, and show writers how their work grew over time.
author: Tim Park
ms.date: 2026-11-20
ms.topic: reference
subsystems:
  - service
  - webapp
estimated_reading_time: 2
---

## Story

As a writer, I want to see how much I wrote, revised, and cut in each
document and folder over days and weeks so that I can track my progress and
understand where my effort went.

## Context

[ADR 0013](../adrs/0013-change-control.md#progress-measures) defines the
progress measures, stripped-Markdown UAX #29 word and character counting, and
sparse versioned per-commit derived stats. Because history follows items by
identifier, measures stay attached to a document across rename and move.
[Backlog 29](./0029-service-history.md) computes and stores those sparse
per-commit stats when commits are recorded, and
[backlog 30](./0030-history-view.md) adds the history view that links to
progress. [ADR 0004](../adrs/0004-api-conventions.md) keeps manuscript text
out of logs and error details, which applies to progress queries and
recomputation.

## Scope

* Add `GET /api/v1/progress` (`getProgress`) over backlog 29's stored sparse
  per-commit stats, supporting `from`/`to` (`YYYY-MM-DD` local dates or UTC
  RFC 3339 timestamps), `itemId`, `groupBy` (`day` or `commit`), and
  `tzOffsetMin`, plus on-demand recomputation when stats are missing or
  outdated.
* Regenerate `service/openapi.json` and the webapp's API client.
* Show progress over time for the workspace, a folder, and a document, with
  a keyboard-operable, accessible presentation.
* Test range aggregation and folder rollups against a synthetic history with
  known counts, including a renamed, moved, and deleted document.

## Acceptance criteria

* [ ] For a synthetic history with known edits, the service and webapp
  report exactly the expected words added and removed per document and day.
* [ ] A document's progress continues across its rename and move.
* [ ] No title or content appears in a log line or error response.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Record and restore commits in the service](./0029-service-history.md)
* [Browse, compare, and restore history in the webapp](./0030-history-view.md)
