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
CORE = {"folio", "index", "eval", "retrieval-cli"}
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
SOURCES = {
    "frontend": "sermo-ui",
    "engine/core": "origo-engine",
    "forge/compiler": "origo-compiler",
}


def toml(path):
    return tomllib.loads(path.read_text(encoding="utf-8"))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_edges(manifest, workspace):
    name = manifest["package"]["name"]
    allowed = workspace["metadata"]["boundaries"][name]
    for feature, members in manifest.get("features", {}).items():
        require(
            all(member.rsplit("/", 1)[-1] != "test-support" for member in members),
            f"{name}/{feature} exposes test-support",
        )
    edges = set()
    tests = set()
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
                if group == "dev-dependencies":
                    tests.add(dep)
                else:
                    require(
                        "test-support" not in spec.get("features", []),
                        f"{name} -> {dep} enables test-support",
                    )
                    edges.add(dep)
    require(
        edges == set(allowed),
        f"{name} production edges changed: {sorted(edges ^ set(allowed))}",
    )
    support = set(workspace["metadata"]["test-support"].get(name, []))
    require(
        tests - edges == support,
        f"{name} test-only edges changed: {sorted((tests - edges) ^ support)}",
    )


def check_layers(policy, test_support=None):
    # Keep core invariants even when a new intermediary is added to the policy.
    reachable = {}
    local = {name: set(deps) & policy.keys() for name, deps in policy.items()}
    for name in TopologicalSorter(local).static_order():
        dependencies = set(policy[name])
        for child in local[name]:
            dependencies.update(reachable[child])
        reachable[name] = dependencies
    # These rules survive an edit to both a member and its edge list.
    tests = test_support or {}
    require(tests.keys() <= policy.keys(), "Test policy for unknown member")
    for name, direct in policy.items():
        support = set(tests.get(name, []))
        require(
            len(set(direct)) == len(direct) and not support.intersection(direct),
            f"Redundant dependency policy for {name}",
        )
        deps = set(direct) | support
        if name != "sermo":
            require(
                not any(
                    d.startswith("tauri")
                    or d in {"specta-typescript", "mac-notification-sys"}
                    for d in deps
                ),
                f"{name} cannot depend on desktop bindings",
            )
        if name in CORE:
            require(
                deps & policy.keys() <= CORE, f"{name} cannot depend on the product"
            )
        if name in PORTABLE:
            require(deps & policy.keys() <= set(PORTABLE), f"{name} must stay portable")
    for name in ("api", "llm", "plugin-api", "world"):
        require(
            not local[name], f"{name} must remain independent of other workspace crates"
        )
    # Only the composition root and concrete clients may reach services.
    adapters = {"model-service", "keyring", "security-framework", "plugin", "reqwest"}
    for name in policy.keys() - {
        "model-service",
        "runtime",
        "sermo",
        "sermo-cli",
    }:
        forbidden = reachable[name] & adapters
        require(
            not forbidden, f"{name} cannot reach system adapters: {sorted(forbidden)}"
        )
    # A client may reach storage, agents and transports through its published
    # application/runtime edges only. Check every other path, including helpers
    # newly introduced alongside an edit to the direct dependency allowlist.
    for name in ("sermo", "sermo-cli"):
        entry_points = {"api", "application", "runtime", "media"}
        entry_points.add("sermo-cli" if name == "sermo" else "retrieval-cli")
        bypass = set(policy[name]) - entry_points
        for child in bypass & policy.keys():
            bypass.update(reachable[child])
        internal = policy.keys() - entry_points
        forbidden = bypass & (internal | adapters | {"rusqlite"})
        require(not forbidden, f"{name} bypasses client ports: {sorted(forbidden)}")
    for name in ("application", "projection", "save-store", "prompt", "media"):
        forbidden = reachable[name] & {"llm", "model", "agent-bridge"}
        require(not forbidden, f"{name} bypasses model or agent ports: {sorted(forbidden)}")
    for name in ("agent", "agent-bridge"):
        require("llm" not in policy[name], f"{name} must use the model interface")
    require(
        not set(policy["runtime"])
        & {
            "agent",
            "world",
            "index",
            "folio",
            "rusqlite",
            "tokio",
            "reqwest",
            "keyring",
            "security-framework",
        },
        "Runtime must compose services through their interfaces",
    )
    for name in (
        "projection",
        "media",
        "save-store",
        "prompt",
        "model",
        "agent-bridge",
    ):
        require(
            "application" not in reachable[name],
            f"{name} cannot reach command handlers",
        )
    require(
        "agent" not in reachable["application"],
        "Commands must reach the agent through its port",
    )
    require(
        "application" not in reachable["agent"],
        "The agent cannot call command handlers",
    )


def check_lock(packages, workspace):
    """Check the resolved graph even when Cargo cannot load the core manifests."""
    versions = {}
    locals_ = {}
    for package in packages:
        name, version = package["name"], package["version"]
        versions.setdefault(name, set()).add(version)
        if "source" in package:
            require(
                package["source"] == REGISTRY
                and re.fullmatch(r"[0-9a-f]{64}", package.get("checksum", "")),
                f"Unexpected source or checksum for {name}",
            )
        else:
            require(name not in locals_, f"Duplicate local package {name}")
            locals_[name] = package

    policy = workspace["metadata"]["boundaries"]
    tests = workspace["metadata"]["test-support"]
    used = set()
    for name, package in locals_.items():
        require(name in policy, f"Unregistered lockfile member {name}")
        dependencies = package.get("dependencies", [])
        names = {d.split()[0] for d in dependencies}
        expected = set(policy[name]) | set(tests.get(name, []))
        require(
            names == expected and len(names) == len(dependencies),
            f"{name} locked edges changed: {sorted(names ^ expected)}",
        )
        for entry in dependencies:
            # Cargo adds a version when multiple releases share a name.
            dep, *suffix = entry.split()
            spec = workspace["dependencies"][dep]
            pin = spec["version"] if isinstance(spec, dict) else spec
            candidates = versions.get(dep, set())
            if suffix:
                candidates = candidates.intersection(suffix)
            require(
                len(candidates) == 1
                and pin == "=" + next(iter(candidates)).split("+")[0],
                f"Cargo.lock does not match the exact version of {dep}",
            )
            used.add(dep)
    unused = workspace["dependencies"].keys() - used - policy.keys()
    require(not unused, f"Unused workspace dependencies: {sorted(unused)}")
    return [(name, p["version"]) for name, p in locals_.items()]


def check_workspace(engine, partial):
    engine = engine.resolve()
    root = toml(engine / "Cargo.toml")
    workspace = root["workspace"]
    release = workspace["package"]["version"]
    members = set(workspace["members"])
    policy = workspace["metadata"]["boundaries"]
    require(
        len(policy) == len(members) and set(policy) == {Path(m).name for m in members},
        "Each workspace member needs its own dependency policy",
    )
    require(
        len(members) == len(workspace["members"])
        and all(
            re.fullmatch(r"(bins|crates|core)/[a-z0-9-]+", member) for member in members
        ),
        "Use unique, explicit workspace member paths",
    )
    require(
        {Path(m).name for m in members if m.startswith("core/")} == CORE,
        "Unexpected shared core membership",
    )
    check_layers(policy, workspace["metadata"]["test-support"])
    require(not ({"patch", "replace"} & root.keys()), "Unexpected source override")
    for area in ("crates", "bins", "core"):
        for path in (engine / area).rglob("Cargo.toml"):
            if path == engine / "core/Cargo.toml":
                # The core can also be tested separately. Only a virtual workspace
                # declaring exactly the same four libraries is allowed here.
                standalone = toml(path)
                require(
                    set(standalone) <= {"workspace", "profile"}
                    and set(standalone.get("workspace", {}).get("members", [])) == CORE,
                    "Unexpected standalone core workspace",
                )
                continue
            require(
                path.parent.relative_to(engine).as_posix() in members,
                f"Unregistered crate: {path}",
            )
    # The unified app links the same library as the terminal-only executable.
    libraries = {
        Path(m).name: m
        for m in members
        if not m.startswith("bins/") or m == "bins/sermo-cli"
    }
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
            isinstance(spec, str)
            and re.fullmatch(r"=\d+\.\d+\.\d+(?:-[\w.-]+)?", spec),
            f"Exact version required for {name}",
        )
    locked = check_lock(toml(engine / "Cargo.lock")["package"], workspace)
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
        require(path.resolve() == path, f"Symlinked member: {member}")
        require(
            not ({"patch", "replace", "workspace"} & manifest.keys()),
            f"Unexpected workspace or source override in {member}",
        )
        if not member.startswith("core/"):
            level = "deny" if name in {"save-store", "sermo"} else "forbid"
            require(
                manifest.get("lints", {}).get("rust", {}).get("unsafe_code") == level,
                f"{name} must set unsafe_code to {level}",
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
        "forge/src/sermo_forge/cli.py",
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
            manifest["name"] == "sermo-ui" and manifest["version"] == release,
            "UI and engine versions differ",
        )
    for package, version in [
        ("src/sermo_forge", release),
        ("compiler/origo_compiler", pin),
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
