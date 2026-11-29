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

[ADR 0013](../adrs/0013-change-control.md) fixes the commit model, automatic
snapshot timing, restore semantics, backend storage, and history migration.
[ADR 0005](../adrs/0005-workspace-model.md#attaching-version-history-later)
fixes the API's additive shape and the restore behavior open clients rely
on. [ADR 0004](../adrs/0004-api-conventions.md) sets the conventions the new
endpoints follow, with ADR 0013's opaque cursor pagination scheme. If
building reveals a flaw in these decisions, amend them in the same pull
request.

## Scope

* Add commit operations to the storage interface: record an explicit commit,
  record an automatic snapshot, list commits with opaque cursor pagination,
  read a commit's tree and a document's content at a commit, restore the
  workspace or one item from a commit (taking a pre-restore safety snapshot
  when dirty), and bulk export/import history for the copy command.
* Add conformance cases: a restore returns the earlier tree and content,
  unchanged content and subtrees are stored once, history follows an item
  across rename and move, a deleted item is recoverable, and an interrupted
  commit or restore leaves history and the working state consistent.
* Implement history in both `FilesystemStore` and `SqliteStore`, add the
  automatic snapshot background task in `writer-server`, and extend the copy
  command to move and verify history intact.
* Add the `commits` endpoints and additive `Workspace` head fields to
  `writer-api`, test every documented status through the router, and
  regenerate `service/openapi.json`.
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
