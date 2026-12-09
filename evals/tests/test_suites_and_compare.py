import copy
import json
import tempfile
import unittest
from pathlib import Path

from writer_evals.cases import CaseError, load_cases
from writer_evals.cli import main
from writer_evals.compare import (CompareError, CompareThresholds, compare_results,
                                  load_baselines, resolve_baseline)
from writer_evals.runtimes import FakeRuntime

EVALS = Path(__file__).resolve().parent.parent


def _run_summary(
    run_id: str,
    items: list,
    config_name: str = "fake-a",
    trials: int = 1,
    cases_digest: str = "abc123def456",
) -> dict:
    return {
        "schema": 1,
        "kind": "run",
        "id": run_id,
        "started": "2026-12-09T00:00:00Z",
        "finished": "2026-12-09T00:01:00Z",
        "trials": trials,
        "cases": {"digest": cases_digest},
        "prompts": {"review": "111111111111", "conversation": "222222222222"},
        "config": {
            "name": config_name,
            "model": {"name": "fake:a", "quantization": "Q4_K_M"},
            "conversation": {"prompt": "conversation", "promptDigest": "222222222222"},
            "review": {"prompt": "review", "promptDigest": "111111111111"},
        },
        "items": items,
    }


def _review_item(
    case_id: str,
    split: str = "tune",
    suite: str = "regression",
    trial: int = 1,
    planted: dict = None,
    false_alarms: dict = None,
    anchors: int = 2,
    resolved: int = 2,
    valid: bool = True,
    total_s: float = 4.0,
    out_tok: int = 200,
    judge_scores: dict = None,
) -> dict:
    item = {
        "case": case_id,
        "task": "review",
        "split": split,
        "suite": suite,
        "length": "scene",
        "trial": trial,
        "totalSeconds": total_s,
        "outputTokens": out_tok,
        "scores": {
            "valid": valid,
            "findings": anchors,
            "anchors": anchors,
            "anchorsResolved": resolved,
            "planted": {} if planted is None else planted,
            "falseAlarms": {} if false_alarms is None else false_alarms,
        },
    }
    if judge_scores is not None:
        item["judges"] = {
            "judge-x": {
                "config": "judge-x",
                "model": "fake:judge",
                "mode": "per-dimension",
                "scores": judge_scores,
            }
        }
    return item


def _conv_item(
    case_id: str,
    split: str = "holdout",
    suite: str = "regression",
    trial: int = 1,
    quotes: int = 5,
    grounded: int = 5,
    words: int = 140,
    ttft_s: float = 2.0,
    total_s: float = 8.0,
    out_tok: int = 180,
    judge_scores: dict = None,
) -> dict:
    item = {
        "case": case_id,
        "task": "conversation",
        "split": split,
        "suite": suite,
        "length": "scene",
        "trial": trial,
        "ttftSeconds": ttft_s,
        "totalSeconds": total_s,
        "outputTokens": out_tok,
        "scores": {
            "words": words,
            "quotes": quotes,
            "quotesGrounded": grounded,
        },
    }
    if judge_scores is not None:
        item["judges"] = {
            "judge-x": {
                "config": "judge-x",
                "model": "fake:judge",
                "mode": "per-dimension",
                "scores": judge_scores,
            }
        }
    return item


def _continuity_summary(
    run_id: str,
    planted_hits: int = 6,
    planted_total: int = 6,
    notes_hit: int = 10,
    notes_total: int = 10,
    false_alarms: int = 0,
    anchors_resolved: int = 12,
    anchors: int = 12,
    total_s: float = 100.0,
    total_tokens: int = 20000,
    suite: str = "regression",
) -> dict:
    planted = {f"d{i}": i < planted_hits for i in range(planted_total)}
    return {
        "schema": 1,
        "kind": "continuity",
        "id": run_id,
        "started": "2026-12-09T00:00:00Z",
        "finished": "2026-12-09T00:02:00Z",
        "trials": 1,
        "cases": {"digest": "abc123def456"},
        "config": {"name": "fake-a", "model": {"name": "fake:a"}},
        "items": [
            {
                "case": "continuity-bellfoundry",
                "task": "continuity",
                "split": "tune",
                "suite": suite,
                "length": "manuscript",
                "trial": 1,
                "whole": {
                    "totalSeconds": total_s * 0.4,
                    "promptTokens": int(total_tokens * 0.25),
                    "outputTokens": 400,
                    "scores": {
                        "valid": True,
                        "anchors": anchors,
                        "anchorsResolved": anchors_resolved,
                        "planted": planted,
                        "falseAlarms": {"disconnect": false_alarms},
                    },
                },
                "chain": {
                    "totalSeconds": total_s,
                    "totalTokens": total_tokens,
                    "storyNotes": {
                        "validChapters": 4,
                        "totalChapters": 4,
                        "entries": notes_total,
                        "expectedTotal": notes_total,
                        "expectedMatched": notes_hit,
                        "recall": notes_hit / notes_total,
                    },
                    "scores": {
                        "valid": True,
                        "validChapters": 4,
                        "totalChapters": 4,
                        "anchors": anchors,
                        "anchorsResolved": anchors_resolved,
                        "planted": planted,
                        "falseAlarms": {"disconnect": false_alarms},
                    },
                },
            }
        ],
    }


class SuiteSchemaAndFilteringTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.configs = self.tmp / "configs.json"
        self.configs.write_text(json.dumps({
            "defaults": {"options": {"seed": 1}},
            "configs": [{"name": "fake-a", "runtime": "fake", "model": "fake:a"}],
        }))
        self.results = self.tmp / "results"
        self.raw = self.tmp / "raw"
        self.lines, self.errors = [], []

    def tearDown(self):
        self._tmp.cleanup()

    def test_loader_rejects_missing_or_invalid_suite(self):
        cases_dir = self.tmp / "cases"
        (cases_dir / "documents").mkdir(parents=True)
        (cases_dir / "documents" / "a.md").write_text("# A\n\nSynthetic text here.\n")
        (cases_dir / "missing-suite.json").write_text(json.dumps({
            "id": "missing-suite", "task": "review", "split": "tune",
            "length": "scene", "documents": ["a"],
        }))
        with self.assertRaisesRegex(CaseError, r"missing-suite\.json: 'suite' must be one of regression, capability"):
            load_cases(cases_dir)

        (cases_dir / "missing-suite.json").unlink()
        (cases_dir / "bad-suite.json").write_text(json.dumps({
            "id": "bad-suite", "task": "review", "split": "tune", "suite": "experimental",
            "length": "scene", "documents": ["a"],
        }))
        with self.assertRaisesRegex(CaseError, r"bad-suite\.json: 'suite' must be one of regression, capability"):
            load_cases(cases_dir)

    def test_committed_capability_suite_covers_both_splits_and_long_continuity_manuscripts(self):
        cases = load_cases(EVALS / "cases")
        reg = [c for c in cases if c.suite == "regression"]
        cap = [c for c in cases if c.suite == "capability"]
        self.assertGreater(len(reg), 0)
        self.assertGreater(len(cap), 0)
        self.assertEqual({c.split for c in reg}, {"tune", "holdout"})
        self.assertEqual({c.split for c in cap}, {"tune", "holdout"})

        cap_cont = [c for c in cap if c.task == "continuity"]
        self.assertEqual({c.split for c in cap_cont}, {"tune", "holdout"})
        long_cont = [c for c in cap_cont if len(c.documents) >= 8]
        self.assertEqual({c.split for c in long_cont}, {"tune", "holdout"})
        for c in long_cont:
            self.assertGreaterEqual(c.words, 12000, f"{c.id} must be >= 12,000 words")
            self.assertLessEqual(c.words, 19000, f"{c.id} must stay <= 19,000 words")
        cap_ids = {c.id for c in cap}
        self.assertIn("continuity-observatory", cap_ids)
        self.assertIn("continuity-lighthouse-coherent", cap_ids)

        cap_conv = [c for c in cap if c.task == "conversation"]
        self.assertEqual({c.split for c in cap_conv}, {"tune", "holdout"})

    def test_list_run_continuity_and_report_filter_by_suite_orthogonally_to_split(self):
        runtime = FakeRuntime(reply=lambda model, msgs: (
            json.dumps({"entries": []}) if "Story Notes" in msgs[0]["content"]
            else (json.dumps({"findings": []}) if "JSON" in msgs[0]["content"] else "Grounded advice.")
        ))
        argv = ["--configs", str(self.configs), "--results-dir", str(self.results),
                "--raw-dir", str(self.raw)]

        # list --suite filters cases and shows suite labels.
        self.lines.clear()
        self.assertEqual(main([*argv, "list", "--suite", "capability", "--split", "holdout"],
                              runtime=runtime, out=self.lines.append, err=self.errors.append), 0)
        case_lines = [ln for ln in self.lines if ln.startswith("case ")]
        self.assertGreater(len(case_lines), 0)
        self.assertTrue(all("holdout, capability" in ln for ln in case_lines))
        self.assertTrue(any("continuity-verdigris-ledger" in ln for ln in case_lines))

        # run --suite capability --task review --split holdout runs only holdout capability reviews.
        self.lines.clear()
        self.assertEqual(
            main([*argv, "run", "fake-a", "--task", "review", "--suite", "capability", "--split", "holdout"],
                 runtime=runtime, out=self.lines.append, err=self.errors.append),
            0,
        )
        [cap_path] = list(self.results.glob("*.json"))
        cap_res = json.loads(cap_path.read_text())
        self.assertEqual(
            [i["case"] for i in cap_res["items"]],
            ["review-cedar-kiln-coherent", "review-quarry-subtle"],
        )
        self.assertEqual([i["suite"] for i in cap_res["items"]], ["capability", "capability"])

        # run with mixed regression + capability cases, then filter report by --suite.
        self.assertEqual(
            main([*argv, "run", "fake-a", "--case", "review-harbor", "--case", "review-ferry-chapters"],
                 runtime=runtime, out=self.lines.append, err=self.errors.append),
            0,
        )
        [mixed_path] = [p for p in self.results.glob("*.json") if p != cap_path]
        self.lines.clear()
        self.assertEqual(
            main([*argv, "report", "--suite", "regression", str(mixed_path)],
                 runtime=runtime, out=self.lines.append, err=self.errors.append),
            0,
        )
        self.assertIn("| 1/1 ", self.lines[-1])
        self.assertIn("| 0/2 ", self.lines[-1])
        self.lines.clear()
        self.assertEqual(
            main([*argv, "report", "--suite", "capability", str(mixed_path)],
                 runtime=runtime, out=self.lines.append, err=self.errors.append),
            0,
        )
        self.assertIn("| 0/4 ", self.lines[-1])

        # continuity --suite capability --split tune runs only tune capability continuity cases.
        cont_dir = self.tmp / "cont_results"
        self.assertEqual(
            main(["--configs", str(self.configs), "--results-dir", str(cont_dir),
                  "--raw-dir", str(self.raw),
                  "continuity", "fake-a", "--suite", "capability", "--split", "tune",
                  "--skip-whole", "--skip-incremental"],
                 runtime=runtime, out=self.lines.append, err=self.errors.append),
            0,
        )
        [cont_path] = list(cont_dir.glob("*.json"))
        cont_res = json.loads(cont_path.read_text())
        self.assertEqual(
            [i["case"] for i in cont_res["items"]],
            ["continuity-ashwick-chronicle", "continuity-slipway-craft-coherent"],
        )
        self.assertEqual([i["suite"] for i in cont_res["items"]], ["capability", "capability"])

    def test_report_suite_filter_falls_back_to_case_metadata_on_legacy_results(self):
        legacy_path = self.tmp / "legacy.json"
        legacy = _run_summary("legacy-run", [
            # Omit "suite" to emulate pre-0068 committed summaries.
            {k: v for k, v in _review_item("review-harbor", split="tune", planted={"a": True}).items() if k != "suite"},
            {k: v for k, v in _review_item("review-ferry-chapters", split="tune", planted={"a": False, "b": False}).items() if k != "suite"},
        ])
        legacy_path.write_text(json.dumps(legacy))
        self.lines.clear()
        rc = main(["--configs", str(self.configs), "report", "--suite", "regression", str(legacy_path)],
                  out=self.lines.append, err=self.errors.append)
        self.assertEqual(rc, 0)
        self.assertIn("1/1", self.lines[-1])
        self.assertNotIn("0/2", self.lines[-1])


class CompareRegressionTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.configs = self.tmp / "configs.json"
        self.configs.write_text(json.dumps({
            "configs": [{"name": "fake-a", "runtime": "fake", "model": "fake:a"}],
        }))

    def tearDown(self):
        self._tmp.cleanup()

    def _write(self, name: str, data: dict) -> Path:
        path = self.tmp / name
        path.write_text(json.dumps(data, indent=2), encoding="utf-8")
        return path

    def _cli(self, *args):
        out, err = [], []
        rc = main(["--configs", str(self.configs), *args], out=out.append, err=err.append)
        return rc, "\n".join(out), "\n".join(err)

    def test_compare_passes_when_candidate_matches_or_improves(self):
        base = self._write("base.json", _run_summary("base", [
            _review_item("review-harbor", planted={"a": True, "b": True}, false_alarms={"disconnect": 0},
                         total_s=5.0, out_tok=250, judge_scores={"usefulness": 4, "grounding": 5, "restraint": 5, "coverage": 4}),
            _conv_item("conv-harbor-explore", quotes=5, grounded=5, ttft_s=2.2, total_s=8.0, out_tok=200,
                       judge_scores={"usefulness": 5, "grounding": 5, "restraint": 5}),
        ]))
        cand = self._write("cand.json", _run_summary("cand", [
            _review_item("review-harbor", planted={"a": True, "b": True}, false_alarms={"disconnect": 0},
                         total_s=4.5, out_tok=220, judge_scores={"usefulness": 5, "grounding": 5, "restraint": 5, "coverage": 5}),
            _conv_item("conv-harbor-explore", quotes=5, grounded=5, ttft_s=2.0, total_s=7.2, out_tok=180,
                       judge_scores={"usefulness": 5, "grounding": 5, "restraint": 5}),
        ]))
        rc, out, err = self._cli("compare", str(base), str(cand))
        self.assertEqual(rc, 0, err)
        self.assertIn("PASS: no regressions detected.", out)
        self.assertIn("| Pass rate ", out)

    def test_compare_flags_quality_false_alarm_pass_pow_k_and_budget_regressions(self):
        # 1. Multi-trial pass^k + planted recall + false alarms + judge regression.
        base_items = [
            _review_item("review-harbor", trial=t, planted={"a": True, "b": True},
                         false_alarms={"disconnect": 0}, anchors=2, resolved=2,
                         total_s=4.0, out_tok=200,
                         judge_scores={"usefulness": 5, "grounding": 5, "restraint": 5, "coverage": 5})
            for t in (1, 2, 3)
        ]
        cand_items = [
            _review_item("review-harbor", trial=1, planted={"a": True, "b": True},
                         false_alarms={"disconnect": 0}, anchors=2, resolved=2,
                         total_s=4.0, out_tok=200,
                         judge_scores={"usefulness": 5, "grounding": 5, "restraint": 5, "coverage": 5}),
            _review_item("review-harbor", trial=2, planted={"a": True, "b": False},
                         false_alarms={"disconnect": 1}, anchors=2, resolved=1,
                         total_s=6.0, out_tok=320,
                         judge_scores={"usefulness": 3, "grounding": 3, "restraint": 2, "coverage": 3}),
            _review_item("review-harbor", trial=3, planted={"a": True, "b": False},
                         false_alarms={"disconnect": 1}, anchors=2, resolved=1,
                         total_s=6.2, out_tok=340,
                         judge_scores={"usefulness": 3, "grounding": 3, "restraint": 2, "coverage": 3}),
        ]
        base = self._write("base_mt.json", _run_summary("base-mt", base_items, trials=3))
        cand = self._write("cand_mt.json", _run_summary("cand-mt", cand_items, trials=3))

        rc, out, err = self._cli("compare", str(base), str(cand), "--json")
        self.assertEqual(rc, 1, err)
        payload = json.loads(out)
        self.assertFalse(payload["passed"])
        reg_metrics = {r["metric"] for r in payload["sections"][0]["metrics"] if r["regressed"]}
        for expected_metric in (
            "passRate", "passPowK", "plantedRecall", "falseAlarms",
            "anchorRate", "judgeMean", "latencySeconds", "tokens",
        ):
            self.assertIn(expected_metric, reg_metrics)
        self.assertEqual(payload["caseRegressions"][0]["case"], "review-harbor")

    def test_compare_flags_conversation_quote_grounding_and_respects_threshold_overrides(self):
        base = self._write("conv_base.json", _run_summary("cb", [
            _conv_item("conv-harbor-explore", quotes=5, grounded=5, ttft_s=2.0, total_s=8.0, out_tok=180),
        ]))
        cand = self._write("conv_cand.json", _run_summary("cc", [
            _conv_item("conv-harbor-explore", quotes=5, grounded=4, ttft_s=3.0, total_s=8.5, out_tok=250),
        ]))
        rc, out, _ = self._cli("compare", str(base), str(cand))
        self.assertEqual(rc, 1)
        self.assertIn("Quotes grounded", out)
        self.assertIn("TTFT (median)", out)
        self.assertIn("Tokens", out)

        # Relaxing all breached thresholds lets compare pass cleanly.
        rc_ok, out_ok, err_ok = self._cli(
            "compare", str(base), str(cand),
            "--max-pass-rate-drop", "1.0",
            "--max-pass-pow-k-drop", "1.0",
            "--max-case-pass-to-fail", "1",
            "--max-grounded-drop", "0.25",
            "--max-latency-ratio", "1.6",
            "--max-token-ratio", "1.5",
        )
        self.assertEqual(rc_ok, 0, err_ok)
        self.assertIn("PASS: no regressions detected.", out_ok)

    def test_compare_fails_on_missing_baseline_cases_unless_allow_partial(self):
        base = self._write("full_base.json", _run_summary("fb", [
            _review_item("review-harbor", planted={"a": True}),
            _review_item("review-corran", planted={"a": True}),
            _review_item("review-saltworks", planted={"a": True}),
        ]))
        cand = self._write("partial_cand.json", _run_summary("pc", [
            _review_item("review-harbor", planted={"a": True}),
        ]))
        rc, out, _ = self._cli("compare", str(base), str(cand))
        self.assertEqual(rc, 1)
        self.assertIn("Missing baseline cases", out)
        self.assertIn("review-corran", out)

        rc_ok, out_ok, err_ok = self._cli("compare", str(base), str(cand), "--allow-partial")
        self.assertEqual(rc_ok, 0, err_ok)
        self.assertIn("Note: Partial comparison (--allow-partial)", out_ok)
        self.assertIn("PASS: no regressions detected.", out_ok)

    def test_compare_catches_single_case_pass_to_fail_in_large_suite(self):
        # 25 cases: one passing case flipping to fail moves pass rate by -4.0 pp and
        # planted recall by -2.0 pp (both within 5 pp defaults), so only the per-case
        # pass->fail gate catches the regression.
        base_items = [
            _review_item(f"case-{i:02d}", planted={"a": True, "b": True})
            for i in range(24)
        ] + [
            # Already failing in baseline: should not trip pass->fail when staying failed.
            _review_item("case-known-fail", planted={"a": True, "b": False}),
        ]
        cand_items = [
            _review_item(f"case-{i:02d}", planted={"a": True, "b": True})
            for i in range(23)
        ] + [
            _review_item("case-23", planted={"a": True, "b": False}),
            _review_item("case-known-fail", planted={"a": True, "b": False}),
        ]
        base = self._write("large_base.json", _run_summary("lb", base_items))
        cand = self._write("large_cand.json", _run_summary("lc", cand_items))

        rc, out, _ = self._cli("compare", str(base), str(cand), "--json")
        self.assertEqual(rc, 1)
        payload = json.loads(out)
        reg_metrics = {r["metric"] for r in payload["sections"][0]["metrics"] if r["regressed"]}
        self.assertEqual(reg_metrics, {"casePassToFail"})
        self.assertTrue(any("case-23" in msg for msg in payload["regressions"]))
        self.assertFalse(any("case-known-fail" in msg for msg in payload["regressions"]))

        rc_ok, out_ok, err_ok = self._cli("compare", str(base), str(cand), "--max-case-pass-to-fail", "1")
        self.assertEqual(rc_ok, 0, err_ok)
        self.assertIn("PASS: no regressions detected.", out_ok)

    def test_compare_fails_when_candidate_is_unjudged_unless_allow_unjudged(self):
        base = self._write("judged_base.json", _run_summary("jb", [
            _conv_item("conv-harbor-explore", judge_scores={"usefulness": 5, "grounding": 5, "restraint": 5}),
        ]))
        cand = self._write("unjudged_cand.json", _run_summary("uc", [
            _conv_item("conv-harbor-explore", judge_scores=None),
        ]))
        rc, out, _ = self._cli("compare", str(base), str(cand))
        self.assertEqual(rc, 1)
        self.assertIn("candidate is unjudged", out)

        rc_ok, out_ok, err_ok = self._cli("compare", str(base), str(cand), "--allow-unjudged")
        self.assertEqual(rc_ok, 0, err_ok)
        self.assertIn("Note: Candidate is unjudged", out_ok)
        self.assertIn("PASS: no regressions detected.", out_ok)

    def test_compare_warns_when_trial_counts_differ(self):
        base = self._write("k1_base.json", _run_summary("k1", [
            _review_item("review-harbor", trial=1, planted={"a": True}),
        ], trials=1))
        cand = self._write("k3_cand.json", _run_summary("k3", [
            _review_item("review-harbor", trial=t, planted={"a": True})
            for t in (1, 2, 3)
        ], trials=3))
        rc, out, err = self._cli("compare", str(base), str(cand))
        self.assertEqual(rc, 0, err)
        self.assertIn("Note: Trial count differs (baseline k=1, candidate k=3)", out)
        rc_j, out_j, _ = self._cli("compare", str(base), str(cand), "--json")
        self.assertEqual(rc_j, 0)
        payload = json.loads(out_j)
        self.assertEqual(payload["baseline"]["trials"], 1)
        self.assertEqual(payload["candidate"]["trials"], 3)
        self.assertTrue(any("Trial count differs" in w for w in payload["warnings"]))

    def test_compare_continuity_phases_and_mode_filter(self):
        base = self._write("cont_base.json", _continuity_summary("cb", planted_hits=6, notes_hit=10, total_s=100.0, total_tokens=20000))
        cand = self._write("cont_cand.json", _continuity_summary("cc", planted_hits=4, notes_hit=8, false_alarms=1, total_s=140.0, total_tokens=28000))

        rc, out, _ = self._cli("compare", str(base), str(cand), "--mode", "chain")
        self.assertEqual(rc, 1)
        self.assertIn("Phase: chain", out)
        self.assertNotIn("Phase: whole", out)
        self.assertIn("Planted recall", out)
        self.assertIn("Story notes recall", out)
        self.assertIn("False alarms", out)
        self.assertIn("Latency", out)
        self.assertIn("Tokens", out)

    def test_compare_error_conditions_exit_2(self):
        run_p = self._write("r.json", _run_summary("r", [_review_item("review-harbor")]))
        cont_p = self._write("c.json", _continuity_summary("c"))
        other_p = self._write("o.json", _run_summary("o", [_review_item("review-corran", split="holdout")]))

        # Missing baseline
        rc, _, err = self._cli("compare", str(self.tmp / "nope.json"), str(run_p))
        self.assertEqual(rc, 2)
        self.assertIn("baseline not found", err)

        # Incompatible kinds
        rc, _, err = self._cli("compare", str(run_p), str(cont_p))
        self.assertEqual(rc, 2)
        self.assertIn("cannot compare", err)

        # Zero overlapping cases
        rc, _, err = self._cli("compare", str(run_p), str(other_p))
        self.assertEqual(rc, 2)
        self.assertIn("no overlapping cases", err)

        # Invalid ratio threshold
        rc, _, err = self._cli("compare", str(run_p), str(run_p), "--max-latency-ratio", "0.5")
        self.assertEqual(rc, 2)
        self.assertIn("must be >= 1.0", err)

        # Invalid negative case-flip threshold
        rc, _, err = self._cli("compare", str(run_p), str(run_p), "--max-case-pass-to-fail", "-1")
        self.assertEqual(rc, 2)
        self.assertIn("max_case_pass_to_fail must be an integer >= 0", err)

    def test_committed_baselines_registry_resolves_and_self_compares_cleanly(self):
        baselines_path = EVALS / "baselines.json"
        reg = load_baselines(baselines_path)
        default_th = CompareThresholds.from_dict(reg.get("defaultThresholds"))
        self.assertGreater(len(reg["baselines"]), 0)
        cases = load_cases(EVALS / "cases")
        case_suites = {c.id: c.suite for c in cases}

        for name, entry in reg["baselines"].items():
            resolved, meta, _ = resolve_baseline(name, baselines_path)
            self.assertTrue(resolved.exists(), f"baseline {name} missing {resolved}")
            self.assertIsNotNone(meta)
            cmp = compare_results(
                resolved,
                resolved,
                split=entry.get("split"),
                suite=entry.get("suite"),
                task=entry.get("task"),
                mode=entry.get("mode"),
                case_suites=case_suites,
                thresholds=default_th,
            )
            self.assertTrue(cmp["passed"], f"baseline {name} failed self-compare: {cmp['regressions']}")
            self.assertGreater(len(cmp["sharedCases"]), 0, f"baseline {name} matched 0 cases")


if __name__ == "__main__":
    unittest.main()
