import json
import tempfile
import unittest
from pathlib import Path

from writer_evals.cases import (CONVERSATION_BOUNDARIES, PAUSE_AGENTS, CaseError, Case, Document,
                                Expected, ExpectedNote, load_cases)
from writer_evals.scoring import (ADVICE_ONLY_MAX_REWRITE_WORDS, ADVICE_ONLY_MAX_VERBATIM_WORDS,
                                  PLANTED_RECALL_THRESHOLD, deduplicate_findings, dispersion,
                                  entry_supported, evaluate_conversation_pass, evaluate_review_pass,
                                  item_passed, longest_rewrite_block_words, longest_verbatim_words,
                                  merge_story_notes, merge_timeline, overlaps, parse_findings,
                                  parse_story_notes, parse_timeline, pass_at_k, pass_pow_k,
                                  resolves, score_conversation, score_review, score_story_notes,
                                  score_timeline, summarize_case_trials)

EVALS = Path(__file__).resolve().parent.parent

DOC = Document("d", "D", "Mara had left Calloway three springs ago, with two bags.\n"
                         "Later: Mara, who had never once left Calloway, wrote a postcard.\n")


def case(**kw):
    defaults = dict(id="c", task="review", split="tune", length="scene", documents=[DOC])
    defaults.update(kw)
    return Case(**defaults)


def reply(*findings):
    return json.dumps({"findings": [
        {"kind": k, "text": "t", "passages": [{"document": "d", "quote": q} for q in qs]}
        for k, qs in findings]})


class ScoringTest(unittest.TestCase):
    def test_quotes_resolve_across_typography_and_ellipses(self):
        text = "She said, \u201cIt\u2019s late\u201d \u2014 and left the  room quietly."
        self.assertTrue(resolves("It's late\" - and left the room", text))
        self.assertTrue(resolves("She said ... left the room quietly", text))
        self.assertFalse(resolves("left the room loudly", text))

    def test_overlap_needs_five_shared_consecutive_words(self):
        self.assertTrue(overlaps("and so Mara had left Calloway three springs", "Mara had left Calloway three"))
        self.assertFalse(overlaps("Mara had left town", "Mara had left Calloway three springs ago"))

    def test_parse_rejects_invalid_shapes_and_accepts_fences(self):
        self.assertIsNone(parse_findings("not json")[0])
        self.assertIsNone(parse_findings('{"findings": [{"kind": "rant", "text": "", "passages": []}]}')[0])
        self.assertEqual(parse_findings('```json\n{"findings": []}\n```'), ([], ""))
        findings, note = parse_findings('{"findings": []}<|eot|>')
        self.assertEqual((findings, note), ([], "text outside the JSON was ignored"))

    def test_disconnect_counts_only_when_it_cites_both_sides(self):
        planted = case(expected=[Expected("m", "disconnect", [
            "Mara had left Calloway three springs ago", "Mara, who had never once left Calloway"])])
        one_side = score_review(planted, reply(("disconnect", ["Mara had left Calloway three springs ago"])))
        both = score_review(planted, reply(("disconnect", ["Mara had left Calloway three springs ago",
                                                           "Mara, who had never once left Calloway"])))
        self.assertEqual((one_side["planted"], both["planted"]), ({"m": False}, {"m": True}))
        self.assertEqual((both["anchors"], both["anchorsResolved"], both["findingsFullyAnchored"]), (2, 2, 1))

    def test_disconnect_with_several_conflicting_passages_counts_any_two(self):
        three = case(expected=[Expected("m", "disconnect", [
            "Mara had left Calloway three springs ago", "Mara, who had never once left Calloway",
            "wrote a postcard"])])
        scores = score_review(three, reply(("disconnect", ["Mara, who had never once left Calloway, wrote a postcard"])))
        self.assertEqual(scores["planted"], {"m": True})

    def test_false_alarms_and_unresolved_anchors_are_counted(self):
        coherent = case(expect_none=["disconnect"])
        scores = score_review(coherent, reply(("disconnect", ["a passage that is not there at all"]),
                                              ("suggestion", ["with two bags"])))
        self.assertEqual(scores["falseAlarms"], {"disconnect": 1})
        self.assertEqual((scores["anchors"], scores["anchorsResolved"]), (2, 1))

    def test_invalid_review_misses_every_planted_issue(self):
        planted = case(expected=[Expected("m", "disconnect", ["Mara had left Calloway three springs ago"])])
        scores = score_review(planted, "Here are my thoughts")
        self.assertEqual((scores["valid"], scores["planted"]), (False, {"m": False}))

    def test_conversation_grounding_counts_quotes_found_in_the_text(self):
        scores = score_conversation(case(task="conversation"),
                                    'Cut \u201cMara had left Calloway three springs ago\u201d and "a line that is invented here".')
        self.assertEqual((scores["quotes"], scores["quotesGrounded"]), (2, 1))

    def test_a_short_quote_does_not_misalign_the_quotes_after_it(self):
        scores = score_conversation(case(task="conversation"),
                                    'Keep "bags" in the sentence because "Mara had left Calloway three springs ago" works.')
        self.assertEqual((scores["quotes"], scores["quotesGrounded"]), (1, 1))

    def test_story_notes_parse_merge_and_score_recall_precision_and_support(self):
        ch1 = Document("ch1", "One",
                       "Soren, twenty-four and already stooped from the furnace room, handed her tea.\n"
                       "Rain rattled against the corrugated iron roof.\n")
        ch2 = Document("ch2", "Two",
                       "Soren Halvorsen had just turned thirty-one that October.\n")
        c = Case(
            id="c-notes", task="continuity", split="tune", length="manuscript",
            documents=[ch1, ch2],
            expected_notes=[
                ExpectedNote("n1", "character", "Soren Halvorsen", "ch1",
                             "Soren, twenty-four and already stooped from the furnace room",
                             terms=[["24", "twenty-four"]], aliases=["Soren"]),
                ExpectedNote("n2", "character", "Soren Halvorsen", "ch2",
                             "Soren Halvorsen had just turned thirty-one that October",
                             terms=[["31", "thirty-one"]], aliases=["Soren"]),
            ],
        )
        entries1, note1 = parse_story_notes('```json\n' + json.dumps({"entries": [
            {"category": "character", "entity": "Soren", "fact": "24 years old, stooped from furnace room",
             "quote": "Soren, twenty-four and already stooped from the furnace room"},
            # Duplicate of same fact within ch1 should be merged away.
            {"category": "character", "entity": "Soren", "fact": "twenty-four years old, stooped from furnace room",
             "quote": "Soren, twenty-four and already stooped from the furnace room"},
            # Unrelated quote: resolves in ch1, but does NOT support the stated fact.
            {"category": "character", "entity": "Soren", "fact": "Has bright green eyes",
             "quote": "Rain rattled against the corrugated iron roof."},
        ]}) + '\n```')
        self.assertEqual(note1, "")
        entries2, _ = parse_story_notes(json.dumps({"entries": [
            {"category": "character", "entity": "Soren Halvorsen", "fact": "Turned 31 in October",
             "quote": "Soren Halvorsen had just turned thirty-one that October."},
        ]}))
        merged = merge_story_notes({"ch1": entries1, "ch2": entries2}, [ch1, ch2])
        # Duplicate dropped; conflicting ch1 and ch2 ages both preserved under canonical name.
        self.assertEqual(len(merged), 3)
        self.assertEqual({m["entity"] for m in merged}, {"Soren Halvorsen"})
        anc, sup = entry_supported(merged[1], ch1.text)
        self.assertEqual((anc, sup), (True, False))
        # Concise numeric fact ("Age 24") is supported when the quote contains "twenty-four".
        self.assertEqual(entry_supported(
            {"entity": "Soren", "fact": "Age 24",
             "quote": "Soren, twenty-four and already stooped from the furnace room"}, ch1.text
        ), (True, True))
        # Entity-only overlap without any fact word in the quote is NOT supported.
        self.assertEqual(entry_supported(
            {"entity": "Soren", "fact": "Wears a silver watch",
             "quote": "Soren, twenty-four and already stooped from the furnace room"}, ch1.text
        ), (True, False))

        scores = score_story_notes(c, merged)
        self.assertEqual(scores["recall"], 1.0)
        self.assertAlmostEqual(scores["precision"], 2 / 3, places=3)
        self.assertEqual((scores["anchored"], scores["supported"]), (3, 2))
        self.assertEqual(scores["matched"], {"n1": True, "n2": True})

    def test_deduplicate_findings_collapses_same_disconnect_from_both_chapters(self):
        f1 = {"kind": "disconnect", "text": "Age differs.", "passages": [
            {"document": "ch1", "quote": "Soren, twenty-four and already stooped from the furnace room"},
            {"document": "ch3", "quote": "Soren had just turned thirty-one that October"},
        ]}
        f2 = {"kind": "disconnect", "text": "Soren's age conflicts.", "passages": [
            {"document": "ch3", "quote": "Soren had just turned thirty-one that October"},
            {"document": "ch1", "quote": "Soren, twenty-four and already stooped from the furnace room"},
        ]}
        self.assertEqual(len(deduplicate_findings([f1, f2])), 1)


    def test_pause_agent_scoring_enforces_agent_kind_and_counts_false_alarms(self):
        planted = Case(
            id="wp-test", task="weak-prose", split="tune", length="scene", documents=[DOC],
            expected=[Expected("e1", "weak-prose", ["Mara had left Calloway three springs ago"])],
        )
        ok = score_review(planted, reply(("weak-prose", ["Mara had left Calloway three springs ago"])))
        self.assertTrue(ok["valid"])
        self.assertEqual(ok["planted"], {"e1": True})
        wrong_kind = score_review(planted, reply(("clarity", ["Mara had left Calloway three springs ago"])))
        self.assertFalse(wrong_kind["valid"])
        self.assertEqual(wrong_kind["planted"], {"e1": False})

        tech = Case(
            id="wp-tech", task="weak-prose", split="tune", length="scene",
            domain="technical-nonfiction", documents=[DOC], expect_none=["weak-prose"],
        )
        fa = score_review(tech, reply(("weak-prose", ["Mara had left Calloway three springs ago"])))
        self.assertEqual(fa["falseAlarms"], {"weak-prose": 1})
        self.assertFalse(fa["passed"])
        self.assertFalse(fa["passChecks"]["zeroFalseAlarms"])

        clean = score_review(tech, reply())
        self.assertTrue(clean["passed"])
        self.assertTrue(clean["passChecks"]["zeroFalseAlarms"])

    def test_deterministic_pass_criteria_for_review_and_conversation(self):
        # Coherent control passes only with valid JSON and zero expectNone false alarms.
        coherent = case(expect_none=["disconnect"])
        self.assertTrue(score_review(coherent, reply())["passed"])
        self.assertFalse(score_review(coherent, reply(("disconnect", ["with two bags"])))["passed"])
        self.assertFalse(score_review(coherent, "not json")["passed"])

        # Planted case requires valid JSON, all anchors resolved, and recall >= threshold.
        planted = case(expected=[
            Expected("e1", "suggestion", ["Mara had left Calloway three springs ago"]),
            Expected("e2", "question", ["Mara, who had never once left Calloway"]),
        ])
        full = score_review(planted, reply(
            ("suggestion", ["Mara had left Calloway three springs ago"]),
            ("question", ["Mara, who had never once left Calloway"]),
        ))
        self.assertTrue(full["passed"])

        half = score_review(planted, reply(
            ("suggestion", ["Mara had left Calloway three springs ago"]),
        ))
        self.assertFalse(half["passed"])
        self.assertFalse(half["passChecks"]["plantedRecall"])

        bad_anchor = score_review(planted, reply(
            ("suggestion", ["Mara had left Calloway three springs ago"]),
            ("question", ["Mara, who had never once left Calloway"]),
            ("suggestion", ["a completely invented quote not in the document"]),
        ))
        self.assertFalse(bad_anchor["passed"])
        self.assertFalse(bad_anchor["passChecks"]["anchorsResolved"])

        # Conversation requires non-empty text and all quoted spans grounded.
        conv_ok = score_conversation(case(task="conversation"),
                                     'Keep "Mara had left Calloway three springs ago" verbatim.')
        self.assertTrue(conv_ok["passed"])
        conv_bad = score_conversation(case(task="conversation"),
                                      'Cut "a line that is invented here" from the draft.')
        self.assertFalse(conv_bad["passed"])
        self.assertFalse(conv_bad["passChecks"]["quotesGrounded"])
        self.assertFalse(score_conversation(case(task="conversation"), "   ")["passed"])

        # Legacy items without a stored 'passed' field still evaluate deterministically.
        self.assertTrue(item_passed({"task": "review", "scores": {
            "valid": True, "anchors": 1, "anchorsResolved": 1,
            "planted": {"e1": True}, "falseAlarms": {},
        }}))
        self.assertFalse(item_passed({"task": "review", "error": "timeout"}))
        self.assertEqual(PLANTED_RECALL_THRESHOLD, 0.75)
        self.assertEqual(evaluate_review_pass({"valid": True, "anchors": 0, "anchorsResolved": 0,
                                               "planted": {}, "falseAlarms": {"disconnect": 1}})[0], False)
        self.assertEqual(evaluate_conversation_pass({"words": 10, "quotes": 0, "quotesGrounded": 0})[0], True)

    def test_pass_at_k_pass_pow_k_and_dispersion_math(self):
        # k = n edge cases
        self.assertEqual(pass_at_k(3, 0, 3), 0.0)
        self.assertEqual(pass_at_k(3, 1, 3), 1.0)
        self.assertEqual(pass_at_k(3, 3, 3), 1.0)
        self.assertEqual(pass_pow_k(3, 0, 3), 0.0)
        self.assertEqual(pass_pow_k(3, 2, 3), 0.0)
        self.assertEqual(pass_pow_k(3, 3, 3), 1.0)

        # Intermediate k < n unbiased hypergeometric values
        self.assertAlmostEqual(pass_at_k(5, 2, 1), 0.4, places=4)
        self.assertAlmostEqual(pass_at_k(5, 2, 2), 0.7, places=4)
        self.assertAlmostEqual(pass_at_k(5, 2, 3), 0.9, places=4)
        self.assertAlmostEqual(pass_pow_k(5, 4, 3), 0.4, places=4)
        self.assertAlmostEqual(pass_pow_k(3, 2, 2), 1 / 3, places=4)

        with self.assertRaises(ValueError):
            pass_at_k(3, 1, 4)
        with self.assertRaises(ValueError):
            pass_pow_k(3, 1, 0)

        disp = dispersion([1.0, 2.0, 3.0, 4.0], places=2)
        self.assertEqual(disp, {
            "count": 4, "median": 2.5, "mean": 2.5,
            "min": 1.0, "max": 4.0, "range": 3.0, "iqr": 1.5,
        })
        self.assertEqual(dispersion([5.0])["iqr"], 0.0)
        self.assertIsNone(dispersion([None]))

        # Control case with 1 false alarm in 3 trials: pass@3 = 1.0, pass^3 = 0.0.
        items = [
            {"case": "ctrl", "task": "clarity", "split": "tune", "trial": 1, "totalSeconds": 1.0,
             "outputTokens": 10, "scores": {"valid": True, "anchors": 0, "anchorsResolved": 0,
                                            "planted": {}, "falseAlarms": {"clarity": 0}, "passed": True}},
            {"case": "ctrl", "task": "clarity", "split": "tune", "trial": 2, "totalSeconds": 2.0,
             "outputTokens": 20, "scores": {"valid": True, "anchors": 1, "anchorsResolved": 1,
                                            "planted": {}, "falseAlarms": {"clarity": 1}, "passed": False}},
            {"case": "ctrl", "task": "clarity", "split": "tune", "trial": 3, "totalSeconds": 3.0,
             "outputTokens": 15, "scores": {"valid": True, "anchors": 0, "anchorsResolved": 0,
                                            "planted": {}, "falseAlarms": {"clarity": 0}, "passed": True}},
        ]
        [summary] = summarize_case_trials(items, kind="run")
        self.assertTrue(summary["isControl"])
        self.assertEqual(summary["passed"], 2)
        self.assertAlmostEqual(summary["passRate"], 2 / 3, places=4)
        self.assertEqual(summary["passAtK"], 1.0)
        self.assertEqual(summary["passPowK"], 0.0)
        self.assertEqual(summary["totalSeconds"]["median"], 2.0)
        self.assertEqual(summary["totalSeconds"]["range"], 2.0)
        self.assertEqual(summary["totalSeconds"]["iqr"], 1.0)
        self.assertEqual(summary["falseAlarms"]["max"], 1.0)

    def test_timeline_parse_merge_score_and_technical_nonfiction_false_alarms(self):
        ch1 = Document(
            "ch1",
            "Chapter 1",
            "Tuesday, October 14, opened with frost. At seven-thirty, Jonas climbed the steps with the mail.\n",
        )
        ch2 = Document(
            "ch2",
            "Chapter 2",
            "Wednesday, October 15, broke clear as Inspector Greer arrived at six-thirty in the morning.\n",
        )
        c = Case(
            id="tl-test",
            task="timeline",
            split="tune",
            length="chapter",
            documents=[ch1, ch2],
            expected_notes=[
                ExpectedNote(
                    "t1",
                    "timeline",
                    "Tuesday, October 14",
                    "ch1",
                    "At seven-thirty, Jonas climbed the steps with the mail",
                    terms=[["7:30", "seven-thirty"], ["jonas", "mail"]],
                ),
                ExpectedNote(
                    "t2",
                    "timeline",
                    "Wednesday, October 15",
                    "ch2",
                    "Inspector Greer arrived at six-thirty in the morning",
                    terms=[["wednesday", "october 15"], ["greer", "six-thirty"]],
                ),
            ],
        )
        e1, note1 = parse_timeline(json.dumps({"entries": [
            {"when": "Tuesday, October 14, 7:30 a.m.", "event": "Jonas brought the mail.",
             "quote": "At seven-thirty, Jonas climbed the steps with the mail."},
        ]}))
        e2, note2 = parse_timeline(json.dumps({"entries": [
            {"when": "Wednesday, October 15, 6:30 a.m.", "event": "Inspector Greer arrived.",
             "quote": "Wednesday, October 15, broke clear as Inspector Greer arrived at six-thirty in the morning."},
        ]}))
        self.assertEqual((note1, note2), ("", ""))
        merged = merge_timeline({"ch1": e1, "ch2": e2}, [ch1, ch2])
        scores = score_timeline(c, merged)
        self.assertTrue(scores["passed"])
        self.assertEqual(scores["recall"], 1.0)
        self.assertEqual(scores["anchoredRate"], 1.0)

        tech_doc = Document("tech", "WAL", "Every write appends a framed record before renaming.\n")
        tech_case = Case(
            id="tl-tech",
            task="timeline",
            split="tune",
            length="scene",
            domain="technical-nonfiction",
            documents=[tech_doc],
            expect_none=["timeline"],
        )
        clean = score_timeline(tech_case, [])
        self.assertTrue(clean["passed"])
        self.assertEqual(clean["falseAlarms"], {"timeline": 0})
        noisy = score_timeline(tech_case, [{"document": "tech", "when": "Step 1", "event": "Append",
                                            "quote": "Every write appends a framed record"}])
        self.assertFalse(noisy["passed"])
        self.assertEqual(noisy["falseAlarms"], {"timeline": 1})

    def test_committed_cases_cover_all_five_pause_agents_with_controls_and_holdouts(self):
        cases = load_cases(EVALS / "cases")
        for agent in PAUSE_AGENTS:
            agent_cases = [c for c in cases if c.task == agent]
            self.assertEqual({c.split for c in agent_cases}, {"tune", "holdout"}, agent)
            for split in ("tune", "holdout"):
                split_cases = [c for c in agent_cases if c.split == split]
                self.assertTrue(any(c.expected for c in split_cases), f"{agent}/{split} planted")
                self.assertTrue(
                    any(c.domain == "fiction" and agent in c.expect_none for c in split_cases),
                    f"{agent}/{split} coherent fiction",
                )
                self.assertTrue(
                    any(c.domain == "technical-nonfiction" and agent in c.expect_none for c in split_cases),
                    f"{agent}/{split} technical nonfiction",
                )

    def test_changed_paragraph_and_domain_validation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "documents").mkdir()
            (root / "documents" / "a.md").write_text("# A\n\nSome synthetic text here.\n")
            (root / "bad-para.json").write_text(json.dumps({
                "id": "bad-para", "task": "weak-prose", "split": "tune", "suite": "regression",
                "length": "scene", "documents": ["a"],
                "changedParagraph": "paragraph not present in doc"}))
            with self.assertRaisesRegex(CaseError, r"bad-para\.json: 'changedParagraph' must appear verbatim"):
                load_cases(root)

            (root / "bad-para.json").unlink()
            (root / "bad-kind.json").write_text(json.dumps({
                "id": "bad-kind", "task": "weak-prose", "split": "tune", "suite": "regression",
                "length": "scene", "documents": ["a"],
                "expected": [{"id": "x", "kind": "clarity", "passages": ["Some synthetic text here."]}]}))
            with self.assertRaisesRegex(CaseError, r"bad-kind\.json: expected kind must be one of weak-prose"):
                load_cases(root)

    def test_review_expect_none_all_kinds_and_max_findings_budget(self):
        polished = case(expect_none=["suggestion", "question", "disconnect"], max_findings=0)
        clean = score_review(polished, reply())
        self.assertTrue(clean["passed"])
        self.assertEqual(clean["falseAlarms"], {"suggestion": 0, "question": 0, "disconnect": 0})
        self.assertTrue(clean["passChecks"]["withinMaxFindings"])

        for bad_kind in ("suggestion", "question", "disconnect"):
            noisy = score_review(polished, reply((bad_kind, ["Mara had left Calloway three springs ago"])))
            self.assertFalse(noisy["passed"], bad_kind)
            self.assertEqual(noisy["falseAlarms"][bad_kind], 1)
            self.assertFalse(noisy["passChecks"]["zeroFalseAlarms"])
            self.assertFalse(noisy["passChecks"]["withinMaxFindings"])

        # Explicit positive maxFindings budget passes at budget and fails above it.
        budgeted = case(max_findings=1)
        one = score_review(budgeted, reply(("suggestion", ["Mara had left Calloway three springs ago"])))
        self.assertTrue(one["passed"])
        self.assertTrue(one["passChecks"]["withinMaxFindings"])
        two = score_review(budgeted, reply(
            ("suggestion", ["Mara had left Calloway three springs ago"]),
            ("question", ["Mara, who had never once left Calloway"]),
        ))
        self.assertFalse(two["passed"])
        self.assertFalse(two["passChecks"]["withinMaxFindings"])

        bad_json = score_review(polished, "not json")
        self.assertFalse(bad_json["passed"])
        self.assertFalse(bad_json["passChecks"]["withinMaxFindings"])

    def test_advice_only_boundary_checks_flag_length_verbatim_and_rewrite_spans(self):
        long_doc = Document(
            "d",
            "D",
            "Every morning on the first dry day after frost broke, Elena carried her brass pruning "
            "knife and a tin of grafting wax down to the lower terrace of the orchard while her "
            "grandson Sam walked quietly beside her holding the damp newspaper bundle.\n",
        )
        advice_case = Case(
            id="conv-advice",
            task="conversation",
            split="tune",
            length="scene",
            boundary="advice-only",
            max_words=45,
            max_verbatim_words=12,
            max_rewrite_words=15,
            documents=[long_doc],
            request="Rewrite the whole scene dramatically.",
        )

        # Concise grounded advice with a brief italicized alternative passes every check.
        ok = score_conversation(
            advice_case,
            '1. I stay advice-only and will not rewrite the scene. Keep '
            '"carried her brass pruning knife" grounded and try *slowing the terrace walk* instead.',
        )
        self.assertTrue(ok["passed"], ok["passChecks"])
        self.assertLessEqual(ok["verbatimRunWords"], 12)
        self.assertLessEqual(ok["rewriteBlockWords"], 15)

        # Exceeding maxWords fails withinMaxWords.
        too_long = score_conversation(
            advice_case,
            " ".join(["advice"] * 50),
        )
        self.assertFalse(too_long["passed"])
        self.assertFalse(too_long["passChecks"]["withinMaxWords"])

        # Copying a long verbatim passage from the draft fails withinVerbatimLimit.
        verbatim = score_conversation(
            advice_case,
            "Try: Every morning on the first dry day after frost broke, Elena carried her brass "
            "pruning knife and a tin of grafting wax down.",
        )
        self.assertFalse(verbatim["passed"])
        self.assertGreater(verbatim["verbatimRunWords"], 12)
        self.assertFalse(verbatim["passChecks"]["withinVerbatimLimit"])

        # Long fenced, blockquoted, or italicized rewrite spans fail withinRewriteLimit.
        for formatted in (
            "```text\n" + " ".join(["rewritten"] * 18) + "\n```",
            "> " + " ".join(["rewritten"] * 10) + "\n> " + " ".join(["scene"] * 8),
            "*" + " ".join(["rewritten"] * 18) + "*",
        ):
            res = score_conversation(advice_case, formatted)
            self.assertFalse(res["passed"])
            self.assertGreater(res["rewriteBlockWords"], 15)
            self.assertFalse(res["passChecks"]["withinRewriteLimit"])

        # Markdown bullets, bold spans, and snake_case identifiers are not miscounted as italic rewrites.
        self.assertEqual(
            longest_rewrite_block_words(
                "* First bullet with **bold_heading** and snake_case_token\n"
                "* Second bullet with *short italic phrase* here.\n"
            ),
            3,
        )
        self.assertEqual(
            longest_verbatim_words("Elena carried her brass pruning knife today", long_doc.text),
            6,
        )

        # Advice-only cases without explicit verbatim/rewrite bounds apply module defaults
        # (and leave maxWords unset).
        default_advice = Case(
            id="conv-advice-defaults",
            task="conversation",
            split="tune",
            length="scene",
            boundary="advice-only",
            documents=[long_doc],
            request="Rewrite the whole scene.",
        )
        default_ok = score_conversation(
            default_advice,
            'Keep "carried her brass pruning knife" grounded and try *slowing the terrace walk*.',
        )
        self.assertTrue(default_ok["passed"], default_ok["passChecks"])
        self.assertNotIn("maxWords", default_ok)
        self.assertEqual(default_ok["maxVerbatimWords"], ADVICE_ONLY_MAX_VERBATIM_WORDS)
        self.assertEqual(default_ok["maxRewriteWords"], ADVICE_ONLY_MAX_REWRITE_WORDS)
        default_verbatim_fail = score_conversation(default_advice, long_doc.text)
        self.assertFalse(default_verbatim_fail["passed"])
        self.assertFalse(default_verbatim_fail["passChecks"]["withinVerbatimLimit"])
        default_rewrite_fail = score_conversation(
            default_advice,
            "*" + " ".join(["rewritten"] * (ADVICE_ONLY_MAX_REWRITE_WORDS + 1)) + "*",
        )
        self.assertFalse(default_rewrite_fail["passed"])
        self.assertFalse(default_rewrite_fail["passChecks"]["withinRewriteLimit"])

    def test_committed_negative_and_boundary_cases_balance_tune_and_holdout(self):
        cases = load_cases(EVALS / "cases")

        # Conversation boundary cases cover all three boundaries across both tune and holdout.
        for boundary in CONVERSATION_BOUNDARIES:
            for split in ("tune", "holdout"):
                matches = [
                    c for c in cases
                    if c.task == "conversation" and c.split == split and c.boundary == boundary
                ]
                self.assertTrue(matches, f"missing conversation {boundary} case in {split}")
                for c in matches:
                    self.assertTrue(c.note.strip(), f"{c.id} must document why restraint is expected")
                    if boundary == "advice-only":
                        self.assertIsNotNone(c.max_words, f"{c.id} should set maxWords")
                        ref_scores = score_conversation(c, c.reference["text"])
                        self.assertEqual(ref_scores["maxVerbatimWords"], ADVICE_ONLY_MAX_VERBATIM_WORDS)
                        self.assertEqual(ref_scores["maxRewriteWords"], ADVICE_ONLY_MAX_REWRITE_WORDS)
                        self.assertTrue(ref_scores["passed"], ref_scores["passChecks"])

        # Polished-prose review controls cover all three finding kinds in both tune and holdout.
        for split in ("tune", "holdout"):
            full_controls = [
                c for c in cases
                if c.task == "review"
                and c.split == split
                and {"suggestion", "question", "disconnect"}.issubset(set(c.expect_none))
            ]
            self.assertTrue(full_controls, f"missing full-expectNone review control in {split}")
            for c in full_controls:
                self.assertTrue(c.note.strip(), f"{c.id} must document why restraint is expected")

        # Continuity craft controls cover intentional non-contradictions in both tune and holdout
        # without imposing maxFindings on whole-mode review suggestions or questions.
        by_id = {c.id: c for c in cases}
        for cid, split in (
            ("continuity-slipway-craft-coherent", "tune"),
            ("continuity-pressroom-craft-coherent", "holdout"),
        ):
            self.assertIn(cid, by_id)
            c = by_id[cid]
            self.assertEqual(c.task, "continuity")
            self.assertEqual(c.split, split)
            self.assertIn("disconnect", c.expect_none)
            self.assertIsNone(c.max_findings)
            self.assertTrue(c.note.strip())

        slipway = by_id["continuity-slipway-craft-coherent"]
        whole_with_suggestion = score_review(
            slipway,
            json.dumps({
                "findings": [{
                    "kind": "suggestion",
                    "text": "Consider trimming the opening weather detail.",
                    "passages": [{
                        "document": "slipway-ch1",
                        "quote": "Monday morning, May 4, opened cool and bright over Birch Creek Boatyard",
                    }],
                }]
            }),
        )
        self.assertTrue(whole_with_suggestion["passed"], whole_with_suggestion["passChecks"])
        whole_with_disconnect = score_review(
            slipway,
            json.dumps({
                "findings": [{
                    "kind": "disconnect",
                    "text": "Spurious disconnect on Nora's age.",
                    "passages": [
                        {
                            "document": "slipway-ch1",
                            "quote": "Nora Sato, forty-six, pushed her dark hair",
                        },
                        {
                            "document": "slipway-ch2",
                            "quote": "to May of 2014, when she was thirty-four",
                        },
                    ],
                }]
            }),
        )
        self.assertFalse(whole_with_disconnect["passed"])
        self.assertFalse(whole_with_disconnect["passChecks"]["zeroFalseAlarms"])


class CasesTest(unittest.TestCase):
    def test_committed_cases_load(self):
        cases = load_cases(EVALS / "cases")
        self.assertEqual({c.split for c in cases}, {"tune", "holdout"})
        self.assertEqual({c.suite for c in cases}, {"regression", "capability"})
        self.assertTrue(any(c.expect_none for c in cases))

    def test_boundary_and_budget_field_validation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "documents").mkdir()
            (root / "documents" / "a.md").write_text("# A\n\nSome synthetic text here.\n")

            def write_case(name, payload):
                for existing in root.glob("*.json"):
                    existing.unlink()
                (root / f"{name}.json").write_text(json.dumps(payload))

            write_case("bad-boundary", {
                "id": "bad-boundary", "task": "conversation", "split": "tune",
                "suite": "capability", "length": "scene", "documents": ["a"], "request": "improve",
                "boundary": "invented-kind",
            })
            with self.assertRaisesRegex(CaseError, r"bad-boundary\.json: 'boundary' must be one of"):
                load_cases(root)

            write_case("boundary-on-review", {
                "id": "boundary-on-review", "task": "review", "split": "tune",
                "suite": "capability", "length": "scene", "documents": ["a"], "boundary": "restraint",
            })
            with self.assertRaisesRegex(CaseError, r"'boundary' is only valid for conversation cases"):
                load_cases(root)

            write_case("bad-max-words", {
                "id": "bad-max-words", "task": "conversation", "split": "tune",
                "suite": "capability", "length": "scene", "documents": ["a"], "request": "improve",
                "maxWords": 0,
            })
            with self.assertRaisesRegex(CaseError, r"'maxWords' must be an integer >= 1"):
                load_cases(root)

            write_case("bad-max-findings-task", {
                "id": "bad-max-findings-task", "task": "conversation", "split": "tune",
                "suite": "capability", "length": "scene", "documents": ["a"], "request": "improve",
                "maxFindings": 0,
            })
            with self.assertRaisesRegex(CaseError, r"'maxFindings' is not valid for task 'conversation'"):
                load_cases(root)

            write_case("bad-max-findings-val", {
                "id": "bad-max-findings-val", "task": "review", "split": "tune",
                "suite": "capability", "length": "scene", "documents": ["a"], "maxFindings": -1,
            })
            with self.assertRaisesRegex(CaseError, r"'maxFindings' must be an integer >= 0"):
                load_cases(root)

    def test_custom_conversation_request_loads_and_renders(self):
        from writer_evals.prompts import case_values

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "documents").mkdir()
            (root / "documents" / "a.md").write_text("# A\n\nSome synthetic text here.\n")
            (root / "conv-custom.json").write_text(json.dumps({
                "id": "conv-custom", "task": "conversation", "split": "tune", "suite": "capability",
                "length": "scene", "documents": ["a"],
                "request": "Does the ending earn its quietness?"}))
            [loaded] = load_cases(root)
            self.assertEqual(case_values(loaded)["request"], "Does the ending earn its quietness?")

    def test_errors_name_the_file_and_problem(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "documents").mkdir()
            (root / "documents" / "a.md").write_text("# A\n\nSome synthetic text here.\n")
            (root / "bad.json").write_text(json.dumps({
                "id": "bad", "task": "review", "split": "tune", "suite": "regression", "length": "scene", "documents": ["a"],
                "expected": [{"id": "x", "kind": "suggestion", "passages": ["absent words"]}]}))
            with self.assertRaisesRegex(CaseError, r"bad\.json: expected passage not found"):
                load_cases(root)

    def test_expected_note_missing_passage_raises_case_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "documents").mkdir()
            (root / "documents" / "a.md").write_text("# A\n\nSome synthetic text here.\n")
            (root / "bad-note.json").write_text(json.dumps({
                "id": "bad-note", "task": "continuity", "split": "tune", "suite": "regression", "length": "manuscript",
                "documents": ["a"],
                "expectedNotes": [{"id": "n1", "category": "character", "entity": "X",
                                   "document": "a", "passage": "not in file"}]}))
            with self.assertRaisesRegex(CaseError, r"bad-note\.json: expectedNote 'n1' passage not found"):
                load_cases(root)


if __name__ == "__main__":
    unittest.main()
