---
title: Keep the pair writer's conversations in the service
description: Bring backlog 60 and 61's provisional conversation path in line with ADR 0013 and ADR 0014, add the AgentStore trait and filesystem backend, store threads, content-addressed text snapshots, and audit records in the service, and run the conversation evaluation cases through it.
author: Tim Park
ms.date: 2026-11-30
ms.topic: reference
subsystems:
  - service
  - webapp
  - evals
estimated_reading_time: 3
---

## Story

As a writer, I want the service to keep my conversations with the pair
writer, with the text each turn discussed and what the agent read, so that
they outlast a reload or a restart, answered by a pair writer built the way
the agent ADRs decide and measured by the evaluation harness.

## Context

Backlog 60 and backlog 61 built a provisional conversation path: an agent
crate below `writer-api` with scripted and Ollama providers,
`service/prompts/` with [ADR 0010](../adrs/0010-pair-writing-models.md)'s
`conversation-grounded` prompt, and a stateless streaming endpoint, while
the webapp holds threads and what each turn read in memory.
[ADR 0013](../adrs/0013-pair-writing-agent-architecture.md) keeps the agent
in `writer-agent` with direct `reqwest` providers, splits `ChatProvider`
into `ModelProvider` and `AgentCoordinator`, adds a 2,000-word reserve for
living artifacts and recent thread history whenever the combined reading
exceeds 19,000 words, adds an optional `WRITER_PROMPTS_DIR` prompt override,
and evaluates through a `ServiceRuntime` HTTP/SSE adapter in `evals/`.
[ADR 0014](../adrs/0014-agent-conversations.md) adds the object-safe async
`AgentStore` trait and `agent_conformance_tests!` suite in `writer-storage`
(backed by plain atomic files and content-addressed SHA-256 text snapshots
under `.writer/agent/`), defines the `threads`, `turns`, `snapshots`,
`audit`, and `export` API resources with opaque keyset cursor pagination,
idempotent `findingId` handoffs, bounded 500-word revived-thread paragraph
diffs on the first follow-up turn, reference-counted snapshot garbage
collection on thread deletion, and `documentDeleted` marking when workspace
documents are deleted.
[ADR 0012](../adrs/0012-pair-writing-experience.md) fixes the conversation
experience they must keep, [ADR 0002](../adrs/0002-service-architecture.md)
sets the crate rules and the contract freshness test, and
[ADR 0004](../adrs/0004-api-conventions.md) sets the resource conventions.
[Backlog 34](./0034-assistant-pane-agent.md) moves the `Chat` tab onto these
resources, and [backlog 35](./0035-service-background-review.md) builds
background review on the same crate and `AgentStore`. If building reveals a
flaw in either ADR, amend it in the same pull request.

## Scope

* Evolve the provisional path as ADR 0013 specifies: split `ChatProvider`
  into `ModelProvider` and `AgentCoordinator` (keeping `reqwest`
  `OllamaProvider`, `ScriptedProvider`, and `UnconfiguredProvider`), reserve
  up to 2,000 words for living artifacts and recent history whenever the
  combined reading exceeds 19,000 words in `assemble_reading`, add the
  deterministic bounded 500-word paragraph diff on the first follow-up turn
  after a document edit (attached to the follow-up user message so later
  turns preserve Ollama's KV-cache prefix), and add `PromptRegistry` with
  the optional `WRITER_PROMPTS_DIR` runtime override.
* Add ADR 0014's domain types in `writer-domain`, the object-safe async
  `AgentStore` trait (starting with the snapshot, thread, turn, audit,
  deletion-hook, and export/import surface) and `agent_conformance_tests!` in
  `writer-storage`, and the plain atomic `.writer/agent/` filesystem backend
  sharing `.writer/lock` and `.writer/tmp/` atomic writes, including startup
  recovery for orphaned `streaming` turns and `refs.json`/`threads/index.json`
  rebuilds.
* Wire `WorkspaceStore::delete` and external-deletion reconciliation to
  `AgentStore::on_documents_deleted` so a deleted document's threads stay
  marked `documentDeleted = true` with their snapshots intact.
* Add ADR 0014's conversation and snapshot resources:
  `GET /api/v1/threads` (opaque keyset cursor pagination with `documentId`,
  `cursor`, and `limit`), `POST /api/v1/threads` (idempotent by `threadId`
  and `findingId`), `GET /api/v1/threads/{threadId}`,
  `GET /api/v1/threads/{threadId}/turns` (cursor-paginated),
  `POST /api/v1/threads/{threadId}/turns` (SSE `started` -> `delta` ->
  `done`/`error`, enforcing one streaming turn at a time with `409 conflict`,
  recording both exact read snapshots and whole-draft `draftSnapshotId`s,
  finishing turns on SSE disconnect with `unread = true`, and persisting
  `failed` turns with partial replies),
  `DELETE /api/v1/threads/{threadId}/stream` (explicit writer `Stop`
  cancelling the active turn and persisting partial text as `status:
  "stopped"`),
  `PUT /api/v1/threads/{threadId}/read`,
  `GET /api/v1/threads/{threadId}/audit`,
  `GET /api/v1/threads/{threadId}/export` (`format=markdown|json`, optional
  `includeSnapshots=true`), `DELETE /api/v1/threads/{threadId}` (cancelling
  in-flight generation and reference-counted snapshot GC), and
  `GET /api/v1/snapshots/{snapshotId}`. Regenerate `service/openapi.json`
  and the webapp's client, keeping backlog 60's provisional
  `POST /api/v1/pair-writer/replies` working until backlog 34 removes it.
* Add synthetic evaluation cases to `evals/` for at least three requests
  about a passage: ideas to improve it, ideas to develop it further, and
  other ideas to explore. Add ADR 0013's `ServiceRuntime` HTTP/SSE adapter
  in `evals/`, run the cases through the service, and commit the result
  summary.
* Keep the scripted provider answering through the stored resources, so
  tests run without a model provider.
* Update `service/README.md` and `service/AGENTS.md` with the resources,
  `AgentStore` storage layout, and commands.

## Acceptance criteria

* [ ] `AgentStore` passes `agent_conformance_tests!` on the filesystem
  backend; threads, turns, content-addressed SHA-256 snapshots (stored once
  per distinct text), and audit records survive a service restart; and
  deleting a thread removes everything it recorded plus unreferenced
  snapshots while leaving every document unchanged.
* [ ] Deleting a document marks its threads `documentDeleted = true` while
  keeping their turns and snapshots readable via `GET /api/v1/snapshots/{snapshotId}`.
* [ ] A revived thread's first follow-up turn sets
  `continuedAgainstCurrentDraft = true` and injects the bounded 500-word
  paragraph diff, while `POST /api/v1/threads` with the same `findingId`
  returns `200` with the existing thread.
* [ ] The conversation evaluation cases run through the service via
  `ServiceRuntime`, and their result summary is committed.
* [ ] The conversation behaviors backlog 60 and 61 deliver still pass their
  tests.
* [ ] No message, reply, title, or snapshot text appears in a log line or
  error response, and the synthetic marker test covers every new route.
* [ ] No prompt, evaluation case, fixture, or log contains a real manuscript
  or credential.
* [ ] `tools/check` exits 0 without Ollama, a model, provider credentials, or
  network access to model providers.

## Prerequisites

None.
