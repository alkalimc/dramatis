"""Negative tests for dependency changes that normal builds may accept."""

import shutil
import tempfile
import unittest
from pathlib import Path

from check_architecture import ENGINE, check_edges, check_layers, check_workspace, toml


class ArchitectureTest(unittest.TestCase):
    def setUp(self):
        self.workspace = toml(ENGINE / "Cargo.toml")["workspace"]

    def test_platform_build_and_optional_dependencies_cannot_cross_boundaries(self):
        for name, dep, group in [
            ("api", "world", "dependencies"),
            ("runtime", "rusqlite", "build-dependencies"),
            ("agent", "plugin", "dependencies"),
            ("agent", "llm", "dependencies"),
            ("agent-bridge", "llm", "dependencies"),
            ("llm", "reqwest", "dependencies"),
            ("application", "agent", "dependencies"),
        ]:
            with self.subTest(name=name):
                manifest = toml(ENGINE / "crates" / name / "Cargo.toml")
                manifest["target"] = {
                    "cfg(windows)": {
                        group: {dep: {"workspace": True, "optional": True}}
                    }
                }
                with self.assertRaisesRegex(ValueError, "production edges"):
                    check_edges(manifest, self.workspace)

    def test_real_edges_cannot_open_test_only_apis(self):
        manifest = toml(ENGINE / "crates/agent-bridge/Cargo.toml")
        manifest["dependencies"]["agent"]["features"] = ["test-support"]
        with self.assertRaisesRegex(ValueError, "enables test-support"):
            check_edges(manifest, self.workspace)
        del manifest["dependencies"]["agent"]["features"]
        for edge in ("agent/test-support", "agent?/test-support", "test-support"):
            with self.subTest(edge=edge):
                manifest["features"] = {"default": [edge]}
                with self.assertRaisesRegex(ValueError, "exposes test-support"):
                    check_edges(manifest, self.workspace)

    def test_indirect_system_adapter_and_cycle_are_rejected(self):
        policy = self.workspace["metadata"]["boundaries"]
        policy["model"].append("plugin")
        with self.assertRaisesRegex(ValueError, "system adapters"):
            check_layers(policy)
        policy["plugin"].append("model")
        with self.assertRaisesRegex(ValueError, "cycle"):
            check_layers(policy)

    def test_versions_and_aliases_cannot_bypass_workspace_even_in_tests(self):
        manifest = toml(ENGINE / "crates/api/Cargo.toml")
        for spec in [
            "1",
            {"path": "../world"},
            {"workspace": True, "package": "world"},
        ]:
            with self.subTest(spec=spec):
                manifest["dev-dependencies"] = {"serde": spec}
                with self.assertRaisesRegex(ValueError, "must inherit"):
                    check_edges(manifest, self.workspace)

    def test_test_dependencies_and_coordinated_policy_edits(self):
        manifest = toml(ENGINE / "crates/api/Cargo.toml")
        manifest["dev-dependencies"] = {"tauri": {"workspace": True}}
        with self.assertRaisesRegex(ValueError, "test-only edges"):
            check_edges(manifest, self.workspace)
        policy = self.workspace["metadata"]["boundaries"]
        for name, dep, reason in [
            ("api", "tauri", "desktop"),
            ("index", "world", "product"),
            ("llm", "index", "portable"),
            ("runtime", "rusqlite", "compose"),
            ("sermo-cli", "world", "client ports"),
            ("sermo-cli", "model-service", "client ports"),
            ("sermo", "reqwest", "client ports"),
            ("sermo", "agent-bridge", "client ports"),
            ("prompt", "model", "model or agent ports"),
            ("application", "llm", "model or agent ports"),
            ("agent", "llm", "model interface"),
            ("agent-bridge", "llm", "model interface"),
        ]:
            with (
                self.subTest(name=name, dep=dep),
                self.assertRaisesRegex(ValueError, reason),
            ):
                check_layers({**policy, name: [*policy[name], dep]})
        with self.assertRaisesRegex(ValueError, "desktop"):
            check_layers(policy, {"world": ["tauri-build"]})

    def test_release_and_lock_drift_without_private_sources(self):
        with tempfile.TemporaryDirectory() as tmp:
            engine = Path(tmp)
            for pattern in ("Cargo.*", "bins/*/Cargo.toml", "crates/*/Cargo.toml"):
                for src in ENGINE.glob(pattern):
                    target = engine / src.relative_to(ENGINE)
                    target.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(src, target)
            check_workspace(engine, True)
            for name, token, replacement in [
                ("Cargo.toml", 'version = "=', 'version = "^'),
                ("Cargo.toml", 'path = "crates/api"', 'path = "crates/world"'),
                ("Cargo.lock", 'name = "agent"', 'name = "other"'),
                ("Cargo.toml", 'serde = { version = "=', 'serde = { version = "^'),
                ("Cargo.toml", 'serde = { version = "=', 'serde = { version = "=9'),
                ("Cargo.lock", ' "async-trait",', ' "tauri",'),
                ("Cargo.lock", "registry+https:", "git+https:"),
                ("Cargo.lock", 'checksum = "', 'checksum = "invalid'),
                (
                    "crates/api/Cargo.toml",
                    'unsafe_code = "forbid"',
                    'unsafe_code = "warn"',
                ),
            ]:
                with self.subTest(name=name, token=token):
                    file = engine / name
                    original = file.read_text(encoding="utf-8")
                    self.assertIn(token, original)
                    file.write_text(
                        original.replace(token, replacement), encoding="utf-8"
                    )
                    with self.assertRaises(ValueError):
                        check_workspace(engine, True)
                    file.write_text(original, encoding="utf-8")
            (engine / "core").mkdir()
            standalone = engine / "core/Cargo.toml"
            standalone.write_text(
                '[workspace]\nmembers = ["folio", "index", "eval", "retrieval-cli"]\n[profile.dev]\n'
            )
            check_workspace(engine, True)
            virtual = standalone.read_text()
            for extra in ('[package]\nname="shadow"\n', '[patch.crates-io]\n'):
                standalone.write_text(virtual + extra)
                with self.assertRaisesRegex(ValueError, "standalone core"):
                    check_workspace(engine, True)
            standalone.unlink()
            (engine / "crates/api/shadow").mkdir()
            (engine / "crates/api/shadow/Cargo.toml").touch()
            with self.assertRaisesRegex(ValueError, "Unregistered"):
                check_workspace(engine, True)
