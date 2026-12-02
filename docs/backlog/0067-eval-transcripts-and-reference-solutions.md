---
title: Add transcript inspection and reference-solution validation
description: Add a local transcript viewer for inspecting raw eval runs and grader failures, attach verified reference solutions to every case, and clean up unintended contradictions in LLM-drafted cases.
author: Tim Park
ms.date: 2026-12-01
ms.topic: reference
subsystems:
  - evals
estimated_reading_time: 2
---

## Story

As the maintainer, I want a fast way to read eval transcripts alongside
grader verdicts and a verified reference solution for every case, so that I
can tell genuine agent failures apart from grader bugs or ambiguous cases.

## Context

Raw outputs, thinking traces, and judge verdicts are written as nested JSON
files under `.local/evals/raw/<run-id>/`, and
[cli.py](../../evals/writer_evals/cli.py) currently offers no command to
inspect them. For multi-step `continuity` runs in particular, extracted
chapter notes, merged artifacts, chapter findings, and incremental updates
sit inside one large JSON file with no human-readable failure view.

Meanwhile, [load_cases](../../evals/writer_evals/cases.py) checks that
planted passages appear verbatim in documents, but no case carries a
reference solution proven to pass the automatic scorers and judge rubrics.
[review-saltworks.json](../../evals/cases/review-saltworks.json) also notes
that its LLM-drafted manuscript holds unplanned inconsistencies (such as the
supply boat's name) that are not scored automatically, creating noisy ground
truth when a model reports real issues outside the planted list.

## Scope

* Add an `inspect` subcommand to [cli.py](../../evals/writer_evals/cli.py)
  that reads local raw transcripts from `.local/evals/raw/` alongside a
  result summary and renders a concise, readable report: prompt and model
  metadata, missed planted issues, false alarms, ungrounded quotes,
  per-chapter story-notes misses, judge rationales, and optional thinking
  traces, with filters such as `--failures-only` and `--case <id>`.
* Add optional `reference` solution definitions (or companion fixture files
  under [evals/cases/](../../evals/cases/)) for every review, continuity, and
  conversation case, and add a `verify-cases` check (and unit test in
  [evals/tests/](../../evals/tests/)) proving that every case's reference
  solution parses cleanly, resolves every anchor, achieves 100 percent
  planted-issue recall, and triggers zero false alarms under
  [scoring.py](../../evals/writer_evals/scoring.py).
* Audit and clean up unintended contradictions in LLM-drafted case documents
  starting with [saltworks.md](../../evals/cases/documents/saltworks.md) and
  [review-saltworks.json](../../evals/cases/review-saltworks.json) (either
  fixing accidental contradictions or promoting intentional ones into
  `expected`), documenting the audit in the case notes.
* Keep raw model outputs strictly local in `.local/evals/raw/` and commit
  only synthetic reference solutions and cleaned synthetic prose.
* Document transcript review and reference-solution checks in
  [evals/README.md](../../evals/README.md) and
  [evals/AGENTS.md](../../evals/AGENTS.md).

## Acceptance criteria

* [ ] `python3 -m writer_evals inspect <result.json>` renders readable
  transcripts and grader diagnostics for `run` and `continuity` summaries,
  supporting `--failures-only` and `--case`.
* [ ] Every case in [evals/cases/](../../evals/cases/) has a synthetic
  reference solution that passes automated verification in `unittest` with
  full planted recall, full anchor resolution, and zero false alarms.
* [ ] Unintended contradictions in
  [saltworks.md](../../evals/cases/documents/saltworks.md) are resolved or
  explicitly accounted for in
  [review-saltworks.json](../../evals/cases/review-saltworks.json).
* [ ] `tools/check` exits 0 without Ollama, models, or network access.

## Prerequisites

None.
