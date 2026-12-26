"""Host settings consumed by the shared compiler."""
from pathlib import Path

COMMAND = "forge"
DESCRIPTION = "Turn a collaborative wiki into a retrieval-grounded character corpus."
LEGACY_PREFIX = "DRAMATIS"
ENV_PACK = "SERMO_PACK"
ENV_HOME = "SERMO_FORGE_HOME"
ARTIFACTS_DIR = "sermo-artifacts"
PACK_NAMESPACE = "sermo_packs"
PROJECT_URL = ""
USER_AGENT = "sermo-forge"
BUILTIN_ROOT = None
WORDING_KEYS = Path(__file__).with_name("wording_keys.txt")


def register(cli):
    from .product_commands import register_commands
    register_commands(cli)
