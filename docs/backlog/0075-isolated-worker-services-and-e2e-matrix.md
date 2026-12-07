---
title: Isolate Playwright workers with per-worker services
description: Give each Playwright worker its own writer-server process and data directory to remove intra-device serial test chains, and evaluate redundant axe-core scans across projects using post-optimization timings.
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
subsystems:
  - webapp
  - repository
estimated_reading_time: 4
---

## Story

As a contributor, I want Playwright workers to run against isolated per-worker
`writer-server` instances instead of sharing one global workspace, so that
local `tools/check` runs and CI runners saturate all available workers without
flaky cross-test interference or unnecessary serial dependency chains.

## Context

Even after parallelizing CI jobs across browser families (item 73) and trimming
per-test overhead (item 74), all projects inside a single Playwright invocation
still share one `writer-server` process and one `WRITER_DATA_DIR` on port 8898
([ADR 0009](../adrs/0009-browser-tests.md#servers-and-data)). That shared state
forces [playwright.config.ts](../../webapp/playwright.config.ts) to serialize
`assistant`, `findings`, `reference`, `navigator`, `history`, and `progress`
with `fullyParallel: false` and long `dependencies` chains so tests do not
collide on the single-stream `AgentCoordinator`, global Pause toggle, live
tree drags, or workspace restores.

[ADR 0009](../adrs/0009-browser-tests.md#revisit-triggers) anticipates this
evolution: when tests need isolated workspaces, start a service per worker,
each on its own port and data folder.

In addition, [expectAccessible](../../webapp/e2e/fixtures.ts) runs full-page
`axe-core` WCAG 2.2 AA scans twice (light and dark theme) at 80 call sites
across four projects, totaling roughly 574 full-DOM scans per full run. Once
items 73 and 74 have landed, profiling the remaining wall time will show
whether per-worker isolation alone achieves the target feedback loop or whether
narrowing duplicate cross-engine `axe-core` scans is also warranted.

## Scope

* Introduce a worker-scoped Playwright fixture (using `testInfo.parallelIndex`
  or `workerIndex`) that starts an isolated `writer-server` instance on a
  worker-specific loopback port with its own temporary `WRITER_DATA_DIR`, and
  routes browser API requests for that worker to its dedicated service (through
  per-worker proxy routing or per-worker preview servers) while preserving the
  same-origin guard in [fixtures.ts](../../webapp/e2e/fixtures.ts) and
  external-file helpers in [outside.js](../../webapp/e2e/outside.js).
* Keep cleanup deterministic on worker teardown so no temporary data folders or
  orphan `writer-server` processes remain after normal exit or failure.
* Remove the intra-device serial `dependencies` chains and
  `fullyParallel: false` restrictions in
  [playwright.config.ts](../../webapp/playwright.config.ts) that existed solely
  to protect shared `writer-server` state, while keeping `persistence` (which
  restarts its own worker service cleanly) isolated from sibling tests and
  keeping `responsiveness` running alone at the end so
  [ADR 0008](../adrs/0008-editor.md) timing measurements run on an idle
  machine.
* Re-evaluate `workers` in
  [environment.js](../../webapp/e2e/environment.js) now that workers no longer
  contend on a single write-locked service, keeping memory usage within the
  container's `--shm-size=1g` and runner limits.
* Measure the remaining per-project and per-call `expectAccessible` cost after
  per-worker isolation:
  * Keep full WCAG 2.2 AA coverage in both light and dark themes across desktop
    docked and narrow overlaid layouts.
  * If `axe-core` scans remain the dominant bottleneck, propose and apply a
    documented deduplication rule (such as avoiding identical repeated scans of
    unchanged states or scoping redundant theme/engine combinations) and record
    the exact trade-off in
    [ADR 0009](../adrs/0009-browser-tests.md#accessibility-checks).
* Update [ADR 0009](../adrs/0009-browser-tests.md) and
  [webapp/AGENTS.md](../../webapp/AGENTS.md) to document per-worker service
  isolation and updated port/data-directory conventions.

## Acceptance criteria

* [ ] Each Playwright worker runs against its own `writer-server` process and
  temporary data directory, with [outside.js](../../webapp/e2e/outside.js)
  targeting the active worker's data directory and process cleanly.
* [ ] The same-origin guard in [fixtures.ts](../../webapp/e2e/fixtures.ts)
  continues to block and fail any request outside the webapp's origin.
* [ ] `assistant`, `findings`, `reference`, `navigator`, `history`, and
  `progress` specs run in parallel across workers without cross-test state
  leaks, while `responsiveness` still runs alone after all other projects
  finish.
* [ ] No temporary `writer-e2e-*` directories or `writer-server` processes
  remain after a passing or failing Playwright run.
* [ ] Measured local `npm run e2e` wall time inside the development container
  improves substantially over item 74's baseline, and any change to
  `expectAccessible` scope is explicitly justified with timings and recorded in
  [ADR 0009](../adrs/0009-browser-tests.md).
* [ ] `tools/check` exits `0`.

## Prerequisites

* [Speed up browser test runtime and remove workspace bloat](./0074-faster-browser-test-runtime.md)
