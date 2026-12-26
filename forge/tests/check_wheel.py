"""Build a wheel through the sdist and verify it outside the source checkout."""

import subprocess
import sys
import tempfile
from pathlib import Path
from zipfile import ZipFile

from typer.testing import CliRunner

ROOT = Path(__file__).resolve().parents[1]
HOST = ROOT / "src" / "sermo_forge"
COMPILER = ROOT / "compiler" / "origo_compiler"


def check_wheel(dist: Path) -> None:
    subprocess.run(
        ["uv", "build", "--python", sys.executable, "--out-dir", dist], cwd=ROOT, check=True
    )
    (wheel,) = dist.glob("*.whl")

    with ZipFile(wheel) as archive:
        names = archive.namelist()
        assert len(names) == len(set(names))
        assert not any(name.startswith(("compiler/", "origo_compiler/")) for name in names)
        # Source installs use product-first lookup. Wheels must agree on every module.
        modules = {p.relative_to(base) for base in (HOST, COMPILER) for p in base.rglob("*.py")}
        for relative in modules:
            source = HOST / relative
            if not source.is_file():
                source = COMPILER / relative
            assert archive.read(f"sermo_forge/{relative.as_posix()}") == source.read_bytes()

    installed = dist / "installed"
    subprocess.run(
        [
            "uv",
            "pip",
            "install",
            "--python",
            sys.executable,
            "--target",
            installed,
            "--offline",
            "--no-deps",
            wheel,
        ],
        cwd=dist,
        check=True,
    )
    sys.path.insert(0, str(installed))
    from sermo_forge import cli, host
    from sermo_forge.report.figures import wording_keys

    assert Path(cli.__file__).is_relative_to(installed)
    assert Path(host.__file__).is_relative_to(installed)
    assert host.ENV_PACK == "SERMO_PACK" and wording_keys()
    runner = CliRunner()
    for command in ("build", "persona", "wording", "extensions"):
        result = runner.invoke(cli.app, [command, "--help"])
        assert result.exit_code == 0, result.output


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check_wheel(Path(tmp).resolve())
