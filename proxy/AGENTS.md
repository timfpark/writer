---
title: Proxy Agent Guide
description: Purpose, boundaries, operational rules, governing decisions, and exact commands for coding agents working in proxy/
---

## Purpose and boundaries

`proxy/` is Writer's host-loopback cloud model proxy to Azure AI Foundry: a
`uv`-pinned LiteLLM Proxy (`1.110.2`) paired with a standard-library-only
budget, audit, and config validation core in
[writer_proxy/core.py](./writer_proxy/core.py), a thin LiteLLM
`CustomLogger` adapter and route-hardening startup hook in
[writer_proxy/budget_guard.py](./writer_proxy/budget_guard.py), and Bicep
provisioning templates under [infra/](./infra/). People start with
[README.md](./README.md).

| Path                               | Responsibility                                                                                              |
|------------------------------------|-------------------------------------------------------------------------------------------------------------|
| [pyproject.toml](./pyproject.toml) | Python 3.14 pin, `litellm[proxy]` + `azure-identity` + `starlette>=1.10.0`, Microsoft PyPI proxy, 7d window |
| [uv.lock](./uv.lock)               | Locked hashes for host-only `proxy/.venv/` installation                                                     |
| [config.yaml](./config.yaml)       | JSON-subset YAML mapping Writer aliases to Foundry deployments and token pricing                            |
| [start](./start)                   | Non-interactive foreground launcher binding `127.0.0.1:4100` with hardening flags                           |
| [writer_proxy/](./writer_proxy/)   | Standard-library core (`core.py`) and thin LiteLLM hook (`budget_guard.py`)                                 |
| [infra/](./infra/)                 | Foundry Bicep template, deployment list, and non-interactive `az` deploy wrapper                            |
| [tests/](./tests/)                 | Offline standard-library unit tests run by `tools/check`                                                    |

* `proxy/` calls Azure AI Foundry using keyless Microsoft Entra ID via the
  host's `az login` session (`disableLocalAuth: true`). It never imports
  `service/`, `webapp/`, or `evals/` source, and nothing in `proxy/` ships to
  writers.
* Keep `proxy/.venv/` on the host only; never install it in `.devcontainer/`
  or CI. `tools/check` tests `writer_proxy/core.py`, `config.yaml`, and
  `infra/deployments.json` offline using Python's standard library alone.

## Operational rules

* Keep [writer_proxy/core.py](./writer_proxy/core.py) and [tests/](./tests/)
  compatible with Python 3.9+ standard library only so `tools/check` never
  imports `litellm` or `budget_guard.py`.
* Keep [config.yaml](./config.yaml) in the strict JSON subset of YAML so
  `json.loads()` validates it offline. Every `model_list` entry must use
  `os.environ/...` for `api_base`, omit `api_key`, record positive
  `input_cost_per_token` and `output_cost_per_token`, and match
  [infra/deployments.json](./infra/deployments.json).
* Never commit `.local/proxy/.env`, `usage.jsonl`, subscription IDs, tenant
  IDs, resource account names, or keys. Document settings with placeholders
  in [.env.example](./.env.example).
* Never log prompt or completion text. Keep `turn_off_message_logging: true`,
  `set_verbose: false`, `disable_spend_logs: true`, and
  `disable_error_logs: true` in [config.yaml](./config.yaml), and restrict
  ledger lines to `ALLOWED_LEDGER_FIELDS`.
* Keep `store_model_in_db: false`, `DATABASE_URL` unset,
  `LITELLM_ENABLE_MCP_STDIO` unset, `DISABLE_ADMIN_UI=true`, `NO_DOCS=true`,
  `NO_REDOC=true`, and
  `LITELLM_WORKER_STARTUP_HOOKS=writer_proxy.budget_guard:harden_proxy_app`
  in [start](./start).
* Install Python packages exclusively through
  `https://packagefeedproxy.microsoft.io/pypi/simple/` with `uv sync --locked`
  and preserve the 7-day release-age cooldown in
  [pyproject.toml](./pyproject.toml) and
  [.github/dependabot.yml](../.github/dependabot.yml).
* Toolchain, dependency, or environment changes must update
  [.devcontainer/](../.devcontainer/), version pins
  ([.python-version](./.python-version), [pyproject.toml](./pyproject.toml)),
  and setup documentation in [README.md](./README.md) and root
  [README.md](../README.md) in the same change.

## Governing decisions

* [ADR 0001](../docs/adrs/0001-monorepo-structure.md): repository layout,
  subsystem boundaries, artifact locations, Python packaging exception, and
  `tools/check`
* [ADR 0016](../docs/adrs/0016-cloud-model-proxy.md): LiteLLM Proxy on host
  loopback, keyless Entra ID auth, JSONL spend ledger and caps, no-prose
  logging, Bicep provisioning, and keeping local Ollama direct

## Commands

Run offline unit tests (from `proxy/`):

```bash
python3 -m unittest discover --start-directory tests --top-level-directory .
```

Host setup, provisioning, and run (from the repository root):

```bash
cd proxy && uv sync --locked && cd ..
proxy/infra/deploy --what-if
proxy/infra/deploy
proxy/start
```

From the repository root, `tools/check` runs the offline unit tests in its
`proxy` phase without installing `proxy/.venv/` or contacting Azure.
