---
title: Decouple writer-api, extract writer-snapshots, and relocate cross-implementation tests
description: Remove all implementation dependencies and storage-to-agent adapters from writer-api, extract SnapshotCoordinator into writer-snapshots, move cross-implementation router tests to writer-server/tests/, and add contract-fake unit tests in writer-api.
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
`[dev-dependencies]`, with no adapter glue or background snapshot orchestration,
so that the HTTP layer stays isolated from concrete storage, agent, and
provider implementations.

## Context

Auditing [writer-api](../../service/crates/writer-api/Cargo.toml) against
[ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md) identified four classes of
layering violations:

* [writer-api/src/lib.rs](../../service/crates/writer-api/src/lib.rs) depends
  on concrete `AgentCoordinator` (calling `AgentCoordinator::unconfigured()` in
  `router` and `agent.attach_chapter_context(...)` in
  `router_with_agent_and_snapshots`), and handlers reach into concrete
  `writer-agent` helpers (`split_document_blocks` in
  [documents.rs](../../service/crates/writer-api/src/documents.rs),
  `merge_book_artifacts` and `living_artifacts_for_chat` in
  [artifacts.rs](../../service/crates/writer-api/src/artifacts.rs), and
  `end_ab_trial_if_baseline_changed` plus `lock_settings` in
  [pair_writer.rs](../../service/crates/writer-api/src/pair_writer.rs) and
  [ab.rs](../../service/crates/writer-api/src/ab.rs)).
* `writer-api` hosts three storage-to-agent adapter structs (`AgentStoreAdapter`
  in [threads.rs](../../service/crates/writer-api/src/threads.rs),
  `FindingsStoreAdapter` in
  [reviews.rs](../../service/crates/writer-api/src/reviews.rs), and
  `StoreChapterArtifactsContext` in
  [artifacts.rs](../../service/crates/writer-api/src/artifacts.rs)).
* [commits.rs](../../service/crates/writer-api/src/commits.rs) defines
  `SnapshotCoordinator` (idle/max timer background loop and unconditional
  shutdown snapshot runner), mixing background task orchestration into the HTTP
  layer and forcing `writer-server` to import a background worker from
  `writer-api`.
* Ten of the twelve integration test files under
  [writer-api/tests/](../../service/crates/writer-api/tests/) (`health.rs`,
  `workspace.rs`, `activity.rs`, `commits.rs`, `progress.rs`, `pair_writer.rs`,
  `threads.rs`, `reviews.rs`, `artifacts.rs`, and `ab_trials.rs`) instantiate
  concrete `FilesystemStore`, `AgentCoordinator`, `ScriptedProvider`,
  `OllamaProvider`, `UnconfiguredProvider`, and `PromptRegistry`. Keeping those
  tests inside `writer-api` would require `implementation` crates in
  `writer-api`'s `[dev-dependencies]`, which the four-kind matrix forbids. Only
  [openapi.rs](../../service/crates/writer-api/tests/openapi.rs),
  [conventions.rs](../../service/crates/writer-api/tests/conventions.rs), and
  [src/tests.rs](../../service/crates/writer-api/src/tests.rs) are pure API
  contract and extractor tests.

## Scope

* Define a narrow `SnapshotTracker` trait (`record_mutation`,
  `record_commit_succeeded`, `last_error`) and `NoopSnapshotTracker` in
  `writer-storage` (`contract`), and extract `SnapshotCoordinator`
  (`run_background_loop`, `run_shutdown_snapshot`, `take_snapshot`) from
  [commits.rs](../../service/crates/writer-api/src/commits.rs) into a new
  `service/crates/writer-snapshots` (planned, `kind = "implementation"`) crate
  depending internally only on `writer-storage` and `writer-domain`.
* Decouple [writer-api](../../service/crates/writer-api/Cargo.toml) completely
  from `implementation` crates:
  * Depend internally only on `writer-domain`, `writer-storage`,
    `writer-agent-contract`, and `writer-kit` across both `[dependencies]` and
    `[dev-dependencies]`.
  * Accept `Arc<dyn WorkspaceStore>`, `Arc<dyn AgentStore>`, cohesive
    `writer-agent-contract` trait handles (`AgentServices`), and
    `Arc<dyn SnapshotTracker>` in `writer-api`'s router constructors.
  * Delete `AgentStoreAdapter`, `FindingsStoreAdapter`,
    `StoreChapterArtifactsContext`, `load_merged_book_artifacts`, and
    `agent.attach_chapter_context(...)` from `writer-api`, delegating document
    save acted-finding detection, merged living-artifact loading, and atomic
    settings/A/B updates to the cohesive `writer-agent-contract` traits.
* Relocate the ten cross-implementation router integration tests (`health.rs`,
  `workspace.rs`, `activity.rs`, `commits.rs`, `progress.rs`, `pair_writer.rs`,
  `threads.rs`, `reviews.rs`, `artifacts.rs`, and `ab_trials.rs`) from
  `writer-api/tests/` to `service/crates/writer-server/tests/` (the `binary`
  wiring crate, which is permitted to depend on `implementation` crates),
  preserving Tower-service execution without binding a socket and keeping zero
  prose in captured logs.
* Keep [openapi.rs](../../service/crates/writer-api/tests/openapi.rs),
  [conventions.rs](../../service/crates/writer-api/tests/conventions.rs), and
  [src/tests.rs](../../service/crates/writer-api/src/tests.rs) inside
  `writer-api`, and add focused unit tests in `writer-api` that exercise HTTP
  handlers, transport DTO mapping, SSE framing, and RFC 9457 `Problem` mapping
  against in-memory contract fakes of `WorkspaceStore`, `AgentStore`,
  `SnapshotTracker`, and the `writer-agent-contract` traits.
* Update [writer-server/src/main.rs](../../service/crates/writer-server/src/main.rs)
  to construct `SnapshotCoordinator` from `writer-snapshots` and pass
  `AgentServices` and `Arc<dyn SnapshotTracker>` into `writer-api`.
* Add `[package.metadata.writer] kind = "implementation"` to `writer-api` and
  `writer-snapshots`, confirm [service/openapi.json](../../service/openapi.json)
  is unchanged, and update [service/AGENTS.md](../../service/AGENTS.md) with
  the relocated integration test commands.

## Acceptance criteria

* [ ] `writer-api`'s `[dependencies]` and `[dev-dependencies]` reference only
  `contract` and `kit` workspace crates (`writer-domain`, `writer-storage`,
  `writer-agent-contract`, `writer-kit`), with zero references to
  `writer-storage-fs`, `writer-storage-sql`, `writer-agent`,
  `writer-provider-*`, `writer-host-monitor`, or `writer-snapshots`.
* [ ] `writer-api` contains no storage-to-agent adapter structs and no
  `SnapshotCoordinator` timer loop; `writer-snapshots` passes unit tests for
  idle, max-interval, error-recording, and shutdown snapshots.
* [ ] All ten relocated router integration test suites pass under
  `writer-server/tests/`, and `writer-api` passes its own contract-fake handler
  tests alongside `openapi.rs`, `conventions.rs`, and `src/tests.rs`.
* [ ] [service/openapi.json](../../service/openapi.json) remains byte-for-byte
  identical.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Split agent contracts, model providers, and host monitors from writer-agent](./0081-split-agent-contracts-providers-and-monitors.md)
