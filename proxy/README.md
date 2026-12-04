---
title: Writer cloud model proxy
description: How to provision Azure AI Foundry models, install the locked LiteLLM proxy on the host, enforce spending caps, and reach it from evals/ and the development container
---

## Overview

`proxy/` is Writer's host-loopback cloud model proxy, specified in
[ADR 0016](../docs/adrs/0016-cloud-model-proxy.md). It runs LiteLLM Proxy
(`1.110.2`) on `127.0.0.1:4100` (overridable via `WRITER_PROXY_PORT`) so
`evals/` and any future `service/` cloud client can call models deployed in
Azure AI Foundry over a uniform OpenAI-compatible API without holding Azure
credentials or pulling LiteLLM's Python dependencies into the development
container.

Nothing in `proxy/` ships to writers, and local Ollama stays direct at
`OLLAMA_HOST` under [ADR 0010](../docs/adrs/0010-pair-writing-models.md).

## Deployed first model set

[infra/deployments.json](./infra/deployments.json) and
[config.yaml](./config.yaml) declare six models across two providers in
`eastus2`, covering inexpensive and frontier tiers. `DataZoneStandard` (US
data boundary) is preferred wherever Foundry offers it, falling back to
`GlobalStandard` where a model is global-only.

| Alias                         | Provider | Tier        | Model                 | Version    | Region  | SKU              | Input / 1M | Output / 1M | Why selected                                                                     |
|-------------------------------|----------|-------------|-----------------------|------------|---------|------------------|------------|-------------|----------------------------------------------------------------------------------|
| `foundry-gpt-6-luna`          | OpenAI   | Inexpensive | `gpt-6-luna`          | 2026-09-22 | eastus2 | DataZoneStandard | $0.11      | $0.55       | Lowest-cost US-boundary OpenAI tier with strong quality-to-cost ratio            |
| `foundry-gpt-5.4-nano`        | OpenAI   | Inexpensive | `gpt-5.4-nano`        | 2026-03-17 | eastus2 | DataZoneStandard | $0.22      | $1.375      | Fast, low-latency US-boundary OpenAI baseline verified in ADR 0016's prototype   |
| `foundry-deepseek-v4.1-flash` | DeepSeek | Inexpensive | `DeepSeek-V4.1-Flash` | 2026-09-10 | eastus2 | GlobalStandard   | $0.375     | $1.50       | Fast second-provider model with high quality-to-performance ratio                |
| `foundry-deepseek-v3.2`       | DeepSeek | Inexpensive | `DeepSeek-V3.2`       | 1          | eastus2 | GlobalStandard   | $0.62      | $1.85       | Proven second-provider `/openai/v1` baseline from ADR 0016's prototype           |
| `foundry-deepseek-v4-pro`     | DeepSeek | Frontier    | `DeepSeek-V4-Pro`     | 2026-04-23 | eastus2 | DataZoneStandard | $1.925     | $3.828      | US-boundary frontier ceiling from a second provider                              |
| `foundry-gpt-5.5`             | OpenAI   | Frontier    | `gpt-5.5`             | 2026-04-24 | eastus2 | DataZoneStandard | $5.50      | $33.00      | US-boundary OpenAI frontier ceiling for pair-writing and background-agent evals  |

All prices were verified on `2026-12-04` against the Azure Retail Prices API
for `eastus2` (`DeepSeek-V3.2` uses its published DataZone meter as a
conservative upper bound because no separate Global meter is listed).

### Data terms and Anthropic Claude deferral

* OpenAI `DataZoneStandard` deployments (`gpt-6-luna`, `gpt-5.4-nano`,
  `gpt-5.5`) process data inside the US data boundary under Microsoft Azure
  AI Foundry data privacy terms; customer prompts and completions are not
  used to train foundation models.
* DeepSeek `DataZoneStandard` (`DeepSeek-V4-Pro`) processes inside the US
  data boundary, and `GlobalStandard` (`DeepSeek-V4.1-Flash`, `DeepSeek-V3.2`)
  may process in any Azure region; all three run on Azure AI Foundry
  infrastructure under Microsoft Azure data privacy terms without sharing
  prompts with DeepSeek or training foundation models.
* Code inspection of LiteLLM `1.110.2`
  (`litellm/llms/azure_ai/anthropic/transformation.py` delegating to
  `BaseAzureLLM.base_validate_azure_environment` and `get_azure_ad_token`)
  confirmed that `azure_ai/` shares `DefaultAzureCredential` token refresh
  when `enable_azure_ad_token_refresh: true` is set. Anthropic deployments
  are deferred because the maintainer elected to stay strictly on Azure AI
  Foundry's `/openai/v1` endpoints rather than connecting to Anthropic or
  supplying Anthropic `ModelProviderData`; OpenAI and DeepSeek satisfy the
  two-provider requirement.

## Hardening and spending controls

[start](./start), [config.yaml](./config.yaml), and
[writer_proxy/budget_guard.py](./writer_proxy/budget_guard.py) apply LiteLLM
`1.110.2` hardening:

| Control                                                        | Setting                                                                                                        | Effect                                                                           |
|----------------------------------------------------------------|----------------------------------------------------------------------------------------------------------------|----------------------------------------------------------------------------------|
| Loopback binding                                               | `--host 127.0.0.1 --port 4100`                                                                                 | Accepts connections only from the host and Docker Desktop `host.docker.internal` |
| No database or Prisma tables                                   | `DATABASE_URL` unset, `general_settings.store_model_in_db: false`                                              | Runs statelessly with no PostgreSQL or Prisma dependency                         |
| No prompt or completion logging                                | `turn_off_message_logging: true`, `set_verbose: false`, `disable_spend_logs: true`, `disable_error_logs: true` | Keeps manuscript and prompt text out of logs and error records                   |
| Admin UI, Swagger, and ReDoc disabled                          | `DISABLE_ADMIN_UI=true`, `NO_DOCS=true`, `NO_REDOC=true`, `ui_access_mode: "admin_only"`                       | Disables UI login/discovery and API docs routes                                  |
| MCP and unused model routes disabled (CVE-2026-42271 defense)  | `LITELLM_ENABLE_MCP_STDIO` unset; `LITELLM_WORKER_STARTUP_HOOKS=writer_proxy.budget_guard:harden_proxy_app`    | Strips `/ui`, `/_next`, `/mcp*`, `/v1beta`, `/v1/realtime`, and unused routes    |
| Required run ID and persistent per-run and rolling-period caps | `callbacks: ["writer_proxy.budget_guard.budget_guard"]`, `.local/proxy/usage.jsonl`                            | Fails closed with HTTP 400 without `X-Writer-Run-Id` and HTTP 429 over USD caps  |

Client-aborted streams are intercepted by
`WriterBudgetGuard.async_post_call_streaming_iterator_hook`, which records an
`aborted` ledger entry charged at a conservative completion-token upper bound
(the request's `max_completion_tokens` or `max_tokens`, or
`WRITER_PROXY_ABORTED_MAX_TOKENS`, defaulting to `4096`) when a client
disconnects before receiving the final usage chunk, so hidden reasoning tokens
cannot escape the spending caps.

## Host setup

Install prerequisites on the host (never inside the development container):

* Python 3.14 (matching [.python-version](./.python-version) and
  [.devcontainer/Dockerfile](../.devcontainer/Dockerfile))
* [uv](https://docs.astral.sh/uv/) (configured by
  [pyproject.toml](./pyproject.toml) to pull exclusively from
  `https://packagefeedproxy.microsoft.io/pypi/simple/` with a 7-day
  release-age cooldown)
* [Azure CLI](https://learn.microsoft.com/cli/azure/) (`az`) with Bicep

1. Sign in to Azure on the host:

   ```bash
   az login
   az account show
   ```

2. Create host-local settings in the ignored `.local/proxy/.env` file and
   generate a local master key:

   ```bash
   mkdir -p .local/proxy
   cp proxy/.env.example .local/proxy/.env
   chmod 600 .local/proxy/.env
   python3 -c "import secrets; print('sk-writer-' + secrets.token_hex(24))"
   ```

   Set `LITELLM_MASTER_KEY`, `AZURE_SUBSCRIPTION_ID`, `AZURE_RESOURCE_GROUP`,
   `FOUNDRY_ACCOUNT_NAME`, and `FOUNDRY_OPENAI_V1_BASE` in `.local/proxy/.env`.
   Default spending caps are `$5.00` per run (`WRITER_PROXY_MAX_RUN_USD`) and
   `$700.00` per 30 days (`WRITER_PROXY_MAX_PERIOD_USD`,
   `WRITER_PROXY_PERIOD_DAYS`).

3. Provision the Foundry `AIServices` resource (`disableLocalAuth: true`),
   assign `Foundry User` and `Cognitive Services OpenAI User` to your
   signed-in user, and deploy the models in
   [infra/deployments.json](./infra/deployments.json):

   ```bash
   proxy/infra/deploy
   ```

   Pass `--what-if` to preview ARM changes without modifying Azure resources.

4. Install locked proxy dependencies into the ignored host virtual
   environment (`proxy/.venv/`):

   ```bash
   cd proxy
   uv sync --locked
   ```

## Running and container reachability

Start the proxy in the foreground from the repository root (stop it with
`Ctrl-C` when finished):

```bash
proxy/start
```

Verify liveliness and model aliases on the host:

```bash
curl -s http://127.0.0.1:4100/health/liveliness
curl -s -H "Authorization: Bearer $WRITER_PROXY_API_KEY" http://127.0.0.1:4100/v1/models
```

From inside the development container, reach the host proxy through Docker
Desktop without placing Azure credentials in the container:

```bash
export WRITER_PROXY_URL=http://host.docker.internal:4100
export WRITER_PROXY_API_KEY=<value of LITELLM_MASTER_KEY from .local/proxy/.env>
cd evals
python3 -m writer_evals run foundry-gpt-6-luna --case review-harbor
```

## Offline tests

Run from `proxy/` (standard library only, no `proxy/.venv/` or network
required):

```bash
cd proxy
python3 -m unittest discover --start-directory tests --top-level-directory .
```

From the repository root, `tools/check` runs these tests in its `proxy` phase.
