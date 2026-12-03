import json
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

from writer_evals.cases import Case, Document
from writer_evals.runtimes import (GenerationFailed, OllamaRuntime, RuntimeUnavailable,
                                   ServiceRuntime, ollama_url_from_env, service_url_from_env)


class FakeOllama(BaseHTTPRequestHandler):
    chunks = []
    tags = []

    def log_message(self, *args):
        pass

    def _send(self, body, status=200):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body if isinstance(body, bytes) else json.dumps(body).encode())

    def do_GET(self):
        if self.path == "/api/tags":
            self._send({"models": self.tags})
        elif self.path == "/api/version":
            self._send({"version": "0.0.1"})
        else:
            self._send({"error": "not found"}, 404)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        self.server.requests.append((self.path, json.loads(self.rfile.read(length) or b"{}")))
        if self.path == "/api/chat":
            self._send(b"".join(json.dumps(c).encode() + b"\n" for c in self.chunks))
        elif self.path == "/api/show":
            self._send({"details": {"family": "gemma", "parameter_size": "31B", "quantization_level": "Q8_0"},
                        "model_info": {"gemma.context_length": 131072}, "license": "Apache  License\n2.0"})
        else:
            self._send({"error": "not found"}, 404)


class OllamaRuntimeTest(unittest.TestCase):
    def setUp(self):
        self.server = HTTPServer(("127.0.0.1", 0), FakeOllama)
        self.server.requests = []
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.runtime = OllamaRuntime(f"http://127.0.0.1:{self.server.server_port}")

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def test_chat_folds_stream_into_text_and_timings(self):
        FakeOllama.chunks = [
            {"message": {"thinking": "hmm"}, "done": False},
            {"message": {"content": "Hello "}, "done": False},
            {"message": {"content": "writer."}, "done": True, "done_reason": "stop",
             "prompt_eval_count": 200, "prompt_eval_duration": 500_000_000,
             "eval_count": 40, "eval_duration": 2_000_000_000, "load_duration": 0},
        ]
        gen = self.runtime.chat("m", [{"role": "user", "content": "hi"}], {"num_ctx": 8192},
                                think=False, fmt={"type": "object"})
        self.assertEqual(gen.text, "Hello writer.")
        self.assertEqual(gen.thinking, "hmm")
        self.assertEqual(gen.tokens_per_s, 20.0)
        self.assertEqual(gen.prompt_tokens_per_s, 400.0)
        self.assertLessEqual(gen.first_token_s, gen.ttft_s)
        path, body = self.server.requests[-1]
        self.assertEqual((path, body["think"], body["format"], body["options"]["num_ctx"]),
                         ("/api/chat", False, {"type": "object"}, 8192))

    def test_error_chunk_raises_generation_failed(self):
        FakeOllama.chunks = [{"error": "model ran out of memory"}]
        with self.assertRaisesRegex(GenerationFailed, "out of memory"):
            self.runtime.chat("m", [])

    def test_info_names_a_model_that_is_not_pulled(self):
        FakeOllama.tags = [{"name": "other:1b", "digest": "abc"}]
        with self.assertRaisesRegex(RuntimeUnavailable, "ollama pull gemma4:31b"):
            self.runtime.info("gemma4:31b")

    def test_info_reads_quantization_context_and_license(self):
        FakeOllama.tags = [{"name": "gemma4:31b", "digest": "abc123"}]
        info = self.runtime.info("gemma4:31b")
        self.assertEqual((info.digest, info.quantization, info.context_length, info.license_head),
                         ("abc123", "Q8_0", 131072, "Apache License 2.0"))

    def test_unreachable_server_is_unavailable(self):
        runtime = OllamaRuntime("http://127.0.0.1:9", timeout_s=2)
        with self.assertRaisesRegex(RuntimeUnavailable, "not reachable"):
            runtime.version()


class OllamaUrlTest(unittest.TestCase):
    def test_reads_ollama_host_convention(self):
        cases = {
            "": "http://127.0.0.1:11434",
            "0.0.0.0": "http://127.0.0.1:11434",
            "host.docker.internal:11434": "http://host.docker.internal:11434",
            "https://example.test/": "https://example.test:11434",
        }
        for value, expected in cases.items():
            self.assertEqual(ollama_url_from_env({"OLLAMA_HOST": value}), expected, value)


if __name__ == "__main__":
    unittest.main()


class BatteryReadingTest(unittest.TestCase):
    # ioreg's AppleSmartBattery on battery: the charger supplies nothing, so
    # SystemPowerIn reads zero while SystemLoad still counts the machine's draw.
    IOREG = ('      "AppleRawCurrentCapacity" = 5980\n      "Voltage" = 12650\n'
             '      "PowerTelemetryData" = {"SystemLoad"=58312,"SystemPowerIn"=0,"BatteryPower"=58300}\n')

    def test_power_counts_load_on_battery_and_charge_reads_mah(self):
        from writer_evals import monitor
        from writer_evals.report import battery_used_wh

        self.assertEqual(monitor.power_watts(self.IOREG), 58.312)
        self.assertEqual(monitor.battery_charge(self.IOREG), {"mAh": 5980, "mV": 12650})
        used = battery_used_wh({"chargeStart": {"mAh": 6000, "mV": 12700}, "chargeEnd": {"mAh": 5000, "mV": 12300}})
        self.assertAlmostEqual(used, 12.5)

    def test_sampler_integrates_energy_trapezoidally(self):
        from writer_evals import monitor

        samples = iter([
            {"t": 0.0, "watts": 40.0, "memoryUsed": None, "runner": None},
            {"t": 10.0, "watts": 60.0, "memoryUsed": None, "runner": None},
        ])
        sampler = monitor.Sampler(interval_s=60.0, reader=lambda: next(samples))
        with sampler:
            pass
        summary = sampler.summary()
        self.assertEqual(summary["energyJoules"], 500.0)
        self.assertAlmostEqual(summary["energyWh"], 500.0 / 3600, places=4)


class FakeService(BaseHTTPRequestHandler):
    ready = True
    model = "gemma4:31b-mlx"
    prompt_version = "conversation-override@deadbeef1234"
    prompt_digest = "deadbeef1234" + "0" * 52
    sse_events = []

    def log_message(self, *args):
        pass

    def _send_json(self, body, status=200):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        if body is not None:
            self.wfile.write(json.dumps(body).encode("utf-8"))

    def do_GET(self):
        self.server.requests.append(("GET", self.path, None))
        if self.path == "/api/v1/health":
            self._send_json({"status": "ok"})
        elif self.path == "/api/v1/pair-writer":
            self._send_json({
                "ready": self.ready,
                "provider": "ollama",
                "model": self.model,
                "issue": None if self.ready else "modelMissing",
                "detail": None if self.ready else "Model not installed",
            })
        elif self.path.startswith("/api/v1/findings/") and self.path.endswith("/audit"):
            self._send_json({
                "whatItRead": {
                    "model": self.model,
                    "promptVersion": "pause-combined-focused@abcd12345678",
                },
                "promptDigest": "abcd12345678" + "0" * 52,
                "metrics": {
                    "firstTokenMs": 900,
                    "totalMs": 2400,
                    "loadMs": 0,
                    "promptEvalMs": 600,
                    "evalMs": 1500,
                    "promptTokens": 350,
                    "outputTokens": 75,
                },
            })
        elif self.path.endswith("/audit"):
            self._send_json({
                "threadId": "t1",
                "items": [{
                    "turnId": "u1",
                    "sequence": 1,
                    "audit": {
                        "whatItRead": {
                            "model": self.model,
                            "promptVersion": self.prompt_version,
                        },
                        "promptDigest": self.prompt_digest,
                        "metrics": {
                            "firstTokenMs": 1200,
                            "totalMs": 2800,
                            "loadMs": 100,
                            "promptEvalMs": 800,
                            "evalMs": 1600,
                            "promptTokens": 400,
                            "outputTokens": 64,
                        },
                    },
                }],
            })
        else:
            self._send_json({"code": "notFound"}, 404)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        body = json.loads(self.rfile.read(length) or b"{}")
        self.server.requests.append(("POST", self.path, body))
        if self.path == "/api/v1/threads":
            self._send_json({"id": body["threadId"]}, 201)
        elif self.path.endswith("/turns") or self.path.endswith("/reviews"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for name, payload in self.sse_events:
                chunk = f"event: {name}\ndata: {json.dumps(payload)}\n\n".encode("utf-8")
                self.wfile.write(chunk)
        else:
            self._send_json({"code": "notFound"}, 404)

    def do_DELETE(self):
        self.server.requests.append(("DELETE", self.path, None))
        self._send_json(None, 204)


class ServiceRuntimeTest(unittest.TestCase):
    def setUp(self):
        FakeService.ready = True
        FakeService.model = "gemma4:31b-mlx"
        FakeService.prompt_version = "conversation-override@deadbeef1234"
        FakeService.prompt_digest = "deadbeef1234" + "0" * 52
        FakeService.sse_events = [
            ("started", {"turnId": "u1", "sequence": 1, "continuedAgainstCurrentDraft": False, "sources": []}),
            ("delta", {"text": "Tighten "}),
            ("delta", {"text": "the opening."}),
            ("done", {"turn": {"status": "completed", "assistantReply": "Tighten the opening."}, "unread": True}),
        ]
        self.server = HTTPServer(("127.0.0.1", 0), FakeService)
        self.server.requests = []
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.runtime = ServiceRuntime(f"http://127.0.0.1:{self.server.server_port}")

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def test_service_url_from_env(self):
        self.assertEqual(service_url_from_env({}), "http://127.0.0.1:8888")
        self.assertEqual(service_url_from_env({"WRITER_SERVICE_URL": "127.0.0.1:8899/"}), "http://127.0.0.1:8899")

    def test_chat_case_streams_sse_reads_audit_metrics_and_deletes_thread(self):
        self.assertEqual(self.runtime.version(), "v1")
        info = self.runtime.info("gemma4:31b-mlx")
        self.assertEqual((info.name, info.runner), ("gemma4:31b-mlx", "ollama"))

        case = Case(
            id="conv-test", task="conversation", split="tune", length="scene",
            documents=[Document("d1", "Lock", "The brass gauge ticked."), Document("d2", "Notes", "Tide at nine.")],
            request="improve", selection="The brass gauge ticked.",
        )
        gen = self.runtime.chat_case(case)
        self.assertEqual(gen.text, "Tighten the opening.")
        self.assertEqual(gen.model, "gemma4:31b-mlx")
        self.assertEqual(gen.prompt_version, "conversation-override@deadbeef1234")
        self.assertEqual(gen.prompt_digest, "deadbeef1234" + "0" * 52)
        self.assertEqual(gen.prompt_tokens, 400)
        self.assertEqual(gen.output_tokens, 64)
        self.assertAlmostEqual(gen.output_s, 1.6)
        self.assertAlmostEqual(gen.tokens_per_s, 40.0)
        self.assertIsNotNone(gen.ttft_s)

        methods_paths = [(m, p) for m, p, _ in self.server.requests]
        self.assertTrue(any(m == "POST" and p == "/api/v1/threads" for m, p in methods_paths))
        turn_req = next(b for m, p, b in self.server.requests if m == "POST" and p.endswith("/turns"))
        self.assertEqual(turn_req["selection"], {"text": "The brass gauge ticked."})
        self.assertEqual(len(turn_req["contextDocuments"]), 1)
        self.assertTrue(any(m == "GET" and p.endswith("/audit") for m, p in methods_paths))
        self.assertTrue(any(m == "DELETE" and p.startswith("/api/v1/threads/") for m, p in methods_paths))

    def test_runner_records_service_audit_prompt_and_model_instead_of_eval_prompt(self):
        import tempfile
        from pathlib import Path
        from writer_evals.prompts import Template
        from writer_evals.runner import Config, Environment, run_config

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = Environment(
                runtime=self.runtime,
                templates={
                    "conversation-grounded": Template("conversation-grounded", "sys", "usr", "evaldigest12"),
                    "review": Template("review", "sys", "usr", "revdigest123"),
                },
                cases_digest="casesdigest1",
                results_dir=root / "results",
                raw_dir=root / "raw",
                repo_root=root,
                log=lambda _msg: None,
            )
            config = Config(
                name="service-gemma4-31b-mlx",
                runtime="service",
                model="gemma4:31b-mlx",
                hypothesis="service test",
                tasks={
                    "conversation": {"prompt": "conversation-grounded", "think": "lowest", "options": {"num_predict": 2000}},
                    "review": {"prompt": "review", "think": "lowest", "options": {"num_predict": 4000}},
                },
            )
            case = Case(
                id="conv-test", task="conversation", split="tune", length="scene",
                documents=[Document("d1", "Lock", "The brass gauge ticked.")],
                request="improve",
            )
            summary_path = run_config(env, config, [case])
            summary = json.loads(summary_path.read_text(encoding="utf-8"))
            self.assertEqual(summary["config"]["conversation"]["prompt"], "conversation-override")
            self.assertEqual(summary["config"]["conversation"]["promptDigest"], "deadbeef1234")
            item = summary["items"][0]
            self.assertEqual(item["prompt"], "conversation-override")
            self.assertEqual(item["promptDigest"], "deadbeef1234")
            self.assertEqual(item["model"], "gemma4:31b-mlx")
            self.assertIsNone(item["numCtx"])
            self.assertIsNone(item["think"])

    def test_review_case_streams_findings_reads_audit_and_deletes_findings(self):
        FakeService.sse_events = [
            ("finding", {
                "finding": {
                    "id": "99999999-9999-4999-8999-999999999999",
                    "agent": "weakProse",
                    "note": "Tighten the cliché.",
                    "passages": [{"quote": "Her blood ran cold beneath the iron lamp."}],
                },
                "anchor": {"quote": "Her blood ran cold beneath the iron lamp."},
            }),
            ("done", {"status": "completed", "findingsCount": 1}),
        ]
        case = Case(
            id="wp-test", task="weak-prose", split="tune", length="scene",
            documents=[Document(
                "wp-doc", "Harbor",
                "Rain rattled the iron latch.\n\nHer blood ran cold beneath the iron lamp.",
            )],
            changed_paragraph="Her blood ran cold beneath the iron lamp.",
        )
        gen = self.runtime.review_case(case)
        parsed = json.loads(gen.text)
        self.assertEqual(len(parsed["findings"]), 1)
        self.assertEqual(parsed["findings"][0]["kind"], "weak-prose")
        self.assertEqual(parsed["findings"][0]["passages"][0]["document"], "wp-doc")
        self.assertEqual(gen.prompt_version, "pause-combined-focused@abcd12345678")
        self.assertEqual(gen.prompt_tokens, 350)
        review_req = next(b for m, p, b in self.server.requests if m == "POST" and p.endswith("/reviews"))
        self.assertEqual(review_req["passages"][0]["index"], 1)
        self.assertEqual(gen.output_tokens, 75)
        methods_paths = [(m, p) for m, p, _ in self.server.requests]
        self.assertTrue(any(m == "POST" and p.endswith("/reviews") for m, p in methods_paths))
        self.assertTrue(any(m == "GET" and p == "/api/v1/findings/99999999-9999-4999-8999-999999999999/audit" for m, p in methods_paths))
        self.assertTrue(any(m == "DELETE" and p == "/api/v1/findings/99999999-9999-4999-8999-999999999999" for m, p in methods_paths))

    def test_sse_error_event_raises_generation_failed_and_cleans_up(self):
        FakeService.sse_events = [
            ("started", {"turnId": "u1", "sequence": 1, "continuedAgainstCurrentDraft": False, "sources": []}),
            ("error", {"code": "upstreamFailed", "detail": "Ollama failed."}),
        ]
        case = Case(
            id="conv-err", task="conversation", split="tune", length="scene",
            documents=[Document("d1", "Lock", "The brass gauge ticked.")],
            request="explore",
        )
        with self.assertRaisesRegex(GenerationFailed, "Ollama failed"):
            self.runtime.chat_case(case)
        self.assertTrue(any(m == "DELETE" for m, _, _ in self.server.requests))

    def test_unready_or_wrong_model_raises_runtime_unavailable(self):
        FakeService.ready = False
        with self.assertRaisesRegex(RuntimeUnavailable, "Model not installed"):
            self.runtime.info("gemma4:31b-mlx")
        FakeService.ready = True
        with self.assertRaisesRegex(RuntimeUnavailable, "serves model 'gemma4:31b-mlx'"):
            self.runtime.info("other:7b")

