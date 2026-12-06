"""Tests for reporting zero-prose real-use Chat A/B statistics alongside synthetic runs."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from writer_evals.cli import main
from writer_evals.report import report


def _sample_ab_export() -> dict:
    return {
        "kind": "abTrials",
        "schemaVersion": 1,
        "exportedAt": "2026-12-05T12:00:00.000000Z",
        "totalSamples": 10,
        "variants": [
            {
                "mode": "conversation",
                "model": "gemma4:31b-mlx",
                "promptName": "conversation-grounded",
                "promptDigest": "c0a3c0b9f874",
                "promptVersion": "conversation-grounded@c0a3c0b9f874",
                "wins": 3,
                "losses": 5,
                "ties": 2,
                "samples": 10,
                "winRate": 0.3,
                "meanFirstTokenMs": 1900,
                "meanTotalMs": 6200,
            },
            {
                "mode": "conversation",
                "model": "gemma4:31b-mlx",
                "promptName": "conversation-concise",
                "promptDigest": "aa11bb22cc33",
                "promptVersion": "conversation-concise@aa11bb22cc33",
                "wins": 5,
                "losses": 3,
                "ties": 2,
                "samples": 10,
                "winRate": 0.5,
                "meanFirstTokenMs": 1750,
                "meanTotalMs": 5400,
            },
        ],
        "matchups": [
            {
                "mode": "conversation",
                "varies": "prompt",
                "baseline": {
                    "model": "gemma4:31b-mlx",
                    "promptName": "conversation-grounded",
                    "promptDigest": "c0a3c0b9f874",
                    "promptVersion": "conversation-grounded@c0a3c0b9f874",
                },
                "challenger": {
                    "model": "gemma4:31b-mlx",
                    "promptName": "conversation-concise",
                    "promptDigest": "aa11bb22cc33",
                    "promptVersion": "conversation-concise@aa11bb22cc33",
                },
                "baselineWins": 3,
                "challengerWins": 5,
                "ties": 2,
                "samples": 10,
                "baselineWinRate": 0.3,
                "challengerWinRate": 0.5,
                "baselineMeanFirstTokenMs": 1900,
                "baselineMeanTotalMs": 6200,
                "challengerMeanFirstTokenMs": 1750,
                "challengerMeanTotalMs": 5400,
                "firstRecordedAt": "2026-12-05T10:00:00.000000Z",
                "lastRecordedAt": "2026-12-05T11:55:00.000000Z",
            }
        ],
    }


def _sample_synthetic_run() -> dict:
    return {
        "kind": "run",
        "config": {
            "name": "gemma4-31b-mlx",
            "model": {"name": "gemma4:31b-mlx", "quantization": "nvfp4"},
            "conversation": {"prompt": "conversation-grounded", "promptDigest": "c0a3c0b9f874"},
        },
        "prompts": {"conversation-grounded": "c0a3c0b9f874"},
        "items": [
            {
                "case": "conv-harbor",
                "task": "conversation",
                "split": "holdout",
                "length": "scene",
                "ttftSeconds": 2.0,
                "totalSeconds": 6.0,
                "tokensPerSecond": 38.0,
                "outputTokens": 180,
                "scores": {"quotes": 2, "quotesGrounded": 2, "words": 140},
                "resources": {"maxRunnerGb": 18.3, "meanWatts": 40.0},
            }
        ],
    }


class AbReportTests(unittest.TestCase):
    def test_report_renders_ab_trials_beside_synthetic_runs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ab_path = root / "ab-export.json"
            run_path = root / "synthetic-run.json"
            ab_path.write_text(json.dumps(_sample_ab_export()), encoding="utf-8")
            run_path.write_text(json.dumps(_sample_synthetic_run()), encoding="utf-8")

            md = report([run_path, ab_path])
            # Synthetic conversation table is present.
            self.assertIn("gemma4-31b-mlx", md)
            # Real-use variant table is present.
            self.assertIn("Win rate %", md)
            self.assertIn("conversation-concise", md)
            self.assertIn("aa11bb22cc33", md)
            self.assertIn("50", md)
            self.assertIn("1.75", md)
            # Head-to-head matchup table is present.
            self.assertIn("Base W", md)
            self.assertIn("Chal W", md)
            self.assertIn("prompt", md)

            # CLI report command reads the export cleanly with exit code 0.
            lines = []
            rc = main(["report", str(run_path), str(ab_path)], out=lines.append, err=lines.append)
            self.assertEqual(rc, 0)
            combined = "\n".join(lines)
            self.assertIn("conversation-concise@aa11bb22cc33", combined)

    def test_report_filters_ab_trials_by_task(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ab_path = Path(tmp) / "ab-export.json"
            ab_path.write_text(json.dumps(_sample_ab_export()), encoding="utf-8")

            self.assertIn("conversation-concise", report([ab_path], task="conversation"))
            self.assertEqual(report([ab_path], task="review"), "")

    def test_report_includes_ab_trials_when_split_is_specified(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ab_path = root / "ab-export.json"
            run_path = root / "synthetic-run.json"
            ab_path.write_text(json.dumps(_sample_ab_export()), encoding="utf-8")
            run_path.write_text(json.dumps(_sample_synthetic_run()), encoding="utf-8")

            md = report([run_path, ab_path], split="holdout")
            self.assertIn("gemma4-31b-mlx", md)
            self.assertIn("conversation-concise@aa11bb22cc33", md)
            self.assertIn("Win rate %", md)

    def test_report_renders_background_review_ab_and_implicit_outcomes(self) -> None:
        export = _sample_ab_export()
        export["totalSamples"] = 14
        export["variants"].append({
            "mode": "pauseReview",
            "model": "gemma4:31b-mlx",
            "promptName": "pause-combined-strict",
            "promptDigest": "112233445566",
            "promptVersion": "pause-combined-strict@112233445566",
            "wins": 3,
            "losses": 1,
            "ties": 0,
            "samples": 4,
            "winRate": 0.75,
            "meanFirstTokenMs": None,
            "meanTotalMs": 1450,
        })
        export["matchups"].append({
            "mode": "pauseReview",
            "varies": "prompt",
            "baseline": {
                "model": "gemma4:31b-mlx",
                "promptName": "pause-combined-focused",
                "promptDigest": "001122334455",
                "promptVersion": "pause-combined-focused@001122334455",
            },
            "challenger": {
                "model": "gemma4:31b-mlx",
                "promptName": "pause-combined-strict",
                "promptDigest": "112233445566",
                "promptVersion": "pause-combined-strict@112233445566",
            },
            "baselineWins": 1,
            "challengerWins": 3,
            "ties": 0,
            "samples": 4,
            "baselineWinRate": 0.25,
            "challengerWinRate": 0.75,
            "baselineMeanFirstTokenMs": None,
            "baselineMeanTotalMs": 1800,
            "challengerMeanFirstTokenMs": None,
            "challengerMeanTotalMs": 1450,
            "firstRecordedAt": "2026-12-05T10:00:00.000000Z",
            "lastRecordedAt": "2026-12-05T11:55:00.000000Z",
        })
        export["findingOutcomes"] = [
            {
                "mode": "pauseReview",
                "agent": "weakProse",
                "agentLabel": "Weak prose",
                "model": "gemma4:31b-mlx",
                "promptName": "pause-combined-strict",
                "promptDigest": "112233445566",
                "promptVersion": "pause-combined-strict@112233445566",
                "acted": 6,
                "dismissed": 2,
                "total": 8,
                "actRate": 0.75,
                "dismissRate": 0.25,
                "firstRecordedAt": "2026-12-05T10:00:00.000000Z",
                "lastRecordedAt": "2026-12-05T11:55:00.000000Z",
            },
            {
                "mode": "review",
                "agent": "continuity",
                "agentLabel": "Continuity check",
                "model": "muse-glimmer:30b-mlx",
                "promptName": "continuity-focused",
                "promptDigest": "deadbeef1234",
                "promptVersion": "continuity-focused@deadbeef1234",
                "acted": 4,
                "dismissed": 1,
                "total": 5,
                "actRate": 0.8,
                "dismissRate": 0.2,
                "firstRecordedAt": "2026-12-05T10:00:00.000000Z",
                "lastRecordedAt": "2026-12-05T11:55:00.000000Z",
            },
        ]
        export["suggestionOutcomes"] = [
            {
                "mode": "conversation",
                "model": "gemma4:31b-mlx",
                "promptName": "conversation-concise",
                "promptDigest": "aa11bb22cc33",
                "promptVersion": "conversation-concise@aa11bb22cc33",
                "kept": 4,
                "edited": 3,
                "discarded": 3,
                "total": 10,
                "keptRate": 0.4,
                "editedRate": 0.3,
                "discardedRate": 0.3,
                "firstRecordedAt": "2026-12-05T10:00:00.000000Z",
                "lastRecordedAt": "2026-12-05T11:55:00.000000Z",
            }
        ]

        with tempfile.TemporaryDirectory() as tmp:
            ab_path = Path(tmp) / "ab-export.json"
            ab_path.write_text(json.dumps(export), encoding="utf-8")

            full_md = report([ab_path])
            self.assertIn("pause-combined-strict", full_md)
            self.assertIn("Base total s", full_md)
            self.assertIn("1.45", full_md)
            self.assertIn("Act %", full_md)
            self.assertIn("Dismiss %", full_md)
            self.assertIn("weakProse", full_md)
            self.assertIn("continuity", full_md)
            self.assertIn("Kept %", full_md)
            self.assertIn("Edited %", full_md)
            self.assertIn("Discarded %", full_md)

            pause_only = report([ab_path], task="pause-agents")
            self.assertIn("pause-combined-strict", pause_only)
            self.assertIn("weakProse", pause_only)
            self.assertNotIn("conversation-concise", pause_only)
            self.assertNotIn("continuity-focused", pause_only)

            review_only = report([ab_path], task="review")
            self.assertIn("continuity-focused", review_only)
            self.assertNotIn("weakProse", review_only)
            self.assertNotIn("conversation-concise", review_only)

            conv_only = report([ab_path], task="conversation")
            self.assertIn("conversation-concise", conv_only)
            self.assertIn("Kept %", conv_only)
            self.assertNotIn("weakProse", conv_only)


if __name__ == "__main__":
    unittest.main()
