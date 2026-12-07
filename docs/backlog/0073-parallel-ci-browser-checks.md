---
title: Parallelize CI browser checks and cache build artifacts
description: Split the single 30-minute CI job into a core validation job and parallel browser matrix jobs with devcontainer and build caching to eliminate CI timeouts without reducing test coverage.
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
subsystems:
  - repository
  - webapp
estimated_reading_time: 4
---

## Story

As a contributor, I want CI to run the four Playwright browser device families
in parallel with cached container and build artifacts, so that pull requests
and pushes to `main` finish in well under ten minutes instead of hitting the
30-minute job timeout.

## Context

In [ci.yml](../../.github/workflows/ci.yml), a single `ubuntu-24.04` job runs
every phase of [tools/check](../../tools/check) inside the development
container with a 30-minute timeout. Recent runs on `main` take 29.5 minutes:
about 2.5 minutes to build and start the container, 3 minutes for `tools`,
`docs`, `service`, `proxy`, `evals`, and `webapp`, and 23.9 minutes (81% of
total wall time) for the `browser` phase alone.

[ADR 0009](../adrs/0009-browser-tests.md#revisit-triggers) defines a ten-minute
revisit trigger for this exact situation: when a full `tools/check` run in CI
regularly exceeds ten minutes, run the browser phase in its own CI job wired
into `CI result`, or shard it.

Because all four browser families (`chromium`, `webkit`, `ipad-portrait`, and
`ipad-landscape`) currently share one CI runner and one `writer-server`
process, [playwright.config.ts](../../webapp/playwright.config.ts) chains
`assistant-*`, `findings-*`, `reference-*`, `history-*`, `progress-*`,
`cleanup`, `persistence`, and `responsiveness` serially across projects. For
15.8 of the 23.9 browser minutes, one of the runner's two workers sits idle.
Running each browser family in its own CI job removes every cross-device serial
chain while keeping full coverage across every supported engine, viewport,
touch rule, and accessibility check.

## Scope

* Add non-interactive phase-selection support to
  [tools/check](../../tools/check) (while preserving zero-argument `tools/check`
  as the complete local validation gate that runs all phases in order) so CI
  can run the core phases (`tools`, `docs`, `service`, `proxy`, `evals`, and
  `webapp`) separately from the `browser` phase without duplicating check logic
  in workflow YAML.
* Update [playwright.config.ts](../../webapp/playwright.config.ts) so a single
  browser family (`chromium`, `webkit`, `ipad-portrait`, or `ipad-landscape`)
  can be executed cleanly via an environment filter or project group without
  pulling in sibling browser families through `dependencies`, while running
  `npm run e2e` with no filter still runs every project locally.
* Allow [e2e-service.js](../../webapp/scripts/e2e-service.js) to reuse a
  pre-built `writer-server` binary when supplied (or already compiled in
  `CARGO_TARGET_DIR`), so browser jobs do not recompile the Rust workspace from
  scratch.
* Refactor [ci.yml](../../.github/workflows/ci.yml) into parallel jobs while
  preserving all repository CI invariants (actions pinned to full commit SHAs
  with version comments, `permissions: contents: read`, no
  `pull_request_target`, no repository secrets):
  * A core `check` job running `tools`, `docs`, `service`, `proxy`, `evals`,
    and `webapp`, uploading the built `writer-server` binary (and `webapp/dist`
    if needed) as workflow artifacts for downstream browser jobs.
  * Parallel browser jobs covering `chromium` (including `persistence` and
    `responsiveness`, or with `persistence` and `responsiveness` in their own
    job if faster), `webkit`, `ipad-portrait`, and `ipad-landscape`, each
    running `npm run e2e:browsers` and its browser family's Playwright suite
    against its own isolated `writer-server`.
  * Wire every new job into `CI result`'s `needs` list so branch protection
    still requires only `CI result` while gating on every phase and every
    browser family.
* Add CI caching for the development container image (such as BuildKit
  GitHub Actions cache via `devcontainers/ci` `cacheFrom` and `cacheTo`) and
  for Cargo and npm caches where appropriate, ensuring clean fallback on cache
  misses and no credentials in image layers or caches.
* Amend [ADR 0009](../adrs/0009-browser-tests.md) to record the ten-minute
  trigger firing and the parallel CI job structure, and update
  [AGENTS.md](../../AGENTS.md), [webapp/AGENTS.md](../../webapp/AGENTS.md), and
  [README.md](../../README.md) with any new `tools/check` options or CI notes.
* Add unit tests in [tools/tests/](../../tools/tests/) covering any new
  `tools/check` CLI flags and error exit codes.

## Acceptance criteria

* [ ] Running `tools/check` with no arguments still executes all seven phases
  and exits `0` on pass, `1` on failure, and `2` on usage or missing
  prerequisites.
* [ ] Every browser test and `expectAccessible` check that previously ran in CI
  continues to execute across `chromium`, `webkit`, `ipad-portrait`,
  `ipad-landscape`, `persistence`, and `responsiveness` with zero coverage
  reduction.
* [ ] [ci.yml](../../.github/workflows/ci.yml) runs the browser device families
  in parallel jobs, pins every action to a full commit SHA with a version
  comment, keeps `permissions: contents: read`, uses no secrets or
  `pull_request_target`, and lists every job in `CI result`'s `needs` array.
* [ ] Browser jobs reuse the built `writer-server` binary and cached container
  layers rather than rebuilding the devcontainer and Rust workspace from
  scratch in every matrix job.
* [ ] A full CI run on a pull request finishes cleanly under 10 minutes on
  warm caches (well below the 30-minute timeout) and reports the exact measured
  wall time in the pull request description.
* [ ] [ADR 0009](../adrs/0009-browser-tests.md) and directly affected guides
  are updated to match the implemented workflow.
* [ ] `tools/check` exits `0`.

## Prerequisites

None.
