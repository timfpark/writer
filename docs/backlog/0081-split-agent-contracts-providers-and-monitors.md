---
title: Split agent contracts, model providers, and host monitors from writer-agent
description: Extract writer-agent-contract with cohesive coordinator traits, move OllamaProvider, ScriptedProvider, and OS host monitors into dedicated implementation crates, and wire writer-agent directly to writer-storage contracts.
author: Tim Park
ms.date: 2026-12-09
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 4
---

## Story

As a maintainer of the Writer Rust service, I want model provider, host
monitor, and cohesive coordinator contracts separated from concrete provider,
monitor, and coordinator implementations, so that `writer-api` depends only on
agent contracts, `writer-agent` uses `writer-storage` directly without adapter
glue, and upcoming providers like `ProxyProvider` slot in cleanly alongside
Ollama and scripted providers.

## Context

Under [ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md), every `implementation` crate may
depend only on `contract` and `kit` crates. Auditing
[writer-agent](../../service/crates/writer-agent/Cargo.toml) surfaced four
structural violations:

* [writer-agent/src/lib.rs](../../service/crates/writer-agent/src/lib.rs) mixes
  contracts (`ModelProvider`, `PowerMonitor`, `HostMemoryMonitor`,
  `AgentFuture`, status/model/prompt/review/A/B DTOs) with multiple concrete
  implementations (`AgentCoordinator`, `OllamaProvider`, `ScriptedProvider`,
  `OsPowerMonitor`, `OsMemoryMonitor`, and `PromptRegistry`).
* There is no contract trait boundary in front of `AgentCoordinator`:
  [writer-api](../../service/crates/writer-api/src/lib.rs) embeds concrete
  `Arc<AgentCoordinator>` in router state and reaches directly into ~40 public
  methods plus internal helpers (`split_document_blocks`,
  `merge_book_artifacts`, `living_artifacts_for_chat`,
  `end_ab_trial_if_baseline_changed`, and `lock_settings`).
* [coordinator.rs](../../service/crates/writer-agent/src/coordinator.rs)
  defines three redundant repository ports (`ConversationRepository`,
  `FindingsRepository`, `ChapterArtifactsContext`) and `RepositoryError` only
  because `writer-storage` previously bundled `FilesystemStore`. That forced
  `writer-api` to host three adapter structs and triplicate `expire_ab_trial`
  logic.
* `coordinator.rs` reaches into concrete provider modules directly: it imports
  `crate::ollama::model_matches` and hardcodes `scripted_review_delay()`,
  `scripted_review_for_variant`, `scripted_extract_story_notes`,
  `scripted_extract_timeline`, and `scripted_check_continuity_for_variant`
  instead of calling `ModelProvider::complete_structured`.

Once [backlog 80](./0080-split-storage-contract-and-extract-kit.md) makes
`writer-storage` a pure `contract` crate, `writer-agent` (`implementation`) can
depend directly on `writer-storage` (`contract`) and separate into clean
crates:

* `writer-agent-contract` (`contract`, planned): `ModelProvider`,
  `PowerMonitor`, `HostMemoryMonitor`, `UnconfiguredProvider`,
  `FixedPowerMonitor`, `FixedMemoryMonitor`, shared agent DTOs/error enums,
  pure `model_matches`, and cohesive coordinator service traits.
* `writer-agent` (`implementation`): `AgentCoordinator`, 19,000-word reading
  assembly, revival diff, quietness gates, review parsing and anchoring,
  living-artifact merging, A/B trial orchestration, and `PromptRegistry`,
  depending internally only on `writer-agent-contract`, `writer-storage`,
  `writer-domain`, and `writer-kit`.
* `writer-provider-ollama` (`implementation`, planned): `OllamaProvider`,
  `OllamaConfig`, `normalize_ollama_host`, and `ollama_host_is_loopback` over
  `reqwest`.
* `writer-provider-scripted` (`implementation`, planned): `ScriptedProvider`,
  `ScriptedConfig`, `ScriptedMode`, and deterministic scripted chat, review,
  story-notes, timeline, and continuity generators implementing
  `ModelProvider`.
* `writer-host-monitor` (`implementation`, planned): `OsPowerMonitor`
  (`pmset`/sysfs) and `OsMemoryMonitor` (`sysctl`/`/proc/meminfo`).

## Scope

* Create `service/crates/writer-agent-contract` (planned, `kind = "contract"`,
  depending internally only on `writer-domain` and `writer-kit`):
  * Move `ModelProvider`, `PowerMonitor`, `HostMemoryMonitor`, `AgentFuture`,
    `UnconfiguredProvider`, `FixedPowerMonitor`, `FixedMemoryMonitor`,
    `model_matches`, and shared provider, power, model, prompt, review, and A/B
    contract types and error enums from `writer-agent`.
  * Design cohesive coordinator contract traits rather than one monolithic
    trait, grouped by concern:
    * `PairWriterRuntime`: readiness status, power status, pause state, model
      and prompt catalog reads and atomic persisted updates, workspace SSE
      event stream, scripted-mode flag, and lifecycle shutdown.
    * `ConversationEngine`: starting persisted thread turns, stopping active
      streams, cancelling streams on thread delete, and thread-activity
      notifications.
    * `ReviewEngine`: starting pause reviews, cancelling document reviews,
      handling document save (including passive acted-finding detection), move,
      and settlement notifications, and reading merged book living artifacts.
    * `AbTrialService`: A/B trial snapshots, configuring and ending trials, and
      reading, resolving, or cancelling pending chat and review comparisons.
  * Provide a lightweight `AgentServices` bundle (holding `Arc<dyn ...>` for
    each cohesive trait) plus a trivial `UnconfiguredAgentServices` (or default
    stub) so callers and unit tests can supply only the traits they exercise.
    `UnconfiguredProvider`, `FixedPowerMonitor`, `FixedMemoryMonitor`, and
    `UnconfiguredAgentServices` are intentionally trivial null-object and fixed
    stubs placed in the contract crate solely so downstream crates and unit
    tests avoid depending on implementation crates; they carry no I/O,
    networking, or business logic and do not set precedent for placing concrete
    behavior in a contract crate.
* Extract `service/crates/writer-provider-ollama` (planned,
  `kind = "implementation"`) containing `OllamaProvider`, `OllamaConfig`,
  `normalize_ollama_host`, and `ollama_host_is_loopback`, depending internally
  only on `writer-agent-contract` and `writer-domain`.
* Extract `service/crates/writer-provider-scripted` (planned,
  `kind = "implementation"`) containing `ScriptedProvider`, `ScriptedConfig`,
  `ScriptedMode`, and the deterministic scripted review, story-notes, timeline,
  and continuity generators, depending internally only on
  `writer-agent-contract`, `writer-domain`, and `writer-kit`:
  * Implement `ModelProvider::complete_structured` directly in
    `ScriptedProvider` (returning schema-conformant JSON for pause review,
    story notes, timeline, and continuity) so `AgentCoordinator` drops all
    hardcoded `scripted_*` branches and `scripted_review_delay()` hacks.
* Extract `service/crates/writer-host-monitor` (planned,
  `kind = "implementation"`) containing `OsPowerMonitor` and `OsMemoryMonitor`,
  removing `tokio`'s `process` feature and OS sysfs/procfs reads from
  `writer-agent`.
* Refactor [writer-agent](../../service/crates/writer-agent/Cargo.toml)
  (`kind = "implementation"`):
  * Remove `reqwest` and concrete provider/monitor modules; depend internally
    only on `writer-agent-contract`, `writer-storage`, `writer-domain`, and
    `writer-kit`.
  * Inject `Arc<dyn WorkspaceStore>` and `Arc<dyn AgentStore>` directly into
    `AgentCoordinator` at construction, replacing `ConversationRepository`,
    `FindingsRepository`, `ChapterArtifactsContext`, and `RepositoryError`.
  * Migrate `writer-agent`'s coordinator unit tests (currently built on
    `MemoryRepo`, `GatedFindingsRepo`, `SeededFindingsRepo`, and
    `HashCaptureRepo`) onto `writer-storage`'s feature-gated `test-support`
    in-memory contract fakes (enabled in `writer-agent`'s `[dev-dependencies]`
    only) so all coordinator tests keep passing with zero implementation
    `[dev-dependencies]`.
  * Implement `PairWriterRuntime`, `ConversationEngine`, `ReviewEngine`, and
    `AbTrialService` on `AgentCoordinator`, consolidating the three duplicated
    `expire_ab_trial` implementations, passive acted-finding detection on
    document save (`split_document_blocks`), merged book-artifact loading
    (`load_merged_book_artifacts`), and atomic settings + A/B baseline-change
    updates (removing public `lock_settings()`).
* Delete the now-obsolete storage-to-agent adapter structs
  (`AgentStoreAdapter` in [threads.rs](../../service/crates/writer-api/src/threads.rs),
  `FindingsStoreAdapter` in [reviews.rs](../../service/crates/writer-api/src/reviews.rs),
  `StoreChapterArtifactsContext` in
  [artifacts.rs](../../service/crates/writer-api/src/artifacts.rs)) and
  `agent.attach_chapter_context(...)` from `writer-api`, and update
  `writer-server` and its relocated integration tests under
  `writer-server/tests/` to wire the new provider and monitor crates. Because
  [backlog 80](./0080-split-storage-contract-and-extract-kit.md) already
  relocated `writer-api`'s cross-implementation integration tests to
  `writer-server/tests/`, `writer-api` gains zero new implementation
  dependencies or dev-dependencies here (keeping only its pre-existing
  `writer-agent` dependency plus legal `writer-agent-contract` imports until
  [backlog 82](./0082-decouple-api-and-extract-snapshots.md) removes it).
* Add `[package.metadata.writer] kind` metadata to `writer-agent-contract`,
  `writer-agent`, `writer-provider-ollama`, `writer-provider-scripted`, and
  `writer-host-monitor`, and update [service/AGENTS.md](../../service/AGENTS.md).

## Acceptance criteria

* [ ] `writer-agent-contract` defines `ModelProvider`, `PowerMonitor`,
  `HostMemoryMonitor`, and cohesive coordinator traits (`PairWriterRuntime`,
  `ConversationEngine`, `ReviewEngine`, `AbTrialService`), depending internally
  only on `writer-domain` and `writer-kit`.
* [ ] `writer-provider-ollama`, `writer-provider-scripted`, and
  `writer-host-monitor` compile and pass unit tests as standalone
  `implementation` crates depending internally only on `contract` and `kit`
  crates.
* [ ] `writer-agent` has zero `reqwest`, concrete provider, or OS monitor code,
  has no `ConversationRepository`, `FindingsRepository`, or
  `ChapterArtifactsContext` traits, accesses `WorkspaceStore` and `AgentStore`
  directly via `writer-storage`, and runs its coordinator unit tests against
  `writer-storage`'s `test-support` fakes with zero implementation
  `[dev-dependencies]`.
* [ ] `AgentStoreAdapter`, `FindingsStoreAdapter`,
  `StoreChapterArtifactsContext`, and `attach_chapter_context` are deleted from
  `writer-api`, and `writer-api` gains zero new implementation dependencies or
  dev-dependencies.
* [ ] `AgentCoordinator` has no hardcoded `scripted_*` review or artifact
  branches; scripted structured completions flow through
  `ModelProvider::complete_structured`.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Extract writer-kit, split writer-storage-fs, and relocate router integration tests](./0080-split-storage-contract-and-extract-kit.md)
