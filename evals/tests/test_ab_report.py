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


if __name__ == "__main__":
    unittest.main()
