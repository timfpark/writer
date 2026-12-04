"""Thin LiteLLM Proxy CustomLogger adapter and startup hardening hook (ADR 0016).

Imported only when LiteLLM Proxy runs on the host inside proxy/.venv/. All
budget, ledger, validation, and route-hardening logic lives in
writer_proxy.core so tools/check validates it offline with Python's standard
library alone.
"""

from __future__ import annotations

import asyncio
import datetime as dt
import os
import threading
import time
from pathlib import Path
from typing import Any, AsyncGenerator, Dict, Mapping, Optional, Set

from fastapi import HTTPException
from fastapi.responses import JSONResponse
from litellm.integrations.custom_logger import CustomLogger

from .core import (
    BLOCKED_LAZY_FEATURES,
    BudgetExceededError,
    BudgetSettings,
    LedgerEntry,
    MissingRunIdError,
    ModelPricing,
    count_request_prompt_chars,
    estimate_cost_usd,
    estimate_tokens_from_chars,
    extract_run_id,
    format_utc,
    is_blocked_route,
    load_and_validate_config,
    load_pricing_map,
    require_run_id,
    utc_now,
)

MODEL_CALL_TYPES = frozenset({
    "completion",
    "acompletion",
    "text_completion",
    "atext_completion",
    "responses",
    "aresponses",
    "anthropic_messages",
    "aanthropic_messages",
    "embedding",
    "aembedding",
})


def _default_config_path() -> Path:
    env_path = os.getenv("WRITER_PROXY_CONFIG", "").strip()
    if env_path:
        return Path(env_path).expanduser()
    return Path(__file__).resolve().parent.parent / "config.yaml"


def _extract_headers_from_data(data: Mapping[str, Any]) -> Dict[str, Any]:
    headers: Dict[str, Any] = {}
    proxy_req = data.get("proxy_server_request")
    if isinstance(proxy_req, Mapping):
        raw = proxy_req.get("headers")
        if isinstance(raw, Mapping):
            headers.update(raw)
    metadata = data.get("metadata")
    if isinstance(metadata, Mapping):
        raw = metadata.get("headers")
        if isinstance(raw, Mapping):
            headers.update(raw)
    extra_headers = data.get("extra_headers")
    if isinstance(extra_headers, Mapping):
        headers.update(extra_headers)
    return headers


def _extract_headers_from_kwargs(kwargs: Mapping[str, Any]) -> Dict[str, Any]:
    headers: Dict[str, Any] = {}
    litellm_params = kwargs.get("litellm_params")
    if isinstance(litellm_params, Mapping):
        headers.update(_extract_headers_from_data(litellm_params))
        metadata = litellm_params.get("metadata")
        if isinstance(metadata, Mapping):
            raw = metadata.get("headers")
            if isinstance(raw, Mapping):
                headers.update(raw)
    headers.update(_extract_headers_from_data(kwargs))
    return headers


def _extract_model_alias(kwargs: Mapping[str, Any]) -> str:
    litellm_params = kwargs.get("litellm_params")
    if isinstance(litellm_params, Mapping):
        metadata = litellm_params.get("metadata")
        if isinstance(metadata, Mapping):
            group = metadata.get("model_group")
            if isinstance(group, str) and group:
                return group
    model = kwargs.get("model")
    if isinstance(model, str) and model:
        return model
    return "unknown"


def _extract_usage(response_obj: Any, kwargs: Mapping[str, Any]) -> tuple[int, int]:
    usage = getattr(response_obj, "usage", None)
    if usage is None and isinstance(response_obj, Mapping):
        usage = response_obj.get("usage")
    if usage is None:
        slp = kwargs.get("standard_logging_object")
        if isinstance(slp, Mapping):
            prompt = slp.get("prompt_tokens") or 0
            completion = slp.get("completion_tokens") or 0
            return int(prompt), int(completion)
        return 0, 0
    if isinstance(usage, Mapping):
        prompt = usage.get("prompt_tokens") or usage.get("input_tokens") or 0
        completion = usage.get("completion_tokens") or usage.get("output_tokens") or 0
        return int(prompt), int(completion)
    prompt = getattr(usage, "prompt_tokens", None) or getattr(usage, "input_tokens", None) or 0
    completion = (
        getattr(usage, "completion_tokens", None) or getattr(usage, "output_tokens", None) or 0
    )
    return int(prompt), int(completion)


def _extract_cost_usd(
    kwargs: Mapping[str, Any],
    pricing_by_alias: Mapping[str, ModelPricing],
    model_alias: str,
    prompt_tokens: int,
    completion_tokens: int,
) -> float:
    raw = kwargs.get("response_cost")
    if isinstance(raw, (int, float)) and not isinstance(raw, bool) and raw > 0:
        return round(float(raw), 10)
    slp = kwargs.get("standard_logging_object")
    if isinstance(slp, Mapping):
        slp_cost = slp.get("response_cost")
        if isinstance(slp_cost, (int, float)) and not isinstance(slp_cost, bool) and slp_cost > 0:
            return round(float(slp_cost), 10)
    return estimate_cost_usd(pricing_by_alias, model_alias, prompt_tokens, completion_tokens)


def _latency_ms(start_time: Any, end_time: Any) -> int:
    if isinstance(start_time, dt.datetime) and isinstance(end_time, dt.datetime):
        return max(0, int((end_time - start_time).total_seconds() * 1000))
    if isinstance(start_time, (int, float)) and isinstance(end_time, (int, float)):
        return max(0, int((end_time - start_time) * 1000))
    return 0


def _chunk_text_len(chunk: Any) -> int:
    total = 0
    choices = getattr(chunk, "choices", None)
    if choices is None and isinstance(chunk, Mapping):
        choices = chunk.get("choices")
    if isinstance(choices, list):
        for choice in choices:
            delta = getattr(choice, "delta", None)
            if delta is None and isinstance(choice, Mapping):
                delta = choice.get("delta")
            if delta is None:
                continue
            for field_name in ("content", "reasoning_content"):
                val = (
                    delta.get(field_name)
                    if isinstance(delta, Mapping)
                    else getattr(delta, field_name, None)
                )
                if isinstance(val, str):
                    total += len(val)
    return total


class WriterBudgetGuard(CustomLogger):
    """LiteLLM Proxy callback enforcing X-Writer-Run-Id, USD caps, and no-prose JSONL logging."""

    def __init__(self) -> None:
        super().__init__()
        self._ledger = None
        self._pricing: Dict[str, ModelPricing] = {}
        self._state_lock = threading.Lock()
        self._recorded_call_ids: Set[str] = set()
        self._stream_meta: Dict[str, Dict[str, Any]] = {}

    def _ensure_initialized(self) -> None:
        if self._ledger is not None:
            return
        with self._state_lock:
            if self._ledger is not None:
                return
            from .core import SpendLedger

            settings = BudgetSettings.from_env()
            config_data = load_and_validate_config(_default_config_path())
            self._pricing = load_pricing_map(config_data)
            self._ledger = SpendLedger(settings)

    def _mark_recorded(self, call_id: Optional[str]) -> bool:
        """Return True if this call_id was not yet recorded, and mark it recorded."""
        if not call_id:
            return True
        with self._state_lock:
            if call_id in self._recorded_call_ids:
                return False
            self._recorded_call_ids.add(call_id)
            if len(self._recorded_call_ids) > 10_000:
                self._recorded_call_ids.clear()
                self._recorded_call_ids.add(call_id)
            return True

    async def async_pre_call_hook(
        self,
        user_api_key_dict: Any,
        cache: Any,
        data: dict,
        call_type: Any,
    ) -> Any:
        self._ensure_initialized()
        if str(call_type) not in MODEL_CALL_TYPES:
            return data

        headers = _extract_headers_from_data(data)
        try:
            run_id = require_run_id(headers)
            assert self._ledger is not None
            self._ledger.check_budget(run_id)
        except MissingRunIdError as err:
            raise HTTPException(status_code=err.status_code, detail=err.to_payload()["error"])
        except BudgetExceededError as err:
            raise HTTPException(status_code=err.status_code, detail=err.to_payload()["error"])

        metadata = data.setdefault("metadata", {})
        if isinstance(metadata, dict):
            metadata["writer_run_id"] = run_id
            metadata["writer_prompt_chars"] = count_request_prompt_chars(data)
            metadata["writer_started_monotonic"] = time.monotonic()
        return data

    async def async_post_call_streaming_iterator_hook(
        self,
        user_api_key_dict: Any,
        response: Any,
        request_data: dict,
    ) -> AsyncGenerator[Any, None]:
        self._ensure_initialized()
        metadata = request_data.get("metadata") if isinstance(request_data, Mapping) else {}
        headers = _extract_headers_from_data(request_data)
        run_id = (
            (metadata.get("writer_run_id") if isinstance(metadata, Mapping) else None)
            or extract_run_id(headers)
            or "unknown"
        )
        call_id = str(request_data.get("litellm_call_id") or "")
        model_alias = str(request_data.get("model") or "unknown")
        prompt_chars = (
            int(metadata.get("writer_prompt_chars", 0))
            if isinstance(metadata, Mapping)
            else count_request_prompt_chars(request_data)
        )
        started = (
            float(metadata.get("writer_started_monotonic", time.monotonic()))
            if isinstance(metadata, Mapping)
            else time.monotonic()
        )

        output_chars = 0
        prompt_tokens: Optional[int] = None
        completion_tokens: Optional[int] = None
        stream_cost: Optional[float] = None
        finished_normally = False

        try:
            async for chunk in response:
                output_chars += _chunk_text_len(chunk)
                usage = getattr(chunk, "usage", None)
                if usage is None and isinstance(chunk, Mapping):
                    usage = chunk.get("usage")
                if usage is not None:
                    p_tok, c_tok = _extract_usage({"usage": usage}, {})
                    if p_tok or c_tok:
                        prompt_tokens = p_tok
                        completion_tokens = c_tok
                    raw_cost = (
                        usage.get("cost")
                        if isinstance(usage, Mapping)
                        else getattr(usage, "cost", None)
                    )
                    if isinstance(raw_cost, (int, float)) and not isinstance(raw_cost, bool):
                        stream_cost = float(raw_cost)
                yield chunk
            finished_normally = True
        except (GeneratorExit, asyncio.CancelledError, Exception):
            # Record an aborted ledger line before propagating cancellation or client disconnect.
            self._record_aborted_stream(
                call_id=call_id,
                model_alias=model_alias,
                run_id=run_id,
                prompt_tokens=(
                    prompt_tokens
                    if prompt_tokens is not None
                    else estimate_tokens_from_chars(prompt_chars)
                ),
                completion_tokens=(
                    completion_tokens
                    if completion_tokens is not None
                    else estimate_tokens_from_chars(output_chars)
                ),
                stream_cost=stream_cost,
                latency_ms=max(0, int((time.monotonic() - started) * 1000)),
            )
            raise
        finally:
            if not finished_normally:
                self._record_aborted_stream(
                    call_id=call_id,
                    model_alias=model_alias,
                    run_id=run_id,
                    prompt_tokens=(
                        prompt_tokens
                        if prompt_tokens is not None
                        else estimate_tokens_from_chars(prompt_chars)
                    ),
                    completion_tokens=(
                        completion_tokens
                        if completion_tokens is not None
                        else estimate_tokens_from_chars(output_chars)
                    ),
                    stream_cost=stream_cost,
                    latency_ms=max(0, int((time.monotonic() - started) * 1000)),
                )

    def _record_aborted_stream(
        self,
        call_id: str,
        model_alias: str,
        run_id: str,
        prompt_tokens: int,
        completion_tokens: int,
        stream_cost: Optional[float],
        latency_ms: int,
    ) -> None:
        if not self._mark_recorded(call_id or None):
            return
        assert self._ledger is not None
        pricing = self._pricing.get(model_alias)
        deployment = pricing.deployment if pricing else model_alias
        cost_usd = (
            round(float(stream_cost), 10)
            if stream_cost is not None and stream_cost > 0
            else estimate_cost_usd(self._pricing, model_alias, prompt_tokens, completion_tokens)
        )
        self._ledger.record(
            LedgerEntry(
                timestamp=format_utc(utc_now()),
                model_alias=model_alias,
                deployment=deployment,
                call_type="acompletion",
                run_id=run_id,
                status="aborted",
                prompt_tokens=prompt_tokens,
                completion_tokens=completion_tokens,
                cost_usd=cost_usd,
                latency_ms=latency_ms,
            )
        )

    def _record_event(
        self,
        kwargs: Mapping[str, Any],
        response_obj: Any,
        start_time: Any,
        end_time: Any,
        status: str,
    ) -> None:
        self._ensure_initialized()
        call_id = str(kwargs.get("litellm_call_id") or "")
        if not self._mark_recorded(call_id or None):
            return
        headers = _extract_headers_from_kwargs(kwargs)
        metadata = {}
        litellm_params = kwargs.get("litellm_params")
        if isinstance(litellm_params, Mapping) and isinstance(litellm_params.get("metadata"), Mapping):
            metadata = litellm_params["metadata"]
        run_id = (
            (metadata.get("writer_run_id") if isinstance(metadata, Mapping) else None)
            or extract_run_id(headers)
            or "unknown"
        )
        model_alias = _extract_model_alias(kwargs)
        pricing = self._pricing.get(model_alias)
        deployment = pricing.deployment if pricing else str(kwargs.get("model") or model_alias)
        prompt_tokens, completion_tokens = _extract_usage(response_obj, kwargs)
        cost_usd = _extract_cost_usd(
            kwargs, self._pricing, model_alias, prompt_tokens, completion_tokens
        )
        call_type = str(kwargs.get("call_type") or "completion")
        assert self._ledger is not None
        self._ledger.record(
            LedgerEntry(
                timestamp=format_utc(utc_now()),
                model_alias=model_alias,
                deployment=deployment,
                call_type=call_type,
                run_id=run_id,
                status=status,
                prompt_tokens=prompt_tokens,
                completion_tokens=completion_tokens,
                cost_usd=cost_usd,
                latency_ms=_latency_ms(start_time, end_time),
            )
        )

    async def async_log_success_event(
        self, kwargs: dict, response_obj: Any, start_time: Any, end_time: Any
    ) -> None:
        self._record_event(kwargs, response_obj, start_time, end_time, status="ok")

    async def async_log_failure_event(
        self, kwargs: dict, response_obj: Any, start_time: Any, end_time: Any
    ) -> None:
        self._record_event(kwargs, response_obj, start_time, end_time, status="error")


budget_guard = WriterBudgetGuard()


class _BlockedRouteMiddleware:
    """ASGI middleware rejecting disabled Admin UI and MCP routes with HTTP 404."""

    def __init__(self, app: Any) -> None:
        self.app = app

    async def __call__(self, scope: Dict[str, Any], receive: Any, send: Any) -> None:
        if scope.get("type") == "http":
            path = str(scope.get("path") or "")
            if is_blocked_route(path):
                response = JSONResponse(
                    status_code=404,
                    content={"error": {"code": "route_disabled", "message": "Route disabled by proxy hardening."}},
                )
                await response(scope, receive, send)
                return
        await self.app(scope, receive, send)


def harden_proxy_app() -> None:
    """Worker startup hook (LITELLM_WORKER_STARTUP_HOOKS) disabling Admin UI and MCP routes."""
    import litellm.proxy._lazy_features as lazy_features
    import litellm.proxy.proxy_server as proxy_server

    app = proxy_server.app

    # Remove any eagerly mounted Admin UI or MCP routes from FastAPI's route table.
    app.router.routes[:] = [
        route
        for route in app.router.routes
        if not is_blocked_route(str(getattr(route, "path", "") or ""))
    ]

    # Filter MCP feature entries out of any live LazyFeatureMiddleware instance
    # so /mcp, /mcp-rest, and /v1/mcp never lazy-load on demand.
    layer = getattr(app, "middleware_stack", None)
    visited: Set[int] = set()
    while layer is not None and id(layer) not in visited:
        visited.add(id(layer))
        if isinstance(layer, lazy_features.LazyFeatureMiddleware):
            existing = getattr(layer, "_features", lazy_features.LAZY_FEATURES)
            layer._features = tuple(
                feat for feat in existing if feat.name not in BLOCKED_LAZY_FEATURES
            )
        layer = getattr(layer, "app", None)

    # Wrap the live ASGI middleware stack so any residual /ui, /_next, /mcp,
    # /mcp-rest, or /v1/mcp path is rejected with HTTP 404 before routing.
    if getattr(app, "middleware_stack", None) is not None and not isinstance(
        app.middleware_stack, _BlockedRouteMiddleware
    ):
        app.middleware_stack = _BlockedRouteMiddleware(app.middleware_stack)
