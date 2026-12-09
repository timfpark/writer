---
title: Trim writer-server to wiring code only
description: Extract CLI parsing, environment resolution, and platform data-dir logic from writer-server into writer-config, move backend-specific copy existence and cleanup helpers to each storage backend, and leave writer-server as pure wiring.
author: Tim Park
ms.date: 2026-12-09
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 3
---

## Story

As a maintainer of the Writer Rust service, I want `writer-server` to contain
only composition and lifecycle wiring code, so that CLI parsing, environment
validation, platform path resolution, and storage-backend cleanup live in
unit-testable library crates rather than inside the binary entry point.

## Context

Under [ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md), `binary` crates are the only
crates allowed to depend on `implementation` crates and must contain wiring
code only (configuration invocation, component composition, and server or
command lifecycle).

Auditing [writer-server/src/main.rs](../../service/crates/writer-server/src/main.rs)
(over 1,000 lines) identified three blocks of non-wiring logic embedded in the
binary:

* CLI argument parsing and help formatting (`parse_copy_args`, `CopyArgs`,
  `ParsedCopyCli`, `print_usage`, `print_copy_usage`, and top-level subcommand
  dispatch).
* Environment variable parsing, validation, and platform data-directory
  resolution (`port_from_env`, `data_dir_from_env`, `default_data_dir`,
  `platform_data_dir`, `storage_from_env`, `optional_u64_env`,
  `optional_u32_env`, `optional_positive_u32_env`, `ollama_host_from_env`,
  `model_from_env`, `scripted_mode_from_env`, `scripted_power_from_env`,
  `scripted_models_from_env`, `prompts_from_env`, `ollama_memory_monitor`, and
  `agent_from_env`), together with unit tests inside `main.rs`.
* Backend-specific source-existence checks and partial-destination cleanup
  (`cleanup_created_destination`), which hardcode `writer-storage-fs`'s
  `workspace/` layout and `writer-storage-sql`'s `writer.db`, `-wal`, `-shm`,
  and `.lock` files inside the binary crate.

Extracting configuration and CLI parsing into a focused `writer-config`
(`implementation`, planned) crate and moving backend-specific cleanup onto each
storage implementation also prepares a clean, testable place for upcoming
environment variables such as `WRITER_PROXY_URL` and `WRITER_PROXY_API_KEY` in
[backlog 76](./0076-service-cloud-model-proxy-provider.md).

## Scope

* Create `service/crates/writer-config` (planned, `kind = "implementation"`),
  depending internally only on `contract` and `kit` crates (never on storage or
  provider `implementation` crates):
  * Move CLI argument parsing (`serve`, `copy`, `--help`, usage text,
    `CopyCommandConfig`) and environment variable parsing and validation
    (`ServerConfig`, `StorageBackendKind`, `PairWriterConfig`,
    `OllamaSettings`, `ScriptedSettings`, `ScriptedModeSetting`,
    `SnapshotTimingConfig`, and `platform_data_dir`) out of
    `writer-server/src/main.rs` into `writer-config`. Because `OllamaConfig`,
    `ScriptedConfig`, and `ScriptedMode` live in `writer-provider-ollama` and
    `writer-provider-scripted` (`implementation` crates), `writer-config` must
    define its own mirror settings types using only `contract`, `kit`, and
    standard-library types rather than importing provider crates.
  * Accept a lookup closure or slice for environment and argv parsing so every
    validation error, default, and platform data-dir rule is unit-tested in
    `writer-config` without mutating process environment or spawning binaries.
* Move backend-specific `copy` source-existence checks and partial-destination
  cleanup out of `writer-server/src/main.rs` onto the storage implementations
  that own their on-disk layout:
  * Add destination existence and partial-destination cleanup helpers to
    `FilesystemStore` (in `writer-storage-fs`) for `workspace/`.
  * Add destination existence and partial-destination cleanup helpers to
    `SqliteStore` (in `writer-storage-sql`) for `writer.db`, `-wal`, `-shm`,
    and `.lock`.
* Trim [writer-server/src/main.rs](../../service/crates/writer-server/src/main.rs)
  down to pure wiring:
  * Initialize tracing, parse CLI and environment configuration via
    `writer-config`, map `writer-config`'s mirror settings structs onto
    concrete storage, provider (`OllamaConfig`, `ScriptedConfig`,
    `ScriptedMode`), monitor, coordinator, snapshot, and API constructors, run
    `copy_workspace` or bind `127.0.0.1:$WRITER_PORT` and serve
    `writer_api::router(...)`, and coordinate graceful shutdown (signal
    handling, drain deadline, shutdown snapshot, and `store.close()`).
  * Keep [writer-server/tests/smoke.rs](../../service/crates/writer-server/tests/smoke.rs)
    and the cross-implementation integration tests under `writer-server/tests/`
    green without changing CLI flags, exit codes, environment variables, or
    zero-prose logging behavior.
* Add `[package.metadata.writer] kind = "binary"` to `writer-server` and
  `kind = "implementation"` to `writer-config`, and update
  [service/AGENTS.md](../../service/AGENTS.md).

## Acceptance criteria

* [ ] `writer-config` parses and validates CLI arguments, environment
  variables, and platform data directories into its own mirror settings types
  with unit tests covering defaults, malformed values, and OS path rules,
  depending internally only on `contract` and `kit` crates (zero
  `writer-provider-*` or `writer-storage-*` dependencies).
* [ ] `writer-server/src/main.rs` contains no hardcoded `workspace/` or SQLite
  `-wal`/`-shm`/`.lock` file cleanup logic, no hand-rolled CLI parser, and no
  env parsing helpers; it performs only composition and lifecycle wiring.
* [ ] `writer-server`'s CLI flags, exit codes (`0`, `1`, `2`), environment
  variables, graceful shutdown, and `copy` failure cleanup preserve existing
  behavior as verified by `writer-server/tests/smoke.rs`.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Decouple writer-api, extract writer-snapshots, and add contract-fake API tests](./0082-decouple-api-and-extract-snapshots.md)
