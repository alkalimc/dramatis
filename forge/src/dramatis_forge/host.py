"""Host settings consumed by the shared compiler."""
from pathlib import Path

COMMAND = "forge"
DESCRIPTION = "Turn a collaborative wiki into a retrieval-grounded character corpus."
ENV_PACK = "DRAMATIS_PACK"
ENV_HOME = "DRAMATIS_FORGE_HOME"
ARTIFACTS_DIR = "dramatis-artifacts"
PACK_NAMESPACE = "dramatis_packs"
PROJECT_URL = ""
USER_AGENT = "dramatis-forge"
BUILTIN_ROOT = None
WORDING_KEYS = Path(__file__).with_name("wording_keys.txt")


def register(cli):
    from .product_commands import register_commands
    register_commands(cli)
