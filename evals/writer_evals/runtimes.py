"""Adapters that run a model and report what the writer would feel.

Each runtime exposes the same small surface so the runner never depends on a
particular server. Ollama is the first; the service's HTTP API and cloud
providers are planned adapters.
"""

from __future__ import annotations

import hashlib
import json
import os
import time
import urllib.error
import urllib.request
import uuid
from dataclasses import dataclass, field
from typing import Any, Callable, Dict, Iterator, List, Optional

from .cases import request_text

NS = 1_000_000_000
DEFAULT_OLLAMA_URL = "http://127.0.0.1:11434"
DEFAULT_SERVICE_URL = "http://127.0.0.1:8888"


class RuntimeUnavailable(Exception):
    """The runtime cannot be reached or does not have the model."""


class GenerationFailed(Exception):
    """The runtime was reached but the generation failed."""


@dataclass
class Generation:
    text: str
    thinking: str = ""
    ttft_s: Optional[float] = None
    first_token_s: Optional[float] = None
    total_s: float = 0.0
    prompt_tokens: Optional[int] = None
    prompt_s: Optional[float] = None
    output_tokens: Optional[int] = None
    output_s: Optional[float] = None
    load_s: Optional[float] = None
    done_reason: str = ""
    model: Optional[str] = None
    prompt_version: Optional[str] = None
    prompt_digest: Optional[str] = None

    @property
    def tokens_per_s(self) -> Optional[float]:
        if self.output_tokens and self.output_s:
            return self.output_tokens / self.output_s
        return None

    @property
    def prompt_tokens_per_s(self) -> Optional[float]:
        if self.prompt_tokens and self.prompt_s:
            return self.prompt_tokens / self.prompt_s
        return None


@dataclass
class ModelInfo:
    name: str
    digest: str = ""
    family: str = ""
    parameter_size: str = ""
    quantization: str = ""
    format: str = ""
    runner: str = ""
    context_length: Optional[int] = None
    license_head: str = ""
    thinking: List[Any] = field(default_factory=list)
    sampling: str = ""


@dataclass
class LoadedModel:
    name: str
    size_bytes: int
    vram_bytes: int
    context_length: Optional[int] = None


def ollama_url_from_env(env: Optional[Dict[str, str]] = None) -> str:
    """Read Ollama's own OLLAMA_HOST convention, which may omit the scheme."""
    value = (env if env is not None else os.environ).get("OLLAMA_HOST", "").strip()
    if not value:
        return DEFAULT_OLLAMA_URL
    if "://" not in value:
        value = "http://" + value
    host = value.split("://", 1)[1]
    if ":" not in host.split("/", 1)[0]:
        value = value.rstrip("/") + ":11434"
    return value.rstrip("/").replace("://0.0.0.0", "://127.0.0.1")


class OllamaRuntime:
    name = "ollama"

    def __init__(self, base_url: str = DEFAULT_OLLAMA_URL, timeout_s: float = 3600.0,
                 clock: Callable[[], float] = time.monotonic):
        self.base_url = base_url.rstrip("/")
        self.timeout_s = timeout_s
        self.clock = clock

    def _request(self, method: str, path: str, body: Optional[dict] = None):
        data = json.dumps(body).encode("utf-8") if body is not None else None
        req = urllib.request.Request(
            self.base_url + path, data=data, method=method,
            headers={"Content-Type": "application/json"},
        )
        try:
            return urllib.request.urlopen(req, timeout=self.timeout_s)
        except urllib.error.HTTPError as err:
            detail = err.read().decode("utf-8", "replace")[:300]
            if err.code == 404:
                raise RuntimeUnavailable(f"ollama at {self.base_url}: {detail}") from None
            raise GenerationFailed(f"ollama {path} returned {err.code}: {detail}") from None
        except (urllib.error.URLError, OSError) as err:
            raise RuntimeUnavailable(f"ollama is not reachable at {self.base_url}: {err}") from None

    def _json(self, method: str, path: str, body: Optional[dict] = None) -> Any:
        with self._request(method, path, body) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def version(self) -> str:
        return str(self._json("GET", "/api/version").get("version", ""))

    def info(self, model: str) -> ModelInfo:
        tags = self._json("GET", "/api/tags").get("models", [])
        digest = next((m.get("digest", "") for m in tags if m.get("name") == model), None)
        if digest is None:
            raise RuntimeUnavailable(f"model '{model}' is not pulled; run: ollama pull {model}")
        shown = self._json("POST", "/api/show", {"model": model})
        details = shown.get("details", {}) or {}
        model_info = shown.get("model_info", {}) or {}
        context = next((v for k, v in model_info.items() if k.endswith(".context_length")), None)
        license_text = shown.get("license", "") or ""
        thinking = (shown.get("thinking") or {}).get("values") or []
        if not thinking and "thinking" in shown.get("capabilities", []):
            thinking = [False, True]
        return ModelInfo(
            name=model,
            digest=digest,
            family=details.get("family", ""),
            parameter_size=details.get("parameter_size", ""),
            quantization=details.get("quantization_level", ""),
            format=details.get("format", ""),
            runner=details.get("runner", ""),
            context_length=context if isinstance(context, int) else None,
            license_head=" ".join(license_text.split())[:160],
            thinking=list(thinking),
            sampling=" ".join((shown.get("parameters") or "").split()),
        )

    def loaded(self) -> List[LoadedModel]:
        models = self._json("GET", "/api/ps").get("models", [])
        return [
            LoadedModel(
                name=m.get("name", ""),
                size_bytes=int(m.get("size", 0)),
                vram_bytes=int(m.get("size_vram", 0)),
                context_length=m.get("context_length"),
            )
            for m in models
        ]

    def unload(self, model: str) -> None:
        self._json("POST", "/api/generate", {"model": model, "keep_alive": 0})
        deadline = self.clock() + 60
        while any(m.name == model for m in self.loaded()) and self.clock() < deadline:
            time.sleep(0.5)

    def unload_all(self) -> None:
        for model in self.loaded():
            self.unload(model.name)

    def load(self, model: str, options: Optional[dict] = None, keep_alive: str = "30m") -> float:
        """Load the model without generating and return the wall-clock seconds taken."""
        start = self.clock()
        body = {"model": model, "keep_alive": keep_alive, "options": options or {}}
        self._json("POST", "/api/generate", body)
        return self.clock() - start

    def chat(self, model: str, messages: List[dict], options: Optional[dict] = None,
             think: Any = None, fmt: Any = None, keep_alive: str = "30m") -> Generation:
        body: Dict[str, Any] = {
            "model": model, "messages": messages, "stream": True,
            "options": options or {}, "keep_alive": keep_alive,
        }
        if think is not None:
            body["think"] = think
        if fmt is not None:
            body["format"] = fmt
        start = self.clock()
        with self._request("POST", "/api/chat", body) as resp:
            return collect_stream(_lines(resp), start, self.clock)


def _lines(resp) -> Iterator[bytes]:
    for line in resp:
        if line.strip():
            yield line


def collect_stream(lines, start: float, clock: Callable[[], float]) -> Generation:
    """Fold Ollama's streamed chat chunks into one Generation with timings."""
    text: List[str] = []
    thinking: List[str] = []
    ttft = first = None
    final: dict = {}
    for raw in lines:
        chunk = json.loads(raw)
        if "error" in chunk:
            raise GenerationFailed(str(chunk["error"])[:300])
        message = chunk.get("message", {}) or {}
        content = message.get("content", "") or ""
        thought = message.get("thinking", "") or ""
        now = clock()
        if (content or thought) and first is None:
            first = now - start
        if content and ttft is None:
            ttft = now - start
        text.append(content)
        thinking.append(thought)
        if chunk.get("done"):
            final = chunk
    if not final:
        raise GenerationFailed("stream ended without a final chunk")
    total = clock() - start

    def seconds(key: str) -> Optional[float]:
        value = final.get(key)
        return value / NS if isinstance(value, (int, float)) else None

    return Generation(
        text="".join(text),
        thinking="".join(thinking),
        ttft_s=ttft,
        first_token_s=first,
        total_s=total,
        prompt_tokens=final.get("prompt_eval_count"),
        prompt_s=seconds("prompt_eval_duration"),
        output_tokens=final.get("eval_count"),
        output_s=seconds("eval_duration"),
        load_s=seconds("load_duration"),
        done_reason=final.get("done_reason", ""),
    )


def service_url_from_env(env: Optional[Dict[str, str]] = None) -> str:
    """Read WRITER_SERVICE_URL, defaulting to http://127.0.0.1:8888."""
    value = (env if env is not None else os.environ).get("WRITER_SERVICE_URL", "").strip()
    if not value:
        return DEFAULT_SERVICE_URL
    if "://" not in value:
        value = "http://" + value
    return value.rstrip("/")


class ServiceRuntime:
    """HTTP/SSE runtime adapter driving Writer's own /api/v1/ conversation endpoints (ADR 0013)."""

    name = "service"

    def __init__(self, base_url: str = DEFAULT_SERVICE_URL, timeout_s: float = 3600.0,
                 clock: Callable[[], float] = time.monotonic):
        self.base_url = base_url.rstrip("/")
        self.timeout_s = timeout_s
        self.clock = clock
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def _request(self, method: str, path: str, body: Optional[dict] = None,
                 accept: str = "application/json"):
        data = json.dumps(body).encode("utf-8") if body is not None else None
        headers = {"Accept": accept}
        if data is not None:
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(
            self.base_url + path, data=data, method=method, headers=headers,
        )
        try:
            return self._opener.open(req, timeout=self.timeout_s)
        except urllib.error.HTTPError as err:
            detail = err.read().decode("utf-8", "replace")[:300]
            if err.code == 503:
                raise RuntimeUnavailable(f"writer service at {self.base_url}: {detail}") from None
            raise GenerationFailed(f"writer service {path} returned {err.code}: {detail}") from None
        except (urllib.error.URLError, OSError) as err:
            raise RuntimeUnavailable(
                f"writer service is not reachable at {self.base_url}: {err}"
            ) from None

    def _json(self, method: str, path: str, body: Optional[dict] = None) -> Any:
        with self._request(method, path, body) as resp:
            raw = resp.read()
            return json.loads(raw.decode("utf-8")) if raw else None

    def version(self) -> str:
        health = self._json("GET", "/api/v1/health") or {}
        if health.get("status") != "ok":
            raise RuntimeUnavailable(f"writer service at {self.base_url} reported unhealthy status")
        return "v1"

    def info(self, model: str) -> ModelInfo:
        status = self._json("GET", "/api/v1/pair-writer") or {}
        if not status.get("ready"):
            detail = status.get("detail") or "pair writer is not ready"
            raise RuntimeUnavailable(f"writer service at {self.base_url}: {detail}")
        active_model = status.get("model") or ""
        if model and model not in ("auto", "service") and active_model and active_model != model:
            raise RuntimeUnavailable(
                f"writer service at {self.base_url} serves model '{active_model}', not '{model}'"
            )
        return ModelInfo(
            name=active_model or model,
            runner=str(status.get("provider") or "service"),
        )

    def loaded(self) -> List[LoadedModel]:
        return []

    def unload(self, model: str) -> None:
        return None

    def unload_all(self) -> None:
        return None

    def load(self, model: str, options: Optional[dict] = None, keep_alive: str = "30m") -> float:
        return 0.0

    def chat_case(self, case: Any) -> Generation:
        """Run one conversation case through /api/v1/threads, /turns SSE, and /audit."""
        if not case.documents:
            raise GenerationFailed(f"case '{case.id}' has no documents")
        primary = case.documents[0]
        doc_id = str(uuid.uuid4())
        thread_id = str(uuid.uuid4())
        turn_id = str(uuid.uuid4())

        self._json("POST", "/api/v1/threads", {
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": primary.title,
            "title": f"Eval {case.id}",
        })
        try:
            body: Dict[str, Any] = {
                "turnId": turn_id,
                "message": request_text(case.request),
                "document": {
                    "title": primary.title,
                    "content": primary.text,
                },
            }
            if case.selection:
                body["selection"] = {"text": case.selection}
            if len(case.documents) > 1:
                body["contextDocuments"] = [
                    {
                        "documentId": str(uuid.uuid4()),
                        "title": extra.title,
                        "content": extra.text,
                    }
                    for extra in case.documents[1:]
                ]

            start = self.clock()
            with self._request(
                "POST", f"/api/v1/threads/{thread_id}/turns", body, accept="text/event-stream"
            ) as resp:
                gen = collect_sse_turn(resp, start, self.clock)

            audit_resp = self._json("GET", f"/api/v1/threads/{thread_id}/audit") or {}
            items = audit_resp.get("items") or []
            if items:
                audit = items[-1].get("audit") or {}
                what_it_read = audit.get("whatItRead") or {}
                if isinstance(what_it_read.get("model"), str) and what_it_read["model"]:
                    gen.model = what_it_read["model"]
                if isinstance(what_it_read.get("promptVersion"), str) and what_it_read["promptVersion"]:
                    gen.prompt_version = what_it_read["promptVersion"]
                if isinstance(audit.get("promptDigest"), str) and audit["promptDigest"]:
                    gen.prompt_digest = audit["promptDigest"]
                metrics = audit.get("metrics") or {}
                if isinstance(metrics.get("promptTokens"), int):
                    gen.prompt_tokens = metrics["promptTokens"]
                if isinstance(metrics.get("outputTokens"), int):
                    gen.output_tokens = metrics["outputTokens"]
                if isinstance(metrics.get("promptEvalMs"), (int, float)):
                    gen.prompt_s = metrics["promptEvalMs"] / 1000.0
                if isinstance(metrics.get("evalMs"), (int, float)):
                    gen.output_s = metrics["evalMs"] / 1000.0
                if isinstance(metrics.get("loadMs"), (int, float)):
                    gen.load_s = metrics["loadMs"] / 1000.0
            return gen
        finally:
            try:
                with self._request("DELETE", f"/api/v1/threads/{thread_id}"):
                    pass
            except Exception:
                pass

    def review_case(self, case: Any) -> Generation:
        """Run one pause-agent case through POST /api/v1/documents/{documentId}/reviews SSE and audit."""
        if not case.documents:
            raise GenerationFailed(f"case '{case.id}' has no documents")
        primary = case.documents[0]
        doc_id = str(uuid.uuid4())
        slug_to_api = {
            "weak-prose": "weakProse",
            "clarity": "clarity",
            "open-questions": "openQuestions",
            "pov-tense": "povAndTense",
            "repetition": "repetition",
        }
        api_to_slug = {v: k for k, v in slug_to_api.items()}
        agent_api = slug_to_api.get(case.task)
        body: Dict[str, Any] = {
            "title": primary.title,
            "content": primary.text,
        }
        if case.changed_paragraph:
            p_hash = hashlib.sha256(case.changed_paragraph.encode("utf-8")).hexdigest()
            body["passages"] = [{
                "passageId": "eval-changed",
                "index": _paragraph_index(primary.text, case.changed_paragraph),
                "blockKind": "paragraph",
                "text": case.changed_paragraph,
                "contentHash": p_hash,
            }]
        if agent_api:
            body["agents"] = [agent_api]

        finding_ids: List[str] = []
        try:
            start = self.clock()
            with self._request(
                "POST", f"/api/v1/documents/{doc_id}/reviews", body, accept="text/event-stream"
            ) as resp:
                gen, finding_ids, wire_findings = collect_sse_review(
                    resp, start, self.clock, primary.id, api_to_slug
                )
            gen.text = json.dumps({"findings": wire_findings})
            if finding_ids:
                audit = self._json("GET", f"/api/v1/findings/{finding_ids[0]}/audit") or {}
                what_it_read = audit.get("whatItRead") or {}
                if isinstance(what_it_read.get("model"), str) and what_it_read["model"]:
                    gen.model = what_it_read["model"]
                if isinstance(what_it_read.get("promptVersion"), str) and what_it_read["promptVersion"]:
                    gen.prompt_version = what_it_read["promptVersion"]
                if isinstance(audit.get("promptDigest"), str) and audit["promptDigest"]:
                    gen.prompt_digest = audit["promptDigest"]
                metrics = audit.get("metrics") or {}
                if isinstance(metrics.get("promptTokens"), int):
                    gen.prompt_tokens = metrics["promptTokens"]
                if isinstance(metrics.get("outputTokens"), int):
                    gen.output_tokens = metrics["outputTokens"]
                if isinstance(metrics.get("promptEvalMs"), (int, float)):
                    gen.prompt_s = metrics["promptEvalMs"] / 1000.0
                if isinstance(metrics.get("evalMs"), (int, float)):
                    gen.output_s = metrics["evalMs"] / 1000.0
                if isinstance(metrics.get("loadMs"), (int, float)):
                    gen.load_s = metrics["loadMs"] / 1000.0
            return gen
        finally:
            for fid in finding_ids:
                try:
                    with self._request("DELETE", f"/api/v1/findings/{fid}"):
                        pass
                except Exception:
                    pass

    def chat(self, model: str, messages: List[dict], options: Optional[dict] = None,
             think: Any = None, fmt: Any = None, keep_alive: str = "30m") -> Generation:
        """Fallback chat surface forwarding the last user message through a scratch thread."""
        prompt = next(
            (m.get("content", "") for m in reversed(messages) if m.get("role") == "user"),
            "",
        )
        doc_id = str(uuid.uuid4())
        thread_id = str(uuid.uuid4())
        turn_id = str(uuid.uuid4())
        self._json("POST", "/api/v1/threads", {
            "threadId": thread_id,
            "documentId": doc_id,
            "documentTitle": "Eval Draft",
            "title": "Eval Chat",
        })
        try:
            start = self.clock()
            with self._request(
                "POST",
                f"/api/v1/threads/{thread_id}/turns",
                {
                    "turnId": turn_id,
                    "message": prompt or "Review this text.",
                    "document": {"title": "Eval Draft", "content": prompt or "Empty."},
                },
                accept="text/event-stream",
            ) as resp:
                return collect_sse_turn(resp, start, self.clock)
        finally:
            try:
                with self._request("DELETE", f"/api/v1/threads/{thread_id}"):
                    pass
            except Exception:
                pass


def _paragraph_index(document_text: str, changed_paragraph: str) -> int:
    """Locate the 0-based blank-line-separated block index of changed_paragraph."""
    blocks = [b.strip() for b in document_text.replace("\r\n", "\n").split("\n\n") if b.strip()]
    needle = changed_paragraph.strip()
    for idx, block in enumerate(blocks):
        if block == needle or needle in block or block in needle:
            return idx
    return 0


def collect_sse_turn(resp, start: float, clock: Callable[[], float]) -> Generation:
    """Fold Writer's `/api/v1/threads/{threadId}/turns` SSE stream into a Generation."""
    text: List[str] = []
    ttft = first = None
    done_payload: Optional[dict] = None
    event_name = ""
    data_lines: List[str] = []

    def dispatch(name: str, raw_data: str) -> None:
        nonlocal ttft, first, done_payload
        if not name and not raw_data:
            return
        payload = json.loads(raw_data) if raw_data else {}
        if name == "delta":
            chunk = payload.get("text", "") or ""
            now = clock()
            if chunk and first is None:
                first = now - start
            if chunk and ttft is None:
                ttft = now - start
            text.append(chunk)
        elif name == "done":
            done_payload = payload
        elif name == "error":
            detail = payload.get("detail") or payload.get("code") or "stream error"
            raise GenerationFailed(str(detail)[:300])

    for raw_line in resp:
        line = raw_line.decode("utf-8", "replace").rstrip("\r\n")
        if line == "":
            dispatch(event_name, "\n".join(data_lines))
            event_name = ""
            data_lines = []
            continue
        if line.startswith(":"):
            continue
        if line.startswith("event:"):
            event_name = line[6:].strip()
        elif line.startswith("data:"):
            data_lines.append(line[5:].lstrip(" "))
    if event_name or data_lines:
        dispatch(event_name, "\n".join(data_lines))

    if done_payload is None:
        raise GenerationFailed("SSE stream ended without a done event")
    total = clock() - start
    turn = done_payload.get("turn") or {}
    final_text = "".join(text) or turn.get("assistantReply", "")
    return Generation(
        text=final_text,
        ttft_s=ttft,
        first_token_s=first,
        total_s=total,
        done_reason=str(turn.get("status") or "completed"),
    )


def collect_sse_review(
    resp,
    start: float,
    clock: Callable[[], float],
    doc_slug: str,
    api_to_slug: Dict[str, str],
) -> Any:
    """Fold Writer's `/api/v1/documents/{documentId}/reviews` SSE stream into a Generation."""
    finding_ids: List[str] = []
    wire_findings: List[dict] = []
    ttft = first = None
    done_payload: Optional[dict] = None
    event_name = ""
    data_lines: List[str] = []

    def dispatch(name: str, raw_data: str) -> None:
        nonlocal ttft, first, done_payload
        if not name and not raw_data:
            return
        payload = json.loads(raw_data) if raw_data else {}
        if name == "finding":
            now = clock()
            if first is None:
                first = now - start
            if ttft is None:
                ttft = now - start
            finding = payload.get("finding") or {}
            anchor = payload.get("anchor") or {}
            fid = finding.get("id")
            if isinstance(fid, str) and fid:
                finding_ids.append(fid)
            agent_api = str(finding.get("agent") or "")
            kind = api_to_slug.get(agent_api, agent_api)
            note = str(finding.get("note") or "")
            passages = []
            for p in finding.get("passages") or []:
                quote = p.get("quote")
                if isinstance(quote, str) and quote:
                    passages.append({"document": doc_slug, "quote": quote})
            if not passages and isinstance(anchor.get("quote"), str) and anchor["quote"]:
                passages.append({"document": doc_slug, "quote": anchor["quote"]})
            wire_findings.append({"kind": kind, "text": note, "passages": passages})
        elif name == "done":
            done_payload = payload
        elif name == "error":
            detail = payload.get("detail") or payload.get("code") or "stream error"
            raise GenerationFailed(str(detail)[:300])

    for raw_line in resp:
        line = raw_line.decode("utf-8", "replace").rstrip("\r\n")
        if line == "":
            dispatch(event_name, "\n".join(data_lines))
            event_name = ""
            data_lines = []
            continue
        if line.startswith(":"):
            continue
        if line.startswith("event:"):
            event_name = line[6:].strip()
        elif line.startswith("data:"):
            data_lines.append(line[5:].lstrip(" "))
    if event_name or data_lines:
        dispatch(event_name, "\n".join(data_lines))

    if done_payload is None:
        raise GenerationFailed("SSE review stream ended without a done event")
    total = clock() - start
    gen = Generation(
        text="",
        ttft_s=ttft,
        first_token_s=first,
        total_s=total,
        done_reason=str(done_payload.get("status") or "completed"),
    )
    return gen, finding_ids, wire_findings


@dataclass
class FakeRuntime:
    """A deterministic runtime for tests: replies come from a function of the request."""

    reply: Callable[[str, List[dict]], str]
    version_value: str = "fake-1"
    calls: List[dict] = field(default_factory=list)
    name: str = "fake"
    _loaded: Dict[str, int] = field(default_factory=dict)

    def version(self) -> str:
        return self.version_value

    def info(self, model: str) -> ModelInfo:
        if model.startswith("missing"):
            raise RuntimeUnavailable(f"model '{model}' is not pulled")
        return ModelInfo(name=model, digest="0" * 64, family="fake", parameter_size="1B",
                         quantization="Q4_K_M", format="gguf", thinking=[False, "low", "high"])

    def loaded(self) -> List[LoadedModel]:
        return [LoadedModel(name, size, size) for name, size in self._loaded.items()]

    def unload(self, model: str) -> None:
        self._loaded.pop(model, None)

    def unload_all(self) -> None:
        self._loaded.clear()

    def load(self, model: str, options: Optional[dict] = None, keep_alive: str = "30m") -> float:
        self._loaded[model] = 1_000_000
        return 0.5

    def chat(self, model: str, messages: List[dict], options: Optional[dict] = None,
             think: Any = None, fmt: Any = None, keep_alive: str = "30m") -> Generation:
        self.calls.append({"model": model, "messages": messages, "options": options,
                           "think": think, "format": fmt})
        self._loaded[model] = 1_000_000
        result = self.reply(model, messages)
        if isinstance(result, Generation):
            return result
        text = result
        words = len(text.split())
        return Generation(text=text, ttft_s=0.1, first_token_s=0.1, total_s=1.0,
                          prompt_tokens=100, prompt_s=0.2, output_tokens=words,
                          output_s=0.5, load_s=0.0, done_reason="stop")
