"""Use the shared synthetic wiki through this host's compiler API."""

from pathlib import Path

from sermo_forge import pack, records

# A direct pack import must work without pytest's search path.
__path__.append(str(Path(__file__).resolve().parents[4] / "compiler/tests/fixtures"))
from .toy_pack import make_pack  # noqa: E402

PACK = make_pack(pack, records)
