"""`complete` and `models`: the two calls every caller makes, whatever the protocol."""

from __future__ import annotations

import time
from collections.abc import Callable
from typing import Any

import httpx

from . import wire_messages, wire_openai
from .types import PROTOCOLS, Endpoint, LlmError, Request, Response, Usage


def render(endpoint: Endpoint, request: Request) -> tuple[str, dict[str, Any]]:
    """Preview a call using the same adapter that sends it."""
    protocol = endpoint.protocol
    if protocol not in PROTOCOLS:
        raise ValueError(f"unknown protocol {protocol!r}")
    if protocol == "messages":
        return "messages", wire_messages.kwargs(endpoint.model, request)
    return wire_openai.body(protocol, endpoint.model, request)


def usage_of(protocol: str, raw: Any) -> Usage:
    """Normalised usage of a raw reply body."""
    if protocol == "messages":
        return wire_messages.usage_of(raw)
    return wire_openai.usage_of(raw, protocol)


def backoff(attempt: int) -> float:
    """Seconds to wait after the `attempt`-th failure: 2, 4, 8 ... capped at 60."""
    return float(min(60, 2 * 2 ** (attempt - 1)))


def complete(endpoint: Endpoint, request: Request, *,
             transport: httpx.BaseTransport | None = None, retries: int = 3,
             wait: Callable[[int], float] | None = None,
             sleep: Callable[[float], None] = time.sleep) -> Response:
    """One call, up to `retries` attempts. Rate limits, server errors and network failures
    are retried with backoff; any other failure is final. The attempts made are in
    `Response.attempts` (or `LlmError.attempts`)."""
    attempts = max(1, retries)
    last: LlmError | None = None
    for attempt in range(1, attempts + 1):
        try:
            response = _once(endpoint, request, transport)
        except LlmError as exc:
            exc.attempts = attempt
            if not exc.retryable:
                raise
            last = exc
            if attempt < attempts:
                sleep((wait or backoff)(attempt))
            continue
        response.attempts = attempt
        return response
    assert last is not None
    raise LlmError(f"gave up after {attempts} attempt(s): {last}", status=last.status,
                   raw=last.raw, retryable=True, attempts=attempts,
                   reason=str(last), retry_after=last.retry_after) from last


def _once(endpoint: Endpoint, request: Request,
          transport: httpx.BaseTransport | None) -> Response:
    path, body = render(endpoint, request)
    if endpoint.protocol == "messages":
        return wire_messages.once(endpoint.base_url, endpoint.key, body, transport)
    try:
        status, raw, wait = wire_openai.send_full(
            "POST", endpoint.base_url, path, endpoint.key, transport, json=body)
    except httpx.TransportError as exc:
        raise LlmError(f"transport: {exc}", retryable=True) from exc
    _check(status, raw, wait)
    if not isinstance(raw, dict):
        raise LlmError("response body is not a JSON object", raw=raw, retryable=True)
    return wire_openai.decode(raw, endpoint.protocol)


def _check(status: int, raw: Any, retry_after: float | None = None) -> None:
    error = wire_openai._get(raw, "error")
    if 200 <= status < 300 and error is None:
        return
    message = (wire_openai._get(error, "message") or wire_openai._get(raw, "message")
               or (error if isinstance(error, str) else ""))
    raise LlmError(f"HTTP {status}: {message}", status=status, raw=raw,
                   retryable=status in wire_openai.RETRY_STATUS, retry_after=retry_after)


def models(endpoint: Endpoint, *, transport: httpx.BaseTransport | None = None) -> list[str]:
    """Model ids from `GET {base_url}/models`. A failure carries the endpoint's own text."""
    if endpoint.protocol not in PROTOCOLS:
        raise ValueError(f"unknown protocol {endpoint.protocol!r}")
    headers: dict[str, str] = {}
    key = endpoint.key
    if endpoint.protocol == "messages":
        headers = wire_messages.headers(key)
        key = ""
    cursor_name = "after_id" if endpoint.protocol == "messages" else "after"
    cursor = None
    seen: set[str] = set()
    ids: list[str] = []
    for _ in range(100):
        try:
            status, raw, wait = wire_openai.send_full(
                "GET", endpoint.base_url, "models", key, transport, headers=headers, cursor=cursor)
        except httpx.TransportError as exc:
            raise LlmError(f"transport: {exc}", retryable=True) from exc
        _check(status, raw, wait)
        data = wire_openai._get(raw, "data")
        more = raw.get("has_more", False) if isinstance(raw, dict) else False
        if not isinstance(data, list) or not isinstance(more, bool):
            raise LlmError("invalid model list", raw=raw)
        for item in data:
            model = wire_openai._get(item, "id")
            if not isinstance(model, str) or not model.strip():
                raise LlmError("invalid model id", raw=raw)
            ids.append(model)
        if not more:
            return ids
        last = raw.get("last_id")
        if not isinstance(last, str) or not last.strip() or last in seen:
            raise LlmError("missing or repeated model list cursor", raw=raw)
        seen.add(last)
        cursor = (cursor_name, last)
    raise LlmError("model list exceeds 100 pages")
