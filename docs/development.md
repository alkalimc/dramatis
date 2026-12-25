# Development

Start each check at the repository root. Install the [required toolchains](../README.md#requirements), then run `(cd forge && make install)` and `(cd ui && pnpm install --frozen-lockfile)` for those components.

| Change | Primary checks |
| --- | --- |
| Parsing or storage | Forge tests and the toy corpus contract with Rust |
| Runtime, saves or migrations | Rust workspace tests |
| Commands and events | Rust binding tests, TypeScript and UI tests |
| Extension behavior | [Plugin protocol](plugins.md) and [pack tests](corpus-packs.md) |

## Module ownership

This checkout includes the complete source needed to build the product. The compiler pipeline reads distribution settings from `forge/src/dramatis_forge/host.py`. Add application-specific commands in `product_commands.py`. Keep parsing and folio generation independent of the desktop client.

The [retrieval CLI library](../engine/crates/retrieval-cli/) implements inspection, search, evaluation, calibration and benchmarking on top of `folio`, `index` and `eval`. The terminal binary supplies its environment keys and handles chat and visibility checks. The [UI](../ui/README.md) can run independently using its browser fixtures.

## Development and checks

- **Forge**: `cd forge && make test lint && make contract`
- **Engine**: `cd engine && cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
- **UI**: `cd ui && pnpm exec tsc --noEmit && pnpm exec vitest run`
- **Generated contracts** (never edit by hand):
  - `ui/src/api/gen.ts`: regenerate with `cd engine && cargo test -p dramatis --test bindings`
  - `engine/crates/api/tests/tools.snapshot.json`: update with `cd engine && UPDATE_SNAPSHOTS=1 cargo test -p api --test tools`
  - `forge/src/dramatis_forge/wording_keys.txt`: update with `cd forge && UPDATE_SNAPSHOTS=1 .venv/bin/python -m pytest -q tests/test_wording_keys.py`

## macOS code signing (avoid repeated keychain prompts)

Ad-hoc debug builds change code identity on every recompile, causing macOS Keychain to re-prompt for profile keys. Create a local self-signed **Code Signing** certificate once in **Keychain Access → Certificate Assistant → Create a Certificate** (for example named `dramatis`), verify it with `security find-identity -p codesigning`, and sign builds with a stable identifier:

```sh
# Terminal client
cd engine && cargo build --release -p dramatis-cli
codesign --force --sign dramatis --identifier dramatis.cli target/release/dramatis-cli

# Desktop bundle
cd ../ui && pnpm build
cd ../engine/bins/dramatis && ../../../ui/node_modules/.bin/tauri build --bundles app
cd ../.. && xattr -cr target/release/bundle/macos/dramatis.app
codesign --force --deep --sign dramatis target/release/bundle/macos/dramatis.app
```

To build with custom app icons, generate an icon set via `tauri icon <image> -o <dir>` and pass `--config '{"bundle":{"icon":[...]}}'` to `tauri build`.

See the [chat UI handoff](chat-ui-handoff.md) for responsive behavior, unread events and optional history APIs.
