---
title: Add cloud proxy model provider, routing, and consent in the service
description: Add an OpenAI-compatible ProxyProvider in writer-provider-proxy, route local Ollama and cloud proxy models side by side without local GPU contention, persist and enforce opt-in cloud consent, and expose cloud readiness and metadata through /api/v1/.
author: Tim Park
ms.date: 2026-12-08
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
[ADR 0010](../adrs/0010-pair-writing-models.md). The
[cloud model fallback ADR](./0040-cloud-model-fallback-adr.md) decides which
modes and journeys may use cloud models, defines writer consent and cost
targets, and amends
[ADR 0012](../adrs/0012-pair-writing-experience.md) and
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md).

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
  (`implementation`, planned) crate against `writer-agent-contract` (planned)
  over `reqwest` targeting `WRITER_PROXY_URL` (following the four-kind crate
  layering enforced by
  [backlog 84](./0084-enforce-rust-crate-layering-in-tools-check.md)):
  * List available cloud aliases from `GET /v1/models`.
  * Stream chat replies from `POST /v1/chat/completions` with SSE streaming
    (`stream: true`, `stream_options.include_usage: true`), capturing token
    counts and `usage.cost` when reported, and cancel the upstream request
    immediately when the stream is dropped.
  * Run schema-constrained JSON completions for `complete_structured` via
    `response_format` JSON Schema.
  * Send `Authorization: Bearer $WRITER_PROXY_API_KEY` and a required
    `X-Writer-Run-Id` header on every model call, log zero prompt or reply
    prose, and map HTTP `400`, `401`/`403`, `429` (spending cap exceeded),
    timeout, and unreachable errors to
    [ADR 0004](../adrs/0004-api-conventions.md) RFC 9457 `Problem` codes.
* Replace the single-provider wiring in `AgentCoordinator` and `writer-server`
  with routing over `Arc<dyn ModelProvider>` handles (for example, injecting a
  local provider and optional cloud provider into `AgentCoordinator`, or
  composing a routed `ModelProvider` over `Arc<dyn ModelProvider>` in
  `writer-server` so no implementation crate depends on both
  `writer-provider-ollama` and `writer-provider-proxy`) so local Ollama models
  keep calling `OLLAMA_HOST` directly while cloud aliases route to
  `ProxyProvider`:
  * Allow each mode (Conversation, Short-pause review, Chapter review) to
    select either a local Ollama model or a cloud proxy alias independently,
    subject to the journeys allowed by the cloud fallback ADR.
  * Report Ollama and proxy readiness independently on
    `GET /api/v1/pair-writer` and `GET /api/v1/pair-writer/models` so stopping
    the proxy never blocks local writing and stopping Ollama does not hide an
    available proxy.
* Decouple cloud calls from local GPU scheduling and hardware warnings:
  * Do not acquire the local Ollama `gpu_permit`, charge local GPU battery
    duty-cycle budgets, or attach local RAM-exceeded warnings to cloud models.
  * Keep existing local GPU preemption, pause cadence, and battery safeguards
    unchanged for Ollama calls.
* Persist and enforce writer cloud consent:
  * Extend `AgentSettings` in
    [agent.rs](../../service/crates/writer-domain/src/agent.rs), the
    [writer-storage](../../service/crates/writer-storage/src/lib.rs) contract
    and conformance suite, the filesystem backend in `writer-storage-fs`
    (planned), and the SQLite backend in
    [writer-storage-sql](../../service/crates/writer-storage-sql/src/lib.rs)
    with the consent state specified by the cloud fallback ADR (defaulting to
    no consent).
  * Enforce consent in `AgentCoordinator` so every cloud turn, review, or
    model selection fails closed when consent has not been granted or has been
    withdrawn, without ever calling the proxy.
* Wire `WRITER_PROXY_URL` and `WRITER_PROXY_API_KEY` in `writer-config`
  (planned), [main.rs](../../service/crates/writer-server/src/main.rs),
  [start-server](../../tools/start-server), and
  [service/.env.example](../../service/.env.example) (placeholders only; never
  commit credentials).
* Expose model locality (`local` or `cloud`), provider, pricing or cost
  metadata, proxy readiness, and consent state/endpoints in
  [pair_writer.rs](../../service/crates/writer-api/src/pair_writer.rs),
  regenerate [service/openapi.json](../../service/openapi.json) and the
  generated webapp client in
  [webapp/src/api/generated/](../../webapp/src/api/generated/schema.d.ts) in
  the same change, and support a scripted cloud mode for offline browser tests.
* Add unit tests (in `writer-provider-proxy`, `writer-agent`, and `writer-api`
  against contract fakes), storage conformance tests in `writer-storage`, and
  cross-implementation router integration tests in `writer-server/tests/`
  against fake loopback proxy endpoints with synthetic prose covering
  streaming, structured JSON, routing, consent fail-closed behavior, `429` cap
  errors, proxy-down degradation, and zero prose in logs.

## Acceptance criteria

* [ ] `writer-server` can route any ADR-permitted mode to a cloud alias via
  `WRITER_PROXY_URL` while another mode continues calling local Ollama
  directly at `OLLAMA_HOST`.
* [ ] Requests targeting a cloud model fail closed with a structured RFC 9457
  error and zero outbound proxy calls when cloud consent is absent or
  withdrawn.
* [ ] Cloud calls bypass local GPU permit contention and local RAM warnings,
  send `X-Writer-Run-Id` and bearer auth, surface proxy `429` and unreachable
  errors cleanly, and never log prose.
* [ ] Consent state and cloud model selections survive reloads and restarts on
  both filesystem and SQLite storage, and pre-existing data directories load
  cleanly.
* [ ] [service/openapi.json](../../service/openapi.json) and
  [webapp/src/api/generated/](../../webapp/src/api/generated/schema.d.ts) are
  regenerated in the same change.
* [ ] `tools/check` exits 0 with no proxy running, no credentials, and no
  network access to model providers.

## Prerequisites

* [Record the cloud model fallback ADR](./0040-cloud-model-fallback-adr.md)
* [Enforce Rust four-kind crate layering in tools/check](./0084-enforce-rust-crate-layering-in-tools-check.md)
