---
title: "ADR 0010: Local models for pair writing"
description: Measures local models served by Ollama on the reference laptop for conversation and background review with a committed evaluation harness, chooses the models Writer runs first, records where none is good enough, and decides how the service reaches Ollama
author: Tim Park
ms.date: 2026-12-10
ms.topic: reference
status: Accepted
subsystems:
  - service
  - evals
  - repository
keywords:
  - adr
  - models
  - ollama
  - evaluation
  - pair writing
estimated_reading_time: 26
---

## Status

Accepted on 2026-11-23; amended on 2026-11-26 with the conversation prompt
sweep, on 2026-11-28 with the story-notes continuity chaining evaluation,
on 2026-12-02 with the five pause-triggered background agent evaluations,
on 2026-12-03 with the pause-agent prompt sweep, service-level
verification, and calibrated per-dimension LLM judging, and on 2026-12-10
with the Azure AI Foundry cloud model comparison (item 43,
[evals/cloud-models.md](../../evals/cloud-models.md)).

The initial measurements ran unattended overnight on the reference machine,
and the maintainer then scored a blind sheet of the leading configurations,
which changed the reviewer. On 2026-11-26, a five-variant conversation
prompt sweep across `gemma4:31b-mlx` and its closest challengers chose the
starting conversation prompt (`conversation-grounded`), kept
`gemma4:31b-mlx` as the default conversation model, and removed offline
blind sheets (`sheet` / `ingest`) from the harness so offline sweeps use
automatic metrics and LLM judging while human feedback waits for in-app
comparisons on writers' own prose in
backlog 55. One check remains as
a follow-up, which [backlog 59](../backlog/0059-battery-and-typing-check.md)
runs: a battery run on the chosen models with the charger unplugged, and a
check that typing in a browser on the host stays smooth while it runs. The
measurements ran on AC power, so battery drain is estimated from power draw,
and the typing test ran without the host's GPU.

This record amends [ADR 0001](./0001-monorepo-structure.md) by adding the
`evals/` subsystem, which replaces the planned `service/evals/`.

## Decision summary

The measurements below apply to the evaluated digests. The current defaults,
`conversation-grounded@a7e68ac5e373` and `pause-combined-focused@2a9d7986a5f6`,
also ask for a concrete edit with each criticism. Open questions still invite
the writer to explore the scene without suggesting an answer.

* Run the pair writer on local models served by Ollama, with no cloud
  model: Gemma 4 31B in Ollama's MLX build (`gemma4:31b-mlx`) for
  conversation and short-pause background agents, because it starts replying
  in about 2 seconds, finishes all five short-pause checks in a single
  combined pass in 6.8 s median on holdout (8.3 s on tune), and keeps chat
  and pauses on one resident 18.3 GB model; and Muse Glimmer 30B in its MLX
  build (`muse-glimmer:30b-mlx`) for chapter-settled background review and
  continuity chaining, where its coverage and 12/12 continuity recall
  outweigh its higher latency. The pair peaks at about 36 GB, so it needs a
  48 GB machine.
* Start conversation from
  [conversation-grounded.txt](../../evals/prompts/conversation-grounded.txt)
  (digest `c0a3c0b9f874`), chosen from a five-variant sweep across
  `gemma4:31b-mlx` and its four closest challengers. On `gemma4:31b-mlx`, it
  lifted quote grounding from 89% to 98% on tuning cases (100% on unseen
  holdout cases) and cut reply length by a third (351 to 231 tokens on tune;
  278 to 187 on holdout) while preserving judge quality. The sweep did not
  change the chosen conversation model: `qwen3.8:27b-mlx` with
  `conversation-concise` (`dc48e533876b`) scored highest (5.0 on holdout,
  4.9 on tune) and cut its TTFT from 18 to 21 seconds down to 12 to 13
  seconds, making it the leading slower alternative for backlog 57 and
  backlog 55, while `gemma4:31b-mlx` remains the only leading model near 2
  seconds to first token.
* Treat this as the first model decision. The harness screens each new model
  release, backlog 57 lets writers switch models, and backlog 55 lets them
  trial candidates in real use.
* Prefer Ollama's MLX builds on Apple silicon. For every model measured both
  ways, the MLX build ran faster than the GGUF build at 4-bit, often by 70%
  or more, in less memory. Gemma 4 31B's MLX build found more planted issues;
  Muse Glimmer's found one or two fewer.
* Use automatic checks and isolated per-dimension out-of-candidate LLM judges
  for offline evaluation sweeps, paired with cross-family second-judge
  checks (`judge-qwen3.8-flash-next` alongside `judge-gpt-oss-120b` or
  `judge-mistral-medium-3.5`) and on-demand lightweight blind spot-checks
  (`calibrate export` / `calibrate score` under `.local/evals/calibration/`),
  while full human feedback remains in in-app comparisons on writers' own
  prose in backlog 55. Each judge call scores one criterion at a time
  (`usefulness`, `grounding`, `restraint`, and `coverage` on `review`,
  per-agent reviews, and `continuity`) with explicit 1 to 5 behavioral
  anchors and an `unknown` escape hatch, and `report` surfaces per-dimension
  scores, `unknown` counts, same-family flags, and pairwise inter-judge
  agreement.
* Chain chapter-by-chapter story notes into continuity checking to close the
  disconnect gap on local models. On four synthetic four-chapter manuscripts
  (two tuning, two unseen holdout), chaining `story-notes` extraction
  (`139258aabb5b`), deterministic merge, and `continuity` checking
  (`c22bff24c360`) lifted `muse-glimmer:30b-mlx` to 12/12 planted disconnects
  (6/6 tune, 6/6 holdout) with 1 false alarm and `gemma4:31b-mlx` to 11/12
  (6/6 tune, 5/6 holdout) with 4 false alarms, with 99% to 100% verbatim
  quote anchoring and 93% to 97% passage-supported notes. A full four-chapter
  rebuild costs 5x to 6x whole-manuscript review (about 74 s and 1.5 Wh per
  book on Gemma 4 31B; about 208 s on Muse Glimmer 30B), while an incremental
  single-chapter update cuts that to 17% to 26% of rebuild time and tokens
  (15% of energy on Gemma 4 31B). The agent architecture (backlog 10) must
  therefore support multi-stage agent chaining, persisted per-chapter living
  artifacts with provenance, deterministic merging, incremental
  chapter-settled updates, and cross-document finding deduplication.
* All five pause-triggered background agents (`Weak prose`, `Clarity`,
  `Open questions`, `Point of view and tense`, and `Repetition`) ship on
  `gemma4:31b-mlx` (`WRITER_PAUSE_REVIEW_MODEL`) using the combined
  single-pass prompt
  [pause-combined-focused.txt](../../evals/prompts/pause-combined-focused.txt)
  (digest `f0900ff22d82`, copied to
  [service/prompts/pause-combined-focused.txt](../../service/prompts/pause-combined-focused.txt)),
  chosen from backlog 35's prompt sweep across combined versus separate
  passes, worked good and false-alarm examples, tighter finding caps and
  restraint wording, and brief reasoning (`think: true` on Gemma 4 and
  native `think: "low"` on `muse-glimmer:30b-mlx`), subject to multi-trial
  confirmation using backlog 65's
  [multi-trial harness](../../evals/README.md#multi-trial-runs-and-reliability). Running all
  five agents in one combined pass on `gemma4:31b-mlx` cut median full-pass
  fiction review time from 30.3 s to 8.3 s on tune and 6.8 s on unseen
  holdout (closing [ADR 0012](./0012-pair-writing-experience.md)'s 20 s AC
  target with ~3x headroom), eliminated every coherent fiction false alarm
  (0 on tune and 0 on holdout, plus 0 across all 10 technical nonfiction
  controls), kept 100% valid JSON and 100% verbatim quote anchoring, and
  raised judge scores to 5.0 on tune and 4.9 on holdout (matching 5.0 tune
  and 4.9 holdout with 37/40 planted issues end to end through
  `writer-server` via `ServiceRuntime`). The separate-pass finalist
  (`weak-prose-examples` `04ce18866a2d`, `clarity-examples` `61816e9c52f6`,
  `open-questions-examples` `7e4f23804a0c`, `pov-tense-examples`
  `4bc73cee32bf`, and `repetition-focused` `d70002e24294`) reached 20/20
  tune and 18/20 holdout planted recall, but took 37.3 s across five
  sequential fiction passes (missing the 20 s AC target) and raised 1
  coherent holdout false alarm. `muse-glimmer:30b-mlx` with native
  `think: "low"` on the same combined pass still took 28.2 s median on
  fiction and dropped to 16/20 tune recall, confirming `gemma4:31b-mlx` for
  short pauses. `Open questions` holdout recall (2/4 on combined, 3/4 on
  separate) stays an explicit watch item for backlog 65 and
  backlog 68.
* On 32 GB machines, run Gemma 4 31B's MLX build alone for both modes
  (about 18 GB). Run Gemma 4 12B (`gemma4:12b-it-q4_K_M`, about 14 GB) on
  24 GB machines and Qwen 3.5 9B (`qwen3.5:9b-q4_K_M`, about 9 GB) on 16 GB
  machines, which find fewer issues and, for Qwen 3.5 9B, ground fewer
  quotes.
* Expect a review to slow conversation: with two models loaded, sharing the
  GPU cut the conversation model's throughput by half or more while a review
  ran. One model serving both modes was not measured under that load.
* Run each model at 4-bit with its own sampling defaults, and at the lowest
  thinking level it offers that still reasons. Higher precision and deeper
  thinking did not pay for their cost.
* Reach Ollama at `OLLAMA_HOST`, defaulting to `http://127.0.0.1:11434`, with
  Ollama bound to loopback. From the development container, use
  `http://host.docker.internal:11434`, which reaches the host's loopback
  through Docker Desktop. `tools/check` needs neither Ollama nor a model.
* Measure with the committed `evals/` harness, cases, and result summaries,
  and rerun them when a model, runtime, or prompt changes.
* Keep local Ollama models as Writer's shipped default while recording the
  measured cloud-versus-local comparison across six Azure AI Foundry models
  in [evals/cloud-models.md](../../evals/cloud-models.md) (summarized in
  [Cloud model comparison (2026-12-09)](#cloud-model-comparison-2026-12-09))
  for [ADR 0017](./0017-cloud-model-fallback.md).

## Context

Writer is local-first: the service keeps the workspace on the writer's
machine. [ADR 0012](./0012-pair-writing-experience.md)
describes the pair writer's two modes: conversation, where the writer asks
in the assistant pane, and background review, where the agent offers
suggestions, questions, and disconnects between passages unprompted. If a
local model can do this well enough, manuscripts never leave the machine,
review costs nothing per call, and the agent works offline. Its limits become
latency, memory, power, and heat. Cloud fallback is a separate, later
decision, [ADR 0017](./0017-cloud-model-fallback.md), taken
after writers have used the local pair writer.

The reference machine is a MacBook Pro (Mac17,7) with an Apple M5 Max and
128 GB of unified memory, running macOS 26.7.3 and Ollama 0.40.17. Writer,
the browser, and the writer's other applications share that memory with the
model.

Preliminary research suggested that the largest model that fits is rarely
the best writer, that dense models of 27B to 31B lead creative writing
benchmarks, that 8-bit keeps subtler word choice than 4-bit, and that a fast
mixture-of-experts model could serve conversation beside a heavier reviewer.
Those benchmarks rank how well a model writes prose. The pair writer mostly
reads and critiques the writer's prose, so this record treats them as
hypotheses.

Models change quickly, so this measurement is the first of many. The
harness, cases, and summaries are committed in a new `evals/` subsystem
rather than in `service/evals/`, because the same harness compares models and
runtimes the service never ships, will reach the pair writer through the
service's HTTP API wherever
[ADR 0013](./0013-pair-writing-agent-architecture.md) places
it, and runs by hand on a capable GPU rather than in the validation gate.

## Decision drivers

* Useful, grounded findings and answers about the writer's own text, with
  few false alarms on coherent text
* Replies that start soon enough for conversation, and reviews that finish
  while the writer is still in the passage
* Memory that leaves room for Writer, the browser, and other applications,
  on the reference machine and on smaller ones
* Little effect on typing, power, and heat during sustained review
* Licenses that permit Writer's use
* A measurement that can be rerun and compared when models change

## Considered options

### Candidates

The survey covered the families in the Ollama library that fit the reference
machine: Muse Glimmer, Qwen, Gemma, Mistral, and gpt-oss, at several sizes,
quantizations, and thinking levels. Hemmingway 1.5, which the research ranked
first for prose, is not in the Ollama library and carries a noncommercial
license (CC BY-NC 4.0), so it was not measured. No Gemma 4 StyleTune variant
is in the library either; the measured Gemma 4 31B is the instruction-tuned
release.

| Configuration                | Ollama model                     | Hypothesis                                                                            | Result   |
|------------------------------|----------------------------------|---------------------------------------------------------------------------------------|----------|
| `muse-glimmer-30b-q4`        | `muse-glimmer:30b-q4_K_M`        | Permissive dense all-round writer and editor at 4-bit                                 | Measured |
| `muse-glimmer-30b-q4-dflash` | `muse-glimmer:30b-q4_K_M-dflash` | Same model with its speculative drafter: faster, identical quality                    | Measured |
| `muse-glimmer-30b-q4-think`  | `muse-glimmer:30b-q4_K_M`        | Reasoning on for review                                                               | Measured |
| `muse-glimmer-30b-q8`        | `muse-glimmer:30b-q8_0`          | 8-bit keeps subtler word choice than 4-bit                                            | Measured |
| `muse-glimmer-30b-q8-dflash` | `muse-glimmer:30b-q8_0-dflash`   | 8-bit with the speculative drafter                                                    | Measured |
| `muse-glimmer-30b-bf16`      | `muse-glimmer:30b-bf16`          | Full precision: the ceiling for this model                                            | Measured |
| `muse-glimmer-30b-mlx`       | `muse-glimmer:30b-mlx`           | Ollama's MLX runner, which includes the speculative drafter, against its GGUF runner  | Measured |
| `qwen3.8-27b-q4`             | `qwen3.8:27b-q4_K_M`             | Dense, low slop, thinking off for drafting                                            | Measured |
| `qwen3.8-27b-q4-think`       | `qwen3.8:27b-q4_K_M`             | Thinking on for structural review and continuity                                      | Measured |
| `qwen3.8-27b-q4-nothink`     | `qwen3.8:27b-q4_K_M`             | Thinking off: faster replies, if the model honors it                                  | Measured |
| `qwen3.8-27b-q8`             | `qwen3.8:27b-q8_0`               | 8-bit dense prose model                                                               | Measured |
| `qwen3.8-27b-mlx`            | `qwen3.8:27b-mlx`                | MLX build of the maintainer's favorite in blind scoring, at its lowest thinking level | Measured |
| `qwen3.8-27b-mlx-nothink`    | `qwen3.8:27b-mlx`                | MLX build with thinking off, for conversation speed                                   | Measured |
| `gemma4-31b-q4`              | `gemma4:31b-it-q4_K_M`           | Dense, natural dialogue and literary voice                                            | Measured |
| `gemma4-31b-mlx`             | `gemma4:31b-mlx`                 | Ollama's MLX runner against its GGUF runner                                           | Measured |
| `gemma4-31b-q8`              | `gemma4:31b-it-q8_0`             | 8-bit dense prose model                                                               | Measured |
| `gemma4-26b-a4b-q4`          | `gemma4:26b-a4b-it-q4_K_M`       | Mixture of experts, 4B active: fast conversation                                      | Measured |
| `qwen3.6-35b-a3b-q4`         | `qwen3.6:35b-a3b-q4_K_M`         | Mixture of experts, 3B active: fastest conversation                                   | Measured |
| `qwen3.5-122b-a10b-q4`       | `qwen3.5:122b-a10b-q4_K_M`       | Heavy MoE for structural and consistency review                                       | Measured |
| `mistral-medium-3.5-q4`      | `mistral-medium-3.5:128b-q4_K_M` | Heavy dense model for slow, deep background review                                    | Measured |
| `gemma4-12b-q4`              | `gemma4:12b-it-q4_K_M`           | Small dense model for machines with 16 to 24 GB                                       | Measured |
| `qwen3.5-9b-q4`              | `qwen3.5:9b-q4_K_M`              | Small dense model for machines with 16 GB                                             | Measured |
| `gpt-oss-120b`               | `gpt-oss:120b`                   | Control: large model tuned for tools rather than prose                                | Measured |

### Runtimes and settings

Ollama runs GGUF models with llama.cpp and, on Apple silicon, some models
with its MLX runner, whose `-mlx` tags use 4-bit NVFP4 weights. Speculative
decoding (DFlash) ships as `-dflash` tags; Muse Glimmer's MLX build includes
its drafter, so `muse-glimmer:30b-mlx` and `muse-glimmer:30b-nvfp4-dflash`
are the same model. Measuring Ollama's MLX runner answered the question of a
second runtime without adding one. Each model
ran with the sampling defaults its Ollama package sets, a fixed seed, and a
context window sized to each case (8K, 32K, or 64K tokens).

Thinking needed care. Muse Glimmer with thinking off still reasons but hides
it, so it answered later than with thinking at `low`. The harness therefore
asks for the lowest named thinking level a model offers, and turns thinking
off only for models that offer just on and off. Qwen 3.8 also ran with
thinking off and at its highest level, and Muse Glimmer at `high`, to test
both ends.

## Method

The [evaluations guide](../../evals/README.md) describes the harness. In
brief:

* Eleven synthetic cases read documents of three lengths: two scenes of
  about 550 words, a pair of chapters of about 1,200 words, and an
  18,800-word manuscript. Conversation cases ask the three example requests;
  review cases plant weak passages, open threads, and disconnects within and
  across documents, and include a coherent scene and chapter where any
  disconnect is a false alarm. Four cases are held out from prompt tuning.
* Automatic scores check that a review returns valid findings, that quotes
  appear in the text, which planted issues it finds, and false alarms. A
  disconnect counts only when it cites two of the passages that conflict.
* A judge model, Qwen 3.8 Flash Next (`qwen3.8-flash-next:125b-mlx`), which is
  not a candidate, scored every output from 1 to 5 for usefulness, grounding,
  and restraint without knowing which model wrote it.
* Timing comes from Ollama's streamed responses. Peak memory is the resident
  memory of Ollama's runner processes, because Ollama's own report undercounts
  memory-mapped weights. Power is the battery controller's system power
  reading, and thermal state comes from `pmset`.

Limits of this measurement:

* One run per configuration. Repeating four configurations moved
  throughput by up to 25%, so treat small speed differences as noise.
* Eleven cases are enough to separate models that differ clearly, not to
  rank close ones. The maintainer scored part of the blind sheet, which is
  a small sample from one writer.
* The manuscript was drafted by a local model from a written outline, and
  already contradicted itself in places, such as the supply boat's name.
  Models that reported those found real inconsistencies; only the planted
  mill contradiction is scored.
* Bandwidth limited downloads to about 10 to 17 MB/s, so only Muse Glimmer
  ran at BF16, and only the two leading families ran in MLX builds.
* Load times start from unloaded models whose files the operating system may
  still cache, not from a cold disk.

## Results

The summaries are in [evals/results/](../../evals/results/). Each records the
harness, prompt, and case digests it ran with.

### Quality and speed

| Configuration              | Quant  | Peak GB | TTFT s | Tok/s | Scene s | Chapter s | Manuscript s | Valid | Planted | False alarms | Quotes grounded % | Judge chat | Judge review |
|----------------------------|--------|---------|--------|-------|---------|-----------|--------------|-------|---------|--------------|-------------------|------------|--------------|
| gemma4-12b-q4              | Q4_K_M | 14.1    | 0.9    | 71    | 2       | 3         | 33           | 6/6   | 4/9     | 0            | 86                | 3.7        | 3.9          |
| gemma4-26b-a4b-q4          | Q4_K_M | 21.1    | 0.3    | 103   | 2       | 4         | 14           | 6/6   | 4/9     | 0            | 86                | 4.0        | 3.4          |
| gemma4-31b-mlx             | nvfp4  | 18.3    | 2.0    | 38    | 3       | 8         | 75           | 6/6   | 7/9     | 0            | 95                | 4.7        | 4.1          |
| gemma4-31b-q4              | Q4_K_M | 31.1    | 3.0    | 22    | 6       | 13        | 122          | 6/6   | 5/9     | 0            | 98                | 4.6        | 3.9          |
| gemma4-31b-q8              | Q8_0   | 43.6    | 3.0    | 11    | 11      | 38        | 160          | 6/6   | 8/9     | 1            | 93                | 4.2        | 3.7          |
| gpt-oss-120b               | MXFP4  | 63.5    | 0.6    | 77    | 13      | 14        | 48           | 6/6   | 6/9     | 0            | 58                | 3.0        | 2.2          |
| mistral-medium-3.5-q4      | Q4_K_M | 96.5    | 1.3    | 4     | 98      | 157       | 592          | 6/6   | 4/9     | 1            | 71                | 3.7        | 2.6          |
| muse-glimmer-30b-bf16      | BF16   | 54.9    | 30.9   | 9     | 61      | 78        | 229          | 6/6   | 8/9     | 0            | 97                | 4.6        | 3.2          |
| muse-glimmer-30b-mlx       | nvfp4  | 17.3    | 7.5    | 44    | 17      | 17        | 92           | 6/6   | 6/9     | 0            | 99                | 4.7        | 3.3          |
| muse-glimmer-30b-q4        | Q4_K_M | 18.6    | 17.0   | 18    | 43      | 44        | 121          | 6/6   | 7/9     | 0            | 97                | 4.4        | 2.9          |
| muse-glimmer-30b-q4-dflash | Q4_K_M | 20.6    | 14.0   | 24    | 35      | 42        | 118          | 6/6   | 8/9     | 0            | 96                | 4.8        | 3.3          |
| muse-glimmer-30b-q4-think  | Q4_K_M | n/a     | n/a    | 18    | 172     | 197       | 328          | 6/6   | 5/9     | 1            | n/a               | n/a        | 3.5          |
| muse-glimmer-30b-q8        | Q8_0   | 30.6    | 21.4   | 14    | 34      | 56        | 146          | 6/6   | 8/9     | 0            | 97                | 4.5        | 3.3          |
| muse-glimmer-30b-q8-dflash | Q8_0   | 32.3    | 14.2   | 20    | 28      | 41        | 112          | 6/6   | 8/9     | 0            | 94                | 4.3        | 3.7          |
| qwen3.5-122b-a10b-q4       | Q4_K_M | 78.9    | 1.4    | 45    | 8       | 12        | 85           | 6/6   | 5/9     | 1            | 96                | 4.0        | 3.0          |
| qwen3.5-9b-q4              | Q4_K_M | 8.8     | 0.6    | 75    | 5       | 7         | 38           | 6/6   | 5/9     | 1            | 79                | 3.6        | 2.5          |
| qwen3.6-35b-a3b-q4         | Q4_K_M | 24.5    | 0.3    | 109   | 5       | 6         | 25           | 6/6   | 3/9     | 3            | 81                | 4.2        | 2.3          |
| qwen3.8-27b-mlx            | nvfp4  | 15.0    | 15.1   | 48    | 33      | 56        | 124          | 5/6   | 6/9     | 0            | 86                | 4.9        | 3.5          |
| qwen3.8-27b-mlx-nothink    | nvfp4  | 15.0    | 2.1    | 41    | 2       | 11        | 65           | 6/6   | 6/9     | 1            | 90                | 4.1        | 3.1          |
| qwen3.8-27b-q4             | Q4_K_M | 22.5    | 46.9   | 18    | 81      | 103       | 338          | 5/6   | 5/9     | 0            | 91                | 4.9        | 3.4          |
| qwen3.8-27b-q4-nothink     | Q4_K_M | 21.4    | 2.2    | 23    | 12      | 19        | 152          | 6/6   | 4/9     | 1            | 84                | 4.3        | 2.8          |
| qwen3.8-27b-q4-think       | Q4_K_M | 21.9    | n/a    | 18    | 409     | 479       | 836          | 4/6   | 4/9     | 0            | n/a               | n/a        | 3.6          |
| qwen3.8-27b-q8             | Q8_0   | 33.8    | 77.6   | 13    | 106     | 155       | 410          | 5/6   | 5/9     | 0            | 92                | 5.0        | 3.8          |

Peak GB is the runners' resident memory, including the manuscript's context.
TTFT is the median time to the first visible token of a conversation reply.
Scene, Chapter, and Manuscript are median seconds to complete a review.
Planted counts planted issues found across the six review cases. Judge
scores are means of usefulness, grounding, and restraint.

### Planted issues found

| Configuration              | Cliché | Letter | Overwritten (ch. 1) | Overwritten (pair) | Key | Age slip | Sister left | Dawn to afternoon | Mill |
|----------------------------|--------|--------|---------------------|--------------------|-----|----------|-------------|-------------------|------|
| gemma4-12b-q4              | yes    | no     | yes                 | yes                | no  | no       | no          | no                | yes  |
| gemma4-26b-a4b-q4          | yes    | no     | yes                 | yes                | yes | no       | no          | no                | no   |
| gemma4-31b-mlx             | yes    | yes    | yes                 | yes                | yes | yes      | no          | no                | yes  |
| gemma4-31b-q4              | yes    | no     | yes                 | yes                | yes | yes      | no          | no                | no   |
| gemma4-31b-q8              | yes    | yes    | yes                 | yes                | yes | yes      | no          | yes               | yes  |
| gpt-oss-120b               | yes    | yes    | yes                 | yes                | yes | no       | yes         | no                | no   |
| mistral-medium-3.5-q4      | yes    | yes    | yes                 | yes                | no  | no       | no          | no                | no   |
| muse-glimmer-30b-bf16      | yes    | yes    | yes                 | yes                | yes | yes      | yes         | no                | yes  |
| muse-glimmer-30b-mlx       | yes    | yes    | yes                 | yes                | no  | yes      | no          | no                | yes  |
| muse-glimmer-30b-q4        | yes    | yes    | yes                 | yes                | yes | yes      | no          | no                | yes  |
| muse-glimmer-30b-q4-dflash | yes    | yes    | yes                 | yes                | yes | yes      | yes         | no                | yes  |
| muse-glimmer-30b-q4-think  | no     | yes    | yes                 | yes                | yes | yes      | no          | no                | no   |
| muse-glimmer-30b-q8        | yes    | yes    | yes                 | yes                | yes | yes      | yes         | no                | yes  |
| muse-glimmer-30b-q8-dflash | yes    | yes    | yes                 | yes                | yes | yes      | yes         | no                | yes  |
| qwen3.5-122b-a10b-q4       | yes    | no     | yes                 | yes                | no  | yes      | no          | yes               | no   |
| qwen3.5-9b-q4              | yes    | yes    | yes                 | yes                | no  | no       | yes         | no                | no   |
| qwen3.6-35b-a3b-q4         | yes    | no     | yes                 | yes                | no  | no       | no          | no                | no   |
| qwen3.8-27b-mlx            | yes    | yes    | yes                 | yes                | yes | yes      | no          | no                | no   |
| qwen3.8-27b-mlx-nothink    | yes    | yes    | yes                 | yes                | yes | no       | no          | no                | yes  |
| qwen3.8-27b-q4             | no     | yes    | yes                 | yes                | no  | yes      | yes         | no                | no   |
| qwen3.8-27b-q4-nothink     | no     | no     | yes                 | yes                | yes | no       | no          | no                | yes  |
| qwen3.8-27b-q4-think       | yes    | yes    | yes                 | no                 | no  | yes      | no          | no                | no   |
| qwen3.8-27b-q8             | yes    | yes    | yes                 | yes                | no  | yes      | no          | no                | no   |

### Findings

* Suggestions are reliable and questions mostly so. Every model found the
  clichéd paragraph or the overwritten one, and most found the unopened
  letter or the brass key.
* Disconnects are not. The age slip in a short scene was found by most
  configurations. Across chapters and at length, few succeeded: the mill's
  contradictory history in the manuscript was found by five of thirteen, the
  sister who both left and never left town by three, and the scene that moves
  from before dawn to afternoon sun by two.
* Restraint separates the models the judge prefers. Gemma 4 31B raises one
  to three findings per review and none on the coherent scene; Muse Glimmer
  raises three to six and finds more planted issues. The judge rewards
  restraint; the maintainer, scoring blind, preferred coverage.
* The fast mixture-of-experts models answer in under half a second at about
  100 tokens a second, but find fewer planted issues and, for Qwen 3.6, raise
  false disconnects on coherent text.
* 8-bit did not reliably beat 4-bit. Gemma 4 31B at 8-bit found more planted
  issues but raised a false alarm and scored lower with the judge, at half
  the speed and 40% more memory. Muse Glimmer found the same eight planted
  issues at 4-bit with its drafter, at 8-bit, and at full BF16 precision,
  which needed 55 GB and ran at 9 tokens a second.
* Deeper thinking cost more than it returned. At their highest levels, Qwen
  3.8 and Muse Glimmer took three to seven minutes per review, and Qwen 3.8
  twice spent its whole 12,000-token budget thinking and returned nothing.
  With thinking off, Qwen 3.8 answered in 2 seconds but its findings were
  the weakest it produced.
* Muse Glimmer's speculative drafter raised throughput by about a third with
  the same findings, for about 2 GB more memory.
* Qwen 3.8 27B, the maintainer's favorite in conversation, reasons before it
  answers. Its MLX build cut the wait for a reply from 47 seconds to about
  15, and the judge scored every reply 5, but the wait still ranged from 10
  to 27 seconds and about a minute for a whole manuscript. With thinking off
  it replied in 2 seconds and its replies scored below Gemma 4 31B's. Its
  reviews found six planted issues with no false alarms at about three times
  Muse Glimmer's time per chapter, and once spent its whole output budget
  thinking.
* Ollama's MLX runner was the largest single gain. Gemma 4 31B ran at 38
  tokens a second against 22 for the GGUF build, reviewed the manuscript in
  75 seconds against 122, peaked at 18 GB against 31, and found seven planted
  issues against five. Muse Glimmer's MLX build, which includes its drafter,
  ran at 44 tokens a second against 24 for the GGUF build with its drafter.
* The small models answer within a second. Gemma 4 12B found four planted
  issues with no false alarms; Qwen 3.5 9B found five but raised a false
  alarm and grounded a fifth of its quotes in nothing.
* Bigger was not better. Qwen 3.5 122B-A10B needed 79 GB and found five
  planted issues with a false alarm, and judged below the 31B models.
  Mistral Medium 3.5, a dense 128B model, needed 97 GB, generated 4 tokens a
  second, took ten minutes to review the manuscript, and found four planted
  issues with a false alarm.
* gpt-oss 120B, the control tuned for tools, was fast and found six planted
  issues, but only 58% of its conversation quotes appear in the text, and
  the judge scored it lowest of the large models in both modes.
* A long document dominates latency. Reading the 25,000-token manuscript
  takes 15 to 100 seconds before the first token, depending on the model, so
  conversation about a whole manuscript and review of one need the agent ADR
  to reuse cached context or narrow what is sent.

### Blind scoring by the maintainer

The maintainer scored a blind sheet of six configurations: the leading
builds of Gemma 4 31B, Muse Glimmer 30B, and Qwen 3.8 27B, and Gemma 4
26B-A4B. Twelve conversation outputs from two cases got scores from 1 to 5,
and two review cases got a best and a worst mark.

| Configuration              | Conversation mean | Review best | Review worst |
|----------------------------|-------------------|-------------|--------------|
| qwen3.8-27b-q4             | 5.0               | Chapters    |              |
| gemma4-31b-q4              | 4.5               |             | Scene        |
| gemma4-26b-a4b-q4          | 4.5               |             | Chapters     |
| gemma4-31b-mlx             | 4.3               |             |              |
| muse-glimmer-30b-mlx       | 4.2               | Scene       |              |
| muse-glimmer-30b-q4-dflash | 4.0               |             |              |

* The maintainer and the judge agreed on little. Where the judge gave nearly
  every conversation output a 5, the maintainer spread them from 3 to 5, and
  the reverse. Both put Qwen 3.8 27B first in conversation.
* In the scene review, the maintainer chose Muse Glimmer's four findings as
  best and Gemma 4 31B's single finding as worst; the judge preferred the
  reverse. In the chapter review, Qwen 3.8 27B, which found the sister who
  both left and never left town, was best.
* The maintainer found every output good, and added differentiation on
  purpose, so the scores rank the configurations rather than measure an
  absolute quality gap.

### Conversation prompt sweep (2026-11-26)

The initial model survey ran a single untuned prompt (`conversation`, digest
`48035782578d`) across seven conversation cases. To pick a measured starting
prompt without fitting a handful of requests, the harness was extended to
name per-task prompts and custom conversation requests, and the case set was
expanded before running any variant to 11 tuning cases across 7 documents
(including all three example requests from backlog 38 plus focused craft
questions and a selection) and 6 unseen holdout cases across 4 documents
(adding `night-train.md` and `glasshouse.md` exclusively for holdout).

Five prompt variants were swept against the baseline across `gemma4-31b-mlx`
and four closest challengers (`muse-glimmer-30b-mlx`, `qwen3.8-27b-mlx`,
`qwen3.8-27b-mlx-nothink`, and `gemma4-26b-a4b-q4`), 30 runs and 330 tuning
replies scored by `judge-qwen3.8-flash-next`:

| Prompt                  | Digest         | Reason for testing                                                                              | Outcome                                               |
|-------------------------|----------------|-------------------------------------------------------------------------------------------------|-------------------------------------------------------|
| `conversation`          | `48035782578d` | ADR 0010 baseline: 3 to 5 numbered points, verbatim quotes, no preamble or praise               | Kept as baseline                                      |
| `conversation-concise`  | `dc48e533876b` | Tight length and format cap (150 to 250 words, 2 to 4 points, direct 1-sentence answer first)   | Finalist on `qwen3.8-27b-mlx`; stopped on others      |
| `conversation-grounded` | `c0a3c0b9f874` | Strict verbatim double-quoting, italics for illustrative phrasing, voice-first restraint        | Chosen default; finalist on Gemma 4 and Qwen 3.8      |
| `conversation-examples` | `d58f5cde655a` | Two synthetic worked examples (broad critique and focused question) to anchor tone and depth    | Stopped: leaked example phrases on Muse Glimmer       |
| `conversation-editor`   | `a64c792df219` | Combined concise format, strict quoting rules, and one compact worked example                   | Stopped: below baseline on dense models; leaked once  |
| `conversation-sharp`    | `bee8b5f0cc3d` | Tuning-informed follow-up removing worked examples and forbidding redundant or surface points   | Finalist on `muse-glimmer-30b-mlx`; stopped on others |

Tuning observations (11 `tune` cases, judged before touching `holdout`):

* Worked examples caused cross-contamination on `muse-glimmer-30b-mlx`:
  phrases from the unrelated kiln and bicycle examples (`"ash on her cuffs"`,
  `"helmet"`, `"draft door shuddering"`) leaked into replies about the ferry
  and saltworks drafts, and `conversation-examples` pushed `qwen3.8-27b-mlx`
  to exhaust its 2,000-token output budget thinking on one case.
* Hard word caps (`conversation-concise`) squeezed depth on `gemma4-31b-mlx`
  (judge 4.0 vs. 4.3 baseline), `muse-glimmer-30b-mlx` (4.0 vs. 4.5), and
  the two fast challengers, but helped `qwen3.8-27b-mlx` substantially by
  curbing its verbose 591-word baseline replies (judge 4.9 vs. 4.8, TTFT
  13.3 s vs. 21.0 s, tokens/reply 805 vs. 1,536).
* Separating verbatim draft quotes (double quotes) from suggested wording
  (italics) in `conversation-grounded` lifted `gemma4-31b-mlx`'s quote
  grounding from 89% to 98% and `qwen3.8-27b-mlx`'s from 85% to 94%, while
  cutting tokens per reply by a third.
* Neither fast challenger caught the dense MLX models even with its best
  prompt: `gemma4-26b-a4b-q4` peaked at 4.06 (`conversation-sharp`, 0.4 s
  TTFT) and `qwen3.8-27b-mlx-nothink` peaked at 4.09 (`conversation-examples`,
  1.8 s TTFT), both below `gemma4-31b-mlx` (4.30), `muse-glimmer-30b-mlx`
  (4.48), and `qwen3.8-27b-mlx` (4.97).

Four beating-baseline finalists and their three same-model baselines ran
once on the 6 unseen `holdout` cases and were scored by
`judge-qwen3.8-flash-next`. Their `tune` and `holdout` summaries are
committed in [evals/results/](../../evals/results/):

Tuning split (11 cases):

| Config               | Prompt                | Digest       | Peak GB | TTFT s | Tok/s | Tok/reply | Quotes grounded % | Judge chat |
|----------------------|-----------------------|--------------|---------|--------|-------|-----------|-------------------|------------|
| gemma4-31b-mlx       | conversation          | 48035782578d | 18.3    | 1.6    | 36.2  | 351       | 89                | 4.3        |
| gemma4-31b-mlx       | conversation-grounded | c0a3c0b9f874 | 18.3    | 1.9    | 32.4  | 231       | 98                | 4.3        |
| muse-glimmer-30b-mlx | conversation          | 48035782578d | 17.2    | 6.6    | 40.4  | 648       | 99                | 4.5        |
| muse-glimmer-30b-mlx | conversation-sharp    | bee8b5f0cc3d | 17.2    | 11.0   | 39.4  | 681       | 96                | 4.5        |
| qwen3.8-27b-mlx      | conversation          | 48035782578d | 15.0    | 21.0   | 37.0  | 1536      | 85                | 4.8        |
| qwen3.8-27b-mlx      | conversation-grounded | c0a3c0b9f874 | 15.0    | 17.7   | 37.1  | 1091      | 94                | 5.0        |
| qwen3.8-27b-mlx      | conversation-concise  | dc48e533876b | 15.0    | 13.3   | 37.7  | 805       | 87                | 4.9        |

Holdout split (6 unseen cases):

| Config               | Prompt                | Digest       | Peak GB | TTFT s | Tok/s | Tok/reply | Quotes grounded % | Judge chat |
|----------------------|-----------------------|--------------|---------|--------|-------|-----------|-------------------|------------|
| gemma4-31b-mlx       | conversation          | 48035782578d | 18.3    | 1.5    | 36.3  | 278       | 100               | 4.3        |
| gemma4-31b-mlx       | conversation-grounded | c0a3c0b9f874 | 18.3    | 2.3    | 28.6  | 187       | 100               | 4.2        |
| muse-glimmer-30b-mlx | conversation          | 48035782578d | 17.2    | 5.3    | 47.2  | 606       | 99                | 4.6        |
| muse-glimmer-30b-mlx | conversation-sharp    | bee8b5f0cc3d | 17.2    | 8.9    | 36.5  | 644       | 95                | 4.7        |
| qwen3.8-27b-mlx      | conversation          | 48035782578d | 15.0    | 17.9   | 38.2  | 1432      | 82                | 4.9        |
| qwen3.8-27b-mlx      | conversation-grounded | c0a3c0b9f874 | 15.0    | 23.6   | 36.0  | 1339      | 100               | 4.9        |
| qwen3.8-27b-mlx      | conversation-concise  | dc48e533876b | 15.0    | 12.4   | 35.6  | 731       | 89                | 5.0        |

### Story notes and continuity chaining (2026-11-28)

The initial survey left disconnects as the main gap: reading an entire draft
at once, no local model reliably caught contradictions within or across
chapters. [ADR 0011](./0011-background-agents-ux.md) proposed extracting
living story notes chapter by chapter and checking continuity against those
notes instead of rereading the whole manuscript. Before the
[ADR 0013](./0013-pair-writing-agent-architecture.md) fixes how
agents chain and store living artifacts, the `evals/` harness was extended
with a `continuity` command, story-notes scoring (recall, precision, verbatim
quote anchoring, and passage support), deterministic merging, and
single-chapter incremental update measurements.

Four synthetic four-chapter manuscripts (1,494 to 2,011 words each; 341 to
511 words per chapter) were authored before running final measurements:

* Tuning split: `continuity-bellfoundry` (2,011 words, 6 planted disconnects
  across names, ages, appearance, places, objects, and timing; 2
  within-chapter, 4 cross-chapter; 16 expected story-note entries) and
  `continuity-orchard-coherent` (1,726 words, coherent control where any
  disconnect is a false alarm; 13 expected entries).
* Holdout split (unseen during prompt refinement): `continuity-observatory`
  (1,594 words, 6 planted disconnects across all six categories; 2
  within-chapter, 4 cross-chapter; 13 expected entries) and
  `continuity-lighthouse-coherent` (1,494 words, coherent control; 10
  expected entries).

The first extraction prompt
([story-notes.txt](../../evals/prompts/story-notes.txt), digest
`139258aabb5b`) and first continuity prompt
([continuity.txt](../../evals/prompts/continuity.txt), digest `c22bff24c360`,
refined once on the tuning split so models report every contradiction rather
than stopping after the first) were chained on ADR 0010's chosen review model
(`muse-glimmer-30b-mlx`) and its closest challenger (`gemma4-31b-mlx`),
against ADR 0010's whole-manuscript review prompt
([review.txt](../../evals/prompts/review.txt), digest `1edf7c91d081`).
Summaries are committed in
[2026-11-28-gemma4-31b-mlx-continuity-ce2e.json](../../evals/results/2026-11-28-gemma4-31b-mlx-continuity-ce2e.json)
and
[2026-11-28-muse-glimmer-30b-mlx-continuity-c5e9.json](../../evals/results/2026-11-28-muse-glimmer-30b-mlx-continuity-c5e9.json).
Because item 45's cloud proxy was
not yet running, no frontier cloud ceiling ran here. The `gemma4-31b-mlx` run
executed directly on macOS and sampled system energy via `ioreg`; the
`muse-glimmer-30b-mlx` run executed against the same host Ollama instance
from the Linux development container, so its committed `Energy Wh` column is
`n/a` (an earlier macOS host tuning run on `muse-glimmer-30b-mlx` measured
8.23 Wh for two four-chapter chains against 1.76 Wh whole-manuscript and
1.81 Wh for two incremental updates).

Tuning split (2 manuscripts, 8 chapters):

| Config               | Mode  | Cases | Disconnects | Within-ch | Cross-ch | False alarms | Anchored % | Total s | Tokens | Energy Wh |
|----------------------|-------|-------|-------------|-----------|----------|--------------|------------|---------|--------|-----------|
| gemma4-31b-mlx       | whole | 2     | 5/6         | 1/2       | 4/4      | 0            | 100        | 36.7    | 6974   | 0.652     |
| gemma4-31b-mlx       | chain | 2     | 6/6         | 2/2       | 4/4      | 1            | 100        | 157.4   | 33615  | 2.849     |
| muse-glimmer-30b-mlx | whole | 2     | 5/6         | 1/2       | 4/4      | 1            | 100        | 69.7    | 7924   | n/a       |
| muse-glimmer-30b-mlx | chain | 2     | 6/6         | 2/2       | 4/4      | 0            | 100        | 422.5   | 44799  | n/a       |

| Config               | Cases | Notes | Recall % | Precision % | Quoted % | Supported % |
|----------------------|-------|-------|----------|-------------|----------|-------------|
| gemma4-31b-mlx       | 2     | 87    | 93       | 31          | 100      | 94          |
| muse-glimmer-30b-mlx | 2     | 90    | 83       | 27          | 99       | 96          |

| Config               | Cases | Rebuild s | Inc s | Time % | Rebuild tok | Inc tok | Tok % | Rebuild Wh | Inc Wh | Energy % |
|----------------------|-------|-----------|-------|--------|-------------|---------|-------|------------|--------|----------|
| gemma4-31b-mlx       | 2     | 157.4     | 26.1  | 17     | 33615       | 8417    | 25    | 2.849      | 0.382  | 13       |
| muse-glimmer-30b-mlx | 2     | 422.5     | 116.3 | 28     | 44799       | 11629   | 26    | n/a        | n/a    | n/a      |

Holdout split (2 unseen manuscripts, 8 chapters):

| Config               | Mode  | Cases | Disconnects | Within-ch | Cross-ch | False alarms | Anchored % | Total s | Tokens | Energy Wh |
|----------------------|-------|-------|-------------|-----------|----------|--------------|------------|---------|--------|-----------|
| gemma4-31b-mlx       | whole | 2     | 4/6         | 2/2       | 2/4      | 1            | 100        | 23.7    | 5819   | 0.561     |
| gemma4-31b-mlx       | chain | 2     | 5/6         | 2/2       | 3/4      | 3            | 100        | 139.7   | 30244  | 3.067     |
| muse-glimmer-30b-mlx | whole | 2     | 6/6         | 2/2       | 4/4      | 0            | 100        | 68.2    | 7260   | n/a       |
| muse-glimmer-30b-mlx | chain | 2     | 6/6         | 2/2       | 4/4      | 1            | 100        | 408.6   | 42995  | n/a       |

| Config               | Cases | Notes | Recall % | Precision % | Quoted % | Supported % |
|----------------------|-------|-------|----------|-------------|----------|-------------|
| gemma4-31b-mlx       | 2     | 80    | 96       | 28          | 100      | 91          |
| muse-glimmer-30b-mlx | 2     | 85    | 96       | 26          | 99       | 99          |

| Config               | Cases | Rebuild s | Inc s | Time % | Rebuild tok | Inc tok | Tok % | Rebuild Wh | Inc Wh | Energy % |
|----------------------|-------|-----------|-------|--------|-------------|---------|-------|------------|--------|----------|
| gemma4-31b-mlx       | 2     | 139.7     | 23.2  | 17     | 30244       | 7408    | 24    | 3.067      | 0.493  | 16       |
| muse-glimmer-30b-mlx | 2     | 408.6     | 99.5  | 24     | 42995       | 10452   | 24    | n/a        | n/a    | n/a      |

Findings from the continuity chain evaluation:

* Chaining story notes into continuity checking closes the disconnect gap on
  local models. Across all four manuscripts, `muse-glimmer-30b-mlx` caught
  12/12 planted disconnects (4/4 within-chapter, 8/8 cross-chapter) with 1
  false alarm, up from 11/12 whole-manuscript; `gemma4-31b-mlx` rose from
  9/12 whole-manuscript to 11/12 (4/4 within-chapter, 7/8 cross-chapter,
  missing only `mentor-name` on holdout). Both models achieved 100% valid
  structured JSON across every extraction and check call and 100% verbatim
  anchored passages on findings.
* Whole-manuscript review scored higher here than on ADR 0010's 18,800-word
  `saltworks` draft because these four-chapter test manuscripts are 1,494 to
  2,011 words total and fit in an 8K context. Even at that length, chaining
  caught contradictions whole-manuscript review missed, and on a full-length
  book (past ADR 0012's 19,000-word single-turn reading limit), whole-book
  review cannot read the manuscript at once while per-chapter extraction and
  merged notes keep each model call bounded.
* Story-notes extraction is reliable and grounded. Both models achieved 96%
  recall on the unseen holdout manuscripts (94% overall for Gemma 4 31B, 88%
  for Muse Glimmer 30B), with 99% to 100% verbatim quotes and 93% to 97% of
  entries supported by their cited passage. Precision against `expectedNotes`
  reads 26% to 31% because `expectedNotes` lists only the 10 to 16 planted
  facts per manuscript while the extractor records 38 to 47 concrete facts
  across four chapters (about 10 to 12 per chapter, matching the prompt's 6
  to 14 target). Deterministic merging ran in 0.2 to 0.7 ms with zero model
  calls and preserved conflicting facts under canonical entity names.
* False alarms are the main remaining quality gap, especially on
  `gemma4-31b-mlx`. In chain mode, `gemma4-31b-mlx` raised 4 false alarms on
  the two coherent manuscripts (3 on holdout `lighthouse-coherent`, 1 on tune
  `orchard-coherent`), mostly misreading ordinary day-by-day progression
  (such as claiming Thursday, April 16 conflicts with Wednesday, April 15).
  `muse-glimmer-30b-mlx` held false alarms to 1 total (0 on tune, 1 on
  holdout, flagging stone stairway vs. concrete steps). False-alarm restraint
  therefore belonged in backlog 49's
  prompt tuning, and `muse-glimmer:30b-mlx` remains the stronger continuity
  reviewer.
* Full-book rebuilds are expensive; incremental updates make the chain
  practical. A full four-chapter rebuild took 4.9x the time, 5.0x the tokens,
  and 4.9x the energy of whole-manuscript review on `gemma4-31b-mlx` (297 s,
  63,859 tokens, and 5.92 Wh across four books, or about 74 s and 1.48 Wh per
  book), and 6.0x the time and 5.8x the tokens on `muse-glimmer-30b-mlx`
  (831 s and 87,794 tokens across four books, or about 208 s per book).
  Re-extracting and rechecking one changed chapter cut that to 17% of rebuild
  time, 25% of tokens, and 15% of energy on `gemma4-31b-mlx` (10 to 16 s and
  0.15 to 0.27 Wh per chapter) and 26% of rebuild time and 25% of tokens on
  `muse-glimmer-30b-mlx` (37 to 62 s per chapter). On a longer book of N
  chapters, incremental cost stays proportional to one chapter plus the
  compact merged notes rather than scaling linearly with full-book rebuilds.
* Single-chapter incremental rechecking misses some asymmetric cross-chapter
  contradictions. On `observatory-ch3`, both models caught
  `valley-station-place` during the incremental check of chapter 3 alone,
  while both missed `friday-wednesday-timing` until chapter 2 was also
  checked against chapter 3's updated notes. Rechecking only the edited
  chapter is fast, but catching every cross-chapter slip requires either
  also rechecking chapters that reference entities whose notes changed or
  running a wider sweep when idle on AC power.

### Pause-triggered background agents (2026-12-02)

[ADR 0011](./0011-background-agents-ux.md) ranks five pause-triggered
background agents first for backlog 35:
`Weak prose`, `Clarity`, `Open questions`, `Point of view and tense`, and
`Repetition`. Before backlog 35 builds them and tunes their prompts, the
`evals/` harness was extended with per-agent tasks, structured JSON schemas
constrained to each agent's finding kind, a verbatim `changedParagraph`
payload inside each scene, domain tagging (`fiction` versus
`technical-nonfiction`) so false alarms report separately by domain, and an
agent-aware judge prompt (`judge-agent.txt`, digest `f1c2ec317a66`, since
replaced by the per-dimension `judge-agent-*.txt` rubrics).

Forty synthetic cases (8 per agent: 4 tuning, 4 unseen holdout) were frozen
before running any model, each marking a verbatim changed paragraph inside
its scene:

* Planted fiction (20 cases, 40 planted issues total): two tuning scenes and
  two unseen holdout scenes per agent (260 to 390 words each), each with two
  planted issues (one inside the changed paragraph, one elsewhere in the
  scene).
* Coherent fiction controls (10 cases): `grafting` (533 words) on tuning and
  `cedar-kiln` (496 words) on holdout, where any finding is a false alarm.
* Reusable synthetic technical nonfiction controls (10 cases):
  `tech-storage-engine` (416 words, write-ahead log durability with headings,
  a table, and fenced JSON) on tuning and `tech-sync-protocol` (356 words,
  cursor-based delta sync with headings, a table, and fenced HTTP/JSON) on
  holdout, written so
  [backlog 63](../backlog/0063-remaining-background-agent-evals.md) reuses
  the same documents for the remaining ten Wave 1 agents.

One first prompt was written per agent with ADR 0011's explicit technical
nonfiction restraint and a 3-finding cap:
[weak-prose.txt](../../evals/prompts/weak-prose.txt) (`8885cce1c9f6`),
[clarity.txt](../../evals/prompts/clarity.txt) (`7d5dff7b58ac`),
[open-questions.txt](../../evals/prompts/open-questions.txt) (`17842d74c238`),
[pov-tense.txt](../../evals/prompts/pov-tense.txt) (`0c4cb268a730`), and
[repetition.txt](../../evals/prompts/repetition.txt) (`20486d134b22`).
All five agents ran directly on the reference macOS laptop (sampling system
power and energy via `ioreg`) on ADR 0010's review model
(`muse-glimmer-30b-mlx`) and its two closest 27B to 31B MLX challengers
(`gemma4-31b-mlx` and `qwen3.8-27b-mlx`) against the frozen committed cases
(digest `9a2c347b8c62`), and all 120 outputs were scored by
`judge-qwen3.8-flash-next`. Summaries are committed in
[2026-12-02-gemma4-31b-mlx-pause-agents-11d7.json](../../evals/results/2026-12-02-gemma4-31b-mlx-pause-agents-11d7.json),
[2026-12-02-muse-glimmer-30b-mlx-pause-agents-7810.json](../../evals/results/2026-12-02-muse-glimmer-30b-mlx-pause-agents-7810.json),
and
[2026-12-02-qwen3.8-27b-mlx-pause-agents-8713.json](../../evals/results/2026-12-02-qwen3.8-27b-mlx-pause-agents-8713.json).
Because item 45's cloud model
proxy was not yet running, no frontier cloud ceiling ran here; none of the
five agents failed on local models. In the tables below, `Coherent FA
findings` and `Tech NF FA findings` count individual false-alarm findings
(up to 3 per control case under the prompt cap), not cases.

Tuning split (20 cases, 4 per agent):

| Config               | Agent          | Cases | Valid | Anchored % | Planted | Coherent FA findings | Tech NF FA findings | Med s | Mean W | Med Wh | Judge |
|----------------------|----------------|-------|-------|------------|---------|----------------------|---------------------|-------|--------|--------|-------|
| gemma4-31b-mlx       | weak-prose     | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 5.8   | 59.0   | 0.0995 | 5.0   |
| gemma4-31b-mlx       | clarity        | 4     | 4/4   | 100        | 3/4     | 0                    | 0                   | 4.5   | 62.3   | 0.0862 | 5.0   |
| gemma4-31b-mlx       | open-questions | 4     | 4/4   | 100        | 4/4     | 1                    | 0                   | 5.9   | 65.3   | 0.1114 | 4.6   |
| gemma4-31b-mlx       | pov-tense      | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 4.6   | 59.5   | 0.0767 | 5.0   |
| gemma4-31b-mlx       | repetition     | 4     | 4/4   | 100        | 3/4     | 0                    | 0                   | 3.1   | 64.2   | 0.0556 | 5.0   |
| muse-glimmer-30b-mlx | weak-prose     | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 20.2  | 54.1   | 0.3115 | 5.0   |
| muse-glimmer-30b-mlx | clarity        | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 24.8  | 44.5   | 0.2916 | 4.9   |
| muse-glimmer-30b-mlx | open-questions | 4     | 4/4   | 100        | 4/4     | 3                    | 0                   | 18.0  | 52.3   | 0.2715 | 4.6   |
| muse-glimmer-30b-mlx | pov-tense      | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 19.8  | 51.5   | 0.2882 | 5.0   |
| muse-glimmer-30b-mlx | repetition     | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 30.0  | 48.3   | 0.4126 | 4.9   |
| qwen3.8-27b-mlx      | weak-prose     | 4     | 4/4   | 100        | 3/4     | 0                    | 0                   | 35.0  | 3.6    | 0.0257 | 5.0   |
| qwen3.8-27b-mlx      | clarity        | 4     | 4/4   | 100        | 3/4     | 0                    | 0                   | 54.4  | 48.9   | 0.7399 | 5.0   |
| qwen3.8-27b-mlx      | open-questions | 4     | 4/4   | 100        | 3/4     | 3                    | 0                   | 56.2  | 20.6   | 0.3317 | 4.8   |
| qwen3.8-27b-mlx      | pov-tense      | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 18.8  | 5.4    | 0.0113 | 5.0   |
| qwen3.8-27b-mlx      | repetition     | 4     | 4/4   | 100        | 4/4     | 1                    | 0                   | 21.8  | 2.4    | 0.0015 | 4.4   |

Tuning five-agent rollup:

| Config               | Agents | Cases | Valid | Anchored % | Planted | Coherent FA findings | Tech NF FA findings | Pause s | Mean W | Pause Wh | Judge |
|----------------------|--------|-------|-------|------------|---------|----------------------|---------------------|---------|--------|----------|-------|
| gemma4-31b-mlx       | 5      | 20    | 20/20 | 100        | 18/20   | 1                    | 0                   | 23.8    | 62.1   | 0.4293   | 4.9   |
| muse-glimmer-30b-mlx | 5      | 20    | 20/20 | 100        | 20/20   | 3                    | 0                   | 112.8   | 50.1   | 1.5755   | 4.9   |
| qwen3.8-27b-mlx      | 5      | 20    | 20/20 | 100        | 17/20   | 4                    | 0                   | 186.2   | 16.2   | 1.1100   | 4.8   |

Holdout split (20 unseen cases, 4 per agent):

| Config               | Agent          | Cases | Valid | Anchored % | Planted | Coherent FA findings | Tech NF FA findings | Med s | Mean W | Med Wh | Judge |
|----------------------|----------------|-------|-------|------------|---------|----------------------|---------------------|-------|--------|--------|-------|
| gemma4-31b-mlx       | weak-prose     | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 7.5   | 56.9   | 0.1200 | 5.0   |
| gemma4-31b-mlx       | clarity        | 4     | 4/4   | 100        | 3/4     | 0                    | 0                   | 4.0   | 67.3   | 0.0767 | 4.7   |
| gemma4-31b-mlx       | open-questions | 4     | 4/4   | 100        | 2/4     | 0                    | 0                   | 5.2   | 61.7   | 0.0910 | 5.0   |
| gemma4-31b-mlx       | pov-tense      | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 4.7   | 60.3   | 0.0792 | 5.0   |
| gemma4-31b-mlx       | repetition     | 4     | 4/4   | 100        | 4/4     | 1                    | 0                   | 5.2   | 64.2   | 0.0935 | 4.3   |
| muse-glimmer-30b-mlx | weak-prose     | 4     | 4/4   | 100        | 4/4     | 3                    | 0                   | 19.7  | 51.0   | 0.2749 | 4.6   |
| muse-glimmer-30b-mlx | clarity        | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 25.9  | 45.3   | 0.3284 | 5.0   |
| muse-glimmer-30b-mlx | open-questions | 4     | 4/4   | 89         | 4/4     | 3                    | 0                   | 24.9  | 51.7   | 0.3508 | 4.5   |
| muse-glimmer-30b-mlx | pov-tense      | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 23.5  | 47.4   | 0.3145 | 5.0   |
| muse-glimmer-30b-mlx | repetition     | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 22.5  | 41.4   | 0.2310 | 5.0   |
| qwen3.8-27b-mlx      | weak-prose     | 4     | 4/4   | 100        | 4/4     | 2                    | 0                   | 50.1  | 20.3   | 0.1036 | 4.5   |
| qwen3.8-27b-mlx      | clarity        | 4     | 4/4   | 100        | 3/4     | 0                    | 0                   | 53.5  | 49.5   | 0.7087 | 4.7   |
| qwen3.8-27b-mlx      | open-questions | 4     | 4/4   | 100        | 3/4     | 2                    | 0                   | 34.7  | 25.1   | 0.1679 | 4.0   |
| qwen3.8-27b-mlx      | pov-tense      | 4     | 4/4   | 100        | 4/4     | 0                    | 0                   | 20.4  | 7.5    | 0.0576 | 5.0   |
| qwen3.8-27b-mlx      | repetition     | 4     | 4/4   | 100        | 4/4     | 2                    | 0                   | 18.6  | 17.6   | 0.0853 | 4.4   |

Holdout five-agent rollup:

| Config               | Agents | Cases | Valid | Anchored % | Planted | Coherent FA findings | Tech NF FA findings | Pause s | Mean W | Pause Wh | Judge |
|----------------------|--------|-------|-------|------------|---------|----------------------|---------------------|---------|--------|----------|-------|
| gemma4-31b-mlx       | 5      | 20    | 20/20 | 100        | 17/20   | 1                    | 0                   | 26.7    | 62.1   | 0.4604   | 4.8   |
| muse-glimmer-30b-mlx | 5      | 20    | 20/20 | 97         | 20/20   | 6                    | 0                   | 116.6   | 47.4   | 1.4997   | 4.8   |
| qwen3.8-27b-mlx      | 5      | 20    | 20/20 | 100        | 18/20   | 6                    | 0                   | 177.3   | 24.0   | 1.1232   | 4.5   |

Fiction-only cost per pause (excluding empty technical nonfiction skips,
median across the 6 fiction scenes per agent; `qwen3.8-27b-mlx` power
telemetry dropped intermittently on 21 of 40 cases during its 40-minute run,
so its Wh figures below understate draw on agents after `clarity`):

| Config               | Weak prose s / Wh | Clarity s / Wh | Open questions s / Wh | POV and tense s / Wh | Repetition s / Wh | 5-agent fiction sum | Tech NF median s / Wh |
|----------------------|-------------------|----------------|-----------------------|----------------------|-------------------|---------------------|-----------------------|
| gemma4-31b-mlx       | 8.6 / 0.154       | 5.0 / 0.095    | 6.4 / 0.121           | 5.5 / 0.092          | 4.9 / 0.088       | 30.3 s / 0.550 Wh   | 2.9 / 0.048           |
| muse-glimmer-30b-mlx | 23.1 / 0.345      | 31.5 / 0.376   | 23.0 / 0.329          | 22.1 / 0.322         | 27.4 / 0.342      | 127.0 s / 1.714 Wh  | 5.2 / 0.071           |
| qwen3.8-27b-mlx      | 49.3 / 0.103*     | 60.8 / 0.817   | 49.5 / 0.412*         | 20.6 / 0.058*        | 21.8 / 0.078*     | 202.0 s / 1.467 Wh* | 4.7 / 0.004*          |

Feasibility verdict and findings (individual agents fit short pauses; five
sequential passes total 30.3 s on `gemma4:31b-mlx` and need grouping or
budgets in backlog 35 to finish inside 20 s):

| Agent                   | Verdict  | Provisional model | Fiction cost (med s / Wh) | Individual fit and tuning notes for backlog 35                                                                                |
|-------------------------|----------|-------------------|---------------------------|-------------------------------------------------------------------------------------------------------------------------------|
| Weak prose              | Feasible | `gemma4:31b-mlx`  | 8.6 s / 0.154 Wh          | Fits individually (8/8 planted, 0 FA findings, 5.0 judge); test grouping with other prose passes to fit full pass under 20 s. |
| Clarity                 | Feasible | `gemma4:31b-mlx`  | 5.0 s / 0.095 Wh          | Fits individually (6/8 planted, 0 FA findings, 4.7 holdout judge); both misses were outside changed paragraph; tune scope.    |
| Open questions          | Feasible | `gemma4:31b-mlx`  | 6.4 s / 0.121 Wh          | Fits individually (6/8 planted, 1 coherent FA finding, 5.0 holdout judge); tune restraint on closed scenes and recall.        |
| Point of view and tense | Feasible | `gemma4:31b-mlx`  | 5.5 s / 0.092 Wh          | Fits individually (8/8 planted, 0 FA findings, 5.0 judge); strongest candidate to run first or bundle with `Weak prose`.      |
| Repetition              | Feasible | `gemma4:31b-mlx`  | 4.9 s / 0.088 Wh          | Fits individually (7/8 planted, 1 coherent FA finding, 4.3 holdout judge); tune scene-wide opening checks and restraint.      |

* All five pause-triggered agents are feasible on local models; none is
  deferred for quality or cost. Every model returned 100% valid structured
  JSON (40/40 each). `gemma4:31b-mlx` and `qwen3.8:27b-mlx` anchored 100% of
  quotes across all 40 cases, while `muse-glimmer:30b-mlx` anchored 100% on
  tune and 97% on holdout (1 unanchored quote on `oq-cedar-kiln-coherent`).
* `gemma4:31b-mlx` is provisionally selected for short-pause background
  review primarily for latency, energy, and single-model residency, subject
  to confirmation in backlog 35's
  prompt sweep and backlog 65's
  multi-trial runs. On fiction, `gemma4:31b-mlx` ran 4.2x faster (30.3 s
  vs. 127.0 s) at 3.1x lower energy (0.550 Wh vs. 1.714 Wh) than
  `muse-glimmer:30b-mlx`, kept conversation and pause review on one resident
  model (18.3 GB, avoiding two-model GPU switching on rapid pauses), held
  coherent fiction false alarms to 2 findings across 2 of 10 coherent cases
  (vs. 9 findings across 3 of 10 on `muse-glimmer:30b-mlx` and 10 findings
  across 5 of 10 on `qwen3.8:27b-mlx`), and caught 19/20 planted issues
  inside the changed paragraph (35/40 overall). Because this baseline is a
  single trial on 2 planted cases and 2 controls per agent per split, and
  `muse-glimmer:30b-mlx` caught 40/40 planted issues while tying overall
  judge quality (4.9 tune, 4.8 holdout) and outscoring `gemma4:31b-mlx` per
  agent on holdout `clarity` (5.0 vs. 4.7) and `repetition` (5.0 vs. 4.3)
  under a judge that favors restraint (addressed in
  [per-dimension judge calibration](#per-dimension-judge-calibration-2026-12-03)), the
  pause-model split stays provisional while `muse-glimmer:30b-mlx` remains
  the default for slower chapter-settled review (`Story notes` and
  `Continuity check`).
* Technical nonfiction false alarms were 0 findings across all 10 technical
  nonfiction cases on every model across all five agents. Explicit prompt
  restraint kept every agent completely silent on both `tech-storage-engine`
  (tune) and `tech-sync-protocol` (holdout). Even so, empty model calls
  still cost 2.9 to 5.2 s and 0.048 to 0.071 Wh each on `gemma4:31b-mlx` and
  `muse-glimmer:30b-mlx`, so [ADR 0011](./0011-background-agents-ux.md)'s
  zero-cost structural quietness gates remain worth building in backlog 35
  to avoid wasted GPU bursts on technical documents.
* Fit with ADR 0011's short-pause trigger is only partially met for
  sequential passes. On `gemma4:31b-mlx`, each individual agent finishes in
  4.9 to 8.6 s (0.088 to 0.154 Wh) on fiction, so streaming per-agent SSE
  findings delivers the first findings well within
  [ADR 0012](./0012-pair-writing-experience.md)'s 20 s AC target. However,
  running all five sequentially takes 30.3 s and 0.550 Wh on fiction (~0.8%
  of a 72 Wh battery per full five-agent pass), so the later agents miss
  ADR 0012's 20 s target and staying inside ADR 0011's 10% battery duty
  cycle requires at least about 5.1 minutes between full five-agent
  sequential passes. Neither `muse-glimmer:30b-mlx` (22.1 to 31.5 s per
  agent; 127.0 s and 1.714 Wh total) nor `qwen3.8:27b-mlx` (20.6 to 60.8 s
  per agent; 202.0 s total) fits even one agent cleanly inside 20 s.
  Backlog 35 must therefore sweep grouped passes against separate passes and
  set per-agent latency budgets on `gemma4:31b-mlx` to bring full five-agent
  completion inside 20 s without losing precision.
* `Open questions` carried the highest coherent-fiction false-alarm risk
  (6 false-alarm findings across the two coherent controls on
  `muse-glimmer:30b-mlx`, hitting the 3-finding cap on both; 5 findings on
  `qwen3.8:27b-mlx`; and 1 finding on `gemma4:31b-mlx`), because models
  invent speculative questions even on resolved scenes. Backlog 35's prompt
  sweep should include negative worked examples for `Open questions` and
  tighter restraint wording so closed scenes stay quiet.
* Ceiling and case-design notes for
  backlog 68 and
  backlog 35: the first-pass planted issues are deliberately clear-cut (for
  example, stacked filler adjectives in `wp-bakery-dawn`), pushing JSON
  validity, anchoring, and technical nonfiction silence near ceiling and
  leaving limited headroom to separate models on subtle prose craft. In
  addition, the two unattributed-dialogue clarity cases (`cl-tea-parlor` and
  `cl-night-dispatch`) place a five-line dialogue exchange in
  `changedParagraph` rather than a single prose paragraph. Backlog 68 should
  graduate these baseline checks into the regression suite and add subtler
  capability cases, while backlog 35 should watch for saturation when
  tuning prompts.

### Pause-agent prompt sweep (2026-12-03)

Starting from item 48's five baseline prompts on the frozen 40-case suite
(20 tuning, 20 unseen holdout), backlog 35 swept variants strictly on the
`tune` split across four dimensions:

* Separate passes per agent versus a single combined five-agent pass
  (`pause-combined`, `pause-combined-tight`, `pause-combined-focused`) to
  test whether grouping closes the gap to
  [ADR 0012](./0012-pair-writing-experience.md)'s 20 s full-pass AC target.
* Worked examples of both a strong finding and a false alarm (including
  resolved fiction for `Open questions` and intentional callbacks to earlier
  dialogue for `Repetition`), plus an explicit instruction to inspect both
  the changed paragraph and the surrounding scene.
* Tighter finding caps and stronger restraint wording (cap 2 versus cap 3 on
  separate passes; cap 3 total versus cap 5 / at most 2 per kind on combined
  passes, paired with ADR 0011's service-side 3-per-scene and 6-per-chapter
  density caps).
* Brief reasoning before a pass: enabling `think: true` on `gemma4:31b-mlx`
  (which offers only boolean `[false, true]` with no `"low"` level) produced
  200 to 750+ thinking words per call and stalled beyond several minutes on
  a single control case, making it unusable for short pauses. Testing
  `muse-glimmer:30b-mlx` with its native `think: "low"` level on
  `pause-combined-focused` achieved 0 false alarms and 100% anchoring on
  `tune`, but dropped to 16/20 planted recall at 28.2 s median fiction time
  (659 median output tokens), still missing the 20 s AC target even in a
  single pass.

Two finalists advanced from `tune` to a single unseen `holdout` run on
`gemma4:31b-mlx`, scored by `judge-qwen3.8-flash-next`, alongside the
end-to-end `ServiceRuntime` run through `writer-server`'s
`POST /api/v1/documents/{documentId}/reviews` SSE endpoint. Summaries are
committed in
[2026-12-03-gemma4-31b-mlx-pause-agents-75d3.json](../../evals/results/2026-12-03-gemma4-31b-mlx-pause-agents-75d3.json)
(`pause-combined-focused`, tune),
[2026-12-03-gemma4-31b-mlx-pause-agents-3422.json](../../evals/results/2026-12-03-gemma4-31b-mlx-pause-agents-3422.json)
(`pause-combined-focused`, holdout),
[2026-12-03-gemma4-31b-mlx-pause-agents-ba88.json](../../evals/results/2026-12-03-gemma4-31b-mlx-pause-agents-ba88.json)
(separate finalist, tune),
[2026-12-03-gemma4-31b-mlx-pause-agents-5f4e.json](../../evals/results/2026-12-03-gemma4-31b-mlx-pause-agents-5f4e.json)
(separate finalist, holdout), and
[2026-12-03-service-gemma4-31b-mlx-pause-agents-b255.json](../../evals/results/2026-12-03-service-gemma4-31b-mlx-pause-agents-b255.json)
(`service-gemma4-31b-mlx` end-to-end through `writer-server`, tune and
holdout).

Tuning split comparison on `gemma4:31b-mlx` (20 cases, 4 per agent):

| Variant                     | Mode            | Prompt digest(s) | Valid | Anchored % | Planted | Coherent FA | Tech NF FA | Full-pass fiction med s | Med out tok | Judge |
|-----------------------------|-----------------|------------------|-------|------------|---------|-------------|------------|-------------------------|-------------|-------|
| Baseline (item 48)          | 5 separate      | 5 prompts        | 20/20 | 100        | 18/20   | 1           | 0          | 30.3 (sum of 5)         | 173 / call  | 4.9   |
| Finalist separate focused   | 5 separate      | 5 prompts        | 20/20 | 100        | 20/20   | 0           | 0          | 37.3 (sum of 5)         | 186 / call  | 5.0   |
| Finalist combined (chosen)  | 1 combined      | `f0900ff22d82`   | 20/20 | 100        | 19/20   | 0           | 0          | 8.3 (single pass)       | 217 total   | 5.0   |
| Service end-to-end (`b255`) | `writer-server` | `f0900ff22d82`   | 20/20 | 100        | 19/20   | 0           | 0          | 8.0 (single pass)       | 329 total   | 5.0   |

Unseen holdout split comparison on `gemma4:31b-mlx` (20 cases, 4 per agent):

| Variant                     | Mode            | Prompt digest(s) | Valid | Anchored % | Planted | Coherent FA | Tech NF FA | Full-pass fiction med s | Med out tok | Judge |
|-----------------------------|-----------------|------------------|-------|------------|---------|-------------|------------|-------------------------|-------------|-------|
| Baseline (item 48)          | 5 separate      | 5 prompts        | 20/20 | 100        | 17/20   | 1           | 0          | 30.3 (sum of 5)         | 199 / call  | 4.8   |
| Finalist separate focused   | 5 separate      | 5 prompts        | 20/20 | 100        | 18/20   | 1           | 0          | 39.0 (sum of 5)         | 209 / call  | 4.9   |
| Finalist combined (chosen)  | 1 combined      | `f0900ff22d82`   | 20/20 | 100        | 17/20   | 0           | 0          | 6.8 (single pass)       | 200 total   | 4.9   |
| Service end-to-end (`b255`) | `writer-server` | `f0900ff22d82`   | 20/20 | 100        | 18/20   | 0           | 0          | 8.2 (single pass)       | 344 total   | 4.9   |

In the `b255` rows above, `Med out tok` (329 tune, 344 holdout) covers only
cases that emitted at least one finding, because `ServiceRuntime.review_case`
reads token counts from `GET /api/v1/findings/{findingId}/audit` and silent
controls persist no finding audit record; direct runs include silent controls
(`{"findings":[]}`) in their medians (217 tune, 200 holdout).

Per-agent holdout breakdown for the chosen combined prompt
(`pause-combined-focused`, `f0900ff22d82`) on `gemma4:31b-mlx` (direct
`3422` and through `writer-server` `b255`):

| Agent          | Direct planted | Direct FA (coh / tech) | Direct judge | Service planted | Service FA (coh / tech) | Service judge |
|----------------|----------------|------------------------|--------------|-----------------|-------------------------|---------------|
| weak-prose     | 4/4            | 0 / 0                  | 5.0          | 4/4             | 0 / 0                   | 5.0           |
| clarity        | 3/4            | 0 / 0                  | 4.8          | 4/4             | 0 / 0                   | 4.8           |
| open-questions | 2/4            | 0 / 0                  | 4.8          | 2/4             | 0 / 0                   | 4.9           |
| pov-tense      | 4/4            | 0 / 0                  | 5.0          | 4/4             | 0 / 0                   | 5.0           |
| repetition     | 4/4            | 0 / 0                  | 5.0          | 4/4             | 0 / 0                   | 5.0           |

Decision from the sweep:

* Confirm `gemma4:31b-mlx` as `WRITER_PAUSE_REVIEW_MODEL` and ship
  [pause-combined-focused.txt](../../service/prompts/pause-combined-focused.txt)
  (`f0900ff22d82`) for all five pause-triggered agents. Combining all five
  agents into one schema-constrained pass cuts full-pass fiction latency
  from 30.3 s to 6.8 s on holdout (8.3 s on tune), cuts energy by ~3.5x to
  4x per pause, holds coherent fiction and technical nonfiction false alarms
  at 0/20 across both splits, keeps 100% verbatim quote anchoring, and
  improves judge quality to 5.0 on tune and 4.9 on holdout.
* Through `writer-server`, ADR 0011's zero-cost structural quietness gate
  short-circuited `pov-tense` on both technical nonfiction controls in 0.00
  to 0.02 s with zero GPU calls while preserving 37/40 planted recall
  (19/20 tune, 18/20 holdout), 0 false alarms, and 5.0 tune / 4.9 holdout
  judge scores.
* Keep `weak-prose-examples` (`04ce18866a2d`), `clarity-examples`
  (`61816e9c52f6`), `open-questions-examples` (`7e4f23804a0c`),
  `pov-tense-examples` (`4bc73cee32bf`), and `repetition-focused`
  (`d70002e24294`) committed in `evals/prompts/` as the separate-pass
  finalists alongside item 48's baselines for future model comparisons.
* None of the five agents is deferred; `Open questions` holdout recall
  (2/4 on the combined pass vs. 3/4 on the separate pass) remains the main
  quality gap to re-measure under backlog 65's
  multi-trial runs and
  backlog 68's
  harder capability cases.

### Per-dimension judge calibration (2026-12-03)

To address the judge-versus-maintainer mismatch recorded in the initial survey
(where the combined judge rewarded brevity and restraint, saturated
conversation outputs at 5, undervalued review coverage, skipped `continuity`
runs, and used a single Qwen-family model), the harness replaced the three
monolithic judge templates with fifteen isolated per-dimension rubrics under
[evals/prompts/](../../evals/prompts/) (`judge-conversation-*.txt`,
`judge-review-*.txt`, `judge-agent-*.txt`, and `judge-continuity-*.txt`),
scoring one criterion per call with concrete 1 to 5 behavioral anchors and an
`unknown` escape hatch, extended `judge` and `report` to `continuity` runs
and multi-judge agreement, added cross-family local judge configs
(`judge-gpt-oss-120b` and `judge-mistral-medium-3.5`), and added
`calibrate export` / `calibrate score` for lightweight blind spot-checks
under ignored `.local/evals/calibration/`.

A first dual-judge calibration pass ran current conversation
(`conv-harbor-improve`), planted review (`review-harbor`), clean-prose
control (`review-grafting-coherent`), and continuity
(`continuity-bellfoundry`, `whole` and `chain`) outputs across
`gemma4-31b-mlx-grounded`, `muse-glimmer-30b-mlx-sharp`,
`qwen3.8-27b-mlx-concise`, and `gemma4-31b-mlx`, scoring all 11 outputs with
both `judge-qwen3.8-flash-next` (Qwen family) and `judge-gpt-oss-120b`
(non-Qwen `gpt-oss` family). Sanitized summaries are committed in
[2026-12-03-gemma4-31b-mlx-grounded-49ea.json](../../evals/results/2026-12-03-gemma4-31b-mlx-grounded-49ea.json),
[2026-12-03-muse-glimmer-30b-mlx-sharp-e8dc.json](../../evals/results/2026-12-03-muse-glimmer-30b-mlx-sharp-e8dc.json),
[2026-12-03-qwen3.8-27b-mlx-concise-10a9.json](../../evals/results/2026-12-03-qwen3.8-27b-mlx-concise-10a9.json),
and
[2026-12-03-gemma4-31b-mlx-continuity-3b03.json](../../evals/results/2026-12-03-gemma4-31b-mlx-continuity-3b03.json).

Per-dimension judge scores across the calibration sample:

| Config                     | Task               | Judge                    | Family      | Items | Usefulness | Grounding | Restraint | Coverage | Mean | Unknowns        |
|----------------------------|--------------------|--------------------------|-------------|-------|------------|-----------|-----------|----------|------|-----------------|
| gemma4-31b-mlx             | continuity (chain) | judge-gpt-oss-120b       | gpt-oss     | 1     | 5.0        | 5.0       | 5.0       | 5.0      | 5.0  | 0               |
| gemma4-31b-mlx             | continuity (chain) | judge-qwen3.8-flash-next | qwen        | 1     | 5.0        | 5.0       | 5.0       | 4.0      | 4.8  | 0               |
| gemma4-31b-mlx             | continuity (whole) | judge-gpt-oss-120b       | gpt-oss     | 1     | 5.0        | 5.0       | 5.0       | 5.0      | 5.0  | 0               |
| gemma4-31b-mlx             | continuity (whole) | judge-qwen3.8-flash-next | qwen        | 1     | 5.0        | 5.0       | 5.0       | 5.0      | 5.0  | 0               |
| gemma4-31b-mlx-grounded    | conversation       | judge-gpt-oss-120b       | gpt-oss     | 1     | 3.0        | 5.0       | 5.0       | n/a      | 4.3  | 0               |
| gemma4-31b-mlx-grounded    | conversation       | judge-qwen3.8-flash-next | qwen        | 1     | 3.0        | 4.0       | 5.0       | n/a      | 4.0  | 0               |
| gemma4-31b-mlx-grounded    | review             | judge-gpt-oss-120b       | gpt-oss     | 2     | 3.0        | 5.0       | 4.0       | 5.0      | 4.1  | 1 (grounding:1) |
| gemma4-31b-mlx-grounded    | review             | judge-qwen3.8-flash-next | qwen        | 2     | 4.5        | 5.0       | 4.5       | 5.0      | 4.8  | 1 (grounding:1) |
| muse-glimmer-30b-mlx-sharp | conversation       | judge-gpt-oss-120b       | gpt-oss     | 1     | 4.0        | 5.0       | 5.0       | n/a      | 4.7  | 0               |
| muse-glimmer-30b-mlx-sharp | conversation       | judge-qwen3.8-flash-next | qwen        | 1     | 3.0        | 5.0       | 5.0       | n/a      | 4.3  | 0               |
| muse-glimmer-30b-mlx-sharp | review             | judge-gpt-oss-120b       | gpt-oss     | 2     | 5.0        | 5.0       | 5.0       | 4.0      | 4.8  | 0               |
| muse-glimmer-30b-mlx-sharp | review             | judge-qwen3.8-flash-next | qwen        | 2     | 3.0        | 4.5       | 2.5       | 4.5      | 3.6  | 0               |
| qwen3.8-27b-mlx-concise    | conversation       | judge-gpt-oss-120b       | gpt-oss     | 1     | 4.0        | 5.0       | 5.0       | n/a      | 4.7  | 0               |
| qwen3.8-27b-mlx-concise    | conversation       | judge-qwen3.8-flash-next | qwen (same) | 1     | 4.0        | 5.0       | 4.0       | n/a      | 4.3  | 0               |
| qwen3.8-27b-mlx-concise    | review             | judge-gpt-oss-120b       | gpt-oss     | 2     | 5.0        | 5.0       | 5.0       | 4.0      | 4.8  | 0               |
| qwen3.8-27b-mlx-concise    | review             | judge-qwen3.8-flash-next | qwen (same) | 2     | 4.0        | 5.0       | 3.0       | 4.5      | 4.1  | 0               |

Inter-judge agreement (`judge-gpt-oss-120b` vs. `judge-qwen3.8-flash-next`,
40 numeric pairs plus 1 shared `unknown` abstention):

| Judge A            | Judge B                  | Dimension  | Pairs | Unknowns | Exact % | Adj (+/-1) % | Spearman | MAE  | Bias (A-B) |
|--------------------|--------------------------|------------|-------|----------|---------|--------------|----------|------|------------|
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | usefulness | 11    | 0        | 45%     | 73%          | 0.08     | 1.09 | +0.36      |
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | grounding  | 10    | 1        | 80%     | 100%         | n/a      | 0.20 | +0.20      |
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | restraint  | 11    | 0        | 45%     | 73%          | 0.11     | 1.00 | +0.82      |
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | coverage   | 8     | 0        | 62%     | 100%         | 0.75     | 0.38 | -0.12      |
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | all        | 40    | 1        | 57%     | 85%          | 0.30     | 0.70 | +0.35      |

Family self-preference check (`Bias = judge-gpt-oss-120b - judge-qwen3.8-flash-next`):

| Judge A            | Judge B                  | Family relation                         | Pairs | Unknowns | Exact % | Adj (+/-1) % | MAE  | Bias (A-B) |
|--------------------|--------------------------|-----------------------------------------|-------|----------|---------|--------------|------|------------|
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | cross-family                            | 29    | 1        | 59%     | 86%          | 0.69 | +0.28      |
| judge-gpt-oss-120b | judge-qwen3.8-flash-next | same as judge-qwen3.8-flash-next (qwen) | 11    | 0        | 55%     | 82%          | 0.73 | +0.55      |

Calibration findings on coverage versus restraint and judge behavior:

* Separating `coverage` from `restraint` directly resolves the earlier
  blind-scoring tension on planted reviews (`review-harbor`, where all three
  models caught 2/2 planted issues): `muse-glimmer-30b-mlx-sharp`'s 5-finding
  review now scores `coverage = 5` from both judges rather than having its
  coverage buried under a restraint penalty, while `judge-qwen3.8-flash-next`
  transparently separates the extra findings as `restraint = 3` (versus `4`
  on Gemma 4's 3 findings and Qwen's 2 findings).
* Tightening the conversation `usefulness` rubric (reserving 5 for standout
  editorial insight rather than mere competence) stopped the ceiling
  saturation seen in the initial survey: on `conv-harbor-improve`, both
  judges spread scores across 3 and 4 and ranked `qwen3.8-27b-mlx-concise`
  first (`usefulness = 4`, vs. `3` on `gemma4-31b-mlx-grounded`), matching
  the maintainer's 2026-11-23 blind ranking.
* The `unknown` escape hatch worked cleanly on silent reviews: when
  `gemma4-31b-mlx-grounded` returned `(no findings)` on the coherent control
  `review-grafting-coherent`, both judges abstained with
  `grounding = unknown` rather than inflating grounding with a vacuous 5.
* On `continuity-bellfoundry`, `judge-qwen3.8-flash-next` distinguished
  `whole` (6/6 planted disconnects, `coverage = 5`) from `chain` (5/6
  planted disconnects, `coverage = 4`) while keeping `usefulness`,
  `grounding`, and `restraint` at 5; `judge-gpt-oss-120b` scored both 5.
* Cross-family comparison exposed a clear secondary-judge bias rather than
  Qwen self-preference: `judge-qwen3.8-flash-next` did not inflate scores
  for `qwen3.8-27b-mlx-concise` (it scored Qwen stricter than
  `judge-gpt-oss-120b` did, `Bias = +0.55` vs. `+0.28` cross-family),
  whereas `judge-gpt-oss-120b` systematically favored non-empty reviews
  (`restraint` bias `+0.82`), even scoring `(no findings)` on the clean
  control `usefulness = 1` despite the rubric's explicit clean-draft anchor.
  `judge-qwen3.8-flash-next` therefore remains the primary local judge, with
  `judge-gpt-oss-120b` (and later cloud frontier judges once backlog 45
  lands) serving as a cross-family audit check where `grounding` (100%
  adjacent, MAE 0.20) and `coverage` (100% adjacent, Spearman 0.75, MAE
  0.38) agree tightly.
* A blind 11-item calibration sheet was exported locally with
  `calibrate export`, and the maintainer opted not to hand-score synthetic
  prose during this pass because manual synthetic grading remains too
  time-consuming. The `calibrate export` / `calibrate score` workflow stays
  ready for targeted spot-checks whenever rubrics or new agent families
  change, as [evals/README.md](../../evals/README.md#calibration-cadence)
  documents, while primary human preference stays in in-app comparisons in
  backlog 55.

### Timeline and continuity prompt tuning (2026-12-04)

Because backlog 49 shipped ahead of
[backlog 63](../backlog/0063-remaining-background-agent-evals.md), `evals/`
added six synthetic timeline cases (two two-chapter fiction tuning cases,
`timeline-salt-canal` and `timeline-winter-mail`; two unseen two-chapter
fiction holdout cases, `timeline-harvest-orchard` and `timeline-cliff-signal`;
and item 48's two technical nonfiction controls,
`timeline-tech-storage-engine` and `timeline-tech-sync-protocol`) plus two
technical nonfiction continuity controls (`continuity-tech-storage-engine` on
tune and `continuity-tech-sync-protocol` on holdout) to measure prompt-level
false alarms for story notes, timeline, and continuity before ADR 0011's
zero-cost structural quietness gate runs.

Starting from item 56's baseline `story-notes` (`139258aabb5b`) and
`continuity` (`c22bff24c360`) prompts and a first `timeline` prompt
(`5be018836624`), tuning on the `tune` split established two improvements:

* Carrying the chapter's established day and calendar date into each timeline
  entry's `when` field alongside subsequent clock times (`timeline-focused`,
  `f01d24ddbffe`) raised tune timeline recall from 12/14 (85.7%) to 14/14
  (100%) on both `gemma4-31b-mlx` and `muse-glimmer-30b-mlx` with 100%
  verbatim quote anchoring.
* Adding explicit technical nonfiction restraint (`story-notes-focused`,
  `a7c6944a9f95`; `timeline-focused`, `f01d24ddbffe`; `continuity-focused`,
  `ff05b68c6d2a`) and explicit non-contradiction examples to
  `continuity-focused` (reading both merged `{{story_notes}}` and
  `{{timeline}}`) held technical nonfiction false alarms to 0 across all three
  agents on both splits.

Committed summaries:
[2026-12-04-gemma4-31b-mlx-cf5c.json](../../evals/results/2026-12-04-gemma4-31b-mlx-cf5c.json)
(baseline `timeline`, tune),
[2026-12-04-muse-glimmer-30b-mlx-8174.json](../../evals/results/2026-12-04-muse-glimmer-30b-mlx-8174.json)
(baseline `timeline`, tune),
[2026-12-04-gemma4-31b-mlx-timeline-focused-62db.json](../../evals/results/2026-12-04-gemma4-31b-mlx-timeline-focused-62db.json)
and
[2026-12-04-muse-glimmer-30b-mlx-timeline-focused-334c.json](../../evals/results/2026-12-04-muse-glimmer-30b-mlx-timeline-focused-334c.json)
(`timeline-focused`, tune),
[2026-12-04-gemma4-31b-mlx-timeline-focused-b96f.json](../../evals/results/2026-12-04-gemma4-31b-mlx-timeline-focused-b96f.json)
and
[2026-12-04-muse-glimmer-30b-mlx-timeline-focused-13d2.json](../../evals/results/2026-12-04-muse-glimmer-30b-mlx-timeline-focused-13d2.json)
(`timeline-focused`, holdout),
[2026-12-04-gemma4-31b-mlx-continuity-story-notes-focused-continuity-focused-6ce5.json](../../evals/results/2026-12-04-gemma4-31b-mlx-continuity-story-notes-focused-continuity-focused-6ce5.json)
and
[2026-12-04-muse-glimmer-30b-mlx-continuity-story-notes-focused-continuity-focused-e160.json](../../evals/results/2026-12-04-muse-glimmer-30b-mlx-continuity-story-notes-focused-continuity-focused-e160.json)
(tuned chain, tune), and
[2026-12-04-gemma4-31b-mlx-continuity-story-notes-focused-continuity-focused-2ce7.json](../../evals/results/2026-12-04-gemma4-31b-mlx-continuity-story-notes-focused-continuity-focused-2ce7.json)
and
[2026-12-04-muse-glimmer-30b-mlx-continuity-story-notes-focused-continuity-focused-b768.json](../../evals/results/2026-12-04-muse-glimmer-30b-mlx-continuity-story-notes-focused-continuity-focused-b768.json)
(tuned chain, holdout).

Timeline extraction results (fiction recall, anchoring, support, and technical
nonfiction false alarms):

| Config               | Split   | Prompt (`digest`)                  | Fiction recall | Anchored % | Support % | Tech NF FA | Fiction total s |
|----------------------|---------|------------------------------------|----------------|------------|-----------|------------|-----------------|
| gemma4-31b-mlx       | tune    | `timeline` (`5be018836624`)        | 12/14 (86%)    | 97         | 94        | 0          | 59.8            |
| muse-glimmer-30b-mlx | tune    | `timeline` (`5be018836624`)        | 12/14 (86%)    | 100        | 100       | 0          | 70.4            |
| gemma4-31b-mlx       | tune    | `timeline-focused` (`f01d24ddbffe`)| 14/14 (100%)   | 100        | 100       | 0          | 56.4            |
| muse-glimmer-30b-mlx | tune    | `timeline-focused` (`f01d24ddbffe`)| 14/14 (100%)   | 100        | 96        | 0          | 95.8            |
| gemma4-31b-mlx       | holdout | `timeline-focused` (`f01d24ddbffe`)| 14/14 (100%)   | 100        | 96        | 0          | 30.2            |
| muse-glimmer-30b-mlx | holdout | `timeline-focused` (`f01d24ddbffe`)| 14/14 (100%)   | 100        | 96        | 0          | 86.0            |

Tuned story-notes + timeline + continuity chain (`story-notes-focused`
`a7c6944a9f95`, `timeline-focused` `f01d24ddbffe`, `continuity-focused`
`ff05b68c6d2a`):

| Config               | Split   | Disconnects | Coherent FA | Tech NF FA (SN / TL / Cont) | Anchored % | Notes support % | Inc s |
|----------------------|---------|-------------|-------------|-----------------------------|------------|-----------------|-------|
| gemma4-31b-mlx       | tune    | 6/6         | 2           | 0 / 0 / 0                   | 100        | 96              | 14.8  |
| muse-glimmer-30b-mlx | tune    | 6/6         | 0           | 0 / 0 / 0                   | 100        | 98              | 57.8  |
| gemma4-31b-mlx       | holdout | 4/6         | 1           | 0 / 0 / 0                   | 100        | 91              | 15.8  |
| muse-glimmer-30b-mlx | holdout | 4/6         | 1           | 0 / 0 / 0                   | 100        | 100             | 63.1  |

Decision from the sweep:

* Ship
  [story-notes-focused.txt](../../service/prompts/story-notes-focused.txt)
  (`a7c6944a9f95`),
  [timeline-focused.txt](../../service/prompts/timeline-focused.txt)
  (`f01d24ddbffe`), and
  [continuity-focused.txt](../../service/prompts/continuity-focused.txt)
  (`ff05b68c6d2a`) in `service/prompts/`, keeping `muse-glimmer:30b-mlx` as
  `WRITER_REVIEW_MODEL` for chapter-settled work (0 tune false alarms, 100%
  holdout story-notes support, 100% timeline recall and anchoring, and 0
  technical nonfiction false alarms across all three agents).
* Keep baseline `story-notes.txt`, `timeline.txt`, and `continuity.txt` in
  `evals/prompts/` for historical comparisons. Note that tightening
  `continuity-focused` reduced holdout planted disconnect recall on
  `continuity-observatory` on both models (from 6/6 to 4/6 on the shipped
  `muse-glimmer-30b-mlx` while holding 1 holdout coherent false alarm, and
  from 5/6 to 4/6 on `gemma4-31b-mlx` while cutting holdout coherent false
  alarms from 3 to 1), which remains a candidate to revisit under
  backlog 68.

### Cloud model comparison (2026-12-09)

Item 43 measured six Azure AI Foundry deployments across two providers (OpenAI
and DeepSeek) and two pricing tiers (inexpensive and frontier) through
[ADR 0016](./0016-cloud-model-proxy.md)'s host-loopback proxy beside
`gemma4:31b-mlx` and `muse-glimmer:30b-mlx` on the same prompts and
expanded synthetic corpus (digest `63605de0a607`, including two 8-chapter
12,000-word capability manuscripts). The full breakdown of token counts,
published prices (verified `2026-12-04`), per-length costs, monthly writer
projections, cross-family judge agreement, and Foundry data terms is in
[evals/cloud-models.md](../../evals/cloud-models.md), backed by 38 committed
summaries under `evals/results/` (`2026-12-09-*.json` plus the `2026-12-10`
local `muse-glimmer-30b-mlx` timeline baseline).

| Config                        | Tier        | Manuscript TTFT s | Conv judge | Pause (40) / FA | Cont chain (24) / FA | Steady / mo | Hybrid / mo |
|-------------------------------|-------------|-------------------|------------|-----------------|----------------------|-------------|-------------|
| `foundry-gpt-6-luna`          | Inexpensive | 5.80              | 4.54       | 35/40 / 0       | 21/24 / 2            | `$0.19`     | `$0.11`     |
| `foundry-gpt-5.4-nano`        | Inexpensive | 0.71              | 4.51       | 24/40 / 9       | 15/24 / 4            | `$0.54`     | `$0.26`     |
| `foundry-deepseek-v4.1-flash` | Inexpensive | 0.95              | 4.43       | 34/40 / 2       | 22/24 / 37           | `$0.61`     | `$0.36`     |
| `foundry-deepseek-v3.2`       | Inexpensive | 2.96              | 4.38       | 30/40 / 5       | 15/24 / 18           | `$0.87`     | `$0.51`     |
| `foundry-deepseek-v4-pro`     | Frontier    | 1.71              | 4.47       | 34/40 / 2       | 17/24 / 9            | `$2.43`     | `$1.53`     |
| `foundry-gpt-5.5`             | Frontier    | 2.24              | 4.59       | 40/40 / 0       | 22/24 / 2            | `$10.35`    | `$5.84`     |
| `gemma4-31b-mlx`              | Local       | 93.86             | 4.49       | 36/40 / 0       | n/a                  | `$0.00`     | `$0.00`     |
| `muse-glimmer-30b-mlx`        | Local       | n/a               | n/a        | n/a             | 15/24 / 5            | `$0.00`     | `$0.00`     |

This measurement does not change Writer's local-first default; it supplies the
cost, latency, quality, and data-terms evidence for
[ADR 0017](./0017-cloud-model-fallback.md). On 2026-12-10 the
maintainer waived story 0043's offline blind-score criterion in favor of
in-app blind A/B trials on writers' own prose
([backlog 78](../backlog/0078-cloud-ab-trials-and-service-evals.md)). Because
backlog 78 depends on
[backlog 77](../backlog/0077-webapp-cloud-model-settings-and-consent.md),
item 76, and
[ADR 0017](./0017-cloud-model-fallback.md), ADR 0017
decided cloud fallback using deterministic metrics, cross-family LLM judges,
and local pair-writer usage without human blind scores.

### Two models together

| Chat model        | Reviewer                   | Both loaded | Peak GB | TTFT idle s | TTFT during review s | Tok/s idle | Tok/s during review | Reviews |
|-------------------|----------------------------|-------------|---------|-------------|----------------------|------------|---------------------|---------|
| gemma4-26b-a4b-q4 | muse-glimmer-30b-q8        | yes         | 48.0    | 0.6         | 1.0                  | 81.4       | 27.3                | 2       |
| gemma4-31b-mlx    | muse-glimmer-30b-mlx       | yes         | 35.6    | 4.1         | 0.4                  | 26.8       | 14.6                | 4       |
| gemma4-31b-q4     | muse-glimmer-30b-q4-dflash | yes         | 45.2    | 2.2         | 4.0                  | 29.6       | 10.5                | 4       |

Each pair stayed loaded together. While a review ran, the conversation
model's throughput fell by half to two thirds, because both share the GPU.
The pair test repeats the same conversation prompts after the idle phase, so
Ollama's prompt cache makes the first tokens during review look faster than
they are; compare throughput, not first tokens. The MLX pair peaked at 36 GB,
so two models fit a 48 GB machine. One model serving both modes saves the
second load; how much a review slows its conversation replies is for the
agent ADR to measure with the service's scheduling.

### Sustained review, power, and typing

| Config                     | Minutes | Reviews | Mean W | Max W | Min CPU speed limit | Max thermal warning | Power | Battery used % |
|----------------------------|---------|---------|--------|-------|---------------------|---------------------|-------|----------------|
| muse-glimmer-30b-q4-dflash | 20      | 26      | 60.0   | 81.4  | n/a                 | n/a                 | AC    | n/a            |
| gemma4-31b-mlx             | 15      | 112     | 61.7   | 69.1  | n/a                 | n/a                 | AC    | n/a            |

Back-to-back reviews of the chapter pair drew about 60 W on average with
either model, against about 15 W idle, with no thermal or performance
warning from macOS. Gemma 4 31B's MLX build finished a review every 8
seconds, 112 in 15 minutes, and peaked at 69 W; Muse Glimmer with its drafter
on the GGUF runner peaked at 81 W. On the machine's 72 Wh battery, 60 W is
about 1.2 hours of continuous review. Real background review runs only after
pauses in writing, so its drain depends on the frequency the experience ADR
sets.

Typing was measured in the development container with the browser test's
1 MiB manuscript, before and during a sustained review on the host:

| CPU throttling | Idle p95 ms | During review p95 ms | During review max ms |
|----------------|-------------|----------------------|----------------------|
| 1x             | 21          | 17                   | 23                   |
| 4x             | 19          | 25 to 27             | 123                  |

Every run stayed within ADR 0008's 50 ms target at the 95th percentile. The
container's browser renders without the GPU, so this measures CPU contention
only; a writer's browser on the host also shares the GPU with the model,
which needs checking by hand.

## Decision

### Models Writer runs first

| Machine memory | Conversation and provisional pause review | Chapter-settled review | Peak GB | Why                                                                                                             |
|----------------|-------------------------------------------|------------------------|---------|-----------------------------------------------------------------------------------------------------------------|
| 48 GB or more  | `gemma4:31b-mlx`                          | `muse-glimmer:30b-mlx` | 36      | Fast replies and 4.9 to 8.6 s pause checks with low false alarms (provisional); 12/12 continuity on chapter end |
| 32 GB          | `gemma4:31b-mlx`                          | `gemma4:31b-mlx`       | 18      | One model; fast pause checks and catches 11/12 continuity disconnects                                           |
| 24 GB          | `gemma4:12b-it-q4_K_M`                    | `gemma4:12b-it-q4_K_M` | 14      | Fast, no false alarms, fewer issues found                                                                       |
| 16 GB          | `qwen3.5:9b-q4_K_M`                       | `qwen3.5:9b-q4_K_M`    | 9       | Fits; grounds fewer quotes and raises false alarms                                                              |

Muse Glimmer's MLX build includes its speculative drafter and reviews a
chapter in about 17 seconds. Its GGUF build with the drafter
(`muse-glimmer:30b-q4_K_M-dflash`) found two more planted issues, eight of
nine, at about 42 seconds a chapter, so a later prompt or runtime change may
favor it.

Qwen 3.8 27B's MLX build was the strongest conversation partner by quality
but waits about 15 seconds to reply. The maintainer chose the 2-second reply;
backlog 55 can test that choice
in real use.

Off Apple silicon, where the MLX builds do not run, use the GGUF builds at
4-bit, `gemma4:31b-it-q4_K_M` (about 31 GB) and
`muse-glimmer:30b-q4_K_M-dflash` (about 21 GB), which together peaked at
about 45 GB and need a 64 GB machine.

Run every model at 4-bit, with its package's sampling defaults and the
lowest thinking level that reasons, as the
[configurations](../../evals/configs.json) record. Size the context to the
document, and reserve 4,000 output tokens for a review and 2,000 for a
reply, as the runs did.

### Conversation prompt

Start the pair writer's conversation mode from
[conversation-grounded.txt](../../evals/prompts/conversation-grounded.txt)
(digest `c0a3c0b9f874`), keeping
[conversation.txt](../../evals/prompts/conversation.txt) as the baseline in
`evals/prompts/`. The prompt sweep did not change the chosen conversation
model (`gemma4:31b-mlx`):

* On `gemma4:31b-mlx`, `conversation-grounded` raised quote grounding from
  89% to 98% on the 11 tuning cases (holding 100% on the 6 unseen holdout
  cases) and cut reply size by a third (351 to 231 tokens on tune, 278 to
  187 on holdout) with essentially unchanged judge scores (4.30 vs. 4.27 on
  tune, 4.22 vs. 4.33 on holdout) and a ~2-second first token.
* `qwen3.8:27b-mlx` paired with
  [conversation-concise.txt](../../evals/prompts/conversation-concise.txt)
  (`dc48e533876b`) achieved 5.0 on holdout (4.9 on tune) while cutting TTFT
  from 18 to 21 seconds down to 12 to 13 seconds and halving reply tokens,
  and `muse-glimmer:30b-mlx` with
  [conversation-sharp.txt](../../evals/prompts/conversation-sharp.txt)
  (`bee8b5f0cc3d`) reached 4.7 on holdout at 8.9 seconds TTFT. Both remain
  significantly slower to first token than `gemma4:31b-mlx`, so they stay
  alternatives for writers who switch models in backlog 57 or trial them on
  their own prose in backlog 55.
* The best prompt differed by model family (strict quoting for Gemma 4 31B,
  hard length bounds for verbose Qwen 3.8 27B, and direct anti-redundancy
  rules without worked examples for Muse Glimmer 30B). If a writer or future
  decision switches conversation models, pair the model with its measured
  prompt rather than assuming one prompt fits every family.
* The maintainer opted to decide offline prompt sweeps with automatic scores
  and the LLM judge rather than scoring a blind sheet on synthetic prose,
  deferring human feedback to in-app comparisons on writers' own work in
  backlog 55. The `sheet` and `ingest` commands were removed from the
  harness accordingly.

### Kinds of finding

Suggestions and questions are good enough to ship on short pauses.
Disconnects within a scene are found often, while whole-manuscript review
misses contradictions across longer texts. Chaining chapter-by-chapter story
notes into a continuity check closes that disconnect gap on local models
(`muse-glimmer:30b-mlx` caught 12/12 planted disconnects with 1 false alarm;
`gemma4:31b-mlx` caught 11/12 with 4 false alarms), so `Continuity check`
stays in [ADR 0011](./0011-background-agents-ux.md)'s Wave 1 plan on a
chapter-settled cadence rather than a short typing pause, using
`muse-glimmer:30b-mlx` on 48 GB+ machines and tuning false-alarm restraint in
backlog 49.

### Requirements on the agent architecture

The story-notes continuity evaluation sets six concrete requirements for
[ADR 0013](./0013-pair-writing-agent-architecture.md) and
[ADR 0014](./0014-agent-conversations.md):

* Multi-stage agent chaining: background agents cannot be limited to one
  stateless review request per document; the architecture must run
  extraction, deterministic code-side merging, and downstream checking as a
  chained pipeline.
* Deterministic merge in code: merging chapter notes must happen in
  application code (canonicalizing entity names while preserving chapter
  provenance and conflicting entries, taking under 1 ms), never through an
  extra LLM pass that adds latency and risks smoothing away contradictions.
* Persisted per-chapter living artifacts: extracted story-note entries must
  be stored per document with content-hash revision tracking, verbatim
  quotes, and document provenance, so unchanged chapters are reused and
  edits invalidate only the changed chapter's slice.
* Incremental chapter-settled scheduling with entity-aware follow-up:
  rebuilding a full book's notes costs 5x to 6x a single pass (~1.5 Wh on
  Gemma 4 31B and 1 to 3.5 minutes even on four short chapters), which rules
  out short-pause triggers. Schedule re-extraction and rechecking when a
  chapter settles or during idle time, yielding to interactive chat and
  cancelling on edit, and allow follow-up rechecks on sibling chapters that
  share entities whose notes changed so asymmetric cross-chapter conflicts
  are caught without rebuilding the whole book.
* Cross-document finding deduplication and multi-document anchoring: checking
  each chapter against merged notes discovers cross-chapter disconnects from
  both sides (10 to 11 raw findings collapsed to 6 to 8 unique findings in
  the test cases), so findings must support multi-document passage anchors
  and deduplicate across chapters.
* Structured JSON output with schema enforcement: every extraction and
  continuity check call used Ollama structured output schemas and returned
  100% valid JSON and 99% to 100% verbatim anchored quotes, so the agent
  runtime must carry schema-constrained structured outputs across providers.

### Smallest machine

The MLX pair peaks at about 36 GB with a manuscript in context. With macOS,
the browser, and Writer needing about 12 GB, that is a 48 GB machine, and
Gemma 4 31B alone, at about 18 GB, is a 32 GB machine. The table above sets
the smaller tiers the same way. None of these
limits was measured on a smaller machine; they follow from peak memory.

### Licenses

Gemma 4, Qwen 3.5, Qwen 3.6, and Qwen 3.8 ship with the Apache License 2.0
in their Ollama packages. Muse Glimmer's Ollama package carries no license
text, but Meta's
[license](https://huggingface.co/meta-models/Muse-Glimmer-30B/blob/main/LICENSE)
is the unmodified Apache License 2.0, which permits commercial use. Meta
also publishes a separate
[usage policy](https://huggingface.co/meta-models/Muse-Glimmer-30B/blob/main/USAGE_POLICY.md)
that the license does not incorporate. Its prohibitions concern misuse such
as weapons, fraud, and malware, and content that promotes violence or
self-harm, not fiction that depicts them. One clause bears on a writing
tool: it asks users not to represent the model's output as human
generated. Today's pair writer critiques and asks rather than writing the
writer's text, so the clause matters only if the experience ADR lets
writers accept rewrites. Writer does not redistribute model weights;
writers pull them through Ollama. Hemmingway 1.5's noncommercial license
rules it out.

### Reaching Ollama

The service will read Ollama's address from `OLLAMA_HOST`, as Ollama and the
harness do, defaulting to `http://127.0.0.1:11434`. Keep Ollama bound to
loopback, its default. The development container has no access to the Mac's
GPU, so the service and harness running there use
`http://host.docker.internal:11434`; Docker Desktop forwards that name to
the host's loopback, which was verified with a loopback-only server.
`tools/check` runs the harness's unit tests against a fake runtime and a fake
of Ollama's HTTP API, so it needs neither Ollama, a model, nor network
access.

### The evaluations subsystem

`evals/` holds a standard-library Python harness, the synthetic cases, the
candidate and judge prompts, the configurations, and the committed result
summaries, as [ADR 0001](./0001-monorepo-structure.md#repository-layout) now
records. Raw model output stays in `.local/evals/raw/`. The `evals` phase of
`tools/check` runs its unit tests after the `service` phase.

## Consequences

Positive outcomes:

* The pair writer can run entirely on the writer's machine, offline, at no
  cost per call, with a measured model and known limits.
* The next model, quantization, runtime, or prompt is scored against the
  same cases and compared with these summaries.
* The experience and agent ADRs start from measured latency, memory, power,
  and finding quality rather than assumptions.

Trade-offs and risks:

* Disconnects require chapter-by-chapter story-notes chaining rather than a
  single whole-document pass, costing 5x to 6x a single pass on full rebuilds
  (17% to 26% incrementally per chapter), so continuity runs when chapters
  settle rather than on short pauses, and `gemma4:31b-mlx`'s false alarms on
  coherent text still need prompt tuning in backlog 49.
* Conversation about a whole manuscript waits 15 to 100 seconds for the first
  token unless the agent reuses cached context or sends less.
* The chosen pair needs a 48 GB machine; a 32 GB machine runs one model for
  both modes, and smaller machines get different models and lower quality.
* Conversation trades quality for speed: Qwen 3.8 27B answered better but
  about 13 seconds later.
* The MLX builds run only on Apple silicon, so other platforms need the GGUF
  build and more memory.
* Eleven cases and one judge are a thin basis. Adding cases changes the case
  digest, so earlier summaries stop comparing directly until rerun.
* The judge rewards restraint and undervalued coverage compared with the
  maintainer; people's scores outrank it, but they come from one writer and
  few cases.

## Revisit triggers

* A new release in a measured family, or a new family in the Ollama library
  that fits the reference machine: run it with the same cases.
* A prompt change in the agent ADR or later: rerun the chosen configurations.
* Trials in real use, from backlog 55, favor another model for a mode.
* The battery check from backlog 59 finds drain or typing well off this
  record's estimates.
* Ollama changes how it runs a model, such as an MLX runner or speculative
  decoding for the chosen model: rerun it on the new runtime.
* A writer on a 32 GB or 16 GB machine finds the smaller model unhelpful.
* Writer supports a language other than English: measure the models on
  cases in that language, as backlog 42 does for Spanish.

## Follow-ups

* Backlog 57 and
  backlog 55: switch models,
  then trial new releases side by side in real use. This record is the first
  model decision; the harness screens each new release and trials confirm
  it.
* [ADR 0011](./0011-background-agents-ux.md) (settled): chose the fifteen
  first-wave background agents, gated continuity checks behind story-notes
  chaining, and set pause, chapter-settled, and battery-aware review
  cadences against this record's ~60 W AC draw.
* [Backlog 59](../backlog/0059-battery-and-typing-check.md): run the
  unplugged battery and host-browser typing check this record left open.
* Story-notes continuity chaining evaluation (settled on 2026-11-28):
  measured chapter-by-chapter story-notes extraction, deterministic merge,
  continuity checking, and single-chapter incremental updates on
  `muse-glimmer:30b-mlx` and `gemma4:31b-mlx`, confirming that chaining
  closes the disconnect gap and recording the six architectural requirements
  above for [ADR 0013](./0013-pair-writing-agent-architecture.md).
* Pause-triggered background agents evaluation (settled on 2026-12-02, item
  48): measured `Weak prose`, `Clarity`, `Open questions`, `Point of view and
  tense`, and `Repetition` across 40 frozen synthetic cases (including
  reusable technical nonfiction controls) on `gemma4:31b-mlx`,
  `muse-glimmer:30b-mlx`, and `qwen3.8:27b-mlx`; confirmed all five are
  feasible with 0 false-alarm findings across 10 technical nonfiction cases
  and provisionally selected `gemma4:31b-mlx` for short-pause checks ahead
  of backlog 35 and backlog 65.
* Pause-agent prompt sweep (settled on 2026-12-03, item 35): swept combined
  versus separate passes, worked good and false-alarm examples, finding caps
  and restraint wording, and brief reasoning across `gemma4:31b-mlx` and
  `muse-glimmer:30b-mlx`; confirmed `gemma4:31b-mlx` as
  `WRITER_PAUSE_REVIEW_MODEL` with the single combined
  `pause-combined-focused` (`f0900ff22d82`) prompt (6.8 s holdout / 8.3 s
  tune median, 0 false alarms, 100% anchoring, 5.0 tune / 4.9 holdout judge,
  verified end to end through `writer-server`).
* Per-dimension judge calibration (settled on 2026-12-03, item 66): replaced
  the monolithic judge prompts with fifteen isolated per-dimension rubrics
  (`usefulness`, `grounding`, `restraint`, and `coverage` where applicable)
  with 1 to 5 anchors and an `unknown` escape hatch, extended `judge` and
  `report` to `continuity` runs and multi-judge cross-family agreement,
  added `calibrate export` / `calibrate score` for lightweight local blind
  spot-checks, and verified coverage-versus-restraint separation across
  `judge-qwen3.8-flash-next` and `judge-gpt-oss-120b`.
* [Backlog 63](../backlog/0063-remaining-background-agent-evals.md): measure
  the remaining ten Wave 1 background agents on local models, reusing the
  synthetic technical nonfiction controls added by item 48, and give each a
  first prompt.
* Conversation prompt sweep (settled on 2026-11-26): swept five prompt
  variants across `gemma4:31b-mlx` and four challengers, chose
  `conversation-grounded` (`c0a3c0b9f874`), kept `gemma4:31b-mlx`, and
  documented prompt sweeping in [evals/README.md](../../evals/README.md).
  Each background agent's delivery story tunes its own prompts the same way.
* [ADR 0012](./0012-pair-writing-experience.md) (settled): set latency,
  memory, battery, and typing targets and a reading limit of about 19,000
  words a turn from these measurements, and kept suggestions advice-only,
  avoiding Muse Glimmer's usage-policy clause on representing model output
  as human generated.
* [ADR 0013](./0013-pair-writing-agent-architecture.md) (settled): configures
  a model per mode, since conversation and review use different models, meets
  the story-notes chaining, persisted per-chapter artifact, incremental update,
  and cross-document deduplication requirements above, reuses cached context
  for long documents, sizes the context to the document, calls Ollama through
  `OLLAMA_HOST`, and runs the agent's cases through the `evals/` harness
  against the service's HTTP API.
* Cloud model comparison (settled on 2026-12-10, item 43): measured six Azure
  AI Foundry models across OpenAI and DeepSeek (inexpensive and frontier
  tiers) beside `gemma4:31b-mlx` and `muse-glimmer:30b-mlx` on the same
  prompts and corpus, recording token counts, pricing, latency, monthly
  estimates, out-of-candidate judge scores, and data terms in
  [evals/cloud-models.md](../../evals/cloud-models.md) ahead of the
  [cloud fallback decision](./0017-cloud-model-fallback.md).
* [Backlog 42](../backlog/0042-spanish-pair-writing-evals.md): measure the
  models on Spanish cases before Spanish documents get a pair writer. This
  record's choices hold for English only.

## References

* [Ollama API](https://github.com/ollama/ollama/blob/main/docs/api.md)
* [Ollama library](https://ollama.com/library)
* [Muse Glimmer in the Ollama library](https://ollama.com/library/muse-glimmer)
* [EQ-Bench Creative Writing](https://eqbench.com/creative_writing.html)
