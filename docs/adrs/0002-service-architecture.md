---
title: "ADR 0002: Service HTTP framework, crate layout, and API contract"
description: Selects axum on Tokio for the service, defines its first internal crates and their dependency direction, and emits a verified OpenAPI 3.1 contract from code with utoipa
author: Tim Park
ms.date: 2026-11-20
ms.topic: reference
status: Accepted
subsystems:
  - service
keywords:
  - adr
  - rust
  - axum
  - tokio
  - utoipa
  - openapi
  - cargo workspace
estimated_reading_time: 10
---

## Status

Accepted on 2026-11-19.

Amended on 2026-11-20: the default loopback port moved from 8080 to 8888,
because 8080 is commonly taken by other local services. ADR 0001 and ADR 0003
follow the new port.

[ADR 0003](./0003-webapp-architecture.md) settles the cross-origin question
this record leaves open: the webapp's development server proxies `/api/` to the
service, so the service serves every API route under `/api/` and adds no CORS
layer. ADR 0003 also records that its chosen generator does not yet read
OpenAPI 3.2.

[ADR 0004](./0004-api-conventions.md) settles the API conventions follow-up:
routes live under `/api/v1/`, errors are RFC 9457 problem details, and it sets
path, field, operation ID, and SSE framing rules. It defers pagination and
idempotency, each with the trigger that reopens it. It also refines the
router-test rule below: an error status produced by shared code is tested once
against that code rather than through every operation.

[ADR 0005](./0005-workspace-model.md#domain-crate) names the pure domain crate
`writer-domain` and places it at the bottom of the dependency direction below,
under the storage crate, with `writer-api` also depending on it to map
transport types.

[ADR 0006](./0006-storage-architecture.md) settles the storage follow-up. It
names the storage crates `writer-storage` and `writer-storage-sql`, chooses
SQLx for the SQL backends, and adds one dependency to the crate table below:
`writer-server` depends on the storage crates to open the backend its
configuration names.

[ADR 0013](./0013-pair-writing-agent-architecture.md) settles the agent
follow-up: it keeps the pair-writing agent inside `writer-agent` below
`writer-api` with direct async `reqwest` providers on Tokio, compile-time
embedded prompts with an optional directory override, SSE findings and event
streams, and service-level evaluation through `evals/`.

Amended on 2026-12-08: replaced the vertical downward-layer crate rule with
the four-kind crate taxonomy (`contract`, `kit`, `implementation`, `binary`)
applied strictly across both `[dependencies]` and `[dev-dependencies]`, with
no exceptions or allowlists for new code.

Amended on 2026-12-11: every crate under `service/crates/` declares
`[package.metadata.writer].kind`, and `tools/check` enforces the four-kind
dependency matrix (across `[dependencies]`, `[dev-dependencies]`, and
`[build-dependencies]`), target-kind consistency, workspace hygiene, and
framework confinement via
[tools/check_service_crates.py](../../tools/check_service_crates.py) with zero
allowlists.

## Decision summary

* Build the HTTP service on axum 0.8 and Tokio 1's multithreaded runtime,
  binding `127.0.0.1:8888` by default with graceful shutdown and no CORS layer.
* Organize `service/` as a Cargo workspace (Rust edition 2024, resolver 3,
  `publish = false`) where every crate declares `[package.metadata.writer].kind`
  as one of four kinds (`contract`, `kit`, `implementation`, or `binary`): kits
  have no internal dependencies, contracts and implementations may depend only
  on contracts and kits (never on other implementations), and only binaries
  depend on implementations and hold wiring code only. Enforce across
  `[dependencies]`, `[dev-dependencies]`, and `[build-dependencies]` with zero
  allowlists via
  [tools/check_service_crates.py](../../tools/check_service_crates.py) in
  `tools/check`.
* Confine `axum`, `tower`, and `tower-http` to `writer-server` and `writer-api`,
  and `utoipa` and `utoipa-axum` to `writer-api`, across all dependency kinds.
* Emit deterministic OpenAPI 3.1.0 JSON from `OpenApiRouter` to
  `service/openapi.json`; verify freshness in tests and regenerate from
  `service/` with `UPDATE_OPENAPI=1 cargo test -p writer-api --test openapi`.
* Run blocking or CPU-heavy work via `tokio::task::spawn_blocking` behind a
  bounded permit, stream incremental responses over SSE, and test handlers
  through the router as a Tower service without binding a socket.

## Context

The Writer service stores text, applies business rules, serves the HTTP API,
and runs the pair-writing agent. [ADR 0001](./0001-monorepo-structure.md)
requires a Cargo workspace inside `service/` with a thin executable and focused
library crates under `service/crates/`. It makes a checked-in OpenAPI document
under `service/` the contract of record and requires the service's checks to
fail when that document and the implementation disagree. It left the HTTP
framework, the crate responsibilities, and how the contract is produced to
this decision.

The first deployment is local: one user, one service process, listening on
loopback port 8888. The webapp calls the service only through a TypeScript
client generated from the contract (though other clients are potentially
envisioned), chosen in [ADR 0003](./0003-webapp-architecture.md).
The pair-writing agent will make slow outbound calls to model providers and
will likely stream suggestions back to the browser as they arrive, so request
handling must overlap long-lived I/O without blocking other requests.

An earlier project chose axum, Tokio, and SQLx for a similar local service.
We reuse its framework and runtime reasoning, revisited against current
releases. Its storage choice is out of scope here. Storage, the agent
framework, model providers, authentication, and API conventions such as
versioning and error payloads each need their own decision.

A prototype built outside the repository confirmed that the selected releases
resolve together under the container's Rust toolchain, emit an OpenAPI 3.1.0
document, and fail the freshness test when a route changes without
regenerating the contract.

## Decision drivers

* A small JSON HTTP API consumed through a generated TypeScript client
* A contract that cannot silently drift from the routes the service serves
* Overlapping long-lived outbound calls and streamed responses on one runtime
* Router tests that run without binding a network port
* Focused crates with narrow public APIs and an explicit dependency direction
* Few dependencies, each with only the features the service uses

## Considered options

### HTTP framework

1. Axum provides explicit router composition, typed extractors, ordinary async
   handlers, and Tower middleware. A router is a Tower service, so tests call
   it directly without a socket. It is built on Hyper and Tokio and supports
   server-sent events (SSE) and WebSockets. The released line is 0.8; 0.9 is
   in development and will bring breaking changes. It has the widest
   ecosystem support of the options here, including the OpenAPI generators
   below.
2. Actix Web is mature and fast, with its own extractors, middleware, and test
   utilities. Its middleware model is separate from Tower, and the OpenAPI
   generators below integrate less directly with it. No performance
   requirement favors it.
3. Poem with poem-openapi derives routing and the OpenAPI document from one
   set of declarations, which removes a class of drift. It couples the
   contract generator to the framework, so changing either means changing
   both, and its ecosystem is smaller than axum's.
4. Dropshot, from Oxide Computer, also derives the document from endpoint
   declarations. It is opinionated toward Oxide's API conventions, uses its
   own server and middleware model rather than Tower, and has a smaller user
   base outside Oxide.
5. Hyper alone provides HTTP primitives but leaves routing, extraction, and
   error mapping to us.

### Async runtime

1. Tokio's multithreaded runtime is the runtime axum targets. It supplies
   networking, timers, synchronization, signal handling, and async test
   support, and overlaps many slow outbound calls without a thread per
   request.
2. Tokio's current-thread runtime would serve one local user, but leaves no
   scheduling headroom when a long agent stream and ordinary requests overlap.
   It does not make blocking work safe.
3. Smol and other runtimes would require a different framework without a
   benefit. We do not combine runtimes.

### Contract production

1. Code-first with utoipa and utoipa-axum: handlers carry a
   `#[utoipa::path]` attribute and transport types derive `ToSchema`. An
   `OpenApiRouter` registers each handler's route and its documentation in one
   call, so a route cannot be served without appearing in the document.
   Status codes and response bodies are still declared in the attribute rather
   than inferred from the handler's return type. utoipa is the most widely used
   option, emits OpenAPI 3.1 by default, and added OpenAPI 3.2 output in 6.0.
2. Code-first with aide infers more of each operation from extractor and
   response types, which narrows the declared-versus-actual gap. It builds
   schemas with schemars, emits only OpenAPI 3.1, has a much smaller user base,
   and its next release line has been in alpha for months.
3. A hand-written document with the code verified against it puts API design
   first. Rust has no widely adopted generator of axum server code from a
   document; the most established, OpenAPI Generator's `rust-axum` target,
   needs a JVM that the development container does not carry. Verification
   would rest on runtime request and response validation in tests, and two
   artifacts would need to be kept in step by hand.
4. Framework-integrated generators such as poem-openapi and Dropshot are
   covered above. They would decide the framework through the contract tool.

### OpenAPI version

1. OpenAPI 3.1 aligns schemas with JSON Schema 2020-12 and is read by every
   mainstream TypeScript client generator.
2. OpenAPI 3.2, published in September 2025, adds `itemSchema` to describe
   each event in an SSE or JSON Lines stream, which suits streamed agent
   suggestions. As of November 2026, hey-api and openapi-typescript, two of
   the leading TypeScript generators, still have open requests to read 3.2
   documents. Choosing it now would constrain the webapp ADR to generators that
   may not exist.
3. OpenAPI 3.0 has the widest legacy support but a JSON Schema dialect that
   differs from 3.1's, including its own `nullable` keyword. Nothing in our
   toolchain requires it.

## Decision

### Framework and runtime

Use axum on Tokio's multithreaded runtime. Start on axum 0.8 and the
compatible releases of Tokio 1, utoipa 6, and utoipa-axum 0.3. Use Tower and
`tower-http` layers for cross-cutting concerns such as tracing, request
identifiers, and timeouts as stories need them. Disable default features where
practical and enable only the features the service uses. Resolved versions
live in `service/Cargo.lock`; upgrading within these choices is a dependency
change, not a new decision.

utoipa-axum is built against a specific axum minor version. Upgrade axum to
0.9 only when a compatible utoipa-axum release exists, and upgrade both in the
same change.

### Crate layout

Create the workspace as [ADR 0001](./0001-monorepo-structure.md#repository-layout)
describes, with Rust edition 2024 and Cargo's version 3 resolver. Declare
shared dependency versions once under `[workspace.dependencies]` and shared
lint settings under `[workspace.lints]`, and have members inherit them. Each
crate's folder under `service/crates/` matches its package name.

Later crates join when a story delivers their behavior, never as placeholders.
Every crate in `service/crates/` declares `[package.metadata.writer]` with
`kind = "contract" | "kit" | "implementation" | "binary"` and belongs to
exactly one of four kinds:

| Kind             | Role                                                                                  | Target kinds         | Allowed internal dependencies (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`) |
|------------------|---------------------------------------------------------------------------------------|----------------------|------------------------------------------------------------------------------------------------|
| `contract`       | Shared types, traits, error enums, and domain invariants                              | `lib` (no `bin`)     | `contract`, `kit`                                                                              |
| `kit`            | Shared pure helpers with no internal workspace dependencies                           | `lib` (no `bin`)     | None                                                                                           |
| `implementation` | Concrete backends, providers, coordinators, HTTP handlers, and other feature behavior | `lib` (no `bin`)     | `contract`, `kit`                                                                              |
| `binary`         | Executable entry points containing wiring code only (config, composition, lifecycle)  | `bin` (no `lib`)     | `implementation`, `contract`, `kit`                                                            |

The workspace contains fourteen classified crates:

| Crate                      | Kind             | Responsibility                                                                                                              |
|----------------------------|------------------|-----------------------------------------------------------------------------------------------------------------------------|
| `writer-server`            | `binary`         | Pure wiring executable: invokes `writer-config`, logs, opens storage, runs `copy` and snapshots, builds agent, serves HTTP. |
| `writer-config`            | `implementation` | CLI argument parsing (`serve`, `copy`, `--help`), environment variable parsing and validation, and platform data-dir rules. |
| `writer-api`               | `implementation` | Routes, handlers, transport types, `Problem` errors, SSE streams, OpenAPI assembly, and the contract freshness test.        |
| `writer-snapshots`         | `implementation` | `SnapshotCoordinator` timer-driven idle/max-interval background loop and graceful-shutdown automatic snapshots.             |
| `writer-agent`             | `implementation` | `AgentCoordinator`, reading assembly, `PromptRegistry`, review anchoring, living-artifact merging, and A/B trials.          |
| `writer-agent-contract`    | `contract`       | `ModelProvider`, `PowerMonitor`, `HostMemoryMonitor`, cohesive coordinator traits, and test stubs.                          |
| `writer-provider-ollama`   | `implementation` | `OllamaProvider` and `OllamaConfig` over `reqwest`.                                                                         |
| `writer-provider-scripted` | `implementation` | `ScriptedProvider`, `ScriptedConfig`, and deterministic scripted chat, pause review, and artifact generators.               |
| `writer-host-monitor`      | `implementation` | `OsPowerMonitor` (`pmset`/sysfs) and `OsMemoryMonitor` (`sysctl`/`/proc/meminfo`) without `unsafe` code.                    |
| `writer-storage-fs`        | `implementation` | Filesystem backend (`FilesystemStore`) implementing `WorkspaceStore` and `AgentStore` under `.writer/`.                     |
| `writer-storage-sql`       | `implementation` | SQLite backend (`SqliteStore`) implementing `WorkspaceStore` and `AgentStore` with forward-only migrations.                 |
| `writer-storage`           | `contract`       | `WorkspaceStore`, `AgentStore`, `SnapshotTracker`, `copy_workspace`, `StoreError`, conformance suites, and test fakes.      |
| `writer-domain`            | `contract`       | Workspace, conversation, and history domain types, cursors, word counting, diffing, limits, and `Tree` checks; no I/O.      |
| `writer-kit`               | `kit`            | Pure shared helpers (`sha256_hex`, `sha256_hex_prefixed`, `normalize_ollama_host`, `ollama_host_is_loopback`).              |

These rules govern crate boundaries across the workspace:

* Implementations may depend on `contract` and `kit` crates, never on other
  `implementation` crates or `binary` crates. When one implementation needs
  something from another, that dependency goes through a `contract`.
* Only `binary` crates may depend on `implementation` crates, and `binary`
  crates contain wiring code only.
* The dependency matrix applies strictly to `[dependencies]`,
  `[dev-dependencies]`, and `[build-dependencies]`. Cross-implementation
  integration tests live in a wiring or integration test target rather than
  inside an implementation crate's `dev-dependencies`, and conformance suites
  depend on their `contract` rather than on a peer `implementation`.
* Every crate under `service/crates/` complies with zero allowlists or
  exceptions. [tools/check_service_crates.py](../../tools/check_service_crates.py)
  runs in `tools/check`'s `service` phase against
  `cargo metadata --no-deps --format-version 1 --manifest-path service/Cargo.toml`
  and fails the gate on any missing or unknown `[package.metadata.writer].kind`,
  workspace hygiene error (`publish != false` or folder/package name mismatch),
  target-kind mismatch, forbidden internal dependency (including renamed
  `package = ...` aliases and unclassified `service/crates/` path dependencies),
  or framework leak.
* Only `writer-api` and `writer-server` may depend on `axum`, `tower`, or
  `tower-http`, and only `writer-api` may depend on `utoipa` or `utoipa-axum`,
  across all dependency kinds. Crates below the API expose no axum, Tower, or
  utoipa types.
* Transport types that appear in the contract live in `writer-api` and map to
  and from domain types. An internal refactor cannot change the contract
  without the freshness test noticing.
* Every crate sets `publish = false`. Cargo rejects dependency cycles;
  [service/AGENTS.md](../../service/AGENTS.md) restates these rules for
  contributors and coding agents.

### Contract production and freshness

Emit the contract from code with utoipa. Commit it as `service/openapi.json`:
pretty-printed JSON, OpenAPI 3.1.0, ending in a newline. JSON needs no
dependency beyond the `serde_json` the service already uses, and every
TypeScript generator reads it.

`writer-api` builds the served router and the document from the same
`OpenApiRouter`, so routes and documented paths come from one registration.
The document must be deterministic: it carries no host names, ports, build
timestamps, or other machine-specific values.

An integration test, [openapi.rs](../../service/crates/writer-api/tests/openapi.rs),
generates the document and compares it byte for byte with
`service/openapi.json`. On a mismatch it fails with a message naming
`service/openapi.json` and the command that regenerates it. Running that test
with `UPDATE_OPENAPI=1` rewrites the file instead, so the regeneration command,
run from `service/`, is:

```bash
UPDATE_OPENAPI=1 cargo test -p writer-api --test openapi
```

The `service` phase of `tools/check` runs the workspace tests with
`UPDATE_OPENAPI` removed from the environment, so the gate and CI always
compare rather than rewrite. A stale contract therefore fails `tools/check`
with exit status 1.

The attribute on each handler declares its status codes and bodies, and the
compiler does not check them against the handler's return type. Router tests
cover that gap: each documented response is exercised and its body decoded
into the documented type.

Until the service adopts OpenAPI 3.2, document a streaming endpoint as a
`text/event-stream` response and register each event payload type as a named
schema under `components`, so the generated client still exports its type.

Do not serve an interactive documentation UI. It would add vendored assets
and routes without a current need.

### Request execution

* Bind `127.0.0.1:8888` by default. Exposure beyond loopback requires an
  authentication and hosting decision first.
* Await async I/O directly. Run blocking or substantial CPU work, such as
  whole-manuscript analysis, through `tokio::task::spawn_blocking` behind a
  bounded concurrency permit held until the work finishes.
* Make outbound model provider calls with an async client on the same Tokio
  runtime. The agent decision selects the client and provider.
* Stream incremental results with axum's SSE support rather than holding a
  request open for a complete response.
* On SIGINT or SIGTERM, stop accepting connections, drain in-flight requests
  within a deadline, and end open streams before the runtime stops.
* Add cross-origin support only if the webapp ADR requires it, limited to the
  local development origin it names.

### Testing

* Test handlers through the router as a Tower service, without binding a
  port, covering each documented status code and body.
* The contract freshness test runs with the ordinary workspace tests.
* Keep domain logic in crates that test without axum or a runtime.
* A smoke test of the executable's startup and shutdown arrives with the
  service foundation.

## Consequences

Positive outcomes:

* The contract is generated, so the webapp's client and the served routes
  share one source, and drift fails the gate with a named file and a fix.
* The thin executable and framework-free lower crates keep business logic
  testable without HTTP.
* Axum and Tower give the agent's streaming and middleware needs a
  well-supported path.

Trade-offs and risks:

* Handler attributes duplicate facts the compiler cannot check. Router tests
  must exercise every documented response, or the document can be wrong in
  detail while still fresh.
* utoipa-axum couples axum upgrades to utoipa's release schedule.
* Contract design happens in Rust code review rather than in a document first.
  Reviewers read the diff to `service/openapi.json` to see the API change.
* OpenAPI 3.1 cannot describe the items in a stream, so streamed event types
  are typed only by convention until the move to 3.2.

## Revisit triggers

* Move to OpenAPI 3.2 when the webapp's chosen generator reads it and an
  endpoint streams events. utoipa 6 already emits 3.2, so the change is a
  configuration and regeneration step plus a client regeneration.
* Revisit the framework if axum 0.9 arrives without a compatible utoipa-axum
  release within a reasonable window, or if utoipa stops being maintained.
* Revisit the runtime decision if sustained CPU-heavy analysis needs a
  dedicated executor.

## Follow-up decisions

* Storage engine, schema ownership, and migrations
* Agent framework, model providers, prompt loading, and evaluation running
* API conventions: paths and versioning, error payloads, pagination, and
  idempotency
* Authentication and any hosting beyond loopback

## References

* [axum documentation](https://docs.rs/axum/latest/axum/)
* [Tokio `spawn_blocking`](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)
* [utoipa documentation](https://docs.rs/utoipa/latest/utoipa/)
* [utoipa changelog, including 3.2 support in 6.0](https://github.com/juhaku/utoipa/blob/master/utoipa/CHANGELOG.md)
* [utoipa-axum documentation](https://docs.rs/utoipa-axum/latest/utoipa_axum/)
* [aide](https://github.com/tamasfe/aide)
* [poem-openapi](https://github.com/poem-web/poem/tree/master/poem-openapi)
* [Dropshot](https://github.com/oxidecomputer/dropshot)
* [OpenAPI 3.1.0 specification](https://spec.openapis.org/oas/v3.1.0.html)
* [OpenAPI 3.2.0 specification](https://spec.openapis.org/oas/v3.2.0.html)
* [hey-api request for OpenAPI 3.2](https://github.com/hey-api/hey-api/issues/2660)
* [openapi-typescript request for OpenAPI 3.2](https://github.com/openapi-ts/openapi-typescript/issues/2577)
