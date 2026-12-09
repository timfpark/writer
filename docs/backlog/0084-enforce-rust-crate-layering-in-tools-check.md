---
title: Enforce Rust four-kind crate layering in tools/check
description: Add a standard-library Python crate-graph verifier to tools/check that validates [package.metadata.writer].kind across every service/ workspace member, normal, dev, and build dependencies, target kinds, and ADR 0002 framework confinement with zero allowlists.
author: Tim Park
ms.date: 2026-12-09
ms.topic: reference
subsystems:
  - repository
  - service
estimated_reading_time: 3
---

## Story

As a maintainer of the Writer repository, I want `tools/check` to verify the
four-kind crate taxonomy automatically across every crate in `service/crates/`
with zero allowlists, so that no future change can introduce a forbidden
internal dependency, an unclassified crate, or a framework leak into lower
crates.

## Context

[ADR 0002](../adrs/0002-service-architecture.md) and
[service/AGENTS.md](../../service/AGENTS.md) require every crate under
`service/crates/` to belong to one of four kinds (`contract`, `kit`,
`implementation`, `binary`) enforced strictly across `[dependencies]` and
`[dev-dependencies]` with no exceptions or allowlists, and confine axum/Tower
to `writer-api` and `writer-server` and utoipa to `writer-api`.

Stories [80](./0080-split-storage-contract-and-extract-kit.md),
[81](./0081-split-agent-contracts-providers-and-monitors.md),
[82](./0082-decouple-api-and-extract-snapshots.md), and
[83](./0083-trim-writer-server-to-wiring-only.md) remediate every pre-existing
violation in the workspace and annotate every crate's `Cargo.toml` with
`[package.metadata.writer] kind = "..."`. Once those stories land, this story
enables strict automated enforcement in [tools/check](../../tools/check) with
zero allowlists and locks the invariant for all upcoming `service/` work (such
as [backlog 76](./0076-service-cloud-model-proxy-provider.md),
[backlog 50](./0050-threads-and-outline.md),
[backlog 52](./0052-session-recap.md), and
[backlog 53](./0053-writer-rules.md)).

## Scope

* Add `tools/check_service_crates.py` (planned, Python 3.9+ standard library
  only, matching [tools/check_docs.py](../../tools/check_docs.py) conventions:
  non-interactive, clear `path: message` diagnostics, exit `0` on pass, `1` on
  violation, `2` on usage or missing `cargo` prerequisite):
  * Inspect the workspace via
    `cargo metadata --no-deps --format-version 1 --manifest-path service/Cargo.toml`.
  * Verify every workspace member declares `[package.metadata.writer].kind` as
    one of `"contract"`, `"kit"`, `"implementation"`, or `"binary"`, with no
    allowlist, exemption list, or ignore flag.
  * Verify workspace hygiene: `publish` is `false` (empty publish list in
    Cargo metadata) and each crate's folder name under `service/crates/`
    matches its package name.
  * Verify target-kind consistency: `binary` crates declare at least one `bin`
    target and no `lib` target; `contract`, `kit`, and `implementation` crates
    declare a `lib` target and no `bin` target.
  * Verify the internal dependency matrix across ALL dependency kinds (`normal`
    (`kind: null`), `dev` (`kind: "dev"`), and `build` (`kind: "build"`)) for
    every internal edge, defined as any dependency whose real package `name`
    matches a workspace member or whose `path` resolves inside `service/crates/`
    (rejecting any `service/crates/` path dependency that does not resolve to a
    classified workspace member, so renamed `package = ...` aliases cannot
    bypass the check):
    * `kit`: no internal workspace dependencies.
    * `contract`: only `contract` or `kit`.
    * `implementation`: only `contract` or `kit` (never another
      `implementation` or a `binary`).
    * `binary`: only `implementation`, `contract`, or `kit` (never another
      `binary`).
  * Verify [ADR 0002](../adrs/0002-service-architecture.md) framework
    confinement across all dependency kinds by matching the real dependency
    package `name` (not `rename`): only `writer-api` and `writer-server` may
    depend on `axum`, `tower`, or `tower-http`, and only `writer-api` may
    depend on `utoipa` or `utoipa-axum`.
* Wire `python3 tools/check_service_crates.py` into `run_service_phase` in
  [tools/check](../../tools/check), update `tools/check --help`, and update
  [tools/tests/test_check.py](../../tools/tests/test_check.py) so gate tests
  cover the new step.
* Add comprehensive unit tests in `tools/tests/test_check_service_crates.py`
  (planned) feeding synthetic `cargo metadata` JSON payloads covering:
  * Valid four-kind workspaces passing with exit `0`.
  * Missing or unknown `[package.metadata.writer].kind`.
  * Forbidden internal edges for every invalid pair across `normal`, `dev`, and
    `build` dependencies (including `implementation -> implementation` in
    `[dev-dependencies]`, `kit -> contract`, `contract -> implementation`,
    `binary -> binary`, and renamed `package = ...` or path-resolved internal
    dependencies).
  * Target-kind mismatches (`binary` exposing a `lib`, `implementation`
    declaring a `bin`), `publish != false`, folder/package name mismatch, and
    forbidden `axum`/`tower`/`utoipa` dependencies (including renamed aliases)
    in lower crates.
* Update [ADR 0002](../adrs/0002-service-architecture.md),
  [service/AGENTS.md](../../service/AGENTS.md), and the root
  [AGENTS.md](../../AGENTS.md) tool list to document
  `[package.metadata.writer].kind`, `tools/check_service_crates.py`, and the
  final four-kind workspace crate table, removing the temporary legacy
  remediation caveat.

## Acceptance criteria

* [ ] Every crate in `service/crates/` declares `[package.metadata.writer].kind`
  and `python3 tools/check_service_crates.py` passes against the real workspace
  with zero allowlists or exceptions.
* [ ] `tools/check --phase service` runs `tools/check_service_crates.py` and
  fails with exit `1` and a clear diagnostic naming the offending crate,
  dependency kind, and rule on any violation.
* [ ] Unit tests in `tools/tests/test_check_service_crates.py` cover all valid
  and invalid dependency matrix combinations across `normal`, `dev`, and
  `build` dependencies, target-kind checks, and framework confinement checks.
* [ ] [ADR 0002](../adrs/0002-service-architecture.md),
  [service/AGENTS.md](../../service/AGENTS.md), and [AGENTS.md](../../AGENTS.md)
  document the enforced metadata schema and check script.
* [ ] `tools/check` exits 0.

## Prerequisites

* [Trim writer-server to wiring code only](./0083-trim-writer-server-to-wiring-only.md)
