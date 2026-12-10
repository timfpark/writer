---
title: Cloud model comparison for pair writing
description: Quality, latency, token usage, per-task and monthly pricing, and data terms for six Azure AI Foundry cloud models measured through the local proxy against ADR 0010's chosen local models
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
keywords:
  - evals
  - cloud models
  - azure ai foundry
  - pricing
  - pair writing
estimated_reading_time: 14
---

## Executive summary

Six cloud models deployed in Azure AI Foundry across two providers (OpenAI and
DeepSeek) and two pricing tiers (inexpensive and frontier) were measured on
2026-12-09 through the host-loopback [cloud model proxy](../proxy/README.md)
beside [ADR 0010](../docs/adrs/0010-pair-writing-models.md)'s chosen local
models (`gemma4:31b-mlx` and `muse-glimmer:30b-mlx`). Every model ran unmodified on the
same prompts and cleaned synthetic corpus (case digest `63605de0a607`)
with no cloud-specific prompt retuning, under the proxy's `$5.00` per-run
spending cap (`$11.55` total spend across 31 cloud runs and 570 cases).

These measurements informed
[ADR 0017](../docs/adrs/0017-cloud-model-fallback.md) without changing
Writer's local-first default. Key findings:

* Cloud models close the local manuscript latency gap by 16x to 132x. On
  20,000-token manuscript conversations, local `gemma4:31b-mlx` waited 93.9 s
  median (141.4 s max) for the first token; cloud models started in 0.71 s
  (`foundry-gpt-5.4-nano`) to 5.80 s (`foundry-gpt-6-luna`), and finished
  25,000-token manuscript reviews in 4.1 s to 15.9 s instead of 196 s locally.
* Cloud models close the long-manuscript continuity gap. Across 10 continuity
  cases (24 planted disconnects across two 4-chapter and two 8-chapter
  12,000-word books, plus 6 zero-disconnect controls), local
  `muse-glimmer:30b-mlx` caught 15/24 chained (5/12 on the 8-chapter
  manuscripts) in 2.15 hours and 126.25 Wh. `foundry-gpt-5.5` reached 22/24
  chained (10/12 on 8-chapter books, 2 false alarms, 100% anchored) at `$1.46`
  per 8-chapter rebuild (`$0.052` per incremental chapter), while inexpensive
  `foundry-gpt-6-luna` reached 21/24 chained (10/12 on 8-chapter books, 2 false
  alarms, 100% anchored) at `$0.025` per 8-chapter rebuild (`$0.00086` per
  incremental chapter, 57x cheaper than `foundry-gpt-5.5`) and 18/24
  whole-manuscript with 0 false alarms in 10.1 s per book (`$0.0026` per book).
* `foundry-gpt-5.5` closes the local `Open questions` pause-agent recall gap,
  hitting 40/40 planted issues (8/8 `open-questions`) with 0 coherent and 0
  technical nonfiction false alarms in 2.99 s median (`$0.0132` per fiction
  pause), compared with 36/40 (4/8 `open-questions`) in 7.55 s on local
  `gemma4:31b-mlx`. `foundry-gpt-6-luna` reached 35/40 (6/8 `open-questions`)
  with 0 false alarms at `$0.00025` per pause (53x cheaper).
* Local models already hold their own on everyday short-context tasks. On
  standard scene and chapter conversation, `gemma4:31b-mlx` led deterministic
  pass rate (28/30, 98.9% quote grounding, 4.49 judge mean, 2.32 s scene TTFT)
  at `$0` per call; on timeline extraction, every cloud model and
  `gemma4:31b-mlx` hit 28/28 with 0 false alarms, while ADR 0010's
  chapter-settled reviewer `muse-glimmer:30b-mlx` hit 27/28 with 100%
  anchoring and 0 false alarms.
* `foundry-gpt-6-luna` is the clear quality-per-dollar leader across all tasks,
  costing `$0.19`/month for a steady all-cloud writer or `$0.11`/month for a
  hybrid cloud-fallback writer (versus `$10.35`/month and `$5.84`/month on
  frontier `foundry-gpt-5.5`).
* The maintainer waived story 0043's offline blind-score criterion on
  2026-12-10 in favor of in-app local-vs-cloud blind A/B trials on writers'
  own prose ([backlog 78](../docs/backlog/0078-cloud-ab-trials-and-service-evals.md)).
  Because backlog 78 depends on backlog 77, backlog 76, and ADR 0017,
  ADR 0017 decided on cloud fallback using deterministic metrics and
  LLM judges without human blind scores.

## Deployments, pricing, and spending controls

All six cloud deployments come directly from
[proxy/infra/deployments.json](../proxy/infra/deployments.json) and
[proxy/config.yaml](../proxy/config.yaml) in `eastus2`, covering inexpensive
and frontier tiers across OpenAI and DeepSeek. Published retail prices were
verified on `2026-12-04` against the Azure Retail Prices API and are recorded
in every committed cloud summary under `pricing`.

| Alias                         | Provider | Tier        | Model                 | Version    | SKU              | Input / 1M | Output / 1M | Selection rationale                                                                |
|-------------------------------|----------|-------------|-----------------------|------------|------------------|------------|-------------|------------------------------------------------------------------------------------|
| `foundry-gpt-6-luna`          | OpenAI   | Inexpensive | `gpt-6-luna`          | 2026-09-22 | DataZoneStandard | `$0.11`    | `$0.55`     | Lowest-cost US-boundary OpenAI tier testing high quality per dollar                |
| `foundry-gpt-5.4-nano`        | OpenAI   | Inexpensive | `gpt-5.4-nano`        | 2026-03-17 | DataZoneStandard | `$0.22`    | `$1.375`    | Fast, low-latency US-boundary OpenAI baseline verified in ADR 0016's prototype     |
| `foundry-deepseek-v4.1-flash` | DeepSeek | Inexpensive | `DeepSeek-V4.1-Flash` | 2026-09-10 | GlobalStandard   | `$0.375`   | `$1.50`     | Fast second-provider inexpensive tier testing latency and restraint                |
| `foundry-deepseek-v3.2`       | DeepSeek | Inexpensive | `DeepSeek-V3.2`       | 1          | GlobalStandard   | `$0.62`    | `$1.85`     | Proven second-provider `/openai/v1` baseline (uses DZ meter as conservative bound) |
| `foundry-deepseek-v4-pro`     | DeepSeek | Frontier    | `DeepSeek-V4-Pro`     | 2026-04-23 | DataZoneStandard | `$1.925`   | `$3.828`    | US-boundary frontier ceiling from a second model provider                          |
| `foundry-gpt-5.5`             | OpenAI   | Frontier    | `gpt-5.5`             | 2026-04-24 | DataZoneStandard | `$5.50`    | `$33.00`    | US-boundary OpenAI frontier ceiling for pair writing, pause agents, and continuity |

Anthropic Claude deployments remain deferred as documented in
[proxy/README.md](../proxy/README.md#data-terms-and-anthropic-claude-deferral)
so all cloud evaluations stay strictly on Foundry's `/openai/v1` endpoint with
keyless Entra ID authentication; OpenAI and DeepSeek provide two distinct model
providers across both tiers.

The host proxy enforced its default spending caps (`WRITER_PROXY_MAX_RUN_USD=5.00`
and `WRITER_PROXY_MAX_PERIOD_USD=700.00`) throughout the sweep, logging
zero-prose metadata to `.local/proxy/usage.jsonl`. Because `foundry-gpt-5.5`'s
full 10-case continuity sweep costs `$6.08` across whole, chained, and
incremental modes, it ran in two 5-case batches (`$3.10` and `$2.99`) to stay
under the `$5.00` per-run guard. Total recorded cloud spend across all 31 cloud
runs (570 cases) was `$11.5530`:

* `foundry-gpt-6-luna`: `$0.1390` across 5 runs (95 cases)
* `foundry-gpt-5.4-nano`: `$0.3836` across 5 runs (95 cases)
* `foundry-deepseek-v4.1-flash`: `$0.4632` across 5 runs (95 cases)
* `foundry-deepseek-v3.2`: `$0.6315` across 5 runs (95 cases)
* `foundry-deepseek-v4-pro`: `$1.8018` across 5 runs (95 cases)
* `foundry-gpt-5.5`: `$8.1338` across 6 runs (95 cases)

## Data terms by deployment

These terms come from each deployment's Foundry SKU in
[proxy/config.yaml](../proxy/config.yaml) and
[proxy/README.md](../proxy/README.md#data-terms-and-anthropic-claude-deferral)
for [ADR 0017](../docs/adrs/0017-cloud-model-fallback.md):

| Alias                         | Provider | Region  | SKU              | Data boundary      | Retention and training terms                                                                                                         |
|-------------------------------|----------|---------|------------------|--------------------|--------------------------------------------------------------------------------------------------------------------------------------|
| `foundry-gpt-6-luna`          | OpenAI   | eastus2 | DataZoneStandard | US Azure data zone | Microsoft Azure AI Foundry data privacy terms; customer prompts and completions are not used to train foundation models              |
| `foundry-gpt-5.4-nano`        | OpenAI   | eastus2 | DataZoneStandard | US Azure data zone | Microsoft Azure AI Foundry data privacy terms; customer prompts and completions are not used to train foundation models              |
| `foundry-gpt-5.5`             | OpenAI   | eastus2 | DataZoneStandard | US Azure data zone | Microsoft Azure AI Foundry data privacy terms; customer prompts and completions are not used to train foundation models              |
| `foundry-deepseek-v4-pro`     | DeepSeek | eastus2 | DataZoneStandard | US Azure data zone | Hosted on Azure AI Foundry infrastructure under Microsoft Azure privacy terms; prompts are not shared with DeepSeek or used to train |
| `foundry-deepseek-v4.1-flash` | DeepSeek | eastus2 | GlobalStandard   | Any Azure region   | Hosted on Azure AI Foundry infrastructure under Microsoft Azure privacy terms; prompts are not shared with DeepSeek or used to train |
| `foundry-deepseek-v3.2`       | DeepSeek | eastus2 | GlobalStandard   | Any Azure region   | Hosted on Azure AI Foundry infrastructure under Microsoft Azure privacy terms; prompts are not shared with DeepSeek or used to train |

Before any writer text leaves the machine,
[ADR 0017](../docs/adrs/0017-cloud-model-fallback.md) records how Writer
handles two operational details against the production Azure subscription:

* Whether Azure AI Foundry's default 30-day abuse-monitoring log retention
  applies to the chosen deployments, or whether Modified Content Filtering
  (zero-retention abuse monitoring opt-out) is approved on the subscription.
* Whether Writer restricts cloud fallback to `DataZoneStandard` deployments
  (excluding `GlobalStandard` cross-region routing) or surfaces the SKU data
  boundary explicitly in the writer's consent prompt.

## Prompts and evaluation scope

Every cloud and local model ran unmodified on the exact same prompts against
the post-backlog-67/68/69 synthetic corpus (digest `63605de0a607`), keeping
all cloud-versus-local comparisons apples-to-apples. Five prompts are
byte-identical to the templates shipped in `service/prompts/`
(`conversation-grounded`, `pause-combined-focused`, `story-notes-focused`,
`timeline-focused`, and `continuity-focused`); general review uses the
harness-only [review.txt](./prompts/review.txt) prompt, and the intermediate
timeline step inside the continuity chain used the harness default
[timeline.txt](./prompts/timeline.txt) rather than the shipped
[timeline-focused.txt](./prompts/timeline-focused.txt) used on the standalone
timeline task.

| Task         | Prompt(s)                                                                                                                                                        | Prompt source                                               | Prompt digest(s)                               | Cases | Local baseline(s)                        |
|--------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------|-------------------------------------------------------------|------------------------------------------------|-------|------------------------------------------|
| Conversation | [conversation-grounded.txt](./prompts/conversation-grounded.txt)                                                                                                 | Shipped (`service/prompts/`)                                | `c0a3c0b9f874`                                 | 30    | `gemma4-31b-mlx`                         |
| Review       | [review.txt](./prompts/review.txt)                                                                                                                               | Harness (`evals/prompts/`)                                  | `1edf7c91d081`                                 | 9     | `gemma4-31b-mlx`, `muse-glimmer-30b-mlx` |
| Pause agents | [pause-combined-focused.txt](./prompts/pause-combined-focused.txt)                                                                                               | Shipped (`service/prompts/`)                                | `f0900ff22d82`                                 | 40    | `gemma4-31b-mlx`                         |
| Timeline     | [timeline-focused.txt](./prompts/timeline-focused.txt)                                                                                                           | Shipped (`service/prompts/`)                                | `f01d24ddbffe`                                 | 6     | `gemma4-31b-mlx`, `muse-glimmer-30b-mlx` |
| Continuity   | [story-notes-focused.txt](./prompts/story-notes-focused.txt), [continuity-focused.txt](./prompts/continuity-focused.txt), [timeline.txt](./prompts/timeline.txt) | Shipped (`story-notes`, `continuity`); harness (`timeline`) | `a7c6944a9f95`, `ff05b68c6d2a`, `5be018836624` | 10    | `muse-glimmer-30b-mlx`                   |

All 38 result summaries (31 cloud runs and 7 local baselines) are committed
under [results/](./results/) (`2026-12-09-*` plus the `2026-12-10` local
`muse-glimmer-30b-mlx` timeline baseline), carrying per-item token counts,
latencies, scores, and pricing metadata, while raw outputs remain in ignored
`.local/evals/raw/`.

## Conversation quality, latency, and price per length

Across all 30 conversation cases (20 regression, 10 capability; 24 scene, 3
chapter, 3 manuscript), including 6 boundary cases (`restraint`,
`missing-fact`, and `advice-only`), latency includes network round-trip and
proxy overhead:

| Config                        | Tier        | Pass  | Quotes grounded | Med TTFT s | Manuscript TTFT s | Med total s | Judge all | Judge reg | Judge cap | Total cost |
|-------------------------------|-------------|-------|-----------------|------------|-------------------|-------------|-----------|-----------|-----------|------------|
| `foundry-gpt-6-luna`          | Inexpensive | 27/30 | 99.3% (151/152) | 3.27       | 5.80              | 8.11        | 4.54      | 4.65      | 4.33      | `$0.0184`  |
| `foundry-gpt-5.4-nano`        | Inexpensive | 13/30 | 93.4% (411/440) | 0.67       | 0.71              | 5.16        | 4.51      | 4.58      | 4.37      | `$0.0461`  |
| `foundry-deepseek-v4.1-flash` | Inexpensive | 25/30 | 98.9% (265/268) | 0.49       | 0.95              | 1.84        | 4.43      | 4.48      | 4.33      | `$0.0534`  |
| `foundry-deepseek-v3.2`       | Inexpensive | 9/30  | 79.5% (171/215) | 0.70       | 2.96              | 3.00        | 4.38      | 4.48      | 4.17      | `$0.0736`  |
| `foundry-deepseek-v4-pro`     | Frontier    | 22/30 | 93.1% (148/159) | 0.89       | 1.71              | 3.32        | 4.47      | 4.60      | 4.20      | `$0.2117`  |
| `foundry-gpt-5.5`             | Frontier    | 27/30 | 99.5% (382/384) | 0.89       | 2.24              | 7.37        | 4.59      | 4.60      | 4.57      | `$1.0282`  |
| `gemma4-31b-mlx`              | Local       | 28/30 | 98.9% (174/176) | 2.46       | 93.86             | 13.55       | 4.49      | 4.60      | 4.27      | `$0.0000`  |

Per-document-length tokens, latency, and price per conversation reply:

| Length (cases) | Config                        | Avg in tok | Avg out tok | Med TTFT s | Max TTFT s | Med total s | Price / reply |
|----------------|-------------------------------|------------|-------------|------------|------------|-------------|---------------|
| Scene (24)     | `foundry-gpt-6-luna`          | 1,009      | 435         | 3.16       | 16.16      | 7.29        | `$0.00036`    |
| Scene (24)     | `foundry-gpt-5.4-nano`        | 1,009      | 631         | 0.67       | 3.45       | 4.93        | `$0.00109`    |
| Scene (24)     | `foundry-deepseek-v4.1-flash` | 1,012      | 433         | 0.48       | 0.92       | 1.78        | `$0.00103`    |
| Scene (24)     | `foundry-deepseek-v3.2`       | 1,011      | 310         | 0.69       | 10.61      | 2.84        | `$0.00120`    |
| Scene (24)     | `foundry-deepseek-v4-pro`     | 1,011      | 333         | 0.88       | 1.50       | 3.21        | `$0.00322`    |
| Scene (24)     | `foundry-gpt-5.5`             | 1,009      | 501         | 0.81       | 11.10      | 6.97        | `$0.02208`    |
| Scene (24)     | `gemma4-31b-mlx`              | 1,051      | 192         | 2.32       | 6.75       | 12.91       | `$0.00000`    |
| Chapter (3)    | `foundry-gpt-6-luna`          | 1,604      | 432         | 3.34       | 4.19       | 9.08        | `$0.00044`    |
| Chapter (3)    | `foundry-gpt-5.4-nano`        | 1,604      | 651         | 0.53       | 0.66       | 4.74        | `$0.00115`    |
| Chapter (3)    | `foundry-deepseek-v4.1-flash` | 1,612      | 426         | 0.52       | 0.64       | 1.90        | `$0.00124`    |
| Chapter (3)    | `foundry-deepseek-v3.2`       | 1,611      | 382         | 0.51       | 0.90       | 3.09        | `$0.00171`    |
| Chapter (3)    | `foundry-deepseek-v4-pro`     | 1,611      | 373         | 0.87       | 1.24       | 3.48        | `$0.00453`    |
| Chapter (3)    | `foundry-gpt-5.5`             | 1,604      | 512         | 0.92       | 1.08       | 7.43        | `$0.02357`    |
| Chapter (3)    | `gemma4-31b-mlx`              | 1,662      | 218         | 3.98       | 4.01       | 12.27       | `$0.00000`    |
| Manuscript (3) | `foundry-gpt-6-luna`          | 19,677     | 699         | 5.80       | 6.59       | 12.48       | `$0.00284`    |
| Manuscript (3) | `foundry-gpt-5.4-nano`        | 19,677     | 861         | 0.71       | 1.32       | 6.80        | `$0.00551`    |
| Manuscript (3) | `foundry-deepseek-v4.1-flash` | 19,900     | 567         | 0.95       | 1.21       | 2.47        | `$0.00831`    |
| Manuscript (3) | `foundry-deepseek-v3.2`       | 19,899     | 471         | 2.96       | 3.04       | 5.98        | `$0.01321`    |
| Manuscript (3) | `foundry-deepseek-v4-pro`     | 19,899     | 514         | 1.71       | 2.14       | 5.79        | `$0.04027`    |
| Manuscript (3) | `foundry-gpt-5.5`             | 19,677     | 1,039       | 2.24       | 2.77       | 13.57       | `$0.14250`    |
| Manuscript (3) | `gemma4-31b-mlx`              | 20,150     | 474         | 93.86      | 141.43     | 138.51      | `$0.00000`    |

Notes on conversation behavior:

* Local `gemma4-31b-mlx` stays competitive on scene and chapter turns (28/30
  deterministic pass, 4.60 regression judge mean), where its 2.32 s scene TTFT
  feels interactive and its concise replies (192 output tokens vs. 310 to 631
  on cloud models) stay inside the `advice-only` word budget.
* On 20,000-token manuscript turns, cloud models eliminate the 94 to 141 s
  local prefill stall: `foundry-gpt-5.4-nano` starts in 0.71 s (`$0.0055`),
  `foundry-deepseek-v4.1-flash` finishes the entire reply in 2.47 s
  (`$0.0083`), and `foundry-gpt-6-luna` replies in 5.80 s TTFT for `$0.0028`.
* On capability conversation cases (harder craft and multi-scene questions),
  `foundry-gpt-5.5` leads judge quality (4.57 vs. 4.27 local and 4.33 on
  `foundry-gpt-6-luna` and `foundry-deepseek-v4.1-flash`), at `$0.0419` average
  per capability reply (56x the average reply cost of `foundry-gpt-6-luna`).
* Both `foundry-gpt-5.4-nano` (16 ungrounded-quote failures) and
  `foundry-deepseek-v3.2` (21 ungrounded-quote failures, 79.5% grounding)
  paraphrased quoted prose frequently under the shared prompt. All other cloud
  models (`foundry-gpt-6-luna`, `foundry-gpt-5.5`,
  `foundry-deepseek-v4.1-flash`) achieved 98.9% to 99.5% verbatim quote
  grounding; their few deterministic failures were exceeding the 220-word
  `advice-only` ceiling (which a cloud-tuned length rule would resolve).

## General review quality, latency, and price per length

Across the 9 general review cases (5 scene, 3 chapter, 1 25,000-token
manuscript `review-saltworks`; 13 planted issues total), scored by
`judge-gpt-oss-120b`:

| Config                        | Tier        | Valid | Anchored % | Planted | False alarms | Med TTFT s | Manuscript s | Usefulness | Grounding | Restraint | Coverage | Judge mean | Total cost |
|-------------------------------|-------------|-------|------------|---------|--------------|------------|--------------|------------|-----------|-----------|----------|------------|------------|
| `foundry-gpt-6-luna`          | Inexpensive | 9/9   | 96.7%      | 9/13    | 0            | 0.93       | 10.18        | 5.00       | 5.00      | 4.62      | 4.44     | 4.78       | `$0.0053`  |
| `foundry-gpt-5.4-nano`        | Inexpensive | 9/9   | 97.3%      | 7/13    | 15           | 0.38       | 15.90        | 4.89       | 5.00      | 3.56      | 4.89     | 4.58       | `$0.0204`  |
| `foundry-deepseek-v4.1-flash` | Inexpensive | 9/9   | 94.7%      | 12/13   | 4            | 0.67       | 4.12         | 4.67       | 4.88      | 4.62      | 4.33     | 4.64       | `$0.0199`  |
| `foundry-deepseek-v3.2`       | Inexpensive | 9/9   | 89.5%      | 8/13    | 4            | 0.65       | 8.51         | 4.78       | 5.00      | 3.78      | 4.33     | 4.47       | `$0.0281`  |
| `foundry-deepseek-v4-pro`     | Frontier    | 9/9   | 100.0%     | 10/13   | 1            | 0.98       | 2.17         | 4.56       | 4.33      | 3.50      | 4.56     | 4.22       | `$0.0774`  |
| `foundry-gpt-5.5`             | Frontier    | 9/9   | 100.0%     | 9/13    | 5            | 3.52       | 12.76        | 5.00       | 5.00      | 4.22      | 3.44     | 4.42       | `$0.3501`  |
| `gemma4-31b-mlx`              | Local       | 9/9   | 100.0%     | 10/13   | 0            | 4.29       | 196.29       | 5.00       | 4.33      | 4.50      | 4.67     | 4.69       | `$0.0000`  |
| `muse-glimmer-30b-mlx`        | Local       | 9/9   | 93.8%      | 9/13    | 3            | 17.10      | 196.07       | 5.00       | 4.25      | 4.25      | 4.67     | 4.58       | `$0.0000`  |

Per-document-length tokens, latency, and price per general review:

| Length (cases) | Config                        | Avg in tok | Avg out tok | Med TTFT s | Med total s | Price / review |
|----------------|-------------------------------|------------|-------------|------------|-------------|----------------|
| Scene (5)      | `foundry-gpt-6-luna`          | 938        | 113         | 0.79       | 1.18        | `$0.00014`     |
| Scene (5)      | `foundry-gpt-5.4-nano`        | 938        | 969         | 0.36       | 7.88        | `$0.00154`     |
| Scene (5)      | `foundry-deepseek-v4.1-flash` | 966        | 319         | 0.77       | 1.68        | `$0.00084`     |
| Scene (5)      | `foundry-deepseek-v3.2`       | 943        | 151         | 0.44       | 0.97        | `$0.00086`     |
| Scene (5)      | `foundry-deepseek-v4-pro`     | 963        | 206         | 0.98       | 2.60        | `$0.00264`     |
| Scene (5)      | `foundry-gpt-5.5`             | 938        | 336         | 2.29       | 4.05        | `$0.01624`     |
| Scene (5)      | `gemma4-31b-mlx`              | 975        | 89          | 3.10       | 4.52        | `$0.00000`     |
| Scene (5)      | `muse-glimmer-30b-mlx`        | 963        | 480         | 16.14      | 30.41       | `$0.00000`     |
| Chapter (3)    | `foundry-gpt-6-luna`          | 1,444      | 288         | 2.02       | 5.11        | `$0.00034`     |
| Chapter (3)    | `foundry-gpt-5.4-nano`        | 1,444      | 900         | 0.45       | 6.98        | `$0.00156`     |
| Chapter (3)    | `foundry-deepseek-v4.1-flash` | 1,481      | 630         | 0.54       | 2.08        | `$0.00150`     |
| Chapter (3)    | `foundry-deepseek-v3.2`       | 1,458      | 661         | 0.71       | 4.09        | `$0.00213`     |
| Chapter (3)    | `foundry-deepseek-v4-pro`     | 1,478      | 621         | 0.94       | 4.21        | `$0.00522`     |
| Chapter (3)    | `foundry-gpt-5.5`             | 1,444      | 665         | 6.97       | 10.60       | `$0.02988`     |
| Chapter (3)    | `gemma4-31b-mlx`              | 1,493      | 376         | 5.05       | 20.22       | `$0.00000`     |
| Chapter (3)    | `muse-glimmer-30b-mlx`        | 1,479      | 750         | 19.29      | 36.89       | `$0.00000`     |
| Manuscript (1) | `foundry-gpt-6-luna`          | 24,790     | 904         | 0.77       | 10.18       | `$0.00360`     |
| Manuscript (1) | `foundry-gpt-5.4-nano`        | 24,790     | 1,908       | 3.26       | 15.90       | `$0.00808`     |
| Manuscript (1) | `foundry-deepseek-v4.1-flash` | 25,183     | 1,168       | 0.98       | 4.12        | `$0.01120`     |
| Manuscript (1) | `foundry-deepseek-v3.2`       | 25,160     | 954         | 3.63       | 8.51        | `$0.01736`     |
| Manuscript (1) | `foundry-deepseek-v4-pro`     | 25,180     | 9           | 2.15       | 2.17        | `$0.04851`     |
| Manuscript (1) | `foundry-gpt-5.5`             | 24,790     | 1,301       | 3.75       | 12.76       | `$0.17928`     |
| Manuscript (1) | `gemma4-31b-mlx`              | 25,731     | 916         | 145.84     | 196.29      | `$0.00000`     |
| Manuscript (1) | `muse-glimmer-30b-mlx`        | 25,123     | 1,795       | 167.37     | 196.07      | `$0.00000`     |

On `review-saltworks` (25,000-token manuscript), `foundry-gpt-6-luna` (10.18 s,
`$0.0036`), `foundry-deepseek-v4.1-flash` (4.12 s, `$0.0112`),
`foundry-gpt-5.5` (12.76 s, `$0.1793`), and both local models caught the
planted `mill-status` issue, while `foundry-deepseek-v4-pro` emitted an empty
findings array (9 output tokens, 0 findings), `foundry-gpt-5.4-nano` raised 15
false alarms across the suite, and `foundry-deepseek-v4.1-flash` led raw
planted recall (12/13) with 4 false alarms.

## Pause-triggered background agents and timeline

All five pause-triggered background agents (`Weak prose`, `Clarity`,
`Open questions`, `Point of view and tense`, and `Repetition`) ran on the
shipped single-pass combined prompt `pause-combined-focused` (`f0900ff22d82`)
across 40 cases (20 planted fiction scenes = 40 planted issues, 10 coherent
fiction controls, and 10 technical nonfiction controls):

| Config                        | Tier        | Valid | Anchored % | Planted | Open-questions | Coherent FA | Tech NF FA | Fiction med s | Avg fiction tok (in / out) | Price / fiction pause | 40-case total |
|-------------------------------|-------------|-------|------------|---------|----------------|-------------|------------|---------------|----------------------------|-----------------------|---------------|
| `foundry-gpt-6-luna`          | Inexpensive | 40/40 | 95.2%      | 35/40   | 6/8            | 0           | 0          | 3.74          | 1,295 / 252                | `$0.00025`            | `$0.0082`     |
| `foundry-gpt-5.4-nano`        | Inexpensive | 40/40 | 100.0%     | 24/40   | 6/8            | 5           | 4          | 4.02          | 1,295 / 511                | `$0.00092`            | `$0.0297`     |
| `foundry-deepseek-v4.1-flash` | Inexpensive | 38/40 | 100.0%     | 34/40   | 7/8            | 2           | 0          | 1.08          | 1,326 / 248                | `$0.00087`            | `$0.0319`     |
| `foundry-deepseek-v3.2`       | Inexpensive | 40/40 | 97.5%      | 30/40   | 6/8            | 5           | 0          | 2.00          | 1,303 / 307                | `$0.00138`            | `$0.0506`     |
| `foundry-deepseek-v4-pro`     | Frontier    | 40/40 | 100.0%     | 34/40   | 7/8            | 2           | 0          | 2.08          | 1,323 / 276                | `$0.00360`            | `$0.1374`     |
| `foundry-gpt-5.5`             | Frontier    | 40/40 | 100.0%     | 40/40   | 8/8            | 0           | 0          | 2.99          | 1,295 / 229                | `$0.01318`            | `$0.4342`     |
| `gemma4-31b-mlx`              | Local       | 40/40 | 100.0%     | 36/40   | 4/8            | 0           | 0          | 7.55          | 1,321 / 142                | `$0.00000`            | `$0.0000`     |

* `foundry-gpt-5.5` achieved a perfect 40/40 planted recall with 0 false alarms
  and 100% anchoring in 2.99 s, closing `gemma4-31b-mlx`'s `Open questions`
  weakness (8/8 vs. 4/8).
* `foundry-gpt-6-luna` matched local zero false alarms (0 coherent, 0 technical
  nonfiction), lifted `Open questions` to 6/8, and ran twice as fast as local
  (3.74 s vs. 7.55 s) for `$0.00025` per pause, with two slightly unanchored
  quotes (95.2% anchored).
* `foundry-deepseek-v4.1-flash` was fastest (1.08 s median) and reached 7/8 on
  `Open questions`, but failed JSON parsing on 2 of 40 cases (38/40 valid) and
  raised 2 coherent false alarms. `foundry-gpt-5.4-nano` broke technical
  nonfiction silence (4 technical nonfiction false alarms plus 5 coherent false
  alarms) and missed 16 of 40 planted issues.

On the 6-case timeline extraction suite (`timeline-focused`, `f01d24ddbffe`,
28 expected events), every cloud model and `gemma4-31b-mlx` reached 28/28
with 0 false alarms, while ADR 0010's chapter-settled reviewer
`muse-glimmer-30b-mlx` reached 27/28 (missing one event on
`timeline-harvest-orchard`) with 100.0% anchoring and 0 false alarms:

| Config                        | Valid | Anchored % | Matched | False alarms | Med s | 6-case total s | 6-case cost |
|-------------------------------|-------|------------|---------|--------------|-------|----------------|-------------|
| `foundry-gpt-6-luna`          | 6/6   | 100.0%     | 28/28   | 0            | 20.64 | 100.2          | `$0.0041`   |
| `foundry-gpt-5.4-nano`        | 6/6   | 100.0%     | 28/28   | 0            | 6.34  | 30.3           | `$0.0068`   |
| `foundry-deepseek-v4.1-flash` | 6/6   | 100.0%     | 28/28   | 0            | 4.49  | 23.1           | `$0.0098`   |
| `foundry-deepseek-v3.2`       | 6/6   | 98.0%      | 28/28   | 0            | 5.11  | 22.5           | `$0.0120`   |
| `foundry-deepseek-v4-pro`     | 6/6   | 100.0%     | 28/28   | 0            | 6.12  | 27.0           | `$0.0302`   |
| `foundry-gpt-5.5`             | 6/6   | 100.0%     | 28/28   | 0            | 11.12 | 50.9           | `$0.2390`   |
| `gemma4-31b-mlx`              | 6/6   | 100.0%     | 28/28   | 0            | 25.41 | 121.0          | `$0.0000`   |
| `muse-glimmer-30b-mlx`        | 6/6   | 100.0%     | 27/28   | 0            | 23.84 | 137.8          | `$0.0000`   |

## Continuity checking: closing the disconnect gap

Continuity ran across 10 cases: two 4-chapter planted manuscripts
(`continuity-bellfoundry` and `continuity-observatory`, 6 disconnects each),
two 8-chapter 12,000-word capability manuscripts (`continuity-ashwick-chronicle`
and `continuity-verdigris-ledger`, ~17,100 input tokens and 6 disconnects
each; 24 planted disconnects total, 4 within-chapter and 20 cross-chapter),
plus 4 coherent 4-chapter fiction controls and 2 technical nonfiction controls.
`foundry-gpt-5.5` ran in two 5-case batches (`a4c4` and `f76d`) under the
`$5.00` per-run proxy cap; its combined 10-case totals appear below.

| Config                        | Mode  | Disconnects | Within-ch | Cross-ch | 8-ch books | False alarms | Anchored % | 10-case s | 8-ch avg s | Tokens  | 10-case cost | 8-ch book cost | Inc ch s / cost      |
|-------------------------------|-------|-------------|-----------|----------|------------|--------------|------------|-----------|------------|---------|--------------|----------------|----------------------|
| `foundry-gpt-6-luna`          | whole | 18/24       | 4/4       | 14/20    | 7/12       | 0            | 100.0%     | 68.3      | 10.1       | 56,405  | `$0.0092`    | `$0.0026`      | n/a                  |
| `foundry-gpt-6-luna`          | chain | 21/24       | 4/4       | 17/20    | 10/12      | 2            | 100.0%     | 859.6     | 199.4      | 474,543 | `$0.0869`    | `$0.0254`      | 11.1 s / `$0.00086`  |
| `foundry-gpt-5.4-nano`        | whole | 4/24        | 0/4       | 4/20     | 1/12       | 2            | 97.1%      | 90.4      | 12.2       | 62,732  | `$0.0271`    | `$0.0059`      | n/a                  |
| `foundry-gpt-5.4-nano`        | chain | 15/24       | 3/4       | 12/20    | 6/12       | 4            | 86.0%      | 645.0     | 159.8      | 621,232 | `$0.2305`    | `$0.0696`      | 10.4 s / `$0.00287`  |
| `foundry-deepseek-v4.1-flash` | whole | 21/24       | 4/4       | 17/20    | 10/12      | 8            | 100.0%     | 26.3      | 3.8        | 60,106  | `$0.0317`    | `$0.0083`      | n/a                  |
| `foundry-deepseek-v4.1-flash` | chain | 22/24       | 3/4       | 19/20    | 11/12      | 37           | 98.4%      | 254.2     | 56.2       | 516,702 | `$0.2786`    | `$0.0809`      | 3.8 s / `$0.00475`   |
| `foundry-deepseek-v3.2`       | whole | 10/24       | 2/4       | 8/20     | 3/12       | 8            | 98.8%      | 47.4      | 7.7        | 58,591  | `$0.0447`    | `$0.0125`      | n/a                  |
| `foundry-deepseek-v3.2`       | chain | 15/24       | 1/4       | 14/20    | 6/12       | 18           | 94.7%      | 438.6     | 109.8      | 471,858 | `$0.3707`    | `$0.1098`      | 8.1 s / `$0.00647`   |
| `foundry-deepseek-v4-pro`     | whole | 18/24       | 4/4       | 14/20    | 6/12       | 4            | 100.0%     | 63.1      | 8.3        | 58,336  | `$0.1244`    | `$0.0376`      | n/a                  |
| `foundry-deepseek-v4-pro`     | chain | 17/24       | 3/4       | 14/20    | 7/12       | 9            | 95.5%      | 426.3     | 96.1       | 492,336 | `$1.0761`    | `$0.3279`      | 9.0 s / `$0.01807`   |
| `foundry-gpt-5.5`             | whole | 20/24       | 4/4       | 16/20    | 8/12       | 2            | 100.0%     | 92.6      | 13.4       | 60,012  | `$0.5715`    | `$0.1368`      | n/a                  |
| `foundry-gpt-5.5`             | chain | 22/24       | 4/4       | 18/20    | 10/12      | 2            | 100.0%     | 685.0     | 166.6      | 535,606 | `$5.0913`    | `$1.4576`      | 12.2 s / `$0.05244`  |
| `muse-glimmer-30b-mlx`        | whole | 13/24       | 1/4       | 12/20    | 5/12       | 4            | 97.0%      | 835.7     | 141.9      | 63,278  | `$0.0000`    | `$0.0000`      | n/a                  |
| `muse-glimmer-30b-mlx`        | chain | 15/24       | 3/4       | 12/20    | 5/12       | 5            | 98.5%      | 7,738.3   | 1,869.5    | 509,134 | `$0.0000`    | `$0.0000`      | 154.9 s / `$0.00000` |

This task shows the widest gap between local and cloud models:

* On the two 8-chapter 12,000-word manuscripts, local `muse-glimmer-30b-mlx`
  caught only 5/12 planted disconnects even with story-notes chaining, while
  spending 31 minutes per book (1,869.5 s average; 7,738.3 s and 126.25 Wh
  across all 10 cases, or 1.75x a 72 Wh laptop battery) and 154.9 s per
  incremental chapter update.
* `foundry-gpt-6-luna` doubled 8-chapter recall to 10/12 chained (21/24
  overall, 2 false alarms, 100% anchored) at `$0.0254` per 8-chapter rebuild
  and `$0.00086` per 11.1 s incremental chapter update. Even in single-pass
  whole-manuscript mode, it caught 18/24 (7/12 on 8-chapter books) with 0 false
  alarms in 10.1 s per 8-chapter book (3.96 s TTFT) for `$0.0026` per book.
* `foundry-gpt-5.5` reached 22/24 chained (10/12 on 8-chapter books, 2 false
  alarms, 100% anchored) at `$1.4576` per 8-chapter rebuild (57x the price of
  `foundry-gpt-6-luna`), and 20/24 whole-manuscript in 13.4 s per 8-chapter
  book (5.71 s TTFT) for `$0.1368`.
* `foundry-deepseek-v4.1-flash` was fastest and highest raw recall in
  whole-manuscript mode (21/24, 10/12 on 8-chapter books, 3.8 s per 8-chapter
  book, 0.94 s TTFT, `$0.0083`/book), and 22/24 chained, but emitted 8 whole
  and 37 chained false alarms on coherent controls.
* Incremental single-chapter updates consistently cut chained rebuild tokens to
  14% across every model (and cut time to 10% to 17%), keeping per-chapter
  continuity updates under a tenth of a cent on `foundry-gpt-6-luna` and about
  5 cents on `foundry-gpt-5.5`.

## Monthly writer price estimates

Because [ADR 0012](../docs/adrs/0012-pair-writing-experience.md) and
[ADR 0011](../docs/adrs/0011-background-agents-ux.md) gate review on writing
pauses and settled chapters rather than a fixed timer, monthly cost depends on
a writer's cadence. The table below projects one writer's monthly cost over 20
writing days from the measured average cost per call on each model:

* Light all-cloud: 40 scene/chapter chats, 5 manuscript chats, 40 pause
  reviews, and 4 incremental chapter continuity updates per month.
* Steady all-cloud (ADR 0011 cadence): 150 scene/chapter chats, 15 manuscript
  chats, 200 pause reviews (10/day), 15 incremental chapter continuity updates,
  and 1 full 8-chapter rebuild per month.
* Heavy all-cloud: 400 scene/chapter chats, 40 manuscript chats, 600 pause
  reviews (30/day), 40 incremental chapter continuity updates, and 4 full
  8-chapter rebuilds per month.
* Hybrid fallback only (local Ollama for regular chat and pauses; cloud only
  where local lags): 15 manuscript chats, 15 incremental chapter continuity
  updates, and 2 full 8-chapter rebuilds per month.

| Config                        | Tier        | Scene/ch chat | Manuscript chat | Fiction pause | Inc chapter | 8-ch rebuild | Light / mo | Steady / mo | Heavy / mo | Hybrid / mo |
|-------------------------------|-------------|---------------|-----------------|---------------|-------------|--------------|------------|-------------|------------|-------------|
| `foundry-gpt-6-luna`          | Inexpensive | `$0.00036`    | `$0.00284`      | `$0.00025`    | `$0.00086`  | `$0.0254`    | `$0.04`    | `$0.19`     | `$0.55`    | `$0.11`     |
| `foundry-gpt-5.4-nano`        | Inexpensive | `$0.00110`    | `$0.00551`      | `$0.00092`    | `$0.00287`  | `$0.0696`    | `$0.12`    | `$0.54`     | `$1.60`    | `$0.26`     |
| `foundry-deepseek-v4.1-flash` | Inexpensive | `$0.00105`    | `$0.00831`      | `$0.00087`    | `$0.00475`  | `$0.0809`    | `$0.14`    | `$0.61`     | `$1.79`    | `$0.36`     |
| `foundry-deepseek-v3.2`       | Inexpensive | `$0.00126`    | `$0.01321`      | `$0.00138`    | `$0.00647`  | `$0.1098`    | `$0.20`    | `$0.87`     | `$2.55`    | `$0.51`     |
| `foundry-deepseek-v4-pro`     | Frontier    | `$0.00337`    | `$0.04027`      | `$0.00360`    | `$0.01807`  | `$0.3279`    | `$0.55`    | `$2.43`     | `$7.15`    | `$1.53`     |
| `foundry-gpt-5.5`             | Frontier    | `$0.02225`    | `$0.14250`      | `$0.01318`    | `$0.05244`  | `$1.4576`    | `$2.34`    | `$10.35`    | `$30.43`   | `$5.84`     |

Replacing both the 15 incremental updates and the 2 chained 8-chapter
rebuilds with 15 single-pass whole-manuscript checks lowers the Hybrid
profile to `$0.08`/month on `foundry-gpt-6-luna` and `$4.19`/month on
`foundry-gpt-5.5` (or `$0.06`/month and `$3.20`/month when replacing only
the 2 full rebuilds while keeping the 15 incremental updates), trading 2 to
3 disconnects of recall for ~10x faster runtime.

## Out-of-candidate judging, cross-family check, and human evaluation

Every LLM judge run kept the judge strictly out of the candidate pool:

* Primary judge: `judge-gpt-oss-120b` (`gpt-oss:120b`) scored all 8 models on
  `review` (72 items) and all 7 models on `conversation` (210 items), using
  isolated per-dimension rubrics (`usefulness`, `grounding`, `restraint`, and
  `coverage`).
* Cross-family verification judge: because `gpt-oss:120b` is an OpenAI
  open-weights model and may share stylistic preferences with Azure OpenAI
  candidates (`foundry-gpt-*`), a second judge from an unrelated family,
  `qwen3.5-122b-a10b-q4` (`qwen3.5:122b-a10b-q4_K_M`, not a candidate in this
  sweep), scored all 8 `review` summaries (72 items) to check inter-judge
  agreement and OpenAI-family bias.

Inter-judge agreement on the 72 `review` items (269 paired numeric dimension
scores, 19 `unknown` scores where no findings were present to judge grounding
or restraint):

| Dimension  | Pairs | Unknowns | Exact % | Adj (+/-1) % | Spearman | MAE  | Bias (`gpt-oss` - `qwen3.5`) |
|------------|-------|----------|---------|--------------|----------|------|------------------------------|
| Usefulness | 72    | 0        | 65%     | 89%          | 0.11     | 0.50 | +0.39                        |
| Grounding  | 58    | 14       | 72%     | 83%          | 0.18     | 0.60 | +0.33                        |
| Restraint  | 67    | 5        | 48%     | 70%          | 0.27     | 0.94 | +0.04                        |
| Coverage   | 72    | 0        | 61%     | 86%          | 0.48     | 0.61 | +0.22                        |
| All        | 269   | 19       | 61%     | 82%          | 0.33     | 0.66 | +0.25                        |

Per-model review means across both judges:

| Config                        | Group    | `judge-gpt-oss-120b` | `qwen3.5-122b-a10b-q4` | Mean delta (`gpt-oss` - `qwen3.5`) |
|-------------------------------|----------|----------------------|------------------------|------------------------------------|
| `foundry-gpt-6-luna`          | OpenAI   | 4.78                 | 4.72                   | +0.06                              |
| `gemma4-31b-mlx`              | Local    | 4.69                 | 4.72                   | -0.03                              |
| `foundry-deepseek-v4.1-flash` | DeepSeek | 4.64                 | 4.50                   | +0.15                              |
| `foundry-deepseek-v3.2`       | DeepSeek | 4.47                 | 4.31                   | +0.18                              |
| `foundry-gpt-5.5`             | OpenAI   | 4.42                 | 4.25                   | +0.17                              |
| `foundry-deepseek-v4-pro`     | DeepSeek | 4.22                 | 4.12                   | +0.16                              |
| `muse-glimmer-30b-mlx`        | Local    | 4.58                 | 4.11                   | +0.50                              |
| `foundry-gpt-5.4-nano`        | OpenAI   | 4.58                 | 3.86                   | +0.72                              |

By provider group, `judge-gpt-oss-120b` scored OpenAI candidates +0.33 higher
than `qwen3.5-122b-a10b-q4` (MAE 0.74), local models +0.24 higher (MAE 0.55),
and DeepSeek models +0.16 higher (MAE 0.66). Most of the OpenAI gap came from
`foundry-gpt-5.4-nano` (+0.72), where `judge-gpt-oss-120b` remained lenient
(4.58) despite 15 false alarms and 7/13 planted recall while
`qwen3.5-122b-a10b-q4` dropped it to 3.86, illustrating why deterministic
checks and a cross-family judge must sit beside any single LLM judge. Both
judges agreed closely on the top review leaders (`foundry-gpt-6-luna`,
`gemma4-31b-mlx`, and `foundry-deepseek-v4.1-flash`).

The maintainer waived story 0043's offline blind-score criterion on
2026-12-10 in favor of in-app local-vs-cloud blind A/B trials on writers'
own manuscripts in
[backlog 78](../docs/backlog/0078-cloud-ab-trials-and-service-evals.md),
exporting zero-prose win-rate and act/dismiss statistics into `report`
(matching [ADR 0010](../docs/adrs/0010-pair-writing-models.md)'s 2026-11-26
removal of offline blind sheets on synthetic text). Because backlog 78
depends on
[backlog 77](../docs/backlog/0077-webapp-cloud-model-settings-and-consent.md),
[backlog 76](../docs/backlog/0076-service-cloud-model-proxy-provider.md),
and [ADR 0017](../docs/adrs/0017-cloud-model-fallback.md),
ADR 0017 decided on cloud fallback using deterministic metrics,
cross-family LLM judges, and local pair-writer usage without human blind
scores.

## Quality per dollar and inputs for the cloud fallback ADR

Comparing tiers against local models points to a clear shortlist for
[ADR 0017](../docs/adrs/0017-cloud-model-fallback.md):

* Best inexpensive tier and overall value: `foundry-gpt-6-luna` (OpenAI,
  `DataZoneStandard`). It stayed within one case of local `gemma4-31b-mlx` on
  conversation deterministic pass (27/30 vs. 28/30), general review planted
  recall (9/13 vs. 10/13, while leading review judge mean at 4.78 vs. 4.69),
  and pause-agent recall (35/40 vs. 36/40, with 6/8 vs. 4/8 on
  `Open questions` and 95.2% vs. 100% anchoring), trailed on scene
  conversation TTFT (3.16 s vs. 2.32 s), and beat local everywhere else:
  cutting manuscript TTFT by 16x, doubling 8-chapter continuity recall (10/12
  vs. 5/12 local) with 100% anchoring and low false alarms (0 whole, 2
  chained), keeping 0 pause-agent false alarms, and costing `$0.11` to
  `$0.19` per writer-month (`$0.0026` per 8-chapter whole check, `$0.0254`
  per 8-chapter chained rebuild).
* Best frontier ceiling: `foundry-gpt-5.5` (OpenAI, `DataZoneStandard`). It
  delivered the highest capability conversation score (4.57), perfect 40/40
  pause-agent recall (8/8 `Open questions`, 0 false alarms), and 22/24 chained
  continuity recall (2 false alarms, 100% anchored), at roughly 53x to 57x the
  price of `foundry-gpt-6-luna` (`$5.84`/month hybrid, `$10.35`/month steady).
* Leading second-provider option: `foundry-deepseek-v4.1-flash` (DeepSeek,
  `GlobalStandard`). It delivered the fastest end-to-end times on
  conversation (0.48 s scene TTFT, 1.84 s median total, 2.47 s manuscript
  total), pause checks (1.08 s median), timeline median (4.49 s; 23.1 s total
  vs. 22.5 s on `foundry-deepseek-v3.2`), and continuity (3.8 s 8-chapter
  whole, 56.2 s chained), while trailing `foundry-gpt-5.4-nano` on manuscript
  conversation TTFT (0.95 s vs. 0.71 s) and review median TTFT (0.67 s vs.
  0.38 s), and `foundry-deepseek-v4-pro` on manuscript review (4.12 s vs.
  2.17 s, where `v4-pro` returned an empty findings array). It led
  whole-manuscript continuity recall (21/24) and tied `foundry-gpt-5.5` on
  chained continuity recall (22/24), at `$0.36` to `$0.61`/month, but needs
  prompt restraint tuning and stricter JSON validation (38/40 valid on pause
  agents; 8 whole and 37 chained continuity false alarms) plus
  `DataZoneStandard` availability if a US data boundary is later required
  ([ADR 0017](../docs/adrs/0017-cloud-model-fallback.md) permits
  `GlobalStandard` aliases with explicit SKU disclosure).
* Not recommended on current shared prompts: `foundry-gpt-5.4-nano` (weak
  continuity recall at 4/24 whole and poor restraint, including 4 technical
  nonfiction false alarms), `foundry-deepseek-v3.2` (79.5% conversation quote
  grounding and 18 chained false alarms), and `foundry-deepseek-v4-pro`
  (dropped `review-saltworks` to 0 findings and trailed `foundry-gpt-6-luna` on
  chained continuity at 13x the cost).
* Where cloud adds clear value over local: whole-manuscript conversation and
  review latency (16x to 132x faster TTFT), multi-chapter continuity accuracy
  and runtime (2x recall on 8-chapter books at 10x to 180x faster runtime
  without burning laptop battery), and `Open questions` recall on pause checks.
  Machines below 32 GB (which ADR 0010 restricts to 9B or 12B local models)
  would see an even wider gap.

## Committed result summaries

Every table above is computed from the 38 summaries committed in
[results/](./results/):

| Config                        | Committed summaries                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
|-------------------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `foundry-gpt-6-luna`          | [review](./results/2026-12-09-foundry-gpt-6-luna-c3cd.json), [conversation](./results/2026-12-09-foundry-gpt-6-luna-conversation-grounded-ff85.json), [pause](./results/2026-12-09-foundry-gpt-6-luna-pause-agents-6af1.json), [timeline](./results/2026-12-09-foundry-gpt-6-luna-timeline-focused-f700.json), [continuity](./results/2026-12-09-foundry-gpt-6-luna-continuity-story-notes-focused-continuity-focused-876e.json)                                                                                                                  |
| `foundry-gpt-5.4-nano`        | [review](./results/2026-12-09-foundry-gpt-5.4-nano-7301.json), [conversation](./results/2026-12-09-foundry-gpt-5.4-nano-conversation-grounded-b46c.json), [pause](./results/2026-12-09-foundry-gpt-5.4-nano-pause-agents-b6d8.json), [timeline](./results/2026-12-09-foundry-gpt-5.4-nano-timeline-focused-1a5e.json), [continuity](./results/2026-12-09-foundry-gpt-5.4-nano-continuity-story-notes-focused-continuity-focused-1e38.json)                                                                                                        |
| `foundry-deepseek-v4.1-flash` | [review](./results/2026-12-09-foundry-deepseek-v4.1-flash-afa9.json), [conversation](./results/2026-12-09-foundry-deepseek-v4.1-flash-conversation-grounded-9b09.json), [pause](./results/2026-12-09-foundry-deepseek-v4.1-flash-pause-agents-91fb.json), [timeline](./results/2026-12-09-foundry-deepseek-v4.1-flash-timeline-focused-b8fa.json), [continuity](./results/2026-12-09-foundry-deepseek-v4.1-flash-continuity-story-notes-focused-continuity-focused-7323.json)                                                                     |
| `foundry-deepseek-v3.2`       | [review](./results/2026-12-09-foundry-deepseek-v3.2-b65a.json), [conversation](./results/2026-12-09-foundry-deepseek-v3.2-conversation-grounded-88da.json), [pause](./results/2026-12-09-foundry-deepseek-v3.2-pause-agents-de21.json), [timeline](./results/2026-12-09-foundry-deepseek-v3.2-timeline-focused-074f.json), [continuity](./results/2026-12-09-foundry-deepseek-v3.2-continuity-story-notes-focused-continuity-focused-5e9d.json)                                                                                                   |
| `foundry-deepseek-v4-pro`     | [review](./results/2026-12-09-foundry-deepseek-v4-pro-36f4.json), [conversation](./results/2026-12-09-foundry-deepseek-v4-pro-conversation-grounded-189b.json), [pause](./results/2026-12-09-foundry-deepseek-v4-pro-pause-agents-a1c4.json), [timeline](./results/2026-12-09-foundry-deepseek-v4-pro-timeline-focused-3a68.json), [continuity](./results/2026-12-09-foundry-deepseek-v4-pro-continuity-story-notes-focused-continuity-focused-0e8c.json)                                                                                         |
| `foundry-gpt-5.5`             | [review](./results/2026-12-09-foundry-gpt-5.5-48c4.json), [conversation](./results/2026-12-09-foundry-gpt-5.5-conversation-grounded-dd89.json), [pause](./results/2026-12-09-foundry-gpt-5.5-pause-agents-e776.json), [timeline](./results/2026-12-09-foundry-gpt-5.5-timeline-focused-4396.json), [continuity batch 1](./results/2026-12-09-foundry-gpt-5.5-continuity-story-notes-focused-continuity-focused-a4c4.json), [continuity batch 2](./results/2026-12-09-foundry-gpt-5.5-continuity-story-notes-focused-continuity-focused-f76d.json) |
| `gemma4-31b-mlx`              | [review](./results/2026-12-09-gemma4-31b-mlx-ce22.json), [conversation](./results/2026-12-09-gemma4-31b-mlx-conversation-grounded-6ce1.json), [pause](./results/2026-12-09-gemma4-31b-mlx-pause-agents-42b9.json), [timeline](./results/2026-12-09-gemma4-31b-mlx-timeline-focused-ca77.json)                                                                                                                                                                                                                                                     |
| `muse-glimmer-30b-mlx`        | [review](./results/2026-12-09-muse-glimmer-30b-mlx-3600.json), [timeline](./results/2026-12-10-muse-glimmer-30b-mlx-timeline-focused-cc3d.json), [continuity](./results/2026-12-09-muse-glimmer-30b-mlx-continuity-story-notes-focused-continuity-focused-bdcc.json)                                                                                                                                                                                                                                                                              |
