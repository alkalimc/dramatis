"""Check release pins and crate boundaries without compiling or fetching sources."""

import argparse
import json
import re
import subprocess
import sys
import tomllib
from graphlib import TopologicalSorter
from pathlib import Path

ENGINE = Path(__file__).resolve().parent
SOURCES = {
    "frontend": "dramatis-ui",
    "engine/core": "spkc-core",
    "forge/compiler": "spkc-compiler",
}


def toml(path):
    return tomllib.loads(path.read_text(encoding="utf-8"))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_edges(manifest, workspace):
    name = manifest["package"]["name"]
    allowed = workspace["metadata"]["boundaries"][name]
    edges = set()
    for table in [manifest, *manifest.get("target", {}).values()]:
        for group in ("dependencies", "build-dependencies", "dev-dependencies"):
            for dep, spec in table.get(group, {}).items():
                require(
                    isinstance(spec, dict)
                    and spec.get("workspace") is True
                    and spec.keys()
                    <= {"workspace", "features", "optional", "default-features"}
                    and dep in workspace["dependencies"],
                    f"{name} -> {dep} must inherit its workspace dependency",
                )
                if group != "dev-dependencies":
                    edges.add(dep)
    require(
        edges == set(allowed),
        f"{name} production edges changed: {sorted(edges ^ set(allowed))}",
    )


def check_layers(policy):
    # Keep core invariants even when a new intermediary is added to the policy.
    reachable = {}
    local = {name: set(deps) & policy.keys() for name, deps in policy.items()}
    for name in TopologicalSorter(local).static_order():
        dependencies = set(policy[name])
        for child in local[name]:
            dependencies.update(reachable[child])
        reachable[name] = dependencies
    for name in ("api", "llm", "plugin-api", "world"):
        require(
            not local[name], f"{name} must remain independent of other workspace crates"
        )
    adapters = {"model-service", "keyring", "security-framework", "plugin", "reqwest"}
    for name in ("agent", "application", "prompt", "model", "llm", "api"):
        forbidden = reachable[name] & adapters
        require(
            not forbidden, f"{name} cannot reach system adapters: {sorted(forbidden)}"
        )
    require(
        "agent" not in reachable["application"],
        "Commands must reach the agent through its port",
    )
    require(
        "application" not in reachable["agent"],
        "The agent cannot call command handlers",
    )


def check_workspace(engine, partial):
    root = toml(engine / "Cargo.toml")
    workspace = root["workspace"]
    release = workspace["package"]["version"]
    members = set(workspace["members"])
    policy = workspace["metadata"]["boundaries"]
    require(
        len(policy) == len(members) and set(policy) == {Path(m).name for m in members},
        "Each workspace member needs its own dependency policy",
    )
    check_layers(policy)
    require(not ({"patch", "replace"} & root.keys()), "Unexpected source override")
    for area in ("crates", "bins", "core"):
        for path in (engine / area).glob("*/Cargo.toml"):
            require(
                path.parent.relative_to(engine).as_posix() in members,
                f"Unregistered crate: {path}",
            )
    libraries = {Path(m).name: m for m in members if not m.startswith("bins/")}
    for name, spec in workspace["dependencies"].items():
        if isinstance(spec, dict):
            require(
                not ({"git", "package", "registry"} & spec.keys()),
                f"Source alias: {name}",
            )
            require(
                "path" not in spec or name in libraries, f"Unregistered path: {name}"
            )
            spec = spec.get("version")
        require(
            isinstance(spec, str) and re.search(r"\d", spec) and "*" not in spec,
            f"Version required for {name}",
        )
    locked = [
        (p["name"], p["version"])
        for p in toml(engine / "Cargo.lock")["package"]
        if "source" not in p
    ]
    expected = []
    for member in sorted(members):
        name = Path(member).name
        version = release
        if name in libraries:
            pin = workspace["dependencies"][name]
            if member.startswith("core/"):
                version = pin["version"].removeprefix("=")
            require(
                re.fullmatch(r"\d+\.\d+\.\d+", version)
                and pin == {"version": "=" + version, "path": member},
                f"{name} needs an exact path and version",
            )
        expected.append((name, version))
        path = engine / member / "Cargo.toml"
        if partial and member.startswith("core/") and not path.exists():
            continue
        manifest = toml(path)
        package = manifest["package"]
        declared = version if member.startswith("core/") else {"workspace": True}
        require(
            package["name"] == name and package["version"] == declared,
            f"Package identity or release mismatch: {member}",
        )
        check_edges(manifest, workspace)
    require(
        sorted(locked) == sorted(expected),
        "Cargo.lock local packages do not match source pins",
    )
    return release


def git(root, *args):
    return subprocess.check_output(["git", "-C", root, *args], text=True).strip()


def check_sources(root, partial):
    entries = git(root, "ls-files", "--stage").splitlines()
    pins = {
        line.split("\t", 1)[1]: line.split()[1]
        for line in entries
        if line.startswith("160000 ")
    }
    require(
        pins.keys() == SOURCES.keys(), "Expected exactly three pinned source submodules"
    )
    for path, repo in SOURCES.items():
        key = f"submodule.{path}."
        require(
            git(root, "config", "-f", ".gitmodules", "--get", key + "path") == path
            and git(root, "config", "-f", ".gitmodules", "--get", key + "url")
            == f"https://github.com/alkalimc/{repo}.git",
            f"Unexpected submodule source: {path}",
        )
        checkout = root / path
        if partial and not (checkout / ".git").exists():
            continue
        require(
            (checkout / ".git").exists(),
            f"Initialize {path} with git submodule update --init",
        )
        require(
            git(checkout, "rev-parse", "HEAD") == pins[path], f"Wrong checkout: {path}"
        )
        require(
            not git(
                checkout,
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ),
            f"Uncommitted source changes: {path}",
        )
    for path in (
        "ui",
        "forge/src/dramatis_forge/cli.py",
        "engine/crates/folio",
        "engine/crates/index",
        "engine/crates/eval",
        "engine/crates/retrieval-cli",
    ):
        require(not (root / path).exists(), f"Remove the duplicate source at {path}")


def check_releases(root, release, partial):
    forge = toml(root / "forge/pyproject.toml")
    require(forge["project"]["version"] == release, "Forge and engine versions differ")
    pin = forge["tool"]["hatch"]["build"]["hooks"]["custom"]["compiler-version"]
    require(re.fullmatch(r"\d+\.\d+\.\d+", pin), "Pin a single compiler version")
    ui = root / "frontend/ui/package.json"
    if not partial or ui.exists():
        manifest = json.loads(ui.read_text(encoding="utf-8"))
        require(
            manifest["name"] == "dramatis-ui" and manifest["version"] == release,
            "UI and engine versions differ",
        )
    for package, version in [
        ("src/dramatis_forge", release),
        ("compiler/spkc_compiler", pin),
    ]:
        path = root / "forge" / package / "__init__.py"
        if partial and package.startswith("compiler/") and not path.exists():
            continue
        versions = re.findall(
            r'^__version__\s*=\s*["\x27]([^"\x27]+)["\x27]',
            path.read_text(encoding="utf-8"),
            re.MULTILINE,
        )
        require(versions == [version], f"{package} must match {version}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--manifests-only", action="store_true", help="Allow uninitialized gitlinks"
    )
    partial = parser.parse_args().manifests_only
    check_sources(ENGINE.parent, partial)
    release = check_workspace(ENGINE, partial)
    check_releases(ENGINE.parent, release, partial)
    print(
        f"Architecture OK for {release} ({'manifests only' if partial else 'full checkout'})"
    )


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"Architecture error: {error}")
