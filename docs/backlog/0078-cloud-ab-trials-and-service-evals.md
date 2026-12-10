---
title: Support local-vs-cloud blind A/B trials and service evals
description: Let opted-in writers run blind A/B trials comparing a local model against a cloud model with cost estimates and zero-prose statistics, and add end-to-end cloud ServiceRuntime evaluation support.
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 2
---

## Story

As a writer evaluating whether a cloud model is worth its cost for my own
drafts, I want to run blind local-vs-cloud A/B trials with upfront cost
estimates and zero-prose statistics, and as the maintainer I want end-to-end
`ServiceRuntime` evaluations to exercise cloud models through `writer-server`.

## Context

[Backlog 76](./0076-service-cloud-model-proxy-provider.md) and
[backlog 77](./0077-webapp-cloud-model-settings-and-consent.md) enable local
and cloud models side by side in `service/` and `webapp/` under
[ADR 0017](../adrs/0017-cloud-model-fallback.md). Writer already
supports blind Chat and review A/B trials in
[ab.rs](../../service/crates/writer-agent/src/ab.rs) and
[AbTrialSettingsTabs.tsx](../../webapp/src/workspace/AbTrialSettingsTabs.tsx),
and end-to-end service evaluations via `ServiceRuntime` in
[runtimes.py](../../evals/writer_evals/runtimes.py).

Comparing a local model against a cloud challenger inside real writing
sessions requires consent gating, cloud cost visibility before and after a
trial, isolated `writer-ab-<trialId>` run IDs, graceful handling when the
proxy stops or hits its cap mid-trial, and end-to-end `ServiceRuntime`
coverage of cloud routing through `writer-server`.

## Scope

* Extend blind A/B trial configuration and execution in
  [ab.rs](../../service/crates/writer-agent/src/ab.rs),
  [coordinator.rs](../../service/crates/writer-agent/src/coordinator.rs), and
  [ab.rs](../../service/crates/writer-api/src/ab.rs) to support pairing a
  local baseline with a cloud challenger (or vice versa):
  * Require active ADR 0017 cloud consent (failing closed with HTTP `403`
    `consentRequired` when absent) before starting or sampling any trial that
    involves a cloud model, and end the trial cleanly if consent is withdrawn.
  * Scope cloud A/B calls with `X-Writer-Run-Id: writer-ab-<trialId>` (zero
    prose) so a single trial stays bounded under the proxy's per-run cap
    without exhausting the day's interactive `writer-day-YYYY-MM-DD` budget.
  * Include estimated cloud USD cost alongside latency in pre-trial cost
    estimates, and record aggregate cloud token and `costUsd` totals (zero
    prose) in per-variant statistics and JSON/CSV exports.
  * Avoid holding the local GPU permit while waiting on the cloud slot so
    local and cloud slots can execute cleanly without skewing local timing.
  * Handle proxy-unreachable (`503`) or `budgetExceeded` (`429`) cap failures
    during a trial without blocking normal local replies or reviews.
* Update
  [AbTrialSettingsTabs.tsx](../../webapp/src/workspace/AbTrialSettingsTabs.tsx)
  to select any proxy-configured cloud challenger (with SKU data-boundary and
  recommended badges) when consent is active, show estimated and observed
  cloud costs in the trial setup and Statistics tab, and preserve blindness
  during sampling while revealing local vs. cloud identity in aggregate stats.
* Regenerate [service/openapi.json](../../service/openapi.json) and
  [webapp/src/api/generated/](../../webapp/src/api/generated/schema.d.ts) if
  A/B trial or statistics schemas change.
* Add cloud `ServiceRuntime` evaluation configuration(s) in
  [evals/configs.json](../../evals/configs.json) (starting with
  `foundry-gpt-6-luna` and `foundry-gpt-5.5`) so
  [evals/](../../evals/README.md) can run conversation and review cases
  through `writer-server` backed by the local proxy, and add offline unit
  tests against fake HTTP/SSE servers in [evals/tests/](../../evals/tests/).

## Acceptance criteria

* [ ] Writers with active ADR 0017 cloud consent can run blind local-vs-cloud
  A/B trials scoped with `writer-ab-<trialId>`, view pre-trial cloud cost
  estimates and zero-prose aggregate win/cost statistics, and export them as
  JSON or CSV.
* [ ] Trials involving a cloud model fail closed with `consentRequired`
  (`403`) without consent, stop cleanly when consent is withdrawn, and degrade
  cleanly to local operation if the proxy stops or returns `budgetExceeded`
  (`429`).
* [ ] `evals/` supports running cloud configurations end to end through
  `ServiceRuntime` against `writer-server`, verified with offline unit tests
  in [evals/tests/](../../evals/tests/).
* [ ] `tools/check` exits 0 with no proxy running, no credentials, and no
  network access to model providers.

## Prerequisites

* [Add cloud model selection, consent, and disclosure UX](./0077-webapp-cloud-model-settings-and-consent.md)
