---
title: Run the cloud model proxy with a first set of Foundry models
description: Build the local proxy the proxy ADR chooses, deploy a first set of inexpensive and frontier models in Azure AI Foundry behind it, and connect the evals/ harness to it.
author: Tim Park
ms.date: 2026-11-25
ms.topic: reference
subsystems:
  - repository
  - evals
estimated_reading_time: 2
---

## Story

As the maintainer, I want the local proxy running with a first set of cloud
models deployed in Azure AI Foundry, and the evaluation harness able to call
them through it, so that cloud models can be measured on the same cases as
local ones without the harness holding credentials.

## Context

[ADR 0016](../adrs/0016-cloud-model-proxy.md), the cloud model proxy ADR,
chooses LiteLLM Proxy on host loopback, its keyless Entra ID authentication
to Foundry, its client-facing API, its planned `proxy/` subsystem, and how
it records cost and enforces spending caps. The `evals/` harness from
[ADR 0010](../adrs/0010-pair-writing-models.md) reaches models through runtime
adapters, starting with Ollama.
[Backlog 63](./0063-remaining-background-agent-evals.md) uses a frontier
model this story deploys as a ceiling for local results (which item 48 ran
without while this proxy was not yet built), and
[backlog 43](./0043-cloud-model-evals.md) later measures the cloud models
for price and quality.

## Scope

* Create the `proxy/` top-level developer subsystem following
  [ADR 0001](../adrs/0001-monorepo-structure.md#adding-a-subsystem)'s
  checklist and [ADR 0016](../adrs/0016-cloud-model-proxy.md):
  `proxy/README.md`, `proxy/AGENTS.md`, `proxy/pyproject.toml`
  (`requires-python = ">=3.14,<3.15"`), `proxy/.python-version`,
  `proxy/uv.lock` pinned via the Microsoft PyPI proxy with a 7-day
  release-age cooldown, `proxy/config.yaml` (in the JSON subset of YAML
  with explicit per-token pricing and pricing metadata),
  `proxy/.env.example`, and `proxy/start`. Update root `AGENTS.md` (adding
  `proxy/` to the subsystem table and updating the model-runtime rule),
  root `README.md`, `tools/check_docs.py`'s `ALLOWED_SUBSYSTEMS`, and
  `.github/dependabot.yml` (adding a `uv` entry with `cooldown:
  default-days: 7`).
* Implement `proxy/writer_proxy/` as a standard-library-only core module
  (JSONL ledger persistence across restarts, per-run cap requiring
  `X-Writer-Run-Id` with HTTP 400 when omitted, rolling per-period cap
  rejecting over-cap requests with HTTP 429, canary non-leakage, and
  JSON-subset `proxy/config.yaml` validation) behind a thin LiteLLM
  `CustomLogger` adapter, and add a `proxy` phase to `tools/check` that
  unit-tests the standard-library core offline without installing
  `proxy/.venv/` or `litellm`.
* Configure and verify LiteLLM `1.110.2` hardening: name the concrete
  settings that disable database tables, Admin UI, and MCP routes, and
  verify in host smoke tests that `/ui`, `/mcp-rest/test/connection`, and
  `/mcp-rest/test/tools/list` are unreachable or rejected, and that
  client-aborted streams still write a ledger entry with cost.
* Write the Bicep templates and non-interactive Azure CLI wrapper under
  `proxy/infra/` as ADR 0016 specifies, create the Foundry resource with
  `disableLocalAuth: true`, and deploy a first set of models: at least two
  inexpensive models and two frontier models, from at least two model
  providers in the Foundry catalog. Give reasons for each, and record each
  deployment's model, version, region, SKU, and data terms.
* Verify whether `azure_ai/<deployment>` on `/anthropic` supports keyless
  `DefaultAzureCredential` (`az login`) token refresh for Claude without a
  service-principal secret; if not, defer Claude and satisfy the
  two-provider requirement with verified OpenAI and DeepSeek deployments.
* Map each deployment to an alias in `proxy/config.yaml` with explicit
  per-token pricing, and set per-run and per-period spending caps.
* Add a proxy adapter to the `evals/` harness for ADR 0016's client-facing
  API (sending `X-Writer-Run-Id` and `WRITER_PROXY_API_KEY` to
  `WRITER_PROXY_URL`), with streaming, time to the first token, and token
  counts, and record the proxy's reported price in each result summary. Add
  the aliases as configurations in `evals/configs.json`, and configure
  `WRITER_PROXY_URL` (`http://host.docker.internal:4100` in the development
  container) and `WRITER_PROXY_API_KEY` placeholders in `evals/.env.example`.
* Test the `evals/` adapter against an in-process fake of the proxy's API
  (including streaming `usage.cost`, HTTP 400 missing-run-ID, and HTTP 429
  budget rejections), so `tools/check` needs neither the proxy,
  `proxy/.venv/`, Azure credentials, nor network access.
* Document host setup (`uv`, Azure CLI, Python 3.14, `uv sync --locked`)
  and container reachability (`WRITER_PROXY_URL`) in `proxy/README.md` and
  `evals/README.md`: signing in to Azure, creating the deployments,
  starting the proxy, and reaching it from the development container.
* Run one conversation case and one review case on each deployed model as a
  smoke test, and confirm the proxy logs and usage ledger contain no prompt
  or completion text.

## Acceptance criteria

* [ ] Following the documentation on a host signed in to Azure starts the
  proxy with `uv sync --locked` and returns a reply from each deployed
  model through it, on the host and from the development container.
* [ ] `python3 -m writer_evals run <alias> --case review-harbor` writes a
  result summary with tokens, price, and timings for each deployed model.
* [ ] A model request without `X-Writer-Run-Id` is rejected with HTTP 400,
  a request that would exceed a spending cap is refused with HTTP 429, an
  aborted stream still records a ledger entry with cost, and UI and MCP
  routes are unreachable or rejected.
* [ ] No credential is committed, and no prompt or completion text appears in
  the proxy's logs or usage ledger.
* [ ] `tools/check` (including the new `proxy` phase) exits 0 without the
  proxy running, without installing `proxy/.venv/`, and without Azure
  credentials or network access to model providers.

## Prerequisites

None.
