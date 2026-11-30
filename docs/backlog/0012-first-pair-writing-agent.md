---
title: Keep the pair writer's conversations in the service
description: Bring backlog 60 and 61's provisional conversation path in line with the agent architecture and conversations ADRs, store threads, what each turn read, and audit records in the service, and run the conversation evaluation cases through it.
author: Tim Park
ms.date: 2026-11-27
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 2
---

## Story

As a writer, I want the service to keep my conversations with the pair
writer, with the text each turn discussed and what the agent read, so that
they outlast a reload or a restart, answered by a pair writer built the way
the agent ADRs decide and measured by the evaluation harness.

## Context

Backlog 60 and
backlog 61 built a provisional conversation
path: an agent crate below `writer-api` with scripted and Ollama providers,
`service/prompts/` with [ADR 0010](../adrs/0010-pair-writing-models.md)'s
`conversation-grounded` prompt, and a stateless streaming endpoint, while
the webapp holds threads and what each turn read in memory.
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) keeps the agent
in `writer-agent` with direct `reqwest` providers, splits `ChatProvider`
into `ModelProvider` and `AgentCoordinator`, adds a 2,000-word reserve for
living artifacts and recent thread history whenever the combined reading
exceeds 19,000 words, adds an optional `WRITER_PROMPTS_DIR` prompt override,
and evaluates through a `ServiceRuntime` HTTP/SSE adapter in `evals/`. The
conversations ADR
from [backlog 37](./0037-agent-conversations-adr.md) decides how the
service stores threads, what each turn read, and audit records, and the
resources that expose them.
[ADR 0012](../adrs/0012-pair-writing-experience.md) fixes the conversation
experience they must keep, [ADR 0002](../adrs/0002-service-architecture.md)
sets the crate rules and the contract freshness test, and
[ADR 0004](../adrs/0004-api-conventions.md) sets the resource conventions.
[Backlog 34](./0034-assistant-pane-agent.md) moves the `Chat` tab onto these
resources, and [backlog 35](./0035-service-background-review.md) builds
background review on the same crate. If building reveals a flaw
in either ADR, amend it in the same pull request.

## Scope

* Evolve the provisional path as ADR 0013 specifies: split `ChatProvider`
  into `ModelProvider` and `AgentCoordinator` (keeping `reqwest`
  `OllamaProvider`, `ScriptedProvider`, and `UnconfiguredProvider`), reserve
  up to 2,000 words for living artifacts and recent history whenever the
  combined reading exceeds 19,000 words in `assemble_reading`, and add
  `PromptRegistry` with the optional `WRITER_PROMPTS_DIR` runtime override,
  keeping every ADR 0012 behavior that backlog 60 and 61 deliver.
* Add the conversation resources the conversations ADR defines: threads
  with their document, optional finding, title, last activity, and unread
  state; turns with their selection, added documents, status, the document
  sources they read, and audit record; listing by document or workspace;
  threads kept, marked, when their document is deleted; and permanent
  deletion of a thread with everything it recorded, without touching any
  document. Regenerate `service/openapi.json` and the webapp's client, and
  keep backlog 60's provisional endpoint working until backlog 34 moves the
  webapp onto these resources.
* Add synthetic evaluation cases to `evals/` for at least three requests
  about a passage: ideas to improve it, ideas to develop it further, and
  other ideas to explore. Run them through the service the way the agent
  ADR decides, and commit the result summary.
* Keep the scripted provider answering through the stored resources, so
  tests run without a model provider.
* Update `service/README.md` and `service/AGENTS.md` with the resources,
  storage, and commands.

## Acceptance criteria

* [ ] Threads, turns, the sources each turn read, and audit records survive
  a service restart, and deleting a thread removes everything it recorded
  and leaves every document unchanged.
* [ ] The conversation evaluation cases run through the service as the
  agent ADR decides, and their result summary is committed.
* [ ] The conversation behaviors backlog 60 and 61 deliver still pass their
  tests.
* [ ] No message or document text appears in a log line or error response,
  and the synthetic marker test covers the new resources.
* [ ] No prompt, evaluation case, fixture, or log contains a real manuscript
  or credential.
* [ ] `tools/check` exits 0 without Ollama, a model, provider credentials, or
  network access to model providers.

## Prerequisites

* [Record the agent conversations ADR](./0037-agent-conversations-adr.md)
