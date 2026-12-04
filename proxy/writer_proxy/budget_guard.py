"""Thin LiteLLM Proxy CustomLogger adapter and startup hardening hook (ADR 0016).

Imported only when LiteLLM Proxy runs on the host inside proxy/.venv/. All
budget, ledger, validation, and route-hardening logic lives in
writer_proxy.core so tools/check validates it offline with Python's standard
library alone.
"""

from __future__ import annotations

import asyncio
import datetime as dt
import logging
import os
import threading
import time
from collections import OrderedDict
from pathlib import Path
from typing import Any, AsyncGenerator, Dict, Mapping, Optional, Set

from fastapi import HTTPException
from fastapi.responses import JSONResponse
from litellm.integrations.custom_logger import CustomLogger

from .core import (
    BLOCKED_LAZY_FEATURES,
    BudgetExceededError,
    BudgetSettings,
    CallAccountingTracker,
    LedgerEntry,
    MissingRunIdError,
    ModelPricing,
    count_request_prompt_chars,
    estimate_aborted_stream_usage,
    estimate_cost_usd,
    extract_request_max_tokens,
    extract_run_id,
    format_utc,
    is_blocked_route,
    load_and_validate_config,
    load_pricing_map,
    require_run_id,
    utc_now,
)

_LOGGER = logging.getLogger("writer_proxy.budget_guard")
_GUARD_ERROR_CODES = frozenset({MissingRunIdError.code, BudgetExceededError.code})


class _GuardHTTPException(HTTPException):
    """HTTPException raised by WriterBudgetGuard for pre-call 400/429 rejections."""


def _default_config_path() -> Path:
    env_path = os.getenv("WRITER_PROXY_CONFIG", "").strip()
    if env_path:
        return Path(env_path).expanduser()
    return Path(__file__).resolve().parent.parent / "config.yaml"


def _extract_call_id(mapping: Mapping[str, Any]) -> str:
    raw = mapping.get("litellm_call_id")
    if isinstance(raw, str) and raw:
        return raw
    logging_obj = mapping.get("litellm_logging_obj")
    obj_id = getattr(logging_obj, "litellm_call_id", None) if logging_obj is not None else None
    if isinstance(obj_id, str) and obj_id:
        return obj_id
    return ""


def _extract_headers_from_data(data: Mapping[str, Any]) -> Dict[str, Any]:
    headers: Dict[str, Any] = {}
    proxy_req = data.get("proxy_server_request")
    if isinstance(proxy_req, Mapping):
        raw = proxy_req.get("headers")
        if isinstance(raw, Mapping):
            headers.update(raw)
    for meta_key in ("litellm_metadata", "metadata"):
        metadata = data.get(meta_key)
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
    headers.update(_extract_headers_from_data(kwargs))
    return headers


def _extract_model_alias(kwargs: Mapping[str, Any], fallback_alias: Optional[str] = None) -> str:
    litellm_params = kwargs.get("litellm_params")
    if isinstance(litellm_params, Mapping):
        for meta_key in ("litellm_metadata", "metadata"):
            metadata = litellm_params.get(meta_key)
            if isinstance(metadata, Mapping):
                group = metadata.get("model_group")
                if isinstance(group, str) and group:
                    return group
    if fallback_alias:
        return fallback_alias
    model = kwargs.get("model")
    if isinstance(model, str) and model:
        return model
    return "unknown"


def _is_guard_rejection(kwargs: Mapping[str, Any], response_obj: Any) -> bool:
    for candidate in (
        kwargs.get("exception"),
        kwargs.get("original_exception"),
        response_obj,
    ):
        if isinstance(candidate, _GuardHTTPException):
            return True
        if isinstance(candidate, HTTPException) and candidate.status_code in (400, 429):
            detail = getattr(candidate, "detail", None)
            if isinstance(detail, Mapping) and detail.get("code") in _GUARD_ERROR_CODES:
                return True
    return False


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
        self._settings: Optional[BudgetSettings] = None
        self._pricing: Dict[str, ModelPricing] = {}
        self._state_lock = threading.Lock()
        self._tracker = CallAccountingTracker()
        self._call_context: "OrderedDict[str, Dict[str, Any]]" = OrderedDict()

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
            self._settings = settings
            self._ledger = SpendLedger(settings)

    def _remember_call_context(self, call_id: str, context: Dict[str, Any]) -> None:
        if not call_id:
            return
        with self._state_lock:
            if call_id in self._call_context:
                self._call_context.move_to_end(call_id)
            self._call_context[call_id] = context
            while len(self._call_context) > 10_000:
                self._call_context.popitem(last=False)

    def _get_call_context(self, call_id: str) -> Dict[str, Any]:
        if not call_id:
            return {}
        with self._state_lock:
            ctx = self._call_context.get(call_id)
            return dict(ctx) if ctx is not None else {}

    def _write_ledger(self, entry: LedgerEntry) -> None:
        assert self._ledger is not None
        try:
            self._ledger.record(entry)
        except OSError as exc:
            _LOGGER.error(
                "writer_proxy: failed to append spend ledger (%s): %s",
                type(exc).__name__,
                exc,
            )
            raise

    async def async_pre_call_hook(
        self,
        user_api_key_dict: Any,
        cache: Any,
        data: dict,
        call_type: Any,
    ) -> Any:
        self._ensure_initialized()
        call_id = _extract_call_id(data)
        headers = _extract_headers_from_data(data)
        try:
            run_id = require_run_id(headers)
            assert self._ledger is not None
            self._ledger.check_budget(run_id)
        except MissingRunIdError as err:
            self._tracker.mark_rejected(call_id or None)
            raise _GuardHTTPException(status_code=err.status_code, detail=err.to_payload()["error"])
        except BudgetExceededError as err:
            self._tracker.mark_rejected(call_id or None)
            raise _GuardHTTPException(status_code=err.status_code, detail=err.to_payload()["error"])

        # Keep Writer bookkeeping strictly inside the guard keyed by call_id so
        # provider-visible metadata fields on /v1/responses and /v1/messages are
        # never mutated.
        self._remember_call_context(
            call_id,
            {
                "run_id": run_id,
                "prompt_chars": count_request_prompt_chars(data),
                "started_monotonic": time.monotonic(),
                "request_max_tokens": extract_request_max_tokens(data),
                "model_alias": str(data.get("model") or ""),
                "call_type": str(call_type or "acompletion"),
            },
        )
        return data

    async def async_post_call_streaming_iterator_hook(
        self,
        user_api_key_dict: Any,
        response: Any,
        request_data: dict,
    ) -> AsyncGenerator[Any, None]:
        self._ensure_initialized()
        call_id = _extract_call_id(request_data)
        ctx = self._get_call_context(call_id)
        headers = _extract_headers_from_data(request_data)
        run_id = ctx.get("run_id") or extract_run_id(headers) or "unknown"
        model_alias = str(ctx.get("model_alias") or request_data.get("model") or "unknown")
        prompt_chars = int(
            ctx.get("prompt_chars")
            if "prompt_chars" in ctx
            else count_request_prompt_chars(request_data)
        )
        request_max_tokens = (
            ctx.get("request_max_tokens")
            if "request_max_tokens" in ctx
            else extract_request_max_tokens(request_data)
        )
        started = float(ctx.get("started_monotonic", time.monotonic()))
        call_type = str(ctx.get("call_type") or request_data.get("call_type") or "acompletion")

        output_chars = 0
        prompt_tokens: Optional[int] = None
        completion_tokens: Optional[int] = None
        stream_cost: Optional[float] = None
        saw_chunk = False
        finished_normally = False
        handled = False

        try:
            async for chunk in response:
                saw_chunk = True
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
        except (GeneratorExit, asyncio.CancelledError):
            handled = True
            self._record_stream_interruption(
                call_id=call_id,
                model_alias=model_alias,
                call_type=call_type,
                run_id=run_id,
                status="aborted",
                prompt_chars=prompt_chars,
                output_chars=output_chars,
                request_max_tokens=request_max_tokens,
                prompt_tokens=prompt_tokens,
                completion_tokens=completion_tokens,
                stream_cost=stream_cost,
                latency_ms=max(0, int((time.monotonic() - started) * 1000)),
            )
            raise
        except Exception:
            handled = True
            if saw_chunk or prompt_tokens is not None or completion_tokens is not None:
                self._record_stream_interruption(
                    call_id=call_id,
                    model_alias=model_alias,
                    call_type=call_type,
                    run_id=run_id,
                    status="error",
                    prompt_chars=prompt_chars,
                    output_chars=output_chars,
                    request_max_tokens=request_max_tokens,
                    prompt_tokens=prompt_tokens,
                    completion_tokens=completion_tokens,
                    stream_cost=stream_cost,
                    latency_ms=max(0, int((time.monotonic() - started) * 1000)),
                )
            raise
        finally:
            if not finished_normally and not handled:
                # Defensive fallback if an unexpected BaseException terminated iteration.
                self._record_stream_interruption(
                    call_id=call_id,
                    model_alias=model_alias,
                    call_type=call_type,
                    run_id=run_id,
                    status="aborted",
                    prompt_chars=prompt_chars,
                    output_chars=output_chars,
                    request_max_tokens=request_max_tokens,
                    prompt_tokens=prompt_tokens,
                    completion_tokens=completion_tokens,
                    stream_cost=stream_cost,
                    latency_ms=max(0, int((time.monotonic() - started) * 1000)),
                )

    def _record_stream_interruption(
        self,
        call_id: str,
        model_alias: str,
        call_type: str,
        run_id: str,
        status: str,
        prompt_chars: int,
        output_chars: int,
        request_max_tokens: Optional[int],
        prompt_tokens: Optional[int],
        completion_tokens: Optional[int],
        stream_cost: Optional[float],
        latency_ms: int,
    ) -> None:
        assert self._settings is not None
        est_prompt, est_completion, cost_usd = estimate_aborted_stream_usage(
            pricing_by_alias=self._pricing,
            model_alias=model_alias,
            prompt_chars=prompt_chars,
            output_chars=output_chars,
            request_max_tokens=request_max_tokens,
            default_aborted_max_tokens=self._settings.aborted_max_tokens,
            prompt_tokens=prompt_tokens,
            completion_tokens=completion_tokens,
            stream_cost=stream_cost,
        )
        planned_cost = self._tracker.plan_record(call_id or None, status, cost_usd)
        if planned_cost is None:
            return
        pricing = self._pricing.get(model_alias)
        deployment = pricing.deployment if pricing else model_alias
        self._write_ledger(
            LedgerEntry(
                timestamp=format_utc(utc_now()),
                model_alias=model_alias,
                deployment=deployment,
                call_type=call_type,
                run_id=run_id,
                status=status,
                prompt_tokens=est_prompt,
                completion_tokens=est_completion,
                cost_usd=planned_cost,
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
        if status == "error" and _is_guard_rejection(kwargs, response_obj):
            return
        call_id = _extract_call_id(kwargs)
        ctx = self._get_call_context(call_id)
        headers = _extract_headers_from_kwargs(kwargs)
        run_id = ctx.get("run_id") or extract_run_id(headers) or "unknown"
        model_alias = _extract_model_alias(kwargs, fallback_alias=ctx.get("model_alias"))
        pricing = self._pricing.get(model_alias)
        deployment = pricing.deployment if pricing else str(kwargs.get("model") or model_alias)
        prompt_tokens, completion_tokens = _extract_usage(response_obj, kwargs)
        cost_usd = _extract_cost_usd(
            kwargs, self._pricing, model_alias, prompt_tokens, completion_tokens
        )
        planned_cost = self._tracker.plan_record(call_id or None, status, cost_usd)
        if planned_cost is None:
            return
        call_type = str(kwargs.get("call_type") or ctx.get("call_type") or "completion")
        self._write_ledger(
            LedgerEntry(
                timestamp=format_utc(utc_now()),
                model_alias=model_alias,
                deployment=deployment,
                call_type=call_type,
                run_id=run_id,
                status=status,
                prompt_tokens=prompt_tokens,
                completion_tokens=completion_tokens,
                cost_usd=planned_cost,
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
