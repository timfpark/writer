import json
import re
import tempfile
import unittest
from pathlib import Path

from writer_evals.calibration import (agreement_stats, inter_judge_agreement,
                                      parse_ratings_file, spearman)
from writer_evals.cli import main
from writer_evals.judge import item_judges, model_family, parse_dimension_score
from writer_evals.prompts import TASK_JUDGE_CRITERIA, load_templates
from writer_evals.report import report
from writer_evals.runtimes import FakeRuntime

EVALS = Path(__file__).resolve().parent.parent
_CRIT_RE = re.compile(r"judging ONLY ONE criterion[\s—(]+(\w+)")


def _per_dim_scripted(model, messages):
    system = messages[0]["content"]
    user = messages[1]["content"]
    crit_match = _CRIT_RE.search(system)
    if crit_match:
        criterion = crit_match.group(1)
        if criterion == "grounding" and "(no findings)" in user:
            return json.dumps({"score": "unknown", "rationale": "No findings to verify against the text."})
        if model == "qwen3.8-flash-next:125b-mlx":
            scores = {"usefulness": "5", "grounding": "5", "restraint": "4", "coverage": "4"}
            return json.dumps({"score": scores[criterion], "rationale": "Sharp and actionable."})
        if model == "gpt-oss:120b":
            scores = {"usefulness": "4", "grounding": "5", "restraint": "5", "coverage": "3"}
            return json.dumps({"score": scores[criterion], "rationale": "Solid advice."})
        return json.dumps({"score": "4", "rationale": "Default score."})
    if "living Story Notes" in system:
        if "bellfoundry-ch1" in user:
            return json.dumps({"entries": [
                {"category": "character", "entity": "Soren", "fact": "Twenty-four years old",
                 "quote": "Soren, twenty-four and already stooped from the furnace room"},
            ]})
        if "bellfoundry-ch3" in user:
            return json.dumps({"entries": [
                {"category": "character", "entity": "Soren", "fact": "Turned thirty-one in October",
                 "quote": "Soren had just turned thirty-one that October"},
            ]})
        return json.dumps({"entries": []})
    if "merged Story Notes" in system:
        if "bellfoundry-ch3" in user:
            return json.dumps({"findings": [{"kind": "disconnect", "text": "Soren's age conflicts.", "passages": [
                {"document": "bellfoundry-ch1", "quote": "Soren, twenty-four and already stooped from the furnace room"},
                {"document": "bellfoundry-ch3", "quote": "Soren had just turned thirty-one that October"},
            ]}]})
        return json.dumps({"findings": []})
    if "background" in system or "Review these documents" in user:
        if "grafting" in user or "lighthouse" in user:
            return json.dumps({"findings": []})
        return json.dumps({"findings": [{"kind": "suggestion", "text": "Show the fear instead of naming it.", "passages": [
            {"document": "harbor-light", "quote": "Her heart was pounding like a drum."}]}]})
    return 'Cut "Her heart was pounding like a drum." and trust the signal lamp.'


class AgreementMetricsTest(unittest.TestCase):
    def test_spearman_handles_perfect_inverted_ties_and_constant(self):
        self.assertAlmostEqual(spearman([1, 2, 3, 4], [2, 3, 4, 5]), 1.0, places=6)
        self.assertAlmostEqual(spearman([1, 2, 3, 4], [5, 4, 3, 2]), -1.0, places=6)
        self.assertIsNotNone(spearman([1, 2, 2, 4], [1, 3, 2, 5]))
        self.assertIsNone(spearman([5, 5, 5], [3, 4, 5]))
        self.assertIsNone(spearman([4], [4]))

    def test_agreement_stats_tracks_unknowns_exact_adjacent_mae_and_bias(self):
        stats = agreement_stats([
            (5, 5),
            (4, 3),
            (2, 4),
            ("unknown", 4),
            (5, "unknown"),
        ])
        self.assertEqual(stats["total"], 5)
        self.assertEqual(stats["pairs"], 3)
        self.assertEqual(stats["unknownA"], 1)
        self.assertEqual(stats["unknownB"], 1)
        self.assertEqual(stats["unknownEither"], 2)
        self.assertAlmostEqual(stats["exact"], 1 / 3, places=4)
        self.assertAlmostEqual(stats["adjacent"], 2 / 3, places=4)
        self.assertAlmostEqual(stats["mae"], 1.0, places=4)
        self.assertAlmostEqual(stats["bias"], -1 / 3, places=4)

    def test_parse_dimension_score_and_model_family(self):
        self.assertEqual(parse_dimension_score("4"), 4)
        self.assertEqual(parse_dimension_score(5), 5)
        self.assertEqual(parse_dimension_score("UNKNOWN"), "unknown")
        with self.assertRaises(ValueError):
            parse_dimension_score(True)
        with self.assertRaises(ValueError):
            parse_dimension_score("6")
        self.assertEqual(model_family("qwen3.8-flash-next:125b-mlx", ""), "qwen")
        self.assertEqual(model_family("qwen3.8:27b-mlx", "qwen35"), "qwen")
        self.assertEqual(model_family("gemma4:31b-mlx", ""), "gemma")
        self.assertEqual(model_family("gpt-oss:120b", "gpt-oss"), "gpt-oss")
        self.assertEqual(model_family("mistral-medium-3.5:128b-q4_K_M", "mistral3"), "mistral")
        self.assertEqual(model_family("foundry-gpt-6-luna", ""), "gpt")
        self.assertEqual(model_family("foundry-gpt-5.5", ""), "gpt")
        self.assertEqual(model_family("foundry-deepseek-v4-pro", ""), "deepseek")
        self.assertEqual(model_family("foundry-deepseek-v4.1-flash", ""), "deepseek")

    def test_inter_judge_agreement_buckets_same_as_both_and_excludes_legacy(self):
        units = [
            {
                "candidateFamily": "qwen",
                "judges": {
                    "judge-qwen-a": {"family": "qwen", "mode": "per-dimension", "scores": {"usefulness": 5}},
                    "judge-qwen-b": {"family": "qwen", "mode": "per-dimension", "scores": {"usefulness": 4}},
                },
            },
            {
                "candidateFamily": "gemma",
                "judges": {
                    "judge-qwen-a": {"family": "qwen", "mode": "per-dimension", "scores": {"usefulness": 4}},
                    "judge-qwen-b": {"family": "qwen", "mode": "per-dimension", "scores": {"usefulness": 4}},
                },
            },
        ]
        agreement_rows, family_rows = inter_judge_agreement(units)
        self.assertTrue(agreement_rows)
        relations = {row["relation"]: row for row in family_rows}
        self.assertIn("same as both (qwen)", relations)
        self.assertIn("cross-family", relations)
        self.assertEqual(relations["same as both (qwen)"]["pairs"], 1)
        self.assertEqual(relations["cross-family"]["pairs"], 1)

        # Legacy combined-prompt judge records must not be compared against per-dimension rubrics.
        mixed_units = [
            {
                "candidateFamily": "gemma",
                "judges": {
                    "qwen3.8-flash-next:125b-mlx": {"family": "qwen", "mode": "legacy", "scores": {"usefulness": 5}},
                    "judge-oss": {"family": "gpt-oss", "mode": "per-dimension", "scores": {"usefulness": 3}},
                },
            },
        ]
        self.assertEqual(inter_judge_agreement(mixed_units), ([], []))


class JudgeAndCalibrationTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.configs = self.tmp / "configs.json"
        self.configs.write_text(json.dumps({
            "defaults": {"options": {"seed": 1}, "review": {"options": {"num_predict": 500}}},
            "configs": [
                {"name": "gemma-cand", "runtime": "fake", "model": "gemma4:31b-mlx"},
                {"name": "qwen-cand", "runtime": "fake", "model": "qwen3.8:27b-mlx"},
                {"name": "judge-qwen", "runtime": "fake", "model": "qwen3.8-flash-next:125b-mlx"},
                {"name": "judge-oss", "runtime": "fake", "model": "gpt-oss:120b"},
            ],
        }), encoding="utf-8")
        self.results = self.tmp / "results"
        self.raw = self.tmp / "raw"
        self.cal_dir = self.tmp / "cal"
        self.runtime = FakeRuntime(reply=_per_dim_scripted)
        self.lines, self.errors = [], []

    def tearDown(self):
        self._tmp.cleanup()

    def cli(self, *args):
        argv = ["--configs", str(self.configs), "--results-dir", str(self.results),
                "--raw-dir", str(self.raw), *args]
        return main(argv, runtime=self.runtime, out=self.lines.append, err=self.errors.append)

    def test_all_per_dimension_prompts_have_anchors_and_unknown(self):
        templates = load_templates(EVALS / "prompts")
        for family, criteria in TASK_JUDGE_CRITERIA.items():
            for criterion in criteria:
                tpl = templates[f"judge-{family}-{criterion}"]
                self.assertIn("ONLY ONE criterion", tpl.system, tpl.name)
                for level in ("* 5:", "* 4:", "* 3:", "* 2:", "* 1:", "* unknown:"):
                    self.assertIn(level, tpl.system, f"{tpl.name} missing {level}")

    def test_per_dimension_judging_unknown_handling_and_multi_judge_agreement(self):
        self.assertEqual(self.cli(
            "run", "gemma-cand", "qwen-cand",
            "--case", "conv-harbor-improve",
            "--case", "review-harbor",
            "--case", "review-grafting-coherent",
        ), 0)
        paths = sorted(str(p) for p in self.results.glob("*.json"))
        self.runtime.calls.clear()

        self.assertEqual(self.cli("judge", "judge-qwen", *paths), 0)
        self.assertIn("judged 6 outputs", self.lines[-1])
        # 2 configs * (3 criteria for conv + 4 for review-harbor + 4 for review-grafting) = 22 isolated calls.
        self.assertEqual(len(self.runtime.calls), 22)

        # Capture headline judge columns before adding a second cross-family judge.
        self.assertEqual(self.cli("report", *paths), 0)
        headline_before = self.lines[-1].split("\n\n")[0]

        # Second cross-family judge adds a second judge entry without overwriting the first
        # or shifting the headline primary-judge columns.
        self.assertEqual(self.cli("judge", "judge-oss", *paths), 0)
        self.assertIn("judged 6 outputs", self.lines[-1])

        # Verify stored structure: unknown on coherent grounding, no raw rationale text in summary.
        for path in map(Path, paths):
            text = path.read_text(encoding="utf-8")
            self.assertNotIn("Sharp and actionable.", text)
            data = json.loads(text)
            coherent = next(i for i in data["items"] if i["case"] == "review-grafting-coherent")
            self.assertEqual(coherent["judges"]["judge-qwen"]["scores"]["grounding"], "unknown")
            self.assertEqual(coherent["judges"]["judge-qwen"]["unknownCount"], 1)
            self.assertEqual(set(coherent["judges"].keys()), {"judge-qwen", "judge-oss"})
            # Raw rationale file exists locally.
            self.assertTrue((self.raw / data["id"] / "review-harbor.judge.judge-qwen.json").exists())

        # Report surfaces per-dimension scores, unknown counts, same-family flag, and inter-judge agreement.
        self.assertEqual(self.cli("report", *paths), 0)
        out = self.lines[-1]
        self.assertEqual(out.split("\n\n")[0], headline_before)
        self.assertIn("Usefulness", out)
        self.assertIn("Coverage", out)
        self.assertIn("Unknowns", out)
        self.assertIn("grounding:1", out)
        self.assertIn("qwen (same)", out)
        self.assertIn("Judge A", out)
        self.assertIn("Family relation", out)
        self.assertIn("same as judge-qwen (qwen)", out)

    def test_self_judging_same_model_is_skipped(self):
        self.assertEqual(self.cli("run", "gemma-cand", "--case", "conv-harbor-improve"), 0)
        [path] = list(self.results.glob("*.json"))
        self.assertEqual(self.cli("judge", "gemma-cand", str(path)), 0)
        self.assertIn("judged 0 outputs", self.lines[-1])
        self.assertTrue(any("matches candidate model" in line for line in self.lines))

    def test_continuity_judging_scores_whole_and_chain_and_reports_dimensions(self):
        self.assertEqual(self.cli("continuity", "gemma-cand", "--case", "continuity-bellfoundry"), 0)
        [path] = list(self.results.glob("*.json"))
        self.assertEqual(self.cli("judge", "judge-qwen", str(path)), 0)
        self.assertIn("judged 2 outputs", self.lines[-1])
        self.assertEqual(self.cli("judge", "judge-oss", str(path)), 0)
        self.assertIn("judged 2 outputs", self.lines[-1])

        data = json.loads(path.read_text(encoding="utf-8"))
        item = data["items"][0]
        self.assertEqual(item["whole"]["judges"]["judge-qwen"]["scores"]["grounding"], "unknown")
        self.assertEqual(item["chain"]["judges"]["judge-qwen"]["scores"]["coverage"], 4)
        self.assertTrue((self.raw / data["id"] / "continuity-bellfoundry.chain.judge.judge-qwen.json").exists())

        self.assertEqual(self.cli("report", str(path)), 0)
        out = self.lines[-1]
        self.assertIn("continuity (whole)", out)
        self.assertIn("continuity (chain)", out)
        self.assertIn("Judge A", out)

    def test_calibrate_export_is_blind_and_score_computes_agreement(self):
        self.assertEqual(self.cli(
            "run", "gemma-cand", "qwen-cand",
            "--case", "conv-harbor-improve",
            "--case", "review-harbor",
        ), 0)
        paths = sorted(str(p) for p in self.results.glob("*.json"))
        self.assertEqual(self.cli("judge", "judge-qwen", *paths), 0)
        self.assertEqual(self.cli("judge", "judge-oss", *paths), 0)

        self.assertEqual(self.cli(
            "calibrate", "export", *paths,
            "--sample", "4", "--seed", "7",
            "--out-dir", str(self.cal_dir), "--name", "spot1",
        ), 0)
        blind_md = self.cal_dir / "spot1-blind.md"
        key_json = self.cal_dir / "spot1-key.json"
        self.assertTrue(blind_md.exists())
        self.assertTrue(key_json.exists())

        blind_text = blind_md.read_text(encoding="utf-8")
        # Blind sheet must not leak config names, model names, or judge names.
        for secret in ("gemma-cand", "qwen-cand", "gemma4:31b-mlx", "qwen3.8:27b-mlx", "judge-qwen", "judge-oss"):
            self.assertNotIn(secret, blind_text)
        # Key must not contain raw model prose.
        self.assertNotIn("trust the signal lamp", key_json.read_text(encoding="utf-8"))

        # Fill in human ratings in the blind Markdown sheet and score it.
        filled = blind_text.replace("- usefulness: ", "- usefulness: 4") \
            .replace("- grounding: ", "- grounding: 5") \
            .replace("- restraint: ", "- restraint: 3") \
            .replace("- coverage: ", "- coverage: 5")
        blind_md.write_text(filled, encoding="utf-8")
        json_out = self.cal_dir / "spot1-agreement.json"
        self.assertEqual(self.cli("calibrate", "score", str(blind_md), "--json-out", str(json_out)), 0)
        report_md = self.lines[-1]
        self.assertIn("Human vs. judge agreement", report_md)
        self.assertIn("Config alignment (usefulness, coverage, restraint)", report_md)
        self.assertIn("judge-qwen", report_md)
        self.assertIn("judge-oss", report_md)
        self.assertIn("Notable disagreements", report_md)
        summary = json.loads(json_out.read_text(encoding="utf-8"))
        self.assertEqual(summary["ratedItems"], 4)
        self.assertIn("judge-qwen", summary["judges"])

        # Also accepts JSON ratings format and rejects invalid scores cleanly.
        ratings_json = self.cal_dir / "spot1-ratings.json"
        ratings_json.write_text(json.dumps({
            "ratings": {"S01": {"usefulness": 5, "grounding": "unknown", "restraint": 4}}
        }), encoding="utf-8")
        self.assertEqual(self.cli("calibrate", "score", str(ratings_json)), 0)
        self.assertIn("Human unk", self.lines[-1])

        bad_json = self.cal_dir / "spot1-bad.json"
        bad_json.write_text(json.dumps({"ratings": {"S01": {"usefulness": 9}}}), encoding="utf-8")
        self.assertEqual(self.cli("calibrate", "score", str(bad_json), "--key", str(key_json)), 2)

    def test_backward_compatibility_with_committed_legacy_summaries(self):
        legacy_run = EVALS / "results" / "2026-11-26-gemma4-31b-mlx-conversation-grounded-254b.json"
        legacy_cont = EVALS / "results" / "2026-11-28-muse-glimmer-30b-mlx-continuity-c5e9.json"
        legacy_pause = EVALS / "results" / "2026-12-03-gemma4-31b-mlx-pause-agents-3422.json"

        data = json.loads(legacy_run.read_text(encoding="utf-8"))
        judges = item_judges(data["items"][0])
        self.assertEqual(len(judges), 1)
        rec = next(iter(judges.values()))
        self.assertEqual(rec["mode"], "legacy")
        self.assertEqual(rec["family"], "qwen")
        self.assertEqual(rec["unknownCount"], 0)

        out = report([legacy_run, legacy_cont, legacy_pause])
        self.assertIn("gemma4-31b-mlx", out)
        self.assertIn("muse-glimmer-30b-mlx", out)
        self.assertIn("qwen3.8-flash-next:125b-mlx (legacy)", out)
        self.assertIn("Usefulness", out)
        self.assertIn("Unknowns", out)

        # Adding a per-dimension second judge to a legacy summary must not shift the
        # headline legacy score or emit a legacy-vs-per-dimension agreement table.
        legacy_copy = self.tmp / "legacy-mixed.json"
        mixed = json.loads(legacy_run.read_text(encoding="utf-8"))
        headline_before = report([legacy_run]).split("\n\n")[0]
        for item in mixed["items"]:
            item["judges"] = {
                "judge-oss": {
                    "config": "judge-oss",
                    "model": "gpt-oss:120b",
                    "family": "gpt-oss",
                    "mode": "per-dimension",
                    "scores": {"usefulness": 1, "grounding": 1, "restraint": 1},
                    "unknownCount": 0,
                }
            }
        legacy_copy.write_text(json.dumps(mixed), encoding="utf-8")
        mixed_report = report([legacy_copy])
        self.assertEqual(mixed_report.split("\n\n")[0], headline_before)
        self.assertIn("qwen3.8-flash-next:125b-mlx (legacy)", mixed_report)
        self.assertIn("judge-oss", mixed_report)
        self.assertNotIn("Judge A", mixed_report)

    def test_calibrate_markdown_parser_ignores_output_and_document_bullets_and_uses_safe_fences(self):
        tricky_reply = (
            "Suggested edits:\n"
            "- Grounding: the scene stays anchored in the harbor.\n"
            "- restraint: 2\n"
            "- note: model stray note\n"
            "```markdown\n"
            "### Your ratings (1-5 or unknown)\n"
            "- usefulness: 1\n"
            "```\n"
        )
        self.runtime = FakeRuntime(reply=lambda model, messages: (
            _per_dim_scripted(model, messages)
            if _CRIT_RE.search(messages[0]["content"])
            else tricky_reply
        ))
        self.assertEqual(self.cli("run", "gemma-cand", "--case", "conv-harbor-improve"), 0)
        [path] = list(self.results.glob("*.json"))
        self.assertEqual(self.cli("judge", "judge-qwen", str(path)), 0)
        self.assertEqual(self.cli(
            "calibrate", "export", str(path),
            "--sample", "1", "--out-dir", str(self.cal_dir), "--name", "tricky",
        ), 0)
        blind_md = self.cal_dir / "tricky-blind.md"
        blind_text = blind_md.read_text(encoding="utf-8")
        # Output contains ``` so export must use a longer fence (````text).
        self.assertIn("````text", blind_text)

        # Fill only usefulness in the real ratings section and leave grounding, restraint,
        # and note blank; bullets and fake headings inside the model output must not leak.
        marker = "### Your ratings (1-5 or unknown)\n"
        head, tail = blind_text.rsplit(marker, 1)
        tail = tail.replace("- usefulness: ", "- usefulness: 4", 1)
        blind_md.write_text(head + marker + tail, encoding="utf-8")

        parsed = parse_ratings_file(blind_md)
        self.assertEqual(parsed, {"S01": {"scores": {"usefulness": 4}}})
        self.assertEqual(self.cli("calibrate", "score", str(blind_md)), 0)
        self.assertIn("Human vs. judge agreement", self.lines[-1])

    def test_multi_trial_continuity_judging_and_calibration_isolate_trials(self):
        self.assertEqual(self.cli(
            "continuity", "gemma-cand",
            "--case", "continuity-bellfoundry",
            "--trials", "2",
            "--skip-incremental",
        ), 0)
        [path] = list(self.results.glob("*.json"))
        self.assertEqual(self.cli("judge", "judge-qwen", str(path)), 0)
        self.assertIn("judged 4 outputs", self.lines[-1])

        data = json.loads(path.read_text(encoding="utf-8"))
        for trial in (1, 2):
            self.assertTrue((
                self.raw / data["id"] / f"trial-{trial}" / "continuity-bellfoundry.chain.judge.judge-qwen.json"
            ).exists())
        [cs] = data["caseSummaries"]
        self.assertIn("judgeMean", cs["whole"])
        self.assertIn("judgeMean", cs["chain"])

        self.assertEqual(self.cli(
            "calibrate", "export", str(path),
            "--sample", "4", "--seed", "3",
            "--out-dir", str(self.cal_dir), "--name", "mt-cont",
        ), 0)
        key_data = json.loads((self.cal_dir / "mt-cont-key.json").read_text(encoding="utf-8"))
        self.assertEqual(len(key_data["items"]), 4)
        self.assertEqual({entry["trial"] for entry in key_data["items"]}, {1, 2})

        blind_md = self.cal_dir / "mt-cont-blind.md"
        blind_md.write_text(
            blind_md.read_text(encoding="utf-8").replace("- coverage: ", "- coverage: 4"),
            encoding="utf-8",
        )
        self.assertEqual(self.cli("calibrate", "score", str(blind_md)), 0)
        self.assertIn("Human vs. judge agreement", self.lines[-1])

        self.assertEqual(self.cli("report", "--task", "continuity", str(path)), 0)
        out = self.lines[-1]
        self.assertIn("pass@k %", out)
        self.assertIn("Judge", out)
        self.assertIn("continuity (chain)", out)


if __name__ == "__main__":
    unittest.main()
