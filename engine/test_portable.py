"""Run the source-independent crate tests even before submodules are available."""

import json
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

from check_architecture import ENGINE, require, toml

PORTABLE = (
    "api",
    "world",
    "plugin-api",
    "plugin",
    "llm",
    "model",
    "model-service",
    "media",
)


def packages(path):
    return {(p["name"], p["version"], p.get("checksum")) for p in toml(path)["package"]}


def run(engine):
    members = [f"crates/{crate}" for crate in PORTABLE]
    for member in members:
        shutil.copytree(
            ENGINE / member,
            engine / member,
            ignore=shutil.ignore_patterns(".claude", "target"),
        )
    shutil.copytree(
        ENGINE.parent / "examples/plugins/dice", engine.parent / "examples/plugins/dice"
    )
    manifest = (ENGINE / "Cargo.toml").read_text(encoding="utf-8")
    manifest = re.sub(
        r"(?ms)^members\s*=\s*\[.*?\]", "members = " + json.dumps(members), manifest
    )
    # Workspace dependencies are declared one per line. Drop entries not
    # inherited by this subset so they cannot point into a private tree.
    used = set()
    for member in members:
        package = toml(engine / member / "Cargo.toml")
        for table in [package, *package.get("target", {}).values()]:
            for group in ("dependencies", "build-dependencies", "dev-dependencies"):
                used.update(table.get(group, {}))
    header, body = manifest.split("[workspace.dependencies]", 1)
    deps, rest = body.split("\n[", 1)
    deps = "\n".join(
        line
        for line in deps.splitlines()
        if "=" not in line
        or line.startswith("#")
        or line.split("=", 1)[0].strip() in used
    )
    manifest = header + "[workspace.dependencies]" + deps + "\n[" + rest
    (engine / "Cargo.toml").write_text(manifest, encoding="utf-8")
    # Cargo prunes unused packages when membership changes. Never upgrade a
    # dependency or silently introduce new sources in this smaller workspace.
    lock = engine / "Cargo.lock"
    shutil.copyfile(ENGINE / "Cargo.lock", lock)
    subprocess.run(
        ["cargo", "tree", "--workspace", "--depth", "0"], cwd=engine, check=True
    )
    added = packages(lock) - packages(ENGINE / "Cargo.lock")
    require(not added, f"Unpinned portable dependencies: {added}")
    subprocess.run(["cargo", "test", "--workspace", "--locked"], cwd=engine, check=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        run(Path(tmp).resolve() / "engine")
