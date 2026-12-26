"""Reject incomplete source trees before Hatch silently skips absent include paths."""

import ast
from pathlib import Path

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class CompilerSources(BuildHookInterface):
    def initialize(self, version, build_data):
        compiler = Path(self.root) / "compiler"
        if not (compiler / "spkc_compiler" / "cli.py").is_file() or not (
            compiler / "LICENSE"
        ).is_file():
            raise FileNotFoundError(
                "Missing Forge compiler source. From the Dramatis repository run "
                "'git submodule update --init -- forge/compiler'."
            )

        # Read metadata without running compiler code in the build environment.
        source = compiler / "spkc_compiler" / "__init__.py"
        versions = [
            ast.literal_eval(stmt.value)
            for stmt in ast.parse(source.read_text(encoding="utf-8")).body
            if isinstance(stmt, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == "__version__" for t in stmt.targets)
        ]
        required = self.config["compiler-version"]
        if versions != [required]:
            raise ValueError(f"Forge requires compiler {required}, found {versions}")
