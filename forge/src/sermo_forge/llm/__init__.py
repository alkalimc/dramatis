"""One interface over the external LLM protocols for the forge.

    from sermo_forge import llm
    reply = llm.complete(llm.Endpoint("messages", base_url, model, key), llm.Request(...))

Each protocol is an adapter behind `complete` (`wire_openai`, `wire_messages`); callers
never see a wire format.
"""

from .core import backoff, complete, models, render
from .types import (
    END_TURN,
    MAX_TOKENS,
    PROTOCOLS,
    REFUSAL,
    TOOL_USE,
    Endpoint,
    LlmError,
    Message,
    Request,
    Response,
    Usage,
    parse_json,
)

__all__ = [
    "END_TURN", "MAX_TOKENS", "PROTOCOLS", "REFUSAL", "TOOL_USE", "Endpoint", "LlmError",
    "Message", "Request", "Response", "Usage", "backoff", "complete",
    "models", "parse_json", "render",
]
