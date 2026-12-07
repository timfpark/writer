---
title: Speed up browser test runtime and remove workspace bloat
description: Clean up navigator items before history and progress, serve the built webapp bundle via vite preview, and trim unnecessary scripted and typing delays so individual Playwright tests run much faster locally and in CI.
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
subsystems:
  - webapp
  - service
estimated_reading_time: 4
---

## Story

As a contributor, I want individual Playwright browser tests to finish in a few
seconds rather than 15 to 27 seconds each, so that both local `tools/check`
runs and CI browser jobs give fast feedback without sacrificing coverage.

## Context

Profiling a full `npm run e2e` run shows that individual tests spend much of
their time on avoidable overhead rather than testing real application behavior:

* Workspace bloat across `navigator`, `history`, and `progress`:
  [navigator.spec.ts](../../webapp/e2e/navigator.spec.ts) sets
  `cleanupAfterTest: false` so sibling workers do not remove rows mid-drag, and
  [cleanup.setup.ts](../../webapp/e2e/cleanup.setup.ts) does not run until
  after `progress-ipad-landscape` in
  [playwright.config.ts](../../webapp/playwright.config.ts). The shared tree
  grows across all 28 navigator runs, degrading average navigator test time
  from 9.0 seconds in `chromium` to 20.0 seconds in `ipad-landscape`, and
  forcing `history.spec.ts` (averaging 15.4 seconds and up to 26.8 seconds) to
  commit, diff, and restore roughly 80 leftover navigator items.
* Artificial real-time sleeps in the scripted backend and specs:
  [e2e-service.js](../../webapp/scripts/e2e-service.js) defaults to
  `WRITER_SCRIPTED_FIRST_TOKEN_MS=120`, `WRITER_SCRIPTED_TOKENS_PER_SEC=60`,
  and `WRITER_SCRIPTED_REVIEW_MS=120`, adding seconds of token-dripping delay
  to every chat and review turn. Meanwhile
  [AC_PAUSE_WINDOW_MS](../../service/crates/writer-agent/src/power.rs) is fixed
  at 2,600 ms, so [findings.spec.ts](../../webapp/e2e/findings.spec.ts) tests
  that trigger three or four pause reviews spend 8 to 11 seconds waiting on the
  clock. Similarly, [writing.spec.ts](../../webapp/e2e/writing.spec.ts) types
  with `{ delay: 60 }` ms per character across all 44 test runs.
* Unbundled dev-server waterfalls:
  [playwright.config.ts](../../webapp/playwright.config.ts) starts
  `npm run dev -- --port 5198 --mode e2e`, transforming and serving unbundled
  ESM modules on every `page.goto()` and `page.reload()`, even though
  [tools/check](../../tools/check) has already built `webapp/dist/` in the
  preceding `webapp` phase.

## Scope

* Clean up navigator items promptly: run workspace cleanup after each
  `navigator-*` project (and before `history-*` and `progress-*`) so neither
  subsequent navigator runs nor `history` and `progress` tests accumulate
  dozens of leftover items in the tree and commit snapshots.
* Serve the built production bundle during browser tests using `vite preview`
  (configuring `preview.proxy` in [vite.config.ts](../../webapp/vite.config.ts)
  for `/api/` to `WRITER_SERVICE_PORT` and ensuring `webapp/dist/` is built
  before `npm run e2e` if missing or stale when invoked directly outside
  `tools/check`). Amend
  [ADR 0009](../adrs/0009-browser-tests.md#servers-and-data) and
  [webapp/AGENTS.md](../../webapp/AGENTS.md) to reflect serving the built
  bundle.
* Reduce unnecessary scripted backend latency in
  [e2e-service.js](../../webapp/scripts/e2e-service.js) (following the fast
  defaults used in
  [smoke.rs](../../service/crates/writer-server/tests/smoke.rs), such as small
  first-token and review delays and fast token delivery), while keeping a
  targeted slower delay only where a test explicitly verifies mid-stream
  cancellation, stop controls, or concurrent streaming behavior.
* Add a scripted-only environment override in `writer-server` / `writer-agent`
  (such as `WRITER_SCRIPTED_PAUSE_WINDOW_MS`, honored only when
  `WRITER_PAIR_WRITER=scripted` and rejected or ignored in real Ollama mode)
  so [findings.spec.ts](../../webapp/e2e/findings.spec.ts) can run pause
  reviews with a short real timer (for example 250 ms to 400 ms) while at least
  one dedicated test still verifies the real 2,600 ms AC and 12,000 ms battery
  pause-window values from
  [power.rs](../../service/crates/writer-agent/src/power.rs).
* Audit per-keystroke sleeps (`{ delay: 60 }` in
  [writing.spec.ts](../../webapp/e2e/writing.spec.ts) and fixed
  `waitForTimeout` calls across [e2e/](../../webapp/e2e/)), replacing
  arbitrary sleeps with event-driven waits or minimal delays wherever typing
  cadence or debounce behavior is not the behavior under test, without
  introducing flakiness on WebKit or iPad touch emulation.
* Verify that [responsiveness.spec.ts](../../webapp/e2e/responsiveness.spec.ts)
  continues to measure the shipped production bundle and meets all
  [ADR 0008](../adrs/0008-editor.md) timing targets.

## Acceptance criteria

* [ ] `history.spec.ts`, `progress.spec.ts`, and later `navigator-*` projects
  no longer inherit leftover workspace items from prior `navigator-*` runs.
* [ ] Browser tests serve the built `webapp/dist/` bundle over loopback with
  the `/api/` proxy intact, and standalone `npm run e2e` builds or validates
  `dist/` cleanly without manual steps.
* [ ] Scripted e2e chat replies and background reviews run without multi-second
  artificial throttling except in tests explicitly exercising mid-stream stop,
  preemption, or retry behavior; real production defaults for Ollama and power
  policy remain unchanged (2,600 ms AC, 12,000 ms battery).
* [ ] Total sum of browser test durations across `npm run e2e` drops by at
  least 35% compared to the pre-change baseline, measured on the same machine
  or CI runner, with zero removed behavioral assertions or skipped
  accessibility checks.
* [ ] [ADR 0009](../adrs/0009-browser-tests.md) and
  [webapp/AGENTS.md](../../webapp/AGENTS.md) are updated for the `vite preview`
  server and scripted e2e overrides.
* [ ] `tools/check` exits `0`.

## Prerequisites

None.
