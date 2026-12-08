---
title: Add cloud model selection, consent, and disclosure UX
description: Show local and cloud models side by side in model settings, require explicit opt-in consent with easy revocation before text leaves the machine, display cloud indicators on replies and findings, and handle proxy-offline and spending-cap errors cleanly.
author: Tim Park
ms.date: 2026-12-08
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
`/api/v1/pair-writer*` metadata in `service/` according to the
[cloud model fallback ADR](./0040-cloud-model-fallback-adr.md).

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
  [queries.ts](../../webapp/src/api/queries.ts) for cloud model metadata,
  proxy readiness, and consent state.
* Update
  [ModelSettingsDialog.tsx](../../webapp/src/workspace/ModelSettingsDialog.tsx)
  so each ADR-permitted mode (Conversation, Short-pause review, Chapter
  review) lists Local and Cloud models side by side with clear grouping and
  badges:
  * Show provider, tier, and price metadata for cloud models instead of local
    RAM-exceeded warnings or `ollama pull` hints.
  * Distinguish Ollama-unreachable from proxy-unreachable states so local
    models remain selectable and usable when the proxy is stopped.
* Implement the explicit opt-in consent and revocation flow specified by the
  cloud fallback ADR:
  * Before selecting or invoking a cloud model for the first time, present
    clear disclosure of what text leaves the machine, provider data-retention
    terms, and how to withdraw consent.
  * Allow withdrawing consent from settings at any time, immediately reverting
    affected modes to local defaults as defined by the ADR.
* Add clear cloud-model disclosure in the workspace UI:
  * Indicate in the Assistant pane (Chat, Findings, and "What it read") when a
    cloud model is active or produced a reply or finding.
  * Surface concise, actionable error states when the local proxy is stopped,
    authentication fails, or the proxy returns HTTP `429` (spending cap
    reached), without losing the writer's draft or unsent message.
* Preserve keyboard operability, focus management, light/dark tokens
  ([ADR 0007](../adrs/0007-webapp-interface.md)), and axe accessibility across
  all new controls and dialogs.
* Add Vitest unit tests in
  [ModelSettingsDialog.test.tsx](../../webapp/src/workspace/ModelSettingsDialog.test.tsx)
  and Playwright browser + axe tests in [webapp/e2e/](../../webapp/e2e/)
  exercising consent grant/revocation, local+cloud mode selection, cloud
  disclosures, and proxy-down / `429` errors against the offline scripted
  backend.

## Acceptance criteria

* [ ] Writers cannot send text to a cloud model from the webapp without first
  completing the opt-in consent flow, and withdrawing consent immediately
  stops cloud usage and returns to local behavior.
* [ ] [ModelSettingsDialog.tsx](../../webapp/src/workspace/ModelSettingsDialog.tsx)
  displays local and cloud models side by side with accurate provider/pricing
  metadata and distinct Ollama vs. proxy readiness states.
* [ ] Chat replies, findings, and "What it read" clearly indicate when a cloud
  model was used, and proxy-offline or `429` spending-cap failures render
  clear recovery guidance without losing user input.
* [ ] New dialogs, toggles, and disclosures are keyboard-operable and pass
  Playwright axe accessibility checks.
* [ ] `tools/check` exits 0 with no proxy running, no credentials, and no
  network access to model providers.

## Prerequisites

* [Add cloud proxy model provider, routing, and consent in the service](./0076-service-cloud-model-proxy-provider.md)
