---
title: Extract writer-kit, split writer-storage-fs, and relocate router integration tests
description: Create writer-kit for shared SHA-256 digests, make writer-storage a pure contract crate with conformance suites and test-support fakes, extract FilesystemStore into writer-storage-fs, and relocate cross-implementation storage and router tests to writer-server/tests/.
author: Tim Park
ms.date: 2026-12-09
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 4
---

## Story

As a maintainer of the Writer Rust service, I want `writer-storage` to hold
only storage contracts, shared digest and canonical-history helpers,
conformance suites, and feature-gated test fakes while `FilesystemStore` lives
in a separate implementation crate and cross-implementation integration tests
live in `writer-server/tests/`, so that `writer-storage-sql`, `writer-api`, and
`writer-agent` depend on storage contracts rather than on the filesystem
backend in normal or dev dependencies.

## Context

[ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md) adopt the four-kind crate taxonomy
(`contract`, `kit`, `implementation`, `binary`) strictly across both
`[dependencies]` and `[dev-dependencies]` and forbid adding new violations or
expanding existing ones.

The workspace audit identified five storage, shared-helper, and test-boundary
violations in the existing crates:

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
* Ten of the twelve integration test files under
  [writer-api/tests/](../../service/crates/writer-api/tests/) (`health.rs`,
  `workspace.rs`, `activity.rs`, `commits.rs`, `progress.rs`, `pair_writer.rs`,
  `threads.rs`, `reviews.rs`, `artifacts.rs`, and `ab_trials.rs`) are
  standalone external integration tests that instantiate `FilesystemStore`
  (alongside `AgentCoordinator` and concrete providers). Relocating them to
  `writer-server/tests/` in this story avoids adding temporary forbidden
  `[dev-dependencies]` edges from `writer-api` to `writer-storage-fs` here or
  to the split provider and monitor crates in
  [backlog 81](./0081-split-agent-contracts-providers-and-monitors.md).
* Pure 64-character SHA-256 hex formatting is hand-written across eight
  modules ([revision.rs](../../service/crates/writer-storage/src/revision.rs),
  [history.rs](../../service/crates/writer-storage/src/history.rs),
  [agent.rs](../../service/crates/writer-storage/src/filesystem/agent.rs),
  [serde_dto.rs](../../service/crates/writer-storage-sql/src/serde_dto.rs),
  [review.rs](../../service/crates/writer-agent/src/review.rs),
  [coordinator.rs](../../service/crates/writer-agent/src/coordinator.rs),
  [artifacts.rs](../../service/crates/writer-agent/src/artifacts.rs), and
  [prompt.rs](../../service/crates/writer-agent/src/prompt.rs)), the persisted
  quote hash helper is duplicated between `filesystem/agent.rs` and
  `serde_dto.rs`, and `writer-api` imports `writer_agent::review::sha256_hex`
  across implementation boundaries in
  [artifacts.rs](../../service/crates/writer-api/src/artifacts.rs),
  [reviews.rs](../../service/crates/writer-api/src/reviews.rs), and
  [tests/reviews.rs](../../service/crates/writer-api/tests/reviews.rs).
* [writer-domain](../../service/crates/writer-domain/Cargo.toml) already has
  zero internal workspace dependencies and belongs in the `contract` kind,
  needing only explicit metadata classification. Downstream crates
  (`writer-agent`, `writer-snapshots`, and `writer-api`) also need reusable
  in-memory contract fakes for `WorkspaceStore` and `AgentStore` (~63 methods
  combined) so their unit tests never depend on `writer-storage-fs` in
  `[dev-dependencies]`.

This is the first story in the five-story crate-layering remediation sequence
(`0080` through `0084`):

* `writer-kit` (`kit`, planned): shared pure helpers with zero internal
  dependencies (`sha256_hex`, `sha256_hex_prefixed`).
* `writer-domain` (`contract`): domain types, limits, error enums, `Tree`
  invariants, and stripped-Markdown prose counting and diffing.
* `writer-storage` (`contract`): `WorkspaceStore`, `AgentStore`, `StoreError`,
  shared revision/snapshot/quote/history digests and RFC 8785 JCS codecs,
  `copy_workspace`, feature-gated `conformance` and `agent_conformance` suites,
  and feature-gated `test-support` in-memory contract fakes.
* `writer-storage-fs` (`implementation`, planned): `FilesystemStore`,
  `OpenError`, atomic `.writer/` persistence, fault tests, and `tests/kill.rs`.
* `writer-storage-sql` (`implementation`): `SqliteStore`, SQLite migrations,
  schema snapshot test, and SQLite-only conformance tests.

## Scope

* Create `service/crates/writer-kit` (planned, `kind = "kit"`, no internal
  workspace dependencies) exposing `sha256_hex` and `sha256_hex_prefixed`, and
  replace every hand-written 64-character SHA-256 hex formatting loop across
  `writer-storage`, `writer-storage-fs`, `writer-storage-sql`, `writer-agent`
  (including `artifacts.rs` and `prompt.rs`), and `writer-api` (`artifacts.rs`,
  `reviews.rs`) with `writer-kit` or `writer-storage` helpers.
* Narrow [writer-storage](../../service/crates/writer-storage/Cargo.toml) into
  a pure `contract` crate:
  * Keep `WorkspaceStore`, `AgentStore`, `StoreFuture`, `Created`,
    `StoreError` (exposing `StoreError::io` publicly alongside
    `StoreError::database`), `revision.rs`, `history.rs`, `copy.rs`, and the
    `conformance` and `agent_conformance` modules behind the `conformance`
    feature.
  * Expose `quote_sha256_of` from `writer-storage` (backed by
    `writer_kit::sha256_hex`) alongside `revision_of`, `snapshot_id_of`, and
    `artifact_entry_id_of` so both storage backends and callers share the
    persisted quote-hash invariant.
  * Add a feature-gated `test-support` module (compiled under
    `#[cfg(any(test, feature = "test-support"))]`, enabled only from downstream
    `[dev-dependencies]`, adding no non-contract crate dependencies) providing
    lightweight in-memory contract fakes (`FakeWorkspaceStore`,
    `FakeAgentStore`) with state seeding, fault injection, and call/hook seams
    for downstream unit tests in `writer-agent`, `writer-snapshots`, and
    `writer-api`. These feature-gated fakes live in the contract crate solely
    to keep downstream `[dev-dependencies]` free of implementation crates and
    are intentionally lightweight test doubles rather than a third full
    persistence backend.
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
* Relocate the ten cross-implementation router integration test files
  (`health.rs`, `workspace.rs`, `activity.rs`, `commits.rs`, `progress.rs`,
  `pair_writer.rs`, `threads.rs`, `reviews.rs`, `artifacts.rs`, and
  `ab_trials.rs`) from [writer-api/tests/](../../service/crates/writer-api/tests/)
  to `service/crates/writer-server/tests/` (leaving
  [openapi.rs](../../service/crates/writer-api/tests/openapi.rs),
  [conventions.rs](../../service/crates/writer-api/tests/conventions.rs), and
  [src/tests.rs](../../service/crates/writer-api/src/tests.rs) in `writer-api`),
  preserving Tower-service execution without binding a socket and zero prose in
  captured logs, and update [writer-server](../../service/crates/writer-server/Cargo.toml)
  to import `FilesystemStore` from `writer-storage-fs`. This ensures
  `writer-api` never gains a `writer-storage-fs` dev-dependency.
* Add `[package.metadata.writer] kind = "..."` to `writer-kit` (`kit`),
  `writer-domain` (`contract`), `writer-storage` (`contract`),
  `writer-storage-fs` (`implementation`), and `writer-storage-sql`
  (`implementation`), and update [service/AGENTS.md](../../service/AGENTS.md)
  with the new crates and relocated test commands.

## Acceptance criteria

* [ ] `writer-kit` exists as a `kit` crate with zero internal workspace
  dependencies, `writer-storage` exposes `quote_sha256_of` backed by
  `writer-kit`, and no hand-written 64-character SHA-256 hex formatting loops
  (such as `{byte:02x}` loops over a `Sha256` digest) remain anywhere under
  `service/crates/`.
* [ ] `writer-storage` contains no `FilesystemStore` code or filesystem-only
  dependencies, depends internally only on `writer-domain` and `writer-kit`,
  and provides feature-gated `test-support` in-memory fakes for
  `WorkspaceStore` and `AgentStore` verified by unit tests.
* [ ] `writer-storage-fs` passes the full `WorkspaceStore` and `AgentStore`
  conformance suites, fault tests, and `tests/kill.rs`, depending internally
  only on `writer-storage`, `writer-domain`, and `writer-kit`.
* [ ] `writer-storage-sql` and `writer-api` have zero references to
  `writer-storage-fs` or `FilesystemStore` in `[dependencies]`,
  `[dev-dependencies]`, or `tests/`; all cross-backend `copy_workspace` tests
  and all ten relocated router integration test suites pass under
  `writer-server/tests/`.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
