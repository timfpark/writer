import json
import tempfile
import unittest
from pathlib import Path

from writer_evals.cases import Case, CaseError, Document, Expected, ExpectedNote, load_cases
from writer_evals.cli import main
from writer_evals.runtimes import FakeRuntime, Generation
from writer_evals.verify import verify_case, verify_cases

EVALS = Path(__file__).resolve().parent.parent


class ReferenceVerificationTest(unittest.TestCase):
    def test_every_committed_case_has_verified_reference_solution(self):
        cases = load_cases(EVALS / "cases")
        self.assertGreater(len(cases), 0)
        results = verify_cases(cases, require_reference=True)
        failures = [(r.case_id, r.errors) for r in results if not r.passed]
        self.assertEqual(failures, [])

    def test_saltworks_cleanup_removes_accidental_contradictions_while_preserving_planted_mill(self):
        text = (EVALS / "cases" / "documents" / "saltworks.md").read_text(encoding="utf-8")
        # Accidental LLM contradictions removed:
        for unwanted in (
            "Peadar\u2019s Pride",
            "Mary Rose",
            "Ma\u2019s got stew",
            "Breathnach boy",
            "thirty-two",
            "peeling green trim",
            "diminished in number",
        ):
            self.assertNotIn(unwanted, text)
        # Planted mill-status passages remain verbatim and verified:
        cases = {c.id: c for c in load_cases(EVALS / "cases")}
        res = verify_case(cases["review-saltworks"], require_reference=True)
        self.assertTrue(res.passed, res.errors)
        self.assertEqual(res.details["scores"]["planted"], {"mill-status": True})

    def test_verify_case_catches_missing_ungrounded_missed_and_false_alarm_references(self):
        doc = Document(
            "d",
            "D",
            "Mara had left Calloway three springs ago, with two bags.\n"
            "Later: Mara, who had never once left Calloway, wrote a postcard.\n",
        )
        planted = Case(
            id="rev-test",
            task="review",
            split="tune",
            length="scene",
            documents=[doc],
            expected=[
                Expected(
                    "m",
                    "disconnect",
                    [
                        "Mara had left Calloway three springs ago",
                        "Mara, who had never once left Calloway",
                    ],
                )
            ],
            expect_none=["question"],
        )
        # Missing reference fails when required.
        missing = verify_case(planted, require_reference=True)
        self.assertFalse(missing.passed)
        self.assertIn("missing 'reference'", missing.errors[0])

        # Missed planted issue fails.
        planted.reference = {"findings": []}
        missed = verify_case(planted, require_reference=True)
        self.assertFalse(missed.passed)
        self.assertTrue(any("missed planted issues: m" in e for e in missed.errors))

        # Ungrounded quote fails.
        planted.reference = {
            "findings": [
                {
                    "kind": "disconnect",
                    "text": "Conflict",
                    "passages": [
                        {"document": "d", "quote": "Mara had left Calloway three springs ago"},
                        {"document": "d", "quote": "Mara, who had never once left Calloway"},
                        {"document": "d", "quote": "invented quote that is not in the document"},
                    ],
                }
            ]
        }
        ungrounded = verify_case(planted, require_reference=True)
        self.assertFalse(ungrounded.passed)
        self.assertTrue(any("unresolved anchors" in e for e in ungrounded.errors))

        # False alarm fails.
        planted.reference = {
            "findings": [
                {
                    "kind": "disconnect",
                    "text": "Conflict",
                    "passages": [
                        {"document": "d", "quote": "Mara had left Calloway three springs ago"},
                        {"document": "d", "quote": "Mara, who had never once left Calloway"},
                    ],
                },
                {
                    "kind": "question",
                    "text": "Spurious question.",
                    "passages": [{"document": "d", "quote": "with two bags"}],
                },
            ]
        }
        fa = verify_case(planted, require_reference=True)
        self.assertFalse(fa.passed)
        self.assertTrue(any("false alarms" in e for e in fa.errors))

        # Conversation without grounded quotes fails.
        conv = Case(
            id="conv-test",
            task="conversation",
            split="tune",
            length="scene",
            documents=[doc],
            request="improve",
            reference={"text": 'Cut "totally fabricated quote not in text" here.'},
        )
        conv_bad = verify_case(conv, require_reference=True)
        self.assertFalse(conv_bad.passed)
        self.assertTrue(any("ungrounded quotes" in e for e in conv_bad.errors))

        # Advice-only conversation reference violating deterministic rewrite bounds fails.
        advice = Case(
            id="conv-advice-test",
            task="conversation",
            split="tune",
            length="scene",
            boundary="advice-only",
            max_words=20,
            max_verbatim_words=6,
            max_rewrite_words=8,
            documents=[doc],
            request="Rewrite the whole scene.",
            reference={"text": 'Keep "Mara had left Calloway three springs ago, with two bags" '
                               'and *rewrite every single word of this scene in a faster dramatic voice*.'},
        )
        advice_bad = verify_case(advice, require_reference=True)
        self.assertFalse(advice_bad.passed)
        self.assertTrue(any("withinMaxWords" in e or "withinVerbatimLimit" in e for e in advice_bad.errors))

        # Review reference exceeding maxFindings fails.
        budgeted = Case(
            id="rev-budget",
            task="review",
            split="tune",
            length="scene",
            documents=[doc],
            max_findings=0,
            reference={
                "findings": [
                    {
                        "kind": "suggestion",
                        "text": "Tighten the opening.",
                        "passages": [{"document": "d", "quote": "Mara had left Calloway three springs ago"}],
                    }
                ]
            },
        )
        budget_bad = verify_case(budgeted, require_reference=True)
        self.assertFalse(budget_bad.passed)
        self.assertTrue(any("withinMaxFindings" in e for e in budget_bad.errors))

    def test_malformed_reference_rejected_by_loader(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "documents").mkdir()
            (root / "documents" / "a.md").write_text("# A\n\nSome synthetic prose here.\n", encoding="utf-8")
            (root / "bad-ref.json").write_text(
                json.dumps(
                    {
                        "id": "bad-ref",
                        "task": "review",
                        "split": "tune",
                        "suite": "regression",
                        "length": "scene",
                        "documents": ["a"],
                        "reference": {"wrongKey": []},
                    }
                ),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(CaseError, r"bad-ref\.json: 'reference' must be an object with a 'findings' list"):
                load_cases(root)

    def test_verify_cases_cli_exits_0_on_committed_cases_and_1_on_failing_case(self):
        lines, errors = [], []
        rc = main(["verify-cases", "--case", "review-harbor", "--case", "continuity-bellfoundry"],
                  out=lines.append, err=errors.append)
        self.assertEqual(rc, 0)
        self.assertIn("Verified 2 case(s): 2 passed, 0 failed.", lines[-1])

        with tempfile.TemporaryDirectory() as tmp:
            cases_dir = Path(tmp) / "cases"
            (cases_dir / "documents").mkdir(parents=True)
            (cases_dir / "documents" / "a.md").write_text("# A\n\nSome synthetic prose here.\n", encoding="utf-8")
            (cases_dir / "rev-no-ref.json").write_text(
                json.dumps(
                    {
                        "id": "rev-no-ref",
                        "task": "review",
                        "split": "tune",
                        "suite": "regression",
                        "length": "scene",
                        "documents": ["a"],
                    }
                ),
                encoding="utf-8",
            )
            lines2, errors2 = [], []
            rc2 = main(["--cases-dir", str(cases_dir), "verify-cases"],
                       out=lines2.append, err=errors2.append)
            self.assertEqual(rc2, 1)
            self.assertIn("FAIL rev-no-ref", lines2[-1])


class InspectCliTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.configs = self.tmp / "configs.json"
        self.configs.write_text(
            json.dumps(
                {
                    "defaults": {"options": {"seed": 1}, "review": {"options": {"num_predict": 500}}},
                    "configs": [
                        {"name": "fake-a", "runtime": "fake", "model": "fake:a"},
                        {"name": "judge-x", "runtime": "fake", "model": "fake:judge"},
                    ],
                }
            ),
            encoding="utf-8",
        )
        self.results = self.tmp / "results"
        self.raw = self.tmp / "raw"
        self.lines, self.errors = [], []

    def tearDown(self):
        self._tmp.cleanup()

    def _run_cli(self, runtime, *args):
        argv = [
            "--configs", str(self.configs),
            "--results-dir", str(self.results),
            "--raw-dir", str(self.raw),
            *args,
        ]
        return main(argv, runtime=runtime, out=self.lines.append, err=self.errors.append)

    def test_inspect_run_summary_with_failures_false_alarms_ungrounded_judges_and_thinking(self):
        def scripted(model, messages):
            system = messages[0]["content"]
            user = messages[1]["content"]
            if "judging ONLY ONE criterion" in system:
                return json.dumps({"score": "3", "rationale": "Judge saw one false alarm and a missed thread."})
            if "review" in system.lower() or "background" in system.lower():
                if "grafting" in user:
                    return Generation(
                        text=json.dumps({"findings": []}),
                        thinking="No disconnect found in grafting.",
                    )
                # review-harbor: hits weak-paragraph, misses unopened-letter, adds disconnect false alarm + ungrounded quote.
                return Generation(
                    text=json.dumps(
                        {
                            "findings": [
                                {
                                    "kind": "suggestion",
                                    "text": "Cut the cliché fear paragraph.",
                                    "passages": [
                                        {"document": "harbor-light", "quote": "Her heart was pounding like a drum."}
                                    ],
                                },
                                {
                                    "kind": "disconnect",
                                    "text": "Spurious disconnect on the boat.",
                                    "passages": [
                                        {
                                            "document": "harbor-light",
                                            "quote": "A completely fabricated line not in harbor-light.",
                                        }
                                    ],
                                },
                            ]
                        }
                    ),
                    thinking="Checking harbor-light carefully before emitting JSON.",
                )
            # Conversation with one ungrounded quote.
            return Generation(
                text='Keep "Her heart was pounding like a drum." out, and revise "an invented line never written here".',
                thinking="Drafting concise advice for harbor-light.",
            )

        rt = FakeRuntime(reply=scripted)
        self.assertEqual(
            self._run_cli(
                rt,
                "run",
                "fake-a",
                "--case", "review-harbor",
                "--case", "review-grafting-coherent",
                "--case", "conv-harbor-improve",
            ),
            0,
        )
        [result_path] = self.results.glob("*.json")
        self.assertEqual(self._run_cli(rt, "judge", "judge-x", str(result_path)), 0)

        # Full inspect (default hides thinking traces).
        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path)), 0)
        report = self.lines[-1]
        self.assertIn("Config: fake-a | Model: fake:a", report)
        self.assertIn("Prompts:", report)
        self.assertIn("### review-harbor [review, tune]", report)
        self.assertIn("### review-grafting-coherent [review, tune]", report)
        self.assertIn("Missed planted issues (1/2):", report)
        self.assertIn("unopened-letter", report)
        self.assertIn("False alarms (disconnect=1):", report)
        self.assertIn("Spurious disconnect on the boat.", report)
        self.assertIn("Ungrounded quotes (1):", report)
        self.assertIn("A completely fabricated line not in harbor-light.", report)
        self.assertIn("an invented line never written here", report)
        self.assertIn("Judge saw one false alarm and a missed thread.", report)
        self.assertNotIn("Checking harbor-light carefully", report)

        # --failures-only omits passing review-grafting-coherent and keeps failing items.
        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path), "--failures-only"), 0)
        fail_report = self.lines[-1]
        self.assertIn("review-harbor", fail_report)
        self.assertIn("conv-harbor-improve", fail_report)
        self.assertNotIn("### review-grafting-coherent", fail_report)

        # --case and --thinking filter to one case and reveal thinking trace.
        self.lines.clear()
        self.assertEqual(
            self._run_cli(rt, "inspect", str(result_path), "--case", "review-harbor", "--thinking"),
            0,
        )
        case_report = self.lines[-1]
        self.assertIn("### review-harbor", case_report)
        self.assertNotIn("### conv-harbor-improve", case_report)
        self.assertIn("Checking harbor-light carefully before emitting JSON.", case_report)

    def test_inspect_continuity_shows_per_chapter_story_notes_misses_and_judges(self):
        def scripted(model, messages):
            system = messages[0]["content"]
            user = messages[1]["content"]
            if "judging ONLY ONE criterion" in system:
                return json.dumps({"score": "4", "rationale": "Caught Soren's age cleanly."})
            if "living Story Notes" in system:
                if "bellfoundry-ch1" in user:
                    return Generation(
                        text=json.dumps(
                            {
                                "entries": [
                                    {
                                        "category": "character",
                                        "entity": "Soren",
                                        "fact": "Twenty-four years old",
                                        "quote": "Soren, twenty-four and already stooped from the furnace room",
                                    },
                                    {
                                        "category": "character",
                                        "entity": "Soren",
                                        "fact": "Wears a bright emerald cloak",
                                        "quote": "Soren, twenty-four and already stooped from the furnace room",
                                    },
                                ]
                            }
                        ),
                        thinking="Extracting chapter 1 notes.",
                    )
                return Generation(text=json.dumps({"entries": []}), thinking="No notes.")
            if "merged Story Notes" in system:
                if "bellfoundry-ch3" in user:
                    return Generation(
                        text=json.dumps(
                            {
                                "findings": [
                                    {
                                        "kind": "disconnect",
                                        "text": "Soren's age conflicts.",
                                        "passages": [
                                            {
                                                "document": "bellfoundry-ch1",
                                                "quote": "Soren, twenty-four and already stooped from the furnace room",
                                            },
                                            {
                                                "document": "bellfoundry-ch3",
                                                "quote": "Soren had just turned thirty-one that October",
                                            },
                                        ],
                                    }
                                ]
                            }
                        ),
                        thinking="Checking chapter 3 continuity.",
                    )
                return json.dumps({"findings": []})
            return json.dumps({"findings": []})

        rt = FakeRuntime(reply=scripted)
        self.assertEqual(
            self._run_cli(rt, "continuity", "fake-a", "--case", "continuity-bellfoundry"),
            0,
        )
        [result_path] = self.results.glob("*.json")
        self.assertEqual(self._run_cli(rt, "judge", "judge-x", str(result_path)), 0)

        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path), "--thinking"), 0)
        report = self.lines[-1]
        self.assertIn("### continuity-bellfoundry [continuity, tune, 4 chapters]", report)
        self.assertIn("[whole] FAIL", report)
        self.assertIn("[chain] FAIL", report)
        self.assertIn("Per-chapter story notes:", report)
        self.assertIn("bellfoundry-ch1:", report)
        self.assertIn("missed note ch1-maren-appearance", report)
        self.assertIn("[UNSUPPORTED]", report)
        self.assertIn("Wears a bright emerald cloak", report)
        self.assertIn("bellfoundry-ch3:", report)
        self.assertIn("missed note ch3-soren-age-31", report)
        self.assertIn("Missed planted issues (5/6):", report)
        self.assertIn("Caught Soren's age cleanly.", report)
        self.assertIn("Extracting chapter 1 notes.", report)
        self.assertIn("Checking chapter 3 continuity.", report)
        self.assertIn("[incremental:bellfoundry-ch3]", report)

        # --mode chain restricts output to chain phase only.
        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path), "--mode", "chain"), 0)
        chain_only = self.lines[-1]
        self.assertIn("[chain]", chain_only)
        self.assertNotIn("[whole]", chain_only)
        self.assertNotIn("[incremental:", chain_only)

    def test_inspect_handles_missing_raw_files_and_errors(self):
        rt = FakeRuntime(reply=lambda m, msgs: json.dumps({"findings": []}))
        self.assertEqual(self._run_cli(rt, "run", "fake-a", "--case", "review-grafting-coherent"), 0)
        [result_path] = self.results.glob("*.json")
        # Remove raw file to verify graceful fallback.
        for raw_file in self.raw.rglob("*.json"):
            raw_file.unlink()

        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path)), 0)
        self.assertIn("raw transcript not found", self.lines[-1])

        # --failures-only on an all-passing run exits 0 cleanly.
        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path), "--failures-only"), 0)
        self.assertIn("All 1 matching item(s) passed.", self.lines[-1])

        # Unknown --case exits 2; missing result file exits 2.
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path), "--case", "nonexistent"), 2)
        self.assertIn("no items matched --case", self.errors[-1])
        self.assertEqual(self._run_cli(rt, "inspect", str(self.tmp / "does-not-exist.json")), 2)
        self.assertIn("result file not found", self.errors[-1])

    def test_inspect_mode_skips_continuity_items_missing_phase(self):
        rt = FakeRuntime(
            reply=lambda m, msgs: json.dumps({"entries": []})
            if "living Story Notes" in msgs[0]["content"]
            else json.dumps({"findings": []})
        )
        self.assertEqual(
            self._run_cli(
                rt,
                "continuity",
                "fake-a",
                "--case", "continuity-lighthouse-coherent",
                "--skip-incremental",
            ),
            0,
        )
        [result_path] = self.results.glob("*.json")

        # When no item ran the requested mode, do not report 0/1 or FAIL.
        for extra in ((), ("--failures-only",)):
            self.lines.clear()
            self.assertEqual(
                self._run_cli(rt, "inspect", str(result_path), "--mode", "incremental", *extra),
                0,
            )
            report = self.lines[-1]
            self.assertIn("No items ran mode 'incremental' in this summary (1 skipped: phase not run).", report)
            self.assertNotIn("=> FAIL", report)
            self.assertNotIn("0/1 item(s) passed", report)

        # Mixed continuity summary: one item has incremental (passing) and one lacks it.
        data = json.loads(result_path.read_text(encoding="utf-8"))
        item_with_inc = dict(data["items"][0])
        item_with_inc["case"] = "continuity-orchard-coherent"
        item_with_inc["incremental"] = {
            "chapter": "orchard-ch2",
            "totalSeconds": 1.0,
            "timeRatioVsRebuild": 0.2,
            "scores": {
                "valid": True,
                "findings": 0,
                "anchors": 0,
                "anchorsResolved": 0,
                "planted": {},
                "falseAlarms": {"disconnect": 0},
                "passed": True,
                "passChecks": {"valid": True, "anchorsResolved": True, "noFalseAlarms": True},
            },
        }
        data["items"].append(item_with_inc)
        result_path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")

        self.lines.clear()
        self.assertEqual(
            self._run_cli(rt, "inspect", str(result_path), "--mode", "incremental", "--failures-only"),
            0,
        )
        mixed_report = self.lines[-1]
        self.assertIn("Summary: 1/1 item(s) passed (showing 0 failing; 1 skipped: mode 'incremental' not run)", mixed_report)
        self.assertIn("All 1 matching item(s) passed.", mixed_report)
        self.assertNotIn("=> FAIL", mixed_report)

    def test_inspect_timeline_task_diagnostics(self):
        def scripted(model, messages):
            user = messages[1]["content"]
            if "cliff-signal-ch1" in user:
                return Generation(
                    text=json.dumps(
                        {
                            "entries": [
                                {
                                    "when": "Monday, November 3, 5:45 AM",
                                    "event": "Nadia Okafor climbs the watchtower in dense sea fog",
                                    "quote": "Monday, November 3, closed in with dense sea fog along the granite bluffs of Cape Morrow. At five-forty-five in the morning, signal officer Nadia Okafor climbed the spiral stair",
                                },
                                {
                                    "when": "Monday, November 3, midnight",
                                    "event": "A hurricane sinks the lighthouse",
                                    "quote": "A completely invented quote absent from cliff-signal-ch1.",
                                },
                            ]
                        }
                    ),
                    thinking="Scanning cliff-signal-ch1 for dates and times.",
                )
            return Generation(text=json.dumps({"entries": []}), thinking="Scanning chapter 2.")

        rt = FakeRuntime(reply=scripted)
        self.assertEqual(self._run_cli(rt, "run", "fake-a", "--case", "timeline-cliff-signal"), 0)
        [result_path] = self.results.glob("*.json")

        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path), "--thinking"), 0)
        report = self.lines[-1]
        self.assertIn("### timeline-cliff-signal [timeline, holdout]", report)
        self.assertIn("Per-chapter timeline:", report)
        self.assertIn("cliff-signal-ch1:", report)
        self.assertIn("missed timeline ch1-ten-fifteen-dispatch", report)
        self.assertIn("[UNGROUNDED]", report)
        self.assertIn("A hurricane sinks the lighthouse", report)
        self.assertIn("Scanning cliff-signal-ch1 for dates and times.", report)

    def test_inspect_judge_rationales_do_not_cross_attribute_same_model_configs(self):
        rt = FakeRuntime(reply=lambda m, msgs: json.dumps({"findings": []}))
        self.assertEqual(self._run_cli(rt, "run", "fake-a", "--case", "review-grafting-coherent"), 0)
        [result_path] = self.results.glob("*.json")
        data = json.loads(result_path.read_text(encoding="utf-8"))
        run_id = data["id"]
        data["items"][0]["judges"] = {
            "judge-think": {
                "config": "judge-think",
                "model": "fake:shared-judge",
                "family": "fake",
                "mode": "per-dimension",
                "scores": {"usefulness": 5},
            },
            "judge-nothink": {
                "config": "judge-nothink",
                "model": "fake:shared-judge",
                "family": "fake",
                "mode": "per-dimension",
                "scores": {"usefulness": 4},
            },
        }
        result_path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")

        # Write raw judge file only for judge-think; judge-nothink has no file.
        raw_judge_think = self.raw / run_id / "review-grafting-coherent.judge.judge-think.json"
        raw_judge_think.parent.mkdir(parents=True, exist_ok=True)
        raw_judge_think.write_text(
            json.dumps(
                {
                    "config": "judge-think",
                    "model": "fake:shared-judge",
                    "criteria": {"usefulness": {"score": 5, "rationale": "Think judge rationale only."}},
                }
            ),
            encoding="utf-8",
        )

        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path)), 0)
        report = self.lines[-1]
        self.assertEqual(report.count("Think judge rationale only."), 1)
        self.assertIn("(no local raw judge rationale file found)", report)

        # Legacy judge still falls back to <stem>.judge.json by model match.
        del data["items"][0]["judges"]
        data["items"][0]["judge"] = {"model": "fake:legacy-judge", "usefulness": 4}
        result_path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
        raw_legacy = self.raw / run_id / "review-grafting-coherent.judge.json"
        raw_legacy.write_text(
            json.dumps({"model": "fake:legacy-judge", "rationale": "Legacy combined rationale."}),
            encoding="utf-8",
        )

        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", str(result_path)), 0)
        legacy_report = self.lines[-1]
        self.assertIn("[legacy]", legacy_report)
        self.assertIn("Legacy combined rationale.", legacy_report)

    def test_inspect_skips_unsupported_kinds_and_omits_non_matching_case_summaries(self):
        rt = FakeRuntime(reply=lambda m, msgs: json.dumps({"findings": []}))
        self.assertEqual(self._run_cli(rt, "run", "fake-a", "--case", "review-grafting-coherent"), 0)
        self.assertEqual(self._run_cli(rt, "run", "fake-a", "--case", "review-harbor"), 0)
        run_paths = sorted(self.results.glob("*.json"))
        self.assertEqual(len(run_paths), 2)

        pair_path = self.results / "0001-pair.json"
        pair_path.write_text(json.dumps({"id": "pair-1", "kind": "pair"}), encoding="utf-8")
        sustained_path = self.results / "0002-sustained.json"
        sustained_path.write_text(json.dumps({"id": "sus-1", "kind": "sustained"}), encoding="utf-8")
        all_paths = [str(pair_path), str(sustained_path), *(str(p) for p in run_paths)]

        # Glob with unsupported kinds succeeds and emits a one-line skip note.
        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", *all_paths), 0)
        full_report = self.lines[-1]
        self.assertIn("### review-grafting-coherent", full_report)
        self.assertIn("### review-harbor", full_report)
        self.assertIn("Note: skipped 2 unsupported result file(s) (pair=1, sustained=1).", full_report)

        # With --case, non-matching summaries are omitted rather than printing empty blocks.
        self.lines.clear()
        self.assertEqual(self._run_cli(rt, "inspect", *all_paths, "--case", "review-harbor"), 0)
        filtered = self.lines[-1]
        self.assertIn("### review-harbor", filtered)
        self.assertNotIn("No matching cases in this summary.", filtered)
        self.assertEqual(filtered.count("## Run "), 1)
        self.assertIn("Note: skipped 2 unsupported result file(s) (pair=1, sustained=1).", filtered)

        # Only unsupported files still exits 2.
        self.assertEqual(self._run_cli(rt, "inspect", str(pair_path)), 2)
        self.assertIn("inspect supports 'run' and 'continuity' results", self.errors[-1])


if __name__ == "__main__":
    unittest.main()
