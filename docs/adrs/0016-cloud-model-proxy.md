---
title: "ADR 0016: Local proxy for cloud models in Azure AI Foundry"
description: Chooses LiteLLM Proxy running on host loopback with keyless Microsoft Entra ID authentication, a local JSONL spend ledger with per-run and per-period caps, no-prose logging, Bicep and Azure CLI provisioning, and a planned proxy/ developer subsystem while keeping Ollama direct
author: Tim Park
ms.date: 2026-11-29
ms.topic: reference
status: Accepted
subsystems:
  - repository
  - evals
  - service
  - proxy
keywords:
  - adr
  - proxy
  - litellm
  - azure ai foundry
  - entra id
  - cost caps
estimated_reading_time: 14
---

## Status

Accepted on 2026-11-29.

This record amends [ADR 0001](./0001-monorepo-structure.md) by adding a
top-level developer subsystem, [proxy/](../../proxy/README.md), delivered
in item 45. It does
not add cloud models to Writer's shipped pair writer; local models on Ollama
remain the default under [ADR 0010](./0010-pair-writing-models.md), and any
cloud fallback for writers waits on
[backlog 40](../backlog/0040-cloud-model-fallback-adr.md).

## Decision summary

* Run LiteLLM Proxy (`litellm[proxy]` with `azure-identity`), pinned via
  `uv.lock` with a 7-day release-age cooldown and installed on the host
  with `uv sync --locked` through
  `https://packagefeedproxy.microsoft.io/pypi/simple/`, as the single local
  proxy for cloud models hosted in Azure AI Foundry.
* Authenticate the proxy to Foundry without API keys using Microsoft Entra
  ID through the host's Azure CLI login (`az login`) and
  `DefaultAzureCredential` (`enable_azure_ad_token_refresh: true`), with
  `disableLocalAuth: true` on the Foundry resource and the `Foundry User`
  and `Cognitive Services OpenAI User` roles. Protect the local proxy itself
  with a host-local, never-committed `LITELLM_MASTER_KEY` stored in an
  ignored `.local/proxy/.env` file (placeholders only in `proxy/.env.example`).
* Expose both OpenAI-compatible Chat Completions (`/v1/chat/completions`)
  and the Responses API (`/v1/responses`) with SSE streaming, token counts,
  `usage.cost` injected into the final stream chunk
  (`include_cost_in_streaming_usage: true`), and `x-litellm-response-cost`
  on non-streaming replies. Map stable Writer model aliases in committed
  `proxy/config.yaml` (written in the JSON subset of YAML so Python's
  standard library validates it offline) with explicit per-token pricing in
  `model_info`: `azure/<deployment>` with `api_version: v1` against
  Foundry's `/openai/v1` endpoint (verified for OpenAI and DeepSeek, and
  planned for Mistral, xAI, and Meta). Anthropic Claude routing via
  `azure_ai/<deployment>` on `/anthropic` was not reached in the prototype
  and remains unverified for keyless `az login` refresh; backlog 45 must
  verify it or defer Claude without adding a service-principal secret.
* Keep the proxy cloud-only. Both `evals/` and `service/` continue calling
  local Ollama directly at `OLLAMA_HOST` as ADR 0010 specifies, preserving
  offline local writing and Ollama-specific timing, memory, and thinking
  endpoints.
* Run the proxy on the host bound strictly to `127.0.0.1:4100` (overridable
  via `WRITER_PROXY_PORT`), started and stopped explicitly in the foreground
  with database, Admin UI, and MCP routes disabled. Reach it from the
  development container at `http://host.docker.internal:4100` via
  `WRITER_PROXY_URL`, so the container never needs Azure CLI, cloud
  credentials, or LiteLLM's Python dependencies.
* Record per-call metadata (timestamp, alias, deployment, run identifier,
  token counts, latency, USD cost, status) in an ignored local append-only
  ledger (`.local/proxy/usage.jsonl`) and enforce per-run
  (`X-Writer-Run-Id`, required on model-call endpoints with HTTP 400 when
  omitted) and persisted rolling per-period USD spending caps via a
  standard-library-only core module behind a thin LiteLLM `CustomLogger`
  adapter, without PostgreSQL or Prisma. Reject over-cap requests with HTTP
  429 before calling Foundry, and disable prompt and completion logging
  (`turn_off_message_logging: true`, `set_verbose: false`,
  `disable_spend_logs: true`, `disable_error_logs: true`).
* Place the proxy's configuration, `uv` project, budget/audit callback, and
  Azure provisioning templates in a planned top-level developer subsystem,
  `proxy/`, created with backlog 45. Provision Foundry resources and
  deployments with committed Bicep templates and a non-interactive Azure CLI
  wrapper targeting `eastus2`, preferring `DataZoneStandard` where available
  and using `GlobalStandard` where a model requires it.
* Keep `tools/check` independent of the proxy, LiteLLM's dependency tree,
  Azure credentials, and network access by unit-testing `proxy/`'s
  standard-library core and JSON-subset `config.yaml` with `unittest` alone,
  and testing `evals/` and any later `service/` cloud client against fake
  HTTP endpoints and synthetic canary strings.

## Context

[ADR 0010](./0010-pair-writing-models.md) runs Writer's pair writer on local
models served by Ollama at `OLLAMA_HOST`. Several planned stories now need
cloud models hosted in Azure AI Foundry:
[backlog 63](../backlog/0063-remaining-background-agent-evals.md) uses a
frontier cloud model as a ceiling for local background agents (which item 48
ran without while this proxy was not yet built),
item 43 measured inexpensive and
frontier cloud models beside local ones for quality, latency, and price
([evals/cloud-models.md](../../evals/cloud-models.md)), and
[backlog 40](../backlog/0040-cloud-model-fallback-adr.md) may later let
writers opt into a cloud fallback.

A single Foundry resource (`Microsoft.CognitiveServices/accounts`,
`kind: AIServices`) hosts models from multiple providers (OpenAI, Anthropic,
DeepSeek, Mistral, xAI, Meta) and supports keyless Microsoft Entra ID
authentication. However, its endpoints are not uniform: OpenAI and most
partner models answer `/openai/v1/chat/completions` (and OpenAI models also
answer `/openai/v1/responses`), whereas Anthropic Claude models answer
`/anthropic/v1/messages`. Letting each client call Foundry directly would
spread authentication, multi-endpoint translation, pricing, and spend limits
across `evals/` and `service/`, and would force Azure credentials into the
development container.

[ADR 0001](./0001-monorepo-structure.md) requires that no credential enters
the repository or container image, that Python packages install only through
`https://packagefeedproxy.microsoft.io/pypi/simple/` with `uv` and a
committed lockfile, and that a new subsystem follows its checklist.
[ADR 0004](./0004-api-conventions.md) keeps manuscript text out of logs.

## Decision drivers

* Single credential boundary: neither `evals/`, `service/`, nor the
  development container holds Azure credentials or talks to Foundry directly
* Keyless upstream authentication through Microsoft Entra ID, with static
  Foundry API keys disabled at the Azure control plane
* Uniform OpenAI-compatible client surface across Foundry's multi-provider
  catalog, including streaming, token counts, and both Chat Completions and
  the Responses API
* Per-call token, latency, and USD cost accounting with hard per-run and
  per-period spending caps that survive restarts without running a database
  server
* Zero prompt or completion prose in proxy logs, error records, or ledgers
* Installable through the organization's PyPI proxy with pinned lockfiles,
  explicit supply-chain controls, and offline `tools/check` validation
* Clear separation from local Ollama so offline local writing stays fast and
  independent

## Considered options

| Option                                   | Proxy dependencies and install path                             | Keyless Entra ID (`az login`)                           | Multi-provider Foundry APIs (`/openai/v1` + `/anthropic`)                 | Streaming + cost accounting                                  | Per-run and per-period USD caps                             | No-prose logging                                           | Maintenance and risk                                                                    |
|------------------------------------------|-----------------------------------------------------------------|---------------------------------------------------------|---------------------------------------------------------------------------|--------------------------------------------------------------|-------------------------------------------------------------|------------------------------------------------------------|-----------------------------------------------------------------------------------------|
| LiteLLM Proxy (chosen)                   | `uv` + `uv.lock` via Microsoft PyPI proxy (118 Python packages) | Built-in via `azure-identity` + token refresh flag      | `azure/` on `/openai/v1` verified; `azure_ai/` on `/anthropic` unverified | Built-in SSE + `usage.cost` injection + cost response header | Thin `CustomLogger` hook + local JSONL ledger (no Postgres) | `turn_off_message_logging: true` + disabled spend/error DB | Low provider-maintenance cost; large dependency tree requires strict pinning and audits |
| Envoy AI Gateway / Agent Router (`aigw`) | Standalone Go/Envoy binary or Docker image outside repo stack   | Uses Entra client credentials (App Registration secret) | Strong OpenAI/Anthropic routing                                           | Streaming + token metrics; no built-in USD response header   | Token rate limits locally; USD budgets require hosted Azure | Configurable Envoy access logs                             | Adds Go/Envoy or Docker runtime; lacks keyless `az login` and local USD spend ledger    |
| Small custom proxy written for Writer    | Python stdlib (0 deps) or Rust crate in `service/`              | Direct via `az account get-access-token`                | Must hand-build `/anthropic/v1/messages` SSE translation                  | Full control over headers, ledger, and SSE parsing           | Native atomic JSONL ledger and caps                         | Guaranteed by construction                                 | Lowest supply-chain surface, but must track Foundry and provider wire changes by hand   |
| Direct Foundry calls from each client    | None beyond per-client Azure SDKs                               | Each client and devcontainer needs Azure auth           | Duplicated across Python (`evals/`) and Rust (`service/`)                 | Duplicated across clients                                    | No central enforcement point across runs or tools           | Must be enforced separately in every client                | Breaks the credential boundary and duplicates routing, pricing, and caps                |

### LiteLLM Proxy

LiteLLM Proxy is an established OpenAI-compatible gateway with first-class
Azure AI Foundry support, native streaming cost injection, and a hook API
(`CustomLogger`) that enforces custom pre-call budgets and post-call logging
without provisioning PostgreSQL or Prisma.

Its main liability is supply-chain and dependency surface. Installing
`litellm[proxy]` and `azure-identity` pulls 118 Python packages. LiteLLM
also had three major 2026 security incidents: two PyPI supply-chain
compromises (March 24, 2026 `litellm 1.82.7` and `1.82.8`, attributed to
TeamPCP via compromised CI/CD, which harvested credentials and added a
`.pth` startup hook in `1.82.8`, and October 21, 2026 `litellm 1.107.0` on
PyPI and container registries, which used `.pth` and `sitecustomize` startup
hooks to steal developer and cloud credentials) plus CVE-2026-42271 (added
to CISA KEV in June 2026 and fixed in `1.83.7`), an authenticated command
execution vulnerability where any valid proxy API key, including a
low-privilege key, could invoke `POST /mcp-rest/test/connection` and
`POST /mcp-rest/test/tools/list` with a stdio server configuration to run
arbitrary host commands. Because the proxy holds access to Azure tokens on
the maintainer's host, adopting LiteLLM requires strict operational controls:

* Pin exact versions and hashes in a committed `proxy/uv.lock` (starting at
  `litellm>=1.110.2`, `starlette>=1.10.0`), installed strictly with
  `uv sync --locked` through
  `https://packagefeedproxy.microsoft.io/pypi/simple/` into an isolated host
  `proxy/.venv/`. Never install `proxy/.venv/` in the development container
  (which holds `GH_TOKEN`) or in CI.
* Enforce a 7-day release-age cooldown so short-lived poisoned releases
  (live for only a few hours in both 2026 compromises) cannot enter a
  lockfile before advisories and yanks land: configure `exclude-newer`
  (or a 7-day relative cooldown) in `proxy/pyproject.toml` when updating
  `proxy/uv.lock`, and set `cooldown: default-days: 7` on `proxy/`'s
  Dependabot `uv` entry (matching `webapp`). Pair that with GitHub's
  dependency review action and Dependabot alerts on `proxy/uv.lock`, and
  review LiteLLM upgrades manually rather than floating versions.
* Bind strictly to `127.0.0.1`, require a locally generated
  `LITELLM_MASTER_KEY`, keep `DATABASE_URL` unset (`store_model_in_db:
  false`), leave `LITELLM_ENABLE_MCP_STDIO` unset/false, disable Admin UI
  and MCP routes using LiteLLM `1.110.2`'s concrete proxy settings verified
  in backlog 45 (testing that `/ui`, `/mcp-rest/test/connection`, and
  `/mcp-rest/test/tools/list` are unreachable or rejected), and keep the
  proxy stopped when not running cloud evaluations.

### Envoy AI Gateway / Agent Router (`aigw`)

Envoy AI Gateway (renamed Agent Router) provides a standalone `aigw` CLI
backed by Envoy. It handles streaming and multi-provider routing cleanly,
but its Azure OpenAI Entra ID integration is documented around OAuth 2.0
client-credentials flows (requiring an Entra App Registration and client
secret) rather than keyless host `az login`. Local standalone `aigw` also
lacks built-in USD per-run and per-period spending caps and response-cost
headers (those live in Azure's hosted AI Gateway product), and it adds a Go
and Envoy or Docker runtime dependency outside Writer's Rust, Node.js, and
Python baseline.

### Small custom proxy written for Writer

A small proxy in Python's standard library (zero dependencies) or as a Rust
binary crate in `service/` (`axum`, `tokio`, `reqwest`) would minimize
supply-chain risk and give complete control over Entra ID tokens, JSONL
ledgers, and no-prose logging. However, it would make Writer maintain
streaming SSE translation between OpenAI Chat Completions and Foundry's
Anthropic `/anthropic/v1/messages` API, reasoning-token and cached-token
usage schemas, Responses API pass-through, and provider error normalization
as Foundry's catalog evolves. The maintainer chose LiteLLM Proxy to avoid
maintaining provider adapters by hand while keeping strict pinning and
loopback isolation.

### Direct Foundry calls and Azure-hosted AI Gateway

Calling Foundry directly from `evals/` and `service/` fails the core
requirement: every client and the development container would need Azure
authentication, and no single process could cap total spend across runs. An
Azure-hosted AI Gateway (Azure API Management or Foundry AI Gateway) adds
cloud infrastructure charges and propagation latency (~1 minute for budget
edits) without solving local credential isolation for the development
container.

## Decision

### Proxy choice and dependency installation

Adopt LiteLLM Proxy (`litellm[proxy]` plus `azure-identity`), managed with
`uv` in a planned top-level developer subsystem `proxy/`. Pin
`requires-python = ">=3.14,<3.15"` in `proxy/pyproject.toml`, pin `3.14` in
`proxy/.python-version` (matching `.devcontainer/Dockerfile`'s Python 3.14
line), and lock dependencies in `proxy/uv.lock` (starting at
`litellm>=1.110.2`) with a 7-day release-age cooldown. Configure `uv` to
install Python packages exclusively from
`https://packagefeedproxy.microsoft.io/pypi/simple/` via `uv sync --locked`
into an ignored host virtual environment (`proxy/.venv/`). Host setup
requires `uv` and the Azure CLI (`az`); note that if `uv` downloads a
managed Python 3.14 interpreter on the host, it fetches from
`python-build-standalone` on GitHub rather than the PyPI proxy (using a
host-installed Python 3.14 avoids that download). Keep `proxy/.venv/` out
of the development container and CI.

### Authentication to Foundry and local client auth

* Upstream (proxy to Foundry): use keyless Microsoft Entra ID. Enable
  `litellm_settings.enable_azure_ad_token_refresh: true` so LiteLLM calls
  `azure-identity`'s `DefaultAzureCredential`, which acquires and refreshes
  short-lived bearer tokens from the host's `az login` session (and
  automatically uses a managed identity if ever hosted in Azure). Default
  scope is `https://cognitiveservices.azure.com/.default` (overridable via
  `AZURE_SCOPE` when an endpoint requires `https://ai.azure.com/.default`).
* Control plane hardening: set `properties.disableLocalAuth: true` on the
  Foundry resource so static API keys are rejected by Azure. Assign the
  signed-in principal the built-in `Foundry User`
  (`53ca6127-db72-4b80-b1b0-d745d6d5456d`) and
  `Cognitive Services OpenAI User` roles on the resource.
* Downstream (client to proxy): LiteLLM 1.110.2 refuses to start without a
  strong `LITELLM_MASTER_KEY`. Generate a random key locally on first setup,
  store it in ignored `.local/proxy/.env`, and pass the same value to local
  clients (`WRITER_PROXY_API_KEY` in `evals/` and later `service/`). Commit
  placeholders only in `proxy/.env.example` and `evals/.env.example`. This
  prevents unauthenticated browser tabs or stray host processes from calling
  paid Foundry deployments on loopback.

### Client-facing API and model-alias routing

Clients call one loopback OpenAI-compatible base URL (`WRITER_PROXY_URL`,
defaulting to `http://127.0.0.1:4100`):

* `POST /v1/chat/completions` with `stream: true` and
  `stream_options: {"include_usage": true}` is the primary API for `evals/`
  (backlog 45) and any future `service/` cloud client because every Foundry
  `/openai/v1` provider answers it behind LiteLLM (verified on OpenAI and
  DeepSeek), and LiteLLM also provides a translator for Foundry's
  `/anthropic/v1/messages` route (pending keyless-auth verification for
  Claude in backlog 45).
* `POST /v1/responses` (streaming and non-streaming) is enabled on the same
  proxy for OpenAI deployments that expose Responses-only features.
* `GET /v1/models` and `GET /health/liveliness` provide discovery and
  readiness checks.
* Enable `litellm_settings.include_cost_in_streaming_usage: true` so
  streaming replies include `usage.cost` in the final SSE chunk; non-streaming
  replies carry `x-litellm-response-cost`. Clients record this reported USD
  price directly in run summaries.

Committed `proxy/config.yaml` uses the JSON subset of YAML (valid YAML 1.2,
loaded directly by LiteLLM's PyYAML parser and validated offline by Python's
standard-library `json` module) to map stable Writer aliases (for example
`foundry-gpt-nano` or `foundry-deepseek`) to Foundry deployments using
environment-expanded resource endpoints (never hardcoding private account
names):

* Models served on Foundry's unified `/openai/v1` route (verified on OpenAI
  and DeepSeek; planned for Mistral, xAI, and Meta) configure
  `model: azure/<deployment>`,
  `api_base: os.environ/FOUNDRY_OPENAI_V1_BASE`
  (`https://<resource>.services.ai.azure.com/openai/v1`), and
  `api_version: v1`.
* Anthropic Claude deployments are planned to configure
  `model: azure_ai/<deployment>` with
  `api_base: os.environ/FOUNDRY_ANTHROPIC_BASE`
  (`https://<resource>.services.ai.azure.com/anthropic`), letting LiteLLM
  translate `/v1/chat/completions` requests to Foundry's
  `/anthropic/v1/messages` endpoint. Because the prototype could not deploy
  Claude (`InvalidModelProviderData`, finding 9) and LiteLLM's Azure
  Anthropic docs show either a static `AZURE_AD_TOKEN` or service-principal
  client-secret refresh (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`,
  `AZURE_CLIENT_SECRET`), this path is unverified. Backlog 45 must prove
  that `enable_azure_ad_token_refresh` with `DefaultAzureCredential`
  (`az login`) refreshes tokens for `azure_ai/` without any static secret;
  if it does not, backlog 45 defers Claude rather than introducing a
  service-principal secret (verified OpenAI and DeepSeek deployments
  already satisfy backlog 45's two-provider requirement).
* Every `model_list` entry sets explicit `model_info.input_cost_per_token`
  and `model_info.output_cost_per_token` values alongside metadata fields
  recording the pricing date and source (since JSON-subset YAML does not
  carry comments), so non-OpenAI Foundry deployments and custom aliases
  always compute accurate USD costs instead of falling back to zero.

### Local Ollama stays direct

The proxy routes cloud models only. `evals/` and `service/` keep calling
local Ollama directly at `OLLAMA_HOST` (`http://127.0.0.1:11434` on the host
and `http://host.docker.internal:11434` inside the development container), as
[ADR 0010](./0010-pair-writing-models.md) specifies:

* Local-first writing remains completely independent of the cloud proxy
  process and works offline with no extra daemon.
* `evals/` and `service/` rely on Ollama's native endpoints and metadata
  (`/api/chat`, `/api/tags`, `/api/show`, `/api/ps`, `/api/generate`,
  `keep_alive`, `think` levels, `load_duration`, `prompt_eval_duration`,
  `eval_duration`, and runner VRAM) that OpenAI's `/v1/chat/completions`
  format does not carry.
* Trust domains remain separated: local manuscripts stay on a process with
  zero cloud credentials, while cloud requests travel exclusively through
  `WRITER_PROXY_URL`.

### Runtime location, port, lifecycle, and container access

* Run LiteLLM Proxy on the host, bound strictly to `127.0.0.1:4100`
  (overridable via `WRITER_PROXY_PORT`). Port `4100` avoids colliding with
  `service/` (`8888`, `8889`), `webapp/` (`5180`, `5181`), Ollama (`11434`),
  and LiteLLM's default `4000`, which other local developer tools commonly
  use.
* Start and stop the proxy explicitly in the foreground via a committed
  wrapper script (planned `proxy/start`, checking `az account show`, loading
  `.local/proxy/.env`, and running `litellm --host 127.0.0.1 --port 4100`).
  `SIGINT` or `SIGTERM` shuts it down cleanly; no background daemon runs
  when cloud calls are not needed.
* Inside the development container, set
  `WRITER_PROXY_URL=http://host.docker.internal:4100` (matching ADR 0010's
  `OLLAMA_HOST=http://host.docker.internal:11434` pattern). Docker Desktop
  forwards `host.docker.internal` to the host's loopback `127.0.0.1` without
  exposing the proxy to the LAN, and the development container never needs
  Azure CLI or cloud credentials.

### Usage recording, spending caps, and no-prose logging

LiteLLM's built-in virtual-key budget tables require PostgreSQL and Prisma.
To avoid running a database for a single-host developer proxy while keeping
all budget, audit, and config logic testable with the Python standard
library alone, split `proxy/writer_proxy/` into two layers:

* A standard-library-only core module (planned `proxy/writer_proxy/core.py`)
  that implements JSONL ledger persistence, per-run and rolling per-period
  cap checks, `X-Writer-Run-Id` validation, canary/no-prose audit helpers,
  and JSON-subset `config.yaml` validation, with zero third-party imports.
* A thin LiteLLM `CustomLogger` adapter (planned
  `proxy/writer_proxy/budget_guard.py`) attached via
  `litellm_settings.callbacks` that delegates `async_pre_call_hook` and
  completion/failure logging to the core module and is imported only when
  LiteLLM runs on the host.

Together they enforce these rules:

* Usage ledger: on every completed, failed, or aborted call, append one JSON
  line to an ignored local file (`.local/proxy/usage.jsonl`, overridable via
  `WRITER_PROXY_LEDGER`) containing UTC timestamp, model alias, upstream
  deployment, call type, `run_id` (from request header `X-Writer-Run-Id`),
  status, `prompt_tokens`, `completion_tokens`, `cost_usd`, and
  `latency_ms`. Never record `messages`, `input`, system prompts, tool
  payloads, or completion text.
* Required run identifier: every model-call request (`/v1/chat/completions`,
  `/v1/responses`) must supply a non-empty `X-Writer-Run-Id` header;
  requests omitting it fail immediately with HTTP 400 (`missing_run_id`)
  before calling Foundry. Avoiding a shared `"default"` bucket prevents
  header-less calls from accumulating across restarts and permanently
  tripping `WRITER_PROXY_MAX_RUN_USD`. Non-model routes
  (`GET /health/liveliness`, `GET /v1/models`) do not require
  `X-Writer-Run-Id`.
* Spending caps: load existing ledger totals under a lock at startup so
  restarts never reset accumulated spend. In `async_pre_call_hook`, check
  two caps before forwarding to Foundry:
  * Per-run cap (`WRITER_PROXY_MAX_RUN_USD`, keyed by `X-Writer-Run-Id`):
    stops a single runaway evaluation sweep or retry loop.
  * Rolling per-period cap (`WRITER_PROXY_MAX_PERIOD_USD` over
    `WRITER_PROXY_PERIOD_DAYS`, defaulting to 30 days): bounds total
    spending across all runs and restarts.
  * When either cap is reached or exceeded, fail immediately with HTTP 429
    (`budget_exceeded` naming `scope`, `spend_usd`, and `limit_usd`) without
    calling Foundry.
* Concurrency and aborted-stream accounting: checking accumulated spend
  before forwarding allows concurrent in-flight calls started while spend is
  still under the cap to overshoot by up to the sum of all in-flight calls'
  costs. This is acceptable for single-maintainer evaluation runs; if higher
  concurrency is later needed, add a conservative per-call reservation in
  `async_pre_call_hook` reconciled on completion. Separately, a client that
  disconnects mid-stream may not yield a final usage chunk; backlog 45 must
  test client-aborted streams and verify that a ledger line with recorded or
  conservative estimated cost is still written.
* Privacy hardening: configure `litellm_settings.turn_off_message_logging:
  true`, `litellm_settings.set_verbose: false`,
  `general_settings.disable_spend_logs: true`, and
  `general_settings.disable_error_logs: true`. Verify mechanically in
  backlog 45's tests that a synthetic canary string in both prompt and
  completion never appears in proxy logs or the usage ledger.

### Repository placement and ADR 0001 amendment

Reserve a planned top-level developer subsystem, `proxy/`, amending
[ADR 0001](./0001-monorepo-structure.md). Placing the proxy in `proxy/`
rather than `evals/` or `tools/` preserves `evals/` as standard-library
Python only, avoids coupling future `service/` cloud fallback (backlog 40)
to `evals/`, and keeps `tools/` focused on repository maintenance and
validation scripts.

This ADR updates ADR 0001 now to reserve `proxy/` in its status, decision
summary, target-layout tree, subsystem boundaries table, and Python
packaging baseline (keeping `tools/` and `evals/` standard-library-only
while allowing `uv`-pinned third-party Python packages exclusively in
`proxy/`). Like `evals/`, `proxy/` is a host-side developer subsystem that
ships nothing to writers, so it does not trigger ADR 0001's `apps/` and
`packages/` layout change. Following ADR 0001, no empty `proxy/` folder was
created by this ADR; item 45 created [proxy/](../../proxy/README.md) with
its first deliverable and applied ADR 0001's
[Adding a subsystem](./0001-monorepo-structure.md#adding-a-subsystem)
checklist, including updating root `AGENTS.md` (adding `proxy/` to the
subsystem table and updating the model-runtime rule so `evals/` and
`service/` call local Ollama directly and cloud models only through
`proxy/`), updating root `README.md`, and adding `proxy` to
`tools/check_docs.py`'s `ALLOWED_SUBSYSTEMS`:

* `proxy/README.md` and `proxy/AGENTS.md` (linking this ADR and ADR 0001)
* `proxy/pyproject.toml` (`requires-python = ">=3.14,<3.15"`),
  `proxy/.python-version`, and `proxy/uv.lock` pinned via the Microsoft PyPI
  proxy with a 7-day release-age cooldown, plus a Dependabot `uv` entry with
  `cooldown: default-days: 7` in `.github/dependabot.yml`
* `proxy/config.yaml` (JSON subset of YAML), `proxy/.env.example`, and
  `proxy/start`
* `proxy/writer_proxy/` (standard-library-only core module for ledger,
  caps, redaction, and config checks; thin LiteLLM `CustomLogger` adapter;
  and offline `unittest` suite)
* `proxy/infra/` (Bicep templates and non-interactive Azure CLI wrapper)
* A `proxy` phase in `tools/check` running `python3 -m unittest` against
  `proxy/writer_proxy/`'s standard-library core and JSON-subset
  `proxy/config.yaml` without installing `proxy/.venv/` or importing
  `litellm`, keeping LiteLLM's 118-package tree out of the development
  container and CI

### Foundry provisioning and deployment conventions

Record Azure AI Foundry infrastructure declaratively in `proxy/infra/`
(planned in backlog 45) using Bicep templates invoked by a thin,
non-interactive Azure CLI script (`proxy/infra/deploy`, planned). Never
commit subscription IDs, tenant IDs, resource names, or keys; pass them as
environment variables or local parameter files under `.local/proxy/`,
documented with placeholders in `proxy/.env.example`.

* Resource: `Microsoft.CognitiveServices/accounts` with `kind: 'AIServices'`,
  `sku.name: 'S0'`, explicit `customSubDomainName` (required for Entra ID),
  and `properties.disableLocalAuth: true`.
* Roles: assign `Foundry User` (`53ca6127-db72-4b80-b1b0-d745d6d5456d`) and
  `Cognitive Services OpenAI User` to the deploying user's object ID.
* Region: `eastus2`, which hosts the broadest multi-provider Foundry catalog
  (OpenAI GPT-5.x, Anthropic Claude, DeepSeek, Mistral, xAI, Meta, and
  MoonshotAI deployments).
* Deployment SKUs: prefer `DataZoneStandard` (US data boundary) whenever the
  chosen model supports it, and use `GlobalStandard` where a provider offers
  only global deployment (such as several Anthropic Claude and partner
  models). Document each deployment's exact model name, version, region,
  SKU, and data terms in `proxy/config.yaml` and backlog 45/43. Supply
  Anthropic's required `ModelProviderData` (`industry`, `organizationName`,
  `countryCode`) through local deployment parameters rather than committing
  organization-specific values.

### Offline validation (`tools/check`)

`tools/check` must exit 0 without the proxy running, without installing
`proxy/.venv/` or `litellm`, without Azure CLI or credentials, and without
network access to model providers:

* `evals/` (backlog 45) tests its proxy adapter against an in-process fake
  HTTP server implementing `/v1/chat/completions` SSE streaming with
  `usage.cost`, HTTP 400 missing-run-ID errors, and HTTP 429 budget
  rejections.
* `proxy/` (backlog 45) unit-tests its standard-library-only core module
  with `python3 -m unittest` offline (ledger persistence across restarts,
  per-run and rolling-period cap enforcement, missing `X-Writer-Run-Id`
  rejection, JSON-subset `proxy/config.yaml` validation, and canary
  non-leakage) without importing `litellm` or `budget_guard.py`. The thin
  LiteLLM adapter, disabled UI/MCP route checks, and aborted-stream ledger
  recording are verified during host-side proxy smoke tests in backlog 45.
* Any future `service/` cloud provider (backlog 40) follows the same
  fake-endpoint pattern used by `writer-agent`'s `OllamaProvider` tests.

## Prototype findings

On 2026-11-29, a throwaway prototype ran outside the repository (in `/tmp`,
deleted afterward) against a temporary `AIServices` Foundry resource in
`eastus2` (also deleted afterward) with `disableLocalAuth: true` and two
`GlobalStandard` deployments (`gpt-5.4-nano` version `2026-03-17` and
`DeepSeek-V3.2` version `1`). The prototype produced nine findings that
shaped this decision:

1. Registry proxy install: `uv` resolved and installed `litellm[proxy]`
   (`1.110.2`), `azure-identity` (`1.27.0`), and `starlette` (`1.10.0`) from
   `https://packagefeedproxy.microsoft.io/pypi/simple/` (118 packages total)
   in an isolated Python 3.14 virtual environment with no direct PyPI
   downloads.
2. Keyless Entra ID authentication: `enable_azure_ad_token_refresh: true`
   authenticated cleanly via the host's `az login` session against a
   resource with `disableLocalAuth: true`. RBAC lookup confirmed the
   built-in role name is `Foundry User`
   (`53ca6127-db72-4b80-b1b0-d745d6d5456d`, renamed from `Azure AI User`),
   paired with `Cognitive Services OpenAI User`.
3. Mandatory local master key: LiteLLM `1.110.2` refused to boot without
   `LITELLM_MASTER_KEY` (`UnsafeMasterKeyError`), confirming that keeping a
   host-local generated key in `.local/proxy/.env` matches LiteLLM's
   security model and hardens the loopback port.
4. Multi-provider `/openai/v1` routing gotcha: pointing `azure_ai/deepseek-v3.2`
   at `https://<resource>.services.ai.azure.com/openai/v1` returned HTTP 404
   because LiteLLM's `azure_ai/` prefix targets `/models` or `/anthropic`.
   Using `azure/deepseek-v3.2` with `api_base: .../openai/v1` and
   `api_version: v1` succeeded (HTTP 200, streaming SSE, 10 prompt and 10
   completion tokens). Both OpenAI and non-OpenAI models on `/openai/v1`
   therefore use `azure/<deployment>` with `api_version: v1`, while
   `azure_ai/` is reserved for Claude deployments on `/anthropic` (pending
   keyless-auth verification in backlog 45).
5. Streaming Chat Completions and Responses API: `/v1/chat/completions`
   with `stream: true` and `stream_options: {"include_usage": true}`
   returned token counts and injected `usage.cost` directly into the final
   SSE chunk for both `foundry-gpt-nano` (`$0.00002575`) and
   `foundry-deepseek` (`$0.0000226` using explicit `model_info` per-token
   rates). `/v1/responses` against `foundry-gpt-nano` succeeded with HTTP
   200, token usage, and `x-litellm-response-cost: 1.24e-05`.
6. Persistent per-run and per-period caps without PostgreSQL: the prototype
   `CustomLogger` hook backed by `usage.jsonl` rejected a second call on the
   same `X-Writer-Run-Id` in 2.0 ms with HTTP 429 (`scope: "run"`), and
   after restarting the proxy with a tight period cap, reloaded prior spend
   from `usage.jsonl` and rejected a fresh `X-Writer-Run-Id` in 1.3 ms with
   HTTP 429 (`scope: "period"`) without contacting Foundry.
7. No-prose logging verified with canary tokens: sending a synthetic prompt
   canary and having the model echo a synthetic reply canary produced zero
   matches in both LiteLLM's stdout/stderr log and `usage.jsonl`.
8. Container-to-host reachability: while LiteLLM listened strictly on
   `127.0.0.1:4100`, a Docker container reached
   `http://host.docker.internal:4100/health/liveliness` and received
   `"I'm alive!"`.
9. Anthropic deployment metadata and unverified Claude path: attempting to
   deploy `claude-haiku-4-5` via
   `az cognitiveservices account deployment create` returned
   `InvalidModelProviderData`, showing that Anthropic deployments on Foundry
   require `ModelProviderData` (`industry`, `organizationName`,
   `countryCode`) in the ARM/Bicep deployment definition. Because deployment
   did not complete, no request reached `azure_ai/` on `/anthropic`, leaving
   Claude routing and keyless `DefaultAzureCredential` (`az login`) token
   refresh unverified for backlog 45 to prove.

## Delivery verification

On 2026-12-04, item 45 verified the delivered [proxy/](../../proxy/README.md)
subsystem on the host against LiteLLM `1.110.2` and live `eastus2` Foundry
deployments (`disableLocalAuth: true`, keyless Entra ID via `az login`):

1. Model set and container reachability: all six aliases
   (`foundry-gpt-6-luna`, `foundry-gpt-5.4-nano`,
   `foundry-deepseek-v4.1-flash`, `foundry-deepseek-v3.2`,
   `foundry-deepseek-v4-pro`, `foundry-gpt-5.5`) answered live requests on
   the host and from the development container via
   `http://host.docker.internal:4100`, and `writer_evals run <alias> --case
   review-harbor` recorded tokens, timings, and reported USD cost for each
   model.
2. Hardened routes rejected: `GET /ui`, `POST /mcp-rest/test/connection`,
   `POST /mcp-rest/test/tools/list`, and unused model routes such as
   `POST /v1beta/models/foundry-gpt-6-luna:generateContent` returned HTTP 404
   via `harden_proxy_app`'s route stripping, lazy-feature filtering, and
   blocking middleware; `async_pre_call_hook` also fails closed on any call
   type lacking `X-Writer-Run-Id`.
3. Missing run ID and budget caps: omitting `X-Writer-Run-Id` returned HTTP
   400 (`missing_run_id`) before calling Foundry without appending ledger
   noise. Exceeding `WRITER_PROXY_MAX_RUN_USD` returned HTTP 429
   (`budget_exceeded`, `scope: "run"`) before calling Foundry without
   appending ledger noise. Against a local fake upstream returning HTTP 500
   then HTTP 200, the retried call recorded its billed `status: "ok"` spend
   and tripped the run cap on the next request.
4. Aborted-stream accounting: closing the client socket immediately after
   receiving the first SSE chunk from `foundry-gpt-6-luna`
   (`max_completion_tokens: 400`) wrote a single `status: "aborted"` ledger
   entry charged at the conservative 400-token upper bound (`$0.0002222`),
   tripping a `$0.0001` run cap on the next request.
5. No-prose and metadata hygiene: synthetic prompt and completion canary
   strings echoed by live `foundry-gpt-6-luna` produced zero matches in
   both the proxy log and the JSONL usage ledger, and `/v1/responses` calls
   against a capturing upstream carried no `writer_*` bookkeeping fields in
   provider-visible `metadata`.

## Consequences

* `evals/`, `service/`, and the development container stay completely free
  of Azure credentials, provider-specific wire translation, and LiteLLM's
  Python dependency tree.
* Adding a new `/openai/v1` cloud model in backlog 45 or backlog 43 is a
  Bicep deployment parameter and one `model_list` entry in
  `proxy/config.yaml` with explicit per-token pricing.
* Carrying LiteLLM's 118-package Python dependency graph on the host
  introduces ongoing supply-chain diligence: every update to `proxy/uv.lock`
  must respect the 7-day release-age cooldown and pass dependency review and
  audit, installs use `uv sync --locked` into host-only `proxy/.venv/`, and
  the proxy stays stopped when idle.
* Local-first writing and Ollama evaluations remain untouched and work
  offline without starting the proxy.
* Backlog 45 will create `proxy/` following ADR 0001's checklist, implement
  the stdlib core and thin `CustomLogger` budget/audit adapter, verify UI
  and MCP route disabling and aborted-stream ledger recording, write
  `proxy/infra/` Bicep/CLI provisioning scripts, prove or defer keyless
  Claude routing, deploy the first inexpensive and frontier Foundry models,
  and add the proxy adapter to `evals/`.
