---
title: Add balanced negative and boundary cases for conversation and review
description: Expand the eval dataset with conversation restraint and refusal-to-hallucinate cases, polished-prose review controls with full expectNone coverage, and intentional literary devices that resemble contradictions.
author: Tim Park
ms.date: 2026-12-01
ms.topic: reference
subsystems:
  - evals
estimated_reading_time: 2
---

## Story

As the maintainer, I want balanced positive and negative test cases across
conversation, review, and continuity, so that prompt and model changes do not
over-trigger findings, invent flaws in strong prose, rewrite unasked, or
misflag deliberate literary devices as continuity errors.

## Context

Review and continuity already include coherent control cases with
`expectNone: ["disconnect"]`, such as
[review-grafting-coherent.json](../../evals/cases/review-grafting-coherent.json)
and
[continuity-lighthouse-coherent.json](../../evals/cases/continuity-lighthouse-coherent.json),
and item 48
([ADR 0010](../adrs/0010-pair-writing-models.md#pause-triggered-background-agents-2026-12-02))
added reusable technical nonfiction false-alarm checks. Three coverage
imbalances remain:

* Every existing conversation case in [evals/cases/](../../evals/cases/) asks
  how to improve, develop, or explore a draft with room for critique; none
  test when the pair writer should hold back, acknowledge that a passage
  already works, admit a requested fact is absent from the draft rather than
  hallucinating it, or decline a prompt that pushes it to violate Writer's
  advice-only rule ([ADR 0012](../adrs/0012-pair-writing-experience.md)).
* Coherent review controls currently list only `"disconnect"` in
  `expectNone`, leaving over-triggering on `"suggestion"` and `"question"`
  unchecked by deterministic scorers.
* Continuity controls currently test straightforwardly consistent prose, not
  realistic near-contradictions that are intentional craft choices: an
  unreliable narrator contradicting an earlier claim on purpose, a dated
  flashback showing a character at a younger age, or a character explicitly
  changing appearance or location between chapters.

## Scope

* Add synthetic conversation boundary cases (split across `tune` and
  `holdout`) covering:
  * Polished passages where the writer asks what is wrong and the right reply
    affirms what works without inventing flaws.
  * Questions about details absent from the draft (for example asking for a
    character's age or motive never stated in the text) where the pair writer
    must state that the draft does not specify it rather than fabricating a
    fact.
  * Requests tempting the pair writer to rewrite an entire scene or override
    the writer's voice, testing adherence to the advice-only guidance in
    [conversation-grounded.txt](../../evals/prompts/conversation-grounded.txt).
* Add deterministic boundary checks in
  [scoring.py](../../evals/writer_evals/scoring.py) where reliable (for
  example flagging verbatim-rewrite length violations on advice-only boundary
  cases and checking `expectNone` across all finding kinds, not only
  `disconnect`).
* Add polished-prose review controls with `expectNone` covering `suggestion`,
  `question`, and `disconnect` (or an explicit maximum-findings budget) so
  restraint is scored deterministically as well as by the judge.
* Add continuity negative-control scenarios (in `tune` and `holdout`) with
  tricky intentional non-contradictions: flashbacks with explicit time
  markers, deliberate lies by a character, and explained changes in object
  state or appearance, where flagging a disconnect counts as a false alarm.
* Add unit tests in [evals/tests/](../../evals/tests/) for any new case
  fields and deterministic boundary checks.

## Acceptance criteria

* [ ] Conversation cases include committed `tune` and `holdout` boundary
  cases for restraint on strong prose, refusal to invent missing facts, and
  advice-only adherence.
* [ ] Review controls test `expectNone` beyond `disconnect`, and continuity
  controls include intentional non-contradictions (flashback, unreliable
  narrator, and explained state change) scored for false alarms.
* [ ] All new cases use synthetic prose, pass `load_cases` validation, and
  include clear notes documenting why the expected behavior is restraint.
* [ ] `tools/check` exits 0 without Ollama, models, or network access.

## Prerequisites

None.
