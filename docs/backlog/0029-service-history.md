---
title: Record and restore commits in the service
description: Add committed history to the storage interface and every built backend, and expose commits, historical reads, and restore through the API contract.
author: Tim Park
ms.date: 2026-11-20
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 2
---

## Story

As a writer, I want to record the state of my workspace as a commit, read any
earlier commit, and restore my workspace or one document from it so that no
version of my work is ever out of reach.

## Context

[ADR 0015](../adrs/0015-change-control.md) fixes the commit model, automatic
snapshot timing, restore semantics, backend storage, and history migration.
[ADR 0005](../adrs/0005-workspace-model.md#attaching-version-history-later)
fixes the API's additive shape and the restore behavior open clients rely
on. [ADR 0004](../adrs/0004-api-conventions.md) sets the conventions the new
endpoints follow, reusing
[ADR 0014](../adrs/0014-agent-conversations.md#pagination-scheme-amending-adr-0004)'s
opaque cursor pagination scheme with ADR 0015's filter-bound commit cursors.
If building reveals a flaw in these decisions, amend them in the same pull
request.

## Scope

* Add pure history types, stripped-Markdown UAX #29 word/character counting,
  and Myers word-diff stats computation (`pulldown-cmark`,
  `unicode-segmentation`, and `similar`) to `writer-domain`, with unit tests
  covering known counts, markup stripping, renames, moves, and deletions.
* Add commit operations to the storage interface: record an explicit commit
  (computing and storing sparse per-commit stats for `Commit.stats`), record
  an automatic snapshot, list commits with filter-bound opaque cursor
  pagination, read a commit's tree and a document's content at a commit,
  restore the workspace or one item from a commit (taking a pre-restore
  safety snapshot when dirty, omitting unreadable files so rollback always
  works, and refusing whole-workspace restore on the filesystem with `409`
  when a removed folder contains untracked or unlisted entries), and bulk
  export/import history for the copy command.
* Add conformance cases, including committed golden test vectors for blob,
  RFC 8785 JCS tree, and commit hashes: a restore returns the earlier tree
  and content, unchanged content and subtrees are stored once, history
  follows an item across rename and move, a deleted item is recoverable,
  sparse stats record exact deltas for affected items and ancestor folders,
  and an interrupted commit or two-phase restore leaves history and the
  working state consistent.
* Implement history in both `FilesystemStore` (with the stat-keyed content
  hash cache and two-phase `"operation": "restore"` recovery) and
  `SqliteStore` (with `contents.blob_hash` and sparse
  `history_commit_item_stats`), add the automatic snapshot background task
  (including unconditional shutdown snapshot and `lastSnapshotError`
  reporting) in `writer-server`, and extend the copy command to move and
  verify history intact.
* Add the `commits` endpoints, additive `ProblemCode::unreadableContent`,
  and additive `Workspace` fields (`headCommitId`, `latestManualCommitId`,
  `hasUncommittedChanges`, `lastSnapshotError`) to `writer-api`, test every
  documented status through the router, and regenerate `service/openapi.json`.
* Extend the `service/README.md` walkthrough to commit, change, and restore
  synthetic documents with `curl`.

## Acceptance criteria

* [ ] The conformance suite, with the new cases, passes against both the
  filesystem and SQLite backends, and copying a workspace with history
  between them preserves identical commit identifiers.
* [ ] Following the walkthrough restores a synthetic document's earlier text,
  and a save based on its old revision returns `409`.
* [ ] No commit message, title, or content appears in a log line or error
  response, and a test with a synthetic marker proves it.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Build the SQLite backend and copy command](./0028-sqlite-backend.md)
