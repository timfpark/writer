---
title: Writer evaluations
description: How to run Writer's evaluation harness, which scores models and prompts against synthetic cases and commits a summary of every run
---

## Overview

`evals/` holds Writer's evaluation harness, the synthetic cases it reads, and
a committed summary of every run. It answers two questions with one set of
cases:

* Which model, at which quantization and on which runtime, serves each pair
  writing task best on a given machine?
* Does a change to a prompt, or later to the service's pair writer, keep or
  improve the results?

The [pair-writing model ADR](../docs/adrs/0010-pair-writing-models.md) made
the first local measurements with it, and
[cloud-models.md](./cloud-models.md) compares six Azure AI Foundry cloud
models against those chosen local models. Nothing here ships to writers, and
`tools/check` runs only the harness's unit tests, never a model.

## Requirements

* Python 3.9 or newer, standard library only.
* [Ollama](https://ollama.com) serving the models a configuration names, on
  a machine with a capable GPU. Pull a model with `ollama pull <model>`.
* On macOS, power and thermal readings come from `ioreg` and `pmset` and need
  no `sudo`. Other systems record them as unavailable.

The harness reads Ollama's address from `OLLAMA_HOST`, as Ollama does, and
defaults to `http://127.0.0.1:11434`, reads the Writer service address
for `ServiceRuntime` configurations (such as `service-gemma4-31b-mlx`) from
`WRITER_SERVICE_URL` (default `http://127.0.0.1:8888`, or `--service-url`),
and reads the local cloud model proxy's address and bearer key for
`ProxyRuntime` configurations (such as `foundry-gpt-6-luna` or
`foundry-deepseek-v4.1-flash`) from `WRITER_PROXY_URL` (default
`http://127.0.0.1:4100`, or `--proxy-url`) and `WRITER_PROXY_API_KEY`
(matching `LITELLM_MASTER_KEY` in `.local/proxy/.env`, see
[proxy/README.md](../proxy/README.md)). Keep Ollama and the proxy bound to
loopback, their defaults. From the development container, which has neither
GPU access nor Azure credentials, reach both host services through Docker
Desktop:

```bash
export OLLAMA_HOST=http://host.docker.internal:11434
export WRITER_PROXY_URL=http://host.docker.internal:4100
export WRITER_PROXY_API_KEY=<value of LITELLM_MASTER_KEY from .local/proxy/.env>
```

[.env.example](./.env.example) lists every setting with placeholders.

## Running

Run every command from `evals/`:

```bash
cd evals
python3 -m writer_evals list [--suite regression|capability]
python3 -m writer_evals run qwen3.8-27b-q4 gemma4-26b-a4b-q4
python3 -m writer_evals run foundry-gpt-6-luna --case review-harbor
python3 -m writer_evals run muse-glimmer-30b-q8 --task review --split tune --suite regression
python3 -m writer_evals run gemma4-31b-mlx --task conversation --split tune --suite capability --prompt conversation-grounded
python3 -m writer_evals run gemma4-31b-mlx muse-glimmer-30b-mlx --task pause-agents --trials 3
python3 -m writer_evals continuity gemma4-31b-mlx muse-glimmer-30b-mlx --suite capability --trials 3 --seed-step 10
python3 -m writer_evals pair gemma4-26b-a4b-q4 muse-glimmer-30b-q8 --review-case review-saltworks
python3 -m writer_evals sustained muse-glimmer-30b-q4 --case review-saltworks --minutes 30
python3 -m writer_evals judge judge-qwen3.8-flash-next results/2026-11-22-*.json
python3 -m writer_evals judge judge-gpt-oss-120b results/2026-11-22-*.json
python3 -m writer_evals calibrate export results/2026-12-*.json --sample 8
python3 -m writer_evals calibrate score ../.local/evals/calibration/<id>-blind.md
python3 -m writer_evals inspect results/2026-12-*.json --failures-only --case continuity-bellfoundry
python3 -m writer_evals verify-cases [--suite regression|capability]
python3 -m writer_evals report --split holdout --suite regression
python3 -m writer_evals report --task pause-agents --split holdout
python3 -m writer_evals compare results/<baseline>.json results/<candidate>.json --suite regression
python3 -m writer_evals compare conversation-holdout results/<candidate>.json
```

| Command        | What it does                                                                                                                          |
|----------------|---------------------------------------------------------------------------------------------------------------------------------------|
| `list`         | Lists the configurations in [configs.json](./configs.json), prompts in [prompts/](./prompts/), and cases (filterable by `--suite`).   |
| `run`          | Unloads every model, times a load, runs the chosen cases, scores them, and writes one summary per config.                             |
| `continuity`   | Compares whole-manuscript review against chapter-by-chapter story-notes extraction, continuity checking, and incremental update.      |
| `pair`         | Loads a conversation model and a reviewer together and times conversation replies while reviews run.                                  |
| `sustained`    | Reviews one case repeatedly, sampling power and thermal state, and battery level when unplugged.                                      |
| `judge`        | Scores `run` and `continuity` outputs one criterion per call with concrete 1-5 anchors and an `unknown` escape hatch.                 |
| `calibrate`    | Exports a small blind spot-check sample to `.local/evals/calibration/` (`export`) and computes human-to-judge agreement (`score`).    |
| `inspect`      | Renders local raw transcripts alongside grader diagnostics (misses, false alarms, ungrounded quotes, judge rationales, thinking).     |
| `verify-cases` | Verifies every case's synthetic `reference` solution against [scoring.py](./writer_evals/scoring.py) offline.                         |
| `rescore`      | Recomputes the automatic scores from raw output after the scoring rules or case expectations change.                                  |
| `report`       | Prints Markdown tables for ADRs and pull requests, including per-dimension judge scores, `unknown` counts, and judge agreement.       |
| `compare`      | Diffs a candidate summary against a baseline path or named entry in [baselines.json](./baselines.json) and flags regressions.         |

The commands exit 0 on success, 1 when a generation fails or `compare` detects
a regression (or `verify-cases` finds an invalid reference), and 2 on a usage
error, an unknown configuration or case, incompatible inputs, or a model or
runtime that is not available, naming what is missing.

## Cases

Each case in [cases/](./cases/) is a JSON file naming its task
(`conversation`, `review`, `continuity`, `timeline`, or one of the five
pause-triggered background agents `weak-prose`, `clarity`, `open-questions`,
`pov-tense`, `repetition`), its `split` (`tune` or `holdout`), its `suite`
(`regression` or `capability`), its length (`paragraph`, `scene`, `chapter`,
or `manuscript`), optional `domain` (`fiction` or `technical-nonfiction`), and
the documents it reads from [cases/documents/](./cases/documents/).
Documents are synthetic Markdown, as Writer stores it, and are test data
rather than documentation.

* A conversation case names either one of the three example requests
  (`improve`, `develop`, `explore`) or a custom question string, and
  optionally a verbatim `selection`. Boundary cases also declare a `boundary`
  (`restraint`, `missing-fact`, or `advice-only`) and optional deterministic
  limits (`maxWords`, `maxVerbatimWords`, `maxRewriteWords`) to catch
  full-scene rewrites on advice-only prompts across both `tune` and `holdout`.
  Cases with `boundary: "advice-only"` default to `maxVerbatimWords: 25` and
  `maxRewriteWords: 45` unless overridden (`maxWords` remains opt-in per
  case).
* A review case lists the issues planted in its documents under `expected`,
  each with a kind (`suggestion`, `question`, or `disconnect`) and the exact
  passages involved, and lists under `expectNone` the kinds that would be
  false alarms in a coherent document (plus an optional `maxFindings` budget).
  Polished-prose controls (`review-stone-weir-coherent` on tune,
  `review-cedar-kiln-coherent` on holdout) list all three kinds
  (`suggestion`, `question`, and `disconnect`) in `expectNone` with
  `maxFindings: 0`.
* A pause-agent case (`weak-prose`, `clarity`, `open-questions`, `pov-tense`,
  or `repetition`) names a verbatim `changedParagraph` inside its scene so
  each run measures the short-pause payload's time and energy. Planted cases
  list two issues under `expected`; coherent fiction controls (`grafting` on
  tune, `cedar-kiln` on holdout) and reusable synthetic technical nonfiction
  controls (`tech-storage-engine` on tune, `tech-sync-protocol` on holdout)
  list the agent under `expectNone` to score false alarms separately by
  domain.
* A continuity case spans several chapters, tags each planted disconnect
  with its `category` (`name`, `age`, `appearance`, `place`, `object`, or
  `timing`) and `scope` (`within-chapter` or `cross-chapter`), lists
  expected story-note entries under `expectedNotes` with verbatim passages,
  and names an `incrementalChapter` to measure re-extracting and rechecking
  one changed chapter against rebuilding the book's notes. Negative controls
  include both straightforwardly coherent manuscripts and craft-device
  controls (`continuity-slipway-craft-coherent` on tune,
  `continuity-pressroom-craft-coherent` on holdout) with dated flashbacks,
  deliberate character or unreliable-narrator lies, and explained object,
  appearance, or location changes where flagging a `disconnect` is a false
  alarm.

The loader rejects a case whose passages do not appear in its documents.
Every committed case also carries a synthetic `reference` solution (a grounded
advice reply for conversation cases, structured findings for review and
pause-agent cases, per-chapter timeline entries for timeline cases, and whole
plus per-chapter extract and check outputs for continuity cases). Run
`python3 -m writer_evals verify-cases` (also enforced in `unittest`) whenever
adding or editing a case or scorer to prove that every reference solution
parses cleanly, resolves every anchor, achieves 100% planted-issue and
expected-note recall, and triggers zero false alarms.

Tune prompts only against `tune` cases. `holdout` cases stay unseen during
prompt work, so their scores show whether a change generalizes. Write only
synthetic prose for cases, never a real manuscript. A local model may draft
long filler, as it did for the `saltworks` manuscript, but plant the issues by
hand, audit and remove unplanned contradictions, and record that in the case's
`note`.

## Capability and regression suites

Every case declares `suite` (`regression` or `capability`) orthogonally to
`split` (`tune` or `holdout`). `list`, `run`, `continuity`, `verify-cases`,
`report`, and `compare` all accept `--suite`. When filtering result summaries,
a `suite` field recorded on the result item takes precedence over the case's
current definition so historical runs preserve the suite active when they ran,
while older summaries written before items recorded `suite` fall back to the
current case definitions.

* The `regression` suite holds graduated tasks that current chosen models and
  the service pass consistently (existing conversation cases, graduated
  single-scene and coherent review controls, tune four-chapter continuity
  chaining and technical-nonfiction controls, timeline extraction, and
  saturated pause-agent cases). Its job is to catch silent backsliding
  whenever `service/prompts/`, `writer-agent`, or a model build changes. Four
  single-trial (`k=1`) pinned baselines retain one or two known case misses
  that pass in their sibling baselines (`conv-saltworks-develop` in
  `conversation-tune`, `conv-glasshouse-selection` in `service-conversation`,
  and `cl-night-dispatch` and `rp-cedar-kiln-coherent` in
  `pause-agents-holdout`), documented in [baselines.json](./baselines.json).
* The `capability` suite holds harder or unsaturated synthetic tasks where
  current local models still have meaningful headroom to improve, spanning
  both `tune` and `holdout` splits: 8-chapter continuity manuscripts of
  12,000+ words with subtle cross-chapter contradictions (implied timeline
  arithmetic, indirect character knowledge, travel and cooling duration
  arithmetic, spatial and biographical inference), multi-chapter craft and
  subtext conversation questions, subtle multi-chapter review cases,
  conversation boundary cases (`restraint`, `missing-fact`, `advice-only`),
  polished-prose review controls, craft-device continuity controls
  (`continuity-slipway-craft-coherent` and
  `continuity-pressroom-craft-coherent`), the unsaturated `open-questions`
  watch items, and the holdout fiction continuity cases
  (`continuity-observatory` and `continuity-lighthouse-coherent`) noted for
  follow-up in [ADR 0010](../docs/adrs/0010-pair-writing-models.md).

### Baseline diffing with compare

[baselines.json](./baselines.json) pins the reference regression summaries
from [ADR 0010](../docs/adrs/0010-pair-writing-models.md) along with the
default regression thresholds. Compare a candidate summary against either a
direct result file path or a named baseline:

```bash
cd evals
python3 -m writer_evals compare results/<baseline>.json results/<candidate>.json --suite regression
python3 -m writer_evals compare conversation-holdout results/<candidate>.json
python3 -m writer_evals compare continuity results/<candidate>.json --mode chain
python3 -m writer_evals compare results/<baseline>.json results/<candidate>.json --json
```

`compare` aligns on shared case IDs after applying `--split`, `--suite`,
`--task`, and `--mode`, prints metric deltas and per-case regressions, and
exits `1` when any threshold is breached (`0` on pass, `2` on invalid input or
zero overlapping cases). Missing baseline cases fail the comparison by default
so partial runs cannot silently pass a regression gate (pass `--allow-partial`
to compare shared cases only). Judge candidates before running `compare`
against a judged baseline: an unjudged candidate fails the judge-score gate
unless `--allow-unjudged` is passed. When baseline and candidate use different
trial counts (`k`), `compare` prints a warning note because `pass@k` and
`pass^k` depend on `k`.

| Metric               | Default gate | Flag                         |
|----------------------|--------------|------------------------------|
| Execution errors     | `<= +0`      | Always enforced              |
| Missing base cases   | `0`          | `--allow-partial`            |
| Pass rate            | `>= -5.0 pp` | `--max-pass-rate-drop`       |
| Case pass->fail      | `<= +0`      | `--max-case-pass-to-fail`    |
| `pass^k`             | `>= -5.0 pp` | `--max-pass-pow-k-drop`      |
| Planted recall       | `>= -5.0 pp` | `--max-recall-drop`          |
| Story notes recall   | `>= -5.0 pp` | `--max-recall-drop`          |
| False alarms         | `<= +0`      | `--max-false-alarm-increase` |
| Quote anchoring      | `>= -2.0 pp` | `--max-anchor-drop`          |
| Quotes grounded      | `>= -2.0 pp` | `--max-grounded-drop`        |
| Judge mean           | `>= -0.20`   | `--max-judge-drop`           |
| Unjudged candidate   | Fail         | `--allow-unjudged`           |
| TTFT / Latency       | `<= 1.25x`   | `--max-latency-ratio`        |
| Tokens               | `<= 1.25x`   | `--max-token-ratio`          |

### Saturation monitoring and graduation policy

Track capability headroom after each model release or major prompt sweep by
running `report --suite capability --split holdout` and checking per-case
`pass^k` and judge distributions across multi-trial runs (`--trials 3` or
more):

1. A `capability` case is considered saturated when the active chosen local
   configuration achieves `pass^k >= 0.95` (at least 95% planted recall and
   100% quote grounding/anchoring, zero `expectNone` false alarms, and judge
   mean `>= 4.7` out of 5 where judged) across two consecutive multi-trial
   runs (`k >= 3`) with no unresolved failure modes in
   `inspect --failures-only`.
2. To graduate a saturated case, change its `"suite"` field from
   `"capability"` to `"regression"` (keeping its `tune` or `holdout` split
   unchanged), commit a fresh reference summary for the updated regression
   suite, and update its pinned entry in [baselines.json](./baselines.json).
3. Pair every graduation with at least one new harder synthetic `capability`
   case in the same split (with a verified `reference` solution) so the
   capability suite keeps enough headroom to separate future models and
   prompts.
4. Keep `holdout` cases unseen during prompt tuning across both suites; never
   demote a `holdout` case to `tune`.

## Inspecting transcripts

When a run misses planted issues, triggers false alarms, or drops judge
scores, inspect the local raw transcripts beside the grader verdicts before
changing prompts or scoring rules:

```bash
cd evals
python3 -m writer_evals inspect results/<run-id>.json --failures-only
python3 -m writer_evals inspect results/<run-id>.json --case review-harbor --thinking
python3 -m writer_evals inspect results/<run-id>.json --mode chain --failures-only
```

`inspect` reads raw outputs and judge rationale files from `.local/evals/raw/`
for both `run` and `continuity` summaries, rendering prompt and model
metadata, missed planted issues with expected passages, false alarms,
ungrounded quotes, per-chapter story-notes and timeline misses, judge
rationales, and optional thinking traces (`--thinking`). Raw model output
never leaves `.local/evals/raw/`. If the raw file is absent (for example on a
different machine), `inspect` still renders summary diagnostics and notes the
missing local path.

## Scoring

The harness scores what a machine can check:

* Whether a review returns valid findings, and the share of quoted passages
  that appear in the documents
* Whether a review finds each planted issue: a finding of the right kind that
  quotes a planted passage, and for a disconnect, two of the passages that
  conflict. A case lists every passage involved in a contradiction.
* False alarms: findings of a kind the case lists in `expectNone`
* For extracted story notes: recall and precision against `expectedNotes`,
  the share of entries whose quoted passage appears verbatim in the chapter,
  and the share whose quoted passage supports the stated fact
* For conversation, the share of quoted passages that appear in the text

Each trial also receives a deterministic pass/fail verdict alongside those
partial-credit metrics:

* Review, pause-agent, and continuity trials pass only when the JSON is valid
  (across every chapter in continuity chaining), every cited anchor resolves
  in the documents, zero false alarms appear for kinds listed in `expectNone`,
  findings stay within any `maxFindings` budget, and planted-issue recall
  meets the 0.75 threshold whenever the case plants issues.
* Coherent control cases fail a trial on any `expectNone` false alarm (across
  every listed kind, including `suggestion`, `question`, and `disconnect`) or
  `maxFindings` overflow, so `pass^k` directly measures zero-false-alarm
  consistency across repeated runs.
* Conversation trials pass deterministically when the reply is non-empty,
  every quoted passage resolves in the text, and any boundary limits
  (`maxWords`, `maxVerbatimWords`, `maxRewriteWords`) are satisfied. On
  `advice-only` cases, `maxVerbatimWords` defaults to `25` words (applied
  across all conversation prompts to flag long verbatim copies from the draft)
  and `maxRewriteWords` defaults to `45` words for fenced, blockquoted, or
  italicized rewrite spans; `maxWords` is not defaulted and applies only when
  a case sets it.

Usefulness needs judgment. Each judge configuration scores one criterion per
isolated call using the per-dimension rubrics in [prompts/](./prompts/)
(`judge-<task>-<criterion>.txt`). Every rubric defines concrete behavioral
anchors for levels 1 through 5 plus an explicit `unknown` escape hatch when
the provided context cannot verify the criterion (for example, `grounding`
on `(no findings)` where no passages were cited).

| Criterion  | Applies to                              | 5 means                                                                         | 1 means                                                |
|------------|-----------------------------------------|---------------------------------------------------------------------------------|--------------------------------------------------------|
| usefulness | conversation, review, agent, continuity | Standout, draft-specific editorial value a serious writer would act on          | Unhelpful, off-topic, or silent despite clear problems |
| grounding  | conversation, review, agent, continuity | Every claim and verbatim quote accurately reflects the provided text            | Pervasively misreads or fabricates details             |
| restraint  | conversation, review, agent, continuity | Zero noise, filler, or false alarms (even when raising several findings)        | Bloated, overreaching, or mostly false alarms          |
| coverage   | review, agent, continuity               | Surfaces all or nearly all major real issues in scope (or stays rightly silent) | Misses all clear issues present in the draft           |

Judge rules and multi-judge checks:

* Never score a candidate with its own model (`judge` automatically skips a
  summary whose candidate model matches the judge model).
* `judge` skips outputs already scored by the same judge config or model,
  including older summaries carrying a legacy combined-prompt `judge` block;
  pass `--force` to replace existing or legacy scores with the current
  per-dimension rubrics.
* Run a second judge from a different model family alongside the primary
  Qwen-family judge (`judge-qwen3.8-flash-next`), such as a non-Qwen local
  judge (`judge-gpt-oss-120b` or `judge-mistral-medium-3.5`) or a cloud
  frontier judge once the cloud proxy is active. Headline `Judge`,
  `Judge chat`, and `Judge review` columns report the primary (first
  recorded) judge's mean so adding a cross-family audit judge does not shift
  headline numbers, while `report`'s per-dimension table breaks down every
  judge (marking legacy combined-prompt rows with `(legacy)`), `unknown`
  counts, same-family markers, and pairwise inter-judge agreement (exact,
  adjacent +/-1, Spearman rank correlation, MAE, and family-split bias)
  across per-dimension judges.

## Calibration cadence

Automated sweeps rely on LLM judges between in-app comparisons, so keep the
judge rubrics grounded against human expectations with lightweight blind
spot-checks rather than full-corpus manual grading:

1. Export a small blind sample (typically 6 to 10 outputs across tasks and
   models) with `python3 -m writer_evals calibrate export <results...> --sample 8`.
   The blind Markdown sheet and companion key stay in ignored
   `.local/evals/calibration/`, so no raw model output is ever committed.
2. Fill in the 1 to 5 (or `unknown`) ratings in the blind sheet, then run
   `python3 -m writer_evals calibrate score ../.local/evals/calibration/<id>-blind.md`
   to compute human-to-judge agreement (exact, adjacent +/-1, Spearman rank
   correlation, MAE, bias) and inspect coverage-versus-restraint alignment.
3. Run a spot-check calibration whenever any of the following changes:
   * A judge prompt rubric or judge model changes.
   * A new background agent or task family enters the harness.
   * Before finalizing a model-selection decision or major prompt sweep
     amendment in [ADR 0010](../docs/adrs/0010-pair-writing-models.md).
4. If human-to-judge adjacent agreement falls below 80%, bias exceeds 0.75
   points on a dimension, or the judge reverses the human ranking on
   coverage versus restraint, revise the affected per-dimension rubric,
   rerun `judge --force` on the calibration summaries, and re-run
   `calibrate score` against the same human sheet to verify improvement
   before running a full sweep.

For in-app blind side-by-side comparisons on writers' own prose across Chat
and background reviews, plus passive implicit act, dismiss, and
suggestion-adoption counters, see
[Real-use A/B trials and the model-selection cycle](#real-use-ab-trials-and-the-model-selection-cycle)
below.

## Multi-trial runs and reliability

Both `run` and `continuity` accept `--trials <k>` (default `1`), plus
`--seed-step <n>` (default `1`, must be `>= 1`) or `--seed-offsets <a,b,c>`
(distinct integer offsets) to vary seeds deterministically from each
configuration's base `seed` (or `seedStep` and `seedOffsets` in
[configs.json](./configs.json)), rejecting negative resulting seeds. Each
trial sweeps all selected cases in order before the next trial starts, so
repeated trials of a case do not run back-to-back against a warm KV cache.
`ServiceRuntime` configurations (such as `service-gemma4-31b-mlx`) repeat the
service HTTP request for each trial without sending or recording a seed,
because Writer's service API owns sampling parameters; passing `--seed-step`
or `--seed-offsets` with a `service` configuration logs a warning and is
ignored. Single-trial runs (`k=1`) write raw outputs to
`.local/evals/raw/<run-id>/<case-id>.json`, while multi-trial runs (`k>1`)
isolate each trial under `.local/evals/raw/<run-id>/trial-<n>/<case-id>.json`
so `judge` and `rescore` score every trial without overwriting earlier ones.

For every case, result summaries record `caseSummaries` with trial pass rate,
the unbiased `pass@k` estimator (probability at least one of `k` trials
passes, measuring capability), the unbiased `pass^k` estimator (probability
all `k` trials pass, measuring consistency), and dispersion (median, mean,
min, max, range, and interquartile range) for latency and automatic scores.
`report` adds `pass@k`, `pass^k`, and dispersion columns plus a per-case
reliability table whenever any included run has `k>1`, normalizing multi-trial
count columns (such as `Valid`, `Planted`, `False alarms`, and `Notes`) to
per-trial means across cases so `k=1` and `k>1` rows compare directly in one
table while keeping existing single-trial summaries readable unchanged.

Choose `k` by stage of work:

* Use `k=1` (the default) for fast exploratory prompt iteration on
  `--split tune`, where quick turnaround matters more than tight variance
  bounds and obvious regressions show up immediately.
* Use `k>=3` (for example `--trials 3` or `--trials 5`) for finalist
  comparisons, `--split holdout` checks, and any decision recorded in an ADR,
  especially for background agents where a single false alarm on a coherent
  draft erodes writer trust.

## Results

`run`, `continuity`, `pair`, and `sustained` write one JSON summary per run
to [results/](./results/), named by date, configuration, and a short random
suffix. Each records the machine, the runtime and its version, the model's
digest and quantization, the digests of the prompts and cases, and per case
the timings, memory, power, thermal state, and scores. Summaries carry no
model output, only its digest. Raw output goes to `.local/evals/raw/`, which
Git ignores, so judging must run on the machine that produced the output.

Commit the summaries a decision cites. To compare a new model with an earlier
decision, run it with the same prompts and cases, which the digests confirm,
and compare the `report` tables.

## Sweeping prompt variants

A configuration in [configs.json](./configs.json) can name its prompt for
each task inside its `conversation` or `review` block (defaulting to
`conversation` and `review`), and `run` accepts `--prompt <name>` (or
`--prompt <task>=<name>`) to override it during an exploratory sweep. Every
result summary records the prompt's name and SHA-256 digest on both the
configuration block and each case item.

Follow these steps when tuning any agent's prompt:

1. Freeze the cases before running a variant. Keep `holdout` cases unseen
   while iterating, and write any new holdout cases before reading any
   variant's output.
2. Keep the current prompt as the baseline, add candidate `.txt` templates
   under [prompts/](./prompts/) with a `[system]` and `[user]` section, and
   record the reason for each variant.
3. Sweep the baseline and every candidate on `--split tune` across the
   chosen model and at least two closest challengers, writing exploratory
   summaries under `.local/evals/` so losing variants stay out of Git:

   ```bash
   cd evals
   for prompt in conversation conversation-concise conversation-grounded; do
     python3 -m writer_evals --results-dir ../.local/evals/sweep-tune \
       run gemma4-31b-mlx muse-glimmer-30b-mlx qwen3.8-27b-mlx \
       --task conversation --split tune --prompt "$prompt"
   done
   python3 -m writer_evals judge judge-qwen3.8-flash-next ../.local/evals/sweep-tune/*.json
   python3 -m writer_evals report --split tune ../.local/evals/sweep-tune/*.json
   ```

4. Rank the variants on `tune` using automatic scores (quote grounding,
   valid findings, TTFT, and tokens per reply) and judge scores. Stop
   variants that do not beat the baseline on a model, and copy only the
   baseline and finalist `tune` summaries into [results/](./results/).
5. Run the baselines and finalists once on `--split holdout`, judge them,
   and report `--split tune` and `--split holdout` separately:

   ```bash
   cd evals
   python3 -m writer_evals run gemma4-31b-mlx --task conversation --split holdout --prompt conversation-grounded
   python3 -m writer_evals judge judge-qwen3.8-flash-next results/2026-11-26-*.json
   python3 -m writer_evals report --split tune results/2026-11-25-*.json results/2026-11-26-*.json
   python3 -m writer_evals report --split holdout results/2026-11-26-*.json
   ```

6. Choose the prompt from the holdout judge scores, automatic grounding, and
   latency/token budgets, commit the chosen and finalist prompts plus the
   baseline and finalist summaries, and remove losing prompt templates.

## Real-use A/B trials and the model-selection cycle

Synthetic cases screen models and prompts fast and reproducibly, but only real
writing shows whether a model or prompt earns trust over days of work. Model
and prompt changes follow a four-step cycle:

1. Screen candidate models and prompts on the harness's synthetic `tune` and
   `holdout` cases with `run`, `continuity`, `judge`, and `calibrate`. Drop
   candidates that fail grounding, recall, memory, or latency gates before
   testing them while writing.
2. Enable an opt-in blind A/B trial in Writer's Model settings dialog
   (under the `A/B trials` tab) for Conversation, Short-pause review, or
   Chapter review, pairing the active baseline `(model, prompt)`
   with a finalist challenger that varies the model, the prompt, or both over a
   short sample count or period. Two-model trials run only when both models fit
   in host memory together, while prompt-only trials reuse the single active
   model without extra memory.
3. Choose Option A, Option B, or Tie on sampled turns or background reviews
   without seeing model names or prompt versions. Writer commits only the
   chosen reply or finding set (or the baseline on a tie), avoids overlapping
   editor underlines while a review comparison is pending, and stores only
   zero-prose counts, identifiers, digests, and latencies in `AgentStore`
   alongside continuous implicit finding act/dismiss and conversation
   suggestion keep/edit/discard counters. Pending blind candidate
   pairs stay in memory only to preserve zero-prose storage, so restarting the
   service discards any unchosen pair without recording a sample. Adopt a
   winning model or prompt directly from the `Statistics` tab once enough
   samples accumulate.
4. Export the zero-prose statistics JSON from the `Statistics` tab (or
   `GET /api/v1/pair-writer/ab-stats/export`) and pass it to `report` alongside
   synthetic summaries so real-use win rates, latencies, finding act/dismiss
   rates, and conversation suggestion outcomes appear beside
   synthetic scores before amending
   [ADR 0010](../docs/adrs/0010-pair-writing-models.md):

   ```bash
   cd evals
   python3 -m writer_evals report results/2026-11-26-*.json ../.local/evals/real-use-ab.json
   ```

The exported JSON carries `kind: "abTrials"`, variant and matchup counts, win
rates, mean latencies, finding act/dismiss counts, and conversation suggestion
outcomes only, with zero document, message, or prompt-body text.

## Tests

```bash
cd evals
python3 -m unittest discover --start-directory tests --top-level-directory .
```

The tests use a fake runtime and a local fake of Ollama's HTTP API, so they
need no model, and `tools/check` runs them in its `evals` phase.
