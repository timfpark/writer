---
title: "ADR 0017: Cloud model fallback"
description: Adds an explicit, opt-in cloud model fallback routed through ADR 0016's host-loopback proxy to Azure AI Foundry while preserving local Ollama as the default, defines writer consent, revocation, provider data terms, cost and latency targets, and amends ADRs 0004, 0012, 0013, and 0014
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
status: Accepted
subsystems:
  - service
  - webapp
keywords:
  - adr
  - cloud models
  - fallback
  - consent
  - privacy
  - cost
  - azure ai foundry
  - pair writing
estimated_reading_time: 16
---

## Status

Accepted on 2026-12-10.

This record decides whether and where Writer falls back to cloud models after
delivery of the local pair writer (backlogs 60 through 62, 12, 34 through 36,
49, 55, and 57) and item 43's six-model Azure AI Foundry comparison in
[evals/cloud-models.md](../../evals/cloud-models.md). On 2026-12-10 the
maintainer waived item 43's offline blind-score criterion in favor of in-app
local-vs-cloud blind A/B trials on writers' own prose
([backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md)), so this
decision weighs deterministic metrics, cross-family LLM judges, and ADR 0010's
recorded local hardware and latency shortfalls without offline human blind
scores (leaving real-prose writer comparisons to backlog 78's in-app A/B
trials).

This record amends:

* [ADR 0004](./0004-api-conventions.md): adds `consentRequired` (HTTP `403`)
  and `budgetExceeded` (HTTP `429`) to `ProblemCode`.
* [ADR 0012](./0012-pair-writing-experience.md): refines the local-only
  promise to local-first by default with explicit opt-in cloud fallback, adds
  writer consent and revocation, adds cloud locality and SKU disclosure in the
  assistant pane and `What it read`, adds cloud latency targets, and adds
  proxy-offline, auth-failure, and spending-cap recovery states.
* [ADR 0013](./0013-pair-writing-agent-architecture.md): adds `ProxyProvider`
  in a dedicated `writer-provider-proxy` crate alongside direct
  `OllamaProvider`, routes local and cloud models side by side per mode,
  decouples cloud calls from local GPU permits, local battery duty-cycle
  budgets, and local RAM warnings, enforces server-side fail-closed consent,
  scopes `X-Writer-Run-Id`, and reports Ollama and proxy readiness
  independently.
* [ADR 0014](./0014-agent-conversations.md): extends `AgentSettings` with
  versioned cloud consent state and extends `WhatItRead` and `AuditRecord`
  additively with provider locality, provider name, SKU data boundary, and
  reported USD cost metadata.

Local Ollama models under [ADR 0010](./0010-pair-writing-models.md) remain
Writer's default for every mode. Nothing in this record adds cloud
credentials to `service/`, `webapp/`, or `.devcontainer/`.

## Decision summary

* Add explicit, opt-in cloud model fallback through
  [ADR 0016](./0016-cloud-model-proxy.md)'s host-loopback LiteLLM proxy
  (`WRITER_PROXY_URL`) to Azure AI Foundry. Local Ollama models stay the
  default for every mode, and Writer never falls back to a cloud model
  silently when Ollama is slow, missing, or stopped.
* Recommend `foundry-gpt-6-luna` (OpenAI, `DataZoneStandard`, `$0.11`/`$0.55`
  per 1M tokens; `$0.11` to `$0.19`/month) as the default inexpensive cloud
  choice and `foundry-gpt-5.5` (OpenAI, `DataZoneStandard`, `$5.50`/`$33.00`
  per 1M tokens; `$5.84` to `$10.35`/month) as the frontier ceiling. Allow
  selecting any alias exposed by [proxy/config.yaml](../../proxy/config.yaml),
  including `GlobalStandard` deployments such as `foundry-deepseek-v4.1-flash`,
  while explicitly displaying each alias's provider, tier, SKU data boundary
  (`DataZoneStandard` US Azure data zone vs. `GlobalStandard` any Azure
  region), per-1M pricing, and whether it is recommended on Writer's shared
  prompts.
* Permit consented writers to choose a local Ollama model or a cloud alias
  independently for each of the three modes (`Conversation`, `Short-pause
  review`, and `Chapter review`) as well as blind local-vs-cloud A/B trials
  ([backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md)). Guide
  writers toward cloud primarily for `Chapter review` (long-manuscript
  continuity), long-manuscript `Conversation`, `Short-pause review` when
  higher `Open questions` recall matters, and machines below ADR 0010's 32 GB
  or 16 GB local hardware tiers. Writers on machines below 16 GB can opt into
  cloud models across all three modes without running Ollama at all, while
  keeping offline local writing unaffected.
* Default workspace cloud consent to `granted = false`. Before any text can
  leave the machine, present a clear opt-in consent dialog naming what text is
  sent, the local proxy and Azure AI Foundry destination, provider terms (no
  training on submitted text; default 30-day Azure AI Foundry abuse-monitoring
  log retention until Modified Content Filtering opt-out is approved on the
  subscription; `DataZoneStandard` vs. `GlobalStandard` data boundaries),
  spending caps, and how to withdraw consent. Enforce consent server-side in
  `AgentCoordinator` so any cloud call without active consent fails closed
  with HTTP `403` (`consentRequired`) and zero outbound proxy traffic.
* Make revocation one action in Model settings (`Withdraw cloud consent`): it
  persists `granted = false` with `revokedAt`, immediately cancels in-flight
  cloud streams and background jobs, stops active cloud A/B trials, and
  reverts every cloud-selected mode back to its local Ollama default.
* Hold cloud usage to concrete targets: `<= $1.00`/writer-month on
  `foundry-gpt-6-luna` and `<= $15.00`/writer-month on frontier
  `foundry-gpt-5.5` under steady or hybrid use; median first token `<= 6 s` on
  both short and 19,000-word manuscript conversations, `<= 10 s` on
  short-pause reviews, and `<= 20 s` on incremental chapter continuity
  updates. Stay within targets through existing quietness gates, 19,000-word
  reading bounds, incremental chapter extraction, explicit output token caps,
  immediate TCP cancellation on abort, non-prose `X-Writer-Run-Id` scoping
  (`writer-day-YYYY-MM-DD` for interactive writing; `writer-ab-<trialId>` for
  A/B trials), a small per-provider in-flight cloud concurrency cap (default
  `3` in `ProxyProvider`), and ADR 0016's pre-call proxy spending caps
  (`$2.00` per day/run and `$25.00` per 30 days recommended for interactive
  writing via a separate `WRITER_PROXY_ENV_FILE` when switching from `proxy/`'s
  `$5.00` / `$700.00` evaluation defaults over the shared rolling ledger).
* Implement `ProxyProvider` in a dedicated `writer-provider-proxy` crate
  (planned, following the four-kind crate layering enforced by
  [backlog 84](../backlog/0084-enforce-rust-crate-layering-in-tools-check.md))
  against [writer-agent-contract](../../service/crates/writer-agent-contract/),
  sending `Authorization: Bearer $WRITER_PROXY_API_KEY` from the environment
  and `X-Writer-Run-Id` over loopback HTTP (`WRITER_PROXY_URL`, `.no_proxy()`)
  with zero prose in logs or errors. Decouple cloud calls from Ollama's local
  `gpu_permit`, local battery duty-cycle budgets, and local RAM warnings
  (bounding concurrent cloud requests with `ProxyProvider`'s own small
  concurrency semaphore instead), and report Ollama and proxy readiness
  independently so stopping the proxy never disrupts local writing.
* Keep `tools/check` completely offline with zero running proxy, zero Azure
  CLI or credentials, and zero network access to model providers, using fake
  loopback HTTP servers in `service/` and `evals/` and scripted cloud mode in
  `webapp/e2e/`.

## Context

Writer's pair writer shipped first on local Ollama models alone
([ADR 0010](./0010-pair-writing-models.md),
[ADR 0012](./0012-pair-writing-experience.md),
[ADR 0013](./0013-pair-writing-agent-architecture.md),
[ADR 0014](./0014-agent-conversations.md)): `gemma4:31b-mlx` for conversation
and short-pause review and `muse-glimmer:30b-mlx` for chapter-settled review
and continuity chaining. That design kept manuscripts strictly on the writer's
machine, cost `$0` per call, and worked offline.

ADR 0010's local benchmarks, the delivered local pair writer's hardware and
context-prefill limits, and expanded 8-chapter evaluation cases exposed
concrete places where local models fall short even on the 128 GB reference
laptop, and an even sharper cliff on smaller laptops. Item 43 then measured
six Azure AI Foundry cloud deployments across OpenAI and DeepSeek in
inexpensive and frontier tiers through
[ADR 0016](./0016-cloud-model-proxy.md)'s local proxy on 2026-12-09 (using
published Azure Retail Prices API rates verified on 2026-12-04; item 43 was
not rerun and prices were not re-queried on 2026-12-10 because the
deployments in [proxy/config.yaml](../../proxy/config.yaml) did not change in
the day since the 2026-12-09 run) on the exact same prompts and synthetic
corpus ([evals/cloud-models.md](../../evals/cloud-models.md), case digest
`63605de0a607`).

Introducing any cloud option changes ADR 0012's strict "never leaves the
machine" guarantee into a local-first default with opt-in cloud routing, and
adds per-call cost, provider data-retention terms, and a local-proxy
dependency. This ADR sets the exact boundary, model choices, consent rules,
provider terms, cost and latency targets, and service architecture before
[backlog 76](../backlog/0076-service-cloud-model-proxy-provider.md),
[backlog 77](../backlog/0077-webapp-cloud-model-settings-and-consent.md), and
[backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md) implement
it.

## Local shortfalls weighed

Combining ADR 0010's recorded gaps, the shipped local pair writer's hardware
and context-window limits, and item 43's side-by-side measurements in
[evals/cloud-models.md](../../evals/cloud-models.md) shows four concrete
shortfalls of the local pair writer, alongside areas where local already holds
its own (with real-prose writer judgments deferred to
[backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md)'s in-app
blind A/B trials):

| Area                                | Local pair writer (`gemma4:31b-mlx` / `muse-glimmer:30b-mlx`)                                            | Leading cloud models (`foundry-gpt-6-luna` / `foundry-gpt-5.5`)                                                  | Cloud case |
|-------------------------------------|----------------------------------------------------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------|------------|
| 20k-token manuscript conversation   | 93.9 s median (141.4 s max) TTFT; 138.5 s total on first read                                            | 5.80 s TTFT (`luna`, `$0.0028`) or 2.24 s TTFT (`gpt-5.5`, `$0.1425`); 16x to 42x faster                         | Strong     |
| 25k-token manuscript general review | 196 s total on both local models                                                                         | 10.18 s (`luna`, `$0.0036`) or 12.76 s (`gpt-5.5`, `$0.1793`); 15x to 19x faster                                 | Strong     |
| 8-chapter (12k-word) continuity     | 5/12 disconnects chained (15/24 overall), 5 FA; 31 min/book; 126.25 Wh (1.75x 72 Wh battery); 155 s inc  | 10/12 chained (21/24 `luna`, `$0.025`/book, 11.1 s / `$0.00086` inc; 22/24 `gpt-5.5`, `$1.46`/book); 0 to 2 FA   | Strong     |
| Short-pause `Open questions` recall | 4/8 `Open questions` (36/40 total, 0 FA, 7.55 s median) on `gemma4:31b-mlx`                              | 8/8 (`gpt-5.5`, 40/40 total, 0 FA, 2.99 s, `$0.0132`/pause); 6/8 (`luna`, 35/40, 0 FA, 3.74 s, `$0.00025`/pause) | Moderate   |
| Machines below 32 GB / 16 GB RAM    | 16 GB drops to `qwen3.5:9b-q4_K_M` (lower grounding, FA); under 16 GB has no ADR 0010 local model        | Full cloud quality with zero local GPU/RAM footprint (`$0.11` to `$0.19`/mo on `luna`)                           | Strong     |
| Short scene and chapter chat        | 28/30 pass, 98.9% quote grounding, 4.49 judge mean, 2.32 s scene TTFT, `$0`                              | 27/30 pass (`luna` 4.54 judge, 3.16 s scene TTFT; `gpt-5.5` 4.59 judge, 0.81 s scene TTFT)                       | Local wins |
| Standalone timeline extraction      | 28/28 (`gemma4:31b-mlx`, 0 FA); 27/28 (`muse-glimmer:30b-mlx`, 0 FA, 100% anchored)                      | 28/28 across all six cloud models, 0 FA                                                                          | Local ties |

These shortfalls justify an opt-in cloud fallback. In particular, local
8-chapter continuity checking misses more than half of cross-chapter
disconnects while consuming 31 minutes and more than a full laptop battery
charge per book, first-read manuscript conversation stalls for over 90
seconds, and writers on 8 GB to 16 GB laptops cannot run the 31B/30B local
pair at all. At the same time, local models remain equal or better on short
scene/chapter conversation and standalone timeline extraction at zero cost and
full privacy, so local Ollama must remain Writer's default.

## Decision drivers

* Preserve Writer's local-first default and offline writing guarantee: zero
  text leaves the machine unless the writer explicitly consents and selects a
  cloud model.
* Close the largest real gaps (long-manuscript latency, multi-chapter
  continuity recall and battery cost, `Open questions` recall, and sub-32 GB /
  sub-16 GB hardware) at predictable, writer-affordable cost.
* Keep consent informed, unmistakable, server-enforced, and immediately
  reversible.
* Maintain ADR 0016's single credential boundary: `service/`, `webapp/`, and
  `.devcontainer/` never hold Azure credentials or talk to Azure directly.
* Keep `tools/check` deterministic and 100% offline with zero credentials or
  running proxy.

## Considered options

### Fallback strategy

1. No cloud model (local only): preserves an unconditional "never leaves the
   machine" promise, but leaves writers with 94 to 141 s manuscript chat
   stalls, 5/12 8-chapter continuity recall at 31 min per book, 4/8 `Open
   questions` recall, and no viable pair writer on sub-16 GB machines.
2. Silent automatic fallback (route to cloud automatically when Ollama is
   stopped, a document exceeds a word threshold, or a chapter settles):
   violates trust. A writer whose laptop is offline or whose Ollama daemon
   crashed could unintentionally transmit unpublished manuscript text to a
   cloud endpoint and incur spend without realizing it.
3. Explicit opt-in per-mode fallback through the local proxy (chosen): local
   Ollama stays the default for every mode; cloud models become selectable per
   mode only after explicit workspace consent, with clear cloud badges on
   settings, replies, and findings, and no silent switching between local and
   cloud.

### Selectable cloud models and data-boundary policy

1. Restrict selectable models to `DataZoneStandard` (US Azure data zone)
   aliases only: enforces a single US regional boundary across every cloud
   call, but blocks writers and A/B trials from testing fast `GlobalStandard`
   second-provider models already configured in
   [proxy/config.yaml](../../proxy/config.yaml) (such as
   `foundry-deepseek-v4.1-flash`, which led whole-manuscript continuity recall
   at 21/24 in 3.8 s).
2. Recommend `DataZoneStandard` leaders (`foundry-gpt-6-luna` and
   `foundry-gpt-5.5`) while allowing any alias exposed by
   [proxy/config.yaml](../../proxy/config.yaml) with explicit SKU and
   data-boundary disclosure (chosen): gives writers safe, US-boundary defaults
   with clear quality-per-dollar guidance while letting opted-in writers and
   [backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md) A/B
   trials compare any proxy-configured model with its exact data boundary
   (`DataZoneStandard` vs. `GlobalStandard`) visible before selection and on
   every `What it read` disclosure.

### Consent granularity

1. Per-request confirmation prompt before every turn or review: makes
   interactive chat and background pause or chapter review unusable.
2. Workspace-level explicit opt-in consent persisted in `AgentSettings` with
   one-action revocation (chosen): asks once with full disclosure of scope,
   retention, data boundaries, and caps, enforces the grant server-side on
   every cloud call, surfaces ongoing `Cloud` indicators whenever a cloud
   model is active or produced an output, and lets the writer withdraw consent
   at any time with immediate cancellation and reversion to local defaults.

## Decision

### Cloud models: recommended defaults and selectable catalog

Measurements from [evals/cloud-models.md](../../evals/cloud-models.md) (run
2026-12-09 on prompt and case digest `63605de0a607`, retail prices verified
2026-12-04) select two recommended cloud aliases and define the policy for all
six deployments in [proxy/config.yaml](../../proxy/config.yaml):

| Alias                         | Status      | Provider | Tier        | SKU              | Input / 1M | Output / 1M | Steady / mo | Hybrid / mo | Role in Writer                                                                                         |
|-------------------------------|-------------|----------|-------------|------------------|------------|-------------|-------------|-------------|--------------------------------------------------------------------------------------------------------|
| `foundry-gpt-6-luna`          | Recommended | OpenAI   | Inexpensive | DataZoneStandard | `$0.11`    | `$0.55`     | `$0.19`     | `$0.11`     | Default inexpensive cloud choice; 10/12 8-ch continuity, 0 pause FA, 16x faster manuscript chat        |
| `foundry-gpt-5.5`             | Recommended | OpenAI   | Frontier    | DataZoneStandard | `$5.50`    | `$33.00`    | `$10.35`    | `$5.84`     | Frontier ceiling; 40/40 pause (8/8 `Open questions`, 0 FA), 22/24 continuity, 4.59 conv judge          |
| `foundry-deepseek-v4.1-flash` | Selectable  | DeepSeek | Inexpensive | GlobalStandard   | `$0.375`   | `$1.50`     | `$0.61`     | `$0.36`     | Fastest cloud option; high raw recall (21/24 whole continuity) but higher FA on shared prompts         |
| `foundry-gpt-5.4-nano`        | Selectable  | OpenAI   | Inexpensive | DataZoneStandard | `$0.22`    | `$1.375`    | `$0.54`     | `$0.26`     | Fast TTFT (0.71 s manuscript), but weak continuity (4/24 whole) and technical-NF FA on shared prompts  |
| `foundry-deepseek-v3.2`       | Selectable  | DeepSeek | Inexpensive | GlobalStandard   | `$0.62`    | `$1.85`     | `$0.87`     | `$0.51`     | Lower conversation quote grounding (79.5%) and 18 chained continuity FA on shared prompts              |
| `foundry-deepseek-v4-pro`     | Selectable  | DeepSeek | Frontier    | DataZoneStandard | `$1.925`   | `$3.828`    | `$2.43`     | `$1.53`     | Dropped manuscript review to 0 findings and trailed `luna` on chained continuity at 13x the cost       |

* Model settings highlight `foundry-gpt-6-luna` (inexpensive) and
  `foundry-gpt-5.5` (frontier) as recommended cloud options.
* Any other alias exposed by `proxy/config.yaml` remains selectable once
  consent is granted so writers can test alternatives or run in-app blind A/B
  trials, badged with its provider, tier, SKU data boundary, per-1M pricing,
  and a short note when item 43 did not recommend it on the shared prompts.
* Anthropic Claude deployments remain deferred as documented in
  [proxy/README.md](../../proxy/README.md#data-terms-and-anthropic-claude-deferral)
  so all cloud traffic stays on Azure AI Foundry's `/openai/v1` surface with
  keyless Entra ID authentication.

### Eligible journeys, modes, and machines below 16 GB

* Local-first default: all three modes (`Conversation`, `Short-pause review`,
  and `Chapter review`) default to ADR 0010's local Ollama models. Writer
  never silently switches a local mode to a cloud model if Ollama is
  unreachable, slow, or missing a model, and never silently switches a cloud
  mode to Ollama without the writer's action (except explicit consent
  withdrawal, which reverts cloud modes to local defaults).
* Independent per-mode cloud selection: once cloud consent is granted, a
  writer may choose a local Ollama model or a cloud alias independently for
  each mode, as well as pair a local baseline against a cloud challenger in
  blind A/B trials ([backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md)):
  * `Chapter review` (Tier 2/3 chapter-settled extraction, continuity
    chaining, timeline, story notes, and chapter-level checks): primary
    recommended cloud journey, closing the 5/12 -> 10/12 8-chapter recall gap
    and eliminating 31-minute / 126 Wh local rebuilds.
  * `Conversation` (`Chat` threads, finding handoffs, and long-manuscript
    questions): recommended for manuscripts over ~5,000 words (closing the 94
    to 141 s local first-read stall) or when writers want `foundry-gpt-5.5`'s
    frontier craft feedback.
  * `Short-pause review` (Tier 1 pause-triggered craft checks): eligible for
    opted-in cloud use to serve machines below ADR 0010's 32 GB / 16 GB tiers
    and writers prioritizing `Open questions` recall (8/8 on `foundry-gpt-5.5`
    or 6/8 on `foundry-gpt-6-luna` vs. 4/8 locally), protected by existing
    quietness gates and reviewed-passage hash deduplication.
* Machines below ADR 0010's smallest tier (under 16 GB RAM): ADR 0010's
  smallest measured local model (`qwen3.5:9b-q4_K_M`, ~9 GB peak) requires a
  16 GB machine. On machines with less than 16 GB RAM, offline writing,
  autosave, history, and progress remain completely unaffected. When Ollama is
  not installed or cannot fit a local model, the setup notice in the assistant
  pane explains the 16 GB local hardware floor and offers an explicit link to
  Model settings, which shows proxy readiness and how to start the proxy
  (`proxy/start`, `WRITER_PROXY_URL`/`WRITER_PROXY_API_KEY` for
  `writer-server`), lets the writer grant cloud consent, and lets them select
  `foundry-gpt-6-luna` across all three modes without running Ollama at all.
  Stopping or omitting Ollama never hides an available cloud proxy.
* Deferred agents unchanged: candidate 16 (`Anachronisms and facts`) stays
  deferred until [backlog 54](../backlog/0054-agent-settings-tree.md) adds
  tree-inherited per-book opt-in settings, as
  [ADR 0011](./0011-background-agents-ux.md) specifies.

### Writer consent, disclosure, revocation, and defaults

* Default state: `cloudConsent.granted` defaults to `false` on every new and
  migrated workspace. No cloud model may be selected in
  `PUT /api/v1/pair-writer/models`, no cloud A/B trial may be configured in
  `PUT /api/v1/pair-writer/ab-trial`, and no outbound HTTP call may leave
  `ProxyProvider` while consent is not granted.
* Persisted consent record (`AgentSettings.cloud_consent`, persisted in both
  `writer-storage-fs` and `writer-storage-sql`):
  * `granted: bool` (default `false`)
  * `disclosureVersion: u32` (starts at `1`; bumping this constant on a
    material privacy or terms change requires re-consent before further cloud
    calls)
  * `grantedAt: Option<String>` (UTC RFC 3339 timestamp)
  * `revokedAt: Option<String>` (UTC RFC 3339 timestamp)
* Consent API (under `/api/v1/pair-writer`, tag `pair-writer`, following ADR
  0004):
  * `GET /api/v1/pair-writer/cloud-consent` (`getPairWriterCloudConsent`)
    returns the persisted consent state, the current required
    `disclosureVersion`, and structured non-prose summary metadata (destination
    provider, retention policy summary, active proxy cap note).
  * `PUT /api/v1/pair-writer/cloud-consent` (`replacePairWriterCloudConsent`)
    records `{ "granted": true, "disclosureVersion": 1 }` when the writer
    explicitly accepts the consent dialog (rejecting a stale version with HTTP
    `422` `validationFailed`), or `{ "granted": false }` when the writer
    withdraws consent.
* What the writer is told before granting consent:
  1. What text leaves the machine: for `Conversation`, the open document (up to
     the 19,000-word reading window), active selection, `+ Context` documents,
     living artifacts, and thread history; for `Short-pause review`, changed
     passages and surrounding scene text; for `Chapter review`, settled
     chapters and merged living artifacts.
  2. Where it goes: exclusively through the host-loopback proxy
     (`WRITER_PROXY_URL`) to the configured Azure AI Foundry resource
     (`eastus2`). Writer never sends text directly from the browser.
  3. Data retention and training terms: submitted text is not used to train
     foundation models and is not shared with third-party model vendors (such
     as DeepSeek). Azure AI Foundry's default 30-day abuse-monitoring log
     retention applies unless Modified Content Filtering (zero-retention
     opt-out) has been approved on the Azure subscription. `DataZoneStandard`
     deployments process within the US Azure data zone; `GlobalStandard`
     deployments may process in any Azure region (each alias shows its SKU in
     settings).
  4. Cost and spending caps: cloud calls are billed per token to the Azure
     subscription behind the local proxy and are capped by the proxy's per-run
     and rolling 30-day USD limits.
  5. Revocation: consent can be withdrawn at any time in Model settings,
     immediately stopping cloud usage and returning all modes to local
     defaults.
* Server-side enforcement (fail closed): `AgentCoordinator` checks
  `cloud_consent.granted && cloud_consent.disclosure_version == CURRENT_CLOUD_DISCLOSURE_VERSION`
  before every cloud turn, cloud review, cloud settlement job, cloud model
  assignment, or cloud A/B trial start. When the check fails, the service
  makes zero outbound proxy requests and returns HTTP `403` with
  `ProblemCode::ConsentRequired` (`consentRequired`), or suppresses silent
  background jobs while marking the mode unavailable due to missing consent.
* What the writer can withdraw and immediate effect: withdrawing consent via
  `Withdraw cloud consent` in Model settings (`PUT /api/v1/pair-writer/cloud-consent`
  with `granted: false`):
  1. Persists `granted = false` and `revokedAt`.
  2. Immediately cancels any in-flight cloud chat stream, cloud pause review,
     or cloud chapter-settled job (dropping the upstream TCP connection).
  3. Stops any active A/B trial involving a cloud model.
  4. Reverts every mode currently assigned to a cloud alias back to its local
     Ollama default (clearing its customized cloud selection) and broadcasts a
     `modelsChanged` / readiness update over `GET /api/v1/pair-writer/events`.
* Ongoing disclosure in the workspace UI:
  * Model settings separates `Local (Ollama)` and `Cloud (Azure AI Foundry via
    local proxy)` groups, showing provider, tier, SKU data boundary, and
    per-1M pricing instead of local RAM or `ollama pull` hints.
  * When the active mode (`Chat` or `Findings`) uses a cloud model, the
    assistant pane shows a subtle `Cloud` indicator naming the active alias
    and data boundary (for example, `Cloud · foundry-gpt-6-luna · US data zone`
    or `Cloud · foundry-deepseek-v4.1-flash · Global`), without opening the
    pane or stealing focus.
  * Every reply and finding produced by a cloud model records
    `locality: "cloud"`, `provider`, and `sku` (and `costUsd` in `AuditRecord`
    only, never cluttering `What it read` unless opened in statistics) so the
    collapsed `What it read` disclosure clearly shows that the output left the
    machine and which model and data boundary processed it. Existing local
    records default cleanly to `locality: "local"` with `provider: "ollama"`
    and `sku: null`.

### Confirmed provider data terms and operational verification

All six aliases in [proxy/config.yaml](../../proxy/config.yaml) and
[evals/cloud-models.md](../../evals/cloud-models.md) run on Azure AI Foundry
(`eastus2`) under Microsoft Azure data privacy terms:

| Alias                         | Provider | Region  | SKU              | Data boundary      | Training and vendor sharing                                          | Abuse-monitoring retention (current status)                                                               |
|-------------------------------|----------|---------|------------------|--------------------|----------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------|
| `foundry-gpt-6-luna`          | OpenAI   | eastus2 | DataZoneStandard | US Azure data zone | Not used to train foundation models                                  | Default 30-day Azure AI Foundry abuse-monitoring retention applies unless zero-retention opt-out approved |
| `foundry-gpt-5.5`             | OpenAI   | eastus2 | DataZoneStandard | US Azure data zone | Not used to train foundation models                                  | Default 30-day Azure AI Foundry abuse-monitoring retention applies unless zero-retention opt-out approved |
| `foundry-gpt-5.4-nano`        | OpenAI   | eastus2 | DataZoneStandard | US Azure data zone | Not used to train foundation models                                  | Default 30-day Azure AI Foundry abuse-monitoring retention applies unless zero-retention opt-out approved |
| `foundry-deepseek-v4-pro`     | DeepSeek | eastus2 | DataZoneStandard | US Azure data zone | Hosted on Azure Foundry; not shared with DeepSeek or used to train   | Default 30-day Azure AI Foundry abuse-monitoring retention applies unless zero-retention opt-out approved |
| `foundry-deepseek-v4.1-flash` | DeepSeek | eastus2 | GlobalStandard   | Any Azure region   | Hosted on Azure Foundry; not shared with DeepSeek or used to train   | Default 30-day Azure AI Foundry abuse-monitoring retention applies unless zero-retention opt-out approved |
| `foundry-deepseek-v3.2`       | DeepSeek | eastus2 | GlobalStandard   | Any Azure region   | Hosted on Azure Foundry; not shared with DeepSeek or used to train   | Default 30-day Azure AI Foundry abuse-monitoring retention applies unless zero-retention opt-out approved |

* Abuse-monitoring retention: Modified Content Filtering (Azure AI Foundry's
  zero-retention abuse-monitoring opt-out) has not yet been approved on the
  maintainer's Azure subscription. The consent dialog must therefore disclose
  the default 30-day abuse-monitoring retention explicitly rather than claiming
  zero cloud retention. Applying for Modified Content Filtering on the
  production subscription is recorded as an operational follow-up; once
  approved, update the disclosure copy and increment `disclosureVersion` if
  needed.
* Use by Writer: Writer remains advice-only (ADR 0012), never inserts model
  text automatically, never redistributes model weights, and calls Foundry
  only through the user's or maintainer's own keyless Entra ID Azure
  subscription via `proxy/`.

### Cost and latency targets and how the service stays within them

Measured against [evals/cloud-models.md](../../evals/cloud-models.md), cloud
fallback sets explicit cost and latency targets for cloud-selected modes:

| Target                    | Requirement                                                                             | Measured basis (`evals/cloud-models.md`)                                                                                           |
|---------------------------|-----------------------------------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------|
| Inexpensive monthly cost  | `<= $1.00` per writer-month on `foundry-gpt-6-luna` across light, hybrid, steady, heavy | `$0.04` light, `$0.11` hybrid, `$0.19` steady all-cloud, `$0.55` heavy all-cloud                                                   |
| Frontier monthly cost     | `<= $15.00` per writer-month on `foundry-gpt-5.5` under hybrid or steady use            | `$2.34` light, `$5.84` hybrid, `$10.35` steady (`$30.43` heavy all-cloud exceeds the recommended `$25` period cap and hits `429`)  |
| Cloud conversation TTFT   | Median `<= 6 s` on scene, chapter, and 19,000-word manuscript reads                     | `luna`: 3.16 s scene, 3.34 s chapter, 5.80 s manuscript; `gpt-5.5`: 0.81 s, 0.92 s, 2.24 s                                         |
| Cloud conversation stream | `>= 10 tok/s` (matches ADR 0012)                                                        | Both recommended models finish 19k-token manuscript turns (699 to 1,039 output tokens) in 12.5 to 13.6 s (~90 to 105 tok/s decode) |
| Cloud short-pause review  | Median `<= 10 s` on AC for combined five-agent pass                                     | `gpt-5.5`: 2.99 s (`$0.0132`); `luna`: 3.74 s (`$0.00025`)                                                                         |
| Cloud incremental chapter | Median `<= 20 s` per settled chapter continuity update                                  | `luna`: 11.1 s (`$0.00086`); `gpt-5.5`: 12.2 s (`$0.05244`); 8-ch whole check 10.1 to 13.4 s                                       |

The service and proxy enforce six mechanisms to stay within these targets:

1. Pre-call quietness gates and hash deduplication: ADR 0011 and ADR 0013's
   150-word / 400-word floors, technical-nonfiction silence, typing-pause
   cadence, chapter-settled triggers, and persisted reviewed-passage content
   hashes run before any cloud call, preventing idle polling and redundant
   re-reviews.
2. Bounded reading and incremental extraction: conversation stays capped at
   19,000 words with the 2,000-word artifacts/history reserve (ADR 0013), and
   chapter continuity updates only the changed chapter (~14% of full-book
   rebuild tokens).
3. Explicit output token caps: every cloud request sends explicit
   `max_completion_tokens` (2,000 for conversation replies, 4,000 for
   reviews and extractions, matching ADR 0010), bounding both normal responses
   and ADR 0016's aborted-stream conservative charge.
4. Immediate upstream cancellation: dropping a stream on `Stop`, edit of a
   reviewed passage, or consent withdrawal aborts the upstream HTTP request
   immediately.
5. Non-prose `X-Writer-Run-Id` scoping: the service sends a mandatory
   `X-Writer-Run-Id` header containing zero prose (only a UTC date or an
   opaque trial ID): `writer-day-YYYY-MM-DD` (UTC date) for interactive
   writing so restarting `writer-server` does not reset the day's run cap, and
   `writer-ab-<trialId>` for blind A/B trials in backlog 78 so a single trial
   cannot silently exhaust a whole day's writing budget.
6. Pre-call proxy spending caps and bounded cloud concurrency (ADR 0016):
   * In-flight concurrency cap and accepted overshoot: because cloud calls
     skip Ollama's single `gpu_permit`, `ProxyProvider` bounds concurrent
     in-flight cloud requests with a small per-provider semaphore (default `3`,
     allowing an interactive chat turn alongside concurrent background or A/B
     work without unbounded fan-out). Because ADR 0016's proxy checks
     accumulated spend in `async_pre_call_hook` before forwarding rather than
     reserving per call, up to 3 concurrent in-flight calls started while
     spend is still under a cap can overshoot it by the sum of those calls'
     costs (under `$0.02` on `foundry-gpt-6-luna`, or up to ~`$0.75` on
     `foundry-gpt-5.5` at max 20k input and 4k output tokens). This bounded
     single-writer overshoot is explicitly accepted; adding conservative
     per-call reservation in `proxy/` is recorded as a revisit trigger if
     higher concurrency or multi-writer hosting is later needed.
   * Shared proxy ledger and switching between writing and evals: ADR 0016
     runs one proxy process with one rolling 30-day ledger
     (`.local/proxy/usage.jsonl`), so interactive writing caps and evaluation
     sweep caps cannot apply on the same running proxy simultaneously. For
     interactive writing sessions, the recommended caps are
     `WRITER_PROXY_MAX_RUN_USD=2.00` (bounding one UTC writing day or one A/B
     trial) and `WRITER_PROXY_MAX_PERIOD_USD=25.00` (rolling 30 days); under
     that `$25.00` cap, heavy all-cloud use on `foundry-gpt-5.5`
     (`$30.43`/month) is expected to fail with HTTP `429` (`budgetExceeded`)
     unless the maintainer raises the limit. `proxy/` keeps its `$5.00` /
     `$700.00` defaults for multi-model evaluation sweeps in `evals/`. The
     maintainer switches between interactive writing and evaluation sweeps by
     restarting `proxy/start` with separate env files via
     `WRITER_PROXY_ENV_FILE`, accepting that evaluation spend (for example,
     `$11.55` across item 43) counts toward the same shared 30-day rolling
     ledger.

### Reaching the proxy, GPU decoupling, failure behavior, and `tools/check`

* Dedicated provider crate and credential boundary: implement `ProxyProvider`
  in a dedicated `writer-provider-proxy` (`implementation` crate, per ADR 0002
  and [backlog 84](../backlog/0084-enforce-rust-crate-layering-in-tools-check.md))
  against `writer-agent-contract` over `reqwest` with `.no_proxy()`.
  `writer-server` reads two optional environment variables (documented with
  placeholders in [service/.env.example](../../service/.env.example), never
  committed or stored in workspace settings):
  * `WRITER_PROXY_URL`: loopback HTTP base URL of ADR 0016's proxy (for
    example `http://127.0.0.1:4100` on the host or
    `http://host.docker.internal:4100` inside `.devcontainer/`; restricted to
    credential-free `http://` loopback/Docker-host URLs unless TLS is later
    enabled).
  * `WRITER_PROXY_API_KEY`: the host-local proxy key matching
    `LITELLM_MASTER_KEY` in `.local/proxy/.env`, sent solely as
    `Authorization: Bearer <key>` to `WRITER_PROXY_URL` and never logged,
    returned by `/api/v1/`, or exposed to `webapp/`.
  * `service/` never holds Azure credentials, tenant IDs, subscription IDs, or
    Foundry endpoints.
* Side-by-side routing without local GPU contention: `writer-server` composes
  direct `OllamaProvider` (against `OLLAMA_HOST`) alongside optional
  `ProxyProvider` (against `WRITER_PROXY_URL`) behind `Arc<dyn ModelProvider>`
  routing so no implementation crate depends on both provider crates:
  * Local Ollama models continue calling `OLLAMA_HOST` directly (preserving
    ADR 0010 and ADR 0016).
  * Cloud aliases route exclusively through `ProxyProvider` using
    `GET /v1/models` for discovery, `POST /v1/chat/completions` with
    `stream: true` and `stream_options: {"include_usage": true}` for
    streaming chat, and `response_format` JSON Schema for
    `complete_structured`.
  * Cloud calls never acquire Ollama's local `gpu_permit`, never count against
    Ollama's 10% local GPU battery duty-cycle cap, and never emit local RAM
    warnings; instead, `ProxyProvider` applies its own small per-provider
    in-flight concurrency limit (default `3`) to bound concurrent spending-cap
    overshoot without blocking local Ollama work. Local Ollama calls keep
    existing GPU preemption, pause cadence, and battery safeguards unchanged.
    On low battery (`<= 20%`) or Low Power Mode, ADR 0011's global auto-pause
    still pauses background work by default (overridable via `Resume anyway`)
    while interactive `Chat` continues.
* Model catalog metadata: `ProxyProvider` discovers live aliases from
  `GET /v1/models` and enriches known aliases with static/config-aligned
  metadata (provider, tier, SKU data boundary, per-1M input/output pricing,
  recommended flag, and item 43 measured timings) so `GET /api/v1/pair-writer/models`
  returns complete disclosure metadata without requiring custom LiteLLM admin
  endpoints. Unknown aliases returned by `/v1/models` still appear as
  selectable cloud models with conservative "Unknown data boundary / pricing"
  disclosure text rather than being silently hidden or mislabeled as US-only.
* Independent readiness and proxy-not-running behavior:
  `GET /api/v1/pair-writer` and `GET /api/v1/pair-writer/models` report
  `ollama` and `proxy` runtime readiness independently (`ready`,
  `notConfigured`, `runtimeUnreachable`, `authFailed`, `modelMissing`):
  * Stopping the proxy (the normal state when not using cloud models) never
    blocks local Ollama writing, local model selection, or local modes; cloud
    aliases simply show as unavailable with a short note to run `proxy/start`.
  * Stopping Ollama never hides an available cloud proxy or blocks consented
    cloud modes.
  * When a writer sends a chat turn on a cloud mode while the proxy is
    stopped, misconfigured, or over budget, the unsent message stays intact
    with `Retry` and a concise recovery action (`proxy/start`, check
    `WRITER_PROXY_API_KEY` / `az login`, raise the proxy cap, or switch the
    mode to a local model). Failed background cloud reviews stay silent
    (keeping existing findings) while the status line reflects the issue.
* Error mapping (amending [ADR 0004](./0004-api-conventions.md)):

| Condition                                                  | HTTP status | `ProblemCode`     | Behavior                                                                                  |
|------------------------------------------------------------|-------------|-------------------|-------------------------------------------------------------------------------------------|
| Cloud call or selection without active consent             | 403         | `consentRequired` | Fail closed before calling proxy; zero outbound HTTP traffic                              |
| Proxy HTTP `429` (`budget_exceeded`, run or period cap)    | 429         | `budgetExceeded`  | Before stream or in SSE `error` event; names cap recovery without losing draft or message |
| Proxy unset (`WRITER_PROXY_URL` / key), down, or no alias  | 503         | `unavailable`     | Before stream; names `proxy/start` or local fallback without losing message               |
| Proxy HTTP `400`, `401`/`403` (auth/`az login`), or `5xx`  | 502         | `upstreamFailed`  | Service-authored detail only; never echoes credentials, upstream body, or prose           |
| Proxy connect, first-chunk, or idle timeout                | 504         | `upstreamTimeout` | Before stream or in SSE `error` event; keeps message with `Retry`                         |

* Offline `tools/check` guarantee: `tools/check` requires no running proxy, no
  `WRITER_PROXY_API_KEY`, no Azure CLI or credentials, and no network access
  to model providers. `writer-provider-proxy`, `writer-agent`, `writer-api`,
  and `writer-server/tests/` test streaming, structured JSON, routing,
  fail-closed consent, `429` cap errors, proxy-down degradation, and
  synthetic-canary zero-prose logging against in-process fake loopback HTTP
  endpoints. `webapp/e2e/` exercises consent grant/revocation, mixed
  local+cloud settings, cloud badges, and proxy-down / `429` recovery against
  `WRITER_PAIR_WRITER=scripted` with scripted cloud models and simulated proxy
  states. `evals/` unit tests test cloud `ServiceRuntime` configurations
  against fake HTTP/SSE servers.

## Delivery stories aligned with this ADR

This ADR confirms and refines the three delivery stories that implement cloud
fallback:

* [Backlog 76](../backlog/0076-service-cloud-model-proxy-provider.md)
  (`service`): implements `ProxyProvider` in `writer-provider-proxy` (with its
  small per-provider in-flight concurrency cap, default `3`), side-by-side
  local/cloud routing without local GPU contention, versioned
  `AgentSettings.cloud_consent` persistence and fail-closed `consentRequired`
  (`403`) enforcement, `budgetExceeded` (`429`) mapping, daily
  `writer-day-YYYY-MM-DD` `X-Writer-Run-Id` scoping, consent withdrawal
  reverting cloud modes to local defaults and cancelling active cloud work,
  independent Ollama/proxy readiness, additive `WhatItRead` / `AuditRecord`
  cloud metadata, and offline fake-HTTP tests.
* [Backlog 77](../backlog/0077-webapp-cloud-model-settings-and-consent.md)
  (`webapp`): implements grouped Local vs. Cloud mode selectors with
  recommended badges, provider/tier/SKU data-boundary and pricing metadata,
  read-only proxy readiness and setup guidance (without storing or editing
  proxy credentials in settings), the explicit opt-in consent dialog
  (disclosing text sent, local proxy -> Foundry `eastus2`, no training,
  default 30-day abuse-monitoring retention, `DataZoneStandard` vs.
  `GlobalStandard` boundaries, and spending caps), one-action `Withdraw cloud
  consent`, sub-16 GB setup guidance, ongoing `Cloud` badges in
  Chat/Findings/`What it read`, and `consentRequired` / `budgetExceeded` /
  proxy-offline recovery with Playwright + axe tests.
* [Backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md)
  (`service`, `webapp`, `evals`): implements consent-gated blind
  local-vs-cloud A/B trials scoped with `writer-ab-<trialId>`, pre-trial cloud
  USD estimates, zero-prose aggregate cost and win-rate statistics, clean stop
  on consent revocation, and `ServiceRuntime` cloud evaluation configs tested
  offline.

## Consequences

### Positive

* Writers keep a local-first, offline, `$0` default while gaining an explicit
  opt-in escape hatch that cuts 20k-token manuscript chat latency by 16x to
  42x, doubles 8-chapter continuity recall (5/12 -> 10/12) at ~`$0.00086` per
  incremental chapter without draining laptop batteries, lifts `Open
  questions` recall, and opens Writer's pair writer to laptops with less than
  16 GB RAM.
* Server-side fail-closed consent (`403 consentRequired`) and one-action
  revocation guarantee that no UI bug, stale tab, or local Ollama outage can
  silently send manuscript text to a cloud model.
* Routing exclusively through ADR 0016's local proxy keeps Azure credentials,
  Entra ID tokens, and LiteLLM's Python dependencies out of `service/`,
  `webapp/`, `.devcontainer/`, and `tools/check`.
* Allowing all proxy-configured aliases with explicit SKU disclosure pairs
  safe US-boundary defaults (`foundry-gpt-6-luna`, `foundry-gpt-5.5`) with the
  flexibility to run real-prose blind A/B trials across providers.

### Negative

* Writers who opt into cloud models must run `proxy/start` on the host with an
  active `az login` session and set `WRITER_PROXY_URL` and
  `WRITER_PROXY_API_KEY` for `writer-server`; this suits maintainer and early
  developer use rather than consumer one-click packaging.
* Until Modified Content Filtering (zero-retention opt-out) is approved on the
  Azure subscription, opted-in cloud text is subject to Azure AI Foundry's
  default 30-day abuse-monitoring log retention.
* Static alias pricing and SKU metadata in `service/` must stay aligned with
  [proxy/config.yaml](../../proxy/config.yaml) when deployments or Azure
  retail prices change (mitigated by graceful unknown-alias fallback and a
  consistency test or documentation check when updating `proxy/config.yaml`).

## Revisit triggers

* Azure AI Foundry Modified Content Filtering (zero-retention abuse-monitoring
  opt-out) is approved on the production subscription: update the consent
  disclosure text, operational status table, and `disclosureVersion` if
  material.
* In-app blind A/B trials from
  [backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md) show that
  `foundry-gpt-6-luna` or `foundry-gpt-5.5` loses materially to a newer local
  or cloud model, or that cloud-tuned prompts (for example tighter word limits
  or restraint rules for `foundry-deepseek-v4.1-flash`) change the recommended
  catalog.
* Azure retail prices change materially, or a new local model on Ollama closes
  the 8-chapter continuity and 20k-token prefill latency gaps on 32 GB to
  48 GB laptops.
* Multi-writer hosting, higher cloud concurrency, or simultaneous interactive
  writing and evaluation sweeps on one proxy instance are needed: implement
  ADR 0016's conservative per-call reservation in `proxy/` (eliminating
  in-flight cap overshoot) and evaluate per-run-prefix caps (`writer-day-*` /
  `writer-ab-*` vs. evaluation runs).
* Writer ships packaged builds to non-developer writers who do not run
  `proxy/start` and `az login`: revisit how cloud authentication, billing, and
  zero-retention enterprise endpoints are hosted without weakening the
  consent and no-prose guarantees here.

## References

* [ADR 0004: API versioning, naming, errors, and streaming conventions](./0004-api-conventions.md)
* [ADR 0010: Local models for pair writing](./0010-pair-writing-models.md)
* [ADR 0011: Background agents and their user experience](./0011-background-agents-ux.md)
* [ADR 0012: Pair-writing experience](./0012-pair-writing-experience.md)
* [ADR 0013: Pair-writing agent architecture](./0013-pair-writing-agent-architecture.md)
* [ADR 0014: Agent conversations, snapshots, living artifacts, and audit](./0014-agent-conversations.md)
* [ADR 0016: Local proxy for cloud models in Azure AI Foundry](./0016-cloud-model-proxy.md)
* [Cloud model comparison for pair writing](../../evals/cloud-models.md)
* [Writer cloud model proxy](../../proxy/README.md)
