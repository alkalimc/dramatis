# Convenience targets. `install` carries a macOS workaround that is easy to lose; the rest
# are the two commands you would type anyway.

CLI := ./forge

PY := .venv/bin/python
CARGO ?= cargo

.PHONY: install sync build test lint check-wheel contract clean

install:
	uv sync --locked --all-extras --inexact
	@# Use ./forge rather than the installed console script. On some machines every .pth
	@# written into site-packages is flagged hidden and CPython's `site` skips it, so an
	@# editable install succeeds and is then invisible to imports. The wrapper sets
	@# PYTHONPATH, which that quirk cannot reach.
	@$(CLI) --help > /dev/null && echo "install ok — use ./forge (or make sync / make build)"

sync:  ; $(CLI) sync
build: ; $(CLI) build

# Separate processes keep the two hosts' pack registries independent.
test:
	$(PY) -m pytest -p no:cacheprovider compiler/tests
	$(PY) -m pytest -p no:cacheprovider tests
check-wheel: ; $(PY) -I tests/check_wheel.py
lint: ; $(PY) -m ruff check --no-cache hatch_build.py src compiler/origo_compiler tests

# Forge → engine contract: build the toy test pack's folio, then open and search it from Rust.
contract:
	@set -eu; \
	mkdir -p .contract; \
	work=$$(mktemp -d "$(CURDIR)/.contract/run.XXXXXXXX"); \
	trap 'rm -rf "$$work"' EXIT; \
	unset ORIGO_CONTRACT_FOLIO ORIGO_REQUIRE_CONTRACT; \
	SERMO_CONTRACT_OUT="$$work/toy.folio" $(PY) -m pytest -p no:cacheprovider \
		tests/test_folio.py::test_contract_folio; \
	test -s "$$work/toy.folio"; \
	cd ../engine; \
	SERMO_CONTRACT_FOLIO="$$work/toy.folio" SERMO_REQUIRE_CONTRACT=1 \
		$(CARGO) test --locked -p folio -p index --test contract

clean:
	rm -rf .contract
	find . -name __pycache__ -type d -prune -exec rm -rf {} +
