"""Offline unit tests for writer_proxy.core and proxy/config.yaml (ADR 0016).

Runs using Python's standard library alone (3.9+), without installing
proxy/.venv/ or importing litellm.
"""

from __future__ import annotations

import datetime as dt
import json
import sys
import tempfile
import unittest
from pathlib import Path

PROXY_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(PROXY_DIR))

from writer_proxy.core import (  # noqa: E402
    ALLOWED_LEDGER_FIELDS,
    BudgetExceededError,
    BudgetSettings,
    CallAccountingTracker,
    LedgerEntry,
    MissingRunIdError,
    ModelPricing,
    ProxyConfigError,
    SpendLedger,
    count_request_prompt_chars,
    estimate_aborted_stream_usage,
    estimate_cost_usd,
    estimate_tokens_from_chars,
    extract_request_max_tokens,
    extract_run_id,
    find_canary_leaks,
    format_utc,
    is_blocked_route,
    load_and_validate_config,
    load_pricing_map,
    require_run_id,
)


class ConfigValidationTest(unittest.TestCase):
    def test_committed_config_is_valid_json_subset_yaml(self):
        config_path = PROXY_DIR / "config.yaml"
        data = load_and_validate_config(config_path)
        pricing = load_pricing_map(data)
        self.assertGreaterEqual(len(pricing), 4)
        for alias, entry in pricing.items():
            self.assertGreater(entry.input_cost_per_token, 0.0, alias)
            self.assertGreater(entry.output_cost_per_token, 0.0, alias)
            self.assertTrue(entry.deployment, alias)

    def test_config_matches_infra_deployments_manifest(self):
        config_data = load_and_validate_config(PROXY_DIR / "config.yaml")
        deployments = json.loads((PROXY_DIR / "infra" / "deployments.json").read_text(encoding="utf-8"))
        by_name = {d["name"]: d for d in deployments}
        self.assertEqual(len(by_name), len(deployments))
        configured = set()
        for entry in config_data["model_list"]:
            info = entry["model_info"]
            dep_name = info["deployment"]
            self.assertIn(dep_name, by_name, f"{dep_name} missing from proxy/infra/deployments.json")
            dep = by_name[dep_name]
            self.assertEqual(dep["modelName"], dep_name)
            self.assertEqual(dep["format"], info["provider"])
            self.assertEqual(dep["version"], info["model_version"])
            self.assertEqual(dep["sku"], info["sku"])
            configured.add(dep_name)
        self.assertEqual(configured, set(by_name))

    def test_rejects_hardcoded_api_base_or_api_key(self):
        base = load_and_validate_config(PROXY_DIR / "config.yaml")
        with tempfile.TemporaryDirectory() as tmp:
            bad_base = json.loads(json.dumps(base))
            bad_base["model_list"][0]["litellm_params"]["api_base"] = "https://secret.services.ai.azure.com/openai/v1"
            p1 = Path(tmp) / "bad_base.yaml"
            p1.write_text(json.dumps(bad_base), encoding="utf-8")
            with self.assertRaisesRegex(ProxyConfigError, "os.environ/"):
                load_and_validate_config(p1)

            bad_key = json.loads(json.dumps(base))
            bad_key["model_list"][0]["litellm_params"]["api_key"] = "sk-nope"
            p2 = Path(tmp) / "bad_key.yaml"
            p2.write_text(json.dumps(bad_key), encoding="utf-8")
            with self.assertRaisesRegex(ProxyConfigError, "api_key"):
                load_and_validate_config(p2)

    def test_rejects_non_json_yaml(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "yaml_only.yaml"
            p.write_text("model_list:\n  - model_name: x\n", encoding="utf-8")
            with self.assertRaisesRegex(ProxyConfigError, "JSON-subset YAML"):
                load_and_validate_config(p)

    def test_rejects_message_logging_or_db_enabled(self):
        base = load_and_validate_config(PROXY_DIR / "config.yaml")
        with tempfile.TemporaryDirectory() as tmp:
            bad_log = json.loads(json.dumps(base))
            bad_log["litellm_settings"]["turn_off_message_logging"] = False
            p1 = Path(tmp) / "bad_log.yaml"
            p1.write_text(json.dumps(bad_log), encoding="utf-8")
            with self.assertRaisesRegex(ProxyConfigError, "turn_off_message_logging"):
                load_and_validate_config(p1)

            bad_db = json.loads(json.dumps(base))
            bad_db["general_settings"]["store_model_in_db"] = True
            p2 = Path(tmp) / "bad_db.yaml"
            p2.write_text(json.dumps(bad_db), encoding="utf-8")
            with self.assertRaisesRegex(ProxyConfigError, "store_model_in_db"):
                load_and_validate_config(p2)


class RunIdAndRouteHardeningTest(unittest.TestCase):
    def test_run_id_header_extraction_is_case_insensitive_and_required(self):
        self.assertEqual(extract_run_id({"X-Writer-Run-Id": "eval-2026-12-04-a"}), "eval-2026-12-04-a")
        self.assertEqual(require_run_id({"x-writer-run-id": "run_1:case/2"}), "run_1:case/2")
        self.assertIsNone(extract_run_id({}))
        with self.assertRaises(MissingRunIdError) as ctx:
            require_run_id({"Authorization": "Bearer sk-test"})
        self.assertEqual(ctx.exception.status_code, 400)
        self.assertEqual(ctx.exception.to_payload()["error"]["code"], "missing_run_id")

    def test_rejects_whitespace_or_control_chars_in_run_id(self):
        with self.assertRaises(MissingRunIdError):
            require_run_id({"X-Writer-Run-Id": "   "})
        with self.assertRaises(MissingRunIdError):
            require_run_id({"X-Writer-Run-Id": "bad\nheader"})

    def test_blocked_routes_cover_ui_mcp_and_unused_model_surfaces(self):
        for blocked in (
            "/ui",
            "/ui/login",
            "/_next/static/chunk.js",
            "/litellm-asset-prefix/app.js",
            "/mcp",
            "/mcp/tools",
            "/mcp/proxy",
            "/server-a/mcp",
            "/toolset/t1/mcp",
            "/mcp-rest/test/connection",
            "/mcp-rest/test/tools/list",
            "/v1/mcp/tools",
            "/v1beta/models/foundry-gpt-5.5:generateContent",
            "/v1/responses/compact",
            "/v1/realtime",
            "/openai/v1/realtime",
            "/realtime",
            "/v1/audio/speech",
            "/v1/images/generations",
            "/v1/moderations",
            "/v1/rerank",
        ):
            self.assertTrue(is_blocked_route(blocked), blocked)
        for allowed in (
            "/health/liveliness",
            "/v1/models",
            "/v1/chat/completions",
            "/v1/responses",
        ):
            self.assertFalse(is_blocked_route(allowed), allowed)


class CallAccountingAndAbortedStreamTest(unittest.TestCase):
    def test_retry_error_does_not_block_subsequent_billed_success(self):
        tracker = CallAccountingTracker()
        # Attempt 1 fails (e.g., Azure 429 or 500) -> 0 cost recorded.
        self.assertEqual(tracker.plan_record("call-1", "error", 0.0), 0.0)
        # Attempt 2 also fails -> duplicate 0-cost error skipped.
        self.assertIsNone(tracker.plan_record("call-1", "error", 0.0))
        # Attempt 3 succeeds with $2.20 spend -> MUST be recorded in full.
        self.assertAlmostEqual(tracker.plan_record("call-1", "ok", 2.20), 2.20)
        # Duplicate success callback -> skipped.
        self.assertIsNone(tracker.plan_record("call-1", "ok", 2.20))

    def test_pre_call_guard_rejection_skips_failure_logging(self):
        tracker = CallAccountingTracker()
        tracker.mark_rejected("call-400")
        self.assertIsNone(tracker.plan_record("call-400", "error", 0.0))

    def test_aborted_stream_reconciles_upward_without_double_counting(self):
        tracker = CallAccountingTracker()
        # Client aborts and records conservative estimate $0.132.
        self.assertAlmostEqual(tracker.plan_record("call-abort-1", "aborted", 0.132), 0.132)
        # Duplicate aborted call -> skipped.
        self.assertIsNone(tracker.plan_record("call-abort-1", "aborted", 0.132))
        # Later partial-chunk disconnect billing ($0.002) is lower -> skipped (keeps upper bound).
        self.assertIsNone(tracker.plan_record("call-abort-1", "ok", 0.002))

        # If a later accurate event exceeds the aborted estimate, record only the positive delta.
        self.assertAlmostEqual(tracker.plan_record("call-abort-2", "aborted", 0.10), 0.10)
        self.assertAlmostEqual(tracker.plan_record("call-abort-2", "ok", 0.18), 0.08)
        self.assertIsNone(tracker.plan_record("call-abort-2", "ok", 0.18))

    def test_aborted_stream_estimate_uses_request_max_tokens_upper_bound(self):
        pricing = {"foundry-gpt-5.5": ModelPricing(0.0000055, 0.000033, "gpt-5.5")}
        self.assertEqual(extract_request_max_tokens({"max_completion_tokens": 2000}), 2000)
        self.assertEqual(extract_request_max_tokens({"max_tokens": 1500}), 1500)
        self.assertEqual(extract_request_max_tokens({"max_output_tokens": 800}), 800)
        self.assertIsNone(extract_request_max_tokens({}))

        # Early disconnect with 0 visible chars (reasoning model thinking) charges max_completion_tokens.
        p_tok, c_tok, cost = estimate_aborted_stream_usage(
            pricing_by_alias=pricing,
            model_alias="foundry-gpt-5.5",
            prompt_chars=400,
            output_chars=0,
            request_max_tokens=2000,
            default_aborted_max_tokens=4096,
        )
        self.assertEqual(p_tok, 100)
        self.assertEqual(c_tok, 2000)
        self.assertAlmostEqual(cost, 100 * 0.0000055 + 2000 * 0.000033)

        # Without a request token limit, falls back to default_aborted_max_tokens ceiling.
        _, c_tok_default, cost_default = estimate_aborted_stream_usage(
            pricing_by_alias=pricing,
            model_alias="foundry-gpt-5.5",
            prompt_chars=400,
            output_chars=12,
            request_max_tokens=None,
            default_aborted_max_tokens=4096,
        )
        self.assertEqual(c_tok_default, 4096)
        self.assertAlmostEqual(cost_default, 100 * 0.0000055 + 4096 * 0.000033)

        # When final usage arrived before disconnect, uses exact usage and stream cost.
        p_exact, c_exact, cost_exact = estimate_aborted_stream_usage(
            pricing_by_alias=pricing,
            model_alias="foundry-gpt-5.5",
            prompt_chars=400,
            output_chars=12,
            request_max_tokens=2000,
            prompt_tokens=90,
            completion_tokens=150,
            stream_cost=0.005445,
        )
        self.assertEqual((p_exact, c_exact), (90, 150))
        self.assertAlmostEqual(cost_exact, 0.005445)


class SpendLedgerTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.ledger_path = Path(self._tmp.name) / "usage.jsonl"

    def tearDown(self):
        self._tmp.cleanup()

    def _entry(self, ts: dt.datetime, run_id: str, cost_usd: float, status: str = "ok") -> LedgerEntry:
        return LedgerEntry(
            timestamp=format_utc(ts),
            model_alias="foundry-gpt-5.4-nano",
            deployment="gpt-5.4-nano",
            call_type="acompletion",
            run_id=run_id,
            status=status,
            prompt_tokens=100,
            completion_tokens=50,
            cost_usd=cost_usd,
            latency_ms=420,
        )

    def test_per_run_and_rolling_period_caps_persist_across_restarts(self):
        now = dt.datetime(2026, 12, 4, 18, 0, 0, tzinfo=dt.timezone.utc)
        settings = BudgetSettings(
            ledger_path=self.ledger_path,
            max_run_usd=1.00,
            max_period_usd=2.50,
            period_days=30,
        )
        ledger = SpendLedger(settings)

        # Older entry outside the 30-day rolling window does not count toward period spend.
        ledger.record(self._entry(now - dt.timedelta(days=45), "old-run", 99.0))
        ledger.record(self._entry(now - dt.timedelta(days=2), "run-a", 1.10))
        ledger.check_budget("run-b", now=now)

        # run-a reached its per-run cap -> 429 scope="run".
        with self.assertRaises(BudgetExceededError) as run_exc:
            ledger.check_budget("run-a", now=now)
        self.assertEqual(run_exc.exception.status_code, 429)
        self.assertEqual(run_exc.exception.scope, "run")

        # Add spend on run-b and run-c to cross period cap, then reload from disk to simulate restart.
        ledger.record(self._entry(now - dt.timedelta(days=1), "run-b", 0.90))
        ledger.record(self._entry(now, "run-c", 0.60, status="aborted"))

        restarted = SpendLedger(settings)
        self.assertAlmostEqual(restarted.run_spend("run-a"), 1.10)
        self.assertAlmostEqual(restarted.period_spend(now=now), 2.60)
        with self.assertRaises(BudgetExceededError) as period_exc:
            restarted.check_budget("fresh-run-after-restart", now=now)
        self.assertEqual(period_exc.exception.status_code, 429)
        self.assertEqual(period_exc.exception.scope, "period")
        payload = period_exc.exception.to_payload()["error"]
        self.assertEqual(payload["code"], "budget_exceeded")
        self.assertAlmostEqual(payload["spend_usd"], 2.60)
        self.assertAlmostEqual(payload["limit_usd"], 2.50)

    def test_ledger_contains_only_allowlisted_metadata_and_no_canary(self):
        canary = "WRITER-CANARY-9F8A7B-SECRET-PROSE"
        prompt_chars = count_request_prompt_chars({
            "messages": [{"role": "user", "content": f"Draft sentence with {canary}"}],
        })
        self.assertGreater(prompt_chars, len(canary))
        prompt_tokens = estimate_tokens_from_chars(prompt_chars)
        pricing = {"foundry-gpt-5.4-nano": ModelPricing(0.00000022, 0.000001375, "gpt-5.4-nano")}
        cost = estimate_cost_usd(pricing, "foundry-gpt-5.4-nano", prompt_tokens, 20)
        self.assertGreater(cost, 0.0)

        ledger = SpendLedger(BudgetSettings(ledger_path=self.ledger_path))
        record = ledger.record(
            LedgerEntry(
                timestamp="2026-12-04T18:00:00Z",
                model_alias="foundry-gpt-5.4-nano",
                deployment="gpt-5.4-nano",
                call_type="acompletion",
                run_id="canary-run",
                status="aborted",
                prompt_tokens=prompt_tokens,
                completion_tokens=20,
                cost_usd=cost,
                latency_ms=150,
            )
        )
        self.assertEqual(set(record.keys()), ALLOWED_LEDGER_FIELDS)
        raw_ledger = self.ledger_path.read_text(encoding="utf-8")
        self.assertEqual(find_canary_leaks(canary, {"usage.jsonl": raw_ledger}), [])
        self.assertEqual(find_canary_leaks(canary, {"leaked": f"msg={canary}"}), ["leaked"])


if __name__ == "__main__":
    unittest.main()
