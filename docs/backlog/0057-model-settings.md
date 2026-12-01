---
title: Choose the model for each mode in settings
description: Let the writer choose, from the models Ollama has pulled, the model behind conversation and later background review, switched at run time without a code change or restart.
author: Tim Park
ms.date: 2026-11-30
ms.topic: reference
subsystems:
  - service
  - webapp
estimated_reading_time: 2
---

## Story

As a writer, I want to choose which local model answers me so that I can use
a newer or smaller model the moment I pull it, without waiting for a release
of Writer.

## Context

[ADR 0010](../adrs/0010-pair-writing-models.md) chose the first models and
smaller tiers for smaller machines, and expects new open-weight releases
about every six months. [ADR 0013](../adrs/0013-pair-writing-agent-architecture.md)
defines how `AgentCoordinator` configures a model per mode
(`WRITER_CONVERSATION_MODEL`, `WRITER_REVIEW_MODEL`, and runtime switching
behind `Arc<RwLock<ModelSettings>>` initialized from persisted workspace
settings), [backlog 12](./0012-first-pair-writing-agent.md) introduces
`AgentCoordinator` and `ModelProvider` on
[ADR 0014](../adrs/0014-agent-conversations.md)'s `AgentStore` layout,
and backlog 61 reads the conversation model from
settings at start and answers in the `Chat` tab. Background review arrives
with [backlog 35](./0035-service-background-review.md), which adds its mode
to these settings. Comparing models side by side on the writer's own work
follows in [backlog 55](./0055-compare-models-in-use.md).

## Scope

* List the models Ollama has pulled via `/api/tags` on `OllamaProvider`,
  and mark the ones ADR 0010 measured with their measured memory and speed
  from the harness's result summaries.
* Store persisted per-mode `ModelSettings` in `AgentStore` (`AgentSettings`
  in `settings.json` / `agent_settings`) as ADR 0013 and ADR 0014 decide,
  wired into `AgentCoordinator`'s `Arc<RwLock<ModelSettings>>`
  starting with conversation, so a later mode adds its own entry.
* Switch the model for a mode at run time without restarting the service,
  validating via `/api/tags`, clearing cached `/api/show` thinking metadata
  for that mode, extending `GET /api/v1/pair-writer` with per-mode
  readiness, and exposing the settings through the API under
  [ADR 0004](../adrs/0004-api-conventions.md). Regenerate
  `service/openapi.json` and the webapp's API client.
* Add a keyboard-operable, accessible settings control for each mode, and
  warn when the chosen model is not pulled, is unreachable, or exceeds the
  machine's memory as ADR 0010 sizes it.
* Add service, webapp, and browser tests with the fake provider.

## Acceptance criteria

* [ ] Switching the conversation model in settings takes effect on the next
  message without restarting the service.
* [ ] A model that Ollama has not pulled cannot be chosen silently; the
  webapp says why.
* [ ] The choice survives a reload and a service restart.
* [ ] `tools/check` exits 0 without Ollama, a model, or network access to
  model providers.

## Prerequisites

* [Keep the pair writer's conversations in the service](./0012-first-pair-writing-agent.md)
