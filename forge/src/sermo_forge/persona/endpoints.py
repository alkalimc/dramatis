"""`$SERMO_HOME/endpoints.toml`, read the same way the engine reads it.

The engine's serde types are the contract; these dataclasses mirror them field for field
(unknown keys rejected, duplicate profiles rejected, roles must name a defined profile).
The forge needs only `roles.persona` and the profile it names.

The file holds no secret. A profile's key lives only in the system keychain, service
`sermo`, account `profile.<name>`, and is never read from the environment or a file.
"""

from __future__ import annotations

import math
import os
import re
import shlex
import string
import tomllib
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any

from ..llm import PROTOCOLS as WIRE_APIS
from ..llm import Endpoint, LlmError
from ..llm.types import INTERFACES, parse_api_url
from .endpoint_lock import read_guard

KEYCHAIN_SERVICE = "sermo"
LEGACY_SERVICE = "dramatis"
ENV_HOME = "SERMO_HOME"
_ACCOUNT_CASE = str.maketrans(string.ascii_uppercase, string.ascii_lowercase)
BILLINGS = ("token", "request")


class EndpointsError(Exception):
    """The file is missing, malformed, or does not define what `forge persona` needs.
    `hint` says how to fix it."""

    def __init__(self, message: str, hint: str = "") -> None:
        super().__init__(message)
        self.hint = hint


def _profile_name(name: str) -> None:
    # Match Rust's char::is_control and ASCII comparison. A profile may contain spaces.
    if not isinstance(name, str) or not name.strip() or re.search(r"[\x00-\x1f\x7f-\x9f]", name):
        raise EndpointsError("endpoints file: invalid profile name")
    trimmed = name.strip()
    if trimmed.isascii() and trimmed.lower() == "(proxy)":
        raise EndpointsError("endpoints file: reserved profile name")


def keychain_account(profile: str) -> str:
    _profile_name(profile)
    return f"profile.{profile}"


def sermo_home() -> Path:
    override = os.environ.get(ENV_HOME, os.environ.get("DRAMATIS_HOME"))
    if override:
        return Path(override).expanduser()
    current = Path.home() / ".sermo"
    legacy = Path.home() / ".dramatis"
    return legacy if not current.exists() and legacy.is_dir() else current


def default_path() -> Path:
    return sermo_home() / "endpoints.toml"


@dataclass(frozen=True)
class Model:
    id: str
    forced_tool: bool | None = None
    context_window: int | None = None
    cache_min_prefix: int | None = None
    cache_breakpoints: int | None = None
    price_in: float | None = None
    price_in_cached: float | None = None
    price_in_cache_write: float | None = None
    price_out: float | None = None
    #: "token" (default) or "request": a flat fee per call whatever its size.
    billing: str | None = None
    #: False: the endpoint emulates function calling (the engine reads it; forge ignores it).
    native_tools: bool | None = None
    vision: bool | None = None
    max_image_bytes: int | None = None

    def __post_init__(self) -> None:
        if not isinstance(self.id, str):
            raise EndpointsError("endpoints file: expected a model id string")
        for key in ("forced_tool", "native_tools", "vision"):
            value = getattr(self, key)
            if value is not None and not isinstance(value, bool):
                raise EndpointsError(f"endpoints file: `{key}` has the wrong type")
        for key in ("context_window", "cache_min_prefix", "max_image_bytes", "cache_breakpoints"):
            value = getattr(self, key)
            if value is None:
                continue
            if type(value) is not int:
                raise EndpointsError(f"endpoints file: `{key}` has the wrong type")
            bits = 8 if key == "cache_breakpoints" else 32
            if not 0 <= value < 1 << bits:
                raise EndpointsError(f"endpoints file: `{key}` is outside the u{bits} range")
        for key in ("price_in", "price_in_cached", "price_in_cache_write", "price_out"):
            value = getattr(self, key)
            if value is not None and type(value) not in (int, float):
                raise EndpointsError(f"endpoints file: `{key}` has the wrong type")
            if value is not None and (not math.isfinite(value) or value < 0):
                raise EndpointsError(f"endpoints file: invalid price for {key}")
        if self.price_in is not None and (
            self.price_in == 0 or any(
                value is not None and not math.isfinite(value / self.price_in)
                for value in (self.price_in_cached, self.price_in_cache_write, self.price_out)
            )
        ):
            raise EndpointsError("endpoints file: invalid model price or price ratio")
        if self.billing is not None and self.billing not in BILLINGS:
            raise EndpointsError("endpoints file: `billing` must be token or request")


@dataclass(frozen=True)
class Profile:
    name: str
    base_url: str = field(repr=False)
    wire_api: str
    models: tuple[Model, ...] = ()

    def __post_init__(self) -> None:
        _profile_name(self.name)
        if not isinstance(self.wire_api, str):
            raise EndpointsError("endpoints file: expected a wire_api name")
        wire = INTERFACES.get(self.wire_api, self.wire_api)
        if wire not in WIRE_APIS:
            raise EndpointsError(f"endpoints file: wire_api must be one of {', '.join(INTERFACES)}")
        object.__setattr__(self, "wire_api", wire)
        if not isinstance(self.base_url, str):
            raise EndpointsError("endpoints file: expected a base_url string")
        try:
            parse_api_url(self.base_url)
        except LlmError:
            raise EndpointsError("endpoints file: invalid base_url") from None
        if not isinstance(self.models, tuple) or not all(isinstance(m, Model) for m in self.models):
            raise EndpointsError("endpoints file: expected model records")
        if len({m.id for m in self.models}) != len(self.models):
            raise EndpointsError("endpoints file: model id is defined twice")

    def bind(self, model: str, key: str = "") -> Endpoint:
        _profile_name(self.name)
        if not isinstance(model, str):
            raise EndpointsError("endpoints file: expected a model id string")
        return Endpoint(self.wire_api, self.base_url, model, key)


@dataclass(frozen=True)
class Role:
    profile: str
    model: str
    #: The endpoint's reasoning parameter; None sends none.
    reasoning: str | None = None

    def __post_init__(self) -> None:
        _profile_name(self.profile)
        if not isinstance(self.model, str):
            raise EndpointsError("endpoints file: expected a model id string")
        if self.reasoning is not None and not isinstance(self.reasoning, str):
            raise EndpointsError("endpoints file: `reasoning` has the wrong type")


@dataclass(frozen=True)
class Roles:
    chat: Role
    host: Role | None = None
    tts: Role | None = None
    persona: Role | None = None


@dataclass(frozen=True)
class Endpoints:
    profiles: tuple[Profile, ...] = ()
    roles: Roles | None = None
    _source: Path | None = field(default=None, repr=False, compare=False, kw_only=True)

    def __post_init__(self) -> None:
        if not isinstance(self.profiles, tuple) or not all(
                isinstance(p, Profile) for p in self.profiles):
            raise EndpointsError("endpoints file: expected profile records")
        seen = {p.name for p in self.profiles}
        if len({name.translate(_ACCOUNT_CASE) for name in seen}) != len(self.profiles):
            raise EndpointsError("endpoints file: a profile is defined twice")
        roles = self.roles
        if roles is None:
            return
        if not isinstance(roles, Roles) or not isinstance(roles.chat, Role):
            raise EndpointsError("[roles] needs a chat role")
        for name in ("chat", "host", "tts", "persona"):
            role = getattr(roles, name)
            if role is not None and (not isinstance(role, Role) or role.profile not in seen):
                raise EndpointsError(f"role `{name}` names a profile which is not defined")

    def profile(self, name: str) -> Profile | None:
        return next((p for p in self.profiles if p.name == name), None)

    def per_request(self, role: Role) -> bool:
        """Whether the model a role names is billed per call. A model the profile does
        not list is billed per token."""
        profile = self.profile(role.profile)
        model = next((m for m in profile.models if m.id == role.model), None) if profile else None
        return model is not None and model.billing == "request"

    @classmethod
    def from_toml(cls, text: str) -> Endpoints:
        try:
            raw = tomllib.loads(text)
        except tomllib.TOMLDecodeError as exc:
            raise EndpointsError(f"endpoints file: invalid TOML at line {exc.lineno}") from None
        _only(raw, {"profile", "roles"}, "the file")
        profiles = tuple(_profile(p) for p in _array(raw, "profile"))
        roles = None
        if "roles" in raw:
            r = raw["roles"]
            _only(r, {"chat", "host", "tts", "persona"}, "[roles]")
            if "chat" not in r:
                raise EndpointsError("[roles] has no `chat` role")
            roles = Roles(chat=_role(r["chat"], "chat"),
                          host=_role(r["host"], "host") if "host" in r else None,
                          tts=_role(r["tts"], "tts") if "tts" in r else None,
                          persona=_role(r["persona"], "persona") if "persona" in r else None)
        return cls(profiles=profiles, roles=roles)

    @classmethod
    def load(cls, path: Path | None = None) -> Endpoints:
        path = (path or default_path()).absolute()
        if not path.exists():
            raise EndpointsError(
                f"no endpoints file at {path}",
                "copy the maintainer's endpoints.toml there, or pass --endpoints PATH")
        try:
            text = path.read_text(encoding="utf-8")
        except (OSError, UnicodeError):
            raise EndpointsError(f"could not read endpoints file at {path}") from None
        return replace(cls.from_toml(text), _source=path)


def _only(table: Any, allowed: set[str], where: str) -> None:
    if not isinstance(table, dict):
        raise EndpointsError(f"endpoints file: {where} must be a table")
    if not table.keys() <= allowed:
        # A key in the file must never be silently accepted and ignored (an `api_key`
        # line, most of all).
        raise EndpointsError(f"endpoints file: unknown key in {where}")


def _required(table: dict, key: str, where: str) -> Any:
    if key not in table:
        raise EndpointsError(f"endpoints file: {where} needs `{key}`")
    return table[key]


def _array(table: dict, key: str) -> list:
    value = table.get(key, [])
    if not isinstance(value, list):
        raise EndpointsError(f"endpoints file: `{key}` must be an array")
    return value


def _profile(raw: Any) -> Profile:
    _only(raw, {"name", "base_url", "wire_api", "model"}, "[[profile]]")
    models = []
    for model in _array(raw, "model"):
        _only(model, set(Model.__dataclass_fields__), "[[profile.model]]")
        _required(model, "id", "[[profile.model]]")
        models.append(Model(**model))
    return Profile(name=_required(raw, "name", "[[profile]]"),
                   base_url=_required(raw, "base_url", "[[profile]]"),
                   wire_api=_required(raw, "wire_api", "[[profile]]"),
                   models=tuple(models))


def _role(raw: Any, name: str) -> Role:
    where = f"role `{name}`"
    _only(raw, {"profile", "model", "reasoning"}, where)
    return Role(profile=_required(raw, "profile", where), model=_required(raw, "model", where),
                reasoning=raw.get("reasoning"))


@dataclass(frozen=True)
class Target:
    """Everything one call needs: where, which model, how hard to think, and the key."""

    role: Role
    endpoint: Endpoint


KeyLookup = Callable[[str, str], str | None]


def _keyring_lookup(service: str, account: str) -> str | None:
    import keyring

    return keyring.get_password(service, account)


def _selection(endpoints: Endpoints) -> tuple[Profile, Role]:
    role = endpoints.roles.persona if endpoints.roles else None
    if role is None:
        raise EndpointsError(
            "the endpoints file defines no `persona` role",
            'add under [roles]: persona = { profile = "<name>", model = "<id>", '
            'reasoning = "high" }')
    profile = endpoints.profile(role.profile)
    if profile is None:
        raise EndpointsError("role `persona` names a profile which is not defined")
    return profile, role


def _target(profile: Profile, role: Role, lookup: KeyLookup | None) -> Target:
    account = keychain_account(profile.name)
    fix = f"security add-generic-password -s {KEYCHAIN_SERVICE} -a {shlex.quote(account)} -w"
    try:
        read = _keyring_lookup if lookup is None else lookup
        key = read(KEYCHAIN_SERVICE, account) or read(LEGACY_SERVICE, account)
    except Exception:  # Never echo a backend exception carrying credential data.
        raise EndpointsError(f"could not read the keychain entry {KEYCHAIN_SERVICE}/{account}",
                             f"store the key with: {fix}") from None
    if not key:
        raise EndpointsError(f"no key in the keychain for {KEYCHAIN_SERVICE}/{account}",
                             f"store it with: {fix}")
    return Target(role=role, endpoint=profile.bind(role.model, key))


def persona_target(endpoints: Endpoints, lookup: KeyLookup | None = None) -> Target:
    """Bind the selected server to its credential only while the selection is current."""
    source = endpoints._source
    if source is None:
        return _target(*_selection(endpoints), lookup)

    try:
        with read_guard(source):
            selected = _selection(endpoints)

            def verify() -> None:
                if _selection(Endpoints.load(source)) != selected:
                    raise EndpointsError("persona endpoint changed", "reload the endpoints file")

            verify()
            target = _target(*selected, lookup)
            # Also reject edits by tools that do not participate in the engine lock.
            verify()
            return target
    except OSError:
        raise EndpointsError("endpoints file is busy or changed", "retry the operation") from None
