---
title: Backlog
description: Prioritized index of planned work for the Writer service and clients
author: Tim Park
ms.date: 2026-12-07
ms.topic: reference
keywords:
  - backlog
  - service
  - webapp
estimated_reading_time: 2
---

## Managing the backlog

Every subsystem shares one backlog of delivery stories and open decisions.

* Keep this index sparse. Give each work item one row with a short outcome
  and its prerequisite items. Put scope, rationale, context, and links to
  decisions in the work-item document, never in this file.
* Row order is delivery priority. Independent items can proceed in
  parallel. An item already under way starts its outcome with "In
  progress:". A blocked item starts it with "Blocked:" and sits below the
  ready work.
* Prioritize defects, missing results, and misleading behavior in delivered
  views, together with their prerequisites, before new capabilities.
* Item numbers are stable identities. Give a new item the next unused number.
* A work item's `subsystems` frontmatter lists the folders it changes or the
  decision it governs (`service`, `webapp`, `evals`, `proxy`, or `repository`
  for repository-wide tooling and process), and the Subsystems column repeats
  that list.
* When a work item is finished, delete its row and its document, update the
  prerequisites of the items that waited on it, and reorder the backlog.

## Backlog

| #  | Work item                                                                                                         | Subsystems                       | Outcome                                                                                          | Prerequisite   |
|----|-------------------------------------------------------------------------------------------------------------------|----------------------------------|--------------------------------------------------------------------------------------------------|----------------|
| 73 | [Parallelize CI browser checks and cache build artifacts](./0073-parallel-ci-browser-checks.md)                   | `repository`, `webapp`           | CI runs browser device families in parallel with cached builds, finishing well under 10 minutes. | None           |
| 74 | [Speed up browser test runtime and remove workspace bloat](./0074-faster-browser-test-runtime.md)                 | `webapp`, `service`              | Individual browser tests drop workspace bloat, artificial sleeps, and dev-server waterfalls.     | None           |
| 75 | [Isolate Playwright workers with per-worker services](./0075-isolated-worker-services-and-e2e-matrix.md)          | `webapp`, `repository`           | Each Playwright worker gets an isolated service, removing serial chains locally and in CI.       | 74             |
| 72 | [Show document and daily writing measures in the title bar](./0072-title-bar-word-count-and-active-time.md)       | `service`, `webapp`              | Writers see document words and lifetime time alongside today's workspace words and time.         | None           |
| 67 | [Add transcript inspection and reference-solution validation](./0067-eval-transcripts-and-reference-solutions.md) | `evals`                          | An inspect command renders local transcripts, and cases carry verified references.               | None           |
| 69 | [Add balanced negative and boundary cases for conversation and review](./0069-balanced-negative-eval-cases.md)    | `evals`                          | Conversation and review cases test restraint, missing facts, and non-contradictions.             | None           |
| 70 | [Add multi-turn and stateful service evals through ServiceRuntime](./0070-multi-turn-stateful-service-evals.md)   | `evals`, `service`               | Service evals test multi-turn threads, history budgets, handoffs, and edit state.                | None           |
| 68 | [Separate capability and regression suites with baseline diffing](./0068-capability-regression-eval-suites.md)    | `evals`                          | Saturated tasks move to a regression suite with diffing, and harder cases add headroom.          | None           |
| 63 | [Measure the remaining background agents](./0063-remaining-background-agent-evals.md)                             | `evals`                          | The remaining seven first-wave agents are measured on local models with a first prompt.          | None           |
| 50 | [Track open threads and keep a reverse outline](./0050-threads-and-outline.md)                                    | `service`, `webapp`, `evals`     | Writers see what each scene does and which setups have no payoff.                                | None           |
| 51 | [Review finished chapters](./0051-chapter-review.md)                                                              | `service`, `webapp`, `evals`     | Settled chapters get pacing, voice, and first-reader reviews from story notes and outline.       | 50             |
| 53 | [Check the writer's own rules](./0053-writer-rules.md)                                                            | `service`, `webapp`, `evals`     | Writers set style rules, and background review flags text that breaks them.                      | 63             |
| 52 | [Recap the last session when Writer opens](./0052-session-recap.md)                                               | `service`, `webapp`, `evals`     | Returning writers get workspace, folder, and document recaps with a suggested next step.         | 63             |
| 54 | [Turn background agents on and off across the workspace tree](./0054-agent-settings-tree.md)                      | `service`, `webapp`              | Writers turn agents on or off for folders and documents, inherited down the tree.                | 50, 51, 52, 53 |
| 59 | [Measure battery drain and host typing during review](./0059-battery-and-typing-check.md)                         | `evals`, `webapp`                | ADR 0010 records unplugged battery drain and host-browser typing during review.                  | None           |
| 58 | [Check technical nonfiction](./0058-nonfiction-agents.md)                                                         | `service`, `webapp`, `evals`     | Technical books get terminology, concept order, code, and cross-reference checks.                | 54             |
| 43 | [Measure cloud models for pair writing](./0043-cloud-model-evals.md)                                              | `evals`                          | Cheap and frontier cloud models are measured beside local ones for quality and price.            | None           |
| 40 | [Record the cloud model fallback ADR](./0040-cloud-model-fallback-adr.md)                                         | `service`, `webapp`              | An accepted ADR decides whether and where a cloud model backs up the local one.                  | 43             |
| 31 | [Show writing progress over time](./0031-writing-progress.md)                                                     | `service`, `webapp`              | Writers see words added and removed per document and folder over time.                           | None           |
| 42 | [Measure the pair writer in Spanish](./0042-spanish-pair-writing-evals.md)                                        | `evals`, `service`               | Spanish cases measure the local models, and the model ADR names Spanish models.                  | None           |

Items 73 through 75 sit at the top of the backlog to unblock CI, where the
single `tools/check` job now takes nearly 30 minutes (23.9 minutes in the
`browser` phase alone). Item 73 acts on
[ADR 0009](../adrs/0009-browser-tests.md#revisit-triggers)'s ten-minute
trigger by splitting browser device families into parallel CI jobs with
cached container and build artifacts. Item 74 speeds up individual Playwright
tests locally and in CI by fixing `navigator` workspace bloat before `history`
and `progress`, serving the built webapp bundle with `vite preview`, and
trimming artificial scripted and typing delays. Item 75 then isolates each
Playwright worker on its own `writer-server` instance to remove the remaining
intra-device serial chains and audits redundant cross-engine `axe-core` scans
against the new timings.

[ADR 0002](../adrs/0002-service-architecture.md),
[ADR 0003](../adrs/0003-webapp-architecture.md), and
[ADR 0004](../adrs/0004-api-conventions.md) record the service and webapp
architecture and the API conventions. The service foundation (item 6) and the
webapp foundation (item 7) built `service/` and `webapp/` on them, applying
the [Adding a subsystem](../adrs/0001-monorepo-structure.md#adding-a-subsystem)
checklist in ADR 0001.

Items 20 through 26 complete the first release, the writing workspace the
[README](../../README.md#product-direction) describes.
[ADR 0005](../adrs/0005-workspace-model.md) fixes its workspace model and API,
[ADR 0006](../adrs/0006-storage-architecture.md) the storage that persists
it, [ADR 0007](../adrs/0007-webapp-interface.md) the webapp's interface
foundation, and [ADR 0008](../adrs/0008-editor.md) the editor and the
Markdown it reads and writes.
Item 18, the workspace storage story, built the service's
[writer-domain](../../service/crates/writer-domain/) and
[writer-storage](../../service/crates/writer-storage/) crates, which keep the
workspace as directories and Markdown files, and item 19 served them
through the workspace API in [openapi.json](../../service/openapi.json).
Item 20 built the webapp's workspace shell on ADR 0007's foundation, and
item 21 added the browser tests that drive it, as
[ADR 0009](../adrs/0009-browser-tests.md) decides. Item 22 built the
keyboard-navigable navigator, and item 23 built the writing surface with
autosave, which together make the first usable release. Item 24 added drag
and drop with move commands in each row's menu, and item 25 filled the
assistant pane with a conversation answered by a stub, and item 33 fixed
what first use of the writing surface exposed: `Enter` now breaks a line
without a gap, and the markers of formatted text show at the caret. Item 26
completed it with the navigator's remaining shortcuts, `F6` between the
panes, a shortcut reference, and keyboard-only browser tests. Item 72 adds
document words and lifetime writing time alongside workspace-wide words
written and active writing time today in the top title bar, with a
15-second think-time allowance and daily word credit for typing and dictation
only.

The pair-writing agent follows the workspace. It answers the writer in the
assistant pane and runs background agents that review their text and keep
reference material current. Item 39 measured which local models served by
Ollama can do this on a high-end laptop, with no cloud model, and created the
top-level `evals/` subsystem;
[ADR 0010](../adrs/0010-pair-writing-models.md) records the models it chose
and the gaps it found, chiefly disconnects across passages.

[ADR 0011](../adrs/0011-background-agents-ux.md) (item 47) picks the
fifteen fiction-first background agents for Wave 1, their shapes, triggers,
always-on subtle passage underlines with density caps, the three-tab
assistant pane (`Findings`, `Reference` with full-width Expand, and
`Chat`), recursive session recaps at any tree depth, global Pause, and OS power-state
battery policy, deferring anachronisms and the nonfiction agents.

Item 46 added per-task prompt selection and prompt sweeps to `evals/`,
expanded the conversation tuning and holdout cases, removed offline blind
sheets in favor of LLM judging during offline sweeps, and amended
[ADR 0010](../adrs/0010-pair-writing-models.md) with the chosen
`conversation-grounded` prompt while keeping `gemma4:31b-mlx`.

[ADR 0012](../adrs/0012-pair-writing-experience.md) (item 38) designs the
writer's journeys around ADR 0011's agents and ADR 0010's models, tried in
the throwaway prototype: advice-only replies, chat threads that record what
each reply read, a reading of the open document up to about 19,000 words,
findings that follow edits, an amended pause trigger, quiet signals with
`F8` navigation, and latency, memory, battery, and typing targets from ADR
0010's measurements.

Item 60 built the `writer-agent` crate with a deterministic scripted pair
writer, provisional readiness and SSE chat endpoints under
`/api/v1/pair-writer`, and ADR 0012's in-memory `Chat` tab in the webapp,
tested end to end. Item 61 then added `service/prompts/` with ADR 0010's
`conversation-grounded` prompt and a direct Tokio `OllamaProvider` behind the
same endpoint, making local Ollama the default while keeping the scripted
provider for tests and demonstrations. Item 62 then built ADR 0011's
`Findings` tab, passage underlines, amended pause trigger, edit-versus-delete
lifecycle, `F8` navigation, Chat handoffs, and `Pause` against scripted
findings from a provisional review endpoint, so writers try the experience in
Writer itself before the agent's architecture is fixed.

Item 56 then tested whether checking continuity against story notes,
extracted chapter by chapter, closes the disconnect gap, amending
[ADR 0010](../adrs/0010-pair-writing-models.md#story-notes-and-continuity-chaining-2026-11-28)
with the measurements and the requirements they place on how agents chain
and keep living artifacts.
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) (item 10) keeps
the agent inside the Rust service in `writer-agent` with direct `reqwest`
providers on Tokio, GPU preemption, three-tier chaining, structural
quietness gates, dual-layer passage anchors, SSE findings and event streams,
`pmset`/sysfs OS power reporting, compile-time embedded prompts with an
optional `WRITER_PROMPTS_DIR` override, and service-level evaluation through
`evals/`. [ADR 0014](../adrs/0014-agent-conversations.md) (item 37) defines
the object-safe async `AgentStore` trait and conformance suite in
`writer-storage`, content-addressed SHA-256 text snapshots, plain atomic
`.writer/agent/` files and matching SQL tables, opaque cursor pagination,
bounded revived-thread diffs, separate `WhatItRead` and `AuditRecord`
schemas, copy/commit boundaries, export, and zero-prose privacy.
Item 12 then evolved `writer-agent` into `ModelProvider`, `AgentCoordinator`,
and `PromptRegistry` (with the 2,000-word over-limit reading reserve, bounded
500-word revived-thread diff, and `WRITER_PROMPTS_DIR`), added `AgentStore`
and `agent_conformance_tests!` on `.writer/agent/` with document-deletion
coordination, exposed ADR 0014's `threads` and `snapshots` API resources, and
added `ServiceRuntime` and passage cases in `evals/`. Item 34 moved the
webapp's `Chat` tab onto ADR 0014's persisted `threads`, `stream`, `read`,
`export`, and `snapshots` resources, added SHA-256 revival detection and
on-demand thread export, removed backlog 60's provisional
`POST /api/v1/pair-writer/replies` endpoint, and verified survival across
reloads and service restarts. Item 64 wired linked Git worktrees into the
development container, isolated container `CARGO_TARGET_DIR` and
`node_modules/` volumes from host bind mounts, and added platform-aware
lockfile stamps to `tools/check` so local runs avoid redundant `npm ci`
installs while CI stays clean.

Item 48 extended `evals/` with per-agent tasks, verbatim `changedParagraph`
scene payloads, reusable synthetic technical nonfiction controls, and an
agent-aware judge, measured all five pause-triggered background agents
(`Weak prose`, `Clarity`, `Open questions`, `Point of view and tense`, and
`Repetition`) across `gemma4:31b-mlx`, `muse-glimmer:30b-mlx`, and
`qwen3.8:27b-mlx`, and amended
[ADR 0010](../adrs/0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02)
and [ADR 0011](../adrs/0011-background-agents-ux.md) to confirm all five are
feasible with zero technical nonfiction false alarms and select
`gemma4:31b-mlx` for short-pause checks.

Item 35 then swept pause-agent prompts across `gemma4:31b-mlx` and
`muse-glimmer:30b-mlx`, amended
[ADR 0010](../adrs/0010-pair-writing-models.md#pause-agent-prompt-sweep-2026-12-03)
to confirm `gemma4:31b-mlx` with the single combined
`pause-combined-focused` pass (`6.8` s holdout / `8.3` s tune median, 0
false alarms, 100% verbatim anchoring), added ADR 0013 and ADR 0014's SSE
pause-review stream (`POST /api/v1/documents/{documentId}/reviews`),
persisted findings, dismissals, reviewed-passage hashes, audit records,
global Pause, OS power-state reporting (`/usr/bin/pmset` / sysfs),
structural quietness gates, density caps, edit-aware cancellation, chat
preemption, and `GET /api/v1/pair-writer/events`, and extended
`ServiceRuntime` in `evals/` to score all five agents against the live
service.

Item 36 moved the webapp onto ADR 0013 and ADR 0014's SSE pause-review and
workspace event streams, removed item 62's provisional review endpoint,
restored persisted findings by exact quote with persisted dismissals,
global Pause, snapshot source views, and resumable Chat handoffs, and wired
ADR 0011's battery cadence and low-battery auto-pause with `Resume anyway`.

Item 65 added multi-trial execution (`--trials`, `--seed-step`, and
`--seed-offsets`), per-trial raw output isolation, deterministic per-case
pass criteria (including zero-false-alarm `expectNone` checks), and `pass@k`,
`pass^k`, and dispersion reporting to `evals/`.

Item 66 replaced the monolithic judge prompts with fifteen isolated
per-dimension rubrics (`usefulness`, `grounding`, `restraint`, and
`coverage` where applicable) featuring 1 to 5 behavioral anchors and an
`unknown` escape hatch, extended `judge` and `report` to `continuity` runs,
per-dimension scores, `unknown` counts, and cross-family multi-judge
agreement, added lightweight local blind spot-check calibration
(`calibrate export` / `calibrate score`), and recorded the first dual-judge
calibration pass in
[ADR 0010](../adrs/0010-pair-writing-models.md#per-dimension-judge-calibration-2026-12-03).

Item 49 delivered chapter-settled story notes, the timeline,
and continuity checks in the service and webapp (building on item 56's
measurements and adding timeline evals inline). Item 55 added
the multi-prompt catalog (`conversation-grounded`, `conversation-concise`,
`conversation-sharp`, and `WRITER_PROMPTS_DIR` discovery), runtime per-mode
prompt selection, opt-in blind Chat A/B trials varying model, prompt, or both
with host-memory enforcement and single-reply history commits, zero-prose
`AgentStore` statistics, winner adoption, and `evals/` `report` export.
Item 71 extended that A/B engine to short-pause and chapter-settled background
reviews with blind side-by-side finding sets, and added durable zero-prose
implicit finding act/dismiss and conversation suggestion keep/edit/discard
counters across `AgentStore`, the webapp summary, and `evals/` `report`
exports.

Items 67 through 70 then continue strengthening the `evals/` harness before
scaling up to the remaining seven first-wave agents: item 67 adds local
transcript inspection and verified reference solutions while cleaning noisy
LLM-drafted cases, item 69 adds balanced negative and boundary cases across
conversation, review, and continuity, item 68 separates saturated regression
suites with baseline diffing from harder capability cases, and item 70 adds
isolated multi-turn and stateful service-level evals through
`ServiceRuntime`.

Item 63 then measures the remaining seven first-wave agents ahead of the
stories that build them, and items 50 to 53 add those agents on that
plumbing, each tuning its own prompts: open threads and a reverse outline,
chapter reviews, the writer's own rules, and a session recap. Item 54 then
lets writers turn each agent on or off for a folder or document, inherited
down the tree.

Item 57 added runtime per-mode model settings backed by Ollama `/api/tags`,
ADR 0010 measured memory and speed badges, host memory warnings, persisted
`AgentSettings` across reloads and service restarts, and `/api/show` cache
invalidation through `GET` and `PUT /api/v1/pair-writer/models`.

Follow-on tuning and nonfiction coverage come after the first wave is in
place. Item 59 runs the unplugged battery and host-browser typing check ADR
0010 left open without blocking background review delivery, and item 58 adds
the nonfiction agents a technical book needs.

Cloud models follow only after writers have used the local pair writer. They
are hosted in Azure AI Foundry and reached only through a host-loopback
proxy that holds the credentials and caps spending.
[ADR 0016](../adrs/0016-cloud-model-proxy.md) (item 44) chooses LiteLLM
Proxy in a `proxy/` subsystem while keeping local Ollama direct; item 45
created [proxy/](../../proxy/README.md), added the `proxy` validation phase
and `ProxyRuntime` in `evals/`, and deployed six OpenAI and DeepSeek models
in Azure AI Foundry (`gpt-6-luna`, `gpt-5.4-nano`, `DeepSeek-V4.1-Flash`,
`DeepSeek-V3.2`, `DeepSeek-V4-Pro`, and `gpt-5.5`) that item 63 can use as a
frontier ceiling. Item 43 measures inexpensive and
frontier cloud models on the prompts the service ships, and item 40 decides,
from those measurements and the gaps writers felt, whether a cloud model
should stand in where local models fall short, and how writers consent before
their text leaves the machine.

Change control, the later release the
[README](../../README.md#product-direction) promises, follows.
[ADR 0015](../adrs/0015-change-control.md) (item 27) fixes one shared history
format across every backend. Item 28 built
[writer-storage-sql](../../service/crates/writer-storage-sql/) with the SQLite
backend (`SqliteStore`, SQLx 0.9 `sqlite-bundled`, WAL mode with
`synchronous = FULL`, forward-only `migrations/sqlite/0001_initial.sql`, and
committed `migrations/sqlite-schema.sql`), added `WorkspaceStore::import_workspace`
and `copy_workspace`, wired `WRITER_STORAGE=filesystem|sqlite`, and delivered
the `writer-server copy` command (`--workspace-only` for manuscript-only
export). Item 29 then added content-addressed commit history, stripped-Markdown
UAX #29 word counting and Myers word-diff sparse stats in `writer-domain`,
`.writer/history/` (with stat-keyed hash cache and two-phase roll-forward
restore) in `FilesystemStore`, forward-only `0002_history.sql` in `SqliteStore`,
golden RFC 8785 hash conformance tests, history copy and verification across
backends, `WRITER_SNAPSHOT_*` automatic snapshot timers and shutdown snapshots
in `writer-server`, and the `/api/v1/commits` contract endpoints. Item 30 then
added the webapp's lazy-loaded History view (`Mod+Shift+H` and the header
toggle with uncommitted and snapshot-error indicators), explicit commits with
messages, cursor-paginated commit browsing with collapsed automatic snapshots
and document-scope filtering, read-only commit trees and document inspection,
line-and-word document comparison between commits or against the working state,
and confirmed single-document, deleted-item, and whole-workspace restore with
pre-restore flushing, non-undoable reloads, and ADR 0005 conflict recovery.
Next, progress views measure what changed over time (31).

Writing in Spanish follows. Item 41 stored each document's language in the
workspace, added a picker, and marked the writing surface so spellcheck and
hyphenation follow it. Item 42 then measures the local models on Spanish
cases with the `evals/` harness, scored by a fluent reader, so the pair
writer answers Spanish documents on a model chosen for them. Translating
Writer's own interface is not yet planned.
