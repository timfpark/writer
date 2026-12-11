---
title: Service Agent Guide
description: Purpose, crate boundaries, operational rules, governing decisions, and exact commands for coding agents working in service/
---

## Purpose and boundaries

`service/` is a Cargo workspace that serves Writer's HTTP API on loopback,
stores the workspace in a data folder, and, in later stories, runs the
pair-writing agent.
Clients reach it only through the API and the committed
[openapi.json](./openapi.json); the service never imports client code. People
start with [README.md](./README.md).

| Crate                                                          | Kind             | Responsibility                                                                                                                                                                     | May depend on                                                                                                                                                                                       |
|----------------------------------------------------------------|------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| [writer-server](./crates/writer-server/)                       | `binary`         | Pure wiring executable: invokes `writer-config`, logs, opens storage, runs `copy`, runs automatic snapshots, builds `AgentCoordinator`, serves, and shuts down                     | `writer-config`, `writer-api`, `writer-snapshots`, `writer-storage`, `writer-storage-fs`, `writer-storage-sql`, `writer-agent`, `writer-agent-contract`, `writer-provider-*`, `writer-host-monitor` |
| [writer-config](./crates/writer-config/)                       | `implementation` | CLI argument parsing (`serve`, `copy`, `--help`), environment variable parsing and validation, mirror provider settings, and platform data-dir rules                               | `writer-agent-contract`, `writer-kit`; no storage or provider `implementation` crates                                                                                                               |
| [writer-api](./crates/writer-api/)                             | `implementation` | Routes, handlers, transport types, `Problem` errors, SSE streams, and the OpenAPI document                                                                                         | `writer-agent-contract`, `writer-storage`, `writer-domain`, axum, `futures-core`, `tower-http`, utoipa                                                                                              |
| [writer-snapshots](./crates/writer-snapshots/)                 | `implementation` | `SnapshotCoordinator` timer-driven idle/max-interval background loop and unconditional graceful-shutdown automatic snapshots                                                       | `writer-storage`, `writer-domain`, Tokio, `tracing`                                                                                                                                                 |
| [writer-agent](./crates/writer-agent/)                         | `implementation` | `AgentCoordinator`, 19,000-word reading assembly with 2,000-word reserve, 500-word revival diff, `PromptRegistry`, review anchoring, living-artifact merging, A/B trials           | `writer-agent-contract`, `writer-storage`, `writer-domain`, `writer-kit`, Tokio (no `process`), `serde`, `serde_json`, `sha2`, `tracing`; no `reqwest`                                              |
| [writer-agent-contract](./crates/writer-agent-contract/)       | `contract`       | `ModelProvider`, `PowerMonitor`, `HostMemoryMonitor`, cohesive coordinator traits (`PairWriterRuntime`, `ConversationEngine`, `ReviewEngine`, `AbTrialService`), and stubs         | `writer-domain`, `serde_json`, Tokio (`sync`); no I/O, networking, axum, Tower, or utoipa                                                                                                           |
| [writer-provider-ollama](./crates/writer-provider-ollama/)     | `implementation` | `OllamaProvider` and `OllamaConfig` over `reqwest` (re-exporting `OLLAMA_HOST` helpers from `writer-kit`)                                                                          | `writer-agent-contract`, `writer-domain`, `writer-kit`, `reqwest`, `serde`, `serde_json`, Tokio, `tracing`                                                                                          |
| [writer-provider-proxy](./crates/writer-provider-proxy/)       | `implementation` | `ProxyProvider` and `ProxyConfig` over `reqwest` (`.no_proxy()`, default-3 semaphore, `X-Writer-Run-Id`, SSE streaming, JSON Schema completions, `WRITER_PROXY_URL`)               | `writer-agent-contract`, `writer-domain`, `writer-kit`, `reqwest`, `serde`, `serde_json`, Tokio, `tracing`                                                                                          |
| [writer-provider-scripted](./crates/writer-provider-scripted/) | `implementation` | `ScriptedProvider`, `ScriptedCloudProvider`, `ScriptedConfig`, `ScriptedMode`, `ScriptedCloudMode`, and deterministic chat, pause review, story-notes, timeline, and continuity    | `writer-agent-contract`, `writer-domain`, `writer-kit`, `serde_json`, `sha2`, Tokio                                                                                                                 |
| [writer-host-monitor](./crates/writer-host-monitor/)           | `implementation` | `OsPowerMonitor` (`pmset`/sysfs) and `OsMemoryMonitor` (`sysctl`/`/proc/meminfo`) without `unsafe` code                                                                            | `writer-agent-contract`, Tokio (including `process`)                                                                                                                                                |
| [writer-storage-fs](./crates/writer-storage-fs/)               | `implementation` | Filesystem backend (`FilesystemStore`, `OpenError`) implementing `WorkspaceStore` and `AgentStore` under `.writer/` with copy cleanup helpers and fault/kill tests                 | `writer-storage`, `writer-domain`, Tokio, serde, `serde_json`, `tempfile`, `unicase`, `unicode-normalization`, `uuid`, `tracing`                                                                    |
| [writer-storage-sql](./crates/writer-storage-sql/)             | `implementation` | SQLite backend (`SqliteStore`) implementing `WorkspaceStore` (including history) and `AgentStore`, copy cleanup helpers, forward-only `migrations/sqlite/`, and schema snapshot    | `writer-storage`, `writer-domain`, SQLx 0.9 (`sqlite-bundled`), Tokio, serde, `serde_json`, `tracing`                                                                                               |
| [writer-storage](./crates/writer-storage/)                     | `contract`       | `WorkspaceStore`, `AgentStore`, `SnapshotTracker`, `NoopSnapshotTracker`, `copy_workspace`, `StoreError`, revision/snapshot/quote/history helpers, conformance suites, test fakes  | `writer-domain`, `writer-kit`, serde, `serde_json` (plus optional `tokio` under `conformance`)                                                                                                      |
| [writer-domain](./crates/writer-domain/)                       | `contract`       | Workspace, conversation, and history domain types, opaque cursors, stripped-Markdown UAX #29 word counting and Myers diffing, limits, and `Tree` checks; no I/O                    | `pulldown-cmark`, `similar`, `unicode-segmentation`; nothing internal, no runtime or framework                                                                                                      |
| [writer-kit](./crates/writer-kit/)                             | `kit`            | Pure shared helpers (`sha256_hex`, `sha256_hex_prefixed`, `normalize_ollama_host`, `ollama_host_is_loopback`, `normalize_proxy_url`, `proxy_host_is_allowed`)                      | `sha2`, `url`; nothing internal, no runtime or framework                                                                                                                                            |

### Crate layering rules

Every crate under `service/crates/` declares `[package.metadata.writer]` with
`kind = "contract" | "kit" | "implementation" | "binary"`:

| Kind             | Role                                                                                  | Target kinds     | Allowed internal dependencies (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`) |
|------------------|---------------------------------------------------------------------------------------|------------------|------------------------------------------------------------------------------------------------|
| `contract`       | Types, traits, error enums, and domain invariants                                     | `lib` (no `bin`) | `contract`, `kit`                                                                              |
| `kit`            | Shared pure helpers with no internal workspace dependencies                           | `lib` (no `bin`) | None                                                                                           |
| `implementation` | Concrete backends, providers, coordinators, HTTP handlers, and other feature behavior | `lib` (no `bin`) | `contract`, `kit`                                                                              |
| `binary`         | Executables containing wiring code only (configuration, composition, lifecycle)       | `bin` (no `lib`) | `implementation`, `contract`, `kit`                                                            |

* Implementations may depend on `contract` and `kit` crates, never on other
  `implementation` crates or `binary` crates. When one implementation needs
  something from another, that dependency goes through a `contract`.
* Only `binary` crates may depend on `implementation` crates, and `binary`
  crates contain wiring code only.
* Enforce this dependency matrix strictly across `[dependencies]`,
  `[dev-dependencies]`, and `[build-dependencies]`. Do not add an
  `implementation` crate to another `implementation` crate's
  `[dev-dependencies]`; keep unit tests on contract fakes, place conformance
  suites with their `contract`, and put cross-implementation integration tests
  in a wiring or integration test target.
* Every crate complies with zero allowlists or exceptions, enforced
  automatically by [tools/check_service_crates.py](../tools/check_service_crates.py)
  in `tools/check`'s `service` phase (checking `[package.metadata.writer].kind`,
  `publish = false`, folder/package name match, target kinds, all internal
  dependency edges including renamed aliases and `service/crates/` paths, and
  framework confinement).
* Only `writer-api` and `writer-server` may depend on `axum`, `tower`, or
  `tower-http`, and only `writer-api` may depend on `utoipa` or `utoipa-axum`,
  across all dependency kinds. Lower crates expose none of them.
* Add a crate under `crates/` only with the behavior that needs it, named as
  its folder, inheriting `[workspace.package]` and `[lints] workspace = true`.
* Product pair-writer prompt templates live in [prompts/](./prompts/)
  ([conversation-grounded.txt](./prompts/conversation-grounded.txt),
  [conversation-concise.txt](./prompts/conversation-concise.txt),
  [conversation-sharp.txt](./prompts/conversation-sharp.txt),
  [pause-combined-focused.txt](./prompts/pause-combined-focused.txt),
  [pause-combined-strict.txt](./prompts/pause-combined-strict.txt),
  [story-notes-focused.txt](./prompts/story-notes-focused.txt),
  [timeline-focused.txt](./prompts/timeline-focused.txt),
  [continuity-focused.txt](./prompts/continuity-focused.txt), and
  [continuity-strict.txt](./prompts/continuity-strict.txt)),
  kept separate from coding-agent files (`AGENTS.md` and `.github/`).
  Evaluation cases live in the top-level [evals/](../evals/) subsystem, not in
  `service/`.

## Operational rules

### Routes and the contract

* Register every route in `v1()` in
  [writer-api/src/lib.rs](./crates/writer-api/src/lib.rs) through
  `OpenApiRouter` with `routes!`, so it is served and documented together.
  Handler paths are relative to `/api/v1`.
* Handlers reach workspace storage through `State<Store>` (an
  `Arc<dyn WorkspaceStore>`), agent persistence through
  `State<AgentStoreHandle>` (an `Arc<dyn AgentStore>`), automatic snapshot
  tracking through `State<SnapshotTrackerHandle>` (an
  `Arc<dyn SnapshotTracker>`), and the pair writer through
  `State<AgentServices>` (cohesive `writer-agent-contract` trait handles)
  supplied to `writer_api::router(store)` (defaulting to
  `AgentServices::unconfigured()` and `NoopSnapshotTracker`),
  `writer_api::router_with_agent(store, agent_store, agent)`, or
  `writer_api::router_with_agent_and_snapshots(store, agent_store, agent, snapshots)`,
  and map transport types to lower-crate types before calling them. Raise a
  body limit per route with `routes!(...).layer(DefaultBodyLimit::max(...))`,
  as the operations that carry document content do.
* Version history routes follow ADR 0015 under `/api/v1/commits`
  (`listCommits`, `createCommit`, `getCommit`, `getCommitTree`,
  `getCommitDocument`, `createCommitRestore`) and `/api/v1/progress`
  (`getProgress`), with additive `Workspace`
  fields (`headCommitId`, `latestManualCommitId`, `hasUncommittedChanges`,
  `lastSnapshotError`) and `ProblemCode::UnreadableContent` (`409`).
  Live writing activity routes live under `/api/v1/activity`
  (`getDailyActivity`, `createActivityRecord`), alongside additive
  `Document.activeWritingSeconds`, persisted outside `.md` files and commits
  in `.writer/activity.jsonl` (with `.writer/activity.json` compatibility) and
  SQLite `activity_*` tables (verified in
  [writer-server/tests/activity.rs](./crates/writer-server/tests/activity.rs)).
  `writer-server` runs `SnapshotCoordinator` background timers configured by
  `WRITER_SNAPSHOT_IDLE_SECONDS` (default `300`) and
  `WRITER_SNAPSHOT_MAX_SECONDS` (default `1800`, both `0` to disable timers)
  plus an unconditional shutdown snapshot; never log commit messages, titles,
  or content (verified in [writer-server/tests/commits.rs](./crates/writer-server/tests/commits.rs)
  and [writer-server/tests/progress.rs](./crates/writer-server/tests/progress.rs)).
* Persisted conversation, background review, living-artifact, and snapshot routes follow ADR
  0013 and ADR 0014 under `/api/v1/threads` (`listThreads`, `createThread`,
  `getThread`, `listThreadTurns`, `createThreadTurn`,
  `getThreadPendingComparison`, `replaceThreadTurnChoice`,
  `replaceThreadTurnSuggestionOutcome`, `deleteThreadStream`,
  `replaceThreadRead`, `getThreadAudit`, `getThreadExport`, `deleteThread`),
  `/api/v1/documents/{documentId}` (`createDocumentReview`,
  `createDocumentSettlement`,
  `listDocumentFindings`, `getDocumentPendingReviewComparison`,
  `replaceDocumentReviewAbChoice`, `listDocumentDismissals`,
  `createDocumentDismissal`, `deleteDocumentDismissal`),
  `/api/v1/findings/{findingId}` (`getFindingAudit`, `replaceFindingOutcome`,
  `deleteFinding`), `/api/v1/artifacts` (`listArtifacts`,
  `replaceArtifactOverride`, `deleteArtifactOverride`, `deleteArtifactEntry`),
  and `/api/v1/snapshots/{snapshotId}` (`getSnapshot`). Pair-writer readiness
  (`getPairWriter`), per-mode model settings (`listPairWriterModels`,
  `replacePairWriterModels`), opt-in cloud consent (`getPairWriterCloudConsent`,
  `replacePairWriterCloudConsent`), prompt catalog and per-mode prompt selection
  (`listPairWriterPrompts`, `replacePairWriterPrompts`), opt-in A/B trial
  configuration (`getPairWriterAbTrial`, `replacePairWriterAbTrial`,
  `deletePairWriterAbTrial`), zero-prose A/B and implicit outcome statistics
  and `evals/` export (`getPairWriterAbStats`, `exportPairWriterAbStats`),
  global Pause (`replacePairWriterPause`), and workspace events
  (`getPairWriterEvents`) live under `/api/v1/pair-writer`. By default (`WRITER_PAIR_WRITER=ollama` or unset),
  `writer-server` uses `OllamaProvider` against `OLLAMA_HOST` (default
  `http://127.0.0.1:11434`, or `http://host.docker.internal:11434` inside the
  development container), `WRITER_CONVERSATION_MODEL` (default
  `gemma4:31b-mlx`), `WRITER_PAUSE_REVIEW_MODEL` (default `gemma4:31b-mlx`),
  and `WRITER_REVIEW_MODEL` (default `muse-glimmer:30b-mlx`), with embedded
  prompts optionally overridden by `WRITER_PROMPTS_DIR`. Setting both
  `WRITER_PROXY_URL` and `WRITER_PROXY_API_KEY` pairs `ProxyProvider` side by
  side with local Ollama (or `WRITER_PAIR_WRITER=none`) for consent-gated cloud
  models under ADR 0017. Set
  `WRITER_PAIR_WRITER=scripted` (with optional `WRITER_SCRIPTED_*` and
  `WRITER_SCRIPTED_CLOUD_MODE` settings in
  [.env.example](./.env.example)) for deterministic replies and reviews in
  tests and demonstrations, or `WRITER_PAIR_WRITER=none` for
  `UnconfiguredProvider`.
* For persisted turns (`POST /api/v1/threads/{threadId}/turns`), closing the
  SSE stream does not stop generation; the turn finishes with `unread = true`,
  and only `DELETE /api/v1/threads/{threadId}/stream` (`Stop`) or
  `DELETE /api/v1/threads/{threadId}` cancels it early. Never log request,
  document, title, snapshot, or reply text; verify with the synthetic markers
  in [writer-server/tests/pair_writer.rs](./crates/writer-server/tests/pair_writer.rs)
  and [writer-server/tests/threads.rs](./crates/writer-server/tests/threads.rs).
* Give every `#[utoipa::path]` an explicit camelCase `operation_id` (such as
  `getHealth`) and exactly one `tag` equal to the first path segment after the
  version, declared in `ApiDoc`'s `tags(...)`.
* Use lowercase kebab-case plural nouns for collections, singular nouns for
  singletons, camelCase parameters, and opaque string `*Id` identifiers. A
  stateless computation is a `POST` to a plural result noun; manuscript text
  never goes in a path or query string.
* Annotate transport types with `#[serde(rename_all = "camelCase")]`; add
  `deny_unknown_fields` to request types. A response `Option<T>` gets
  `#[schema(required = true)]`; an optional request field gets
  `#[serde(default)]` and `#[schema(nullable = false)]`; a request field whose
  `null` carries meaning, such as `parentId`, gets `#[schema(required = true)]`
  and rejects omission. Bodies are objects, collections use an `items` array,
  and arrays are never `null`.
* Never edit [openapi.json](./openapi.json) by hand. Regenerate it with the
  command under [Commands](#commands) and commit it with the route change.
* Serve no CORS layer and no documentation UI; the webapp reaches `/api/`
  through its development server's proxy.

### Errors and privacy

* Every error response is a `Problem` (`application/problem+json`). Return
  `Problem` or a type that converts into it, and use the `Json`, `Path`, and
  `Query` extractors in `writer-api`'s `extract` module rather than axum's, so
  rejections become problems.
* Pick the `ProblemCode` from ADR 0004's table; each code has one status.
* Document every error status an operation can return, including 500, with
  `body = Problem, content_type = "application/problem+json"`. Operations
  with a body also document 400, 413, 415, and 422, by listing
  `BodyProblems` in `responses(...)`.
* Convert a `StoreError` into a `Problem` with `?`, which applies ADR 0006's
  mapping and logs internal failures by operation, identifier, and error
  kind only.
* Never place request content, manuscript text, credentials, serde or
  rejection messages, or provider responses in `detail`, `errors`, or logs.
  Never log bodies or query strings.

### Execution and tests

* Await async I/O directly. Run blocking or CPU-heavy work with
  `tokio::task::spawn_blocking` behind a bounded permit. Stream incremental
  results over SSE with ADR 0004's `done` and `error` framing.
* Test HTTP handler orchestration, DTO mapping, SSE framing, and RFC 9457
  `Problem` mapping against contract fakes in
  [writer-api/tests/handlers.rs](./crates/writer-api/tests/handlers.rs), and
  test shared error code once in
  [writer-api/src/tests.rs](./crates/writer-api/src/tests.rs) with the
  synthetic marker. Test each documented cross-implementation response through
  `writer_api::router(store)` or `writer_api::router_with_agent(...)` under
  `writer-server/tests/` as a Tower service without binding a socket, over a
  `FilesystemStore` opened in a `tempfile::TempDir`, decoding its body into the
  documented type. Send the marker in titles and content in
  [writer-server/tests/workspace.rs](./crates/writer-server/tests/workspace.rs),
  whose captured logs must never contain it.
* Use synthetic prose in tests and fixtures, never a real manuscript.

### Storage

* Put a workspace rule in `writer-domain`, tested there without storage, and
  have every backend apply it through `Tree::check_create` or
  `Tree::check_place` under its write lock, in the same step as the write.
* Give every `WorkspaceStore` behavior a case in `writer-storage`'s
  `conformance` module, expanded by `conformance_tests!`, in the same change;
  test backend-specific rules beside the backend.
* Run each filesystem operation's whole sequence of `std::fs` calls in one
  `spawn_blocking` task that owns the lock guard and a permit, never through
  `tokio::fs`. Every file write goes through `.writer/tmp/`, `sync_all`,
  rename, and a directory sync; a structural change is one rename recorded
  as `pending` in the index first.
* Add a `disk.step("...")` seam before each new I/O step, so the
  interruption tests fail and stop the operation there.
* Storage errors and logs name the operation, item identifier, and I/O
  error kind or database error code, never a path inside the workspace, a
  title, content, or a database error message.
* In `writer-storage-sql`, keep migrations forward-only under
  `migrations/sqlite/` embedded with `sqlx::migrate!`, never edit an applied
  migration (which makes `SqliteStore::open` refuse to open), run SQLite in
  WAL mode with `synchronous = FULL`, `foreign_keys = ON`, and
  `BEGIN IMMEDIATE` write transactions, and regenerate
  [migrations/sqlite-schema.sql](./crates/writer-storage-sql/migrations/sqlite-schema.sql)
  whenever adding a migration.
* Storage constructors take an explicit location; only `writer-config`
  resolves `WRITER_DATA_DIR`, `WRITER_STORAGE`, and their defaults (invoked by
  `writer-server`). Tests open
  stores in a `tempfile::TempDir` and start `writer-server` with
  `WRITER_DATA_DIR` set to one. Back up a SQLite database only while the
  service is stopped (see [README.md](./README.md#back-up-and-upgrade-a-sqlite-database)).

### Toolchain and dependencies

* Change [rust-toolchain.toml](./rust-toolchain.toml) and the Rust `version`
  in [devcontainer.json](../.devcontainer/devcontainer.json) together, and
  update setup docs in [README.md](./README.md) and the root
  [README.md](../README.md) in the same change.
* Declare each dependency once in `[workspace.dependencies]` with default
  features off where practical, and inherit it in members.
* Pick versions with no known advisory; CI's dependency review fails on any
  vulnerability, in any scope and severity. Upgrade axum and utoipa-axum
  together.
* Cargo uses crates.io directly; no registry proxy is required.

## Governing decisions

Consult these when changing architecture, dependencies, or conventions:

* [ADR 0001](../docs/adrs/0001-monorepo-structure.md): repository layout,
  subsystem boundaries, the validation gate, and toolchain pinning
* [ADR 0002](../docs/adrs/0002-service-architecture.md): axum and Tokio, crate
  layout and dependency direction, and the utoipa contract
* [ADR 0003](../docs/adrs/0003-webapp-architecture.md): the webapp's
  same-origin `/api/` proxy to port 8888 and generated client
* [ADR 0004](../docs/adrs/0004-api-conventions.md): versioning, naming,
  problem details, operation IDs and tags, and SSE framing
* [ADR 0005](../docs/adrs/0005-workspace-model.md): the folder and document
  model, its limits, the workspace operations, revision-checked saves, and
  the `writer-domain` crate
* [ADR 0006](../docs/adrs/0006-storage-architecture.md): the
  `WorkspaceStore` interface and conformance suite, the filesystem backend,
  content-hash revisions, `WRITER_DATA_DIR`, and the SQLx path
* [ADR 0010](../docs/adrs/0010-pair-writing-models.md): the local models the
  pair writer runs, their memory and latency, and reaching Ollama through
  `OLLAMA_HOST`
* [ADR 0011](../docs/adrs/0011-background-agents-ux.md): the fifteen
  first-wave background agents, their triggers, work sharing and chaining,
  living-artifact provenance, structural quietness gates, global pause, and
  OS power-state battery policy
* [ADR 0012](../docs/adrs/0012-pair-writing-experience.md): advice-only
  pair-writing journeys, chat threads that record what each reply read, the
  about 19,000-word reading limit, a review cancelled only when its text
  changes and stopped while a reply streams, findings kept by exact quoted
  text, audit metadata, setup and failure states, and first-token, memory,
  battery, and typing targets
* [ADR 0013](../docs/adrs/0013-pair-writing-agent-architecture.md): keeping
  the pair writer inside `writer-agent` with direct `reqwest` providers,
  `AgentCoordinator` GPU preemption, three-tier chaining and quietness gates,
  dual-layer passage anchors, SSE findings and event streams, `pmset`/sysfs
  power state, embedded prompts with `WRITER_PROMPTS_DIR`, and `ServiceRuntime`
  evals
* [ADR 0014](../docs/adrs/0014-agent-conversations.md): `AgentStore` trait
  and conformance suite, content-addressed SHA-256 text snapshots, plain
  atomic `.writer/agent/` storage and SQL migrations, opaque cursor
  pagination, bounded revived-thread diffs, separate `WhatItRead` and
  `AuditRecord` schemas, copy/commit boundaries, export, and zero-prose
  privacy
* [ADR 0015](../docs/adrs/0015-change-control.md): shared content-addressed
  hash tree for history across every backend, explicit commits and permanent
  automatic snapshots, restore and roll-forward recovery, filter-bound commit
  cursor pagination, stripped-Markdown progress stats, and the shared SHA-256
  blob boundary with agent conversations
* [ADR 0016](../docs/adrs/0016-cloud-model-proxy.md): reaching Azure AI
  Foundry cloud models only through the host-loopback LiteLLM proxy with
  spending caps and no-prose logging, while keeping local Ollama direct
* [ADR 0017](../docs/adrs/0017-cloud-model-fallback.md): opt-in per-mode cloud
  fallback via `writer-provider-proxy` alongside direct Ollama, server-side
  fail-closed `consentRequired` (403) and `budgetExceeded` (429), SKU and
  cost metadata, `X-Writer-Run-Id` scoping, and GPU-permit decoupling

## Commands

Run Cargo commands from `service/`:

```bash
cargo run -p writer-server                                                     # serve on 127.0.0.1:8888
WRITER_PORT=8889 cargo run -p writer-server                                    # serve on another loopback port
WRITER_STORAGE=sqlite cargo run -p writer-server                               # serve with the SQLite backend
cargo run -p writer-server -- copy --from filesystem --from-dir /tmp/a \
  --to sqlite --to-dir /tmp/b                                                  # copy a stopped workspace between backends
curl http://127.0.0.1:8888/api/v1/health                                       # expect {"status":"ok"}
cargo test --workspace                                                         # every test, including contract and schema checks
cargo test -p writer-domain                                                    # workspace rules only
cargo test -p writer-kit                                                       # shared SHA-256 and OLLAMA_HOST helpers only
cargo test -p writer-storage                                                   # storage contract helpers and test-support fakes
cargo test -p writer-agent-contract                                            # agent provider, monitor, and coordinator contracts
cargo test -p writer-agent                                                     # coordinator and prompt unit tests against test-support fakes
cargo test -p writer-provider-ollama                                           # Ollama provider unit tests
cargo test -p writer-provider-proxy                                            # local cloud proxy provider unit tests
cargo test -p writer-provider-scripted                                         # scripted provider unit tests
cargo test -p writer-host-monitor                                              # OS power and memory monitor unit tests
cargo test -p writer-config                                                    # CLI parsing, env validation, and platform data-dir unit tests
cargo test -p writer-snapshots                                                 # snapshot timer and shutdown unit tests against test-support fakes
cargo test -p writer-api                                                       # contract-fake handler, DTO, SSE, Problem, conventions, and OpenAPI tests
cargo test -p writer-storage-fs                                                # conformance suites, fault/kill tests, and filesystem backend
cargo test -p writer-storage-sql                                               # conformance suites, migration checks, and SQLite backend
cargo test -p writer-storage-fs --test conformance                             # filesystem conformance suites only
cargo test -p writer-server --test storage_copy                                # cross-backend copy_workspace round-trip tests
WRITER_DATA_DIR=/tmp/writer-data cargo run -p writer-server                    # serve with data in another folder
cargo test -p writer-api --test conventions                                    # ADR 0004 conventions only
cargo test -p writer-server --test workspace                                   # workspace operations through the router
cargo test -p writer-server --test threads                                     # persisted threads, turns, and snapshots
cargo test -p writer-server --test cloud_proxy                                 # side-by-side Ollama + cloud proxy routing and consent
UPDATE_OPENAPI=1 cargo test -p writer-api --test openapi                       # regenerate openapi.json
UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema             # regenerate migrations/sqlite-schema.sql
cargo fmt --all                                                                # format
```

Before reporting work complete, run `tools/check` from the repository root.
Its `service` phase runs `python3 tools/check_service_crates.py`,
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo build --workspace --all-targets --locked`, and
`cargo test --workspace --locked` with `UPDATE_OPENAPI` and
`UPDATE_SQL_SCHEMA` unset. Inside the
development container, `CARGO_TARGET_DIR` points to
`/home/vscode/.cache/writer/cargo-target` so Linux builds stay isolated from
host artifacts in `service/target/`.
