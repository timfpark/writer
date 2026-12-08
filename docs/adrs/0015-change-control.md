---
title: "ADR 0015: Change control, version history, and writing progress"
description: Adopts a Writer-owned content-addressed hash tree shared across every storage backend with Git as an export format, combines explicit commits with permanent automatic snapshots on one linear chain, defines restore semantics, filter-bound commit cursor pagination, and stripped-Markdown progress measures, and reconciles history with ADR 0014 agent conversations
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
status: Accepted
subsystems:
  - service
  - webapp
keywords:
  - adr
  - change control
  - version history
  - commits
  - snapshots
  - merkle tree
  - restore
  - pagination
  - writing progress
estimated_reading_time: 22
---

## Status

Accepted on 2026-12-03.

Amends [ADR 0004](./0004-api-conventions.md), adding the `unreadableContent`
problem code (HTTP `409`) for commits blocked by unreadable workspace files,
and reuses the opaque keyset cursor pagination scheme settled by
[ADR 0014](./0014-agent-conversations.md#pagination-scheme-amending-adr-0004)
(`cursor`, `limit`, and `nextCursor: string | null`) for `GET /api/v1/commits`
with filter-bound cursors.

Amends [ADR 0005](./0005-workspace-model.md), attaching additive commit,
restore, and progress operations under `/api/v1/`, adding `headCommitId`,
`latestManualCommitId`, `hasUncommittedChanges`, and `lastSnapshotError` to
`Workspace`, and specifying whole-workspace, single-document, and
deleted-item restore behavior.

Amends [ADR 0006](./0006-storage-architecture.md), replacing its
[Committed revisions later](./0006-storage-architecture.md#committed-revisions-later)
sketch of a Git repository at the filesystem root and separate SQL tables
with one shared, Writer-owned, content-addressed hash tree stored identically
in every backend, extending the copy command to history, adding a stat-keyed
hash cache and two-phase roll-forward `"operation": "restore"` recovery to
the filesystem backend, noting that deleting `.writer/` now also deletes
history, and ordering the SQLite backend before service history.

Amended on 2026-12-07 to distinguish live writing activity measures
(`/api/v1/activity/*` and `Document.activeWritingSeconds`) from commit-derived
progress (`GET /api/v1/progress`): live activity records uncommitted typing
and dictation words and active writing time with a 15-second think-time
allowance, excludes pasted words from daily credit, lives outside the Merkle
hash tree so activity writes never change commit hashes or
`hasUncommittedChanges`, and is never rolled back or manufactured by
restores. Both measures share the stripped-Markdown UAX #29 prose word rules
in [Progress measures](#progress-measures).

## Decision summary

* Represent history as a Writer-owned, content-addressed Merkle hash tree
  shared by every backend, keyed by item identifier rather than file paths.
  Every backend derives identical lowercase hex SHA-256 identifiers for
  blobs, trees, and commits; Git stays a one-shot export format rather than
  the storage engine.
* Derive a blob hash from the full 256-bit SHA-256 of a document's UTF-8
  bytes, so [ADR 0006](./0006-storage-architecture.md)'s 128-bit `revision`
  is its prefix. Hash each folder's ordered children (identifier, kind,
  title, language, and child hash) and each commit's root tree, parent, kind,
  message, and strictly increasing timestamp with domain-separated RFC 8785
  JCS canonical JSON, pinned by committed golden test vectors in the
  conformance suite.
* Record both explicit writer commits (`commit`) and automatic service-side
  snapshots (`snapshot`) on one immutable linear chain. Never prune or squash
  snapshots so commit identifiers stay immutable forever and daily progress
  never loses resolution; collapse automatic snapshots between explicit
  commits by default in the webapp.
* Trigger automatic snapshots in `writer-server` when the working tree
  differs from `HEAD`: 5 minutes after the last workspace write, at most
  30 minutes after the first uncommitted write during steady work,
  unconditionally once on graceful shutdown (no-op when unchanged), and
  immediately before any restore. Never take snapshots inside autosave
  requests. Fail explicit commits with `409 unreadableContent` and surface
  background snapshot failures on `Workspace.lastSnapshotError` when a file
  violates ADR 0005's content rules, while letting restores proceed by
  omitting unreadable files from the pre-restore safety snapshot.
* Support whole-workspace restore, single-document restore (updating content
  and language while keeping current title and placement), and recovering a
  deleted document or folder with its original identifier. Refuse a
  whole-workspace restore on the filesystem with `409 conflict` if any
  folder it would remove contains untracked or unlisted entries. Always take
  a pre-restore safety snapshot when the working state is dirty, and rely on
  ADR 0005's revision-checked conflict and 404 recovery so no open tab ever
  loses unsaved text.
* Store history atomically in `.writer/history/` on the filesystem (backed
  by an in-memory stat-keyed hash cache for fast dirty checks) and in
  `history_*` tables in `writer-storage-sql` (SQLite and PostgreSQL, with
  full `blob_hash` stored on working `contents`). Build the SQLite backend
  and copy command (backlog 28) before
  service history (backlog 29) so the
  history conformance suite and history copy verify both backends together.
* Reuse [ADR 0004](./0004-api-conventions.md) and
  [ADR 0014](./0014-agent-conversations.md#pagination-scheme-amending-adr-0004)'s
  opaque keyset cursor pagination for `GET /api/v1/commits`: optional `cursor`
  (bound to active `kind` and `itemId` query filters) and `limit` query
  parameters (default 50, range 1 to 100) and a required nullable `nextCursor`
  field on collection responses.
* Measure writing progress from stripped Markdown prose using Unicode UAX #29
  word boundaries and word-level diffs keyed by item identifier, stored
  sparsely (only for affected documents and ancestor folders) as versioned
  derived metadata beside each commit (outside the commit hash), computed
  from backlog 29 onward and queried through `GET /api/v1/progress` in
  backlog 31.
* Keep ADR 0006's rule for external renames and moves: the filesystem backend
  does not heuristically follow items renamed or moved outside Writer.
* Uphold [ADR 0014](./0014-agent-conversations.md#reconciling-with-the-change-control-adr-backlog-27)'s
  boundaries for agent conversations: commits exclude `.writer/agent/` and
  `agent_*` tables, conversations and findings do not point to commits,
  restores never delete threads, snapshots, or writer-edited living-artifact
  overrides, and both systems share the same full SHA-256 document blob
  derivation (`blobHash` / `snapshotId`) while keeping retention independent.

## Context

The [README](../../README.md#product-direction) promises change control in
the style of Git, where a writer commits a set of changes as one atomic
revision and can view or roll back to earlier states.
[ADR 0005](./0005-workspace-model.md#attaching-version-history-later) fixes
the attachment points: the workspace API remains the mutable working state;
history is an immutable sequence of commits keyed by item identifier so
history follows rename and move; the API grows additively with a `commits`
collection and restore; revisions remain working-state tokens; and a restore
never silently discards unsaved text in an open editor.

[ADR 0006](./0006-storage-architecture.md#committed-revisions-later) sketched
a different storage mechanism for each backend: a Git repository at the
filesystem workspace root and relational commit tables in SQLite and
PostgreSQL, leaving history migration between backends to this decision.
[ADR 0004](./0004-api-conventions.md#deferred-decisions) originally deferred
pagination until the first unbounded collection;
[ADR 0014](./0014-agent-conversations.md#pagination-scheme-amending-adr-0004)
subsequently settled opaque keyset cursor pagination for unbounded collections
starting with chat threads and turns, leaving this record to apply that
convention to commits.

[ADR 0008](./0008-editor.md#autosave-timing-and-flush-events) saves edits in
place 1 second after the last change and at most 5 seconds during continuous
typing, plus on flush events. Because autosave overwrites working content,
history only captures what a commit records. Both rollback granularity and
writing progress over time (backlog 31)
therefore depend on when commits happen, not only on how they are stored.

Meanwhile, [ADR 0012](./0012-pair-writing-experience.md) requires every
pair-writer chat turn and finding to reopen the exact document text it read
even after edits, renames, moves, or deletion, while deleting a thread must
permanently remove everything it recorded without touching documents.
[ADR 0014](./0014-agent-conversations.md) implements that persistence with
content-addressed SHA-256 text snapshots under `.writer/agent/` and `agent_*`
SQL tables, setting explicit boundaries that this record upholds without
coupling conversations to commits or duplicating incompatible text-hashing
rules.

## Decision drivers

* One history model and one conformance suite shared across filesystem,
  SQLite, and PostgreSQL, with identical commit identifiers after moving
  between backends
* Identity-native history keyed by item UUID, surviving renames, moves, and
  lossy filesystem filenames without heuristics
* Calm, reliable rollback and accurate daily writing progress even when a
  writer forgets to commit explicitly
* Zero risk of losing uncommitted text during a restore, including across
  multiple open tabs
* Fast, low-overhead commits and progress queries up to ADR 0005's limits
  (10,000 items, depth 16, 1 MiB per document)
* Minimal dependencies, no `unsafe` code, and full adherence to ADR 0004's
  conventions and manuscript-privacy rules
* Clean separation between workspace history and agent conversations

## Considered options

### Commit model and storage format

1. Writer-owned, content-addressed Merkle hash tree shared across every
   backend, with Git as an export format. Every document is a blob hashed by
   its UTF-8 SHA-256, every folder is a canonical tree object covering its
   ordered children's identifiers, kinds, titles, languages, and child hashes,
   and every commit hashes its root tree, parent, kind, message, and
   timestamp. Identical hashes across filesystem, SQLite, and PostgreSQL make
   history migration exact and lossless. Unchanged documents and unchanged
   subtrees are stored once, keeping commit writes and cached content reads
   proportional to changed items × depth. It uses `sha2` and `serde_json`,
   already in `writer-storage`, avoids `git2` (C `libgit2` bindings) and
   `gix` (large pre-1.0 dependency graph), and leaves `.git/` free if a
   writer keeps their workspace folder under Git themselves. Writers who want
   a Git repository can export one with a one-shot command.
2. ADR 0006's sketch: a Git repository at `<data>/workspace/` for the
   filesystem backend, and relational tables in SQLite and PostgreSQL. Git
   gives immediate interoperability with `git log` and `git diff` on the
   filesystem, but creates two incompatible history engines with different
   commit identifiers. Copying history from filesystem to SQLite and back
   cannot preserve Git commit hashes or metadata cleanly. Git keys files by
   lossy on-disk paths rather than item UUIDs, so following renames depends
   on pairing `.writer/workspace.json` snapshots with Git trees, and a
   writer's own `.git/` directory collides with Writer's.
3. Full workspace snapshots or forward/reverse delta chains per commit.
   Storing the full tree on every commit wastes space and write bandwidth in
   a 10,000-item workspace when one paragraph changes. Delta chains shrink
   storage but make reading an old commit O(history length), complicate crash
   recovery, and prevent direct content addressing.

### When commits happen and snapshot retention

1. Explicit commits only, strictly like Git. Simple and free of automatic
   entries, but most prose writers do not commit every session. Progress
   views would show days of zero words followed by one lump, and rolling back
   to an earlier draft from yesterday afternoon would fail whenever the
   writer forgot to commit.
2. Explicit commits plus separate prunable or squashed automatic snapshots.
   Automatic snapshots sit in a separate retention log (for example, thinned
   to hourly after 7 days and daily after 30 days, or squashed on the next
   explicit commit). This caps disk growth, but introduces two history
   concepts, requires either mutating history or discarding intermediate
   snapshots that progress views and rollback use, and complicates backup,
   migration, and UI traversal.
3. Explicit commits plus permanent automatic snapshots on one immutable
   linear chain. Both explicit commits (`commit`) and automatic snapshots
   (`snapshot`) are ordinary nodes on one hash-linked parent chain, and
   neither is pruned or squashed. Every commit identifier remains valid
   forever, daily progress stays accurate even if the writer never commits by
   hand, and rollback always reaches recent sessions. Because unchanged
   blobs and subtrees are shared and snapshots run on a calm cadence (5
   minutes idle, 30 minutes max while writing, shutdown, and pre-restore),
   storage growth stays modest: 5,000 snapshots touching one 15 KiB chapter
   each add roughly 75 MiB uncompressed across years of writing. In the UI,
   automatic snapshots collapse into an expandable group between explicit
   commits so the list stays calm.

### Restore semantics

1. Whole-workspace restore only. Simple, but forces a writer who wants back
   one deleted scene or one chapter's earlier draft to roll back edits made
   in other chapters since that commit.
2. Whole-workspace restore, single-document restore, and deleted-item
   recovery, each preceded by an automatic pre-restore safety snapshot when
   dirty. Covers every real writing recovery need while keeping the API to
   one restore operation parameterized by an optional `itemId`, and ensures a
   restore itself is always reversible.

### Pagination scheme

1. Offset and limit (`offset`, `limit`). Simple in SQL, but drifts as new
   commits are appended at the head, causing clients paging backward through
   history to see duplicate entries.
2. Opaque cursor (`cursor`, `limit`, `nextCursor`), reusing
   [ADR 0014](./0014-agent-conversations.md#pagination-scheme-amending-adr-0004)'s
   settled scheme for ADR 0004. Completely stable on an append-only
   newest-first commit chain because the cursor pins the boundary commit; new
   commits at `HEAD` never shift later pages. Fits ADR 0004's existing
   `{ "items": [...] }` collection envelope with one required nullable field
   (`nextCursor: string | null`) and shares `writer-domain`'s page-limit
   validation (`1..=100`, default `50`).
3. Timestamp keyset (`before` RFC 3339 timestamp). Breaks when two commits
   share a timestamp or when a system clock steps backward.

### Progress measures

1. Raw Markdown bytes or whitespace-delimited tokens computed on the fly.
   Counts link URLs, heading hashes, emphasis asterisks, and frontmatter as
   words written, and scanning hundreds of commits of 1 MiB documents on
   every dashboard open would be slow.
2. Stripped Markdown prose segmented by Unicode UAX #29 word boundaries,
   diffed per document by item identifier, and stored beside each commit as
   versioned derived metadata outside the commit hash. Reports genuine prose
   effort across English, Spanish, and Unicode text, ignores pure moves and
   renames (zero diff when the blob hash is unchanged), answers range queries
   in milliseconds, and lets the counting algorithm improve without changing
   any commit hash.

### External renames and moves

1. Keep ADR 0006's rule: do not follow files renamed or moved outside Writer
   in the filesystem backend. Avoids false matches on empty or duplicated
   files, keeps reconciliation deterministic, and leaves ADR 0006's existing
   revisit trigger intact.
2. Match a disappeared and newly appeared file by exact content hash during
   reconciliation. Breaks as soon as a file is renamed and edited outside
   Writer, and adds ambiguity when two files share content.

### Reconciliation with agent conversations

1. Point agent conversations at commits, creating a commit or snapshot on
   every chat turn or background review. Pollutes history with mid-sentence
   snapshots and fails when a turn reads unsaved editor text not yet saved to
   the workspace. Deleting a chat thread could not remove its snapshot
   without breaking the commit chain.
2. Copy text excerpts inline into conversation records. Duplicates full
   documents (up to 1 MiB each) across every turn that reads them.
3. Keep commits and agent conversations independent while sharing the exact
   same SHA-256 document blob derivation. Commits capture only the workspace
   tree and documents, never `.writer/agent/` or `agent_*` tables.
   [ADR 0014](./0014-agent-conversations.md) references document versions by
   their full SHA-256 hash (`snapshotId`) under its own retention rules, so
   deleting a thread removes snapshots referenced only by that thread without
   touching commit history, and restoring a commit never modifies or deletes
   agent conversations or living-artifact overrides.

## Decision

### Commit model and object format

Every backend implements one content-addressed Merkle hash tree over three
immutable object types. All hashes are lowercase 64-character hexadecimal
SHA-256 digests (`sha2` crate).

Canonical JSON follows RFC 8785 (JSON Canonicalization Scheme, JCS) so commit
identifiers are defined by a standard rather than by serializer behavior:

* Encode as UTF-8 with no byte order mark and no whitespace outside strings.
* Order object keys lexicographically by UTF-16 code unit (identical to ASCII
  order for the ASCII keys below). Hashed tree and commit objects contain
  only objects, arrays, strings, and `null`, never numbers or booleans.
* Serialize strings by escaping only `"` (`\"`), `\` (`\\`), U+0008 (`\b`),
  U+0009 (`\t`), U+000A (`\n`), U+000C (`\f`), U+000D (`\r`), and any other
  control character in U+0000..=U+001F as lowercase `\u00xx`. Do not escape
  `/` and emit all characters U+0020 and above (including non-ASCII Unicode,
  without normalizing) as raw UTF-8 bytes.

In Rust, structs whose fields are declared in RFC 8785 key order serialize
byte-for-byte identically to this specification with `serde_json::to_vec`.
To guard against serializer regressions, `writer-storage`'s conformance suite
includes committed golden test vectors for blob, tree (empty, nested, and
titles containing quotes, backslashes, and non-ASCII Unicode), and commit
hashes.

#### Blobs

A blob holds a document's exact UTF-8 Markdown bytes, obeying ADR 0005's
content rules (at most 1 MiB, valid UTF-8, no U+0000). Its identifier is the
raw digest of those bytes:

```text
blobHash = lowercase_hex(SHA-256(markdown_utf8_bytes))
```

ADR 0006's working-state `revision` is the first 32 hexadecimal characters
(128 bits) of this exact digest. One SHA-256 computation yields both a
document's working `revision` and its history `blobHash`. As ADR 0005
requires, commit resources never expose `revision` as a field.

#### Trees

A tree represents either the workspace root or one folder. Its entries appear
in exact sibling order, so array index encodes position. Each entry covers
every workspace-model attribute of its child, with keys in RFC 8785 order:

```json
{"entries":[{"id":"3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3","kind":"folder","title":"The lighthouse","tree":"<64-hex>"},{"blob":"<64-hex>","id":"5b9d1f3e-7a2c-4c6e-8b0a-2d4f6e8a0c1b","kind":"document","language":"es","title":"Notes"}]}
```

* Folder entries contain `id`, `kind` (`"folder"`), `title`, and `tree`
  (the child folder's 64-hex tree hash), in that RFC 8785 key order.
* Document entries contain `blob` (the document's 64-hex blob hash), `id`,
  `kind` (`"document"`), `language` (BCP 47 tag from ADR 0005), and `title`,
  in that RFC 8785 key order.
* An empty folder or empty workspace serializes to `{"entries":[]}`.
* Its identifier uses a domain-separated prefix:

```text
treeHash = lowercase_hex(SHA-256("writer-tree-v1\n" || canonical_tree_json_bytes))
```

Because each folder's hash covers its children's identifiers, kinds, titles,
languages, order, and content hashes, two subtrees share a `treeHash` if and
only if they are structurally and textually identical. Changing one document
at depth `d` writes at most one blob and `d` tree objects, sharing every
other folder and document with the parent commit.

#### Commits

A commit captures the whole workspace at a point in time on a linear,
single-parent chain (branching and merging are out of scope), with keys in
RFC 8785 order:

```json
{"createdAt":"2026-11-29T14:30:00.123Z","kind":"commit","message":"Draft chapter one","parent":"<64-hex-or-null>","tree":"<64-hex>"}
```

* `createdAt`: UTC RFC 3339 timestamp with millisecond precision
  (`YYYY-MM-DDTHH:MM:SS.sssZ`), strictly increasing along the chain:
  `max(now_ms, parent.createdAt + 1 ms)`. If the host clock equals or steps
  behind `parent.createdAt`, the service sets `createdAt` to
  `parent.createdAt + 1 ms`, guaranteeing every commit has a strictly newer
  timestamp than its parent.
* `kind`: `"commit"` for an explicit writer commit or `"snapshot"` for an
  automatic snapshot.
* `message`: string or `null`. Always `null` for `"snapshot"`. Optional for
  `"commit"`; when supplied, trimmed by the client and validated by the
  service to 1 to 2,000 Unicode scalar values, with no U+0000, no control
  characters other than LF (`\n`), no line or paragraph separators (U+2028,
  U+2029), and no leading or trailing whitespace. Commit messages are
  manuscript text under ADR 0004 and never appear in logs or error details.
* `parent`: 64-hex `commitId` of the previous commit, or `null` for the first
  commit in the workspace.
* `tree`: 64-hex `treeHash` of the workspace root.
* Its identifier uses a domain-separated prefix:

```text
commitId = lowercase_hex(SHA-256("writer-commit-v1\n" || canonical_commit_json_bytes))
```

Derived progress statistics live outside the commit JSON and do not affect
`commitId`, so refining the counting algorithm never invalidates commit
identifiers.

#### Git as an export format

Git is not the storage engine, but remains an export format. A planned
one-shot CLI command on `writer-server` exports the linear commit history as
a standard `git fast-import` stream (or populates a fresh Git repository by
piping to `git fast-import`), mapping titles to portable filenames with
ADR 0006's naming rules and preserving commit timestamps and messages. Using
`git fast-import` requires no Git library crate in `service/`.

### Commit timing, automatic snapshots, and retention

#### Explicit commits

A writer records an explicit commit through `POST /api/v1/commits` with an
optional `message`.

* If any document in the working tree violates ADR 0005's content rules
  (over 1 MiB, invalid UTF-8, or containing U+0000), `POST /api/v1/commits`
  fails without writing `head` and returns `409` with the additive
  `ProblemCode` `unreadableContent` (logging the unreadable `ItemId`s and
  reasons, never paths, titles, or content).
* If the workspace has never been committed and is empty, `POST /api/v1/commits`
  returns `409 conflict` (nothing to commit).
* If `HEAD` is already an explicit `commit` and its `tree` equals the current
  working tree's `treeHash`, `POST /api/v1/commits` returns `409 conflict`
  (nothing changed since the last explicit commit).
* If `HEAD` is an automatic `snapshot`, `POST /api/v1/commits` succeeds even
  when the working tree matches `HEAD.tree`, recording an explicit `commit`
  whose parent is that snapshot so the writer can name and checkpoint the
  current state.

ADR 0004's deferred `Idempotency-Key` header remains deferred to a separately
released client retrying over an unreliable network: over loopback, the
no-op check prevents duplicate explicit commits of an unchanged working
state.

#### Automatic snapshots and autosave timing

[ADR 0008](./0008-editor.md#autosave-timing-and-flush-events) flushes edits
to the service after 1 second of pause and at most every 5 seconds while
typing continues, plus on `Mod+S`, blur, document switch, `visibilitychange`,
and `pagehide`. Automatic snapshots sit strictly behind autosave on the
service side and never run inside an autosave HTTP handler:

* A background task in `writer-server` tracks the timestamp of the first
  uncommitted workspace mutation since the last commit or snapshot and the
  timestamp of the most recent mutation (covering `create`, `rename`,
  `place`, `replace_content`, `replace_language`, and `delete`).
* Idle trigger: take an automatic `snapshot` 5 minutes (300 s) after the last
  workspace mutation.
* Interval cap: take an automatic `snapshot` at most 30 minutes (1,800 s)
  after the first uncommitted mutation while work continues steadily.
* Shutdown trigger: run one unconditional `create_snapshot()` during
  graceful service shutdown (`SIGINT` / `SIGTERM`). With the stat-keyed hash
  cache and no-op suppression, this is fast when nothing changed and captures
  both uncommitted Writer mutations and any edits made outside Writer before
  exit.
* Pre-restore trigger: inside any restore operation, take an automatic
  `snapshot` first if the working tree differs from `HEAD.tree`.
* No-op suppression: every automatic snapshot computes the working tree's
  `treeHash` first; if the workspace is empty with no prior history or if
  `treeHash == HEAD.tree` (for instance, the writer edited and undid back to
  identical bytes), no snapshot is written.
* Failure reporting: if a background snapshot fails because a document
  violates ADR 0005's content rules or because of an I/O error,
  `writer-server` logs a warning with the operation, error kind, and any
  unreadable `ItemId`s (never paths, titles, or content), records the failure
  in memory as `Workspace.lastSnapshotError` (carrying `code`, `at`, and
  `itemIds`), and keeps retrying on later triggers rather than stopping
  silently. The next successful commit or snapshot clears
  `lastSnapshotError` to `null`.
* External edits on the filesystem backend: reconciliation does not run on a
  timer while the service is idle; external edits are captured on the next
  explicit commit, restore, automatic snapshot triggered after a Writer
  mutation, or graceful shutdown.
* Configuration: `WRITER_SNAPSHOT_IDLE_SECONDS` (default `300`) and
  `WRITER_SNAPSHOT_MAX_SECONDS` (default `1800`) configure the background
  timers in `writer-server` (planned with backlog 29). Setting both to `0`
  disables timer-driven background snapshots for deterministic tests while
  keeping pre-restore safety snapshots active.

#### Retention and presentation

Both `commit` and `snapshot` entries stay permanently on the single immutable
linear chain. Writer never prunes, compacts, or squashes snapshots, so:

* Every `commitId` remains permanently dereferenceable.
* Daily writing progress keeps session-level accuracy indefinitely.
* No hash-rewriting or garbage-collection step risks corrupting history.

In the webapp (backlog 30), the default
history view emphasizes explicit `commit` entries and groups intervening
`snapshot` entries behind a compact expandable toggle (for example,
"4 automatic snapshots"), with a filter to show all snapshots inline.

### Restore semantics and client recovery

Restoring never rewrites history. Instead, `POST /api/v1/commits/{commitId}/restores`
reads `commitId` and updates the mutable working state in one serialized
operation under the workspace write lock:

1. Pre-flight checks: verify `commitId` (and `itemId`, if supplied) exist,
   check item kind and ADR 0005's item count (10,000) and depth (16) limits,
   and for whole-workspace restore on the filesystem backend verify that no
   folder being removed contains untracked or unlisted entries (refusing
   with `409 conflict` without modifying the workspace or writing a safety
   snapshot if any does).
2. Pre-restore safety snapshot: compute the current working tree's
   `treeHash`. Unlike explicit commits and timer snapshots, a pre-restore
   safety snapshot never blocks on an unreadable working file: if any working
   document violates ADR 0005's content rules, the safety snapshot omits
   those unreadable document(s) (logging their `ItemId`s and reasons) while
   capturing every readable document, so the writer can always roll back a
   corrupted document or workspace. If the resulting readable tree differs
   from `HEAD.tree` (or if it is non-empty and has no `HEAD`), record that
   automatic `snapshot` first so every readable pre-restore draft is durably
   captured at `HEAD`.
3. Apply the restore target according to whether `itemId` is omitted or
   supplied:
   * Whole-workspace restore (`itemId` omitted): replace the entire working
     tree and every document's content with the exact tree, titles,
     languages, positions, and Markdown stored in `commitId`. Items created
     after `commitId` are removed from the working state (and remain
     recoverable from the safety snapshot); items deleted after `commitId`
     reappear with their original identifiers, titles, languages, positions,
     and content; items retained in both states keep their `ItemId` and move
     to their target parent, position, title, language, and content.
   * Existing document restore (`itemId` names a document in `commitId` that
     also exists as a document in the working state): replace the document's
     Markdown content and `language` with their values from `commitId`,
     leaving its current `parentId`, sibling position, and `title` unchanged
     so rolling back prose does not undo later reorganization. This succeeds
     even if the current file on disk is unreadable.
   * Deleted document recovery (`itemId` names a document in `commitId` that
     is absent from the working state): recreate the document with its
     original `ItemId`, `title`, `language`, and Markdown from `commitId`.
     Place it at the end of its original `parentId` folder if that folder
     still exists as a folder in the working state; otherwise place it at the
     top level (`parentId: null`, end of list). Check ADR 0005's item count
     (10,000) and depth (16) limits first and fail with `422 validationFailed`
     without changing the workspace if recovery would exceed them.
   * Deleted folder recovery (`itemId` names a folder in `commitId` that is
     absent from the working state): recreate the folder with its original
     `ItemId` and `title` (in its original `parentId` if present as a folder,
     otherwise at the top level) together with every descendant in `commitId`
     whose `ItemId` is currently absent from the working state, preserving
     their relative hierarchy, titles, languages, order, and content. Any
     descendant whose `ItemId` still exists elsewhere in the working state
     (for example, a chapter moved out before the folder was deleted) is left
     where it is rather than duplicated. Check ADR 0005's item count and
     depth limits before applying.
   * Existing folder target or kind mismatch (`itemId` names a folder in
     `commitId` that still exists in the working state, or an item whose kind
     in `commitId` differs from the working item with the same `ItemId`):
     return `409 conflict` without changing the workspace.
   * Missing commit or item: return `404 notFound` when `commitId` does not
     exist or when `itemId` does not exist in `commitId`.
4. Do not automatically create a post-restore commit: the restored state
   becomes the working state, so the writer can inspect it, edit it, commit
   it with a message, or restore straight back to the safety snapshot.

#### Client behavior when a restore changes an open document

This preserves [ADR 0005](./0005-workspace-model.md#attaching-version-history-later)'s
invariant that a rollback never silently discards unsaved text:

* Before sending a restore request, the initiating webapp tab flushes any
  pending autosave for open edits (ADR 0008's flush path) so the pre-restore
  safety snapshot includes the writer's latest keystrokes, and asks the
  writer for confirmation.
* After the restore succeeds, the initiating tab invalidates and refetches
  `getWorkspace` and, if a document is open, `getDocument` and
  `getDocumentContent`, replacing the editor's content non-undoably (ADR 0008)
  or clearing the editor if a whole-workspace restore removed the open
  document.
* In any other open tab (or if the initiating tab could not flush before a
  restore), the client still holds its previous `baseRevision`:
  * If the restore changed the open document's content to different bytes,
    its `revision` changed. That tab's next `replaceDocumentContent` returns
    `409 conflict`, triggering ADR 0005's conflict recovery: local unsaved
    text stays in the editor, the restored version is saved as a sibling
    `(saved elsewhere)` copy, and the writer is notified.
  * If the restore returned the document to the exact bytes that tab last
    read, its `revision` matches again and local edits save cleanly on top.
  * If a whole-workspace restore removed the document that tab has open, its
    next save returns `404 notFound` and ADR 0005's deleted-elsewhere
    recovery recreates the document with the local text and notifies the
    writer.

### Backend storage, atomicity, and structural sharing

#### Storage interface and crate ownership

Pure history types (`CommitId`, `BlobHash`, `TreeHash`, `CommitKind`,
`CommitMessage`, `CommitRecord`, `CommitTree`, `CommitStats`, `ItemDelta`,
and the stripped-Markdown word/character counter and diff engine) live in
`writer-domain` (no I/O, no runtime), keeping all validation and progress
math testable without storage. Adding `pulldown-cmark`,
`unicode-segmentation`, and `similar` to `writer-domain` (declared once in
`[workspace.dependencies]` with default features off where practical) keeps
Markdown stripping, UAX #29 word segmentation, and Myers diffing in pure
safe Rust.

`writer-storage` owns object hashing, canonical serialization, and the
history methods added to `WorkspaceStore` (or a supertrait implemented by
every `WorkspaceStore` so `writer-api` continues holding one
`Arc<dyn WorkspaceStore>`):

* `create_commit(message: Option<CommitMessage>) -> StoreFuture<'_, CommitRecord>`
* `create_snapshot() -> StoreFuture<'_, Option<CommitRecord>>` (returns
  `None` when working tree matches `HEAD.tree` or empty initial workspace)
* `list_commits(query: CommitListQuery) -> StoreFuture<'_, CommitPage>`
* `commit(id: CommitId) -> StoreFuture<'_, CommitRecord>`
* `commit_tree(id: CommitId) -> StoreFuture<'_, Vec<WorkspaceItem>>`
* `commit_document(commit_id: CommitId, doc_id: ItemId) -> StoreFuture<'_, CommitDocument>`
* `restore_commit(commit_id: CommitId, item_id: Option<ItemId>) -> StoreFuture<'_, RestoreOutcome>`
* `commit_stats_range(query: ProgressQuery) -> StoreFuture<'_, Vec<CommitStats>>`
* Bulk history export and import methods for the copy command

Every behavior gets conformance cases in `writer-storage`'s `conformance`
module, expanded by `conformance_tests!` and run against every built backend.

#### Filesystem backend

History lives inside `.writer/history/`, which ADR 0006's reconciliation
already ignores because its name starts with `.`:

```text
<data>/workspace/
  .writer/
    workspace.json
    lock
    tmp/
    trash/
    history/
      blobs/<2-hex>/<62-hex>      raw UTF-8 Markdown bytes, keyed by blobHash
      trees/<2-hex>/<62-hex>      canonical tree JSON, keyed by treeHash
      commits/<2-hex>/<62-hex>    canonical commit JSON, keyed by commitId
      stats/<2-hex>/<62-hex>.json versioned derived progress stats, keyed by commitId
      head                        64-hex commitId of HEAD (absent before first commit)
```

Separating `blobs/`, `trees/`, and `commits/` into distinct directories
prevents cross-type hash collisions even if a Markdown document's bytes match
a tree or commit serialization. Two-hex fan-out subdirectories keep directory
entries small even across tens of thousands of objects. Objects are stored
uncompressed initially so no compression crate is added; hashes cover
uncompressed canonical bytes, so transparent compression can be added later
without changing any identifier.

##### Stat-keyed content hash cache

To keep `GET /api/v1/workspace` (`hasUncommittedChanges`), snapshot checks,
and commits fast up to ADR 0005's 10,000-item limit without reading every
`.md` file under the exclusive lock, `FilesystemStore` maintains an
in-memory cache keyed by `ItemId` mapping
`(FileIdentity, byte_len, mtime)` to either `BlobHash` or `Unreadable` plus
the cache observation time:

* Every `create` and `replace_content` updates the cache entry directly from
  the SHA-256 already computed for `revision`.
* When computing the working `treeHash` (for `getWorkspace`, snapshot
  checks, commits, or restores), the backend inspects each document's file
  metadata from the reconciled walk. If `(FileIdentity, byte_len, mtime)`
  matches the cache entry and `mtime` is strictly older than the cache
  observation timestamp (Git's racy-clean rule, guarding against same-tick
  same-size external edits), it reuses the cached `BlobHash` without reading
  the file. Otherwise it reads and hashes the file and refreshes the cache.
* On cold startup, the first tree-hash check populates the cache once;
  steady-state `getWorkspace` and commits read and hash only changed files
  (O(changed files) content reads and O(items) metadata/tree-hash work, with
  O(changed items × depth) object writes).
* An `Unreadable` cache entry never causes `getWorkspace` to fail (matching
  ADR 0006 so the writer still sees the document in the navigator); it makes
  `hasUncommittedChanges` evaluate to `true` and causes explicit commits and
  background snapshots to fail with `unreadableContent` until the file is
  fixed, deleted, or restored.

##### Atomicity, restore, and crash recovery

Atomicity and crash recovery on the filesystem follow ADR 0006's write rules
(`spawn_blocking`, exclusive `RwLock`, semaphore permit, `.writer/tmp/`,
`sync_all`, rename, directory sync, with `disk.step("...")` seams before each
I/O step):

* Recording a commit or snapshot:
  1. Reconcile the workspace tree and resolve every document's `blobHash`
     through the stat-keyed cache (reading changed or racy-mtime files). For
     explicit commits and timer snapshots, fail with `Unreadable` without
     writing `head` if any document violates ADR 0005's content rules. For a
     pre-restore safety snapshot, omit unreadable documents from the snapshot
     tree and log their `ItemId`s and reasons.
  2. Compute `treeHash` bottom-up for every folder and the root.
  3. Write each blob and tree object not already present under `blobs/` or
     `trees/` via `.writer/tmp/` + `sync_all` + `persist_noclobber` (treating
     `AlreadyExists` as success) + directory sync.
  4. Write the commit JSON under `commits/` the same way.
  5. Compute sparse derived stats (affected documents and ancestor folders
     only) and write `stats/<2-hex>/<62-hex>.json` via atomic write.
  6. Commit point: atomically replace `.writer/history/head` via
     `.writer/tmp/` + `sync_all` + `rename` + directory sync.
  An interruption before step 6 leaves `head` pointing to the previous commit;
  any newly written unreachable objects are harmless and reused if the same
  content is committed later. After step 6, every object reachable from `head`
  is already synced on disk.
* Single-document restore and single-item deleted-document recovery: after
  any pre-restore safety snapshot commits, existing-document restore uses
  ADR 0006's atomic file write (and index update if `language` changed), and
  single-item recovery uses ADR 0006's existing single-rename `pending`
  mechanism.
* Whole-workspace restore and multi-item deleted-folder recovery:
  `.writer/workspace.json` stays at `format: 1`, and its `pending` field
  becomes an enum tagged by `"operation"` (keeping ADR 0006's existing
  `"create"`, `"rename"`, `"move"`, and `"delete"` variants unchanged and
  adding `"restore"`). In steady state `pending` is `null`, so existing
  `format: 1` indexes load unchanged with no migration; if a pre-history
  `format: 1` binary ever opens a workspace that crashed mid-restore, it
  rejects the unknown `"operation": "restore"` as invalid and refuses to
  overwrite `.writer/workspace.json`, preventing data loss.
  1. Pre-flight check (whole-workspace restore): reconcile the workspace and
     inspect every tracked folder absent from the target commit. If any such
     folder contains untracked or unlisted entries (non-Markdown files such
     as images, dotfiles, symlinks, invalid-UTF-8 names, or items beyond
     ADR 0005's depth/count limits), refuse the restore with `409 conflict`
     before making any write or safety snapshot.
  2. Run the pre-restore safety snapshot first (if dirty, omitting any
     unreadable documents), so every readable document in the prior working
     state is durable in `.writer/history/`.
  3. Plan the complete target index deterministically before mutating the
     working tree:
     * Match retained items (same `ItemId` in both states) so renamed or
       moved items are never duplicated.
     * Compute every target item's exact final disk `name` once in sibling
       order using ADR 0006's naming rules, checking collisions against
       siblings and against kept untracked entries (root-level untracked
       entries and any untracked entries inside retained folders).
     * Record a unique `stageId` under `.writer/tmp/` and write
       `.writer/workspace.json` (keeping `items` as the pre-restore tree)
       with `pending` set to:
       `{ "operation": "restore", "phase": "vacate", "commitId": "<target>", "itemId": <null-or-uuid>, "stageId": "<uuid>", "vacate": [...], "retainedFolders": [...], "targetItems": [...] }`
       where `vacate` lists each pre-restore tracked path to clear along with
       its recorded `FileIdentity`, `retainedFolders` lists each retained
       folder whose path changes along with its `FileIdentity` and
       `ItemId`, and `targetItems` is the complete planned target tree with
       final disk `name`s. (For deleted-folder recovery, nothing is vacated
       and `phase` starts at `"apply"`.)
  4. Phase `"vacate"` (whole-workspace restore only):
     * Move each pre-restore tracked `.md` file that is not an unchanged
       retained document at the identical path with the identical `blobHash`
       into `.writer/trash/` when its current `FileIdentity` matches the
       recorded one (skipping any already moved).
     * Move each changing retained folder whose `FileIdentity` matches into
       `.writer/tmp/<stageId>/<itemId>` (carrying any untracked files inside
       it intact and preventing cyclic swap collisions such as `A <-> B`).
     * Remove now-empty removed tracked folders bottom-up (guaranteed empty
       by step 1).
     * Sync touched directories and atomically rewrite
       `.writer/workspace.json` advancing `pending.phase` to `"apply"`.
  5. Phase `"apply"`:
     * Create missing target directories and move each staged retained
       folder from `.writer/tmp/<stageId>/<itemId>` (if still staged) to its
       exact planned path in `targetItems`, syncing parent directories.
     * For every document in `targetItems`, if the file at its exact planned
       path is missing or its SHA-256 differs from the target `blobHash`,
       write it atomically from `.writer/history/blobs/<2-hex>/<62-hex>`
       via `.writer/tmp/` + `sync_all` + `rename` + directory sync.
  6. Finalize: atomically write `.writer/workspace.json` with
     `items = targetItems` and `pending = null` (plus directory sync), then
     empty `.writer/tmp/` and `.writer/trash/` and refresh the stat cache.
  On startup recovery (before emptying `.writer/tmp/` and `.writer/trash/`),
  if `workspace.json` has `pending.operation == "restore"`,
  `FilesystemStore` rolls forward deterministically from the recorded phase:
  a crash during `"vacate"` checks `FileIdentity` and skips already-moved
  entries; a crash during `"apply"` never re-runs `"vacate"` and never
  recomputes ADR 0006 rule 8 collision suffixes because `targetItems` already
  fixed every disk `name`. Every step is strictly idempotent and converges
  to the exact target tree.

#### SQLite and PostgreSQL backends

`writer-storage-sql` adds a `blob_hash TEXT NOT NULL` column to the working
`contents` table (with `revision` equal to its first 32 hex characters, so
computing the working `treeHash` reads only `items` and `contents.blob_hash`
without loading `markdown` bodies) and adds history tables through
forward-only SQLx migrations in `migrations/sqlite/` and
`migrations/postgres/` using matching migration numbers:

```sql
-- Conceptual schema (types adapted per dialect: TEXT/INTEGER in SQLite,
-- TEXT/BIGINT/TIMESTAMPTZ in PostgreSQL).
CREATE TABLE history_blobs (
    hash TEXT PRIMARY KEY,
    markdown TEXT NOT NULL
);

CREATE TABLE history_trees (
    hash TEXT PRIMARY KEY,
    canonical_json TEXT NOT NULL
);

CREATE TABLE history_commits (
    hash TEXT PRIMARY KEY,
    seq BIGINT NOT NULL UNIQUE,
    tree_hash TEXT NOT NULL REFERENCES history_trees(hash),
    parent_hash TEXT REFERENCES history_commits(hash),
    kind TEXT NOT NULL,
    message TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX history_commits_seq_desc ON history_commits (seq DESC);

CREATE TABLE history_head (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    commit_hash TEXT REFERENCES history_commits(hash)
);

CREATE TABLE history_commit_stats (
    commit_hash TEXT PRIMARY KEY REFERENCES history_commits(hash),
    stats_version INTEGER NOT NULL,
    words_added INTEGER NOT NULL,
    words_removed INTEGER NOT NULL,
    chars_added INTEGER NOT NULL,
    chars_removed INTEGER NOT NULL,
    total_words INTEGER NOT NULL,
    total_chars INTEGER NOT NULL
);

-- Sparse: one row ONLY for each document or ancestor folder affected by
-- the commit (O(changed items x depth) rows per commit, never items x commits).
CREATE TABLE history_commit_item_stats (
    commit_hash TEXT NOT NULL REFERENCES history_commits(hash),
    seq BIGINT NOT NULL,
    item_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    words_added INTEGER NOT NULL,
    words_removed INTEGER NOT NULL,
    chars_added INTEGER NOT NULL,
    chars_removed INTEGER NOT NULL,
    word_count INTEGER NOT NULL,
    char_count INTEGER NOT NULL,
    PRIMARY KEY (commit_hash, item_id)
);

CREATE INDEX history_commit_item_stats_item_seq
    ON history_commit_item_stats (item_id, seq DESC);
```

* Every commit write runs inside one serialized transaction (`BEGIN IMMEDIATE`
  in SQLite with WAL and `synchronous = FULL`; `SELECT ... FOR UPDATE` on the
  `workspace` row in PostgreSQL): insert missing blobs and trees with
  `ON CONFLICT DO NOTHING`, insert the commit with `seq = previous_seq + 1`,
  insert its sparse stats rows, and update `history_head`.
* Every restore runs the pre-restore safety snapshot (if dirty) and replaces
  `items` and `contents` inside that same single transaction, so SQL restores
  are inherently all-or-nothing.
* Unchanged documents and unchanged folders share rows in `history_blobs` and
  `history_trees` via primary-key deduplication.
* `seq` gives O(log N) newest-first cursor pagination without recursive CTEs,
  and `history_commit_item_stats` indexed on `(item_id, seq DESC)` serves
  both `listCommits?itemId` filtering and per-document/per-folder progress
  range queries (including looking up an unchanged item's latest `word_count`
  and `char_count` at or before `to`) in O(log N + matching commits) without
  loading or diffing blobs.

#### Delivery order with the SQLite backend

Because every backend shares this one history format and conformance suite,
backlog 28 (SQLite backend and copy
command) precedes backlog 29 (service
history). Backlog 29 then implements history in both `FilesystemStore` and
`SqliteStore`, runs the history conformance suite against both backends, and
extends the copy command to history in the same milestone.

### Moving history between backends

ADR 0006's one-shot copy command (built in backlog 28 with ADR 0014's agent
state copy, extended in backlog 29) moves the working state, complete commit
history, and (unless `--workspace-only` is passed per ADR 0014) agent state
while the service is stopped, taking both stores' ownership locks:

1. Copy the working state into the empty destination as ADR 0006 defines
   (and copy agent state as ADR 0014 defines unless `--workspace-only` is
   set).
2. Walk the source's history from root commit to `HEAD`, exporting every
   reachable blob, tree, commit, and stats record, and bulk-import them into
   the destination in topological order, finishing by setting `HEAD`.
3. Verify the destination against the source without modifying the source:
   compare both working trees and every working `revision`, verify copied
   agent state per ADR 0014 when included, compare `HEAD`, and walk the
   destination's commit chain verifying every `commitId`, `treeHash`, and
   `blobHash` by recomputing SHA-256 digests from the stored bytes.

Because every backend uses identical SHA-256 derivations, copying a workspace
from filesystem to SQLite to PostgreSQL and back produces bit-for-bit
identical commit identifiers, tree hashes, blob hashes, and revisions.

### API contract and pagination

#### Opaque cursor pagination

`listCommits` reuses
[ADR 0004](./0004-api-conventions.md#deferred-decisions) and
[ADR 0014](./0014-agent-conversations.md#pagination-scheme-amending-adr-0004)'s
opaque keyset cursor pagination convention:

* Request query parameters:
  * `cursor`: optional opaque URL-safe base64 string without padding. Clients
    never construct, parse, or persist cursors across incompatible queries;
    they pass only a prior response's `nextCursor`. An invalid, malformed, or
    mismatched cursor returns `400 malformedRequest` with `errors: []` and a
    service-authored `detail` that never echoes submitted values.
  * `limit`: optional positive integer, defaulting to `50` and bounded to
    `1..=100` (reusing `writer-domain`'s `resolve_page_limit`). Values
    outside the bound or non-integers return `400 malformedRequest`.
* Response body: the standard collection object keeps `items` (non-null
  array) and adds `nextCursor` (`Option<String>` with
  `#[schema(required = true)]`, generating `nextCursor: string | null`).
  `nextCursor` is `null` on the final page.
* Ordering and stability: for `listCommits`, items are ordered newest-first
  from `HEAD` along `parent`. The cursor is an unpadded base64url-encoded
  opaque token (never containing manuscript text) that binds the next
  `commitId` to the query's active filters (`kind` and `itemId`). New commits
  appended at `HEAD` never shift or duplicate later pages, and reusing a
  cursor with different `kind` or `itemId` filters returns
  `400 malformedRequest`.

#### Additive workspace fields and endpoints

`Workspace` (`GET /api/v1/workspace`) gains four additive response fields
(non-breaking under ADR 0004):

* `headCommitId`: `string | null`, the latest commit or snapshot identifier,
  or `null` before any commit exists.
* `latestManualCommitId`: `string | null`, the latest explicit `commit`
  identifier, or `null` before any explicit commit exists.
* `hasUncommittedChanges`: `boolean`, `true` when the working tree's hash
  differs from `latestManualCommitId`'s tree hash, when the workspace is
  non-empty and `latestManualCommitId` is `null`, or when any document in
  the working tree is unreadable.
* `lastSnapshotError`: `SnapshotError | null`, `null` when the latest
  background snapshot succeeded (or none has failed), otherwise an object
  holding `code` (`"unreadableContent"` or `"internalError"`), `at` (UTC
  RFC 3339 timestamp), and `itemIds` (array of affected `ItemId` UUIDs,
  empty for non-item I/O errors; never paths, titles, or content).

New operations under tags `commits` and `progress`, all following ADR 0004's
naming, nullability, and error rules (every operation documents `500`, and
every operation with a body documents `400`, `413`, `415`, and `422`), plus
one additive `ProblemCode` value `unreadableContent` (HTTP `409`) for
commits blocked by unreadable workspace files:

| Operation                     | Method and path                                         | Operation ID          | Request body / query                                    | Success                      | Error statuses                    |
|-------------------------------|---------------------------------------------------------|-----------------------|---------------------------------------------------------|------------------------------|-----------------------------------|
| List commits                  | `GET /api/v1/commits`                                   | `listCommits`         | Query: `cursor`, `limit`, `kind`, `itemId`              | 200 `CommitList`             | 400, 500                          |
| Record an explicit commit     | `POST /api/v1/commits`                                  | `createCommit`        | `CreateCommitRequest`                                   | 201 `Commit` (`Location`)    | 400, 409, 413, 415, 422, 500      |
| Read one commit               | `GET /api/v1/commits/{commitId}`                        | `getCommit`           | None                                                    | 200 `Commit`                 | 404, 500                          |
| Read a commit's tree          | `GET /api/v1/commits/{commitId}/tree`                   | `getCommitTree`       | None                                                    | 200 `CommitTree`             | 404, 500                          |
| Read a document at a commit   | `GET /api/v1/commits/{commitId}/documents/{documentId}` | `getCommitDocument`   | None                                                    | 200 `CommitDocument`         | 404, 500                          |
| Restore workspace or one item | `POST /api/v1/commits/{commitId}/restores`              | `createCommitRestore` | `CreateCommitRestoreRequest`                            | 200 `CommitRestoreResult`    | 400, 404, 409, 413, 415, 422, 500 |
| Read writing progress         | `GET /api/v1/progress`                                  | `getProgress`         | Query: `from`, `to`, `itemId`, `groupBy`, `tzOffsetMin` | 200 `ProgressReport`         | 400, 404, 500                     |

Key schemas under `components` (every response field required, nullable only
where noted; request types use `deny_unknown_fields`):

| Schema                       | Fields                                                                                                                       |
|------------------------------|------------------------------------------------------------------------------------------------------------------------------|
| `SnapshotError`              | `code` (`ProblemCode`), `at` (`date-time`), `itemIds` (array of UUID strings)                                                |
| `CommitKind`                 | Enum: `commit`, `snapshot`                                                                                                   |
| `Commit`                     | `id`, `parentId` (nullable), `kind` (`CommitKind`), `message` (nullable), `createdAt` (`date-time`), `stats` (`CommitDelta`) |
| `CommitDelta`                | `wordsAdded`, `wordsRemoved`, `charsAdded`, `charsRemoved`, `totalWords`, `totalChars` (integers)                            |
| `CommitList`                 | `items` (array of `Commit`), `nextCursor` (nullable)                                                                         |
| `CreateCommitRequest`        | Optional `message` (`string`, 1 to 2,000 chars)                                                                              |
| `CommitTree`                 | `commitId`, `items` (array of `WorkspaceItem`)                                                                               |
| `CommitDocument`             | `id`, `commitId`, `title`, `language`, `markdown` (never `revision`)                                                         |
| `CreateCommitRestoreRequest` | Optional `itemId` (`string`, UUID; omitted restores whole workspace)                                                         |
| `CommitRestoreResult`        | `restoredCommitId`, `safetySnapshotId` (nullable), `restoredItemId` (nullable)                                               |
| `ProgressGroupBy`            | Enum: `day`, `commit`                                                                                                        |
| `ProgressReport`             | `from`, `to`, `groupBy`, `totals` (`ProgressTotals`), `buckets` (array of `ProgressBucket`), `byItem` (array of `ItemStats`) |

* `listCommits` accepts optional `kind` (`commit` or `snapshot`; omitted
  returns both) and optional `itemId`. An `itemId` filter returns only
  commits where that item changed relative to `parent`: for a document,
  created, deleted, or any change to its content (`blobHash`), `title`,
  `language`, `parentId`, or sibling position; for a folder, created,
  deleted, renamed, moved, or any change to its `treeHash` (covering any
  change anywhere in its subtree, including child reorders).
* `getProgress` accepts `from` and `to`, bounded to at most 366 days when
  `groupBy=day` or at most 500 commits when `groupBy=commit`; optional
  `itemId` (scopes totals and buckets to one document or folder subtree;
  returns `404 notFound` if unknown in both working state and history);
  `groupBy` (`day` default or `commit`); and optional `tzOffsetMin` (integer
  minutes from UTC, `-840` to `840`, default `0`).
* Date and timestamp bounds for `getProgress`: `from` and `to` accept either
  UTC RFC 3339 timestamps (`format: date-time` under ADR 0004, exact
  instants) or bare `YYYY-MM-DD` calendar dates (`format: date`), which are
  interpreted as inclusive local calendar days in the requested
  `tzOffsetMin` offset (`00:00:00.000` on `from` through `23:59:59.999` on
  `to` at `tzOffsetMin`). Using one fixed `tzOffsetMin` avoids pulling an
  IANA timezone database into `service/`; across a daylight saving
  transition in a multi-month range, commits made during the single
  midnight-to-01:00 shift hour can fall into the adjacent calendar day.

### Progress measures

#### Counting words and characters from Markdown

Progress measures count the prose a writer actually writes, not Markdown
markup:

1. Strip leading YAML (`---`) or TOML (`+++`) frontmatter matching ADR 0008's
   frontmatter rules.
2. Parse the remaining Markdown with CommonMark plus GFM tables,
   strikethrough, footnotes, and task lists (`pulldown-cmark`).
3. Collect visible text events: paragraph text, headings, emphasis and strong
   text, block quotes, list items, table cells, link label text, image alt
   text, inline code spans, and code blocks.
4. Exclude syntax delimiters (`#`, `*`, `_`, `>`, `-`, fences, pipes), link
   destinations and titles, image URLs, raw HTML tags, footnote reference
   markers, and thematic breaks.
5. Tokenize the collected text into words using Unicode UAX #29 word
   boundaries (`unicode-segmentation`), keeping every segment that contains
   at least one Unicode alphanumeric character (`char::is_alphanumeric()`).
   This handles English contractions (`don't` = 1 word), Spanish accented
   words (`corazón`), numbers, and Unicode scripts consistently.
6. Define a document's `wordCount` as the number of kept word tokens, and its
   `charCount` as the sum of Unicode scalar values across those kept word
   tokens (non-whitespace prose characters, immune to line-wrapping or
   blank-line reformatting).

#### Computing per-commit diffs and folder rollups

When recording commit `C` with parent `P` (or an empty tree when `P` is
`null`):

* Compare documents by `ItemId`:
  * Unchanged `blobHash`: `wordsAdded = 0`, `wordsRemoved = 0`,
    `charsAdded = 0`, `charsRemoved = 0` (O(1) skip, no blob read or diff).
  * Created document (absent in `P`, present in `C`):
    `wordsAdded = wordCount(C)`, `wordsRemoved = 0`,
    `charsAdded = charCount(C)`, `charsRemoved = 0`.
  * Deleted document (present in `P`, absent in `C`):
    `wordsAdded = 0`, `wordsRemoved = wordCount(P)`,
    `charsAdded = 0`, `charsRemoved = charCount(P)`.
  * Modified document (present in both with differing `blobHash`): run a
    deterministic Myers diff (`similar` crate) over the word-token sequences
    of `P` and `C`. `wordsAdded` and `wordsRemoved` count inserted and
    deleted tokens; `charsAdded` and `charsRemoved` sum the Unicode scalar
    values of those inserted and deleted tokens.
* Invariant: for every document in every commit,
  `wordCount(C) - wordCount(P) == wordsAdded - wordsRemoved` and
  `charCount(C) - charCount(P) == charsAdded - charsRemoved`.
* Renames and moves: because diffs key by `ItemId` and skip unchanged
  `blobHash`, renaming or moving a document between folders records zero
  words added or removed, and the document's lifetime progress continues
  unbroken across its rename or move.
* Folder aggregation: a folder's `wordsAdded`, `wordsRemoved`, `charsAdded`,
  and `charsRemoved` for commit `C` equal the sum of those deltas across all
  documents in the folder's subtree in `C`, plus any document deleted in `C`
  whose parent subtree in `P` was that folder. A folder's `wordCount` and
  `charCount` at `C` equal the sum of current counts of documents in its
  subtree in `C`. Moving an unedited document from Folder A to Folder B
  updates each folder's `wordCount` without claiming false words added or
  removed.
* Daily and range aggregation: summing per-commit `wordsAdded` and
  `wordsRemoved` across commits in a day reflects both drafting and revision
  effort (writing 500 words and cutting 200 shows `+500 / -200`, net `+300`).

#### Storage, sparse format, and recomputation

Progress stats are computed once when each commit or snapshot is recorded
(starting in backlog 29, so
`Commit.stats` is populated from the start and
backlog 31 adds `GET /api/v1/progress`
and the webapp views) and stored beside the commit as versioned derived
metadata outside the commit hash, tagged with `statsVersion: 1`.

To prevent stats storage from growing as `items × commits`, each commit
stores item entries sparsely, recording an entry only for:

* Every document affected by `C` (created, deleted, modified `blobHash`,
  renamed, moved, changed `language`, or reordered), with its commit delta
  (`0` on metadata-only changes) and its resulting `wordCount` and
  `charCount` at `C` (`0` when deleted).
* Every folder affected by `C` (created, deleted, renamed, moved, or any
  ancestor in `P` or `C` of an affected item), with its rolled-up subtree
  delta and its resulting subtree `wordCount` and `charCount` at `C` (`0`
  when deleted).

Touching one document at depth `d` (at most 16) therefore writes at most
`1 + d` item entries instead of up to 10,000. On the filesystem backend,
`stats/<2-hex>/<62-hex>.json` uses the following JSON shape (matching
`history_commit_stats` and `history_commit_item_stats` in SQL):

```json
{
  "statsVersion": 1,
  "wordsAdded": 120,
  "wordsRemoved": 35,
  "charsAdded": 612,
  "charsRemoved": 178,
  "totalWords": 14500,
  "totalChars": 73200,
  "items": [
    {
      "itemId": "5b9d1f3e-7a2c-4c6e-8b0a-2d4f6e8a0c1b",
      "kind": "document",
      "wordsAdded": 120,
      "wordsRemoved": 35,
      "charsAdded": 612,
      "charsRemoved": 178,
      "wordCount": 1420,
      "charCount": 7150
    },
    {
      "itemId": "3f2c8a10-6b1e-4d4a-9c55-0e7b2d9a41f3",
      "kind": "folder",
      "wordsAdded": 120,
      "wordsRemoved": 35,
      "charsAdded": 612,
      "charsRemoved": 178,
      "wordCount": 6840,
      "charCount": 34210
    }
  ]
}
```

Because each affected folder stores its rolled-up delta and resulting subtree
totals directly in the commit's sparse stats:

* Workspace range queries read only `history_commit_stats` (or the top-level
  fields of each commit's stats JSON) in the range, without loading trees or
  blobs.
* Document or folder range queries read only the sparse `items` entries for
  that `itemId` in the range (via the `(item_id, seq DESC)` index in SQL or
  by scanning the small stats JSON files in range on the filesystem), without
  loading or diffing document blobs; if the item was unchanged throughout the
  range, its `wordCount` and `charCount` at `to` come from its single most
  recent sparse entry at or before `to`.
* `ProgressReport.byItem` lists items with recorded activity in the requested
  scope and range, aggregated directly from those sparse entries.
* When recording commit `C`, computing a deleted or moved document's prior
  count or an affected folder's updated subtree total reads only the prior
  sparse entry for that item (never re-reading unchanged document blobs).
* If a stats file is missing or `statsVersion` increments in a future Writer
  release, the backend recomputes stats deterministically from the immutable
  blobs and trees without altering any `commitId`.
* Diffs execute only in memory; stored stats hold only numeric counts and
  item UUIDs, keeping manuscript text out of logs, errors, and stats tables.

### External renames and moves

This record keeps [ADR 0006](./0006-storage-architecture.md#reading-and-reconciling-the-tree)'s
rule: on the filesystem backend, Writer does not follow files or directories
renamed or moved outside Writer. An externally moved or renamed file is
recorded at the next commit as a deletion of its old `ItemId` and creation of
a new `ItemId`. Both versions remain intact in history (the old `ItemId` can
still be read and recovered from prior commits), and writers should rename
and move inside Writer to keep per-item history continuous.

### Reconciliation with agent conversations

[ADR 0012](./0012-pair-writing-experience.md) requires every chat turn and
background finding to keep the exact text it read (including unsaved editor
drafts), while deleting a thread must permanently remove everything it
recorded without touching documents.
[ADR 0014](./0014-agent-conversations.md#reconciling-with-the-change-control-adr-backlog-27)
implements that persistence ahead of change control and defines three
invariants that this record upholds:

* Commits record only the workspace tree and documents (`workspace.json` and
  `.md` files). Commits never include `.writer/agent/` or `agent_*` SQL
  tables (chat threads, turns, findings, dismissals, living artifacts, writer
  rules, or recaps), and restoring a commit never modifies or deletes
  conversations, snapshots, or writer-edited living-artifact overrides.
  Because restoring a document to earlier bytes restores its full SHA-256
  digest, any thread whose `lastTurnDraftSnapshotId` matches the restored
  bytes automatically reflects that the draft matches again.
* Agent conversations do not point to commits and do not trigger commits or
  automatic snapshots when a turn or background review runs.
* Both systems share one document-version hash derivation: the full 64-hex
  lowercase SHA-256 of UTF-8 Markdown bytes (`blobHash` here, `snapshotId` in
  ADR 0014, whose first 32 hex chars equal ADR 0006's `revision`).
* ADR 0014 stores the document versions its turns and findings read by
  `snapshotId` under its own reference-counted garbage collection. Deleting a
  thread permanently removes conversation records and any snapshots
  referenced only by that thread, never touching blobs referenced by commit
  history. When both subsystems are built, a backend may either keep separate
  blob stores keyed by the same hash or share one content-addressed blob
  store guarded by independent reference tracking across both roots; either
  way, neither feature weakens or invalidates the other.

## Consequences

Positive outcomes:

* Every backend shares one history model, one hashing specification, and one
  conformance suite, and workspaces move with full history between
  filesystem, SQLite, and PostgreSQL with identical commit identifiers.
* Unchanged documents and subtrees are stored once, keeping commits and
  automatic snapshots fast and compact even at the 10,000-item limit.
* Writers get automatic rollback points and accurate daily writing progress
  without remembering to commit, while explicit commits stay prominent and
  calm in the history view.
* Pre-restore safety snapshots plus ADR 0005's revision-checked recovery
  guarantee that neither the initiating tab nor another open tab can lose
  unsaved text during a restore.
* `listCommits` reuses ADR 0004 and ADR 0014's opaque keyset cursor
  pagination convention cleanly with filter-bound commit cursors.
* Stripped-Markdown, UAX #29 word diffs stored as derived metadata answer
  progress queries in milliseconds, survive renames and moves, and allow
  future counting refinements without breaking commit hashes.
* Agent conversations and change control stay decoupled while sharing one
  content-hash derivation.

Trade-offs and risks:

* History on the filesystem is stored in Writer's `.writer/history/` format
  rather than a `.git/` directory, so writers who want `git log` or `git diff`
  must run the Git export command rather than running Git directly inside
  `<data>/workspace/`.
* Deleting the entire `.writer/` directory on the filesystem backend now
  permanently deletes all commit history (`.writer/history/`) in addition to
  identifiers, exact titles, document languages, and sibling order, though
  working Markdown files remain intact. Deleting or rebuilding only
  `.writer/workspace.json` preserves `.writer/history/`.
* Keeping automatic snapshots permanently means disk usage grows over years
  of writing, though structural sharing and sparse per-commit stats keep
  growth modest and transparent compression can be added later without
  changing hashes.
* Automatic snapshots on the filesystem do not detect external edits while
  the service sits completely idle until the next Writer mutation, graceful
  shutdown, restore, or explicit commit.
* Whole-workspace restore on the filesystem refuses (`409 conflict`) when a
  folder it would remove contains untracked or unlisted entries (such as
  images or dotfiles), requiring the writer to move or remove those files
  before restoring, and uses two-phase roll-forward `pending` recovery rather
  than a single atomic rename, adding recovery paths that interruption tests
  must exercise.
* Files renamed or moved outside Writer still restart their per-item history
  under a new UUID.
* `getProgress` uses a single fixed `tzOffsetMin` per query rather than an
  IANA timezone database, so over ranges spanning a daylight saving boundary
  commits made during the single midnight-to-01:00 shift hour can bucket into
  the adjacent calendar day.
* Adding `pulldown-cmark`, `unicode-segmentation`, and `similar` adds three
  pure-Rust dependencies to `writer-domain` when backlog 29 ships.
* Building backlog 28 (SQLite backend) before backlog 29 (service history)
  puts SQLite ahead of history delivery, though it ensures both backends
  validate the shared format together.

## Revisit triggers

* History storage in real workspaces exceeds roughly 500 MiB: add transparent
  zstd compression for stored blobs and trees (hashing uncompressed canonical
  bytes so commit identifiers do not change), or add opt-in snapshot
  compaction with a documented hash-migration policy.
* Writers ask for branching, named tags, or merging across devices: extend
  the commit schema (`parents` list, named refs) as a v2 commit object format
  (`writer-commit-v2\n`) alongside multi-device sync.
* Technical nonfiction writers ([backlog 58](../backlog/0058-nonfiction-agents.md))
  want fenced code blocks excluded from prose word counts or reported
  separately: bump `statsVersion` and recompute derived stats without
  changing commit hashes.
* Writers notice daily progress bucket shifts across daylight saving
  transitions: accept an optional IANA timezone name (`tz`, such as
  `America/New_York`) on `getProgress` backed by a timezone database crate.
* Writers lose item history to external renames on the filesystem backend in
  practice: revisit ADR 0006's trigger for content-hash matching during
  reconciliation.
* Writers want live automatic snapshots of edits made exclusively outside
  Writer while the service is idle: pair with ADR 0006's file-watcher revisit
  trigger.

## Follow-up decisions

* SQLite backend and copy command (backlog 28):
  delivers `writer-storage-sql` and the working-state copy command ahead of
  service history.
* Service history (backlog 29): adds
  history operations, sparse per-commit stats (`Commit.stats`), golden hash
  vectors and conformance tests, automatic snapshot timers, and history
  migration in the copy command across both `FilesystemStore` and
  `SqliteStore`.
* Webapp history view (backlog 30):
  delivers explicit commit UI, collapsed automatic snapshots, read-only
  historical browsing, document diffs, and restore confirmations.
* Writing progress (backlog 31):
  exposes `GET /api/v1/progress` over backlog 29's stored sparse stats and
  renders progress charts over days and commits in the webapp.
* Git export command: one-shot `git fast-import` export of linear history,
  scheduled when writers request Git interoperability.

## References

* [ADR 0004: API versioning, naming, errors, and streaming conventions](./0004-api-conventions.md)
* [ADR 0005: Workspace model, autosave, and API](./0005-workspace-model.md)
* [ADR 0006: Storage interface, filesystem backend, and SQL path](./0006-storage-architecture.md)
* [ADR 0008: Editor, Markdown subset, round trip, and autosave timing](./0008-editor.md)
* [ADR 0012: Pair-writing experience](./0012-pair-writing-experience.md)
* [ADR 0014: Agent conversations, snapshots, living artifacts, and audit storage](./0014-agent-conversations.md)
* [RFC 8785: JSON Canonicalization Scheme (JCS)](https://www.rfc-editor.org/rfc/rfc8785)
* [Unicode Standard Annex #29: Unicode Text Segmentation](https://unicode.org/reports/tr29/)
* [Git `fast-import` stream format](https://git-scm.com/docs/git-fast-import)
* [RustCrypto `sha2`](https://docs.rs/sha2/latest/sha2/)
* [`pulldown-cmark`](https://docs.rs/pulldown-cmark/latest/pulldown_cmark/)
* [`unicode-segmentation`](https://docs.rs/unicode-segmentation/latest/unicode_segmentation/)
* [`similar`](https://docs.rs/similar/latest/similar/)
