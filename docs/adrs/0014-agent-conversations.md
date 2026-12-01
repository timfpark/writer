---
title: "ADR 0014: Agent conversations, snapshots, living artifacts, and audit storage"
description: Stores pair-writer chat threads, turns, background findings, dismissals, living artifacts, writer rules, session recaps, and audit records in the service, links every turn and finding to content-addressed immutable text snapshots, defines plain atomic filesystem storage and SQL migrations, settles ADR 0004's cursor pagination, and sets deletion, copy, commit, export, and privacy rules
author: Tim Park
ms.date: 2026-11-30
ms.topic: reference
status: Accepted
subsystems:
  - service
  - webapp
keywords:
  - adr
  - conversations
  - snapshots
  - living artifacts
  - findings
  - audit
  - pagination
  - storage
  - privacy
estimated_reading_time: 22
---

## Status

Accepted on 2026-11-30.

This record settles the persistence, text-version reference, API, audit,
retention, and export design required by
[ADR 0010](./0010-pair-writing-models.md#requirements-on-the-agent-architecture),
[ADR 0011](./0011-background-agents-ux.md#requirements-on-downstream-adrs-and-backlog),
[ADR 0012](./0012-pair-writing-experience.md#agent-conversations-adr-backlog-37),
and
[ADR 0013](./0013-pair-writing-agent-architecture.md#requirements-handed-off-to-the-agent-conversations-adr-backlog-37).
It amends [ADR 0004](./0004-api-conventions.md) by settling opaque cursor
pagination for unbounded collections, amends
[ADR 0005](./0005-workspace-model.md) with how document deletion interacts
with stored threads and findings, and amends
[ADR 0006](./0006-storage-architecture.md) by adding `AgentStore`,
`.writer/agent/` persistence in the filesystem backend, matching SQL tables in
`writer-storage-sql` (planned), and agent-state inclusion in the copy command.
It sets explicit boundaries for the
[change control ADR](../backlog/0027-change-control-adr.md) without depending
on it.

## Decision summary

* Store conversations, findings, dismissals, living artifacts, writer rules,
  session recaps, and audit records in the service behind a new object-safe
  async `AgentStore` trait in `writer-storage` (with a conformance suite
  alongside `WorkspaceStore`), using pure domain types in `writer-domain` and
  narrow port traits in `writer-agent` so ADR 0002's downward dependency
  direction holds.
* Link every chat turn, finding, and chapter reader reaction to
  content-addressed immutable UTF-8 text snapshots keyed by their full
  64-character lowercase SHA-256 hex digest (`snapshotId`). Every distinct
  version of a document read by any turn or finding is stored once; inside
  `writer-storage`, a whole saved document's `snapshotId` starts with its
  32-character [ADR 0006](./0006-storage-architecture.md#revisions) `revision`
  while clients continue to treat `revision` as opaque. For windowed reads
  past 19,000 words, turns record both the exact windowed excerpt snapshot
  (for `What it read` and `View text then`) and the whole-draft snapshot
  (for revival detection and revived-thread diffs). Snapshots survive edits,
  renames, moves, and document deletion without waiting on
  [change control](../backlog/0027-change-control-adr.md).
* Keep chat `threads` separate from background `findings`, `dismissals`,
  `reviewedHashes`, `artifacts`, `reactions`, `rules`, and `recaps` as
  first-class peer entities that share the same immutable `snapshots` store
  and `AuditRecord` schema. `Answer in Chat` and `Discuss in Chat` open or
  resume a thread idempotently via `findingId` and pin a self-contained copy
  of the finding.
* Persist book-scoped living artifacts (`storyNotes`, `timeline`,
  `reverseOutline`, `openThreads`, plus ADR 0011's nonfiction seam for
  `terminology` and `conceptOrder`) as per-chapter extracted slices paired
  with separate writer overlays (`Edited by you` overrides reversible via
  `Revert to extracted`, deleted-entry suppressions keyed to citing passage
  hashes and verbatim quotes, and `Intentionally open` thread states),
  addressed externally by an opaque SHA-256 `entryId` so manuscript keys
  never enter URLs. Mark entries stale only when a cited passage changes
  until chapter re-extraction catches up, and re-scope slices and overlays
  via `AgentStore::on_items_moved` when documents or folders move across
  book roots.
* Record lightweight zero-prose `SessionChangeRecord` entries and bottom-up
  `PreparedRecap` records per file, folder at any depth, and workspace root,
  deduplicated by `documentId` so opening Writer or navigating any tree reads
  recaps with zero model calls.
* On the first follow-up turn in a revived thread (after ADR 0012's
  `Continuing against the current draft` divider), compute a deterministic
  paragraph-level diff in Rust between the prior turn's whole-draft snapshot
  and the current draft, capped at 500 words and attached to that turn's user
  message so later turns still hit Ollama's KV cache on the unchanged
  document prefix.
* Persist `What it read` facts (`sources`, service-authored `reason`,
  `trigger`, `model`, `promptVersion`) separately from full `AuditRecord`
  metrics (full `promptDigest`, timings, token counts, outcome) so timing and
  token data stay out of the UI disclosure while remaining auditable and
  exportable.
* In the filesystem backend, store all agent state as plain atomic JSON files
  and sharded content-addressed snapshot files under
  `<data>/workspace/.writer/agent/` using ADR 0006's `.writer/tmp/` +
  `sync_all` + `rename` pattern with zero new crate dependencies. In SQLite
  and PostgreSQL (`writer-storage-sql`, planned), store matching `agent_*`
  tables in the same database via forward-only SQLx migrations.
* Include agent state in ADR 0006's copy command by default (with
  `--workspace-only` for manuscript-only export), and exclude all agent state
  from [backlog 27](../backlog/0027-change-control-adr.md)'s workspace
  commits so commits version only prose.
* Settle [ADR 0004](./0004-api-conventions.md#deferred-decisions)'s deferred
  pagination scheme as opaque keyset cursor pagination (`cursor`, `limit`,
  `nextCursor: string | null`), starting with `GET /api/v1/threads` and
  `GET /api/v1/threads/{threadId}/turns`.
* Retain chat threads indefinitely until the writer deletes them; deleting a
  thread permanently removes its turns, audit records, and any unreferenced
  snapshots without touching documents or living artifacts. Deleting a
  document marks its threads `documentDeleted = true` and preserves them under
  `All chats` while clearing document-owned findings, dismissals, reviewed
  hashes, slices, reactions, and file recaps. Export threads on demand as
  Markdown or JSON, and keep all conversation, snapshot, finding, artifact,
  rule, and recap text out of logs and error payloads.

## Context

Backlog 60 built [ADR 0012](./0012-pair-writing-experience.md)'s `Chat` tab
holding threads and what each turn read in browser memory against a stateless
provisional endpoint (`POST /api/v1/pair-writer/replies`), and backlog 62
built [ADR 0011](./0011-background-agents-ux.md)'s `Findings` tab against a
stateless provisional review endpoint (`POST /api/v1/pair-writer/reviews`).
Reloading the browser clears every thread, turn, source snapshot, finding,
and dismissal.

Four accepted records now define what the service must persist:

* [ADR 0005](./0005-workspace-model.md) and
  [ADR 0006](./0006-storage-architecture.md) fix the workspace tree, stable
  client-generated UUIDs, 128-bit SHA-256 content revisions, the
  `WorkspaceStore` trait and conformance suite, the filesystem backend under
  `<data>/workspace/` with `.writer/`, and the planned SQLx path in
  `writer-storage-sql` plus the backend copy command.
* [ADR 0010](./0010-pair-writing-models.md#story-notes-and-continuity-chaining-2026-11-28)
  proved that local-model continuity checking requires persisted per-chapter
  living-artifact slices keyed by document content hash, deterministic
  code-side merging, and verbatim quote provenance.
* [ADR 0011](./0011-background-agents-ux.md) specifies book-scoped living
  artifacts (`Story notes`, `Timeline`, `Reverse outline`, `Open threads`,
  per-chapter `Reader reaction`, and `The writer's own rules`) with
  `Extracted` / `Edited by you` / `Conflict` provenance, `Revert to
  extracted`, deleted-entry suppression, `Intentionally open` thread states,
  and recursive N-level `Session recap` rollups.
* [ADR 0012](./0012-pair-writing-experience.md) and
  [ADR 0013](./0013-pair-writing-agent-architecture.md) require durable chat
  threads with `findingId` handoffs, unread dots, `Stopped` and failed turns,
  exact reopening of every document source each turn or finding read after
  edits, renames, moves, or deletion, `Continuing against the current draft`
  revival, persisted findings with multi-document `passages[]` anchors,
  dismissals keyed by agent and exact text, reviewed-passage hashes, separate
  `What it read` disclosures and `AuditRecord` metrics, and zero prose in
  logs.

Meanwhile, the [change control ADR](../backlog/0027-change-control-adr.md)
has not been decided yet. Conversations and findings therefore need a
text-version reference that works immediately without commits, handles unsaved
editor drafts that commits never capture, and stays compatible with whatever
commit model backlog 27 chooses.

## Decision drivers

* Exact historical fidelity: `What it read` and `View text then` must reopen
  the exact text the agent read, including unsaved edits, even after the
  document is edited, renamed, moved, or deleted, and after the thread
  continues against a newer draft.
* Compact, deduplicated storage: repeated turns and reviews over an unchanged
  1 MiB document must not copy megabytes per turn.
* Clean deletion and privacy: deleting a thread must permanently erase every
  byte it recorded without touching manuscripts or living artifacts, and no
  conversation or manuscript text may ever enter logs, URLs, or error
  responses.
* Backend parity and simplicity: the same model and conformance suite must
  work cleanly on the filesystem backend today (with zero new crate
  dependencies) and on SQLite and PostgreSQL in `writer-storage-sql` later.
* Zero-wait navigation and KV-cache speed: opening Writer, any folder, any
  document, or any thread must read from storage with zero model calls, and
  revived-thread context must not break Ollama's prompt prefix cache on
  follow-up turns.
* ADR 0004 consistency: every new resource must fit `/api/v1/`, camelCase
  strict nullability, `Problem` errors, SSE framing, and mechanical OpenAPI
  convention checks.

## Considered options

### Conversation storage model

We compared three primary models, plus how background reviews relate to chat
threads:

| Aspect                        | Browser-only (IndexedDB / memory)                        | Service-stored with embedded copies or excerpts            | Service-stored with content-addressed snapshots (chosen)            |
|-------------------------------|----------------------------------------------------------|------------------------------------------------------------|---------------------------------------------------------------------|
| Survives reload and restart   | Only in one browser profile; lost in memory (backlog 60) | Yes, across browsers and restarts                          | Yes, across browsers and restarts                                   |
| Background chains and recaps  | Impossible; service owns chapter chains (ADR 0013)       | Works                                                      | Works                                                               |
| `View text then` exactness    | Breaks if excerpts only; bloats IndexedDB if full text   | Excerpts lose context; full copies repeat up to 1 MiB/turn | Exact verbatim text, stored once per distinct SHA-256 digest        |
| Survives edit, move, deletion | Only inside that browser                                 | Yes                                                        | Yes; snapshots live independently until unreferenced                |
| Storage footprint (10 turns)  | Duplicated per turn in browser quota                     | Up to 10x document size                                    | 1x document size while unchanged; 1 extra blob per distinct edit    |
| `evals/` `ServiceRuntime`     | Cannot inspect persisted turns or audit                  | Works                                                      | Works                                                               |
| ADR 0006 backend copy command | Misses browser-only state                                | Travels with backend                                       | Travels with backend; verified by SHA-256 digest                    |
| Permanent deletion cleanup    | Local browser wipe                                       | Simple single-record delete                                | Ref-counted GC deletes unreferenced snapshots in the same operation |

1. Browser-only conversations (rejected): fails ADR 0013's service-owned
   background agents, `evals/` service-level auditing, multi-browser access,
   and ADR 0006's copy command.
2. Service-stored conversations with embedded text excerpts or copies
   (rejected): excerpts cannot reopen the full read document (up to 19,000
   words) that ADR 0012 requires for `View text then` and `What it read`;
   embedding full copies inside each turn and finding multiplies storage on
   every follow-up turn and every pause review of an unchanged document.
3. Service-stored conversations pointing to content-addressed immutable
   snapshots (chosen): stores each distinct version of a document read by any
   turn or finding once by its SHA-256 digest, guarantees verbatim historical
   reopening across edits, renames, moves, and deletion, and works with or
   without change control.

### Background reviews as chat threads vs. peer entities

Backlog 37 and [backlog 35](../backlog/0035-service-background-review.md)
raised the option of storing each background review as a chat thread of its
own so one table holds all agent activity:

1. Background reviews stored as threads (rejected): mixes high-frequency
   ephemeral pause reviews with durable writer conversations, forces every
   `Chats` list query to filter out review threads, conflates chat `unread`
   state with passage underlines (which ADR 0012 explicitly keeps distinct),
   and breaks ADR 0012's deletion invariant because deleting a finding's
   discussion thread must not delete background review state or living
   artifacts.
2. Separate first-class entities sharing `snapshots` and `AuditRecord`
   (chosen): `threads` and `turns` model `Chat` conversations (including
   finding handoffs linked by `findingId`), while `findings`, `dismissals`,
   `reviewedHashes`, `artifacts`, `reactions`, `rules`, and `recaps` model
   background outputs. All of them reference the same immutable `snapshots`
   store and share one `AuditRecord` schema.

### Text-version reference vs. change control commits

1. Point turns to change control commits (rejected): backlog 27 comes later,
   and even after commits exist, ADR 0012 requires every chat turn and pause
   review to read the live draft including unsaved edits, which are never
   committed.
2. Point turns to automatic hidden commits created on every send (rejected):
   pollutes workspace commit history with unrequested snapshots and makes
   permanently deleting a chat thread conflict with immutable commit history.
3. Point turns and findings to agent-owned content-addressed UTF-8 snapshots
   keyed by full SHA-256 (chosen): works today with zero dependency on
   backlog 27, captures unsaved drafts verbatim, aligns mathematically with
   ADR 0006's 128-bit SHA-256 `revision` prefix, and allows backlog 27 to
   share an immutable blob layer later if desired.

### Filesystem backend persistence format

1. Plain atomic JSON files and content-addressed snapshot files under
   `<data>/workspace/.writer/agent/` (chosen): reuses ADR 0006's
   `.writer/tmp/` + `sync_all` + `rename` + directory-sync mechanism, keeps
   `writer-storage` free of SQLx/SQLite dependencies until
   [backlog 28](../backlog/0028-sqlite-backend.md) introduces
   `writer-storage-sql`, keeps every stored record human-inspectable with
   ordinary tools, and sits inside `.writer/`, which reconciliation already
   skips.
2. Embedded SQLite database inside `.writer/agent.db` even when
   `WRITER_STORAGE=filesystem` (rejected): pulls SQLx and bundled SQLite into
   `writer-storage` ahead of backlog 28, creates a hybrid backend where
   workspace items use files and agent state uses SQLite, and breaks ADR
   0006's clean crate boundary between `writer-storage` and
   `writer-storage-sql`.

### Revived-thread follow-up context

When a writer sends a follow-up message in a thread whose document changed
since the previous turn (after the `Continuing against the current draft`
divider):

1. Send only the current draft and earlier turns plus a short edited notice
   (rejected): forces the local 30B model to infer which earlier suggestions
   the writer already acted on by comparing old quotes against a full chapter.
2. Include a bounded paragraph-level diff on the first follow-up turn only
   (chosen): pure Rust computes a deterministic diff between the prior turn's
   snapshot and the current draft (under 1 ms, zero model calls), capped at
   500 words (falling back to a compact change summary when larger) and placed
   in that turn's user message rather than the `<document>` prefix. The pair
   writer immediately sees what the writer revised, and subsequent turns in
   the revived thread keep a byte-identical `[system]` + `<document>` +
   `<artifacts>` prefix for Ollama's KV cache.

## Decision

### Content-addressed immutable snapshots

Every document or excerpt text read by a chat turn, background finding, or
chapter reader reaction is stored as an immutable `TextSnapshot`:

| Field        | Type      | Meaning                                                                                 |
|--------------|-----------|-----------------------------------------------------------------------------------------|
| `snapshotId` | string    | Full 64-character lowercase hex SHA-256 of `content` UTF-8 bytes                        |
| `content`    | string    | Exact UTF-8 Markdown text as the agent read it (whole draft, or exact windowed excerpt) |
| `wordCount`  | integer   | Word count computed with `writer-agent`'s `count_words`                                 |
| `byteLength` | integer   | Exact UTF-8 byte length of `content` (bounded by ADR 0005's 1 MiB document limit)       |
| `createdAt`  | date-time | UTC RFC 3339 timestamp when this digest was first stored                                |

* Deduplication and ADR 0006 alignment: storing by full SHA-256 ensures every
  distinct text version is stored once across all threads, turns, findings,
  and reactions. Inside `writer-storage`, a whole saved document's
  `snapshotId` starts with ADR 0006's 128-bit `revision`, so service-side
  storage checks can compare them without recomputing a hash. Clients never
  rely on that prefix relationship and continue to treat `document.revision`
  as opaque per [ADR 0005](./0005-workspace-model.md#revisions) and
  [ADR 0006](./0006-storage-architecture.md#revisions). When the editor holds
  unsaved edits, the service hashes the live draft bytes submitted with the
  turn and stores that snapshot immediately; if the writer later saves those
  exact bytes, the snapshot already matches the saved document.
* Exact Markdown preservation: snapshots store the Markdown text captured
  before `writer-agent`'s deterministic `strip_markdown_inline` step, so
  `ReadOnlySourceView` renders paragraphs, headings, and emphasis faithfully
  and `snapshotId` matches ADR 0006's revision derivation.
* Windowed reads past 19,000 words: when a document exceeds ADR 0012's
  19,000-word limit, the turn stores two snapshots: the exact windowed
  excerpt sent to the model (referenced by the primary `document`
  `ReadSource.snapshotId` with `scope` set to `aroundSelection` or
  `aroundCursor` and by `Thread.lastTurnDocumentSnapshotId`), and the whole
  current draft (referenced by `Turn.draftSnapshotId` and
  `Thread.lastTurnDraftSnapshotId`). Reopening `What it read` or `View text
  then` loads the excerpt snapshot without re-running windowing heuristics,
  while revival detection and the revived-thread bounded diff compare the
  whole-draft snapshots so moving the cursor or selection never triggers a
  false edit banner or window-to-window diff. On whole-document reads (at
  most 19,000 words), both fields point to the exact same `snapshotId`,
  adding zero extra storage.
* Survival across workspace mutations:
  * Edits replace the document file in place and change its `revision`; every
    existing snapshot is immutable and untouched.
  * Renames and moves keep `documentId` (ADR 0005), and every `ReadSource`
    also captures `title` as it stood at read time so historical views stay
    accurate.
  * Deletion removes the document from `workspace/` while leaving every
    snapshot referenced by any surviving thread intact until the last thread
    referencing it is permanently deleted.

### Reconciling with the change control ADR (backlog 27)

Agent snapshots operate independently of change control. The
[change control ADR](../backlog/0027-change-control-adr.md) must preserve
three invariants:

1. Workspace commits never include agent state: commits capture only the
   writer's manuscript working state (`workspace.json` and `.md` files), never
   `.writer/agent/` or `agent_*` SQL tables. Manuscript diffs stay pure prose,
   and deleting a chat thread permanently removes everything it recorded
   without leaving copies in commit history.
2. Optional shared content-addressed blob storage: if backlog 27 chooses a
   content-addressed object store keyed by full SHA-256, it may deduplicate
   blobs across commits and agent snapshots only if commit retention and agent
   snapshot garbage collection track references independently, so deleting a
   thread never breaks a commit and pruning an automatic snapshot never breaks
   a thread.
3. Non-destructive restore: restoring a workspace or single document from a
   commit never deletes threads, snapshots, or writer-edited living-artifact
   overrides. Because restoring a document to earlier bytes restores its
   full SHA-256 digest, a thread whose `lastTurnDraftSnapshotId` matches the
   restored bytes automatically reflects that the draft matches again.

### Threads, turns, and revived-thread context

#### Thread model

| Field                        | Type                    | Meaning                                                                                                                               |
|------------------------------|-------------------------|---------------------------------------------------------------------------------------------------------------------------------------|
| `id`                         | string                  | Client-generated lowercase hyphenated UUID (ADR 0005 convention, idempotent create)                                                   |
| `documentId`                 | string                  | Stable UUID of the document open when the thread started                                                                              |
| `documentTitle`              | string                  | Latest known title of `documentId` (captured on turn/update, preserved after deletion)                                                |
| `documentDeleted`            | boolean                 | `true` once `documentId` has been deleted from the workspace; keeps the thread marked under `All chats`                               |
| `findingId`                  | string \| null          | Optional link to the finding that spawned this thread; unique across threads for idempotent handoffs                                  |
| `pinnedFinding`              | `PinnedFinding` \| null | Self-contained snapshot (`findingId`, `agent`, `quote`, `note`, `passages[]`) kept even if finding clears                             |
| `title`                      | string                  | 1 to 200 characters, derived from the first message or finding title without a model call                                             |
| `unread`                     | boolean                 | Set `true` when a turn completes; cleared via `PUT /api/v1/threads/{threadId}/read` once the writer views the thread                  |
| `streaming`                  | boolean                 | `true` while a turn is actively streaming in this thread                                                                              |
| `lastTurnDocumentSnapshotId` | string \| null          | `snapshotId` of the primary document reading (whole draft or windowed excerpt) from the latest completed or stopped turn              |
| `lastTurnDraftSnapshotId`    | string \| null          | `snapshotId` of the whole primary document draft at that latest turn (equals `lastTurnDocumentSnapshotId` on whole-document reads)    |
| `turnCount`                  | integer                 | Number of persisted turns in this thread                                                                                              |
| `createdAt`                  | date-time               | UTC RFC 3339 creation time                                                                                                            |
| `lastActivityAt`             | date-time               | UTC RFC 3339 timestamp of creation or latest turn activity; drives `Chats` list ordering                                              |

* Idempotent creation and finding handoffs: `POST /api/v1/threads` takes a
  client-generated `threadId`. If `threadId` already exists, it returns `200`
  with that thread. If `findingId` is supplied and a thread for that
  `findingId` already exists, it returns `200` with the existing thread
  (ignoring the new `threadId`) so `Answer in Chat` and `Discuss in Chat`
  always resume the finding's single thread across reloads and double-clicks.
* Revival detection: when the webapp opens a thread for the active document,
  it computes the full 64-character lowercase SHA-256 of the current editor
  draft's UTF-8 bytes and compares it against `thread.lastTurnDraftSnapshotId`
  (never slicing or parsing `document.revision`, preserving ADR 0005 and ADR
  0006 opacity). When they differ, the thread displays ADR 0012's `Document
  edited since this chat` banner with `View text then` opening
  `GET /api/v1/snapshots/{lastTurnDocumentSnapshotId}` (the exact text the
  prior turn read, whether whole draft or windowed excerpt).

#### Turn model

| Field                          | Type                    | Meaning                                                                                                   |
|--------------------------------|-------------------------|-----------------------------------------------------------------------------------------------------------|
| `id`                           | string                  | Client-generated lowercase hyphenated UUID                                                                |
| `threadId`                     | string                  | Parent thread UUID                                                                                        |
| `sequence`                     | integer                 | 1-based monotonic turn index within the thread                                                            |
| `initiator`                    | `TurnInitiator`         | `writer` or `findingHandoff` (who or what started the turn)                                               |
| `userMessage`                  | string                  | The writer's prompt text (up to 64 KiB UTF-8)                                                             |
| `assistantReply`               | string                  | Complete reply, partial text if `stopped` or `failed`, or empty before first token                        |
| `status`                       | `TurnStatus`            | `streaming`, `completed`, `stopped`, or `failed`                                                          |
| `errorCode`                    | `ProblemCode` \| null   | Set when `status` is `failed`; `null` otherwise                                                           |
| `draftSnapshotId`              | string                  | `snapshotId` of the whole primary document draft when this turn started (deduplicated on whole reads)     |
| `continuedAgainstCurrentDraft` | boolean                 | `true` when the primary document's whole-draft snapshot changed since the prior turn (revival divider)    |
| `selection`                    | `TurnSelection` \| null | Exact selected passage (`{ text }`) focused on for this turn                                              |
| `addedDocuments`               | `TurnAddedDocument[]`   | Documents attached via `+ Context` (`{ documentId, title, snapshotId, wordCount }`)                       |
| `whatItRead`                   | `WhatItRead`            | Collapsed UI disclosure facts (`sources[]`, `reason`, `trigger`, `model`, `promptVersion`, word counts)   |
| `createdAt`                    | date-time               | UTC RFC 3339 timestamp when the turn started                                                              |
| `completedAt`                  | date-time \| null       | UTC RFC 3339 timestamp when the turn reached `completed`, `stopped`, or `failed`                          |

* `TurnStatus` persistence and explicit `Stop`:
  * `streaming` is written immediately when `POST /api/v1/threads/{threadId}/turns`
    starts (with `userMessage`, `draftSnapshotId`, `selection`,
    `addedDocuments`, and resolved `snapshotId`s), and `AgentCoordinator`
    spawns the turn inside a managed Tokio task holding the single GPU permit.
    If the service crashes mid-stream, startup recovery marks any orphaned
    `streaming` turn `failed` with `internalError` so no thread is left stuck
    streaming.
  * Clicking `Stop` sends `DELETE /api/v1/threads/{threadId}/stream`
    (`deleteThreadStream`, `204`), which signals the turn's cancellation
    token and drops the upstream provider stream immediately. The service
    persists whatever partial `assistantReply` arrived with
    `status: "stopped"`, updates `lastActivityAt`,
    `lastTurnDocumentSnapshotId`, and `lastTurnDraftSnapshotId`, emits a
    terminal `done` event carrying the finalized `stopped` turn if the SSE
    response is still connected, and releases the GPU permit.
  * Closing or dropping the SSE connection (a reload, closed tab, or network
    hiccup) does not stop the turn or record `status: "stopped"`: honoring
    ADR 0012 ("only `Stop`, or deleting the thread, ends it early"), the
    managed task finishes in `AgentCoordinator`, persists `status: "completed"`
    (or `"failed"` on provider error), sets `thread.unread = true`, and
    publishes a thread-activity event on `GET /api/v1/pair-writer/events`.
    Following ADR 0004, a client whose SSE connection closes without `done`
    or `error` treats the stream as interrupted and resyncs from
    `GET /api/v1/threads/{threadId}`, `GET /api/v1/threads/{threadId}/turns`,
    and `GET /api/v1/pair-writer/events`.
  * Unread state: every completed turn sets `thread.unread = true` and emits
    an unread/activity event on `GET /api/v1/pair-writer/events`. If the
    writer is actively viewing that thread when `done` arrives, the webapp
    immediately clears `unread` via `PUT /api/v1/threads/{threadId}/read`;
    if the writer switched threads, tabs, or documents, collapsed the pane,
    or reloaded while the reply finished, the unread dot remains lit until
    the writer opens that thread.
  * A provider error or timeout emits an ADR 0004 `error` SSE event and
    persists `status: "failed"`, `errorCode`, and any partial reply so the
    writer's message stays visible with `Retry`. Retrying sends a new turn
    against the current draft.
* Revived-thread bounded diff:
  * When a new turn's whole-draft `draftSnapshotId` differs from
    `thread.lastTurnDraftSnapshotId`, the service sets
    `continuedAgainstCurrentDraft = true` and loads the prior turn's
    whole-draft snapshot (`thread.lastTurnDraftSnapshotId`).
  * On that first follow-up turn only, `writer-agent` computes a deterministic
    paragraph-level diff in pure Rust (under 1 ms) comparing the prior
    whole-draft snapshot to the current whole draft, capped at 500 words
    (falling back to a compact counts-only note such as added, modified, and
    removed paragraph counts if the diff exceeds 500 words). Because both
    sides are whole drafts, moving the cursor or selection window on a
    document past 19,000 words never triggers `continuedAgainstCurrentDraft`
    or reports out-of-window paragraphs as added or removed.
  * `PromptTemplate::render_messages` attaches that bounded diff to the
    follow-up user message block rather than the initial `[system]` +
    `<document>` + `<artifacts>` prefix. Later turns on the same current draft
    therefore reuse Ollama's KV cache with zero diff overhead, and if the
    19,000-word reading budget is tight, the diff drops before recent thread
    history.

### `What it read` disclosure and `AuditRecord`

Every turn, finding, chapter reader reaction, living-artifact extraction, and
session recap records two cleanly separated views of execution metadata:

* `WhatItRead` (returned inline on `Turn`, `Finding`, and `ReaderReaction` for
  ADR 0012's collapsed `What it read` disclosure):
  * `sources`: array of `ReadSource` (`kind`: `document`, `selection`,
    `finding`, `contextDocument`, `livingArtifact`, `history`, `diff`;
    nullable `documentId`, `title`, `scope`, `snapshotId`, `artifactKind`;
    required `wordCount` and `label`). Every `document` and `contextDocument`
    entry carries a non-null `snapshotId` that opens verbatim via
    `GET /api/v1/snapshots/{snapshotId}`.
  * `reason`: service-authored plain English sentence built strictly from
    recorded facts (such as `"Writer message in chat thread"` or
    `"Pause review by Weak prose on 2 changed paragraphs"`), never generated
    by a model.
  * `trigger`: enum (`writerMessage`, `findingHandoff`, `typingPause`,
    `chapterSettled`, `artifactEdited`, `sessionIdle`).
  * `model`: exact model identifier (for example `gemma4:31b-mlx`).
  * `promptVersion`: `<name>@<12-char-sha256>` (ADR 0013).
  * `totalWords` and `droppedHistoryTurns`.
* `AuditRecord` (stored beside every turn and background output, exposed via
  `GET /api/v1/threads/{threadId}/audit`, `GET /api/v1/findings/{findingId}/audit`,
  and JSON thread exports, never rendered inside `What it read`):
  * All `WhatItRead` fields, plus `promptDigest` (full 64-character SHA-256 of
    the prompt template bytes), `outcome` (`completed`, `stopped`, `preempted`,
    `paused`, `failed`), `errorCode` (`ProblemCode | null`), `startedAt`,
    `completedAt`, and `metrics` (`firstTokenMs`, `totalMs`, `loadMs`,
    `promptEvalMs`, `evalMs`, `promptTokens`, `outputTokens`, all required
    nullable integers matching `writer-agent`'s `ReplyMetrics`).
  * Because `AuditRecord` keys cleanly on `(model, promptDigest)` without
    coupling to prose, [backlog 55](../backlog/0055-compare-models-in-use.md)
    can attach per-model trial preferences and act/dismiss counters cleanly.

### Findings, dismissals, and reviewed-passage hashes

Background review stores three small collections keyed to documents:

* `Finding`:
  * `id` (UUID), `documentId` (primary document), `agent` (camelCase agent
    identifier such as `weakProse`, `clarity`, `openQuestions`, `povAndTense`,
    `repetition`, `continuity`, `scenePurposeAndPacing`, `characterVoice`,
    `writerRules`), `category` (`prose`, `continuity`, `questions`, `chapter`,
    `rules`), `confidence` (number 0.0 to 1.0), `note` (advice-only text),
    `passages` (non-empty array of ADR 0013 durable anchors:
    `{ documentId, contentHash, blockKind, quote, snapshotId }` (one item for
    single-passage craft checks, two or more across chapters for `Continuity
    check`), `whatItRead`, `createdAt`, plus its stored `AuditRecord`.
  * When a document reopens or changes outside Writer, the webapp reads
    `GET /api/v1/documents/{documentId}/findings` with zero model calls and
    reattaches each finding strictly where its `quote` still matches verbatim
    (preferring the block with matching `contentHash`). Unmatched findings are
    dropped cleanly.
  * When a new pause or chapter review replaces findings for reviewed passages
    or an agent, superseded findings are removed and any snapshot referenced
    only by those superseded findings is garbage-collected immediately.
* `Dismissal`:
  * Keyed uniquely by `(documentId, agent, quoteSha256)` storing `id` (UUID),
    `documentId`, `agent`, `quote`, `quoteSha256` (full SHA-256 of the exact
    quoted text), and `dismissedAt`.
  * Suppresses that agent from emitting findings on that exact passage text
    across sessions until the writer edits the passage. Never suppresses other
    agents or altered text.
* `ReviewedPassageHash`:
  * Keyed uniquely by `(documentId, passageContentHash, agent, promptVersion)`
    with `reviewedAt`.
  * Checked before calling Ollama so reopening a document, editing an
    unrelated paragraph, or restarting the service makes zero model calls on
    unchanged text. Pruned automatically per document whenever a save or
    review reports the current set of passage hashes.

### Book-scoped living artifacts, reactions, rules, and session recaps

#### Book scope resolution

Every document resolves a `bookRootId` from the workspace tree:

* For any document nested inside a folder, `bookRootId` is the UUID of its
  top-level ancestor folder (`parentId == null`).
* For a top-level document directly under the workspace root (`parentId == null`),
  `bookRootId` is that document's own `documentId`.

This keeps a novel and a technical book in the same workspace strictly
isolated in `Reference`. When a document or folder moves across book
boundaries via `WorkspaceStore::place` (for example, moving a chapter into
another top-level folder, moving a top-level document into a folder, nesting
one top-level folder inside another, or promoting a nested folder to the
workspace root), the service invokes `AgentStore::on_items_moved` (and
startup/external-move reconciliation runs the same re-scoping if a move
happened outside Writer):

* Extracted slices: each moved document's `ArtifactSlice` records move from
  `oldBookRootId` to `newBookRootId`, updating `bookRootId` and recomputing
  each entry's opaque `entryId` under `newBookRootId` so the old book drops
  those chapters immediately and the new book includes them on the next merge
  with zero model calls.
* Retired book roots: when a former top-level document is moved into a folder
  or top-level folder B is nested inside top-level folder A, every
  `ArtifactOverride`, `ArtifactSuppression`, and `OpenThreadState` under the
  retired `oldBookRootId` migrates to `newBookRootId` with recomputed
  `entryId`s (on `(artifactKind, entryKey)` collision, an existing override
  in `newBookRootId` wins, `suppressedCitations[]` are unioned, and
  `intentionallyOpen` is preserved if either side set it), and the empty
  retired directory is removed.
* Partial moves out of a surviving book: any `ArtifactOverride` or
  `OpenThreadState` whose `entryKey` is no longer cited by any remaining
  slice in `oldBookRootId` migrates to `newBookRootId` when all of its moved
  slices share that destination (without overwriting an existing destination
  override); if `oldBookRootId` still cites that `entryKey`, its overlay
  stays in `oldBookRootId`. `ArtifactSuppression.suppressedCitations[]` is
  partitioned by `documentId` so suppressed citations follow their moved
  documents while citations for remaining documents stay behind, dropping any
  suppression whose citation list becomes empty.
* Client refresh: after `on_items_moved` commits, the service publishes an
  artifact-refresh event on `GET /api/v1/pair-writer/events` so open clients
  reload `Reference` with the updated scopes and `entryId`s.

#### Living-artifact slices and writer overlays

Living artifacts use one generalized schema across all Wave 1 book artifacts
(`storyNotes`, `timeline`, `reverseOutline`, `openThreads`) and ADR 0011's
deferred nonfiction seam (`terminology`, `conceptOrder` in
[backlog 58](../backlog/0058-nonfiction-agents.md)):

* Opaque `entryId` and `ArtifactEntry` response:
  * Each extracted or merged entry has an internal `entryKey` (deterministic
    canonical key used by ADR 0013's code-side merge, such as normalized
    character name or scene key). Because `entryKey` is derived from
    manuscript text, it never appears in URL paths, query strings, logs, or
    error payloads (ADR 0004).
  * Externally, every entry is identified by an opaque 64-character lowercase
    hex `entryId`, computed deterministically as
    `SHA-256("writer-artifact-entry-v1\0" + bookRootId + "\0" + artifactKind + "\0" + entryKey)`.
  * Each merged `ArtifactEntry` returned by `GET /api/v1/artifacts` carries
    `entryId`, `bookRootId`, `artifactKind`, `category`, `title`, structured
    `fields`, `provenance` (`extracted`, `editedByYou`, or `conflict`),
    `stale` (boolean), `citations[]`, and `threadState` (nullable
    `OpenThreadState` status for `openThreads`).
  * `AgentStore` stores `entryId` alongside `(bookRootId, artifactKind,
    entryKey)` on slices and overlays and resolves `{entryId}` path
    parameters back to `(bookRootId, artifactKind, entryKey)` inside the
    service, returning `404 notFound` when unknown.
* Per-chapter extracted slice (`ArtifactSlice`), keyed by
  `(bookRootId, documentId, artifactKind)`:
  * Stores `contentHash` (the chapter's ADR 0006 `revision` when extracted,
    used to skip re-extracting unchanged chapters), `extractedAt`,
    `whatItRead`, `audit`, and `entries[]`.
  * Each extracted entry stores `entryId`, `entryKey`, `category`, `title`,
    structured `fields` (JSON object typed per `artifactKind`), and
    `citations[]` (`{ documentId, contentHash, quote }`), where
    `citations[].contentHash` is the citing passage block's SHA-256 hash
    (matching ADR 0013's durable passage anchor, distinct from
    `ArtifactSlice.contentHash`).
  * Replacing a chapter's slice is atomic per `(documentId, artifactKind)` so
    unchanged chapters are never re-extracted and a mid-chain crash leaves
    earlier chapters intact.
* Writer override (`ArtifactOverride`), keyed by
  `(bookRootId, artifactKind, entryKey)` and indexed by `entryId`:
  * Created or updated when the writer clicks plain `Save` inline.
  * Stores `entryId` and the writer's authoritative `title` and `fields` plus
    `editedAt`.
  * During ADR 0013's deterministic code-side merge, an override always wins
    over extracted values and sets `provenance = "editedByYou"` without
    deleting the underlying extracted slice. Clicking `Revert to extracted`
    deletes the `ArtifactOverride`, restoring the extracted entry immediately
    and re-running affected downstream checks (`Continuity check`, `Character
    voice`).
* Conflict detection:
  * When no `ArtifactOverride` exists and two chapter slices disagree on a
    canonical field for the same `entryKey`, the deterministic merge emits
    `provenance = "conflict"` carrying both chapters' `citations[]` verbatim
    so `Continuity check` flags both passages and `Reference` highlights the
    conflict.
* Deleted-entry suppression (`ArtifactSuppression`), keyed by
  `(bookRootId, artifactKind, entryKey)` and indexed by `entryId`:
  * Recorded when a writer deletes an extracted entry, storing `entryId`,
    `suppressedCitations[]` (each citing `{ documentId, contentHash,
    quoteSha256, quote }` captured at deletion time, where `contentHash` is
    the citing passage block's SHA-256 and `quoteSha256` is the full SHA-256
    of the exact verbatim `quote`), and `deletedAt`.
  * Later merges suppress that extracted entry while any citation in
    `suppressedCitations[]` still has its verbatim `quote` present in its
    document (or matches a re-extracted citation's `(documentId,
    quoteSha256)` or passage `contentHash`). An unrelated typo fix elsewhere
    in the chapter changes the chapter's `revision` without lifting the
    suppression.
  * A suppression lifts automatically only when none of its suppressed
    `quote`s still appear verbatim in their documents and a fresh chapter
    extraction re-emits the entry from edited text, matching
    [ADR 0011](./0011-background-agents-ux.md#living-artifacts-reading-correcting-and-trust).
* `Intentionally open` thread state (`OpenThreadState`), keyed by
  `(bookRootId, entryKey)` and indexed by `entryId`:
  * Stores `entryId` and `status`: `open` (default), `resolved`, or
    `intentionallyOpen`, with `updatedAt`. `intentionallyOpen` survives
    re-extraction and stops open-thread nudges without deleting the entry
    from `Reference`.
* Entry staleness:
  * On read, the service takes a fast path first: if every citing document's
    current `revision` from `WorkspaceStore` still matches its
    `ArtifactSlice.contentHash`, no citing chapter has unsliced edits and
    `stale` is `false` with zero document-content reads.
  * When a citing document's current `revision` differs from its slice's
    `contentHash` (or was edited outside Writer), the service checks each
    cited passage in that document: an entry is marked `stale: true` only
    when a cited `quote` no longer appears verbatim or its containing passage
    block's `contentHash` changed and no fresh slice for that chapter has
    landed yet. Chapter re-extraction clears `stale` once the new slice
    lands. An `Edited by you` override remains authoritative and surfaces
    `stale: true` strictly when its underlying cited passage moved on, never
    on unrelated edits elsewhere in the chapter.

#### Per-chapter Reader reaction

`ReaderReaction` is stored per `documentId` (latest settled read): `documentId`,
`contentHash`, `snapshotId`, `engagement`, `confusion`, `predictions`,
`stale` (true when current document `revision != contentHash`), `whatItRead`,
`createdAt`, and its `AuditRecord`. Returned beside active findings on
`GET /api/v1/documents/{documentId}/findings` so ADR 0011's collapsible
chapter card renders with zero extra requests.

#### The writer's own rules

`WriterRule` stores: `id` (client-generated UUID), `scopeId` (nullable
`itemId`; `null` means workspace-wide in Wave 1 /
[backlog 53](../backlog/0053-writer-rules.md), ready for folder and document
inheritance in [backlog 54](../backlog/0054-agent-settings-tree.md)), `title`
(1 to 200 characters), `description` (1 to 2,000 characters), `enabled`
(boolean), `createdAt`, and `updatedAt`. When zero enabled rules apply to a
document, `AgentCoordinator` runs zero rule-check model calls.

#### Lightweight session changes and recursive Session recaps

* `SessionChangeRecord`: recorded on document create, content save, rename,
  move, and delete. Holds `documentId`, `sessionId`, `eventKind`,
  `wordCountBefore`, `wordCountAfter`, `revisionBefore`, `revisionAfter`, and
  `recordedAt`, with zero manuscript prose stored. Bounded to the most recent
  sessions (retaining the latest 20 completed sessions plus the active
  session) so metadata stays tiny.
* `PreparedRecap`: keyed by `scopeKey` (`workspace`, `folder:{folderId}`, or
  `document:{documentId}`):
  * Stores `scopeKind` (`workspace`, `folder`, `document`), `itemId` (`null`
    for workspace), `summary`, `suggestedNextStep`, `changedDocuments[]`
    (unique `documentId`s with `title`, `wordDelta`, `lastChangedAt`, and
    optional `quote` link, deduplicated by `documentId` so no file is ever
    counted twice at any depth), `sourceDigest` (SHA-256 over the sorted child
    digests or file revision), `sessionId`, `dismissedSessionId` (for file
    banner dismissal), `computedAt`, `whatItRead`, and `audit`.
  * When a file changes and idles, the service refreshes that file's
    `PreparedRecap` from `SessionChangeRecord` plus available `Reverse
    outline` and `Open threads` (requiring no fiction artifacts on technical
    documents), then rolls up bottom-up along its `parentId` chain to the
    workspace root without touching unrelated sibling trees.
  * Reading any scope returns `PreparedRecap` (or an explicit empty
    `hasActivity: false` state) directly from storage with zero model calls.

### Storage interface and backends

#### Crate boundaries and `AgentStore` trait

Following [ADR 0002](./0002-service-architecture.md),
[ADR 0006](./0006-storage-architecture.md), and
[ADR 0013](./0013-pair-writing-agent-architecture.md), storage is decoupled
from the API and agent logic through an explicit, object-safe async
`AgentStore` trait so switching from the filesystem backend to SQLite,
PostgreSQL, or any future storage engine requires only a new backend
implementation and zero changes to `writer-domain`, `writer-agent`,
`writer-api`, or `webapp/`:

* `writer-domain` owns the pure, I/O-free domain types and validation rules
  for threads, turns, snapshots, `WhatItRead`, `AuditRecord`, findings,
  dismissals, living artifacts, writer rules, session changes, recaps, and
  cursor tokens.
* `writer-storage` defines `AgentStore` alongside `WorkspaceStore`, returning
  `StoreFuture<'_, T>` (`Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + '_>>`)
  so handlers and adapters hold it as `Arc<dyn AgentStore>` without generic
  parameters or concrete backend coupling:

```rust
pub trait AgentStore: Send + Sync {
    // Content-addressed immutable snapshots
    fn put_snapshot(&self, content: Markdown) -> StoreFuture<'_, TextSnapshot>;
    fn get_snapshot(&self, id: &SnapshotId) -> StoreFuture<'_, TextSnapshot>;

    // Chat threads, turns, unread state, audit, and permanent deletion with GC
    fn list_threads(&self, query: ThreadListQuery) -> StoreFuture<'_, Page<ThreadSummary>>;
    fn create_thread(&self, thread: NewThread) -> StoreFuture<'_, CreatedThread>;
    fn get_thread(&self, id: ThreadId) -> StoreFuture<'_, Thread>;
    fn list_turns(&self, id: ThreadId, page: PageQuery) -> StoreFuture<'_, Page<Turn>>;
    fn begin_turn(&self, turn: NewTurn) -> StoreFuture<'_, Turn>;
    fn finish_turn(&self, update: TurnCompletion) -> StoreFuture<'_, Turn>;
    fn mark_thread_read(&self, id: ThreadId, read: bool) -> StoreFuture<'_, Thread>;
    fn thread_audit(&self, id: ThreadId) -> StoreFuture<'_, Vec<TurnAudit>>;
    fn delete_thread(&self, id: ThreadId) -> StoreFuture<'_, ()>;

    // Background findings, dismissals, and reviewed-passage hashes
    fn list_document_findings(&self, document_id: ItemId) -> StoreFuture<'_, DocumentFindings>;
    fn replace_document_findings(&self, update: FindingsUpdate) -> StoreFuture<'_, Vec<Finding>>;
    fn finding_audit(&self, id: FindingId) -> StoreFuture<'_, AuditRecord>;
    fn delete_finding(&self, id: FindingId) -> StoreFuture<'_, ()>;
    fn list_dismissals(&self, document_id: ItemId) -> StoreFuture<'_, Vec<Dismissal>>;
    fn create_dismissal(&self, dismissal: NewDismissal) -> StoreFuture<'_, CreatedDismissal>;
    fn delete_dismissal(&self, document_id: ItemId, id: DismissalId) -> StoreFuture<'_, ()>;
    fn reviewed_hashes(&self, document_id: ItemId) -> StoreFuture<'_, Vec<ReviewedPassageHash>>;
    fn record_reviewed_hashes(&self, document_id: ItemId, hashes: Vec<ReviewedPassageHash>) -> StoreFuture<'_, ()>;

    // Book-scoped living artifacts, overlays, and chapter reader reactions
    fn list_artifact_slices(&self, book_root_id: ItemId, kind: Option<ArtifactKind>) -> StoreFuture<'_, Vec<ArtifactSlice>>;
    fn replace_artifact_slice(&self, slice: ArtifactSlice) -> StoreFuture<'_, ()>;
    fn list_artifact_overlays(&self, book_root_id: ItemId) -> StoreFuture<'_, ArtifactOverlays>;
    fn resolve_artifact_entry(&self, entry_id: &ArtifactEntryId) -> StoreFuture<'_, ArtifactEntryRef>;
    fn replace_artifact_override(&self, entry: ArtifactOverride) -> StoreFuture<'_, ()>;
    fn delete_artifact_override(&self, entry_id: &ArtifactEntryId) -> StoreFuture<'_, ()>;
    fn suppress_artifact_entry(&self, suppression: ArtifactSuppression) -> StoreFuture<'_, ()>;
    fn replace_open_thread_state(&self, state: OpenThreadState) -> StoreFuture<'_, ()>;
    fn replace_reader_reaction(&self, reaction: ReaderReaction) -> StoreFuture<'_, ()>;

    // Writer rules, lightweight session changes, recursive recaps, and settings
    fn list_rules(&self, scope_id: Option<ItemId>) -> StoreFuture<'_, Vec<WriterRule>>;
    fn create_rule(&self, rule: NewWriterRule) -> StoreFuture<'_, CreatedRule>;
    fn replace_rule(&self, id: RuleId, update: RuleUpdate) -> StoreFuture<'_, WriterRule>;
    fn delete_rule(&self, id: RuleId) -> StoreFuture<'_, ()>;
    fn append_session_change(&self, change: SessionChangeRecord) -> StoreFuture<'_, ()>;
    fn list_session_changes(&self, query: SessionChangeQuery) -> StoreFuture<'_, Vec<SessionChangeRecord>>;
    fn get_recap(&self, scope: RecapScope) -> StoreFuture<'_, Option<PreparedRecap>>;
    fn replace_recap(&self, recap: PreparedRecap) -> StoreFuture<'_, ()>;
    fn dismiss_document_recap(&self, document_id: ItemId, session_id: SessionId) -> StoreFuture<'_, ()>;
    fn get_settings(&self) -> StoreFuture<'_, AgentSettings>;
    fn replace_settings(&self, settings: AgentSettings) -> StoreFuture<'_, AgentSettings>;

    // Workspace lifecycle coordination and backend-agnostic copy/migration
    fn on_items_moved(&self, moves: &[BookScopeChange], retired_book_roots: &[ItemId]) -> StoreFuture<'_, ()>;
    fn on_documents_deleted(&self, document_ids: &[ItemId], deleted_book_roots: &[ItemId]) -> StoreFuture<'_, ()>;
    fn export_agent_state(&self) -> StoreFuture<'_, AgentStateDump>;
    fn import_agent_state(&self, dump: AgentStateDump) -> StoreFuture<'_, ()>;
}
```

* Conformance suite: `writer-storage` expands its `conformance` feature with
  an `agent_conformance_tests!` macro that exercises every `AgentStore` method
  (idempotent creates, cursor pagination, snapshot deduplication and GC on
  delete, crash-safe recovery of `streaming` turns, `on_items_moved` across
  book-root changes and folder merges, `on_documents_deleted`, opaque
  `entryId` resolution, override/revert/passage-suppression semantics, and
  full `export_agent_state` -> `import_agent_state` round trips). Any new
  storage backend (`SqliteStore`, `PostgresStore`, or a later engine) proves
  drop-in compatibility by passing both `conformance_tests!` and
  `agent_conformance_tests!`.
* Only `writer-server` selects and instantiates the concrete backend from
  configuration (`WRITER_STORAGE`), passing `Arc<dyn WorkspaceStore>` and
  `Arc<dyn AgentStore>` into `writer-api` and adapting them to `writer-agent`'s
  narrow async port traits (`ConversationRepository`, `FindingsRepository`,
  `ArtifactRepository`, `RecapRepository`, `DocumentReader`). Because
  `writer-agent` never depends on `writer-storage`, it stays independently
  unit-testable with in-memory fakes.
* Workspace lifecycle hooks:
  * Move hook: moving a document or folder through `WorkspaceStore::place`
    computes any documents whose `bookRootId` changed and any retired book
    roots, and invokes `AgentStore::on_items_moved` (in the same SQL
    transaction on SQL backends, and immediately after the committed rename
    on the filesystem backend, with startup and external-move reconciliation
    catching any crash between the two or any move made outside Writer) so
    slices, overrides, suppressions, and open-thread states never strand
    under an old book root.
  * Deletion hook: deleting a document or folder through
    `WorkspaceStore::delete` invokes `AgentStore::on_documents_deleted` (in
    the same SQL transaction on SQL backends, and immediately after the
    committed trash rename on the filesystem backend, with startup
    reconciliation catching any crash between the two) so deleted-document
    threads are always marked `documentDeleted = true` and document-owned
    findings, dismissals, reviewed hashes, slices, reactions, and file recaps
    are cleaned up.

#### Filesystem backend (`.writer/agent/`)

All agent data persists under `<data>/workspace/.writer/agent/` inside the
existing workspace folder, protected by ADR 0006's exclusive `.writer/lock`
file and written with ADR 0006's `.writer/tmp/` + `sync_all` + `rename` +
directory-sync atomic write helper:

```text
<data>/workspace/
  .writer/
    workspace.json
    lock
    tmp/
    trash/
    agent/
      format.json                       {"format": 1}
      settings.json                     persisted global Pause and model choices
      snapshots/
        ab/
          ab12...64hex.md               immutable UTF-8 snapshot (2-hex fan-out)
        refs.json                       rebuildable snapshot reference index
      threads/
        index.json                      thread summaries for fast cursor listing
        <threadId>.json                 full thread metadata, turns, and audits
      findings/
        <documentId>.json               active findings, dismissals, reviewed hashes
      reactions/
        <documentId>.json               per-chapter Reader reaction
      artifacts/
        <bookRootId>/
          slices/<documentId>.json      per-chapter extracted artifact slices
          overrides.json                Edited-by-you overrides, suppressions, open-thread states
      rules.json                        the writer's own rules
      recaps/
        changes.json                    bounded zero-prose session change records
        workspace.json                  prepared workspace root recap
        folders/<folderId>.json         prepared directory tree recap
        documents/<documentId>.json     prepared file recap and banner dismissal
```

* Concurrency: `FilesystemStore` holds an independent `tokio::sync::RwLock`
  for `.writer/agent/` beside the workspace index lock (always acquiring
  workspace lock before agent lock when both are needed, preventing deadlock),
  running each blocking `std::fs` sequence in one `spawn_blocking` task behind
  the store's bounded semaphore, matching ADR 0006.
* Crash recovery: every JSON file write is atomic via `.writer/tmp/`. Snapshot
  files are immutable and written with `persist_noclobber` (an existing file
  at the same SHA-256 path already holds identical bytes). On open, if any
  turn was left in `streaming`, recovery marks it `failed` (`internalError`);
  if `refs.json` or `threads/index.json` is missing or inconsistent after a
  crash between two file writes, startup rebuilds it from `threads/*.json`,
  `findings/*.json`, and `reactions/*.json`, and deletes any unreferenced
  snapshot files.
* Reconciliation: ADR 0006's tree reconciliation already skips `.writer/`.
  When reconciliation discovers that a document was moved across book roots
  or deleted outside Writer, it invokes `on_items_moved` or
  `on_documents_deleted` so book scopes stay accurate and deleted documents'
  threads are marked `documentDeleted = true` on the very next read.
* No new dependencies: `writer-storage` already depends on `serde`,
  `serde_json`, `sha2`, `tempfile`, `tokio`, `uuid`, and `tracing`.

#### SQLite and PostgreSQL backends (`writer-storage-sql`, planned)

When [backlog 28](../backlog/0028-sqlite-backend.md) builds
`writer-storage-sql` (SQLx 0.9, WAL + `synchronous = FULL` on SQLite, row
serialization lock on PostgreSQL, forward-only migrations in
`migrations/sqlite/` and `migrations/postgres/`), `AgentStore` lives in the
same database alongside `items` and `contents`:

* `agent_snapshots` (`snapshot_id PRIMARY KEY`, `content`, `word_count`,
  `byte_length`, `created_at`)
* `agent_threads` (`thread_id PRIMARY KEY`, `document_id`, `document_title`,
  `document_deleted`, `finding_id UNIQUE`, `pinned_finding_json`, `title`,
  `unread`, `last_turn_snapshot_id`, `last_turn_draft_snapshot_id`,
  `turn_count`, `created_at`, `last_activity_at`), indexed on
  `(last_activity_at DESC, thread_id DESC)` and
  `(document_id, last_activity_at DESC, thread_id DESC)`
* `agent_turns` (`turn_id PRIMARY KEY`, `thread_id REFERENCES agent_threads
  ON DELETE CASCADE`, `sequence`, `initiator`, `user_message`,
  `assistant_reply`, `status`, `error_code`, `draft_snapshot_id`,
  `continued_against_current_draft`, `selection_json`,
  `added_documents_json`, `what_it_read_json`, `audit_json`, `created_at`,
  `completed_at`)
* `agent_snapshot_refs` (`snapshot_id REFERENCES agent_snapshots`, `owner_kind`,
  `owner_id`, PRIMARY KEY `(snapshot_id, owner_kind, owner_id)`), which makes
  reference-counted snapshot GC an indexed SQL delete inside the same
  transaction as `delete_thread` or finding replacement
* `agent_findings`, `agent_dismissals`, `agent_reviewed_hashes`,
  `agent_artifact_slices`, `agent_artifact_overrides` (indexed by `entry_id`),
  `agent_artifact_suppressions` (indexed by `entry_id`),
  `agent_open_thread_states` (indexed by `entry_id`),
  `agent_reader_reactions`, `agent_writer_rules`, `agent_session_changes`,
  `agent_session_recaps`, and `agent_settings`

#### Copy command

ADR 0006's planned backend copy command ([backlog 28](../backlog/0028-sqlite-backend.md))
copies both the workspace tree and the complete agent state (snapshots,
threads, turns, audit records, findings, dismissals, reviewed hashes, living
artifacts, overrides, suppressions, reactions, rules, recaps, and settings) by
default, verifying tree revisions, snapshot SHA-256 digests, and entity counts
against the source while never modifying the source. Passing
`--workspace-only` copies only the workspace folders and Markdown documents
for writers who want a clean manuscript-only export.

### Pagination scheme (amending ADR 0004)

`GET /api/v1/threads` is the first collection whose size the service does not
bound. This record settles
[ADR 0004](./0004-api-conventions.md#deferred-decisions)'s deferred
pagination decision for all unbounded Writer collections (including
[backlog 27](../backlog/0027-change-control-adr.md)'s future `commits` list):

* Query parameters: optional `cursor` (opaque URL-safe base64 string without
  padding; omit for the first page) and optional `limit` (integer 1 to 100,
  default 50). Following [ADR 0004](./0004-api-conventions.md#errors)'s query
  parameter rule, an unparseable or out-of-range `limit` or an unparseable or
  mismatched `cursor` returns `400 malformedRequest` with `errors: []` and a
  service-authored `detail` that never echoes submitted values.
* Collection response shape: every paginated collection returns
  `{ "items": [...], "nextCursor": "<opaque>" | null }`. `nextCursor` is
  always present and nullable (`#[schema(required = true)]`), `null` on the
  final page.
* Keyset ordering: `listThreadTurns` orders append-only turns strictly by
  `(sequence ASC)`, so keyset cursors never skip or duplicate turns as new
  turns arrive. `listThreads` orders by `(lastActivityAt DESC, id DESC)`,
  preventing duplicates and keeping untouched older threads aligned across
  pages when new threads are created; because an older, not-yet-paged thread
  that receives a new turn moves ahead of the cursor onto page 1, clients
  refresh from the first page when `GET /api/v1/pair-writer/events` reports
  thread activity.

### API resources (ADR 0004)

Every route sits under `/api/v1/`, uses lowercase kebab-case segments, nests
at most one parent deep, sets a unique camelCase `operation_id`, carries one
declared tag equal to its first segment after `/api/v1/`, uses strict
nullability and `#[serde(deny_unknown_fields)]`, uses `PUT` on sub-resources
instead of `PATCH`, and returns `Problem` (`application/problem+json`) for
every error. All operations document `500`, and operations with a request body
also document `400`, `413`, `415`, and `422`.

| Tag           | Method and path                                                  | Operation ID                    | Purpose and response                                                                                                                                           |
|---------------|------------------------------------------------------------------|---------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `threads`     | `GET /api/v1/threads`                                            | `listThreads`                   | Cursor-paginated `ThreadList` (`documentId?`, `cursor?`, `limit?`) for `This document` and `All chats`                                                         |
| `threads`     | `POST /api/v1/threads`                                           | `createThread`                  | Idempotent create by `threadId` or `findingId`; returns `201` (`Location`) or `200` `Thread`                                                                   |
| `threads`     | `GET /api/v1/threads/{threadId}`                                 | `getThread`                     | Returns `200 Thread` metadata and pinned finding (`404` if missing)                                                                                            |
| `threads`     | `GET /api/v1/threads/{threadId}/turns`                           | `listThreadTurns`               | Cursor-paginated `TurnList` in `sequence ASC` order with `whatItRead`                                                                                          |
| `threads`     | `POST /api/v1/threads/{threadId}/turns`                          | `createThreadTurn`              | Starts a turn (`turnId`, `message`, live draft, selection, added docs); `200 text/event-stream` (`409` if another turn is already streaming; `503` if unready) |
| `threads`     | `DELETE /api/v1/threads/{threadId}/stream`                       | `deleteThreadStream`            | Explicit writer `Stop`: cancels active turn, persists partial reply as `status: "stopped"`, releases GPU permit (`204`, idempotent)                            |
| `threads`     | `PUT /api/v1/threads/{threadId}/read`                            | `replaceThreadRead`             | Clears `unread` flag (`{ "read": true }`); returns `200 Thread`                                                                                                |
| `threads`     | `GET /api/v1/threads/{threadId}/audit`                           | `getThreadAudit`                | Returns `200 ThreadAudit` with full `AuditRecord` entries (timings, tokens, full prompt digests)                                                               |
| `threads`     | `GET /api/v1/threads/{threadId}/export`                          | `getThreadExport`               | Returns `200 ThreadExport` JSON envelope (`format=markdown\|json`, optional `includeSnapshots=true`)                                                           |
| `threads`     | `DELETE /api/v1/threads/{threadId}`                              | `deleteThread`                  | Cancels in-flight stream, permanently removes thread, turns, audits, and unreferenced snapshots (`204`)                                                        |
| `snapshots`   | `GET /api/v1/snapshots/{snapshotId}`                             | `getSnapshot`                   | Returns `200 TextSnapshot` verbatim (`404` if unknown); immutable across edits, renames, moves, deletion                                                       |
| `documents`   | `POST /api/v1/documents/{documentId}/reviews`                    | `createDocumentReview`          | ADR 0013 SSE pause review (`text/event-stream`: `finding`* -> `done` with `completed\|preempted\|paused`)                                                      |
| `documents`   | `GET /api/v1/documents/{documentId}/findings`                    | `listDocumentFindings`          | Returns `200 DocumentFindings` (`items: Finding[]`, `readerReaction: ReaderReaction \| null`); zero LLM                                                        |
| `documents`   | `GET /api/v1/documents/{documentId}/dismissals`                  | `listDocumentDismissals`        | Returns `200 DismissalList` for the document                                                                                                                   |
| `documents`   | `POST /api/v1/documents/{documentId}/dismissals`                 | `createDocumentDismissal`       | Idempotently records `(documentId, agent, exactQuote)` dismissal and clears matching finding (`201`/`200`)                                                     |
| `documents`   | `DELETE /api/v1/documents/{documentId}/dismissals/{dismissalId}` | `deleteDocumentDismissal`       | Removes a dismissal (`204`)                                                                                                                                    |
| `documents`   | `GET /api/v1/documents/{documentId}/recap`                       | `getDocumentRecap`              | Returns `200 DocumentRecap` (file-only recap plus `shouldShowBanner`); zero LLM                                                                                |
| `documents`   | `PUT /api/v1/documents/{documentId}/recap-dismissal`             | `replaceDocumentRecapDismissal` | Records banner dismissal for the current session (`200 DocumentRecap`)                                                                                         |
| `findings`    | `GET /api/v1/findings/{findingId}/audit`                         | `getFindingAudit`               | Returns `200 AuditRecord` for a finding                                                                                                                        |
| `findings`    | `DELETE /api/v1/findings/{findingId}`                            | `deleteFinding`                 | Removes a finding (for example after its passage is deleted) and GCs unreferenced snapshots (`204`)                                                            |
| `artifacts`   | `GET /api/v1/artifacts`                                          | `listArtifacts`                 | Returns `200 ArtifactList` merged for `bookRootId` (or workspace overview) and optional `kind`; zero LLM                                                       |
| `artifacts`   | `PUT /api/v1/artifacts/{entryId}/override`                       | `replaceArtifactOverride`       | Writer inline `Save` (`Edited by you`), triggers immediate downstream continuity/voice re-evaluation (`200 ArtifactEntry`)                                     |
| `artifacts`   | `DELETE /api/v1/artifacts/{entryId}/override`                    | `deleteArtifactOverride`        | `Revert to extracted`: deletes override, restores extracted entry, re-evaluates downstream checks (`204`; client re-reads via `listArtifacts`)                 |
| `artifacts`   | `PUT /api/v1/artifacts/{entryId}/thread-state`                   | `replaceArtifactThreadState`    | Sets `open` or `intentionallyOpen` on an `Open threads` entry (`200 ArtifactEntry`)                                                                            |
| `artifacts`   | `DELETE /api/v1/artifacts/{entryId}`                             | `deleteArtifactEntry`           | Deletes entry and records `ArtifactSuppression` keyed to citing passage hashes and verbatim quotes (`204`)                                                     |
| `rules`       | `GET /api/v1/rules`                                              | `listRules`                     | Returns `200 WriterRuleList` (optional `scopeId`)                                                                                                              |
| `rules`       | `POST /api/v1/rules`                                             | `createRule`                    | Idempotent create by client `ruleId` (`201`/`200 WriterRule`)                                                                                                  |
| `rules`       | `PUT /api/v1/rules/{ruleId}`                                     | `replaceRule`                   | Replaces rule `title`, `description`, and `enabled` (`200 WriterRule`)                                                                                         |
| `rules`       | `DELETE /api/v1/rules/{ruleId}`                                  | `deleteRule`                    | Deletes rule (`204`) and clears findings attributed to it                                                                                                      |
| `workspace`   | `GET /api/v1/workspace/recap`                                    | `getWorkspaceRecap`             | Returns `200 WorkspaceRecap` grouped across all root folders and direct root files; zero LLM                                                                   |
| `folders`     | `GET /api/v1/folders/{folderId}/recap`                           | `getFolderRecap`                | Returns `200 FolderRecap` for that directory's entire subtree at any depth; zero LLM                                                                           |
| `pair-writer` | `GET /api/v1/pair-writer`                                        | `getPairWriter`                 | Readiness, per-mode models, global Pause state, and OS power/battery policy (ADR 0013)                                                                         |
| `pair-writer` | `PUT /api/v1/pair-writer/pause`                                  | `replacePairWriterPause`        | Persists global Pause / Resume and session `resumeAnyway` override; cancels active background work                                                             |
| `pair-writer` | `GET /api/v1/pair-writer/events`                                 | `getPairWriterEvents`           | Workspace SSE stream for chapter-settled findings, artifact refreshes, recaps, unread turns, power state                                                       |

* Streaming body limits and SSE framing:
  * `createThreadTurn` and `createDocumentReview` accept bodies up to 8 MiB
    (matching ADR 0005's content limit) because they may carry a live unsaved
    draft up to 1 MiB plus added context documents.
  * `createThreadTurn` streams `started` (`TurnStartedEvent` carrying `turnId`,
    `sequence`, `continuedAgainstCurrentDraft`, `sources`), zero or more
    `delta` (`ChatReplyDelta`), and a terminal `done` (`TurnDoneEvent`
    carrying the finalized `Turn` and `unread`) or `error` (`Problem`).
  * Only one chat turn streams across the workspace at a time (ADR 0012); a
    concurrent `createThreadTurn` while another turn is streaming returns
    `409 conflict`. Starting a turn preempts any active background review via
    `AgentCoordinator` (ADR 0013).
* Provisional endpoint retirement:
  * Backlog 60's `POST /api/v1/pair-writer/replies` remains active through
    [backlog 12](../backlog/0012-first-pair-writing-agent.md) and is removed
    in [backlog 34](../backlog/0034-assistant-pane-agent.md) once the webapp
    moves onto `threads`.
  * Backlog 62's `POST /api/v1/pair-writer/reviews` remains active through
    [backlog 35](../backlog/0035-service-background-review.md) and is removed
    in [backlog 36](../backlog/0036-background-findings-view.md) once the
    webapp moves onto `POST /api/v1/documents/{documentId}/reviews` and
    `GET /api/v1/pair-writer/events`.

### Deletion, retention, export, and privacy

* Indefinite retention with immediate snapshot garbage collection:
  * Chat threads, turns, audit records, living artifacts, writer rules, and
    dismissals stay until the writer deletes them.
  * Deleting a thread (`DELETE /api/v1/threads/{threadId}`) cancels any
    in-flight turn in that thread, deletes the thread record, all turns, and
    all turn audit records, decrements snapshot references, and immediately
    deletes every snapshot whose reference count reaches zero. Documents,
    findings, and living artifacts are untouched.
  * Replacing active findings or a chapter `Reader reaction` immediately
    prunes snapshots referenced only by those superseded background outputs,
    preventing pause reviews from accumulating unbounded history.
* Deleting a document or folder:
  * Deleting a document marks every thread for that `documentId` as
    `documentDeleted = true`, keeping its `documentTitle`, turns, `What it
    read` sources, and referenced snapshots intact under `All chats` until the
    writer deletes those threads (matching ADR 0012 and the navigator's delete
    confirmation).
  * Active findings, dismissals, reviewed-passage hashes, per-chapter
    living-artifact slices, `Reader reaction`, and the file's `PreparedRecap`
    for the deleted document are removed immediately, and its ancestor recaps
    and book-scoped living artifacts refresh on the next read or idle pass.
    Deleting a top-level book folder deletes its book-scoped living artifacts
    as well, while preserving any chat threads for documents in that folder
    marked `documentDeleted = true`.
* Conversation export:
  * `GET /api/v1/threads/{threadId}/export` returns a `ThreadExport` JSON
    object (`{ "format", "suggestedFilename", "mediaType", "content" }`) so it
    follows ADR 0004's JSON-object rule without special-casing non-JSON
    responses in the OpenAPI client.
  * `format=markdown` produces a readable transcript with thread title,
    document title (noting if deleted), pinned finding, each turn's message,
    reply, `Continuing against the current draft` dividers, and `What it read`
    source labels, model, and prompt version.
  * `format=json` produces a structured export containing the thread, turns,
    `WhatItRead`, full `AuditRecord` entries, and (when `includeSnapshots=true`)
    the referenced `TextSnapshot` texts for offline archival.
* Zero-prose logging and error privacy:
  * Thread titles, user messages, assistant replies, snapshot contents,
    selections, quoted passages, finding notes, living-artifact fields, writer
    rules, and recap summaries are all manuscript text under
    [ADR 0004](./0004-api-conventions.md#errors).
  * None may ever appear in `tracing` logs, `Problem.detail`,
    `Problem.errors`, URLs, or query strings. Storage errors and logs record
    only operation name, opaque IDs (`threadId`, `turnId`, `snapshotId`,
    `documentId`, `entryId`), counts, durations, and I/O or database error
    kinds.
  * Router tests in `writer-api` must exercise every new conversation,
    snapshot, finding, dismissal, artifact, rule, recap, and export endpoint
    with a synthetic marker string and assert that the marker never appears in
    captured logs or error responses.

## Mapping ADR 0012 journeys to the model and API

Every journey in
[ADR 0012](./0012-pair-writing-experience.md#journeys) maps directly to the
model and resources above:

| ADR 0012 journey                                               | Stored model and API path                                                                                                                                                                                                                                                                                                                                                          |
|----------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| 1. Asking about the open document or a selection               | `POST /api/v1/threads` (client `threadId`) -> `POST /api/v1/threads/{threadId}/turns` SSE (`started`, `delta`, `done`); stores live-draft `snapshotId`, `draftSnapshotId`, `selection`, `addedDocuments`, `whatItRead`, `audit`; `Stop` calls `DELETE /api/v1/threads/{threadId}/stream` (`204`) and saves `status: "stopped"`                                                     |
| 2. Writing while background review runs                        | `POST /api/v1/documents/{documentId}/reviews` SSE skips persisted `ReviewedPassageHash`es, persists `Finding`s + `snapshotId` + `audit`, and ends `preempted` if chat starts; `GET /api/v1/pair-writer/events` pushes chapter-settled artifacts and reactions                                                                                                                      |
| 3. Following a finding to its passage, acting, or dismissing   | `GET /api/v1/documents/{documentId}/findings` restores `passages[]` for verbatim reattachment; `POST /api/v1/documents/{documentId}/dismissals` persists `(documentId, agent, exactQuote)`; `DELETE /api/v1/findings/{findingId}` clears deleted passages                                                                                                                          |
| 4. Answering a question or discussing a finding                | `POST /api/v1/threads` with `findingId` idempotently creates (`201`) or resumes (`200`) the finding's single thread with `pinnedFinding` and cross-chapter passages; replies run via `POST /api/v1/threads/{threadId}/turns`                                                                                                                                                       |
| 5. Returning later                                             | `GET /api/v1/workspace/recap`, `GET /api/v1/folders/{folderId}/recap`, `GET /api/v1/documents/{documentId}/recap` (zero LLM); `GET /api/v1/documents/{documentId}/findings`; `GET /api/v1/artifacts`; `GET /api/v1/threads` (cursor-paginated); `GET /api/v1/threads/{threadId}/turns`; `PUT /api/v1/threads/{threadId}/read` clears unread dot                                    |
| 6. Reviving a conversation and seeing the text as it was       | `Thread.lastTurnDraftSnapshotId` vs. current draft SHA-256 triggers `Document edited since this chat`; `View text then` fetches `GET /api/v1/snapshots/{lastTurnDocumentSnapshotId}`; next turn sets `continuedAgainstCurrentDraft = true`, injects the bounded <= 500-word whole-draft paragraph diff on that turn only, and preserves earlier turns' `snapshotId`s               |
| 7. Seeing what the agent read and why                          | `Turn.whatItRead` and `Finding.whatItRead` render sources, service-authored `reason`, `trigger`, `model`, `promptVersion`; clicking any source opens `GET /api/v1/snapshots/{snapshotId}`; `GET /api/v1/threads/{threadId}/audit` and `GET /api/v1/findings/{findingId}/audit` expose timings and tokens separately; `GET /api/v1/artifacts` provides `citations[]` and provenance |
| 8. Pausing, overriding low battery, and deleting conversations | `PUT /api/v1/pair-writer/pause` persists global Pause and session `resumeAnyway`; `DELETE /api/v1/threads/{threadId}` permanently deletes the thread, turns, audits, and unreferenced snapshots without touching documents or living artifacts                                                                                                                                     |
| 9. Setup, offline use, failures, and no open document          | `GET /api/v1/pair-writer` reports Ollama/model readiness and power policy; failed stream persists `status: "failed"`, `errorCode`, user message, and partial reply so `Retry` submits a fresh turn against the current draft                                                                                                                                                       |

## Consequences

### Positive

* Every ADR 0012 conversation journey and ADR 0011 living-artifact, rule, and
  recursive-recap workflow works durably across browser reloads, service
  restarts, and backend copies.
* Content-addressed SHA-256 snapshots deduplicate repeated reads of long
  manuscripts, align naturally with ADR 0006's revision hashes, and guarantee
  exact `View text then` and `What it read` reopening without waiting on
  change control.
* Plain atomic files under `.writer/agent/` keep the filesystem backend
  inspectable, crash-safe, and free of new dependencies while the `AgentStore`
  trait and conformance suite guarantee parity with SQLite and PostgreSQL.
* Keeping `WhatItRead` separate from `AuditRecord` keeps timing and token
  noise out of the writing UI while giving `evals/`, debugging, and backlog
  55's model comparison complete structured telemetry.
* Settling opaque keyset cursor pagination now gives both conversations and
  backlog 27's future commit list one consistent ADR 0004 convention.

### Negative

* Maintaining snapshot reference counts and startup consistency recovery adds
  bookkeeping to `FilesystemStore` compared with embedding copies per turn.
* Long-running workspaces with hundreds of edited drafts referenced by
  retained chat threads accumulate snapshot files in `.writer/agent/snapshots/`
  until the writer deletes old threads.
* `FilesystemStore`'s `threads/index.json` is rewritten on thread creation,
  new turn activity, unread transitions, and deletion; workspaces with
  thousands of threads will eventually benefit from switching to the SQLite
  backend in [backlog 28](../backlog/0028-sqlite-backend.md).
* The bounded 500-word revived-thread diff adds a small prompt-token cost on
  the first turn after a draft edit, though later follow-ups pay zero diff
  cost and keep the warm KV-cache prefix.

## Revisit triggers

* A workspace accumulates enough retained threads or snapshots that
  `threads/index.json` writes or disk usage become noticeable: add optional
  storage-usage visibility or thread-archival controls, or recommend the
  SQLite backend once [backlog 28](../backlog/0028-sqlite-backend.md) lands.
* [Backlog 27](../backlog/0027-change-control-adr.md) introduces a shared
  content-addressed object store: evaluate unifying `snapshots/` with commit
  blobs behind shared reference tracking without weakening permanent thread
  deletion.
* [Backlog 40](../backlog/0040-cloud-model-fallback-adr.md) introduces a
  cloud model fallback: extend `WhatItRead` and `AuditRecord` additively with
  provider locality (`local` vs. `cloud`) and consent metadata.
* [Backlog 54](../backlog/0054-agent-settings-tree.md) adds tree-inherited
  per-folder and per-document agent settings: store those settings alongside
  `settings.json` / `agent_settings` and wire `WriterRule.scopeId` to the same
  inheritance lookup.
* [Backlog 58](../backlog/0058-nonfiction-agents.md) adds `terminology` and
  `conceptOrder` living artifacts: register those `artifactKind` values on the
  existing `ArtifactSlice`, `ArtifactOverride`, and `ArtifactSuppression`
  storage without schema changes.

## References

* [ADR 0002: Service HTTP framework, crate layout, and API contract](./0002-service-architecture.md)
* [ADR 0004: API versioning, naming, errors, and streaming conventions](./0004-api-conventions.md)
* [ADR 0005: Workspace model, autosave, and API](./0005-workspace-model.md)
* [ADR 0006: Storage interface, filesystem backend, and SQL path](./0006-storage-architecture.md)
* [ADR 0010: Local models for pair writing](./0010-pair-writing-models.md)
* [ADR 0011: Background agents and their user experience](./0011-background-agents-ux.md)
* [ADR 0012: Pair-writing experience](./0012-pair-writing-experience.md)
* [ADR 0013: Pair-writing agent architecture](./0013-pair-writing-agent-architecture.md)
