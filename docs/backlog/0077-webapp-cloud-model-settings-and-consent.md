---
title: Add cloud model selection, consent, and disclosure UX
description: Show local and cloud models side by side in model settings, require explicit opt-in consent with easy revocation before text leaves the machine, display cloud indicators on replies and findings, and handle proxy-offline and spending-cap errors cleanly.
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
subsystems:
  - webapp
estimated_reading_time: 2
---

## Story

As a writer, I want to see local and cloud models clearly separated in
settings, grant or withdraw consent before any text leaves my machine, and
know at a glance when a cloud model answered or why the proxy is unavailable,
so that I stay in control of privacy and cost.

## Context

[Backlog 76](./0076-service-cloud-model-proxy-provider.md) adds `ProxyProvider`,
side-by-side local and cloud routing, server-side consent enforcement, and
`/api/v1/pair-writer*` metadata in `service/` according to
[ADR 0017](../adrs/0017-cloud-model-fallback.md).

Currently,
[ModelSettingsDialog.tsx](../../webapp/src/workspace/ModelSettingsDialog.tsx)
assumes a single Ollama provider, formats every model with local RAM/speed
metadata, and tells the writer to run `ollama pull` when a model is missing.
Writer needs a clear, accessible UI for opting into cloud models, mixing local
and cloud models per mode, seeing when cloud models are active, and recovering
when the local proxy is stopped or hits its spending cap.

## Scope

* Consume the updated generated API client in
  [webapp/src/api/generated/](../../webapp/src/api/generated/schema.d.ts) and
  [queries.ts](../../webapp/src/api/queries.ts) for cloud model metadata
  (provider, tier, SKU data boundary, pricing, recommended status), proxy
  readiness, and versioned cloud consent endpoints.
* Update
  [ModelSettingsDialog.tsx](../../webapp/src/workspace/ModelSettingsDialog.tsx)
  so each of the three modes (`Conversation`, `Short-pause review`, `Chapter
  review`) lists `Local (Ollama)` and `Cloud (Azure AI Foundry via local
  proxy)` models side by side with clear grouping and badges:
  * Highlight `foundry-gpt-6-luna` (inexpensive) and `foundry-gpt-5.5`
    (frontier) as recommended cloud options while letting consented writers
    select any proxy-configured alias (including `GlobalStandard` aliases),
    showing provider, tier, SKU data boundary (`DataZoneStandard` US data
    zone vs. `GlobalStandard` any Azure region), per-1M pricing, and a short
    note when an alias is not recommended on shared prompts, instead of local
    RAM-exceeded warnings or `ollama pull` hints.
  * Distinguish Ollama-unreachable from proxy-unreachable and proxy-auth
    states so local models remain selectable and usable when the proxy is
    stopped, and cloud models remain selectable when Ollama is stopped or
    absent (such as on machines below 16 GB RAM).
* Implement the explicit opt-in consent and revocation flow specified by
  [ADR 0017](../adrs/0017-cloud-model-fallback.md):
  * Before selecting or invoking a cloud model for the first time (or after a
    disclosure version bump), present a clear opt-in dialog disclosing what
    text leaves the machine per mode, the local proxy and Azure AI Foundry
    (`eastus2`) destination, provider terms (no model training, no sharing
    with third-party vendors, default 30-day Azure AI Foundry abuse-monitoring
    log retention until Modified Content Filtering opt-out is approved, and
    `DataZoneStandard` vs. `GlobalStandard` data boundaries), proxy spending
    caps (`$2`/day and `$25`/30d recommended for interactive writing), and how
    to withdraw consent.
  * Provide a one-action `Withdraw cloud consent` control in settings that
    immediately persists revocation, cancels active cloud work, and reverts
    affected modes to local Ollama defaults.
* Add clear cloud-model disclosure and setup guidance in the workspace UI:
  * Show a subtle `Cloud` badge (with alias and SKU data boundary) in the
    Assistant pane when the active mode uses a cloud model, and mark cloud
    replies, findings, and `What it read` disclosures with `Cloud`, provider,
    and SKU data boundary.
  * On machines below ADR 0010's 16 GB local floor without Ollama ready, point
    from the setup notice to Model settings, which shows read-only proxy
    readiness and setup instructions (`proxy/start`,
    `WRITER_PROXY_URL`/`WRITER_PROXY_API_KEY` for `writer-server`; never a
    form that stores or edits proxy credentials in workspace settings)
    alongside opt-in cloud consent and model selection.
  * Surface concise, actionable recovery guidance when `consentRequired`
    (`403`), proxy-offline (`503`), auth/upstream failure (`502`), or
    `budgetExceeded` (`429` spending cap reached) occurs, without losing the
    writer's draft or unsent message.
* Preserve keyboard operability, focus management, light/dark tokens
  ([ADR 0007](../adrs/0007-webapp-interface.md)), and axe accessibility across
  all new controls and dialogs.
* Add Vitest unit tests in
  [ModelSettingsDialog.test.tsx](../../webapp/src/workspace/ModelSettingsDialog.test.tsx)
  and Playwright browser + axe tests in [webapp/e2e/](../../webapp/e2e/)
  exercising consent grant/revocation, local+cloud mode selection, SKU and
  `Cloud` disclosures, and proxy-down / `429` (`budgetExceeded`) errors
  against the offline scripted backend.

## Acceptance criteria

* [ ] Writers cannot send text to a cloud model from the webapp without first
  completing the ADR 0017 opt-in consent dialog (including 30-day
  abuse-monitoring retention and SKU boundary disclosure), and `Withdraw cloud
  consent` immediately stops cloud usage and reverts modes to local defaults.
* [ ] [ModelSettingsDialog.tsx](../../webapp/src/workspace/ModelSettingsDialog.tsx)
  displays local and cloud models side by side with recommended badges
  (`foundry-gpt-6-luna`, `foundry-gpt-5.5`), provider/tier/SKU/pricing
  metadata, and distinct Ollama vs. proxy readiness states.
* [ ] Chat replies, findings, active cloud mode indicators, and `What it read`
  clearly show `Cloud` locality and SKU data boundary, and `consentRequired`,
  proxy-offline, or `429` (`budgetExceeded`) failures render clear recovery
  guidance without losing user input.
* [ ] New dialogs, toggles, and disclosures are keyboard-operable and pass
  Playwright axe accessibility checks.
* [ ] `tools/check` exits 0 with no proxy running, no credentials, and no
  network access to model providers.

## Prerequisites

* [Add cloud proxy model provider, routing, and consent in the service](./0076-service-cloud-model-proxy-provider.md)
