"""Small public catalogues lowered to ordinary versioned pack extensions."""

from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field
import re

from .pack import Extension, extension_manifest


@dataclass(frozen=True)
class Entry:
    """A stable item such as a location, story event, guest, costume or action."""

    id: str
    kind: str
    name: str
    fields: dict[str, object] = field(default_factory=dict)


def catalog(
    version: int,
    entries: Iterable[Entry],
    *,
    persons: Mapping[str, Iterable[str]] | None = None,
) -> Extension:
    """Validate item references now. Forge checks person IDs against the final roster."""
    items = {}
    for entry in entries:
        for token in (entry.kind, entry.id):
            if not isinstance(token, str) or not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", token):
                raise ValueError(f"invalid catalog token {token!r}")
        if entry.id in items:
            raise ValueError(f"duplicate catalog id {entry.id!r}")
        if not isinstance(entry.name, str) or not entry.name.strip() or not isinstance(entry.fields, dict):
            raise ValueError(f"invalid catalog entry {entry.id!r}")
        items[entry.id] = {"kind": entry.kind, "name": entry.name, "fields": entry.fields}
    links = {}
    for person, ids in (persons or {}).items():
        if isinstance(ids, str) or not isinstance(person, str) or not person.strip():
            raise ValueError("expected a person id and a sequence of item ids")
        refs = list(ids)
        if any(not isinstance(key, str) or key not in items for key in refs):
            raise ValueError(f"unknown catalog reference for {person!r}")
        links[person] = {"items": list(dict.fromkeys(refs))}
    extension = Extension(version, defaults={"items": items}, persons=links)
    extension_manifest({"catalog": extension}, dict.fromkeys(links))
    return extension
