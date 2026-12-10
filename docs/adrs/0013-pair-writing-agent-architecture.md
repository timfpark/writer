---
title: "ADR 0013: Pair-writing agent architecture"
description: Keeps the pair-writing agent inside the Rust service in writer-agent using direct async reqwest providers on Tokio without a third-party framework, defines multi-stage agent chaining, quietness gates, passage anchors, SSE findings and event streams, OS power-state reporting, compile-time embedded prompts with an override, and service-level evaluation through evals/
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
status: Accepted
subsystems:
  - service
  - webapp
keywords:
  - adr
  - agent
  - rust
  - ollama
  - streaming
  - sse
  - background review
  - chaining
  - passage anchors
estimated_reading_time: 18
---

## Status

Accepted on 2026-11-29; amended on 2026-12-02 after
[ADR 0010](./0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02)'s
pause-agent evaluation to separate Tier 1 short-pause review configuration
from Tier 2 chapter-settled review and record Tier 1 latency status; and
amended on 2026-12-10 by [ADR 0017](./0017-cloud-model-fallback.md) to add
`ProxyProvider` in `writer-provider-proxy` alongside direct `OllamaProvider`,
side-by-side per-mode local/cloud routing, decoupling of cloud calls from
local GPU permits and battery duty-cycle budgets, server-side fail-closed
consent enforcement (`consentRequired` 403), `budgetExceeded` (429) mapping,
non-prose `X-Writer-Run-Id` scoping, and independent Ollama vs. proxy
readiness.

This record settles the agent follow-up left open in
[ADR 0002](./0002-service-architecture.md#follow-up-decisions) ("Agent
framework, model providers, prompt loading, and evaluation running") and the
passage-naming follow-up left open in
[ADR 0008](./0008-editor.md#follow-up-decisions). It builds on and refines the
provisional path delivered in backlog 60, backlog 61, and backlog 62, satisfies
the six continuity-chaining requirements recorded in
[ADR 0010](./0010-pair-writing-models.md#requirements-on-the-agent-architecture),
the background-agent requirements of
[ADR 0011](./0011-background-agents-ux.md#requirements-on-downstream-adrs-and-backlog),
and the experience requirements and targets of
[ADR 0012](./0012-pair-writing-experience.md#agent-architecture-adr-backlog-10).
Persistence schemas and conversation resources are settled in
[ADR 0014](./0014-agent-conversations.md).

## Decision summary

* Keep the pair-writing agent inside the Rust service in
  [writer-agent](../../service/crates/writer-agent/), below `writer-api` in
  [ADR 0002](./0002-service-architecture.md)'s downward dependency graph,
  exposing no axum, Tower, or utoipa types. Do not move the agent into a
  separate Python or TypeScript process or into the browser;
  [ADR 0001](./0001-monorepo-structure.md) and ADR 0002 remain unchanged.
* Build directly on `reqwest` 0.13 (`.no_proxy()`, no TLS/C dependencies for
  local `http://` Ollama), `serde_json`, and Tokio behind Writer's own narrow
  async `ModelProvider` trait, rather than adopting a third-party Rust agent
  framework (`rig-core`, `genai`, `ollama-rs`) or a Python framework
  (PydanticAI, LangGraph). Keep `ScriptedProvider` and `UnconfiguredProvider`
  for deterministic offline tests, and add `ProxyProvider` in a dedicated
  `writer-provider-proxy` crate alongside direct `OllamaProvider` per
  [ADR 0017](./0017-cloud-model-fallback.md) so opted-in cloud modes route
  through [ADR 0016](./0016-cloud-model-proxy.md)'s local proxy without
  acquiring Ollama's local GPU permit or holding Azure credentials.
* Run background review and multi-stage agent chains as managed Tokio tasks
  under a single `AgentCoordinator` inside `writer-agent` with a single GPU
  execution permit per Ollama host. Starting a chat turn cancels any active
  background task immediately via `tokio::sync::watch` and `JoinHandle::abort`
  (measured at 0.09 to 0.12 ms in the spike, zero extra crates), restoring full
  chat throughput on both two-model (48 GB+) and single-model (32 GB) tiers;
  preempted pause reviews end cleanly and resume on the next pause after the
  reply ends, while preempted chapter-settled jobs re-enqueue once the reply
  releases the permit.
* Split triggers by ownership: the webapp detects ADR 0011/0012's short typing
  pause (using the cadence reported by the service from OS power state) and
  submits changed passages over SSE (`POST /api/v1/documents/{documentId}/reviews`,
  finalized by [ADR 0014](./0014-agent-conversations.md), distinct from
  backlog 62's provisional JSON route), aborting only when an edit touches a
  passage under review and holding underlines until the next pause. The
  service owns
  chapter-settled extractions, deterministic code-side artifact merges
  (measured at 35 us in Rust), chained downstream checks (`Continuity check`,
  `Character voice`, `Scene purpose and pacing`), entity-aware sibling rechecks,
  cross-document finding deduplication, and bottom-up recursive `Session recap`
  rollups.
* Stream pause-triggered findings over `POST` SSE so faster agents land before
  slower ones, and deliver asynchronous chapter-settled findings, living
  artifact updates, session-recap updates, and status/power transitions over a
  single `GET /api/v1/pair-writer/events` SSE stream backed by REST `GET`
  snapshots for load and reconnect resync.
* Standardize dual-layer passage anchors: live sessions track
  `{ documentId, passageId, blockKind, contentHash, startOffset, endOffset, quote }`
  using UTF-16 code-unit offsets within each top-level ProseMirror block and
  dual inward/outward `tr.mapping.map` to separate untouched shifts, in-place
  edits (`Passage changed`), and deletions; durable findings persist
  multi-document `passages[]` with exact verbatim `quote` and `contentHash` so
  reopening a document reattaches strictly by exact quote without applying
  agent text.
* Configure per-mode models from the environment (`WRITER_PAIR_WRITER`,
  `OLLAMA_HOST`, `WRITER_CONVERSATION_MODEL`, `WRITER_PAUSE_REVIEW_MODEL`,
  `WRITER_REVIEW_MODEL`) with
  runtime switching in backlog 57, report
  per-mode readiness and OS power state (`/usr/bin/pmset` on macOS via Tokio's
  `process` feature, `/sys/class/power_supply/` on Linux, zero `unsafe` code)
  from `GET /api/v1/pair-writer`, and map failures to
  [ADR 0004](./0004-api-conventions.md)'s `unavailable`, `upstreamFailed`, and
  `upstreamTimeout` codes with zero prose logged.
* Keep prompt templates in [service/prompts/](../../service/prompts/) using the
  `[system]` / `[user]` format and 12-char SHA-256 version suffix
  (`<name>@<digest>`) shared with `evals/prompts/`, embedded at compile time
  via `include_str!` by default with an optional `WRITER_PROMPTS_DIR` runtime
  override for iteration.
* Run `evals/` conversation and background-agent cases against the real service
  through a standard-library Python `ServiceRuntime` adapter calling `/api/v1/`
  over HTTP and SSE. Keep `tools/check` completely offline with no Ollama,
  models, credentials, or network access to model providers.

## Context

[ADR 0001](./0001-monorepo-structure.md#coding-agents-and-the-product-agent)
placed the pair-writing agent inside `service/`, with prompts in
`service/prompts/` and model evaluations in `evals/`.
[ADR 0002](./0002-service-architecture.md) placed an agent crate below
`writer-api` on Tokio with outbound async calls and SSE streaming, leaving the
agent framework, model providers, prompt loading, and evaluation running to
this decision. When ADR 0001 rejected a separate `agent/` subsystem, the pair
writer was expected to answer one request at a time. Since then,
[ADR 0011](./0011-background-agents-ux.md) defined fifteen Wave 1 background
agents across pause, chapter-settled, and idle triggers with living artifacts,
[ADR 0012](./0012-pair-writing-experience.md) set concrete latency, memory,
battery, and typing targets, and
[ADR 0010](./0010-pair-writing-models.md#story-notes-and-continuity-chaining-2026-11-28)
proved that closing the continuity disconnect gap requires multi-stage
chapter-by-chapter story-notes extraction, deterministic merging, incremental
rechecks, and schema-constrained JSON output.

Before fixing the architecture, backlog 60, backlog 61, and backlog 62 built a
provisional end-to-end path inside `service/crates/writer-agent/`,
`service/crates/writer-api/`, `service/prompts/`, and `webapp/`:

* `writer-agent` implemented `ChatProvider`, 19,000-word reading assembly,
  `PromptTemplate` loading (`conversation-grounded@c0a3c0b9f874`),
  `OllamaProvider` on `reqwest` 0.13.5, `ScriptedProvider`,
  `UnconfiguredProvider`, and deterministic scripted rules for the five
  pause-triggered agents.
* Reference-laptop measurements through `writer-server` (Apple M5 Max, 128 GB,
  Ollama 0.40.17, `gemma4:31b-mlx`) showed 50 to 90 ms service + SSE framing
  overhead, scene first tokens in 1.19 to 2.35 s, cached follow-ups in 0.52 to
  0.73 s at 33.8 to 43.1 tok/s, immediate upstream TCP cancellation on SSE
  disconnect, and zero typing-latency regression on a 1 MiB manuscript with
  underlines active and a review in flight.
* Those deliveries also surfaced three gaps this record addresses: over-limit
  documents (past 19,000 words) consumed the full word budget and dropped all
  thread history on follow-up turns; pause reviews returned a single JSON batch
  rather than streaming incremental agent results; and the provisional path did
  not yet exercise Ollama structured JSON outputs, multi-stage chaining,
  chat-preempts-review scheduling (including ADR 0010's unmeasured single-model
  32 GB tier), or OS power-state reading.

To test the Rust assumption against those remaining gaps before deciding, we
ran a throwaway Rust spike (kept out of the repository) against local Ollama
0.40.19 on the reference laptop using only crates already in
`service/Cargo.lock` (`reqwest` 0.13.5, `tokio` 1.54.1, `serde_json` 1.0.154)
under `#![forbid(unsafe_code)]`.

## Decision drivers

* Serve ADR 0012's latency, memory, battery, and typing targets on local
  hardware, including single-model (32 GB) and two-model (48 GB+) machines.
* Guarantee deterministic control over KV-cache prompt prefixes, structured
  JSON schemas, immediate TCP cancellation on edit or chat preemption, and
  zero prose logging or proxy leakage.
* Support ADR 0010's multi-stage story-notes and continuity chain, ADR 0011's
  fifteen Wave 1 agents and recursive session recaps, and ADR 0011's nonfiction
  extension seams without over-engineering unneeded ReAct tool machinery.
* Keep local deployment, development container maintenance, and `tools/check`
  simple, fast, deterministic, and completely offline.
* Preserve a clean boundary for opt-in cloud fallback through
  [ADR 0016](./0016-cloud-model-proxy.md)'s local proxy under
  [ADR 0017](./0017-cloud-model-fallback.md).

## Where the agent runs and capability comparison

### Considered locations

1. Crate inside the Rust service (`service/crates/writer-agent/`, chosen):
   one executable (`writer-server`), one Tokio runtime, one OpenAPI contract,
   direct access to workspace/conversation storage through trait interfaces,
   shared cancellation primitives between HTTP handlers and background tasks,
   and zero extra language runtime or IPC layer.
2. Separate local Python process (`agent/`) using PydanticAI or LangGraph:
   gains access to mature Python agent ecosystems, built-in validation retries
   (PydanticAI), and graph checkpointers (LangGraph), at the cost of a second
   local server, an internal HTTP/IPC contract between `writer-server` and
   `agent/`, breaking ADR 0001's standard-library-only Python rule (adding `uv`
   and packages through `https://packagefeedproxy.microsoft.io/pypi/simple/`),
   a new `.devcontainer/` runtime and `tools/check` phase, coordinated startup
   and shutdown supervision, packaging a Python environment for local users,
   and duplicating storage or document-reading plumbing across processes.
3. Separate local TypeScript process: shares a language with `webapp/`, but
   still incurs every multi-process, IPC, supervision, and packaging cost of
   option 2 while adding a Node.js server dependency that ADR 0003 explicitly
   avoids.
4. In the browser (`webapp/`): rejected. Calling loopback Ollama directly from
   the browser violates ADR 0001/0003's same-origin `/api/` boundary and
   requires permissive Ollama CORS settings; Safari and WebKit expose no Web
   Battery Status API (ADR 0011); background chains cannot persist or survive
   tab reloads; and future cloud-proxy calls must never originate from the
   browser.

### Capability-by-capability comparison

We evaluated every capability ADR 0011 and ADR 0012 require from an agent
architecture, comparing building directly in Rust (grounded in backlog 60 to
62's provisional path and the throwaway Rust spike below) against maintained
Rust crates and adopting PydanticAI or LangGraph in a separate Python process
(evaluated through documentation and API review rather than a Python spike):

| Capability                         | Writer's actual need                                                                        | Maintained Rust crates (2026, docs review)                            | Direct Rust in `writer-agent` (provisional path + spike)                                | Python process (PydanticAI / LangGraph, docs review)                                  |
|------------------------------------|---------------------------------------------------------------------------------------------|-----------------------------------------------------------------------|-----------------------------------------------------------------------------------------|---------------------------------------------------------------------------------------|
| Provider abstraction               | Ollama local HTTP now; OpenAI-compatible local proxy later (backlog 40); scripted fake      | `rig-core` 0.47, `genai` 0.7, `ollama-rs` 0.3.6                       | Narrow internal `ModelProvider` trait + ~400-line `reqwest` adapter per wire format     | Broad 30+ provider matrix; overkill for 2 local wire formats                          |
| Streaming and cancellation         | Token SSE to browser; immediate TCP abort on client disconnect, edit, or chat preemption    | Supported, but abstractions hide TCP drop semantics and `think`       | Direct `reqwest::Response::chunk()` + `tokio::select!` on `watch` / `JoinHandle::abort` | Good async streaming, but adds an extra HTTP/SSE hop across processes                 |
| Schema-constrained JSON output     | Ollama `format` JSON Schema for extraction, findings, and continuity (100% valid in 0010)   | `schemars` 1.0 + `serde_json`, or `rig-core` extractors               | Static/derived JSON Schema passed in `/api/chat` `format` + `serde::Deserialize`        | Best-in-class Pydantic model validation and auto-retry                                |
| Tool calls                         | None for Wave 1; pair writer is advice-only with deterministic app-controlled context       | `rig-core` `#[tool]` macro                                            | Not needed; deterministic Rust code loads artifacts and chapters directly               | Rich ReAct tool-calling loops and sandboxes, unused by Writer                         |
| Retries, timeouts, error mapping   | Separate connect/first-chunk/idle timeouts; map to ADR 0004 `ProblemCode`; no prose leak    | Crate-specific error enums requiring wrapper translation              | Explicit timeouts + bounded JSON-parse retry + direct `ReplyErrorKind` mapping          | Built-in HTTP/validation retries; must still map errors across IPC                    |
| Context assembly and KV cache      | 19,000-word budget, history reserve, byte-identical system+document prefix, `num_ctx`       | Most frameworks rebuild message arrays and obscure exact prefix       | Full byte-level control in `reading.rs` and `prompt.rs` (proven 0.52 to 0.73 s)         | Requires fighting framework history managers to preserve KV prefixes                  |
| Multi-stage chaining and merging   | Fixed DAG: extract -> deterministic code merge -> continuity/voice/pacing; sibling checks   | `rs-graph-llm`, `rig::pipeline`                                       | Plain async Rust functions + deterministic `BTreeMap` merge (35 us measured)            | LangGraph state graphs excel at dynamic cyclic agents; fixed DAG is trivial in Rust   |
| Structural quietness and caps      | Word floors, code-block/table/heading/dialogue checks, 3/scene & 6/chapter density caps     | Application logic in any language                                     | Pure zero-I/O Rust functions running in microseconds before any model call              | Easy in Python, but duplicates document inspection across processes                   |
| Tracing, privacy, audit metrics    | Zero prose in logs or errors; `no_proxy()`; `#![forbid(unsafe_code)]`; Ollama timings       | `rig-core` OpenTelemetry; third-party crates may log payloads         | `tracing` with structural fields only + synthetic-marker privacy tests in CI            | Observability integrations (Logfire/LangSmith) can capture prompts unless turned off  |
| Evaluation harness                 | Offline synthetic cases + LLM judge + result summaries (`evals/`)                           | `evals/` already exists in stdlib Python                              | `evals/` calls `writer-server` over HTTP/SSE via a ~60-line stdlib adapter              | Could import the agent directly, or call it over HTTP to preserve ADR 0001's boundary |

### Empirical evidence from provisional path and throwaway spike

The decision rests on measurements rather than estimates:

1. Provisional conversation path (backlog 60 and backlog 61, `gemma4:31b-mlx`,
   `conversation-grounded@c0a3c0b9f874`, through `POST /api/v1/pair-writer/replies`):
   * Service + SSE framing overhead was 50 to 90 ms (`serviceTtftMs` vs.
     `clientTtftMs`).
   * Scene first reads (633 words) started in 1.19 to 2.35 s at 36.8 to 39.6
     tok/s; follow-ups hit Ollama's KV cache in 0.52 to 0.71 s at 33.8 to 41.4
     tok/s.
   * Chapter first reads (1,179 words) started in 3.10 to 3.68 s; follow-ups
     started in 0.56 to 0.73 s at 37.0 to 43.1 tok/s.
   * Over-limit reads (20,008 words windowed to 19,000 words) started in 52.33
     to 56.68 s on Turn 1 and 3.65 to 4.30 s on Turn 2 at 19.6 to 22.0 tok/s,
     revealing that windowing to the full 19,000 words left zero words for
     thread history (`droppedHistoryTurns = 2`).
2. Provisional findings path (backlog 62, Playwright on 1 MiB manuscript):
   * Per-top-level-block `passageId` tracking updated in O(changed blocks) with
     zero typing-latency regression in `responsiveness.spec.ts`.
   * UTF-16 code-unit offsets within each block avoided UTF-8/UTF-16 skew on
     curly quotes, accents, and emoji, and ProseMirror's dual inward/outward
     `tr.mapping.map` cleanly separated adjacent typing, in-place edits
     (`Passage changed`), and deletions.
3. Throwaway Rust spike (2026-11-29, reference laptop, Ollama 0.40.19,
   `#![forbid(unsafe_code)]`, only `reqwest` 0.13.5, `tokio` 1.54.1, `serde`,
   and `serde_json`, ~250 lines, removed before commit):
   * Schema-constrained structured JSON + chaining (`bellfoundry-ch1.md` ->
     deterministic Rust merge -> `bellfoundry-ch2.md` continuity check on
     `muse-glimmer:30b-mlx`, `think: "low"`): extracted 15 entries in 20.35 s
     (1,078 prompt / 1,032 output tokens), merged 11 canonical entities in 35
     microseconds (0.035 ms), and detected the planted cross-chapter disconnect
     in 13.78 s (1,770 prompt / 498 output tokens) with 100% valid typed
     `serde` deserialization and 2/2 (100%) verbatim anchored quotes.
   * Two-model preemption (`muse-glimmer:30b-mlx` review aborted after 2 s when
     `gemma4:31b-mlx` chat starts): Rust task abort dropped the upstream HTTP
     connection in 0.12 ms; chat started in 2.27 s at 31.2 tok/s (compared to
     14.6 tok/s when both ran concurrently in ADR 0010).
   * Single-model 32 GB tier (`gemma4:31b-mlx` serving both review and chat,
     which ADR 0010 left open for this ADR to measure): running concurrently
     degraded chat to 3.70 s TTFT (missing the 3 s target) and 22.7 tok/s
     (15.31 s total); preempting the review aborted it in 0.09 ms and restored
     chat to 2.66 s TTFT (meeting the 3 s target) and 33.9 tok/s (8.73 s
     total).
   * macOS OS power state without `unsafe` or C FFI: invoking `/usr/bin/pmset
     -g batt` and `/usr/bin/pmset -g` via `tokio::process::Command` (enabling
     Tokio's `process` feature) parsed AC power, 100% charge, and `powermode`
     / `lowpowermode` in 17.6 ms.

### Why Rust stays the right bet

Writer's pair writer does not need open-ended autonomous tool loops, vector
databases, or dynamic multi-agent chat graphs. It needs deterministic,
low-overhead orchestration over fixed literary pipelines, exact KV-cache
prefix layout, immediate cancellation when a writer types or asks a question,
strict privacy (`no_proxy()`, zero prose logging, `#![forbid(unsafe_code)]`),
and tight integration with local storage and OS power state. Every one of those
capabilities is cleaner, faster, and smaller in Rust with coding agents than
maintaining a second Python runtime, its proxy-installed dependency tree, an
IPC contract, and multi-process lifecycle management. Keeping the agent in
`service/crates/writer-agent/` means ADR 0001 and ADR 0002 need no structural
amendments.

## Decision

### Framework vs. direct client and provider abstraction

Call model providers directly over HTTP with `reqwest` 0.13 (`.no_proxy()`,
`default-features = false`, `features = ["json"]`) behind Writer's own narrow
async traits in `writer-agent`, rather than adopting a third-party framework or
provider SDK.

We weighed four options inside Rust:

1. Direct `reqwest` + `serde_json` behind a narrow `ModelProvider` trait
   (chosen): adds zero dependencies beyond what `service/Cargo.lock` already
   pins, keeps full control over Ollama's `think`, `keep_alive`, `format` JSON
   Schema, `num_ctx`, `eval_duration` metrics, and `.no_proxy()` isolation, and
   eliminates third-party 0.x churn and unexpected prompt logging.
2. `rig-core` (0.47.x): active and feature-rich, with 20+ providers and
   extractors, but still 0.x with frequent breaking changes, brings a large
   transitive tree oriented around embeddings, vector stores, and ReAct tools
   that Writer does not use, and abstracts away Ollama-specific fields
   (`think` levels, `keep_alive`, nanosecond prompt/eval timings) that ADR 0010
   and ADR 0012 rely on.
3. `genai` (0.7.x): lighter multi-provider client covering OpenAI, Anthropic,
   Gemini, and Ollama, but still wraps provider-specific controls (`think`
   level discovery via `/api/show`, `/api/tags` pulled-model listing,
   `keep_alive`, and detailed local timing metrics) behind lowest-common-denominator
   types that force raw fallback calls anyway.
4. `ollama-rs` (0.3.6): Ollama-specific wrapper with slower release cadence
   than Ollama itself (risking lag on new Ollama fields such as named `think`
   levels or MLX runner metadata), and offers no path to future cloud-proxy
   providers without writing our own abstraction layer above it anyway.

`writer-agent` defines two clean internal layers:

* `ModelProvider` (low-level runtime transport): checks reachability, lists
  available models, streams chat completions (`stream_chat`), and executes
  schema-constrained JSON completions (`complete_structured`), returning typed
  events, parsed JSON text, and runtime metrics (`ReplyMetrics`), and cancelling
  immediately when its returned future or stream is dropped.
* `AgentCoordinator` (application-level pair-writing engine): owns reading
  assembly, prompt rendering, the single GPU execution permit, chat preemption,
  structural quietness gates, density caps, multi-stage chains, deterministic
  artifact merging, OS power policy, and global Pause, calling `ModelProvider`
  and narrow async storage traits.

`OllamaProvider` implements `ModelProvider` against Ollama's `/api/tags`,
`/api/show`, and `/api/chat` endpoints over plain local `http://` with
`.no_proxy()`. Under [ADR 0017](./0017-cloud-model-fallback.md),
`ProxyProvider` (in a dedicated `writer-provider-proxy` implementation crate)
implements `ModelProvider` against [ADR 0016](./0016-cloud-model-proxy.md)'s
local OpenAI-compatible proxy (`WRITER_PROXY_URL`, `WRITER_PROXY_API_KEY`,
`X-Writer-Run-Id`), while `writer-server` composes both providers behind
`Arc<dyn ModelProvider>` routing so local Ollama stays direct, cloud calls
bypass Ollama's local `gpu_permit` and local battery duty-cycle budget, and
`AgentCoordinator` fails closed with `403` (`consentRequired`) whenever
workspace cloud consent is absent or withdrawn.

### What stays, changes, or goes from backlog 60 to 62

| Provisional component (backlog 60 to 62)                     | Disposition | Where it changes                                                                                                                     |
|--------------------------------------------------------------|-------------|--------------------------------------------------------------------------------------------------------------------------------------|
| `writer-agent` crate below `writer-api`, zero axum/utoipa    | Stays       | Extended in place by backlog 12, 35, 49 to 53, and 57                                                                                |
| `reqwest` 0.13 `.no_proxy()` HTTP client in `OllamaProvider` | Stays       | Extended in backlog 35 with `/api/chat` `format` JSON Schema and in backlog 57 with `/api/tags` listing                              |
| `ChatProvider` trait                                         | Changes     | Split into low-level `ModelProvider` + `AgentCoordinator` in backlog 12/35 so chat and review share GPU preemption                   |
| `assemble_reading` (19,000-word budget and windowing)        | Changes     | Refined in backlog 12 to reserve up to 2,000 words for living artifacts and recent history whenever the reading exceeds 19,000 words |
| `service/prompts/` compile-time `include_str!` + SHA-256     | Stays       | Extended in backlog 12/35 with a prompt registry and optional `WRITER_PROMPTS_DIR` override                                          |
| `ScriptedProvider` and `UnconfiguredProvider`                | Stays       | Extended in backlog 12/35 with all background agents, chained artifacts, and fake OS power state                                     |
| Stateless `POST /api/v1/pair-writer/replies`                 | Goes        | Replaced by persisted conversation thread/turn SSE resources in backlog 12 and removed in backlog 34                                 |
| Stateless JSON `POST /api/v1/pair-writer/reviews`            | Goes        | Kept working in backlog 35 alongside the new SSE review stream and `GET /api/v1/pair-writer/events`, then removed in backlog 36      |
| `GET /api/v1/pair-writer` readiness endpoint                 | Changes     | Extended in backlog 35/57 with per-mode model status, global Pause state, and OS power/battery policy                                |
| Provisional passage anchors (`passageId` + UTF-16 + quote)   | Stays       | Extended in backlog 35/49 with `documentId`, `blockKind`, and multi-document `passages[]` for continuity                             |

### Crate responsibility and ADR 0002 dependency direction

`writer-agent` remains a feature crate below `writer-api` and `writer-server`,
honoring every rule of [ADR 0002](./0002-service-architecture.md#crate-layout):

* `writer-server` reads process configuration, opens storage and the configured
  `ModelProvider` + `PowerMonitor`, builds `AgentCoordinator`, and passes
  `State<Store>` and `State<Agent>` into `writer-api`.
* `writer-api` maps transport types to and from `writer-agent` types, enforces
  request validation and body limits, streams SSE responses, and translates
  `AgentError` into [ADR 0004](./0004-api-conventions.md) `Problem` responses.
* `writer-agent` depends only on `writer-domain` (for shared workspace types
  and limits) plus Tokio (adding the `process` feature in `service/Cargo.toml`
  for `PowerMonitor`, which uses existing lockfile dependencies), `reqwest`,
  `serde`, `serde_json`, `sha2`, and `tracing`. It does not depend on
  `writer-storage`, exposes zero axum, Tower, or utoipa types, forbids `unsafe`
  code (`unsafe_code = "forbid"`), and never logs document prose, messages,
  quotes, or replies.
* To keep `writer-agent` independent of `writer-storage`, filesystem, and
  SQLite internals (and unit-testable with in-memory fakes), `writer-agent`
  defines its own narrow async port traits (such as `DocumentReader`, adapted
  by `writer-server` over `writer-storage`'s `WorkspaceStore`, plus the
  conversation and living-artifact store ports aligned with
  [ADR 0014](./0014-agent-conversations.md)).

### Configuration, runtime model switching, readiness, and errors

* Environment settings documented with sanitized placeholders in
  [service/.env.example](../../service/.env.example) (no credentials ever
  committed):
  * `WRITER_PAIR_WRITER`: `ollama` (default), `scripted`, or `none`.
  * `OLLAMA_HOST`: local HTTP base URL, defaulting to `http://127.0.0.1:11434`
    (`http://host.docker.internal:11434` inside `.devcontainer/`), normalized
    by Ollama's rules and restricted to credential-free `http://`.
  * `WRITER_CONVERSATION_MODEL`: initial conversation model, defaulting to
    `gemma4:31b-mlx` (ADR 0010).
  * `WRITER_PAUSE_REVIEW_MODEL`: initial Tier 1 short-pause background-review
    model, provisionally defaulting to `gemma4:31b-mlx` (ADR 0010; keeps chat
    and short pauses on one resident model while backlog 35's prompt sweep and
    backlog 65's multi-trial runs confirm or revise the choice).
  * `WRITER_REVIEW_MODEL`: initial Tier 2/3 chapter-settled background-review
    and continuity model, defaulting to `muse-glimmer:30b-mlx` (ADR 0010;
    writers on 32 GB or smaller machines set all modes to one smaller tier
    model).
  * `WRITER_PROMPTS_DIR`: optional path overriding embedded prompts during
    local development; validated eagerly at startup and rejected if invalid.
  * `WRITER_SCRIPTED_*`: deterministic mode, pacing, and simulated power-state
    overrides when `WRITER_PAIR_WRITER=scripted`.
* Runtime model switching (backlog 57):
  `AgentCoordinator` holds the active per-mode model map (`conversation`,
  `pauseReview`, `review`) behind an `Arc<RwLock<ModelSettings>>` initialized
  from persisted
  workspace settings falling back to the environment variables above. Updating
  a mode validates that Ollama has pulled the model via `/api/tags`, persists
  the choice, clears any cached `/api/show` thinking metadata for that mode,
  and applies on the very next turn or review without restarting `writer-server`.
* Readiness (`GET /api/v1/pair-writer`): probes `OLLAMA_HOST` via `/api/tags`
  and (when `WRITER_PROXY_URL` is configured under
  [ADR 0017](./0017-cloud-model-fallback.md)) probes `WRITER_PROXY_URL` via
  `/v1/models` independently within a short bounded timeout (5 s), reporting
  overall readiness, independent Ollama and proxy status, per-mode model
  readiness (`ready`, `notConfigured`, `runtimeUnreachable`, `authFailed`,
  `modelMissing`), cloud consent status, global Pause state, and current OS
  power/battery policy so the webapp renders ADR 0012's setup notice and
  ADR 0011's power state accurately and rechecks without reload.
* Error mapping to [ADR 0004](./0004-api-conventions.md):
  * Before an SSE stream begins: missing or revoked cloud consent returns
    HTTP 403 with `ProblemCode::ConsentRequired`; `notConfigured`,
    `runtimeUnreachable`, and `modelMissing` return HTTP 503 with
    `ProblemCode::Unavailable`; and proxy HTTP `429` spending-cap rejections
    return HTTP 429 with `ProblemCode::BudgetExceeded`.
  * Once an SSE stream has opened: proxy spending-cap rejections emit an
    `error` event carrying `ProblemCode::BudgetExceeded` (429), upstream
    HTTP/network or proxy auth errors emit `ProblemCode::UpstreamFailed`
    (502), and first-chunk (180 s) or inter-chunk idle (60 s) timeouts emit
    `ProblemCode::UpstreamTimeout` (504), then close the stream cleanly.
  * Every `Problem.detail` is service-authored and never quotes manuscript
    prose, user messages, or raw upstream response bodies.

### Context assembly, KV-cache warming, and audit facts

* Bounded reading (19,000-word limit, ADR 0012): `assemble_reading` builds each
  turn's reading in deterministic priority order:
  1. Open document as it currently stands (unsaved edits included), with
     inline Markdown stripped so quotes match editor plain text verbatim.
  2. Active book's compact living artifacts (`Story notes`, `Timeline`,
     `Reverse outline`, `Open threads`, and the writer's own rules, once
     delivered by backlog 49, 50, and 53).
  3. Documents added via `+ Context` (and any cross-chapter passage cited by a
     pinned finding).
  4. Newest thread turns, dropping oldest turns first past the 19,000-word cap.
* Over-limit history reserve (fixing backlog 61's measurement gap): whenever
  the combined reading (open document, living artifacts, added documents, and
  thread history) would exceed 19,000 words, reserve up to 2,000 words for
  living artifacts and the newest thread turns (using only what they actually
  need) and window the open document around the active selection (nearest
  occurrence to the cursor) or cursor into the remaining words. Total words
  never exceed 19,000, and follow-up turns over long drafts (including drafts
  in the 17,000-to-19,000-word range) keep recent context instead of starving
  artifacts and thread history.
* KV-cache warming: `PromptTemplate::render_messages` places `[system]`, the
  open and added `<document>` blocks, and `<artifacts>` in the stable initial
  prefix so follow-up turns over unchanged text send byte-identical prompt
  prefixes. `OllamaProvider` sends `keep_alive: "30m"` and quantizes `num_ctx`
  into discrete tiers (`8_192`, `16_384`, `32_768`) so small turn-to-turn
  history growth avoids KV-cache reallocation while the reading stays within a
  tier (reallocation occurs only when crossing a tier boundary).
* `What it read` vs. audit metrics: every reply `done` event and every finding
  returns structured `sources[]`, a service-authored `reason` and `trigger`
  (never LLM self-explanation), `model`, and `promptVersion` (`<name>@<digest>`)
  for the collapsed `What it read` disclosure. Runtime `metrics`
  (`firstTokenMs`, `totalMs`, `loadMs`, `promptEvalMs`, `evalMs`,
  `promptTokens`, `outputTokens`) travel separately for the audit record that
  [ADR 0014](./0014-agent-conversations.md) persists and are
  never rendered inside `What it read`.

### Passage anchoring and edit lifecycle

This section settles [ADR 0008](./0008-editor.md#follow-up-decisions)'s open
question on how the pair writer names passages, extending backlog 62's proven
anchor format to support cross-chapter continuity findings and ADR 0011's
deferred nonfiction seam (headings and fenced code blocks):

* Live-session anchor (used for active pause reviews and in-session editing):
  `{ documentId, passageId, blockKind, contentHash, startOffset, endOffset, quote }`.
  * `passageId` is a stable opaque ID assigned per top-level ProseMirror block
    (paragraphs, headings, fenced code blocks, block quotes, list items) and
    maintained in O(changed blocks) across edits, splits, and merges.
  * `blockKind` (`paragraph`, `heading`, `codeBlock`, `other`) gives
    nonfiction checks in [backlog 58](../backlog/0058-nonfiction-agents.md)
    explicit block-type addressing without changing the anchor schema.
  * `startOffset` and `endOffset` are UTF-16 code-unit offsets inside the
    target block's plain text (`node.textBetween`), eliminating UTF-8/UTF-16
    index skew on curly quotes, diacritics, and emoji and resolving in O(block
    size) rather than scanning a 1 MiB manuscript.
  * Within a session, the webapp maps every active decoration through
    ProseMirror's dual inward/outward `tr.mapping.map` (`map(from, 1)` /
    `map(to, -1)` first, falling back to `map(from, -1)` / `map(to, 1)` for
    whole-span replacements): untouched text stays `active` (shifted in place),
    an in-place edit strips the underline immediately and marks the card
    `Passage changed`, and a collapsed or emptied span removes the finding
    quietly. Click handling defers decoration sync to the next tick so editor
    caret placement stays intact.
* Durable cross-session and multi-document anchor:
  * Every persisted finding stores a non-empty `passages[]` array of
    `{ documentId, contentHash, quote }` (one entry for single-passage craft
    findings; two or more entries across chapters for `Continuity check`
    findings, enabling cross-chapter comparison links).
  * When a document opens in a new session, or changes outside Writer, the
    webapp reattaches each finding strictly where its `quote` still appears
    verbatim in the document's plain text (preferring the block whose
    `contentHash` matches when the quote repeats). Any finding whose exact
    quote no longer exists is dropped cleanly, and the next review starts fresh.
* Advice-only invariant: because ADR 0012 forbids inserting agent text into the
  document, anchors never need patch ranges, three-way merges, or write-back
  conflict resolution.

### Background execution, scheduling, cancellation, and OS power policy

Background work runs as managed Tokio tasks coordinated by `AgentCoordinator`
inside `writer-agent`, not in a separate worker process:

* Single GPU permit and chat preemption: `AgentCoordinator` guards model calls
  to an Ollama host with a single execution permit (`tokio::sync::Semaphore` of
  1) and tracks the active background task with a `tokio::sync::watch`
  cancellation signal (plus the `JoinHandle` for service-owned tasks), requiring
  no extra crates beyond `tokio`'s existing `sync` feature.
  * Only one background LLM call runs at a time, preventing GPU thrashing and
    bounding memory to ADR 0010's tiers.
  * When a chat turn starts, `AgentCoordinator` immediately signals the active
    background `watch` channel (and aborts the active service-owned
    `JoinHandle`, dropping its in-flight `reqwest` call in under 1 ms, as
    measured in the spike), acquires the permit, streams the reply, and
    releases the permit when the reply finishes or is stopped.
  * Preemption recovery follows trigger ownership:
    * For a preempted pause review (webapp-initiated SSE stream), the handler
      drops its in-flight provider future, emits an ADR 0004 `done` event
      carrying `{ "status": "preempted" }` (never `error`, keeping any findings
      already streamed and leaving unreviewed passages unmarked), and closes
      the stream. The webapp keeps those passages dirty and resubmits them on
      the next pause window after the reply ends, matching ADR 0012.
    * For a preempted chapter-settled or idle job (service-owned),
      `AgentCoordinator` re-enqueues the `(documentId, contentHash)` job if its
      hash is still current so it runs automatically once the chat reply
      releases the GPU permit and power policy allows.
* Trigger split and cancellation:
  * Short typing pause (webapp-driven): the webapp tracks live keystrokes,
    `typingActive`, and dirty `passageId`s using the pause window reported by
    the service (2.6 s on AC, 12 s on battery). After the quiet window, the
    webapp sends only dirty passages whose `contentHash` has not already been
    reviewed to `POST /api/v1/documents/{documentId}/reviews` (finalized by
    [ADR 0014](./0014-agent-conversations.md), serving `text/event-stream` on
    a route distinct from backlog 62's provisional JSON
    `POST /api/v1/pair-writer/reviews`).
    If the writer edits a passage included in the in-flight request, the webapp
    aborts the request (`AbortController.abort()`), which immediately drops the
    handler future and its Ollama HTTP call. Edits outside those passages let
    the review finish, and the webapp holds arriving underlines in a pending
    batch until the next pause so decorations never change mid-keystroke.
  * Chapter-settled and idle triggers (service-driven): when a document meets
    the chapter floor (400 words) and settles (webapp notifies document switch
    or navigation away, or 5 minutes elapse after the last substantive save on
    AC; deferred to extended idle or AC on battery), `AgentCoordinator`
    enqueues a bounded chapter-settled job keyed by `(documentId, contentHash)`.
    A newer edit or save to that chapter cancels any in-flight job for it and
    replaces the queued entry. Session recaps run during extended idle or clean
    shutdown (within `writer-server`'s shutdown drain budget, or deferred to
    the next idle window without delaying exit).
* Skip unchanged text and restart recovery:
  * Both pause checks (keyed by `(documentId, passageContentHash, agent, promptVersion)`)
    and chapter extractions (keyed by `(documentId, chapterContentHash, agent, promptVersion)`)
    check persisted hashes from [ADR 0014](./0014-agent-conversations.md)
    before calling Ollama, so reopening a document or restarting the service
    makes zero model calls on unchanged text.
  * Because every chapter-settled artifact write is atomic per chapter slice
    and keyed by `contentHash`, a mid-chain crash or restart leaves prior
    committed artifacts intact; any chapter whose current `contentHash` differs
    from its last extracted hash simply re-enqueues on the next settle or idle
    window with no separate job-queue daemon or recovery WAL.
* Global Pause: `PUT /api/v1/pair-writer/pause` persists the pause state,
  signals the active background `watch` channel and aborts any service-owned
  task immediately (an in-flight pause review emits `done` with
  `{ "status": "paused" }` and closes), drops pending queued background jobs,
  and rejects new background triggers while leaving on-request `Chat`
  unaffected.
* OS power and battery state (zero `unsafe` code):
  * A `PowerMonitor` trait in `writer-agent` polls host power state behind a
    5-to-10-second cache so neither Safari's lack of a Web Battery API nor
    frequent UI reads add overhead:
    * macOS: runs `/usr/bin/pmset -g batt` (AC vs. battery, charge percentage)
      and `/usr/bin/pmset -g` (`powermode == 1` or `lowpowermode == 1` for Low
      Power Mode) via `tokio::process::Command` (measured 17.6 ms, zero
      `unsafe` code; requires enabling Tokio's `process` feature in
      `service/Cargo.toml`, adding no new third-party crates).
    * Linux: reads `/sys/class/power_supply/*/online` and `capacity` via
      `spawn_blocking`, plus low-power profile state when present, defaulting
      to AC power inside headless containers where no battery device exists.
    * Tests and scripted mode: deterministic fake `PowerMonitor` configurable
      via environment or test helper so battery auto-pause and `Resume anyway`
      are tested cleanly in CI and Playwright.
  * Duty-cycle enforcement: on battery above 20% (not Low Power Mode),
    `AgentCoordinator` reports the 12 s pause window, defers chapter-settled
    chains to extended idle or AC, and enforces a rolling 10% GPU duty-cycle
    cap (at most 60 s of active background model time per 10-minute rolling
    window, ~4.5 W average extra draw against ADR 0010's ~45 W active delta).
    At 20% or below, or in OS Low Power Mode, `AgentCoordinator` auto-pauses
    background work until plugged in or until the writer activates the
    per-session `Resume anyway` override.

### Findings and background events transport (ADR 0004)

We weighed two transport shapes under [ADR 0004](./0004-api-conventions.md):

1. SSE for pause reviews + one `GET /api/v1/pair-writer/events` SSE stream for
   asynchronous background work, backed by REST `GET` snapshots (chosen).
2. JSON `POST` for pause reviews + periodic `GET` polling for chapter-settled
   findings, artifacts, and power state.

Option 1 won because pause reviews may run multiple agents sequentially (as
item 48 measured and backlog 35 tunes) and streaming each agent's findings as it completes
lets fast checks appear before slower ones without waiting on the slowest pass,
while a single long-lived `GET /api/v1/pair-writer/events` SSE stream pushes
chapter-settled findings, living-artifact refreshes, session-recap readiness,
and OS power/pause changes immediately without periodic polling timers waking
the CPU on battery. All SSE streams follow ADR 0004 framing (camelCase event
names, single-line JSON payloads, `done` or `error` carrying `Problem` on
request-scoped streams, and keep-alive comments on the workspace event stream).
On initial load or SSE reconnect, the webapp fetches the authoritative state
from REST `GET` endpoints (findings, living artifacts, recaps, and readiness)
so missed events never leave stale state.

### Agent chaining, quietness gates, density caps, and living artifacts

Grounded in
[ADR 0010](./0010-pair-writing-models.md#story-notes-and-continuity-chaining-2026-11-28)
(item 56) and [ADR 0011](./0011-background-agents-ux.md#work-sharing-and-chaining),
`AgentCoordinator` executes background agents in three deterministic tiers:

1. Tier 1 (Short typing pause): `Weak prose`, `Clarity`, `Open questions`,
   `Point of view and tense`, `Repetition`, and `The writer's own rules`
   inspect only changed passages and their surrounding scene, skipping
   unchanged hashes and returning schema-constrained JSON findings.
   [ADR 0010](./0010-pair-writing-models.md#pause-agent-prompt-sweep-2026-12-03)
   measured the first five individually at 4.9 to 8.6 s (30.3 s for five
   separate passes on fiction) on `gemma4:31b-mlx`, and backlog 35 swept
   grouped versus separate passes and chose the combined
   `pause-combined-focused` pass (`6.8` s holdout / `8.3` s tune median for all
   five agents) so full five-agent completion fits well inside ADR 0012's 20 s
   AC target.
2. Tier 2 (Chapter-settled per-chapter extraction): when a chapter settles,
   `Story notes`, `Timeline`, `Reverse outline`, `Open threads`, and `Reader
   reaction` read only that changed chapter (10 to 16 s per incremental
   extract-and-check on `gemma4:31b-mlx` and 34 to 62 s on
   `muse-glimmer:30b-mlx`, where ADR 0010 measured 37 to 62 s and the spike
   measured 20.35 s extraction plus 13.78 s continuity check, cutting cost to
   17% to 26% of full-book rebuilds) with Ollama `format` JSON Schema
   enforcement, writing compact per-chapter slices tagged with `documentId`,
   `contentHash`, and verbatim quotes. Unchanged chapters are never
   re-extracted, and because a `muse-glimmer:30b-mlx` chapter chain consumes a
   large fraction of the 60 s per 10-minute battery duty-cycle cap,
   chapter-settled chains stay deferred to AC or extended idle on battery.
3. Tier 3 (Deterministic code-side merge + chained readers):
   * Deterministic merge in Rust (measured at 35 us, zero LLM calls): folds
     per-chapter `Story notes`, `Timeline`, `Reverse outline`, and `Open
     threads` slices across the active top-level folder (book) subtree,
     canonicalizing entity names while preserving per-chapter provenance and
     conflicting entries verbatim so contradictions are never smoothed away.
     The merge applies `Edited by you` writer overrides as authoritative,
     suppresses deleted extracted entries unless their source passage changes,
     and preserves `Intentionally open` thread states.
   * Chained downstream checks read those compact merged artifacts instead of
     rereading the manuscript: `Continuity check` reads merged `Story notes` +
     `Timeline` alongside the settled chapter; `Character voice` reads merged
     `Story notes` voice entries alongside the chapter's dialogue; `Scene
     purpose and pacing` reads the book's `Reverse outline` alongside the
     chapter.
   * Entity-aware sibling follow-up (ADR 0010 item 56 requirement): when a
     chapter extraction changes facts for entity `E`, or when the writer saves
     an `Edited by you` correction to `E`, `AgentCoordinator` enqueues
     incremental `Continuity check` (and `Character voice` when voice traits
     changed) on sibling chapters in the same book that reference `E` (running
     immediately for explicit writer edits and on AC/idle for settled-chapter
     edits), catching asymmetric cross-chapter contradictions without full-book
     rebuilds.
   * Cross-document finding deduplication: `writer-agent` normalizes and
     deduplicates `Continuity check` findings across chapters by sorted pair of
     cited `(documentId, normalizedQuote)` spans so a conflict detected from
     both chapter A and chapter B becomes one finding carrying both passages in
     `passages[]`.
   * Recursive `Session recap` rollup (ADR 0011): on idle or session wind-down,
     the service updates a changed document's file recap from session-change
     metadata plus available `Reverse outline` and `Open threads` (without
     requiring fiction artifacts on technical docs), then deterministically
     rolls up ancestor directory recaps bottom-up to the workspace root without
     double-counting files. Opening any document, folder, or workspace root
     reads prepared recaps from storage with zero model calls.

Zero-cost structural quietness gates run in pure Rust inside `writer-agent`
before any model call:

* Word-count floors: skip scene pause checks under 150 words and
  chapter-settled agents under 400 words.
* Document-shape detector: detect fenced code blocks, Markdown tables, or
  expository heading structure with no narrative dialogue and skip the nine
  fiction-only agents (`Story notes`, `Continuity check`, `Timeline`, `Open
  threads`, `Reverse outline`, `Scene purpose and pacing`, `Point of view and
  tense`, `Character voice`, `Reader reaction`) until
  [backlog 54](../backlog/0054-agent-settings-tree.md) adds explicit
  tree-inherited agent settings.
* Presence gates: skip `Character voice` when the chapter has no dialogue or no
  established characters in `Story notes`; skip `The writer's own rules` when
  zero active rules exist.

Finding density caps are enforced deterministically in `writer-agent` (and
mirrored in `webapp/` while edits occur): drop findings matching a persisted
dismissal `(documentId, agent, exactQuote)`, rank active candidates by
confidence then position, reject overlapping spans, and cap visible findings at
3 pause-triggered findings per scene and 6 findings per chapter overall.

### Requirements handed off to the agent conversations ADR (backlog 37)

[ADR 0014](./0014-agent-conversations.md) settles how
conversations and living artifacts are stored across backends. It persists
what this architecture produces and consumes:

* Per-chapter living-artifact slices keyed by `(bookRootId, documentId, artifactKind, contentHash)` with entry provenance (`Extracted`, `Edited by you`, `Conflict`), verbatim source `quote` citations, writer overrides (reversible via `Revert to extracted`), deleted-entry suppressions keyed to passage hash, and `Intentionally open` thread flags.
* Per-chapter `Reader reaction` cards, book-scoped writer rules, and prepared
  recursive `Session recap` records at file, directory, and workspace levels
  plus lightweight session-change metadata.
* Active findings with multi-document `passages[]` (`documentId`, `contentHash`,
  `quote`), `What it read` facts, and dismissals keyed by `(documentId, agent, exactQuote)`.
* Reviewed-passage content hashes so reopening a document or restarting the
  service skips already-reviewed text.
* Threads, turns, immutable document snapshots read by each turn/finding, and
  audit records carrying `model`, `promptVersion`, `sources`, and
  `ReplyMetrics`.

### Prompts in `service/prompts/`

* Format and versioning: every product prompt lives in
  [service/prompts/](../../service/prompts/) as a UTF-8 `.txt` file with
  `[system]` and `[user]` sections and `{{placeholder}}` variables, identical
  to [evals/prompts/](../../evals/prompts/). Its version string is
  `<name>@<12-char-sha256>` computed over the exact raw UTF-8 bytes so service
  audit records and `evals/results/` summaries match bit for bit.
* Loading: `writer-agent` embeds all committed prompts at compile time via
  `include_str!` through a central `PromptRegistry`, keeping `writer-server` a
  self-contained single binary. Setting `WRITER_PROMPTS_DIR` overrides embedded
  prompts from disk at startup for local prompt iteration; `writer-server`
  parses and validates every required prompt eagerly on startup and exits
  nonzero if any template is missing or malformed.
* Promotion path: `conversation-grounded.txt` (`c0a3c0b9f874`, already shipped)
  is the first committed prompt. Each background agent's prompt enters
  `service/prompts/` only after its evaluation story
  ([ADR 0010](./0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02)
  for the first five,
  [backlog 63](../backlog/0063-remaining-background-agent-evals.md) for the
  rest) and
  delivery story (backlog 35,
  backlog 49 through
  [backlog 53](../backlog/0053-writer-rules.md)) tune and verify it on holdout
  cases.

### Evaluations (`evals/`) and offline testing (`tools/check`)

* Service-level evaluations: `evals/` stays standard-library Python (ADR 0001).
  Backlog 12 adds a
  `ServiceRuntime` adapter in `evals/writer_evals/runtimes.py` using only
  `urllib.request` that calls a running `writer-server`'s HTTP and SSE
  endpoints (`/api/v1/...`) so conversation cases and every shipped background
  agent (starting with backlog 35's five pause agents and extending through
  backlog 49 to 53) are scored end-to-end through the service's actual reading
  assembly, prompt rendering, quietness gates, chaining, schema parsing, and
  density caps.
* Offline testing and `tools/check`: `tools/check` requires zero Ollama
  instances, zero models, zero credentials, and zero network access to model
  providers:
  * `service` phase runs `writer-agent` unit tests against an in-process fake
    Ollama HTTP server and `writer-api` router tests against `ScriptedProvider`
    and `UnconfiguredProvider`, including synthetic-marker log-capture tests
    proving no prose leaks into logs or error payloads.
  * `evals` phase runs `unittest` against `FakeRuntime` and fake HTTP servers
    (including a fake service endpoint for `ServiceRuntime`).
  * `browser` phase runs Playwright + axe-core + `responsiveness.spec.ts`
    against a real `writer-server` started with `WRITER_PAIR_WRITER=scripted`
    and deterministic fake power state.

## Meeting ADR 0012's requirements and targets

| ADR 0012 requirement or target   | Architectural mechanism                                                                                                    | Evidence and status                                                                                                                                    |
|----------------------------------|----------------------------------------------------------------------------------------------------------------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------|
| 19,000-word reading assembly     | `assemble_reading` in `writer-agent` with 2,000-word reserve for artifacts + history whenever reading exceeds 19,000 words | Proven in backlog 60/61; over-limit history reserve added by this ADR for backlog 12                                                                   |
| Reply starts <= 3 s / follow-ups | Byte-identical `[system]` + `<document>` prefix, `keep_alive: "30m"`, discrete `num_ctx` tiers, chat preemption            | 1.19 to 2.35 s first scene read; 0.52 to 0.73 s follow-ups; 2.27 s (2-model) and 2.66 s (1-model) after preemption                                     |
| Reply streams >= 10 tok/s        | Single GPU permit + immediate background review cancellation (`watch` + `JoinHandle::abort`) when a chat turn starts       | 31.2 tok/s (2-model) and 33.9 tok/s (1-model) after preemption vs. 14.6 / 22.7 tok/s concurrent                                                        |
| Findings appear <= 20 s on AC    | Scoped changed-passage pause review over SSE using the single combined `pause-combined-focused` pass; holds underlines     | Met: `pause-combined-focused` finishes all 5 agents in 6.8 s holdout / 8.3 s tune median on `gemma4:31b-mlx` (ADR 0010)                                |
| Memory within ADR 0010 tiers     | 19,000-word turn cap, quantized `num_ctx`, single GPU permit preventing concurrent multi-model spikes                      | 36 GB (2-model MLX), 18 GB (1-model MLX), 14 GB, 9 GB tiers (ADR 0010)                                                                                 |
| Battery <= ~10% duty cycle       | Service `PowerMonitor` (`/usr/bin/pmset` / sysfs), 12 s battery pause, deferred chapter settle, 10% GPU cap, 20% pause     | 17.6 ms macOS `/usr/bin/pmset` read; unplugged validation tracked in [backlog 59](../backlog/0059-battery-and-typing-check.md)                         |
| Typing within ADR 0008 targets   | O(changed blocks) `passageId` updates, held underlines while typing, `useSyncExternalStore` outside editor                 | `responsiveness.spec.ts` passing on 1 MiB manuscript with underlines active and review in flight                                                       |
| Navigation never waits on LLM    | Persisted findings, living artifacts, and precomputed recursive recaps read from storage via REST `GET`                    | Zero model calls on open/switch; recaps prepared during idle                                                                                           |
| Readiness and error mapping      | `GET /api/v1/pair-writer` probes `/api/tags`; maps to ADR 0004 `unavailable`, `upstreamFailed`, `upstreamTimeout`          | Proven in backlog 61 fake-Ollama and Playwright setup-notice tests                                                                                     |
| `What it read` + audit metrics   | Structured sources, reason, trigger, model, `<name>@<digest>` in responses; `ReplyMetrics` kept for audit only             | Proven in backlog 61/62; persisted by backlog 12/35 per [ADR 0014](./0014-agent-conversations.md)                                                      |
| Edit-aware passage anchors       | Live UTF-16 block offsets + dual inward/outward ProseMirror map; cross-session exact-quote multi-doc `passages[]`          | Proven in backlog 62; extended to multi-doc and `blockKind` here                                                                                       |

## Consequences

### Positive

* Writer stays one service binary, one Rust toolchain, one OpenAPI contract,
  and one Tokio runtime, avoiding multi-process IPC, Python packaging, and
  supervision complexity.
* Direct `reqwest` providers give exact control over Ollama's KV cache,
  `think` levels, schema-enforced structured JSON, nanosecond timings,
  `.no_proxy()` privacy, and sub-millisecond cancellation.
* Preempting background reviews when chat starts makes both the 48 GB two-model
  tier and the 32 GB single-model tier hit ADR 0012's first-token and streaming
  targets.
* Dual-layer anchors and three-tier deterministic chaining cover all fifteen
  Wave 1 agents plus ADR 0011's deferred nonfiction seam without rewriting
  backlog 60 to 62's foundation.

### Negative

* Adding a non-Ollama wire format later (such as Anthropic Messages or an
  OpenAI-compatible cloud proxy) requires writing and testing a small (~300 to
  400 line) Rust `ModelProvider` adapter rather than toggling a framework
  string.
* Because `writer-agent` owns its own structured-JSON retry loop and chaining
  orchestrator, contributors maintain that code directly rather than delegating
  it to an external framework (mitigated by keeping the pipelines fixed,
  deterministic, and small).
* macOS power-state detection spawns `/usr/bin/pmset` every 5 to 10 seconds
  while active; while measured at 17.6 ms and cached, Windows support (if added
  later) will need its own `PowerMonitor` backend.
* `writer-server` holds background task coordination in process memory; a
  crash restarts an interrupted chapter job from its last committed chapter
  hash rather than resuming mid-generation.

## Revisit triggers

* Writer adds autonomous multi-step tool-calling workflows (for example,
  research agents invoking external tools or sandboxed code execution) where
  hand-written orchestration becomes harder to maintain than adopting a Rust
  framework (`rig-core`) or a dedicated sidecar.
* Writer needs three or more distinct model provider wire protocols beyond
  Ollama and OpenAI-compatible HTTP, making a shared provider crate such as
  `genai` or `rig-core` pay for its abstraction cost.
* [Backlog 59](../backlog/0059-battery-and-typing-check.md)'s unplugged
  battery or host-browser typing check shows that the 10% rolling GPU duty
  cycle or `/usr/bin/pmset` polling diverges materially from ADR 0011/0012's
  targets.
* Ollama's HTTP cancellation stops aborting GPU work promptly on a future
  release, requiring a separate cancellation mechanism or runner control.
* A future desktop packaging model moves the service onto a remote host rather
  than loopback, requiring `PowerMonitor` to fall back to client-reported or
  configured policy where OS battery state no longer matches the writer's
  device.

## References

* [ADR 0001: Monorepo structure, agent navigation, and tooling baseline](./0001-monorepo-structure.md)
* [ADR 0002: Service HTTP framework, crate layout, and API contract](./0002-service-architecture.md)
* [ADR 0004: API versioning, naming, errors, and streaming conventions](./0004-api-conventions.md)
* [ADR 0008: Editor, Markdown subset, round trip, and autosave timing](./0008-editor.md)
* [ADR 0010: Local models for pair writing](./0010-pair-writing-models.md)
* [ADR 0011: Background agents and their user experience](./0011-background-agents-ux.md)
* [ADR 0012: Pair-writing experience](./0012-pair-writing-experience.md)
* [Ollama HTTP API documentation](https://github.com/ollama/ollama/blob/main/docs/api.md)
* [reqwest crate](https://docs.rs/reqwest/latest/reqwest/)
* [rig-core crate](https://lib.rs/crates/rig-core)
* [ollama-rs crate](https://lib.rs/crates/ollama-rs)
* [PydanticAI](https://pydantic.dev/articles/best-python-ai-agent-frameworks)
