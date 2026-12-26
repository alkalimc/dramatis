"""Shared fixtures: the toy pack, a fake wiki, and a built toy corpus in a temp directory.

Nothing here touches the network or any real artifact store: every path is under
pytest's `tmp_path`, and the wiki is an in-memory object with the client's interface.
"""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
for entry in (HERE.parent / "src", HERE / "toypack", HERE.parent / "compiler/tests/fixtures"):
    if str(entry) not in sys.path:
        sys.path.insert(0, str(entry))

from toy_wiki import FakeWiki  # noqa: E402
from sermo_forge import corpus, harvest, normalize  # noqa: E402
from sermo_forge.archive import Archive  # noqa: E402
from sermo_forge.config import Paths  # noqa: E402
from sermo_forge.pack import load_pack  # noqa: E402

@pytest.fixture
def pack():
    return load_pack("toy")


@pytest.fixture
def paths(tmp_path):
    return Paths.for_pack("toy", home=tmp_path).ensure()


@pytest.fixture
def wiki():
    return FakeWiki()


def sync(wiki: FakeWiki, pack, paths: Paths, **kw):
    """Plan and apply one sync; returns (plan, result)."""
    with Archive(paths.archive) as archive:
        p = harvest.plan(wiki, archive, pack, **kw)
        return p, harvest.apply(wiki, archive, pack, p)


def build(pack, paths: Paths, folio: Path | None = None):
    """Normalize and pack the folio; returns (normalize report, corpus report)."""
    with Archive(paths.archive) as archive:
        rep = normalize.run(archive, pack)
    with Archive(paths.archive) as archive:
        crep = corpus.run(archive, pack, folio or paths.folio, segmenter="bigram")
    return rep, crep


@pytest.fixture
def built(wiki, pack, paths):
    """A synced and built toy corpus."""
    sync(wiki, pack, paths)
    build(pack, paths)
    return paths
