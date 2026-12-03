---
title: Isolate worktree dev container Git and builds
description: Make Git work inside worktree dev containers and isolate container Linux build and dependency outputs from host macOS bind mounts.
author: Tim Park
ms.date: 2026-11-29
ms.topic: reference
subsystems:
  - repository
estimated_reading_time: 2
---

## Story

As a contributor working across Git worktrees on a macOS host and inside the
Linux development container, I want Git metadata to resolve inside worktree
containers and container build and dependency directories to stay isolated from
host binaries, so that `tools/check`, `git`, `gh`, and `evals/` run reliably
without clobbering host toolchains or triggering full rebuilds.

## Context

`tools/create-worktree` and `tools/implement-story` configure
`worktree.useRelativePaths=true`, so each sibling worktree's `.git` file points
to `../writer/.git/worktrees/<name>`. When a worktree opens alone in the
development container, `../writer/.git` is not mounted. As a result, `git` and
`gh` fail inside the container, `tools/check_docs.py` falls back to `os.walk`
instead of `git ls-files --exclude-standard`, and
`evals/writer_evals/runner.py` records an empty `commit` string in evaluation
result summaries.

In addition, bind-mounting the repository root shares `webapp/node_modules/`,
`tools/node_modules/`, and `service/target/` between the host macOS environment
and the Linux container. Running `tools/check` inside the container runs
`npm ci` unconditionally in `webapp/` (overwriting macOS native binaries such
as `oxlint` and `rolldown` with Linux binaries, and risking host ACL failures)
and overwrites `service/target/debug/`, forcing full Rust rebuilds whenever
switching between host and container.

## Scope

* Support resolving parent `.git` metadata inside worktree development
  containers (for example through container mounts or worktree helper support)
  without breaking main-checkout dev containers or GitHub Actions CI where no
  sibling `../writer/.git` exists.
* Confirm `git status`, `gh`, `tools/check_docs.py` (via `git ls-files`), and
  `evals/writer_evals/runner.py` (`git_commit`) all work inside a worktree dev
  container.
* Isolate container `service/target/` and `webapp/node_modules/` (and
  `tools/node_modules/` where needed) from host bind mounts, for example using
  `CARGO_TARGET_DIR` and container-scoped volumes or platform-aware install
  stamps in `tools/check`.
* Avoid unconditional `npm ci` clobbering in `tools/check` when the installed
  `webapp/node_modules/` already matches the lockfile and current OS and CPU
  architecture, while keeping CI installs clean and reproducible.
* Update `README.md`, `AGENTS.md`, `webapp/AGENTS.md`, `service/AGENTS.md`,
  and `tools/tests/test_check.py` to match any changes to `tools/check` or
  `.devcontainer/devcontainer.json`.

## Acceptance criteria

* [ ] Opening a sibling worktree created by `tools/create-worktree` inside the
  development container lets `git status`, `git rev-parse HEAD`, and
  `tools/check_docs.py` succeed using Git directly (without falling back to
  `os.walk`), and `evals/writer_evals/runner.py` records a non-empty commit
  hash.
* [ ] Opening the main repository checkout in the development container and
  running GitHub Actions CI both continue to pass unchanged.
* [ ] Running `tools/check` inside the development container does not overwrite
  host macOS binaries in `webapp/node_modules/` or trigger a full host Rust
  rebuild in `service/target/`.
* [ ] Switching between host commands and container `tools/check` passes
  without manual `npm ci` or `cargo clean` cleanup.
* [ ] `tools/check` exits 0 in both a main-checkout container and a worktree
  container.

## Prerequisites

None.
