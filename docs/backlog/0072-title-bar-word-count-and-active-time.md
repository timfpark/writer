---
title: Show word count and active typing time in the title bar
description: Show the open document's live stripped-Markdown word count and cumulative active typing time in the top title bar, persisted per document across filesystem and SQLite storage.
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
subsystems:
  - service
  - webapp
estimated_reading_time: 2
---

## Story

As a writer, I want to see the word count and total active typing time for
the open document in the top title bar so that I can gauge length and effort
at a glance without leaving the page.

## Context

[Header.tsx](../../webapp/src/shell/Header.tsx) renders the open document's
editable title, save indicator, and language picker centered over the writing
column ([ADR 0007](../adrs/0007-webapp-interface.md)). Giving the writer
immediate, quiet visibility into the current document's length and active
writing time belongs alongside those status cues, hidden when no document is
open.

[ADR 0005](../adrs/0005-workspace-model.md) and
[ADR 0006](../adrs/0006-storage-architecture.md) store per-document metadata
such as `language` across both `FilesystemStore` (`.writer/workspace.json`)
and `SqliteStore`
([writer-storage-sql](../../service/crates/writer-storage-sql/)), copy it
intact with `copy_workspace`, and keep it separate from `.md` content bytes
and content-hash revisions. Cumulative active typing time follows that same
metadata pattern so it survives reloads, browser switches, renames, moves,
document restores, and backend copies without altering document content,
`revision`, `hasUncommittedChanges`, or commit history hashes
([ADR 0015](../adrs/0015-change-control.md)).

[ADR 0015](../adrs/0015-change-control.md#progress-measures) defines
stripped-Markdown UAX #29 word counting (`count_markdown_prose` in
[writer-domain](../../service/crates/writer-domain/)) so YAML frontmatter
and Markdown syntax are not counted as prose words. Showing a live word count
that follows the same prose-counting rules keeps the title bar consistent
with writing progress without waiting on server round-trips.

## Scope

* Add cumulative per-document active typing time (`activeWritingSeconds`,
  non-negative integer seconds defaulting to `0`) to `writer-domain`,
  `WorkspaceStore`, and both storage backends:
  * Persist it in `.writer/workspace.json` in `FilesystemStore` while keeping
    format-1 compatibility for existing indexes and externally adopted files,
    without touching the `.md` file or `revision`.
  * Add a forward-only SQLx migration and updated
    `migrations/sqlite-schema.sql` in `writer-storage-sql` for `SqliteStore`.
  * Preserve `activeWritingSeconds` across rename, move, restore, and
    `copy_workspace` / `import_workspace`, covered by conformance tests in
    `writer-storage` and `writer-storage-sql`.
* Expose `activeWritingSeconds` on document responses in `writer-api` and add
  an additive endpoint (such as
  `POST /api/v1/documents/{documentId}/active-time` accepting a bounded
  positive delta in seconds) that atomically increments stored active typing
  time without changing `revision`, `hasUncommittedChanges`, or commit
  history. Keep document titles and prose out of logs and error responses
  ([ADR 0004](../adrs/0004-api-conventions.md)).
* Amend [ADR 0005](../adrs/0005-workspace-model.md) and
  [ADR 0006](../adrs/0006-storage-architecture.md) for the additive document
  metadata and endpoint, and regenerate
  [service/openapi.json](../../service/openapi.json) and the webapp generated
  API client.
* Add live stripped-Markdown word counting in `webapp/` matching
  `writer-domain`'s prose rules (stripping YAML frontmatter and Markdown
  syntax and counting UAX #29 word segments via `Intl.Segmenter`), updating
  immediately as the writer edits the open document.
* Add an active typing time tracker in `webapp/` for the open document:
  * Count elapsed time only during real user edits in the editor, ignoring
    programmatic loads, reloads, restores, and passive reading.
  * Cap credit after the last edit with a short inactivity timeout (for
    example, 30 seconds) and pause immediately when the tab becomes hidden,
    the window loses focus, or the document closes.
  * Periodically flush accumulated whole-second deltas to the service (and
    flush best-effort on document switch, tab hide, or unload without
    double-counting on retry) while updating the displayed total smoothly.
* Show the open document's word count and cumulative active typing time in
  the top title bar ([Header.tsx](../../webapp/src/shell/Header.tsx)) with
  compact, readable formatting (such as `1,240 words` and `< 1m`, `14m`, or
  `2h 15m`) and full details in accessible tooltips or labels:
  * Use semantic design tokens meeting WCAG 2.2 AA contrast in light and dark
    themes ([ADR 0007](../adrs/0007-webapp-interface.md)), and avoid
    announcing every keystroke or minute tick via `aria-live`.
  * Keep the title bar clean across desktop and iPad viewports so metrics
    never overlap pane toggles, save status, language picker, or action
    buttons, and hide them when no document is open.
* Add unit tests in `webapp/` for stripped-Markdown word counting,
  active-typing idle/visibility/flush behavior, and duration formatting, plus
  Playwright browser and axe-core accessibility tests covering live word
  counts, active typing increments, idle pausing, and persistence across
  reload against the real service.

## Acceptance criteria

* [ ] Opening a document displays its live stripped-Markdown word count and
  cumulative active typing time in the top title bar; neither appears when no
  document is open.
* [ ] Typing in the editor updates the word count immediately and increases
  active typing time; idle periods past the inactivity threshold, hidden
  tabs, and passive viewing do not inflate active typing time.
* [ ] Cumulative active typing time persists in both `FilesystemStore` and
  `SqliteStore`, survives page reload, service restart, rename, move,
  document restore, and `writer-server copy` between backends, and never
  changes the document's `.md` bytes, `revision`, or commit hashes.
* [ ] The title bar stays readable with no overlap or contrast regressions in
  light and dark themes across desktop and iPad viewports, verified by
  browser and accessibility tests.
* [ ] No document title or prose appears in any log line or error response.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
