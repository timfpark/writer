---
title: Add cloud proxy model provider, routing, and consent in the service
description: Add an OpenAI-compatible ProxyProvider in writer-provider-proxy, route local Ollama and cloud proxy models side by side without local GPU contention, persist and enforce opt-in cloud consent, and expose cloud readiness and metadata through /api/v1/.
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
subsystems:
  - service
estimated_reading_time: 3
---

## Story

As a writer who opts into cloud models for selected modes, I want the Writer
service to route cloud model aliases through the local proxy while keeping
local Ollama models direct and enforcing my consent server-side, so that my
manuscript never leaves my machine unless I choose a cloud model and grant
consent.

## Context

[ADR 0016](../adrs/0016-cloud-model-proxy.md) establishes the host-loopback
LiteLLM proxy in [proxy/](../../proxy/README.md) so `service/` never holds
Azure credentials, while keeping local Ollama direct at `OLLAMA_HOST` under
[ADR 0010](../adrs/0010-pair-writing-models.md).
[ADR 0017](../adrs/0017-cloud-model-fallback.md) accepts explicit, opt-in
cloud fallback independently across all three modes (`Conversation`,
`Short-pause review`, and `Chapter review`), recommends `foundry-gpt-6-luna`
and `foundry-gpt-5.5` while permitting any proxy-configured alias with
explicit SKU data-boundary metadata, defines versioned workspace consent with
one-action revocation, sets cost and latency targets, and amends
[ADR 0004](../adrs/0004-api-conventions.md) (`consentRequired` 403 and
`budgetExceeded` 429), [ADR 0012](../adrs/0012-pair-writing-experience.md),
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md), and
[ADR 0014](../adrs/0014-agent-conversations.md).

Today, `AgentCoordinator` in
[coordinator.rs](../../service/crates/writer-agent/src/coordinator.rs) owns a
single `ModelProvider` selected by `WRITER_PAIR_WRITER` (`ollama`, `scripted`,
or `none`) in [main.rs](../../service/crates/writer-server/src/main.rs) and
serializes all model calls behind one local `gpu_permit` semaphore and local
battery duty-cycle budget. To use local and cloud models together, the service
needs an OpenAI-compatible proxy adapter, side-by-side routing per mode,
server-side consent enforcement, and offline tests against fake HTTP
endpoints.

## Scope

* Implement `ProxyProvider` in a dedicated `writer-provider-proxy`
  (`implementation`, planned) crate against
  [writer-agent-contract](../../service/crates/writer-agent-contract/)
  over `reqwest` (`.no_proxy()`) targeting `WRITER_PROXY_URL` (following the
  four-kind crate layering enforced by
  [backlog 84](./0084-enforce-rust-crate-layering-in-tools-check.md)):
  * List available cloud aliases from `GET /v1/models`, enriching known
    aliases with provider, tier, SKU data boundary (`DataZoneStandard` vs.
    `GlobalStandard`), per-1M pricing, recommended flag
    (`foundry-gpt-6-luna`, `foundry-gpt-5.5`), and item 43 measured metadata
    aligned with [proxy/config.yaml](../../proxy/config.yaml), while passing
    through unknown aliases with conservative unknown-boundary disclosure.
  * Stream chat replies from `POST /v1/chat/completions` with SSE streaming
    (`stream: true`, `stream_options.include_usage: true`), explicit
    `max_completion_tokens` (2,000 for replies; 4,000 for reviews), capturing
    token counts and `usage.cost` when reported, and cancel the upstream
    request immediately when the stream is dropped.
  * Run schema-constrained JSON completions for `complete_structured` via
    `response_format` JSON Schema with explicit output token bounds.
  * Send `Authorization: Bearer $WRITER_PROXY_API_KEY` and a non-prose
    `X-Writer-Run-Id` (`writer-day-YYYY-MM-DD` UTC date for interactive
    writing) on every model call, log zero prompt, reply, or credential text,
    and map HTTP `400`, `401`/`403`, `429` (`budgetExceeded`), timeout
    (`upstreamTimeout`), and unreachable (`unavailable`) errors to
    [ADR 0004](../adrs/0004-api-conventions.md) RFC 9457 `Problem` codes
    (`ProblemCode::ConsentRequired` 403 and `ProblemCode::BudgetExceeded`
    429).
* Replace the single-provider wiring in `AgentCoordinator` and `writer-server`
  with routing over `Arc<dyn ModelProvider>` handles (for example, injecting a
  local provider and optional cloud provider into `AgentCoordinator`, or
  composing a routed `ModelProvider` over `Arc<dyn ModelProvider>` in
  `writer-server` so no implementation crate depends on both
  `writer-provider-ollama` and `writer-provider-proxy`) so local Ollama models
  keep calling `OLLAMA_HOST` directly while cloud aliases route to
  `ProxyProvider`:
  * Allow each of the three modes (`Conversation`, `Short-pause review`,
    `Chapter review`) to select either a local Ollama model or a cloud proxy
    alias independently when consent is active, with local Ollama remaining
    the default and zero silent automatic fallback.
  * Report Ollama and proxy readiness independently (`ready`, `notConfigured`,
    `runtimeUnreachable`, `authFailed`, `modelMissing`) on
    `GET /api/v1/pair-writer` and `GET /api/v1/pair-writer/models` so stopping
    the proxy never blocks local writing and stopping or omitting Ollama (such
    as on machines below 16 GB RAM) does not hide an available proxy.
* Decouple cloud calls from local GPU scheduling and hardware warnings:
  * Do not acquire the local Ollama `gpu_permit`, charge local GPU battery
    duty-cycle budgets, or attach local RAM-exceeded warnings to cloud models;
    instead, bound concurrent in-flight cloud requests inside `ProxyProvider`
    with a small per-provider semaphore (default `3`) to cap concurrent
    spending-cap overshoot under ADR 0016's pre-call spend check without
    blocking local Ollama work.
  * Keep existing local GPU preemption, pause cadence, quietness gates, and
    battery safeguards unchanged for Ollama calls (while honoring ADR 0011's
    low-battery background auto-pause unless `Resume anyway` is active).
* Persist and enforce writer cloud consent per
  [ADR 0017](../adrs/0017-cloud-model-fallback.md):
  * Extend `AgentSettings` in
    [agent.rs](../../service/crates/writer-domain/src/agent.rs), the
    [writer-storage](../../service/crates/writer-storage/src/lib.rs) contract
    and conformance suite, `writer-storage-fs`, and
    [writer-storage-sql](../../service/crates/writer-storage-sql/src/lib.rs)
    with `cloud_consent` (`granted: bool`, `disclosure_version: u32`,
    `granted_at: Option<String>`, `revoked_at: Option<String>`, defaulting to
    `granted = false`).
  * Add `GET /api/v1/pair-writer/cloud-consent` (`getPairWriterCloudConsent`)
    and `PUT /api/v1/pair-writer/cloud-consent`
    (`replacePairWriterCloudConsent`, validating the current
    `disclosureVersion` when granting).
  * Enforce consent in `AgentCoordinator` so every cloud turn, review,
    settlement job, or cloud model selection fails closed with HTTP `403`
    (`consentRequired`) and zero outbound proxy calls when consent is absent,
    stale, or withdrawn.
  * On consent withdrawal (`granted: false`), persist `revokedAt`, immediately
    cancel any in-flight cloud stream or background cloud job, stop any active
    cloud A/B trial, revert cloud-selected modes to their local Ollama
    defaults, and broadcast a readiness/models event on
    `GET /api/v1/pair-writer/events`.
* Extend `WhatItRead` and `AuditRecord` additively across domain, storage, and
  API with provider `locality` (`local` or `cloud`), `provider`, `sku` (data
  boundary), and (on `AuditRecord` only) reported `costUsd`, defaulting
  existing persisted records cleanly to `local` / `ollama` / `null`.
* Wire `WRITER_PROXY_URL` and `WRITER_PROXY_API_KEY` in `writer-config`
  (planned), [main.rs](../../service/crates/writer-server/src/main.rs),
  [start-server](../../tools/start-server), and
  [service/.env.example](../../service/.env.example) (placeholders only; never
  commit credentials).
* Expose model locality (`local` or `cloud`), provider, tier, SKU data
  boundary, pricing, recommended status, proxy readiness, and consent
  state/endpoints in
  [pair_writer.rs](../../service/crates/writer-api/src/pair_writer.rs),
  regenerate [service/openapi.json](../../service/openapi.json) and the
  generated webapp client in
  [webapp/src/api/generated/](../../webapp/src/api/generated/schema.d.ts) in
  the same change, and support a scripted cloud mode (including simulated
  `unreachable` and `budgetExceeded` proxy states) for offline browser tests.
* Add unit tests (in `writer-provider-proxy`, `writer-agent`, and `writer-api`
  against contract fakes), storage conformance tests in `writer-storage`, and
  cross-implementation router integration tests in `writer-server/tests/`
  against fake loopback proxy endpoints with synthetic prose covering
  streaming, structured JSON, routing, fail-closed `403 consentRequired`,
  consent withdrawal reverting modes and cancelling work, `429 budgetExceeded`
  cap errors, proxy-down degradation, and zero prose or credentials in logs.

## Acceptance criteria

* [ ] `writer-server` can route any of the three modes (`Conversation`,
  `Short-pause review`, `Chapter review`) to a cloud alias via
  `WRITER_PROXY_URL` while another mode continues calling local Ollama
  directly at `OLLAMA_HOST`, with zero silent automatic fallback.
* [ ] Requests targeting a cloud model fail closed with HTTP `403`
  (`consentRequired`) and zero outbound proxy calls when cloud consent is
  absent, stale, or withdrawn, and withdrawing consent cancels active cloud
  work and reverts cloud modes to local defaults.
* [ ] Cloud calls bypass local GPU permit contention, local battery
  duty-cycle budgets, and local RAM warnings (while enforcing `ProxyProvider`'s
  default-`3` in-flight concurrency limit), send `X-Writer-Run-Id`
  (`writer-day-YYYY-MM-DD`) and bearer auth with explicit output token caps,
  map proxy `429` to `budgetExceeded` and unreachable states to `unavailable`,
  record additive locality/SKU/cost metadata, and never log prose or keys.
* [ ] Consent state, cloud model selections, and additive locality/SKU/cost
  metadata survive reloads and restarts on both filesystem and SQLite storage,
  and pre-existing data directories load cleanly.
* [ ] [service/openapi.json](../../service/openapi.json) and
  [webapp/src/api/generated/](../../webapp/src/api/generated/schema.d.ts) are
  regenerated in the same change.
* [ ] `tools/check` exits 0 with no proxy running, no credentials, and no
  network access to model providers.

## Prerequisites

* [Enforce Rust four-kind crate layering in tools/check](./0084-enforce-rust-crate-layering-in-tools-check.md)
