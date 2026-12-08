---
title: Backlog
description: Prioritized index of planned work for the Writer service and clients
author: Tim Park
ms.date: 2026-12-08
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

| #  | Work item                                                                                                           | Subsystems                       | Outcome                                                                                          | Prerequisite   |
|----|---------------------------------------------------------------------------------------------------------------------|----------------------------------|--------------------------------------------------------------------------------------------------|----------------|
| 74 | [Speed up browser test runtime and remove workspace bloat](./0074-faster-browser-test-runtime.md)                   | `webapp`, `service`              | Individual browser tests drop workspace bloat, artificial sleeps, and dev-server waterfalls.     | None           |
| 75 | [Isolate Playwright workers with per-worker services](./0075-isolated-worker-services-and-e2e-matrix.md)            | `webapp`, `repository`           | Each Playwright worker gets an isolated service, removing serial chains locally and in CI.       | 74             |
| 79 | [Audit Rust crates for four-kind layering remediations](./0079-audit-rust-crate-layering.md)                        | `service`, `repository`          | Service crates are audited against the four-kind taxonomy and remediation stories are filed.     | None           |
| 67 | [Add transcript inspection and reference-solution validation](./0067-eval-transcripts-and-reference-solutions.md)   | `evals`                          | An inspect command renders local transcripts, and cases carry verified references.               | None           |
| 69 | [Add balanced negative and boundary cases for conversation and review](./0069-balanced-negative-eval-cases.md)      | `evals`                          | Conversation and review cases test restraint, missing facts, and non-contradictions.             | None           |
| 68 | [Separate capability and regression suites with baseline diffing](./0068-capability-regression-eval-suites.md)      | `evals`                          | Saturated tasks move to a regression suite with diffing, and harder cases add headroom.          | None           |
| 43 | [Measure cloud models for pair writing](./0043-cloud-model-evals.md)                                                | `evals`                          | Cheap and frontier cloud models are measured beside local ones for quality and price.            | 67, 69, 68     |
| 40 | [Record the cloud model fallback ADR](./0040-cloud-model-fallback-adr.md)                                           | `service`, `webapp`              | An accepted ADR decides whether and where a cloud model backs up the local one.                  | 43             |
| 76 | [Add cloud proxy model provider, routing, and consent in the service](./0076-service-cloud-model-proxy-provider.md) | `service`                        | Service routes cloud aliases via the local proxy alongside direct Ollama with consent gating.    | 40             |
| 77 | [Add cloud model selection, consent, and disclosure UX](./0077-webapp-cloud-model-settings-and-consent.md)          | `webapp`                         | Writers opt into cloud models, mix local and cloud per mode, and see cloud disclosures.          | 76             |
| 78 | [Support local-vs-cloud blind A/B trials and service evals](./0078-cloud-ab-trials-and-service-evals.md)            | `service`, `webapp`, `evals`     | Writers run local-vs-cloud blind A/B trials with cost stats, and ServiceRuntime covers cloud.    | 77             |
| 70 | [Add multi-turn and stateful service evals through ServiceRuntime](./0070-multi-turn-stateful-service-evals.md)     | `evals`, `service`               | Service evals test multi-turn threads, history budgets, handoffs, and edit state.                | None           |
| 63 | [Measure the remaining background agents](./0063-remaining-background-agent-evals.md)                               | `evals`                          | The remaining seven first-wave agents are measured on local models with a first prompt.          | None           |
| 50 | [Track open threads and keep a reverse outline](./0050-threads-and-outline.md)                                      | `service`, `webapp`, `evals`     | Writers see what each scene does and which setups have no payoff.                                | None           |
| 51 | [Review finished chapters](./0051-chapter-review.md)                                                                | `service`, `webapp`, `evals`     | Settled chapters get pacing, voice, and first-reader reviews from story notes and outline.       | 50             |
| 53 | [Check the writer's own rules](./0053-writer-rules.md)                                                              | `service`, `webapp`, `evals`     | Writers set style rules, and background review flags text that breaks them.                      | 63             |
| 52 | [Recap the last session when Writer opens](./0052-session-recap.md)                                                 | `service`, `webapp`, `evals`     | Returning writers get workspace, folder, and document recaps with a suggested next step.         | 63             |
| 54 | [Turn background agents on and off across the workspace tree](./0054-agent-settings-tree.md)                        | `service`, `webapp`              | Writers turn agents on or off for folders and documents, inherited down the tree.                | 50, 51, 52, 53 |
| 59 | [Measure battery drain and host typing during review](./0059-battery-and-typing-check.md)                           | `evals`, `webapp`                | ADR 0010 records unplugged battery drain and host-browser typing during review.                  | None           |
| 58 | [Check technical nonfiction](./0058-nonfiction-agents.md)                                                           | `service`, `webapp`, `evals`     | Technical books get terminology, concept order, code, and cross-reference checks.                | 54             |
| 42 | [Measure the pair writer in Spanish](./0042-spanish-pair-writing-evals.md)                                          | `evals`, `service`               | Spanish cases measure the local models, and the model ADR names Spanish models.                  | None           |
