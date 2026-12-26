"""Sermo Forge builds local corpora for Sermo.

The forge turns a collaborative wiki into the artifacts the runtime consumes:

    wiki --sync--> *.archive + *.rawcache --build--> *.folio, evals/, samples/, reports/

`sync` (harvest.py) is the only part that makes requests; `build` (normalize.py,
corpus.py, evals.py, report/) is offline and deterministic.

Everything domain-specific lives in a *pack* (`packs/<domain>/`). The code under
`sermo_forge/` never names a game, a character, or a wiki template: it owns
mechanism, the pack owns rules. `pack.py` is the whole of that contract.
"""

from pathlib import Path

__version__ = "1.2.0"

# Wheels contain one ordinary package. In a checkout, add the pinned compiler
# only to this package's search path. Relative imports then resolve the local
# host and version, independently of any installed origo_compiler.
_package = Path(__file__).resolve().parent
if not (_package / "cli.py").is_file():
    _shared = _package.parents[1] / "compiler" / "origo_compiler"
    if _package.parent.name != "src" or not (_shared / "cli.py").is_file():
        raise ImportError(
            "Missing Forge compiler source. From the Sermo repository run "
            "'git submodule update --init -- forge/compiler'."
        )
    __path__.append(str(_shared))
