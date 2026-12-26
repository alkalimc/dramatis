# Development

[Source checkout](../README.md#source-checkout) · [Toolchains](../README.md#requirements) · [Corpus packs](corpus-packs.md) · [Plugin protocol](plugins.md)

Start each command block at the product root. The examples use a POSIX shell. You can work on the product-owned crates before you have access to all the source repositories.

## Portable checks

Use Git, Python 3.11 or later for the standard-library checks, and the Rust build prerequisites for the crate tests. A plain Git clone is sufficient.

```sh
python3 engine/check_architecture.py --manifests-only
python3 -m unittest discover -s engine
python3 engine/test_portable.py
```

The manifest check validates workspace membership, dependency declarations, local versions in `Cargo.lock`, submodule sources and release metadata. It permits uninitialized submodules. Any initialized source checkout must be clean and at the recorded commit.

The last command runs the tests for `api`, `world`, `plugin-api`, `plugin`, `llm`, `model`, `model-service` and `media`. It builds a temporary workspace from the product sources, allows Cargo to prune unused lockfile entries and rejects newly resolved package versions or checksums. Cargo may still need to fetch third-party dependencies. The product lockfile stays unchanged.

[Public CI](../.github/workflows/ci.yml) runs these checks on pushes and pull requests to `main`. It also checks whether all three source repositories are publicly readable. Once they are public, the same workflow automatically adds the full engine, Forge, UI, desktop, binding and corpus contract jobs. While any source is private, use an authorized local checkout for full verification.

## Module ownership

The Rust workspace lives under `engine/`. Engine libraries are in `crates/`, client and migration entry points in `bins/` and shared retrieval code in `core/`. The production dependency list for each crate is in [workspace.metadata.boundaries](../engine/Cargo.toml).

| Change | Owner and boundary |
| --- | --- |
| Client contract | `api` defines commands, events, views, errors, endpoint configuration, tool schemas and service traits. The desktop library in `bins/sermo` owns all Tauri bindings and the replaceable command handle. It derives handlers, event registration and dispatch from the same declarations as the Rust trait and event enum. |
| Command execution | `application::Engine` implements `api::Api`, selects the active corpus and save, and dispatches through injected ports. Database queries belong in `world` or `folio`. |
| Files and saves | `save-store` handles the home directory, save files, cross-process leases, relocation and update settings. `sermo-migrate` owns historical conversion steps. |
| World state | `world` owns the save schema, visibility rules, time, messages, memories, conversation logs and usage queries. List queries read related rows in batches from one snapshot. |
| Client data | `projection` converts IDs, errors and domain values into API types. Its `messages` feature adds message metadata, retrieval and media dependencies. `media` handles image processing and the bounded local cache. |
| Conversation | `agent` schedules turns per channel, chooses tools, manages budgets and records usage. `prompt` loads personas, assembles cached prefixes and turn text, and checks replies. |
| Task lifetime | `agent-bridge` implements `AgentPort`, constructs the agent lazily and tracks background jobs. The application receives a command port. Clients receive only task controls and metering. A save transition holds an `AgentPause` guard until both connections have switched. A cancelled caller releases its reservation only after the blocking task finishes opening the database. |
| Models and network | `model::Client` binds a model to its profile and credentials. `llm` handles compatibility, streaming and retries over `Transport`. `model-service` supplies HTTP, proxy configuration and the system keychain. |
| Extensions | `plugin-api` separates settings management from conversation hooks. `plugin` owns manifest discovery, child processes, time limits and protocol validation. |
| Startup | `runtime::Runtime::open` assembles the engine, bridge, system services, plugin host and shared event sink. The [launcher](../engine/bins/sermo/src/launch.rs) chooses the interface before opening the runtime. `sermo` owns Tauri and links the `sermo-cli` library for terminal interaction and visibility checks. |
| Corpus and retrieval | `folio` reads the compiled corpus. `index` searches it, `eval` scores results and `retrieval-cli` implements inspection, search, evaluation, calibration and benchmarks. |

For example, the desktop and terminal clients both call `send_message`. The engine forwards the request through `AgentPort`. The bridge posts the message and schedules the reply. The agent builds the model request using `prompt`, executes tools and records the result. Both the engine and agent emit events through the same tracked `Sink`, so a later database refresh can skip messages already delivered to this client.

Each client opens its own runtime in its own process. Both use the same Rust implementation and save format. The desktop adapts the API and events through Tauri in `engine/bins/sermo/src/lib.rs`. The terminal calls the API directly in `engine/bins/sermo-cli/src/chat/session.rs`. Its full-screen, line editor and scripted modes share the session, including confirmations, interruption and usage reporting. The terminal reads its session meter through the agent bridge.

The full-screen adapter in `chat/session/panel.rs` builds a view of the current channel and translates selections into session operations. `chat/tui/` owns terminal I/O, drafts, keyboard and mouse input, layout and colors. `chat/show.rs` routes streamed events to the visible conversation so arrivals elsewhere keep their unread badges. Keep domain rules in the shared engine. Run `cargo test --locked -p sermo-cli` from `engine/` to exercise the scripted engine and in-memory terminal.

### Calling a model

Use the [profile client](../engine/crates/model/src/lib.rs) from `model_service::connect`. Settings can call `client.models(&profile).await?` before a model is selected. A typed model id also works when listing is unavailable. Bind the selected id at the start of each operation so profile or key changes take effect on the next call.

```rust
let target = client.bind(&profile, &model_id)?;
let request = model::Request {
    messages: vec![model::Message::user("Hello")],
    ..Default::default()
};
let reply = target.complete(&request).await?;
let text = reply.text();
```

For streaming, use `target.stream(&request).await?` in place of `complete`. Read `model::Event` until `Done(response)` or an error. The final response owns the text, tool calls, stop reason and usage. Only the final response goes into history. Requests with an output schema yield one `Done`. A gateway that replies with whole JSON to a streaming request produces events from that same reply.

| Profile setting | Generation | Discovery |
| --- | --- | --- |
| `wire_api = "/v1/chat/completions"` | `POST /v1/chat/completions` | `GET /v1/models` |
| `wire_api = "/v1/responses"` | `POST /v1/responses` | `GET /v1/models` |
| `wire_api = "anthropic"` | Anthropic `POST /v1/messages` | `GET /v1/models` |

The table shows the default paths for a bare host. An explicit root such as `https://example.org/proxy/v1` keeps its path. A pasted operation URL is reduced to its API root before the configured operation is appended. Gateway query parameters survive both listing and generation. Protocol selection comes from the profile, so a failure never triggers a second generation request on a different route.

The agent supplies cache hints and the complete stored history. The adapter budgets cache marks, replays only compatible native reasoning blocks, and preserves the originals for a later switch back. Use `target.requested_tool(name)` when a text instruction can accompany the request, or `ToolChoice::PreferNone` for the last tool step. The [service tests](../engine/crates/model/tests/service.rs) exercise the same calls on all three profiles. Forge uses `sermo_forge.llm.models`, `complete` and `render` for listing, generation and request previews.

### Forge and UI

- Run Cargo from `engine/` for product tests, including SQLCipher. The standalone workspace in `engine/core/` is for developing the four shared libraries with bundled SQLite.
- The Python wrapper in `forge/` exposes `sermo_forge`. The shared compiler owns its synthetic tests and the segmentation vectors in `forge/compiler/tests/fixtures/`. The product owns the entry points, model clients, persona generator and wording keys under `forge/src/sermo_forge/`. Use `host.py` for distribution settings and `product_commands.py` to register product-specific commands. Shared parsing, build, schema and reporting code lives in `forge/compiler/origo_compiler/`. Editable installs search the pinned source tree. Wheels package these modules under `sermo_forge`. Packs import the product namespace in both cases.
- The React app lives in `frontend/ui/`. See `frontend/ui/README.md` for browser fixtures and `frontend/docs/chat-ui-handoff.md` for interaction contracts. `src/api/bootstrap.ts` loads the active host. `src/store/core.ts` owns subscriptions independently of React, `src/store/history.ts` coalesces requests per channel and save, `src/store/actions.ts` issues commands, `src/store/events.ts` owns subscriptions and `src/store/reducer.ts` updates state. For an isolated browser session use `pnpm dev` from the UI directory.

### Save data

Keep user content, attachments, attributed messages, model output and the state needed to continue a conversation in the main database. Store references to pack resources by stable ID. Never write assembled prompts, retrieved passages, tool schemas, plugin prompt lines or provider request buffers to a save. A model reply or summary may itself quote earlier material.

The world connection creates temporary log tables in memory. A turn may reuse an active segment on that connection. On a miss the agent rebuilds the prefix with current resources, the latest eligible summary and bounded recent history. A channel revision invalidates other clients' stale segments. A memory withdrawal marks the affected messages and summaries ineligible for automatic replay, including after a rewind. Deleting a single message invalidates rendered copies in the channel cache. Independently generated memories and summaries remain separate records.

Read named fields and skip unknown optional data. Preserve opaque values when editing known fields. Unknown actions have no effect and retain their original array positions. Validate required fields, permissions and layout compatibility even when extensions are present. For a layout change, update the world schema, the migration ladder and fixtures together.

### Save transitions

Implement commands that write to the selected save or start a turn on `ActiveSave`. Obtain it with `Engine::active_save()` at the API boundary and keep it through the last event callback and awaited agent hook. Concurrent commands can share the selection. A conflicting switch, logout, rename, password change or home relocation returns `Busy` immediately, even when requested by an event listener. A cancelled command releases its reservation when its future drops.

Use `Engine::pause_save()` for transitions. It reserves the selection exclusively and holds `AgentPause` until both connections have switched. A running agent, a cold database open or another foreground writer makes the reservation fail with `Busy`. External file replacement can still detach both connections immediately. Another save cannot be selected while the old command is running.

The picker and the terminal can read settings and other startup defaults before unlock. Their temporary SQLite connection has `query_only` enabled. Save writes return `NotFound` with no selection and `Locked` for an encrypted or externally invalidated save. Reopen an externally changed save before unlocking it.

Use `LockedSave` for renames, deletes and password changes. It owns the exclusive sidecar lock. A stable `.catalog.lock` in the saves directory serializes lock conversions and name changes. Readers hold the catalog only while acquiring their shared save lock. A rename keeps the catalog reserved until commit or rollback and moves the save lock to the destination. Deletion and downgrade consume the guard. A staged database lives in its own temporary directory next to the destination, so cleanup includes the SQLite journal. New saves use no-clobber publication. An explicit export must target a path outside the managed saves directory. A verified rewrite can replace the original.

### Cancelling a regenerated reply

Call `begin_regenerate` on an `Arc<Agent>` for background work. The returned handle keeps the original agent, channel lock, withdrawn reply, log entries and seed links together. Inline callers can still use `Agent::regenerate` with a borrowed agent.

An ordinary error or task cancellation restores the original in a transaction before releasing the channel, even if the worker never ran. `WithdrawnReply::restore` restores history without requiring the speaker to remain enabled or unarchiving the conversation. The CLI waits for cleanup before accepting the next command. The recovery state lives in memory and cannot survive a process kill or power loss.

### Model transport

Configure the final API address for requests carrying credentials. Only header-free GET requests can follow redirects, up to ten hops with no HTTPS downgrade. The HTTP adapter limits a response or event stream to 64 MiB and reads at most 64 KiB or two seconds of an error body. The protocol decoder consumes incrementally and releases the stream at its terminal event. A Chat stream that closes without `[DONE]` must at least have reported a finish reason.

## Full checkout and version policy

After [initializing the submodules](../README.md#source-checkout), verify the exact source revisions before building.

```sh
git submodule status --recursive
python3 engine/check_architecture.py
```

The full check requires a clean working tree inside each submodule and a matching `HEAD` for each Git link in the product index. A leading `-` in the status means a checkout is missing. A leading `+` indicates a different commit. Inspect local work with `git -C frontend status --short` or the equivalent for the other source paths before updating.

| Dependency | Version authority |
| --- | --- |
| Product crates | `engine/Cargo.toml` sets release `1.2.0`. Product crates inherit it and local library references pair their path with `=1.2.0`. |
| Shared retrieval crates | Each package in `engine/core/` declares `1.1.0`. Workspace references use `=1.1.0` and the corresponding local path. |
| Forge | The project version and `sermo_forge.__version__` match the product. The Hatch hook enforces `compiler-version = "1.0.0"` from `forge/pyproject.toml` and checks that compiler sources and their licence are present. |
| UI | `frontend/ui/package.json` tracks the product release. It also selects the pnpm version. The UI repository owns `pnpm-lock.yaml`. |

Declare every Rust dependency once in `[workspace.dependencies]` with its exact `=major.minor.patch` version (including prerelease suffixes). Consumers inherit the version with `workspace = true` and select features locally. Keep the Specta packages together. Review the release notes, update the pins, run `cargo update -p <package> --precise <version>` from `engine/` and review the lockfile. CI uses Rust 1.100.1.

The crate graph determines what code can import. The review lists in `[workspace.metadata.boundaries]` and `[workspace.metadata.test-support]` record production dependencies and additional test dependencies respectively. Optional, build and platform-specific dependencies count as production edges. The checker compares the declarations with the graph in `Cargo.lock` even without the private sources. It also checks the registry, checksum format and exact direct versions. Cargo verifies downloaded content. The desktop host is the only consumer of Tauri. Shared retrieval crates cannot import the product. Portable crates must build without submodules. Product packages forbid unsafe Rust except for scoped Windows calls for file identity in `save-store` and console detection and detachment in `sermo`.

For a shared source change, work on a branch in the owning repository. Test and publish the source commit before recording its Git link in the product. Update affected version constraints and lockfiles in the same integration change. Review `git diff --cached --submodule=log` and verify a fresh recursive checkout. Keep build directories and compiled libraries local.

## Full checks

Install the relevant [toolchains](../README.md#requirements). Run the following for compiler or corpus format changes.

```sh
make -C forge install
make -C forge lint test check-wheel
make -C forge contract
```

`check-wheel` builds through the source distribution, installs the wheel outside the checkout and checks module contents and CLI registration. `contract` builds a toy `.folio` and requires the Rust `folio` and `index` contract tests to open and search it. This exercises both languages without a real wiki or a model endpoint.

For Rust checks on a host without a desktop webview, omit only the desktop binary.

```sh
cargo fmt --manifest-path engine/Cargo.toml --all --check
cargo clippy --locked --manifest-path engine/Cargo.toml --workspace --exclude sermo --all-targets -- -D warnings
cargo test --locked --manifest-path engine/Cargo.toml --workspace --exclude sermo
```

For the full desktop checks, build the web resources first. Use the macOS developer tools or the Windows MSVC toolchain with WebView2 and a full Perl installation.

```sh
(
  cd frontend/ui
  pnpm install --frozen-lockfile
  pnpm check
  pnpm test
  pnpm build
)
cargo clippy --locked --manifest-path engine/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --locked --manifest-path engine/Cargo.toml --workspace
git -C frontend diff --exit-code -- ui/src/api/gen.ts
```

## Generated contracts

The desktop binding test exports twice into a temporary directory and compares the result with `frontend/ui/src/api/gen.ts`. Normal tests leave the UI checkout untouched.

```sh
cargo test --locked --manifest-path engine/Cargo.toml -p sermo --test bindings
git -C frontend diff --exit-code -- ui/src/api/gen.ts
```

After reviewing an interface change, explicitly regenerate, inspect the UI diff and update its mock and tests.

```sh
SERMO_UPDATE_BINDINGS=1 cargo test --locked --manifest-path engine/Cargo.toml -p sermo --test bindings
git -C frontend diff -- ui/src/api/gen.ts
```

For intentional tool or wording changes regenerate the tool snapshot first, then the wording list, which also reads the snapshot.

```sh
UPDATE_SNAPSHOTS=1 cargo test --locked --manifest-path engine/Cargo.toml -p model --test tools
(cd forge && UPDATE_SNAPSHOTS=1 .venv/bin/python -m pytest -q tests/test_wording_keys.py)
git diff -- engine/crates/api/tests/tools.snapshot.json forge/src/sermo_forge/wording_keys.txt
```

## Building the combined client

Build the [UI](#full-checks) first. To embed it directly into one executable, run the following from the product root.

```sh
cargo build --locked --manifest-path engine/Cargo.toml --release -p sermo --features custom-protocol
```

The output is `engine/target/release/sermo` (`sermo.exe` on Windows). It includes the terminal commands and the web assets. Distribute the client with the [required license notices](../README.md#licence). The separate `sermo-cli` binary remains available for development on machines without a webview. The save migration tool is still built separately.

For the macOS app bundle, use the following command instead of the Cargo build above. On Windows run `../../../frontend/ui/node_modules/.bin/tauri.cmd build --bundles nsis -- --locked` from the same directory.

```sh
(
  cd engine/bins/sermo
  ../../../frontend/ui/node_modules/.bin/tauri build --bundles app -- --locked
)
```

Open the app from the desktop, then run the executable inside the installed app in a terminal. Confirm that it starts chat and that `--help` and `leaks` work with redirected output. The Windows executable uses the console subsystem so the shell waits for chat. When launched with its own console it detaches before opening the window. A console may appear briefly. Use `--tui` for terminals that start Sermo in a new console.

### Desktop checks on macOS

Launch the built app in Finder and check the Sermo icon in the menu bar. Left-click it to restore the window. Right-click it to open the menu. Close the window, then repeat both checks. If macOS hides the item, the Dock should still offer a way to reopen Sermo. Check **System Settings → Menu Bar** for the app that launched Sermo as well as Sermo itself. A terminal or editor launch can have a different menu bar permission from a Finder launch.

Switch between the corpus language and English. Check the tray labels and the unread tooltip. Open the paperclip and check the panel title, sidebar, Open and Cancel. Try canceling a replacement and confirm that both the first picture and the caption remain. The app declares its localizations in `engine/bins/sermo/Info.plist`. When AppKit's launch language differs, the picker runs in a separate process with its own language argument.

Set `SERMO_TRAY_TEST=1` for a debug build to print the status item position, window visibility and translated menu labels to standard error. Check the position again when closing the window, after macOS has placed the icon.

## macOS code signing

A stable signing identity can reduce repeated Keychain prompts across local builds. In Keychain Access, use Certificate Assistant to create a local **Code Signing** certificate. The example assumes a certificate named `sermo` and a completed app bundle. Verify the identity before signing. For an existing installation, substitute the original signing identity. Both interfaces now use the app's signing identity.

```sh
security find-identity -p codesigning
codesign --force --deep --sign sermo engine/target/release/bundle/macos/Sermo.app
codesign --verify --deep --strict engine/target/release/bundle/macos/Sermo.app
```

The desktop host loads `frontend/ui/dist` using `engine/bins/sermo/tauri.conf.json`. Rebuild the UI after changing it. For custom icons, run `tauri icon` with your source image and pass the updated bundle configuration to `tauri build`.
