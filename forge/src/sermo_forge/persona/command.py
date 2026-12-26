"""The `forge persona` command body, with its dependencies injectable.

`execute` takes the key lookup and the HTTP transport as arguments, so a test can drive a
whole run (material, request, reply, gates, rows, reports) with no keychain and no
network. The CLI passes neither and gets the real ones.
"""

from __future__ import annotations

import sqlite3
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

import httpx

from ..config import Paths
from ..folio import Folio
from ..pack import Pack, pack_dir
from ..report.tokens import load_counter
from . import generator as generator_mod
from . import report as report_mod
from . import stale as stale_mod
from .client import Client, request
from .endpoints import Endpoints, EndpointsError, KeyLookup, persona_target
from .material import HOST, estimate_tokens
from .params import Persona
from .run import Context, Report, ineligible, probe_set, resolve_subject, roster, run
from .store import RawCache
from .store import restamp as store_restamp


class UsageError(Exception):
    def __init__(self, message: str, hint: str = "") -> None:
        super().__init__(message)
        self.hint = hint


@dataclass
class Result:
    report: Report
    written: list[Path]
    #: Set when the run was asked to compare personas with the folio (`stale`).
    stale: stale_mod.Result | None = None


#: Calls in flight at once when the persona model is billed per request.
REQUEST_JOBS = 3

def counter_for(pack: Pack) -> tuple[Callable[[str], int], str]:
    """The pack's reference tokenizer, else the documented estimate."""
    count = load_counter(pack.tokenizer, pack_dir(pack.name)) if pack.tokenizer else None
    if count is not None:
        return count, pack.tokenizer
    return estimate_tokens, "estimate (1 per wide char, 1 per 4 others)"


def execute(
    pack: Pack,
    paths: Paths,
    *,
    probe: bool = False,
    only: list[str] | None = None,
    force: bool = False,
    stale: bool = False,
    regenerate: bool = False,
    endpoints_path: Path | None = None,
    params_path: Path | None = None,
    lookup: KeyLookup | None = None,
    transport: httpx.BaseTransport | None = None,
    counter: Callable[[str], int] | None = None,
    generator: generator_mod.Generator | None = None,
    progress: Callable[[str], None] | None = None,
    jobs: int | None = None,
    adopt: str | None = None,
) -> Result:
    if jobs is not None and jobs < 1:
        raise UsageError("--jobs must be at least 1")
    if regenerate and not stale:
        raise UsageError("--regenerate goes with --stale", "use --force to redo a subject")
    if not paths.folio.exists():
        raise UsageError(f"no folio at {paths.folio}", "run `forge build` first")
    try:
        endpoints = Endpoints.load(endpoints_path)
    except EndpointsError as exc:
        raise UsageError(str(exc), exc.hint) from exc
    role = endpoints.roles.persona if endpoints.roles else None
    if role is None:
        raise UsageError("the endpoints file defines no `persona` role",
                         'add under [roles]: persona = { profile = "<name>", '
                         'model = "<id>", reasoning = "high" }')
    params = Persona.load(params_path if params_path is not None else paths.home / "params.toml")
    per_request = endpoints.per_request(role)
    params = params.billed(per_request)
    if jobs is None:
        # A request-billed proxy pays per call, not per token: overlap a few calls.
        jobs = REQUEST_JOBS if per_request else 1
    gen = generator or generator_mod.load(pack)
    # Use one existing file for identity, material, placeholder and prompt writes.
    # No write transaction is held while selecting a model or waiting for a reply.
    preview = stale and not regenerate
    with Folio(paths.folio, existing=True, readonly=preview) as folio:
        db = folio.db
        try:
            folio.require_pack(pack.name, pack.version)
            raw = folio.get_meta("user_placeholder")
        except (ValueError, sqlite3.Error) as exc:
            raise UsageError(str(exc), "run forge build") from exc
        placeholder = raw if isinstance(raw, str) else ""
        version = gen.version(model=role.model, reasoning=role.reasoning, params=params,
                              placeholder=placeholder)
        if counter is not None:
            count, counter_name = counter, "injected"
        else:
            count, counter_name = counter_for(pack)

        def connect() -> Client:
            # The keychain is read only when a call is actually needed: a run that resumes
            # every subject needs no key.
            try:
                target = persona_target(endpoints, lookup)
            except EndpointsError as exc:
                raise UsageError(str(exc), exc.hint) from exc
            return Client(target, retries=params.retries, transport=transport,
                          rate_limit_wait_s=params.rate_limit_wait_s, on_limit=progress)

        profile = endpoints.profile(role.profile)
        assert profile is not None  # checked when parsing
        root = paths.pack_dir / "persona"
        subjects = _subjects(db, gen, params, probe=probe, only=only)
        found: stale_mod.Result | None = None
        listed: list[Path] = []
        if stale:
            # Comparing needs no key and no call; only regenerating does.
            skip = ineligible(db, params)
            found = stale_mod.check(
                db, RawCache(root / "raw"), version, [s for s in subjects if s not in skip],
                stale_mod.current_material(db, gen, pack.chunking.sep("label")))
            listed = [stale_mod.write(found, root)]
            if not regenerate:
                return Result(report=Report(version=version, counter=counter_name),
                              written=listed, stale=found)
            subjects, force = found.to_regenerate, True
        if adopt:
            moved = _adopt(db, RawCache(root / "raw"), subjects, adopt, version)
            if progress:
                progress(f"adopted {moved} replies of {adopt} as {version}")
        ctx = Context(db=db, gen=gen, params=params, version=version, count=count,
                      sep=pack.chunking.sep("label"), cache=RawCache(root / "raw"),
                      connect=connect, placeholder=placeholder, force=force,
                      progress=progress, jobs=jobs)
        rep = run(ctx, subjects, counter_name)
        written = listed + report_mod.write(rep, root, probe=probe)
        if probe:
            endpoint = profile.bind(role.model)
            for o in rep.outcomes:
                schema = gen.schema(o.subject == HOST)
                written += report_mod.write_probe(
                    o, root / "probe", db=db,
                    render=lambda system, user, schema=schema: request(
                        endpoint, role, system, user, schema))
    return Result(report=rep, written=written, stale=found)


def _adopt(db: sqlite3.Connection, cache: RawCache, subjects: list[str], old: str,
           new: str) -> int:
    """Take replies written under generator version `old` as current, without a call.
    For when a change to the generator is known not to touch them (the host's text moves
    every person's version). The host is never adopted: its own text is what changed."""
    moved = 0
    for subject in subjects:
        if subject == HOST:
            continue
        stored = store_restamp(db, subject, old, new)
        cached = cache.restamp(subject, old, new)
        moved += bool(stored or cached)
    return moved


def _subjects(db: sqlite3.Connection, gen: generator_mod.Generator, params: Persona, *,
              probe: bool, only: list[str] | None) -> list[str]:
    if only:
        skip = ineligible(db, params)
        picked = []
        for name in only:
            subject = resolve_subject(db, name)
            if subject is None:
                raise UsageError(f"no person named {name!r}",
                                 "use a person id, a display name, an alias, or `host`")
            if subject == HOST and not gen.host_system:
                raise UsageError("the pack's generator does not generate the host")
            if subject in skip:
                raise UsageError(f"{subject} gets no persona: {skip[subject]}",
                                 "a persona is written only from a person's own words; "
                                 "set persona.min_own_units in params.toml to change the rule")
            if subject not in picked:
                picked.append(subject)
        return picked
    if probe:
        return probe_set(db, params)
    return roster(db) + ([HOST] if gen.host_system and gen.host is not None else [])
