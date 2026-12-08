---
title: Audit Rust crates for four-kind layering remediations
description: Audit service/ crates against the four-kind crate taxonomy (contract, kit, implementation, binary) across normal and dev dependencies, design automated tools/check enforcement, and create remediation stories in the backlog.
author: Tim Park
ms.date: 2026-12-08
ms.topic: reference
subsystems:
  - service
  - repository
estimated_reading_time: 3
---

## Story

As a maintainer of the Writer Rust service, I want an audit of every crate in
`service/crates/` against the four-kind crate taxonomy (`contract`, `kit`,
`implementation`, `binary`) across both `[dependencies]` and
`[dev-dependencies]`, together with concrete backlog stories for every required
remediation and automated enforcement in `tools/check`, so the workspace
converges on clean boundaries with no exceptions or allowlists for new code.

## Context

[ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md) adopt the four-kind crate model:

* `contract` crates hold types, traits, error enums, and domain invariants,
  and may depend only on other `contract` and `kit` crates.
* `kit` crates hold shared pure helpers with no internal dependencies.
* `implementation` crates hold concrete behavior and may depend only on
  `contract` and `kit` crates, never on other `implementation` crates.
* `binary` crates contain wiring code only and are the only crates allowed to
  depend on `implementation` crates.

The rule applies strictly to both `[dependencies]` and `[dev-dependencies]`,
and new code receives no exceptions or allowlists.

The six existing crates in [service/Cargo.toml](../../service/Cargo.toml)
predate this rule and already contain structural violations:

* [writer-storage](../../service/crates/writer-storage/Cargo.toml) mixes
  storage contracts (`WorkspaceStore`, `AgentStore`, `StoreError`), shared
  helpers and conformance suites, and the `FilesystemStore` implementation. As
  a result, [writer-storage-sql](../../service/crates/writer-storage-sql/Cargo.toml)
  and [writer-api](../../service/crates/writer-api/Cargo.toml) both depend on
  an implementation crate containing `FilesystemStore`.
* [writer-agent](../../service/crates/writer-agent/Cargo.toml) mixes provider,
  monitor, and repository contracts with concrete implementations
  (`AgentCoordinator`, `OllamaProvider`, `ScriptedProvider`, `OsPowerMonitor`,
  `OsMemoryMonitor`, `PromptRegistry`), while `writer-api` depends directly on
  concrete `AgentCoordinator`.
* [writer-api](../../service/crates/writer-api/src/lib.rs) hosts storage-to-agent
  adapters (`AgentStoreAdapter`, `FindingsStoreAdapter`,
  `StoreChapterArtifactsContext`) and background snapshot orchestration
  (`SnapshotCoordinator`), and its integration tests under
  [writer-api/tests/](../../service/crates/writer-api/tests/) instantiate
  `FilesystemStore`, `AgentCoordinator`, and `ScriptedProvider` directly in
  `[dev-dependencies]`.
* [writer-server](../../service/crates/writer-server/src/main.rs) mixes wiring
  with CLI parsing, environment resolution, and `copy` partial-destination
  cleanup logic.

Upcoming `service` stories such as
[backlog 76](./0076-service-cloud-model-proxy-provider.md) will add new model
providers and background agents, so auditing the workspace and sequencing the
remediation stories now avoids building new features on top of legacy coupling.

## Scope

* Audit every crate under `service/crates/` (`writer-domain`,
  `writer-storage`, `writer-storage-sql`, `writer-agent`, `writer-api`, and
  `writer-server`):
  * Inspect every internal edge in `[dependencies]` and `[dev-dependencies]`,
    public exports, trait boundaries, conformance suites, adapter glue, and
    non-wiring logic in `writer-server`.
  * Inventory every violation of the four-kind rules in
    [service/AGENTS.md](../../service/AGENTS.md) and
    [ADR 0002](../adrs/0002-service-architecture.md).
* Define the target crate map across `contract`, `kit`, `implementation`, and
  `binary` crates, explicitly covering:
  * Separating storage contracts and conformance suites from the filesystem
    backend so `writer-storage-sql` and `writer-api` never depend on
    `FilesystemStore` in normal or dev dependencies.
  * Separating provider, monitor, and coordinator contracts from concrete
    implementations (`OllamaProvider`, `ScriptedProvider`, `AgentCoordinator`,
    and planned `ProxyProvider`), designing cohesive contract traits rather
    than one monolithic trait.
  * Eliminating storage-to-agent adapter glue from `writer-api` once agent
    implementations can depend directly on the storage contract, and placing
    `SnapshotCoordinator` in the appropriate implementation or contract
    boundary.
  * Relocating cross-implementation router integration tests out of
    `writer-api/tests/` into a wiring or integration test target so
    `writer-api` obeys the rule strictly in `[dev-dependencies]` and runs its
    own tests against contract fakes.
  * Classifying `writer-domain` (and whether any pure helpers should be a
    `kit` crate) and trimming `writer-server` down to wiring code only.
* Design the automated crate-graph check to add to
  [tools/check](../../tools/check) (for example, explicit crate kind metadata
  in each `Cargo.toml` verified via `cargo metadata --no-deps` across both
  normal and dev dependencies, failing on any forbidden edge or unclassified
  crate with no allowlists).
* Create concrete, scoped remediation stories in
  [docs/backlog/README.md](./README.md) with clear acceptance criteria and
  prerequisites, including the automated `tools/check` enforcement story and
  thoughtful sequencing relative to
  [backlog 76](./0076-service-cloud-model-proxy-provider.md) and other planned
  `service` stories.

## Acceptance criteria

* [ ] All six crates in `service/crates/` are audited across `[dependencies]`,
  `[dev-dependencies]`, and responsibilities, with every violation of the
  four-kind taxonomy accounted for.
* [ ] Concrete remediation stories covering crate splits, adapter and binary
  wiring cleanup, strict `[dev-dependencies]` test relocation, and automated
  `tools/check` crate-graph enforcement are created in
  [docs/backlog/README.md](./README.md) with acceptance criteria and
  dependencies.
* [ ] Any sequencing prerequisites with upcoming `service` backlog stories
  (such as [backlog 76](./0076-service-cloud-model-proxy-provider.md)) are
  recorded cleanly in [docs/backlog/README.md](./README.md) and the affected
  stories.
* [ ] `tools/check` exits 0.

## Prerequisites

None.
