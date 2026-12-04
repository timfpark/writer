"""Standard-library core for Writer's local cloud model proxy (ADR 0016).

Implements JSONL spend-ledger persistence, per-run and rolling per-period USD
cap enforcement, X-Writer-Run-Id validation, route-hardening predicates,
no-prose canary audit helpers, and offline validation of JSON-subset
proxy/config.yaml.

Uses only the Python standard library (3.9+) so tools/check runs its test
suite offline without installing proxy/.venv/ or importing litellm.
"""

from __future__ import annotations

import datetime as dt
import json
import os
import re
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple

try:
    import fcntl
except ImportError:  # pragma: no cover - non-POSIX fallback
    fcntl = None  # type: ignore[assignment]

RUN_ID_HEADER = "x-writer-run-id"
DEFAULT_MAX_RUN_USD = 5.0
DEFAULT_MAX_PERIOD_USD = 700.0
DEFAULT_PERIOD_DAYS = 30

ALLOWED_LEDGER_FIELDS = frozenset({
    "timestamp",
    "model_alias",
    "deployment",
    "call_type",
    "run_id",
    "status",
    "prompt_tokens",
    "completion_tokens",
    "cost_usd",
    "latency_ms",
})

ALLOWED_STATUSES = frozenset({"ok", "error", "aborted"})
ALLOWED_TIERS = frozenset({"inexpensive", "frontier"})
RUN_ID_RE = re.compile(r"^[A-Za-z0-9._:/-]{1,128}$")

# Route prefixes stripped and rejected by proxy hardening (ADR 0016):
# Admin UI assets, Swagger/ReDoc, and MCP endpoints (CVE-2026-42271).
BLOCKED_ROUTE_PREFIXES: Tuple[str, ...] = (
    "/ui",
    "/_next",
    "/litellm-asset-prefix",
    "/mcp",
    "/mcp-rest",
    "/v1/mcp",
)

BLOCKED_LAZY_FEATURES = frozenset({
    "mcp_management",
    "mcp_discoverable",
    "mcp_byok_oauth",
    "mcp_rest",
    "mcp_app",
})

REQUIRED_MODEL_INFO_STRINGS = (
    "writer_tier",
    "provider",
    "deployment",
    "model_version",
    "region",
    "sku",
    "pricing_date",
    "pricing_source",
    "data_terms",
)


class ProxyConfigError(ValueError):
    """Raised when proxy/config.yaml violates ADR 0016 invariants."""


class MissingRunIdError(Exception):
    """Raised when a model-call request omits or supplies an invalid X-Writer-Run-Id."""

    status_code = 400
    code = "missing_run_id"

    def __init__(self, detail: str = "Header X-Writer-Run-Id is required for model calls.") -> None:
        super().__init__(detail)
        self.detail = detail

    def to_payload(self) -> Dict[str, Any]:
        return {
            "error": {
                "code": self.code,
                "message": self.detail,
            }
        }


class BudgetExceededError(Exception):
    """Raised when a run or rolling period spend cap is reached or exceeded."""

    status_code = 429
    code = "budget_exceeded"

    def __init__(self, scope: str, spend_usd: float, limit_usd: float) -> None:
        self.scope = scope
        self.spend_usd = round(float(spend_usd), 8)
        self.limit_usd = round(float(limit_usd), 8)
        self.detail = (
            f"{scope} spending cap reached: spend ${self.spend_usd:.6f} >= "
            f"limit ${self.limit_usd:.6f}"
        )
        super().__init__(self.detail)

    def to_payload(self) -> Dict[str, Any]:
        return {
            "error": {
                "code": self.code,
                "scope": self.scope,
                "spend_usd": self.spend_usd,
                "limit_usd": self.limit_usd,
                "message": self.detail,
            }
        }


@dataclass(frozen=True)
class ModelPricing:
    input_cost_per_token: float
    output_cost_per_token: float
    deployment: str


@dataclass(frozen=True)
class BudgetSettings:
    ledger_path: Path
    max_run_usd: float = DEFAULT_MAX_RUN_USD
    max_period_usd: float = DEFAULT_MAX_PERIOD_USD
    period_days: int = DEFAULT_PERIOD_DAYS

    @classmethod
    def from_env(
        cls,
        env: Optional[Mapping[str, str]] = None,
        default_ledger: Optional[Path] = None,
    ) -> "BudgetSettings":
        source = os.environ if env is None else env
        raw_ledger = source.get("WRITER_PROXY_LEDGER", "").strip()
        if raw_ledger:
            ledger_path = Path(raw_ledger).expanduser()
        elif default_ledger is not None:
            ledger_path = default_ledger
        else:
            repo_root = Path(__file__).resolve().parents[2]
            ledger_path = repo_root / ".local" / "proxy" / "usage.jsonl"

        max_run = _parse_positive_float(
            source.get("WRITER_PROXY_MAX_RUN_USD"),
            DEFAULT_MAX_RUN_USD,
            "WRITER_PROXY_MAX_RUN_USD",
        )
        max_period = _parse_positive_float(
            source.get("WRITER_PROXY_MAX_PERIOD_USD"),
            DEFAULT_MAX_PERIOD_USD,
            "WRITER_PROXY_MAX_PERIOD_USD",
        )
        period_days = _parse_positive_int(
            source.get("WRITER_PROXY_PERIOD_DAYS"),
            DEFAULT_PERIOD_DAYS,
            "WRITER_PROXY_PERIOD_DAYS",
        )
        return cls(
            ledger_path=ledger_path,
            max_run_usd=max_run,
            max_period_usd=max_period,
            period_days=period_days,
        )


def _parse_positive_float(raw: Optional[str], default: float, name: str) -> float:
    if raw is None or not raw.strip():
        return default
    try:
        value = float(raw.strip())
    except ValueError as exc:
        raise ValueError(f"{name} must be a number (got {raw!r})") from exc
    if value <= 0:
        raise ValueError(f"{name} must be > 0 (got {value})")
    return value


def _parse_positive_int(raw: Optional[str], default: int, name: str) -> int:
    if raw is None or not raw.strip():
        return default
    try:
        value = int(raw.strip())
    except ValueError as exc:
        raise ValueError(f"{name} must be an integer (got {raw!r})") from exc
    if value <= 0:
        raise ValueError(f"{name} must be > 0 (got {value})")
    return value


def utc_now() -> dt.datetime:
    return dt.datetime.now(dt.timezone.utc)


def format_utc(value: dt.datetime) -> str:
    if value.tzinfo is None:
        value = value.replace(tzinfo=dt.timezone.utc)
    else:
        value = value.astimezone(dt.timezone.utc)
    return value.replace(microsecond=0).isoformat().replace("+00:00", "Z")


def parse_utc(raw: str) -> dt.datetime:
    text = raw.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    parsed = dt.datetime.fromisoformat(text)
    if parsed.tzinfo is None:
        return parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)


def extract_run_id(headers: Optional[Mapping[str, Any]]) -> Optional[str]:
    """Return a validated X-Writer-Run-Id header value, or None if missing/empty."""
    if not headers:
        return None
    raw_value: Optional[str] = None
    for key, value in headers.items():
        if isinstance(key, str) and key.lower() == RUN_ID_HEADER:
            if isinstance(value, str):
                raw_value = value.strip()
            break
    if not raw_value:
        return None
    if not RUN_ID_RE.match(raw_value):
        raise MissingRunIdError(
            "Header X-Writer-Run-Id must be 1..128 characters matching [A-Za-z0-9._:/-]."
        )
    return raw_value


def require_run_id(headers: Optional[Mapping[str, Any]]) -> str:
    run_id = extract_run_id(headers)
    if not run_id:
        raise MissingRunIdError()
    return run_id


def is_blocked_route(path: str) -> bool:
    """Return True when a request path targets a disabled Admin UI or MCP surface."""
    normalized = "/" + path.lstrip("/")
    for prefix in BLOCKED_ROUTE_PREFIXES:
        if normalized == prefix or normalized.startswith(prefix + "/"):
            return True
    return False


def estimate_tokens_from_chars(char_count: int) -> int:
    """Conservative token estimate from character count alone (never stores text)."""
    if char_count <= 0:
        return 0
    return max(1, (int(char_count) + 3) // 4)


def count_request_prompt_chars(data: Mapping[str, Any]) -> int:
    """Measure approximate prompt length in characters without copying or logging prose."""
    total = 0
    messages = data.get("messages")
    if isinstance(messages, list):
        for msg in messages:
            if not isinstance(msg, Mapping):
                continue
            content = msg.get("content")
            if isinstance(content, str):
                total += len(content)
            elif isinstance(content, list):
                for part in content:
                    if isinstance(part, Mapping) and isinstance(part.get("text"), str):
                        total += len(part["text"])
    raw_input = data.get("input")
    if isinstance(raw_input, str):
        total += len(raw_input)
    elif isinstance(raw_input, list):
        for item in raw_input:
            if isinstance(item, str):
                total += len(item)
            elif isinstance(item, Mapping):
                content = item.get("content")
                if isinstance(content, str):
                    total += len(content)
    return total


def estimate_cost_usd(
    pricing_by_alias: Mapping[str, ModelPricing],
    model_alias: str,
    prompt_tokens: int,
    completion_tokens: int,
) -> float:
    pricing = pricing_by_alias.get(model_alias)
    if pricing is None:
        return 0.0
    cost = (
        max(0, int(prompt_tokens)) * pricing.input_cost_per_token
        + max(0, int(completion_tokens)) * pricing.output_cost_per_token
    )
    return round(cost, 10)


@dataclass(frozen=True)
class LedgerEntry:
    timestamp: str
    model_alias: str
    deployment: str
    call_type: str
    run_id: str
    status: str
    prompt_tokens: int
    completion_tokens: int
    cost_usd: float
    latency_ms: int

    def to_record(self) -> Dict[str, Any]:
        status = self.status if self.status in ALLOWED_STATUSES else "error"
        record = {
            "timestamp": self.timestamp,
            "model_alias": str(self.model_alias),
            "deployment": str(self.deployment),
            "call_type": str(self.call_type),
            "run_id": str(self.run_id),
            "status": status,
            "prompt_tokens": max(0, int(self.prompt_tokens)),
            "completion_tokens": max(0, int(self.completion_tokens)),
            "cost_usd": round(max(0.0, float(self.cost_usd)), 10),
            "latency_ms": max(0, int(self.latency_ms)),
        }
        assert set(record.keys()) == ALLOWED_LEDGER_FIELDS
        return record


class SpendLedger:
    """Append-only JSONL ledger with persistent per-run and rolling-period USD caps."""

    def __init__(self, settings: BudgetSettings) -> None:
        self.settings = settings
        self._lock = threading.Lock()
        self._entries: List[Tuple[dt.datetime, str, float]] = []
        self._run_totals: Dict[str, float] = {}
        self.reload()

    def reload(self) -> None:
        with self._lock:
            self._entries.clear()
            self._run_totals.clear()
            path = self.settings.ledger_path
            if not path.is_file():
                return
            with path.open("r", encoding="utf-8") as handle:
                for raw_line in handle:
                    line = raw_line.strip()
                    if not line:
                        continue
                    try:
                        obj = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if not isinstance(obj, dict):
                        continue
                    ts_raw = obj.get("timestamp")
                    run_id = obj.get("run_id")
                    cost = obj.get("cost_usd")
                    if not isinstance(ts_raw, str) or not isinstance(run_id, str):
                        continue
                    if not isinstance(cost, (int, float)) or isinstance(cost, bool):
                        continue
                    try:
                        ts = parse_utc(ts_raw)
                    except ValueError:
                        continue
                    amount = max(0.0, float(cost))
                    self._entries.append((ts, run_id, amount))
                    self._run_totals[run_id] = self._run_totals.get(run_id, 0.0) + amount

    def run_spend(self, run_id: str) -> float:
        with self._lock:
            return round(self._run_totals.get(run_id, 0.0), 10)

    def period_spend(self, now: Optional[dt.datetime] = None) -> float:
        current = utc_now() if now is None else now
        cutoff = current - dt.timedelta(days=self.settings.period_days)
        with self._lock:
            total = sum(cost for ts, _, cost in self._entries if ts >= cutoff)
            return round(total, 10)

    def check_budget(self, run_id: Optional[str], now: Optional[dt.datetime] = None) -> None:
        if not run_id or not RUN_ID_RE.match(run_id):
            raise MissingRunIdError()
        current = utc_now() if now is None else now
        cutoff = current - dt.timedelta(days=self.settings.period_days)
        with self._lock:
            run_total = self._run_totals.get(run_id, 0.0)
            if run_total >= self.settings.max_run_usd:
                raise BudgetExceededError("run", run_total, self.settings.max_run_usd)
            period_total = sum(cost for ts, _, cost in self._entries if ts >= cutoff)
            if period_total >= self.settings.max_period_usd:
                raise BudgetExceededError("period", period_total, self.settings.max_period_usd)

    def record(self, entry: LedgerEntry) -> Dict[str, Any]:
        payload = entry.to_record()
        ts = parse_utc(payload["timestamp"])
        line = json.dumps(payload, separators=(",", ":"), sort_keys=True) + "\n"
        with self._lock:
            path = self.settings.ledger_path
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as handle:
                if fcntl is not None:
                    fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
                try:
                    handle.write(line)
                    handle.flush()
                finally:
                    if fcntl is not None:
                        fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
            cost = float(payload["cost_usd"])
            run_id = str(payload["run_id"])
            self._entries.append((ts, run_id, cost))
            self._run_totals[run_id] = self._run_totals.get(run_id, 0.0) + cost
        return payload


def load_pricing_map(config_data: Mapping[str, Any]) -> Dict[str, ModelPricing]:
    result: Dict[str, ModelPricing] = {}
    for item in config_data.get("model_list", []):
        if not isinstance(item, Mapping):
            continue
        alias = item.get("model_name")
        info = item.get("model_info")
        if not isinstance(alias, str) or not isinstance(info, Mapping):
            continue
        in_cost = info.get("input_cost_per_token")
        out_cost = info.get("output_cost_per_token")
        deployment = info.get("deployment") or ""
        if isinstance(in_cost, (int, float)) and isinstance(out_cost, (int, float)):
            result[alias] = ModelPricing(
                input_cost_per_token=float(in_cost),
                output_cost_per_token=float(out_cost),
                deployment=str(deployment),
            )
    return result


def load_and_validate_config(path: Path) -> Dict[str, Any]:
    """Parse proxy/config.yaml as strict JSON-subset YAML and enforce ADR 0016 rules."""
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise ProxyConfigError(f"cannot read {path}: {exc}") from exc

    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ProxyConfigError(
            f"{path} must be valid JSON-subset YAML (json.loads failed at line {exc.lineno}: {exc.msg})"
        ) from exc

    if not isinstance(data, dict):
        raise ProxyConfigError(f"{path}: top-level document must be a JSON object")

    model_list = data.get("model_list")
    if not isinstance(model_list, list) or not model_list:
        raise ProxyConfigError(f"{path}: model_list must be a non-empty array")

    seen_aliases = set()
    providers = set()
    tier_counts = {"inexpensive": 0, "frontier": 0}

    for idx, entry in enumerate(model_list):
        if not isinstance(entry, dict):
            raise ProxyConfigError(f"{path}: model_list[{idx}] must be an object")
        alias = entry.get("model_name")
        if not isinstance(alias, str) or not alias.strip():
            raise ProxyConfigError(f"{path}: model_list[{idx}].model_name must be a non-empty string")
        if alias in seen_aliases:
            raise ProxyConfigError(f"{path}: duplicate model_name {alias!r}")
        seen_aliases.add(alias)

        params = entry.get("litellm_params")
        if not isinstance(params, dict):
            raise ProxyConfigError(f"{path}: {alias}: missing litellm_params object")
        model_id = params.get("model")
        if not isinstance(model_id, str) or not (
            model_id.startswith("azure/") or model_id.startswith("azure_ai/")
        ):
            raise ProxyConfigError(
                f"{path}: {alias}: litellm_params.model must start with 'azure/' or 'azure_ai/'"
            )
        api_base = params.get("api_base")
        if not isinstance(api_base, str) or not api_base.startswith("os.environ/"):
            raise ProxyConfigError(
                f"{path}: {alias}: litellm_params.api_base must use os.environ/... (never hardcode endpoints)"
            )
        if "api_key" in params:
            raise ProxyConfigError(
                f"{path}: {alias}: litellm_params must not set api_key (keyless Entra ID only)"
            )

        info = entry.get("model_info")
        if not isinstance(info, dict):
            raise ProxyConfigError(f"{path}: {alias}: missing model_info object")
        for cost_key in ("input_cost_per_token", "output_cost_per_token"):
            val = info.get(cost_key)
            if not isinstance(val, (int, float)) or isinstance(val, bool) or val <= 0:
                raise ProxyConfigError(f"{path}: {alias}: model_info.{cost_key} must be a positive number")
        for str_key in REQUIRED_MODEL_INFO_STRINGS:
            val = info.get(str_key)
            if not isinstance(val, str) or not val.strip():
                raise ProxyConfigError(f"{path}: {alias}: model_info.{str_key} must be a non-empty string")

        try:
            dt.date.fromisoformat(info["pricing_date"])
        except ValueError as exc:
            raise ProxyConfigError(
                f"{path}: {alias}: model_info.pricing_date must be YYYY-MM-DD"
            ) from exc

        tier = info["writer_tier"]
        if tier not in ALLOWED_TIERS:
            raise ProxyConfigError(
                f"{path}: {alias}: model_info.writer_tier must be one of {sorted(ALLOWED_TIERS)}"
            )
        tier_counts[tier] += 1
        providers.add(info["provider"])

    if tier_counts["inexpensive"] < 2 or tier_counts["frontier"] < 2:
        raise ProxyConfigError(
            f"{path}: expected at least 2 inexpensive and 2 frontier models "
            f"(got {tier_counts})"
        )
    if len(providers) < 2:
        raise ProxyConfigError(
            f"{path}: expected models from at least 2 providers (got {sorted(providers)})"
        )

    ls = data.get("litellm_settings")
    if not isinstance(ls, dict):
        raise ProxyConfigError(f"{path}: missing litellm_settings object")
    required_litellm_bools = {
        "enable_azure_ad_token_refresh": True,
        "include_cost_in_streaming_usage": True,
        "turn_off_message_logging": True,
        "set_verbose": False,
    }
    for key, expected in required_litellm_bools.items():
        if ls.get(key) is not expected:
            raise ProxyConfigError(f"{path}: litellm_settings.{key} must be {expected!r}")
    callbacks = ls.get("callbacks")
    if not isinstance(callbacks, list) or "writer_proxy.budget_guard.budget_guard" not in callbacks:
        raise ProxyConfigError(
            f"{path}: litellm_settings.callbacks must include 'writer_proxy.budget_guard.budget_guard'"
        )

    gs = data.get("general_settings")
    if not isinstance(gs, dict):
        raise ProxyConfigError(f"{path}: missing general_settings object")
    if gs.get("master_key") != "os.environ/LITELLM_MASTER_KEY":
        raise ProxyConfigError(
            f"{path}: general_settings.master_key must be 'os.environ/LITELLM_MASTER_KEY'"
        )
    for key in ("store_model_in_db",):
        if gs.get(key) is not False:
            raise ProxyConfigError(f"{path}: general_settings.{key} must be False")
    for key in ("disable_spend_logs", "disable_error_logs"):
        if gs.get(key) is not True:
            raise ProxyConfigError(f"{path}: general_settings.{key} must be True")
    if "database_url" in gs:
        raise ProxyConfigError(f"{path}: general_settings must not configure database_url")

    return data


def find_canary_leaks(canary: str, sources: Mapping[str, str]) -> List[str]:
    """Return names of any log/ledger texts containing the canary string."""
    if not canary:
        return []
    return [name for name, text in sources.items() if canary in text]
