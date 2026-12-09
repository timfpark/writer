---
title: Extract writer-kit and split writer-storage-fs from writer-storage
description: Create the writer-kit pure helper crate for shared SHA-256 digests, make writer-storage a pure contract crate with conformance suites, extract FilesystemStore into writer-storage-fs, and relocate cross-backend copy tests out of writer-storage-sql.
author: Tim Park
ms.date: 2026-12-09
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 3
---

## Story

As a maintainer of the Writer Rust service, I want `writer-storage` to hold
only storage contracts, shared digest and canonical-history helpers, and
conformance suites while `FilesystemStore` lives in a separate implementation
crate, so that `writer-storage-sql`, `writer-api`, and `writer-agent` depend on
storage contracts rather than on the filesystem backend in normal or dev
dependencies.

## Context

[ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md) adopt the four-kind crate taxonomy
(`contract`, `kit`, `implementation`, `binary`) strictly across both
`[dependencies]` and `[dev-dependencies]`.

The workspace audit identified four storage and shared-helper violations in the
existing crates:

* [writer-storage](../../service/crates/writer-storage/Cargo.toml) mixes
  `contract` items (`WorkspaceStore`, `AgentStore`, `StoreFuture`, `Created`,
  `StoreError`, `revision.rs`, `history.rs`, `copy.rs`, `conformance`, and
  `agent_conformance`) with the concrete `FilesystemStore` implementation
  (`filesystem/*`, `OpenError`, and `tests/kill.rs`). It also carries
  filesystem-only dependencies (`tempfile`, `unicase`, `unicode-normalization`,
  `uuid`, `tracing`) on the contract crate and marks `StoreError::io`
  `pub(crate)`.
* [writer-storage-sql](../../service/crates/writer-storage-sql/Cargo.toml)
  depends on that mixed crate in both `[dependencies]` and `[dev-dependencies]`,
  and its [conformance.rs](../../service/crates/writer-storage-sql/tests/conformance.rs)
  directly instantiates `FilesystemStore` for cross-backend `copy_workspace`
  round-trip tests. After the split, `writer-storage-sql` (`implementation`)
  cannot depend on the filesystem backend (`implementation`) even in
  `[dev-dependencies]`.
* Pure SHA-256 hex formatting is duplicated across six modules
  ([revision.rs](../../service/crates/writer-storage/src/revision.rs),
  [history.rs](../../service/crates/writer-storage/src/history.rs),
  [agent.rs](../../service/crates/writer-storage/src/filesystem/agent.rs),
  [serde_dto.rs](../../service/crates/writer-storage-sql/src/serde_dto.rs),
  [review.rs](../../service/crates/writer-agent/src/review.rs), and
  [coordinator.rs](../../service/crates/writer-agent/src/coordinator.rs)), and
  [writer-api](../../service/crates/writer-api/src/artifacts.rs) imports
  `writer_agent::review::sha256_hex` across implementation boundaries.
* [writer-domain](../../service/crates/writer-domain/Cargo.toml) already has
  zero internal workspace dependencies and belongs in the `contract` kind,
  needing only explicit metadata classification.

This is the first story in the five-story crate-layering remediation sequence
(`0080` through `0084`):

* `writer-kit` (`kit`, planned): shared pure helpers with zero internal
  dependencies (`sha256_hex`, `sha256_hex_prefixed`).
* `writer-domain` (`contract`): domain types, limits, error enums, `Tree`
  invariants, and stripped-Markdown prose counting and diffing.
* `writer-storage` (`contract`): `WorkspaceStore`, `AgentStore`, `StoreError`,
  shared revision/snapshot/history digests and RFC 8785 JCS codecs,
  `copy_workspace`, and feature-gated `conformance` and `agent_conformance`
  suites.
* `writer-storage-fs` (`implementation`, planned): `FilesystemStore`,
  `OpenError`, atomic `.writer/` persistence, fault tests, and `tests/kill.rs`.
* `writer-storage-sql` (`implementation`): `SqliteStore`, SQLite migrations,
  schema snapshot test, and SQLite-only conformance tests.

## Scope

* Create `service/crates/writer-kit` (planned, `kind = "kit"`, no internal
  workspace dependencies) exposing `sha256_hex` and `sha256_hex_prefixed`, and
  replace the six duplicated SHA-256 implementations across `writer-storage`,
  `writer-storage-fs`, `writer-storage-sql`, `writer-agent`, and `writer-api`
  with calls to `writer-kit`.
* Narrow [writer-storage](../../service/crates/writer-storage/Cargo.toml) into
  a pure `contract` crate:
  * Keep `WorkspaceStore`, `AgentStore`, `StoreFuture`, `Created`,
    `StoreError` (exposing `StoreError::io` publicly alongside
    `StoreError::database`), `revision.rs`, `history.rs`, `copy.rs`, and the
    `conformance` and `agent_conformance` modules behind the `conformance`
    feature.
  * Remove filesystem-only dependencies (`tempfile`, `unicase`,
    `unicode-normalization`, `uuid`, `tracing`) from `writer-storage`, and gate
    `tokio` behind the `conformance` feature where only the conformance macros
    and concurrent-save test use it.
* Create `service/crates/writer-storage-fs` (planned, `kind = "implementation"`)
  holding `FilesystemStore`, `OpenError`, `filesystem/*`, fault/interruption
  unit tests, `tests/kill.rs`, and a conformance test target running
  `writer_storage::conformance_tests!` and
  `writer_storage::agent_conformance_tests!` against `FilesystemStore`.
  Depend only on `writer-storage`, `writer-domain`, and `writer-kit` internally.
* Clean up [writer-storage-sql](../../service/crates/writer-storage-sql/Cargo.toml)
  so it depends only on `writer-storage`, `writer-domain`, and `writer-kit`
  across both `[dependencies]` and `[dev-dependencies]`:
  * Keep SQLite conformance runs, migration/lock/corruption tests, schema
    freshness tests, and SQLite-to-SQLite `copy_workspace` tests in
    [writer-storage-sql/tests/conformance.rs](../../service/crates/writer-storage-sql/tests/conformance.rs).
  * Move the cross-backend `FilesystemStore` to `SqliteStore` round-trip
    `copy_workspace` tests (including `--workspace-only`, read-only source,
    history, and activity copy) to `service/crates/writer-server/tests/storage_copy.rs`
    (planned), where `writer-server` (`binary`) is allowed to wire both storage
    implementations.
* Update [writer-server](../../service/crates/writer-server/Cargo.toml) and
  existing `writer-api` integration tests to import `FilesystemStore` from
  `writer-storage-fs` until
  [backlog 82](./0082-decouple-api-extract-snapshots-and-relocate-tests.md)
  relocates `writer-api`'s integration tests.
* Add `[package.metadata.writer] kind = "..."` to `writer-kit` (`kit`),
  `writer-domain` (`contract`), `writer-storage` (`contract`),
  `writer-storage-fs` (`implementation`), and `writer-storage-sql`
  (`implementation`), and update [service/AGENTS.md](../../service/AGENTS.md)
  with the new crates and test commands.

## Acceptance criteria

* [ ] `writer-kit` exists as a `kit` crate with zero internal workspace
  dependencies, and all six duplicated SHA-256 hex helpers across `service/`
  use it.
* [ ] `writer-storage` contains no `FilesystemStore` code or filesystem-only
  dependencies, and depends internally only on `writer-domain` and `writer-kit`.
* [ ] `writer-storage-fs` passes the full `WorkspaceStore` and `AgentStore`
  conformance suites, fault tests, and `tests/kill.rs`, depending internally
  only on `writer-storage`, `writer-domain`, and `writer-kit`.
* [ ] `writer-storage-sql` has zero references to `writer-storage-fs` or
  `FilesystemStore` in `[dependencies]`, `[dev-dependencies]`, or `tests/`, and
  all cross-backend `copy_workspace` tests pass under `writer-server/tests/`.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
