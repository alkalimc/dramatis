# dramatis

Build a character chat app from a MediaWiki site. The Python forge syncs revisions and compiles a portable SQLite `.folio`. The desktop and terminal clients share the Rust engine, saves and settings. Domain rules and character prompts come from an external corpus pack.

| Start here | What you need |
| --- | --- |
| [Inspect a corpus](#corpus-inspection--evaluation-dramatis-cli) | A `.folio` and the terminal binary. Lexical search runs locally. |
| [Chat on desktop or in a terminal](#running-the-clients) | A corpus and a [configured endpoint](#endpoints-and-api-keys) |
| [Compile a corpus](#building-corpora-forge) | A [corpus pack](docs/corpus-packs.md) and the forge |
| [Write a plugin](docs/plugins.md) | An executable that speaks JSON Lines |
| [Develop and test](docs/development.md) | Toolchains for the components you change |

## Requirements

On macOS run `brew bundle` at the repository root. Check `node -v` against
`ui/.node-version` before building. If Homebrew moves beyond Node 26, use
the Node 26 formula for this checkout. The Rust compiler follows Homebrew stable.
Keep Tokio on its 1.53 LTS patch series until the next LTS review.

- **Rust 1.100+** (`engine/`), plus `perl` and `make` to build vendored OpenSSL for SQLCipher save encryption.
- **Node 26 LTS (26.15.1+)** and **pnpm 12.30.1** (`ui/`, required only to build or develop the desktop UI).
- **Python 3.15** with [uv](https://docs.astral.sh/uv/) (`forge/`, required only to build or update corpora).
- **Platforms**: the desktop app runs on **macOS 13+** (Apple Silicon) and **Windows 10/11** (x64, WebView2). `forge`, `dramatis-cli`, and `dramatis-migrate` are cross-platform.
- **Chat** requires a `.folio` and an LLM API endpoint. Search and inspection need only the corpus.

## Endpoints and API keys

The desktop app, `dramatis-cli`, and `forge persona` share `$DRAMATIS_HOME/endpoints.toml` (default `~/.dramatis/endpoints.toml`). API keys are **never** stored in files: add each profile's key in **Settings → Endpoints** (stored in the OS keychain under service `dramatis`, account `profile.<name>`).

```toml
[[profile]]
name = "example"
base_url = "https://api.example.com/v1"
wire_api = "chat"                # "chat" | "responses" | "messages" (Anthropic-style)

[[profile.model]]
id = "model-a"
context_window = 128000          # token ceiling before rolling a conversation segment
forced_tool = true               # honours forced tool_choice
native_tools = true              # false when the endpoint emulates function calling
billing = "token"                # "token" (default) | "request" (flat fee per call)
price_in = 1.0                   # relative cost weights
price_out = 4.0
vision = true                    # false sends text placeholders instead of images
# Optional: price_in_cached, price_in_cache_write, cache_min_prefix,
#           cache_breakpoints, max_image_bytes, reasoning

[roles]
chat = { profile = "example", model = "model-a" }       # character turns
host = { profile = "example", model = "model-a" }       # optional; defaults to chat
persona = { profile = "example", model = "model-a" }    # required for `forge persona`
# tts = { profile = "example", model = "tts-1", voice = "alloy" }
```

- **Local model servers**: requests to `localhost`, `127.0.0.1`, and `::1` always connect directly, bypassing system and custom proxies. Remote traffic follows **Settings → Network** (`network.toml`: direct, system proxy, or custom proxy).
- **Usage quota**: calls are metered over a rolling one-hour window according to the active intensity tier (`/tier` or the app's system drawer; `ultra` disables the window). User-initiated turns wait when the window is full rather than failing.

## Running the clients

Both clients run on the same Rust runtime (`engine/crates/runtime`), share `$DRAMATIS_HOME` (`saves/`, `endpoints.toml`, `network.toml`, `plugins/`), and can even stay open side by side against the same save.

The corpus is resolved in order: `--folio <path>` (CLI) → `$DRAMATIS_FOLIO` → the path chosen in the app (`<home>/corpus_path`) → the newest `*.folio` in `$DRAMATIS_HOME`.

### Desktop app

```sh
cd ui && pnpm i --frozen-lockfile    # once
pnpm dev                             # terminal 1: Vite dev server on 127.0.0.1:5173
cd engine && cargo run -p dramatis   # terminal 2: debug desktop app
```

Build `ui/dist` with `pnpm build` in `ui/`. Run the Tauri CLI from `engine/bins/dramatis/`, where the app configuration lives. See [development and signing](docs/development.md).

Key capabilities:
- Direct chats, multi-character groups, and a host channel, with side-panel dossiers, source passage inspection, image attachments, optional read-aloud (`tts`), and save management/password encryption.
- Opt-in release check (**Settings → About**, or `/about` in the terminal): queries GitHub Releases at most once per day when enabled and never downloads or installs automatically.
- To preview a pack's localized wording in a plain browser (`pnpm dev` without Rust):
  ```sh
  cd forge && DRAMATIS_PACKS=/path/to/packs ./forge report wording ../ui/wording.local.json --pack <name>
  ```

### Terminal client (`dramatis-cli`)

```sh
cd engine
cargo run --release -p dramatis-cli -- chat                # interactive REPL
cargo run --release -p dramatis-cli -- chat <person>       # jump straight to a direct chat
cargo run --release -p dramatis-cli -- chat --fresh        # temporary throwaway save (kept in RAM/temp, deleted on exit)
```

Useful flags: `--folio <path>`, `--home <dir>`, `--fresh`, `--user <name>`, `--library`, and `--plain` (disable line editing/prompts for piped scripts).

| Command | Action |
| --- | --- |
| `/list [filter]` | List people (`enabled`, `frozen`, `disabled`, `talked`, `never`, `persona`, or name substring) |
| `/talk <person>` · `/host` | Open a direct channel (by ID, name, form, or alias) or switch to the host |
| `/group <p1> <p2> ...` | Start a group channel (`@name` addresses a member; `/members`, `/topic`) |
| `/history [n]` · `/reply <n> <text>` | Show numbered history and reply to message `n` |
| `/forward <n> <person\|host\|fav>` | Forward message `n` to someone or save it to `/fav` |
| `/sources [n]` · `/search <query>` | Inspect cited passages or run a no-LLM retrieval query as the current speaker |
| `/memories [person]` | View/manage memories (`/forget`, `/restore`, `/edit`, `/done`, `/drop`) |
| `/save` · `/password` | Manage saves (`new`, `switch`, `copy`, `rename`, `delete`, `export`, `import`) or toggle SQLCipher encryption |
| `/tier` · `/away [on\|off]` | Adjust hourly usage intensity or pause proactive arrivals |

Run `/help` for the full command list and short aliases. **Enter** inserts a newline (or runs a `/command`); **Alt-Enter** sends (**Ctrl-Enter** on Windows Terminal). **Tab** completes commands, options, names, and saves; **Ctrl-C** cancels a pending turn; **Ctrl-D** or `/quit` exits.

### Corpus inspection & evaluation (`dramatis-cli`)

```sh
cd engine && cargo build --release -p dramatis-cli
./target/release/dramatis-cli --folio <pack>.folio inspect
./target/release/dramatis-cli --folio <pack>.folio search "<query>" --top-k 6
./target/release/dramatis-cli --folio <pack>.folio evaluate --suite evals/structural.queries.jsonl
./target/release/dramatis-cli --folio <pack>.folio bench
```

## Saves and version upgrades

Each save is a single SQLite file at `$DRAMATIS_HOME/saves/<name>.sqlite` (optionally encrypted via SQLCipher; forgotten passwords cannot be recovered). Saves store generated world state only — messages, memories, events, relationships, attachments, and settings — while prompts are reconstructed from current code and the `.folio` at runtime.

Saves created by earlier releases (`1.0.0`–`1.1.1`) must be upgraded offline with `dramatis-migrate` while the app and terminal client are closed:

```sh
cd engine
cargo run --release -p dramatis-migrate -- <save>.sqlite --dry-run      # preview kept/converted/dropped data
cargo run --release -p dramatis-migrate -- <save>.sqlite --in-place     # upgrade in place (keeps <save>.sqlite.bak)
```

Omitting `--in-place` writes `<save>.v2.sqlite` next to the original (or `--out <path>`). Pass `--folio <pack>.folio` to stamp the current pack name and version; encrypted saves prompt for their password and remain encrypted.

## Building corpora (`forge`)

```sh
cd forge
make install                               # Python 3.15 venv + .[zh,tokens]
export DRAMATIS_PACKS=/path/to/rules       # parent directory containing packs/<name>/
export DRAMATIS_PACK=<name>

./forge sync       # network: incremental MediaWiki sync from watermark, followed by build
./forge build      # offline: normalize -> samples -> .folio -> structural evals -> reports
./forge wording    # offline: update wording, credits, holidays & host avatar in place (keeps personas)
```

Artifacts are written outside this repository to `dramatis-artifacts/<pack>/` (override with `--home` or `DRAMATIS_FORGE_HOME`).

1. **Review sync output**: inspect `samples/INDEX.md` (watermark, record deltas, G1–G5 guard summary, markup leak scan, every changed/added/removed page, and per-route boundary samples), then lock counts with `./forge baseline accept` (`baseline show` to diff only).
2. **Synthesize personas**:
   ```sh
   ./forge persona --probe          # test on 5 representative subjects first
   ./forge persona                  # resumable batch run via the `persona` endpoint role
   ./forge persona --stale          # offline: list subjects whose source units changed
   ```
   Raw model replies are cached under `persona/raw/`; after `forge build` recreates `<pack>.folio`, re-running `./forge persona` restores unchanged personas offline without API calls.
3. **Individual reports**: `./forge report samples | figures [--show | --check <dir>] | coverage | attribution [--editors] | inspect <title> | wording <out.json>`.

## Extending dramatis

- **Write a corpus pack**: see [docs/corpus-packs.md](docs/corpus-packs.md) and the self-contained reference pack in `forge/tests/toypack/packs/toy/__init__.py`.
- **Write a plugin**: see [docs/plugins.md](docs/plugins.md) and copy `examples/plugins/dice/` to add custom tools, prompt lines, tool-output filters, or message observers in any language.

## Licence

Code in this repository is licensed under [Apache-2.0](LICENSE), copyright 2026 [alkalimc](https://github.com/alkalimc). Corpora compiled with `dramatis` are **not** covered by Apache-2.0 — they carry the copyright and licence terms of their source wikis (`./forge report attribution` generates per-page provenance).
