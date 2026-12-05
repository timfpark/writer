import json
import re
import tempfile
import unittest
from pathlib import Path

from writer_evals.cli import main
from writer_evals.runner import resolve_think
from writer_evals.runtimes import FakeRuntime, Generation, ModelInfo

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
    if "living Timeline" in system:
        if "tech-storage-engine" in user or "tech-sync-protocol" in user:
            return json.dumps({"entries": []})
        if "salt-canal-ch1" in user:
            return json.dumps({"entries": [
                {"when": "Tuesday, October 14, 7:30 a.m.", "event": "Jonas brought the mail satchel.",
                 "quote": "At seven-thirty, Jonas Bell climbed the stone steps carrying the canvas mail satchel from Port Alder."},
            ]})
        return json.dumps({"entries": []})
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

    def test_multi_trial_run_varies_seeds_isolates_raw_outputs_and_reports_pass_metrics(self):
        def flaky_reply(model, messages):
            system = messages[0]["content"]
            user = messages[1]["content"]
            crit_match = _CRIT_RE.search(system)
            if crit_match:
                criterion = crit_match.group(1)
                scores = {"usefulness": "4", "grounding": "5", "restraint": "4", "coverage": "4"}
                return json.dumps({"score": scores.get(criterion, "unknown"), "rationale": "Solid."})
            seed = self.runtime.calls[-1]["options"]["seed"]
            # Make latency vary deterministically with seed to verify dispersion metrics.
            latency = 1.0 + (seed - 1) * 0.5
            if "Clarity background agent" in system:
                if "grafting" in user:
                    # Coherent control: emit one anchored false alarm on trial 2 (seed=11) only.
                    if seed == 11:
                        text = json.dumps({"findings": [{"kind": "clarity", "text": "Spurious.", "passages": [
                            {"document": "grafting",
                             "quote": "The rootstock trees stood in a crooked line along the fence"}]}]})
                    else:
                        text = json.dumps({"findings": []})
                    return Generation(text=text, ttft_s=0.2, first_token_s=0.2, total_s=latency,
                                      prompt_tokens=100, prompt_s=0.2, output_tokens=12, output_s=0.5)
                # Planted case cl-bridge-survey: pass on all 3 trials (both planted passages).
                text = json.dumps({"findings": [
                    {"kind": "clarity", "text": "Clarify pronouns.", "passages": [
                        {"document": "cl-bridge-survey",
                         "quote": "Martin handed Devon his notebook before he climbed down to check his harness"}]},
                    {"kind": "clarity", "text": "Fix spatial blocking.", "passages": [
                        {"document": "cl-bridge-survey",
                         "quote": "Standing beneath the steel railing on the dry bank while still leaning over the mid-span guardrail above the current"}]},
                ]})
                return Generation(text=text, ttft_s=0.2, first_token_s=0.2, total_s=latency,
                                  prompt_tokens=100, prompt_s=0.2, output_tokens=40, output_s=0.5)
            return scripted(model, messages)

        self.runtime = FakeRuntime(reply=flaky_reply)
        rc = self.cli(
            "run", "fake-a",
            "--case", "cl-bridge-survey",
            "--case", "cl-grafting-coherent",
            "--trials", "3",
            "--seed-offsets", "0,10,20",
        )
        self.assertEqual(rc, 0)
        [path] = self.results.glob("*.json")
        result = json.loads(path.read_text())
        self.assertEqual(result["trials"], 3)
        self.assertEqual(result["seedOffsets"], [0, 10, 20])
        self.assertEqual(len(result["items"]), 6)

        # Cases sweep per trial so repeated trials of one case do not run back-to-back.
        self.assertEqual([i["trial"] for i in result["items"]], [1, 1, 2, 2, 3, 3])

        # Base seed in test configs is 1 -> trial seeds must be 1, 11, 21.
        ctrl_items = [i for i in result["items"] if i["case"] == "cl-grafting-coherent"]
        self.assertEqual([i["trial"] for i in ctrl_items], [1, 2, 3])
        self.assertEqual([i["seed"] for i in ctrl_items], [1, 11, 21])
        self.assertEqual([i["scores"]["passed"] for i in ctrl_items], [True, False, True])
        # Trial 2 failed strictly on zeroFalseAlarms (its anchor resolved cleanly).
        self.assertTrue(ctrl_items[1]["scores"]["passChecks"]["anchorsResolved"])
        self.assertFalse(ctrl_items[1]["scores"]["passChecks"]["zeroFalseAlarms"])

        # Raw outputs are isolated per trial with zero collisions.
        for trial in (1, 2, 3):
            for cid in ("cl-bridge-survey", "cl-grafting-coherent"):
                raw_file = self.raw / result["id"] / f"trial-{trial}" / f"{cid}.json"
                self.assertTrue(raw_file.exists(), str(raw_file))
                raw_payload = json.loads(raw_file.read_text())
                self.assertEqual(raw_payload["trial"], trial)
                self.assertEqual(raw_payload["seed"], 1 + (trial - 1) * 10)

        # Per-case summaries capture pass@k, pass^k, passRate, and dispersion.
        by_case = {cs["case"]: cs for cs in result["caseSummaries"]}
        ctrl_sum = by_case["cl-grafting-coherent"]
        self.assertTrue(ctrl_sum["isControl"])
        self.assertEqual((ctrl_sum["trials"], ctrl_sum["passed"]), (3, 2))
        self.assertAlmostEqual(ctrl_sum["passRate"], 2 / 3, places=4)
        self.assertEqual(ctrl_sum["passAtK"], 1.0)
        self.assertEqual(ctrl_sum["passPowK"], 0.0)
        self.assertEqual(ctrl_sum["totalSeconds"]["median"], 6.0)
        self.assertEqual(ctrl_sum["totalSeconds"]["range"], 10.0)
        self.assertEqual(ctrl_sum["totalSeconds"]["iqr"], 5.0)

        planted_sum = by_case["cl-bridge-survey"]
        self.assertEqual((planted_sum["passAtK"], planted_sum["passPowK"]), (1.0, 1.0))

        # Rescore recomputes every trial cleanly from isolated raw files and refreshes caseSummaries.
        result["caseSummaries"] = []
        for item in result["items"]:
            item["scores"] = {"valid": False}
        path.write_text(json.dumps(result, indent=2) + "\n")
        self.assertEqual(self.cli("rescore", str(path)), 0)
        self.assertIn("rescored 6 outputs", self.lines[-1])
        rescored = json.loads(path.read_text())
        rescored_ctrl = next(cs for cs in rescored["caseSummaries"] if cs["case"] == "cl-grafting-coherent")
        self.assertEqual((rescored_ctrl["passed"], rescored_ctrl["passAtK"], rescored_ctrl["passPowK"]),
                         (2, 1.0, 0.0))

        # Judge scores every trial separately and stores per-trial judge verdicts.
        self.assertEqual(self.cli("judge", "judge", str(path)), 0)
        self.assertIn("judged 6 outputs", self.lines[-1])
        for trial in (1, 2, 3):
            self.assertTrue((self.raw / result["id"] / f"trial-{trial}" / "cl-grafting-coherent.judge.judge.json").exists())
        judged = json.loads(path.read_text())
        judged_ctrl = next(cs for cs in judged["caseSummaries"] if cs["case"] == "cl-grafting-coherent")
        self.assertIn("judgeMean", judged_ctrl)

        # Report displays pass@k, pass^k, control pass^k, dispersion, and per-trial normalized counts.
        self.assertEqual(self.cli("report", "--task", "clarity", str(path)), 0)
        table = self.lines[-1]
        self.assertIn("pass@k %", table)
        self.assertIn("pass^k %", table)
        self.assertIn("Control pass^k %", table)
        self.assertIn("Range s", table)
        self.assertIn("IQR s", table)
        self.assertIn("cl-grafting-coherent", table)
        # 2/2 planted per trial and 1 coherent false alarm over 3 trials -> 2.0/2 and 0.33 (not 6/6 and 1).
        agent_row = next(line for line in table.splitlines() if line.startswith("| fake-a | clarity "))
        self.assertIn("| 2.0/2 ", agent_row)
        self.assertIn("| 0.33 ", agent_row)
        self.assertIn("| 0.00 ", agent_row)

    def test_multi_trial_continuity_varies_seeds_rescores_and_reports(self):
        def cont_reply(model, messages):
            seed = self.runtime.calls[-1]["options"]["seed"]
            latency = 1.0 + (seed - 1) * 0.25
            system = messages[0]["content"]
            user = messages[1]["content"]
            if "living Story Notes" in system:
                text = json.dumps({"entries": []})
            elif "merged Story Notes" in system:
                # Coherent control continuity-orchard-coherent: false alarm on trial 2 (seed=6) only.
                if "orchard-ch2" in user and seed == 6:
                    text = json.dumps({"findings": [{"kind": "disconnect", "text": "Spurious.", "passages": [
                        {"document": "orchard-ch1",
                         "quote": "Vance Family Orchard sat on a limestone ridge four miles east of the river"},
                        {"document": "orchard-ch1",
                         "quote": "Clara Vance pulled on her canvas jacket and checked the wooden picking crates"},
                    ]}]})
                else:
                    text = json.dumps({"findings": []})
            else:
                # Whole review: clean on all trials.
                text = json.dumps({"findings": []})
            return Generation(text=text, ttft_s=0.1, first_token_s=0.1, total_s=latency,
                              prompt_tokens=100, prompt_s=0.2, output_tokens=10, output_s=0.5)

        self.runtime = FakeRuntime(reply=cont_reply)
        rc = self.cli(
            "continuity", "fake-a",
            "--case", "continuity-orchard-coherent",
            "--trials", "3",
            "--seed-step", "5",
            "--skip-incremental",
        )
        self.assertEqual(rc, 0)
        [path] = self.results.glob("*.json")
        result = json.loads(path.read_text())
        self.assertEqual(result["trials"], 3)
        self.assertEqual(result["seedOffsets"], [0, 5, 10])
        self.assertEqual(len(result["items"]), 3)
        self.assertEqual([i["seed"] for i in result["items"]], [1, 6, 11])
        for trial in (1, 2, 3):
            self.assertTrue((self.raw / result["id"] / f"trial-{trial}" / "continuity-orchard-coherent.json").exists())

        [cs] = result["caseSummaries"]
        self.assertEqual((cs["whole"]["passAtK"], cs["whole"]["passPowK"]), (1.0, 1.0))
        self.assertEqual((cs["chain"]["passed"], cs["chain"]["passAtK"], cs["chain"]["passPowK"]),
                         (2, 1.0, 0.0))
        self.assertGreater(cs["chain"]["totalSeconds"]["range"], 0)

        self.assertEqual(self.cli("rescore", str(path)), 0)
        self.assertEqual(self.cli("report", "--task", "continuity", str(path)), 0)
        table = self.lines[-1]
        self.assertIn("pass@k %", table)
        self.assertIn("pass^k %", table)
        self.assertIn("Range s", table)
        self.assertIn("continuity-orchard-coherent", table)
        chain_row = next(line for line in table.splitlines() if line.startswith("| fake-a | chain "))
        self.assertIn("| 0.33 ", chain_row)

    def test_invalid_trial_and_seed_flags_exit_2(self):
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor", "--trials", "0"), 2)
        self.assertIn("--trials", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "3", "--seed-step", "0"), 2)
        self.assertIn("--seed-step", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "3", "--seed-step", "-1"), 2)
        self.assertIn("--seed-step", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "3", "--seed-offsets", "0,1"), 2)
        self.assertIn("--seed-offsets", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "3", "--seed-offsets", "5,5,5"), 2)
        self.assertIn("distinct", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "2", "--seed-offsets", "0,-5"), 2)
        self.assertIn(">= 0", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "2", "--seed-step", "2", "--seed-offsets", "0,2"), 2)
        self.assertIn("not both", self.errors[-1])
        self.assertEqual(self.cli("run", "fake-a", "--case", "review-harbor",
                                  "--trials", "2", "--seed-offsets", "0,abc"), 2)
        self.assertIn("expected integers", self.errors[-1])

    def test_multi_trial_report_excludes_fully_errored_case_and_records_per_task_continuity_seeds(self):
        # Continuity config with per-task seeds records per-task 'seeds' rather than a single 'seed'.
        self.configs.write_text(json.dumps({
            "defaults": {"options": {"seed": 10}},
            "configs": [{
                "name": "split-seeds", "runtime": "fake", "model": "fake:a",
                "review": {"options": {"seed": 20}},
                "continuity": {"options": {"seed": 30}},
            }],
        }))
        rc = self.cli(
            "continuity", "split-seeds",
            "--case", "continuity-bellfoundry",
            "--case", "continuity-observatory",
            "--trials", "2", "--skip-incremental",
        )
        self.assertEqual(rc, 0)
        [cont_path] = self.results.glob("*continuity*.json")
        cont_res = json.loads(cont_path.read_text())
        self.assertEqual([i["trial"] for i in cont_res["items"]], [1, 1, 2, 2])
        self.assertNotIn("seed", cont_res["items"][0])
        self.assertEqual(cont_res["items"][0]["seeds"], {"review": 20, "story-notes": 10, "continuity": 30})
        self.assertEqual(cont_res["items"][2]["seeds"], {"review": 21, "story-notes": 11, "continuity": 31})

        # Multi-trial run table excludes cases whose trials all errored from Cases count
        # and normalizes review counts per trial.
        synth = {
            "schema": 1, "kind": "run", "id": "2026-12-04-err-case", "trials": 2,
            "config": {"name": "err-cfg", "model": {"quantization": "Q4"}, "review": {"prompt": "review"}},
            "items": [
                {"case": "r1", "task": "review", "split": "tune", "length": "scene", "trial": 1,
                 "totalSeconds": 2.0, "tokensPerSecond": 50.0,
                 "scores": {"valid": True, "anchors": 1, "anchorsResolved": 1,
                            "planted": {"p1": True}, "falseAlarms": {"disconnect": 1}, "passed": False}},
                {"case": "r1", "task": "review", "split": "tune", "length": "scene", "trial": 2,
                 "totalSeconds": 3.0, "tokensPerSecond": 50.0,
                 "scores": {"valid": True, "anchors": 1, "anchorsResolved": 1,
                            "planted": {"p1": True}, "falseAlarms": {"disconnect": 0}, "passed": True}},
                {"case": "r-err", "task": "review", "split": "tune", "length": "scene", "trial": 1,
                 "error": "timeout"},
                {"case": "r-err", "task": "review", "split": "tune", "length": "scene", "trial": 2,
                 "error": "timeout"},
            ],
        }
        from writer_evals.report import summarize_run
        summary = summarize_run(synth)
        self.assertEqual(summary["cases"], 1)
        self.assertEqual(summary["errors"], 2)
        self.assertEqual(summary["valid"], "1.0/1")
        self.assertEqual(summary["planted"], "1.0/1")
        self.assertAlmostEqual(summary["falseAlarms"], 0.5)

    def test_service_runtime_warns_when_seed_flags_passed_and_omits_seed_offsets(self):
        class StubServiceRuntime(FakeRuntime):
            name = "service"

            def chat_case(self, case):
                return Generation(text='Keep "Her heart was pounding like a drum."',
                                  ttft_s=0.1, first_token_s=0.1, total_s=0.5,
                                  prompt_tokens=50, prompt_s=0.1, output_tokens=10, output_s=0.2)

        self.runtime = StubServiceRuntime(reply=scripted, name="service")
        rc = self.cli(
            "run", "fake-a",
            "--case", "conv-harbor-improve",
            "--trials", "2",
            "--seed-step", "5",
        )
        self.assertEqual(rc, 0)
        self.assertTrue(any("service runtime does not accept per-trial seeds" in line for line in self.lines))
        [path] = self.results.glob("*.json")
        result = json.loads(path.read_text())
        self.assertEqual(result["trials"], 2)
        self.assertNotIn("seedOffsets", result)

    def test_report_renders_all_committed_single_trial_summaries_without_error(self):
        committed = sorted((EVALS / "results").glob("*.json"))
        self.assertTrue(committed)
        for extra in ([], ["--split", "tune"], ["--split", "holdout"],
                      ["--task", "pause-agents"], ["--task", "continuity"]):
            rc = main(["--results-dir", str(EVALS / "results"), "report", *extra],
                      out=self.lines.append, err=self.errors.append)
            self.assertEqual(rc, 0, f"report failed for {extra}: {self.errors}")
            self.assertTrue(self.lines[-1].startswith("| "))

    def test_report_mixes_legacy_single_trial_and_multi_trial_conversation_runs(self):
        rc = self.cli("run", "fake-a", "--case", "conv-harbor-improve", "--trials", "3")
        self.assertEqual(rc, 0)
        [multi_path] = self.results.glob("*.json")
        # Pair with a legacy committed single-trial conversation summary lacking 'trials' and 'passed'.
        legacy = EVALS / "results" / "2026-11-26-gemma4-31b-mlx-conversation-grounded-254b.json"
        self.assertEqual(self.cli("report", "--task", "conversation", str(legacy), str(multi_path)), 0)
        table = self.lines[-1]
        self.assertIn("TTFT IQR s", table)
        self.assertIn("pass@k %", table)
        self.assertIn("pass^k %", table)
        self.assertIn("| fake-a ", table)
        self.assertIn("| gemma4-31b-mlx ", table)

    def test_timeline_task_runs_and_checks_technical_nonfiction_controls(self):
        rc = self.cli(
            "run", "fake-a",
            "--task", "timeline",
            "--case", "timeline-salt-canal",
            "--case", "timeline-tech-storage-engine",
            "--prompt", "timeline-focused",
        )
        self.assertEqual(rc, 0)
        [path] = self.results.glob("*.json")
        result = json.loads(path.read_text())
        by_case = {item["case"]: item for item in result["items"]}
        self.assertEqual(by_case["timeline-tech-storage-engine"]["scores"]["falseAlarms"], {"timeline": 0})
        self.assertTrue(by_case["timeline-tech-storage-engine"]["scores"]["passed"])
        self.assertEqual(by_case["timeline-salt-canal"]["scores"]["entries"], 1)
        self.assertTrue(by_case["timeline-salt-canal"]["scores"]["matched"]["ch1-seven-thirty-mail"])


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
