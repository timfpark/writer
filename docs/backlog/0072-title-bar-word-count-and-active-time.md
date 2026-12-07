---
title: Show document and daily writing measures in the title bar
description: Show document word count and lifetime writing time alongside today's workspace-wide words written and active writing time, allowing 15 seconds of think time and excluding pasted words from daily credit.
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
subsystems:
  - service
  - webapp
estimated_reading_time: 4
---

## Story

As a writer, I want to see the open document's current word count and total
writing time alongside the words I have written and time I have spent
actively writing today across the workspace, so that I can gauge both the
document's size and my daily effort without leaving the page.

## Context

[Header.tsx](../../webapp/src/shell/Header.tsx) renders the open document's
editable title, save indicator, and language picker centered over the writing
column ([ADR 0007](../adrs/0007-webapp-interface.md)). Giving the writer
immediate, quiet visibility into document and daily measures belongs alongside
those status cues, hidden when no document is open.

[ADR 0005](../adrs/0005-workspace-model.md) and
[ADR 0006](../adrs/0006-storage-architecture.md) store per-document metadata
such as `language` across both `FilesystemStore` (`.writer/workspace.json`)
and `SqliteStore`
([writer-storage-sql](../../service/crates/writer-storage-sql/)), copy it
intact with `copy_workspace`, and keep it separate from `.md` content bytes
and content-hash revisions. Writing activity follows that same separation
so it survives reloads, browser switches, renames, moves, document restores,
and backend copies without altering document content, `revision`,
`hasUncommittedChanges`, or commit history hashes
([ADR 0015](../adrs/0015-change-control.md)).

[ADR 0015](../adrs/0015-change-control.md#progress-measures) defines
stripped-Markdown UAX #29 word counting (`count_markdown_prose` in
[writer-domain](../../service/crates/writer-domain/)) so frontmatter and
Markdown syntax are not counted as prose words. Reuse those prose rules for
both word indicators.

Writing progress over time
([ADR 0015](../adrs/0015-change-control.md#progress-measures)) measures content
added and removed between commits. Today's live writing measures instead
record writer activity, including uncommitted edits, and exclude pasted
words. Do not derive them from commit diffs or from the difference between
the current document length and its length at midnight.

## Measurement rules

### Document measures

* Show the open document's total current prose words, including pasted,
  imported, and restored content. Update this count immediately from the
  editor, including unsaved edits; deletions reduce it.
* Show cumulative active writing time for this document across all days,
  using the same activity and think-time rules as today's time.
* Existing documents start with zero tracked time when this feature is
  introduced. Do not infer past writing time from document age or history.

### Daily measures

* Show gross prose words written today through typing or dictation across
  every document in the current workspace, not just the open document.
  Adding 500 eligible words and deleting 200 reports `500 words today`,
  not `300`. New replacement wording counts as writing; deletions never
  reduce earned credit.
* Exclude pasted text, editor drag-and-drop or move operations, undo/redo
  replay, imported or externally edited files, programmatic loads, history
  restores, and model-generated insertions from daily word credit.
  These operations can change the document's current word count without
  earning words written today.
* Count newly authored words, not keystrokes or intermediate input-method
  composition updates. Typing `hello` character by character earns one
  word, not five; later replacing it with `goodbye` earns one more word.
  Preserve input provenance so typing after a paste does not credit the
  pasted passage.
* Show total active writing time today across every document in the current
  workspace. A credited second belongs to one document and to the day's
  total, never once per open tab.
* Use the browser's local calendar day, resetting the displayed daily
  measures at local midnight without resetting document lifetime time.
  Split active intervals crossing midnight between their respective days,
  and credit words to the day they are authored. Respect local calendar
  boundaries, including daylight saving changes.
* Persist each activity record's local date attribution so a delayed flush
  or retry after midnight or a timezone change does not move earlier
  activity into a different day. Switching documents, deleting a document,
  or restoring an earlier workspace version must not erase daily credit.

### Active writing and think time

* Start counting on a real user edit in the document editor, including
  typing, dictation, deletion, or paste. Pasting can establish time activity
  even though its words earn no daily credit.
* Keep counting for up to 15 seconds after the last edit while the document
  remains open, the tab visible, and the window focused. A five-second
  thinking pause counts continuously; after 15 seconds without another
  edit, stop at that cutoff until the next edit, with no backfill of the
  intervening idle time.
* Pause immediately on tab hide, window blur, document switch, or document
  close, even inside the think-time allowance. Focus or visibility returning
  does not restart the timer without another edit.
* Merely opening, reading, scrolling, moving the caret, editing the title,
  chatting with the pair writer, or receiving background changes does not
  start or extend writing time.

## Scope

* Add cumulative per-document active writing time (`activeWritingSeconds`,
  non-negative integer seconds defaulting to `0`) and durable workspace
  activity records for daily time and gross words to `writer-domain`,
  `WorkspaceStore`, and both storage backends:
  * Persist activity as metadata under `.writer/` in `FilesystemStore`,
    keeping format-1 compatibility for existing workspace indexes and
    externally adopted files, without touching `.md` files or `revision`.
  * Add a forward-only SQLx migration and updated
    `migrations/sqlite-schema.sql` in `writer-storage-sql` for `SqliteStore`.
  * Preserve activity across rename, move, deletion and recovery with the
    same document identifier, content or workspace restore, and
    `copy_workspace` / `import_workspace`. Restores neither roll activity
    back nor manufacture new credit.
  * Keep daily time consistent with per-document credited intervals,
    retaining activity for deleted documents. Cover both backends and
    cross-backend copies with storage conformance tests.
* Expose `activeWritingSeconds` on document responses in `writer-api` and add
  additive activity reporting and daily-summary operations under
  `/api/v1/`. Accept bounded, validated activity records with stable
  identifiers and day attribution, and atomically credit document time,
  daily time, and eligible words exactly once on retry. Do not change
  `revision`, `hasUncommittedChanges`, or commit history. Keep document
  titles, prose, pasted text, and dictated text out of activity payloads,
  logs, and error responses
  ([ADR 0004](../adrs/0004-api-conventions.md)).
* Amend [ADR 0005](../adrs/0005-workspace-model.md) and
  [ADR 0006](../adrs/0006-storage-architecture.md) for activity metadata and
  API operations, and [ADR 0015](../adrs/0015-change-control.md) to
  distinguish live activity from commit-derived progress and exclude
  activity from history and restore. Regenerate
  [service/openapi.json](../../service/openapi.json) and the webapp generated
  API client.
* Add live stripped-Markdown word counting in `webapp/` matching
  `writer-domain`'s frontmatter, Markdown, and Unicode prose rules, with
  shared synthetic fixtures proving parity. Track eligible authored words
  separately from total document words.
* Add a webapp activity tracker implementing the measurement rules:
  * Use elapsed time rather than timer tick counts, retain fractional
    seconds between flushes, and prevent overlapping browser sessions from
    duplicating time credit.
  * Update all four indicators locally without waiting for autosave,
    commits, or service round-trips. Do not add pending credit twice when
    reconciling an acknowledged response.
  * Periodically flush activity and flush best-effort on document switch,
    tab hide, or unload. Keep unacknowledged activity in IndexedDB for safe
    retry after reload or transient failure, retaining its original date
    and identifier. Replaying a recovered draft earns no extra credit.
  * Surface persistence failures through existing error/status patterns
    rather than silently presenting unpersisted totals as saved.
* Show two clearly labeled groups in the top title bar
  ([Header.tsx](../../webapp/src/shell/Header.tsx)): document words and
  lifetime time, and today's workspace words and time. Use compact,
  readable formatting (such as `Document: 1,240 words / 2h 15m` and
  `Today: 500 words / 14m`) and accessible labels or tooltips with exact
  counts, durations, scope, and the 15-second think-time allowance:
  * Use semantic design tokens meeting WCAG 2.2 AA contrast in light and dark
    themes ([ADR 0007](../adrs/0007-webapp-interface.md)), and avoid
    announcing every keystroke or minute tick via `aria-live`.
  * Keep the title bar clean across desktop and iPad viewports so metrics
    never overlap pane toggles, save status, language picker, or action
    buttons. Hide both groups when no document is open without clearing
    their stored totals.
* Add focused unit, storage, and API tests for word provenance, Unicode
  counting parity, think-time boundaries, local-midnight attribution,
  retry deduplication, persistence, and duration formatting. Add Playwright
  and axe-core coverage against the real service for the four indicators,
  document switching, typing versus paste, idle pausing, and reload.

## Acceptance criteria

* [ ] The title bar shows four unambiguous measures: current document words,
  lifetime document writing time, workspace-wide words written today, and
  workspace-wide active writing time today. Both groups hide when no
  document is open.
* [ ] Document words reflect all current prose, including unsaved and pasted
  text. Daily words count typing and dictation only: 500 eligible words
  followed by deletion of 200 still reports 500 today; pasted, imported,
  restored, replayed, and generated text earns no daily word credit.
* [ ] Typing `hello` one character at a time counts once; replacing it with
  `goodbye` counts one additional word. Input-method composition and typing
  after a paste do not overcount or misattribute words.
* [ ] A five-second thinking pause counts continuously. Edits at elapsed
  seconds 0 and 5, followed by no edits while remaining focused until
  second 25, credit exactly 20 seconds to both document and daily time.
  Later typing never backfills idle time beyond the 15-second allowance.
* [ ] Blur, hidden tabs, and document switch or close stop time immediately.
  Passive viewing and returning focus without editing add no time, and
  simultaneous tabs do not multiply credit.
* [ ] Switching between two documents preserves each document's lifetime
  time and shows the combined daily words and time for the workspace.
* [ ] Local midnight resets only today's display, splits crossing time
  intervals correctly, and preserves each document's lifetime time.
  Delayed and retried reports retain their original local day.
* [ ] Both storage backends preserve activity through reload, service
  restart, rename, move, deletion and recovery, restore, and
  `writer-server copy` between backends. Activity-only writes never alter
  `.md` bytes, `revision`, `hasUncommittedChanges`, or commit hashes.
* [ ] Retries and recovered drafts never duplicate words or time;
  unacknowledged activity survives reload for retry, and persistence
  failures are visible.
* [ ] The title bar stays readable with no overlap or contrast regressions in
  light and dark themes across desktop and iPad viewports, verified by
  browser and accessibility tests.
* [ ] No document title or prose appears in activity payloads, logs, or
  error responses.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
