---
title: Evaluations Agent Guide
description: Purpose, boundaries, operational rules, governing decisions, and exact commands for coding agents working in evals/
---

## Purpose and boundaries

`evals/` is Writer's evaluation harness: a standard-library Python package,
[writer_evals](./writer_evals/), that scores models and prompts against
synthetic cases and writes a summary of each run. People start with
[README.md](./README.md).

| Path                                 | Responsibility                                                             |
|--------------------------------------|----------------------------------------------------------------------------|
| [writer_evals/](./writer_evals/)     | Runtimes, case loading, prompts, scoring, runner, judge, and report        |
| [cases/](./cases/)                   | Synthetic case files and the documents they read                           |
| [prompts/](./prompts/)               | Candidate pair-writing prompts and the judge prompts, as `.txt` templates  |
| [configs.json](./configs.json)       | Named configurations of runtime, model, think setting, and options         |
| [baselines.json](./baselines.json)   | Pinned regression baseline summaries and default `compare` thresholds      |
| [cloud-models.md](./cloud-models.md) | Cloud-versus-local comparison of quality, latency, pricing, and data terms |
| [results/](./results/)               | Committed run summaries that decisions cite                                |
| [tests/](./tests/)                   | Unit tests against a fake runtime and a fake of Ollama's HTTP API          |

* The harness reaches models only through runtime adapters in
  [runtimes.py](./writer_evals/runtimes.py), and reaches Writer's own pair
  writer, when it exists, only through the service's HTTP API. It never
  imports `service/` or `webapp/` source.
* Nothing in `evals/` ships to writers, and `tools/check` never runs a model.

## Operational rules

* Use only the Python standard library, and keep the code compatible with
  Python 3.9, the oldest version `tools/check` accepts.
* Write only synthetic prose in cases, prompts, tests, and summaries. Never
  commit model output; summaries keep its digest, and raw output stays in
  `.local/evals/raw/`.
* Add a runtime as an adapter with the same methods as `OllamaRuntime`, and a
  fake-backed test. Read addresses and any credential from the environment
  and document them in [.env.example](./.env.example) with placeholders.
* Keep a case's planted passages verbatim in its documents and attach a
  verified synthetic `reference` solution to every committed case; the loader
  rejects missing passages and `verify-cases` (plus `unittest`) proves every
  reference achieves full recall, full anchor resolution, and zero false
  alarms. Do not tune prompts against `holdout` cases.
* Changing a prompt, case, or document changes its digest, so earlier
  summaries no longer compare directly. Rerun the configurations a decision
  cites before replacing its numbers.
* Never let a judge configuration score a model it is a candidate against.
* Commands exit 0 on success, 1 on a failed generation, failed verification,
  or `compare` regression, and 2 on usage errors and missing models or
  runtimes, naming what is missing.
* Toolchain, dependency, or environment changes update `.devcontainer/`,
  version pins, and setup documentation in the same change.

## Governing decisions

* [ADR 0001](../docs/adrs/0001-monorepo-structure.md): repository layout,
  subsystem boundaries, artifact locations, and `tools/check`
* [ADR 0010](../docs/adrs/0010-pair-writing-models.md): the local models
  Writer runs, how they were measured, and how the service reaches Ollama
* [ADR 0016](../docs/adrs/0016-cloud-model-proxy.md): the host-loopback
  LiteLLM proxy for Azure AI Foundry, keyless Entra ID auth, spending caps,
  and keeping local Ollama direct

## Commands

Run from `evals/`:

```bash
python3 -m unittest discover --start-directory tests --top-level-directory .
python3 -m writer_evals list [--suite regression|capability] [--split tune|holdout] [--task <task>]
python3 -m writer_evals run <config>... [--case <id>] [--task review|pause-agents|<agent>] [--split tune] [--suite regression|capability] [--trials <k>]
python3 -m writer_evals continuity <config>... [--case <id>] [--split tune] [--suite regression|capability] [--trials <k>]
python3 -m writer_evals judge <judge-config> <results...> [--force]
python3 -m writer_evals calibrate export <results...> [--sample 8]
python3 -m writer_evals calibrate score ../.local/evals/calibration/<id>-blind.md
python3 -m writer_evals inspect <results...> [--case <id>] [--failures-only] [--thinking] [--mode whole|chain|incremental]
python3 -m writer_evals verify-cases [--case <id>] [--task <task>] [--split tune|holdout] [--suite regression|capability]
python3 -m writer_evals report [--task <task>] [--split tune|holdout] [--suite regression|capability]
python3 -m writer_evals compare <baseline> <candidate> [--split tune|holdout] [--suite regression|capability] [--task <task>] [--mode whole|chain|incremental] [--allow-partial] [--allow-unjudged] [--json]
```

From the repository root, `tools/check` runs the unit tests in its `evals`
phase.
