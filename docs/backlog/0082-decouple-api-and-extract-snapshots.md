---
title: Decouple writer-api, extract writer-snapshots, and add contract-fake API tests
description: Remove the remaining writer-agent implementation dependency from writer-api, extract SnapshotCoordinator into writer-snapshots, and add contract-fake unit tests for HTTP handlers, DTO mapping, SSE framing, and Problem responses in writer-api.
author: Tim Park
ms.date: 2026-12-09
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 3
---

## Story

As a maintainer of the Writer Rust service, I want `writer-api` to depend only
on `contract` and `kit` crates across both `[dependencies]` and
`[dev-dependencies]`, with no concrete coordinator dependency or background
snapshot orchestration, so that the HTTP layer stays isolated from concrete
storage, agent, snapshot, and provider implementations.

## Context

After [backlog 80](./0080-split-storage-contract-and-extract-kit.md) relocates
`writer-api`'s ten cross-implementation router integration tests to
`writer-server/tests/` and
[backlog 81](./0081-split-agent-contracts-providers-and-monitors.md) splits
`writer-agent-contract` and deletes the storage-to-agent adapter structs, two
layering violations remain in
[writer-api](../../service/crates/writer-api/Cargo.toml):

* [writer-api/src/lib.rs](../../service/crates/writer-api/src/lib.rs) still
  depends on concrete `AgentCoordinator` (calling
  `AgentCoordinator::unconfigured()` in `router`), and handlers reach into
  concrete `writer-agent` helpers (`split_document_blocks` in
  [documents.rs](../../service/crates/writer-api/src/documents.rs),
  `merge_book_artifacts` and `living_artifacts_for_chat` in
  [artifacts.rs](../../service/crates/writer-api/src/artifacts.rs), and
  `end_ab_trial_if_baseline_changed` plus `lock_settings` in
  [pair_writer.rs](../../service/crates/writer-api/src/pair_writer.rs) and
  [ab.rs](../../service/crates/writer-api/src/ab.rs)).
* [commits.rs](../../service/crates/writer-api/src/commits.rs) defines
  `SnapshotCoordinator` (idle/max timer background loop and unconditional
  shutdown snapshot runner), mixing background task orchestration into the HTTP
  layer and forcing `writer-server` to import a background worker from
  `writer-api`.

## Scope

* Define a narrow `SnapshotTracker` trait (`record_mutation`,
  `record_commit_succeeded`, `last_error`) and a trivial null-object
  `NoopSnapshotTracker` in `writer-storage` (`contract`), and extract
  `SnapshotCoordinator` (`run_background_loop`, `run_shutdown_snapshot`,
  `take_snapshot`) from [commits.rs](../../service/crates/writer-api/src/commits.rs)
  into a new `service/crates/writer-snapshots` (planned,
  `kind = "implementation"`) crate depending internally only on
  `writer-storage` and `writer-domain` (unit-tested against `writer-storage`'s
  `test-support` fakes in `[dev-dependencies]`). `NoopSnapshotTracker` carries
  no timers or I/O and lives in `writer-storage` solely so `writer-api` and
  unit tests avoid depending on `writer-snapshots`.
* Decouple [writer-api](../../service/crates/writer-api/Cargo.toml) completely
  from `implementation` crates:
  * Depend internally only on `writer-domain`, `writer-storage` (enabling its
    `test-support` feature in `[dev-dependencies]` only),
    `writer-agent-contract`, and `writer-kit` across both `[dependencies]` and
    `[dev-dependencies]`.
  * Accept `Arc<dyn WorkspaceStore>`, `Arc<dyn AgentStore>`, cohesive
    `writer-agent-contract` trait handles (`AgentServices`), and
    `Arc<dyn SnapshotTracker>` in `writer-api`'s router constructors.
  * Delete `load_merged_book_artifacts` and all direct calls to
    `writer-agent` helpers from `writer-api`, delegating document save
    acted-finding detection, merged living-artifact loading, and atomic
    settings/A/B updates to the cohesive `writer-agent-contract` traits.
* Keep [openapi.rs](../../service/crates/writer-api/tests/openapi.rs),
  [conventions.rs](../../service/crates/writer-api/tests/conventions.rs), and
  [src/tests.rs](../../service/crates/writer-api/src/tests.rs) inside
  `writer-api`, and add focused unit tests in `writer-api` that exercise HTTP
  handlers, transport DTO mapping, SSE framing, and RFC 9457 `Problem` mapping
  against `writer-storage`'s `test-support` fakes, `NoopSnapshotTracker` or a
  fake `SnapshotTracker`, and `writer-agent-contract` fakes and stubs.
* Update [writer-server/src/main.rs](../../service/crates/writer-server/src/main.rs)
  and the relocated integration tests under `writer-server/tests/` to construct
  `SnapshotCoordinator` from `writer-snapshots` and pass `AgentServices` and
  `Arc<dyn SnapshotTracker>` into `writer-api`.
* Add `[package.metadata.writer] kind = "implementation"` to `writer-api` and
  `writer-snapshots`, confirm [service/openapi.json](../../service/openapi.json)
  is unchanged, and update [service/AGENTS.md](../../service/AGENTS.md).

## Acceptance criteria

* [ ] `writer-api`'s `[dependencies]` and `[dev-dependencies]` reference only
  `contract` and `kit` workspace crates (`writer-domain`, `writer-storage`,
  `writer-agent-contract`, `writer-kit`), with zero references to
  `writer-storage-fs`, `writer-storage-sql`, `writer-agent`,
  `writer-provider-*`, `writer-host-monitor`, or `writer-snapshots`.
* [ ] `writer-api` contains no `SnapshotCoordinator` timer loop;
  `writer-snapshots` passes unit tests for idle, max-interval, error-recording,
  and shutdown snapshots using `writer-storage`'s `test-support` fakes.
* [ ] `writer-api` passes its contract-fake handler, DTO, SSE, and `Problem`
  mapping tests alongside `openapi.rs`, `conventions.rs`, and `src/tests.rs`,
  and all ten relocated router integration test suites stay green under
  `writer-server/tests/`.
* [ ] [service/openapi.json](../../service/openapi.json) remains byte-for-byte
  identical.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Split agent contracts, model providers, and host monitors from writer-agent](./0081-split-agent-contracts-providers-and-monitors.md)
