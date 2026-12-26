"""Both hosts can load the same compiler tree without sharing module state."""

from pathlib import Path

from typer.testing import CliRunner

from sermo_forge import cli, config, host, pack

ROOT = Path(__file__).resolve().parents[1]
SHARED = ROOT / "compiler" / "origo_compiler"
PRODUCT = ROOT / "src" / "sermo_forge"


def test_shared_implementation_is_not_shadowed():
    compiler_files = {p.relative_to(SHARED) for p in SHARED.rglob("*.py")}
    product_files = {p.relative_to(PRODUCT) for p in PRODUCT.rglob("*.py")}
    assert compiler_files & product_files == {
        Path("__init__.py"),
        Path("__main__.py"),
        Path("host.py"),
    }
    assert Path(cli.__file__).resolve().parent == SHARED
    assert Path(host.__file__).resolve().parent == PRODUCT


def test_loading_both_hosts_keeps_configuration_and_commands_separate(monkeypatch):
    monkeypatch.syspath_prepend(str(SHARED.parent))
    from origo_compiler import cli as research
    from origo_compiler import config as research_config
    from origo_compiler import pack as research_pack

    assert research.host.ENV_PACK == "ORIGO_PACK"
    assert research_config.ENV_HOME == "ORIGO_COMPILER_HOME"
    assert cli.host.ENV_PACK == "SERMO_PACK"
    assert config.ENV_HOME == "SERMO_FORGE_HOME"
    assert pack.Pack is not research_pack.Pack
    assert cli.app is not research.app
    runner = CliRunner()
    assert runner.invoke(cli.app, ["persona", "--help"]).exit_code == 0
    assert runner.invoke(research.app, ["persona", "--help"]).exit_code == 2
