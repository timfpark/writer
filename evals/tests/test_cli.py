import json
import re
import tempfile
import unittest
from pathlib import Path

from writer_evals.cli import main
from writer_evals.runner import resolve_think
from writer_evals.runtimes import FakeRuntime, ModelInfo

EVALS = Path(__file__).resolve().parent.parent
_CRIT_RE = re.compile(r"judging ONLY ONE criterion[\s—(]+(\w+)")


def scripted(model, messages):
    system = messages[0]["content"]
    user = messages[1]["content"]
    crit_match = _CRIT_RE.search(system)
    if crit_match:
        criterion = crit_match.group(1)
        scores = {"usefulness": "4", "grounding": "5", "restraint": "3", "coverage": "4"}
        return json.dumps({"score": scores.get(criterion, "unknown"), "rationale": f"{criterion} ok."})
    if "Weak prose background agent" in system:
        if "tech-storage-engine" in user or "grafting" in user:
            return json.dumps({"findings": []})
        return json.dumps({"findings": [{"kind": "weak-prose", "text": "Cut the melodramatic cliché.", "passages": [
            {"document": "wp-canal-lock", "quote": "Henrik's blood ran cold and fear gripped his heart like an icy vice"}]}]})
    if "Clarity background agent" in system:
        if "tech-storage-engine" in user:
            return json.dumps({"findings": [{"kind": "clarity", "text": "False alarm on WAL.", "passages": [
                {"document": "tech-storage-engine", "quote": "Every write enters the engine through a staging directory"}]}]})
        if "grafting" in user:
            return json.dumps({"findings": []})
        return json.dumps({"findings": [{"kind": "clarity", "text": "Clarify pronouns.", "passages": [
            {"document": "cl-bridge-survey", "quote": "Martin handed Devon his notebook before he climbed down to check his harness"}]}]})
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
    if "background" in system:
        return json.dumps({"findings": [{"kind": "suggestion", "text": "Show the fear.", "passages": [
            {"document": "harbor-light", "quote": "Her heart was pounding like a drum."}]}]})
    return 'Cut "Her heart was pounding like a drum" and trust the signal lamp.'


class CliTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.configs = self.tmp / "configs.json"
        self.configs.write_text(json.dumps({
            "defaults": {"options": {"seed": 1}, "review": {"options": {"num_predict": 500}}},
            "configs": [{"name": "fake-a", "runtime": "fake", "model": "fake:a"},
                        {"name": "fake-b", "runtime": "fake", "model": "fake:b"},
                        {"name": "absent", "runtime": "fake", "model": "missing:x"},
                        {"name": "judge", "runtime": "fake", "model": "fake:judge"}]}))
        self.results, self.raw = self.tmp / "results", self.tmp / "raw"
        self.runtime = FakeRuntime(reply=scripted)
        self.lines, self.errors = [], []

    def tearDown(self):
        self._tmp.cleanup()

    def cli(self, *args):
        argv = ["--configs", str(self.configs), "--results-dir", str(self.results),
                "--raw-dir", str(self.raw), *args]
        return main(argv, runtime=self.runtime, out=self.lines.append, err=self.errors.append)

    def test_run_writes_summary_without_output_text_and_keeps_raw_output_aside(self):
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor", "--case", "conv-harbor-improve"), 0)
        [path] = self.results.glob("*.json")
        result = json.loads(path.read_text())
        self.assertEqual((result["kind"], result["config"]["model"]["quantization"]), ("run", "Q4_K_M"))
        review = next(i for i in result["items"] if i["task"] == "review")
        self.assertEqual(review["scores"]["planted"], {"weak-paragraph": True, "unopened-letter": False})
        self.assertEqual(review["scores"]["falseAlarms"], {"disconnect": 0})
        self.assertNotIn("pounding", path.read_text())
        self.assertTrue((self.raw / result["id"] / "review-harbor.json").exists())
        review_call = next(c for c in self.runtime.calls if c["format"])
        self.assertEqual(review_call["options"]["num_ctx"], 8192)

    def test_judge_rescore_and_report(self):
        self.cli("run", "fake-a", "fake-b", "--case", "conv-harbor-improve")
        paths = sorted(str(p) for p in self.results.glob("*.json"))
        self.assertEqual(self.cli("judge", "judge", *paths), 0)
        self.assertIn("judged 2 outputs", self.lines[-1])
        self.assertEqual(self.cli("rescore", *paths), 0)
        self.assertIn("rescored 2 outputs", self.lines[-1])
        self.assertEqual(self.cli("report"), 0)
        self.assertIn("| fake-a ", self.lines[-1])
        self.assertIn("| 4.0 ", self.lines[-1])

    def test_missing_model_and_unknown_config_exit_2(self):
        self.assertEqual(self.cli("run", "absent", "--case", "review-harbor"), 2)
        self.assertIn("not pulled", self.errors[-1])
        self.assertEqual(self.cli("run", "nope"), 2)
        self.assertIn("unknown config 'nope'", self.errors[-1])

    def test_config_prompt_selection_records_name_and_digest_and_separates_splits(self):
        prompts = self.tmp / "prompts"
        prompts.mkdir()
        for src in (EVALS / "prompts").glob("*.txt"):
            (prompts / src.name).write_text(src.read_text(encoding="utf-8"), encoding="utf-8")
        (prompts / "conversation-tight.txt").write_text(
            "[system]\nBe terse.\n[user]\n{{documents}}\n{{selection}}\n{{request}}\n",
            encoding="utf-8",
        )
        self.configs.write_text(json.dumps({
            "defaults": {"options": {"seed": 1}},
            "configs": [
                {"name": "base", "runtime": "fake", "model": "fake:a"},
                {"name": "tight", "runtime": "fake", "model": "fake:a",
                 "conversation": {"prompt": "conversation-tight"}},
                {"name": "judge", "runtime": "fake", "model": "fake:judge"},
            ]}))
        argv = ["--configs", str(self.configs), "--prompts-dir", str(prompts),
                "--results-dir", str(self.results), "--raw-dir", str(self.raw)]
        rc = main([*argv, "run", "base", "tight",
                   "--case", "conv-harbor-improve", "--case", "conv-harbor-explore"],
                  runtime=self.runtime, out=self.lines.append, err=self.errors.append)
        self.assertEqual(rc, 0)
        by_cfg = {json.loads(p.read_text())["config"]["name"]: json.loads(p.read_text())
                  for p in self.results.glob("*.json")}
        tight = by_cfg["tight"]
        self.assertEqual(tight["config"]["conversation"]["prompt"], "conversation-tight")
        self.assertEqual(tight["config"]["conversation"]["promptDigest"],
                         tight["prompts"]["conversation-tight"])
        self.assertEqual({i["prompt"] for i in tight["items"]}, {"conversation-tight"})
        self.assertEqual({i["promptDigest"] for i in tight["items"]},
                         {tight["prompts"]["conversation-tight"]})
        self.assertTrue(any("Be terse." in c["messages"][0]["content"] for c in self.runtime.calls))

        # Report separates tune and holdout and shows prompt name, digest, and tokens/reply.
        self.assertEqual(main([*argv, "report", "--split", "tune"],
                              runtime=self.runtime, out=self.lines.append, err=self.errors.append), 0)
        tune_table = self.lines[-1]
        self.assertIn("Prompt", tune_table)
        self.assertIn("Tok/reply", tune_table)
        self.assertIn("conversation-tight", tune_table)
        self.assertIn(tight["prompts"]["conversation-tight"], tune_table)

        self.assertEqual(main([*argv, "report", "--split", "holdout"],
                              runtime=self.runtime, out=self.lines.append, err=self.errors.append), 0)
        holdout_table = self.lines[-1]
        self.assertIn("conversation-tight", holdout_table)
        self.assertIn("| 1 ", holdout_table)

    def test_unknown_prompt_and_prompt_override_validation(self):
        self.configs.write_text(json.dumps({
            "configs": [{"name": "bad", "runtime": "fake", "model": "fake:a",
                         "conversation": {"prompt": "no-such-prompt"}}]}))
        self.assertEqual(self.cli("list"), 2)
        self.assertIn("no-such-prompt", self.errors[-1])

        self.configs.write_text(json.dumps({
            "configs": [{"name": "ok", "runtime": "fake", "model": "fake:a"}]}))
        self.assertEqual(self.cli("run", "ok", "--case", "conv-harbor-improve",
                                  "--case", "review-harbor", "--prompt", "conversation"), 2)
        self.assertIn("ambiguous", self.errors[-1])
        self.assertEqual(self.cli("run", "ok", "--case", "conv-harbor-improve",
                                  "--prompt", "missing-variant"), 2)
        self.assertIn("unknown prompt 'missing-variant'", self.errors[-1])

    def test_continuity_command_scores_chain_whole_incremental_and_reports_splits(self):
        rc = self.cli("continuity", "fake-a", "--case", "continuity-bellfoundry",
                      "--case", "continuity-observatory")
        self.assertEqual(rc, 0)
        [path] = self.results.glob("*.json")
        result = json.loads(path.read_text())
        self.assertEqual(result["kind"], "continuity")
        self.assertNotIn("stooped from the furnace room", path.read_text())
        bell = next(i for i in result["items"] if i["case"] == "continuity-bellfoundry")
        self.assertEqual(bell["whole"]["scores"]["planted"]["soren-age"], False)
        self.assertEqual(bell["chain"]["scores"]["planted"]["soren-age"], True)
        self.assertEqual(bell["chain"]["storyNotes"]["matched"]["ch1-soren-age"], True)
        self.assertEqual(bell["chain"]["storyNotes"]["matched"]["ch3-soren-age-31"], True)
        self.assertEqual(bell["incremental"]["chapter"], "bellfoundry-ch3")
        self.assertEqual(bell["incremental"]["scores"]["planted"]["soren-age"], True)
        self.assertTrue((self.raw / result["id"] / "continuity-bellfoundry.json").exists())

        self.assertEqual(self.cli("rescore", str(path)), 0)
        self.assertEqual(self.cli("report", "--split", "tune", str(path)), 0)
        self.assertIn("| fake-a | chain ", self.lines[-1])
        self.assertIn("Rebuild s", self.lines[-1])
        self.assertEqual(self.cli("report", "--split", "holdout", str(path)), 0)
        self.assertIn("| fake-a | whole ", self.lines[-1])

    def test_pause_agents_run_judge_rescore_and_report_separate_false_alarms(self):
        rc = self.cli(
            "run", "fake-a",
            "--case", "wp-canal-lock",
            "--case", "wp-grafting-coherent",
            "--case", "wp-tech-storage-engine",
            "--case", "cl-bridge-survey",
            "--case", "cl-grafting-coherent",
            "--case", "cl-tech-storage-engine",
        )
        self.assertEqual(rc, 0)
        [path] = self.results.glob("*.json")
        self.assertIn("pause-agents", path.name)
        result = json.loads(path.read_text())
        self.assertNotIn("melodramatic", path.read_text())
        wp_tech = next(i for i in result["items"] if i["case"] == "wp-tech-storage-engine")
        self.assertEqual(wp_tech["domain"], "technical-nonfiction")
        self.assertTrue(wp_tech["hasChangedParagraph"])
        self.assertEqual(wp_tech["scores"]["falseAlarms"], {"weak-prose": 0})
        cl_tech = next(i for i in result["items"] if i["case"] == "cl-tech-storage-engine")
        self.assertEqual(cl_tech["scores"]["falseAlarms"], {"clarity": 1})

        self.assertEqual(self.cli("judge", "judge", str(path)), 0)
        self.assertIn("judged 6 outputs", self.lines[-1])
        self.assertEqual(self.cli("rescore", str(path)), 0)
        self.assertIn("rescored 6 outputs", self.lines[-1])
        self.assertEqual(self.cli("report", "--task", "pause-agents", "--split", "tune", str(path)), 0)
        table = self.lines[-1]
        self.assertIn("Tech NF FA findings", table)
        self.assertIn("Coherent FA findings", table)
        self.assertIn("| fake-a | weak-prose ", table)
        self.assertIn("| fake-a | clarity ", table)
        self.assertIn("Pause s", table)
        # Ensure judge-agent rendered domain and agent metadata.
        judge_calls = [c for c in self.runtime.calls if "judging" in c["messages"][0]["content"]]
        self.assertTrue(any("Weak prose" in c["messages"][0]["content"] for c in judge_calls))
        self.assertTrue(any("technical nonfiction" in c["messages"][0]["content"] for c in judge_calls))


class ThinkTest(unittest.TestCase):
    def test_lowest_prefers_a_named_level_and_omits_think_for_models_without_it(self):
        def model(*levels):
            return ModelInfo(name="m", thinking=list(levels))
        self.assertEqual(resolve_think("lowest", model(False, "low", "high")), "low")
        self.assertEqual(resolve_think("lowest", model(False, True)), False)
        self.assertEqual(resolve_think("highest", model(False, True)), True)
        self.assertEqual(resolve_think("highest", model("low", "medium", "high")), "high")
        self.assertIsNone(resolve_think("lowest", model()))
        self.assertIsNone(resolve_think(False, model()))


if __name__ == "__main__":
    unittest.main()
