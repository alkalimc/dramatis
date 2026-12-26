"""The product export contract and host-specific optional metadata."""

import os
import shutil
from dataclasses import replace
from pathlib import Path

from conftest import build
from sermo_forge.folio import Folio
from sermo_forge.pack import Extension


def manifest(path: Path) -> dict:
    with Folio(path, readonly=True) as f:
        return f.manifest()


def test_contract_folio(built, pack):
    """Always checks the shape; with SERMO_CONTRACT_OUT set, also exports the folio
    for the engine's contract tests (`engine/crates/{folio,index}/tests/contract.rs`)."""
    voice = Extension(version=1, defaults={"locale": "en"}, persons={"Alice": {"profile": "keeper"}})
    limits = Extension(version=1, defaults={"v": [1e-5] * 584})
    build(replace(pack, extensions={"voice": voice, "limits": limits},
                  requires_app=">=1.0.0, <2.0.0", save_versions=">=1.0.0, <2.0.0"), built)
    m = manifest(built.folio)
    assert {"format_version", "requires", "segmenter", "stopwords", "chunk_count"} <= set(m)
    out = os.environ.get("SERMO_CONTRACT_OUT")
    if out:
        target = Path(out)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(built.folio, target)
        assert manifest(target)["build_fingerprint"] == m["build_fingerprint"]


def test_absent_optional_parts_are_named(built):
    with Folio(built.folio, readonly=True) as folio:
        absent = folio.absent_optional()
        assert "persons" not in absent and "wording" not in absent
        # The toy writes no personas and no credits.
        assert "personas" in absent and "credits" in absent
