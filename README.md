# Sermo · Character chat and memory

Talk to characters one-to-one or in groups. Each speaker draws on their own source material and the memories they can see. Open a cited passage to read the original, or browse the library locally without a model. One Sermo executable opens a window from the desktop or a full-screen chat from your terminal. Both interfaces share saves, settings and a Rust engine.

Sermo Forge uses the Origo compiler to turn MediaWiki revisions into a portable SQLite `.folio`. Corpus packs supply the site rules and character prompts. Conversations and relationships stay in separate saves.

The name comes from Latin *sermō*, conversation. In [Virgil’s *Aeneid* 1.748–756](https://dcc.dickinson.edu/vergil-aeneid/vergil-aeneid-i-723-756), Dido spends the night in conversation and asks her guest to tell his story from the beginning.

| Start here | What you need |
| --- | --- |
| [Inspect a corpus](#corpus-inspection--evaluation) | Sermo and a `.folio`. Lexical search runs locally. |
| [Chat on desktop or in a terminal](#running-the-clients) | A corpus and a [configured endpoint](#endpoints-and-api-keys) |
| [Compile a corpus](#building-corpora-forge) | A [corpus pack](docs/corpus-packs.md) and the forge |
| [Write a plugin](docs/plugins.md) | An executable that speaks JSON Lines |
| [Read or change the code](#read-the-code) | A browser or a plain clone of this repository |
| [Build from source](#source-checkout) | Git access to the pinned sources and the relevant toolchains |
| [Develop and test](docs/development.md) | Module ownership, dependency checks and contract tests |

## Upgrading from Dramatis

Use `sermo` for both interfaces. For scripts previously invoking `sermo-cli`, change the executable name to `sermo` and keep the arguments. The migration tool and Forge remain separate as `sermo-migrate` and `sermo-forge`. Existing releases and their packaged executables keep their original names.

New installations default to `~/.sermo`. If only `~/.dramatis` exists, Sermo uses it in place. The desktop and terminal clients also check the previous configuration directory for the home pointer when the new directory is absent. On macOS, the desktop and terminal clients rename legacy `dramatis` keychain items to `sermo` in place when checking or using them. An existing `sermo` entry takes priority. The bundle identifier stays the same. The `.folio` and save formats are unchanged by the rename.

Use `SERMO_HOME`, `SERMO_CONFIG` and `SERMO_FOLIO` for new setups. The corresponding `DRAMATIS_` settings remain fallbacks. For a relocated home, pass `--endpoints` to Forge or set `SERMO_HOME` explicitly. Update external packs to import `sermo_forge`. Plugins that check the client name should accept `sermo` in the [initialization message](docs/plugins.md#handshake).

## Read the code

To follow a message, start with the [command](engine/crates/api/src/commands.rs), then trace [chat dispatch](engine/crates/application/src/engine/chat.rs), the [agent bridge](engine/crates/agent-bridge/src/port.rs), [turn execution](engine/crates/agent/src/flows.rs) and [prompt assembly](engine/crates/prompt/src/assemble.rs). All five are in this repository.

- **Storage** — [world state](engine/crates/world/src/) and [save files](engine/crates/save-store/src/).
- **Clients** — [terminal session](engine/bins/sermo-cli/src/chat/session.rs) and [desktop bindings](engine/bins/sermo/src/lib.rs).
- **Extensions** — [plugin host](engine/crates/plugin/src/) and [an example plugin](examples/plugins/dice/).

For a local copy, start here. The [portable checks](docs/development.md#portable-checks) cover eight Rust crates without any private checkouts. Omit `--depth 1` for full history.

```sh
git clone --depth 1 https://github.com/alkalimc/sermo-chat.git
cd sermo-chat
python3 engine/check_architecture.py --manifests-only
```

## Source checkout

If you already have a client binary and a corpus, go straight to [running the clients](#running-the-clients). For development, add only the sources your task needs. Run the relevant row from the root of the plain clone above. Each submodule currently requires read access.

| Task | Additional sources | First check |
| --- | --- | --- |
| Terminal-only build | `git submodule update --init -- engine/core` | `cd engine && cargo test --locked -p sermo-cli` |
| Forge | `git submodule update --init -- forge/compiler` | `make -C forge install` |
| Combined desktop and terminal client | `git submodule update --init -- engine/core frontend` | [Desktop development](docs/development.md#forge-and-ui) |

For browser-only UI work, clone [sermo-ui](https://github.com/alkalimc/sermo-ui) alone. For a complete product checkout in one step, use this command in a new directory.

```sh
git clone --recurse-submodules https://github.com/alkalimc/sermo-chat.git
cd sermo-chat
```

To expand an existing clone to the full product or refresh all sources after switching revisions, run these commands at the product root. Check for local edits inside the submodules first.

```sh
git submodule update --init --recursive -- .
git submodule status --recursive
```

| Source repository | Location | Used by |
| --- | --- | --- |
| [origo-engine](https://github.com/alkalimc/origo-engine) | `engine/core` | Rust workspace, including the clients and migration tool |
| [origo-compiler](https://github.com/alkalimc/origo-compiler) | `forge/compiler` | Forge development, installation and packaging |
| [sermo-ui](https://github.com/alkalimc/sermo-ui) | `frontend` | Desktop resources, browser preview and cross-language checks |

Git records the exact commits in the product tree. Each private source repository requires read access until it becomes public. The same checkout commands work after publication. A ZIP of the product repository alone omits submodule contents. Builds use source directly and need no prebuilt project libraries. Without access to the submodules you can still run the [portable checks](docs/development.md#portable-checks).

## Requirements

On macOS, run `brew bundle` at the product root. On other platforms, install the tools needed for your component.

- **Engine** uses Rust 1.100+ and a native build toolchain. SQLCipher builds OpenSSL from source and needs Perl and the platform build tools.
- **Desktop** targets Apple Silicon on macOS 13+ and x64 Windows 10/11 with WebView2. Use Node 26 (26.15.1 or later in the 26 series) and pnpm 12.30.1 as specified in `frontend/ui/.node-version` and `frontend/ui/package.json`.
- **Forge** uses Python 3.15 and [uv](https://docs.astral.sh/uv/). The terminal client, migration tool and Forge run independently of the desktop webview.
- **Chat** uses a `.folio` and a configured model endpoint. You can search and inspect the corpus locally without a model.

## Endpoints and API keys

Both Sermo interfaces and `forge persona` share `$SERMO_HOME/endpoints.toml` (default `~/.sermo/endpoints.toml`). Store each profile's API key in **Settings → Endpoints**. The client writes it to the OS keychain under service `sermo` and account `profile.<name>`. Leave keys out of the TOML file.

```toml
[[profile]]
name = "example"
base_url = "https://api.example.com/v1"
wire_api = "/v1/chat/completions"  # "/v1/chat/completions" | "/v1/responses" | "anthropic"

[[profile.model]]
id = "model-a"
context_window = 128000          # token ceiling before rolling a conversation segment
forced_tool = true               # honours forced tool_choice
native_tools = true              # false for a model that only reads text
billing = "token"                # "token" (default) | "request" (flat fee per call)
price_in = 1.0                   # relative cost weights
price_out = 4.0
vision = true                    # false sends text placeholders instead of images
# Optional: price_in_cached, price_in_cache_write, cache_min_prefix,
#           cache_breakpoints, max_image_bytes

[roles]
chat = { profile = "example", model = "model-a" }       # character turns, optional reasoning field
host = { profile = "example", model = "model-a" }       # optional; defaults to chat
persona = { profile = "example", model = "model-a" }    # required for `forge persona`
# tts = { profile = "example", model = "tts-1" }
```

Choose `chat` (Chat Completions), `responses` or `anthropic` for conversation. Choose `models` to list models using the selected interface’s authentication. Listing leaves the chat route unchanged. Enter your own base URL for any provider, including local servers. Existing files using `chat`, `responses` or `messages` still load. Saving writes the new names.

### Choosing a tool mode

Set **Native** or **Text** on each model in Settings → Endpoints. The desktop and terminal clients read the same `native_tools` option. An omitted setting defaults to Native. The endpoint's connection test checks a plain reply. Test a tool by asking the host to find someone by topic, then open the source for one recommendation.

| Mode | Request | Result |
| --- | --- | --- |
| Native | Provider tool definitions and typed calls | Provider tool result messages |
| Text | A compact menu generated from the same schemas and one `action` JSON object per step | A `tool_result` message that carries data in ordinary text |

Both modes use the same argument validation, permissions, plugins, action cards and conversation log. Switching modes replays existing calls in the selected format. Text mode checks each complete reply before displaying it. A failed call never triggers an automatic switch. `forced_tool` independently describes whether the endpoint can force a particular tool during wrap-up. With Text, the model can write a plain JSON summary without a structured-output API.

The local `search` tool takes a `query`, an optional list of `persons` and an optional `limit` from 1 to 8. Results include a title, source, snippet and stable passage `id`. Use `get_chunk` with that id and optionally `neighbours` to read the passage in context. `find_people` accepts a `query` and keeps the previous `topic` spelling for compatibility. These searches use the installed corpus. A character's search can also return memories visible in that conversation.

For example, the same lookup uses the following arguments in either mode. Native mode passes the name and arguments to the provider. Text mode sends one complete action at a time.

```text
action
{"name":"search","arguments":{"query":"harbour lights","limit":2}}
```

After reading the previews, use the actual passage id from the selected result. Here it is `log:42`.

```text
action
{"name":"get_chunk","arguments":{"id":"log:42","neighbours":1}}
```

Use the passage's `citation` such as `[#log:42]` in the answer. An `in_context` result means the body is already in this conversation. Personal memories have no openable passage id. To ask who might know more, the host can call `find_people` with the same query.

### Conversations and sources

In a direct chat, expand **Open plans** for a draft follow-up or to confirm that an agreement is complete or dropped. Both choices stop reminders without sending a message. The nearest deadline has priority when a new conversation segment opens. Asking about an earlier shared experience draws on visible memories. Ask for sources explicitly to search the corpus.

Select a message search result or a quote to load older messages and jump to the original. After following a quote, return to the reply in one step.

In the desktop app, select a passage to start a question about its topic. You can also ask another person independently from the forward panel. The new draft carries only your question. Review the attributed copy before sending a forward. Open someone's profile to revisit a shared event or a pending plan.

In a group, explicit mentions choose the first speakers in order. A quoted reply selects its author when there are no explicit mentions. A guest invited for a single answer receives the current question, their role and general context. The guest leaves after that answer. A group host keeps its tool work separate from the conversation and cannot browse private chats there.

- **Network settings** control remote connections. Choose direct, system proxy or custom proxy in **Settings → Network**. Connections to `localhost`, `127.0.0.1` and `::1` bypass proxies.
- **Usage quotas** apply over a rolling one-hour window according to the active intensity tier. Select a tier with `/tier` or the app's system drawer. The `ultra` tier disables the window. User-initiated turns wait when the window is full.

## Running the clients

Open **Sermo** from Finder or the Start menu for the desktop app. Run the same executable directly in a terminal to start chat. On macOS, for example, run `/Applications/Sermo.app/Contents/MacOS/sermo`. On Windows, run `.\sermo.exe` from the installation directory. The examples below assume the executable is on your `PATH`.

| Invocation | Result |
| --- | --- |
| `sermo` | Chat when connected to a terminal, otherwise the desktop window |
| `sermo --gui` | Open the window from a shell |
| `sermo chat` or `sermo --tui` | Always select terminal chat. Piped input works even without a terminal. |
| `sermo --folio my.folio` | Start terminal chat with the specified corpus |
| `sermo --help` | List terminal commands including offline inspection and search |

Each client starts its own instance of the [shared runtime](docs/development.md#module-ownership). Both can open the same save. Some operations such as changing a save password require exclusive access. The home directory contains `saves/`, `endpoints.toml`, `network.toml` and `plugins/`. Set `SERMO_HOME` to override the folder selected in the app or the default `~/.sermo`.

For chat, the CLI checks `--folio` first. Both clients then look for `SERMO_FOLIO`, the path saved in `<home>/corpus_path` and finally the newest `*.folio` in the home directory. For inspection and evaluation pass `--folio` or set `SERMO_FOLIO` explicitly.

### Desktop app

For a development build, start the web client from the product root.

```sh
cd frontend/ui
pnpm install --frozen-lockfile
pnpm dev
```

Open [the browser preview](http://127.0.0.1:5173/?view=direct&theme=dark) for sample conversations held in memory. To use the desktop host, leave Vite running and open a second terminal at the product root.

```sh
cargo run --locked --manifest-path engine/Cargo.toml -p sermo -- --gui
```

The desktop client supports direct and group chats, a host channel, dossiers, source passages, images, optional read-aloud and save management. **Settings → About** controls the optional daily GitHub release check. Updates are installed manually. See [development and signing](docs/development.md) to build a bundle and [pack wording](docs/corpus-packs.md#fast-wording-refresh-forge-wording) to preview translations.

### Terminal client

Set `SERMO_FOLIO` explicitly for a fresh session.

```sh
sermo
sermo chat --library
sermo chat --fresh
```

For a terminal-only build without UI sources or a webview, run `cargo build --locked --manifest-path engine/Cargo.toml --release -p sermo-cli` from the product root. Use `engine/target/release/sermo-cli chat` to start it.

Pass a person's ID, name or alias after `chat` to open their channel. `--library` skips model calls. `--fresh` creates a temporary home with copies of the network and parameter settings and removes it on normal exit. It reads existing endpoint settings from the original home in read-only mode so changes to credentials remain visible. Use `--home` for a persistent alternate directory. Use `--user` to set your display name and `--plain` to disable line editing for piped input.

| Command | Action |
| --- | --- |
| `/list [filter]` | List people (`enabled`, `frozen`, `disabled`, `talked`, `never`, `persona`, or name substring) |
| `/talk <person>` · `/host` | Open a direct channel (by ID, name, form, or alias) or switch to the host |
| `/group <p1> <p2> ...` | Start a group channel (`@name` addresses a member; `/members`, `/topic`) |
| `/history [n]` · `/reply <n> <text>` | Show numbered history and reply to message `n` |
| `/regen` | Replace the latest reply. **Ctrl+C** during generation restores the original reply. |
| `/forward <n> <person\|host\|fav>` | Forward message `n` to someone or save it to `/fav` |
| `/sources [n]` · `/search <query>` | Inspect cited passages or run a no-LLM retrieval query as the current speaker |
| `/memories [person]` | View/manage memories (`/forget`, `/restore`, `/edit`, `/done`, `/drop`) |
| `/save` · `/password` | Manage saves (`new`, `switch`, `copy`, `rename`, `delete`, `export`, `import`) or toggle SQLCipher encryption |
| `/tier` · `/away [on\|off]` | Adjust hourly usage intensity or pause proactive arrivals |

When both input and output are terminals, `chat` opens a full-screen messenger. At 80 columns and above the conversation list stays visible. On smaller screens open it with **Ctrl+B**. Click a row or use the arrow keys and **Enter**. The mouse wheel and **PgUp / PgDn** scroll. **Esc** returns from a passage to the results or closes a panel.

| Shortcut | Full-screen action |
| --- | --- |
| **Ctrl+B** / **F2** · **Ctrl+P** / **F3** | Filter chats or people. **Alt+Enter** on a person opens their profile. |
| **Ctrl+F** | Search the corpus. **Tab** switches between passages and saved conversations. **Enter** searches, then opens the selected hit. |
| **Ctrl+K** · **F1** | Filter quick actions or read the shortcuts and slash commands. |
| **Ctrl+R** | Select a recent message. **Enter** starts a quoted reply. **Ctrl+S** in this list saves the selected message to Favorites. |
| **Enter** · **Ctrl+S** | In a chat or Favorites, **Enter** inserts a newline or runs a slash command. **Ctrl+S** or **Alt+Enter** sends. In library mode, type a query and press **Enter** to search locally. |
| **Tab** · **↑ / ↓** | Complete commands, options, names and saves. Choose a suggestion with the arrows and **Enter**. Outside completion, the arrows recall previous inputs. |
| **Ctrl+T** | Switch light and dark themes for this session. Set `NO_COLOR=1` to use terminal colors. |
| **Ctrl+C** · **Ctrl+D** | Cancel a pending turn or clear the draft. **Ctrl+D** or `/quit` exits. |

The timeline shows the last 60 messages. Use `/history [n]` to request more. Drafts and input history stay in memory per conversation and are cleared when changing saves. The familiar scrolling editor is available with `chat --line` and uses **Alt+Enter** to send. Piped input and `--plain` read one line per command or message.

### Corpus inspection & evaluation

Set the paths to your corpus and evaluation suite.

```sh
export SERMO_FOLIO=/path/to/mywiki.folio
sermo inspect
sermo search "query terms" --top-k 6
sermo evaluate --suite /path/to/evals/structural.queries.jsonl
sermo bench
```

Search defaults to local Auto ranking. On normalized Jieba corpora it combines word and overlapping bigram matches for Chinese questions, while preserving alias filters and title navigation. Chat and the library share an in-memory cache built in the background. During warm-up they can still search the original FTS5 index. The standalone search command prepares the cache on demand, which can add several seconds. Use `search "query terms" --mode lexical` for the FTS5 baseline.

## Saves and version upgrades

Each save is a SQLite file in `$SERMO_HOME/saves/`. SQLCipher encryption is optional. Keep the password safe because it cannot be recovered. Format 11 keeps the transcript, attachments, model summaries, memories, relationships, events, settings and session data. The prompt, tool definitions and raw model requests live only in memory. Reopening a chat uses the installed corpus and current tools even if the pack version has stayed the same.

The reader skips optional fields it does not understand. An incompatible database layout still requires conversion. A withdrawal leaves the transcript readable but prevents earlier messages and summaries in affected chats from being used to rebuild model context. Earlier formats lack withdrawal timestamps, so conversion applies this precaution to all existing messages in those chats.

Close both clients before migrating older saves, including format 10. Preview the conversion with `--dry-run` and review the summary first. The second command writes a separate `.v2.sqlite` file by default.

```sh
save=/path/to/my-save.sqlite
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo-migrate -- "$save" --dry-run
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo-migrate -- "$save"
```

Use `--out` for a specific destination. For an in-place conversion, `--in-place` retains the original with a `.bak` suffix. Add `--folio` to stamp the current pack name and version. Encrypted saves prompt for their password and remain encrypted. The original file or backup may still contain old prompts.

## Building corpora (`forge`)

The checkout includes the host and pins the shared compiler. From the product root, initialize the submodules as described in [Source checkout](#source-checkout), then point the wrapper at your pack.

```sh
cd forge
make install
export SERMO_PACKS=/path/to/rules       # directory containing packs/mywiki/
export SERMO_PACK=mywiki
./forge sync --dry-run
./forge sync                              # fetch changes and build the corpus
```

Forge looks for an existing `sermo-artifacts/` directory in the workspace. If it finds none, it writes to `sermo-artifacts/<pack>/` next to the product checkout. Override this location with `--home` or `SERMO_FORGE_HOME`.

1. Review `samples/INDEX.md` for changes, guard results, markup leaks and sample pages. Compare counts with `./forge baseline show` before accepting them with `./forge baseline accept`.
2. Run `./forge build` for offline changes to parser rules. Use `./forge wording` to update wording, credits, holidays and the host avatar in place while preserving personas.
3. For packs with personas, use `./forge persona --stale` to review changed source units offline. `./forge persona --probe` samples five subjects and `./forge persona` runs the full batch. Both can incur charges at the configured `persona` endpoint. The generator caches raw replies under `persona/raw/` and can restore unchanged personas after a rebuild.
4. Inspect the available reports with `./forge report --help`.

## Extending Sermo

- **Write a corpus pack** using the [pack guide](docs/corpus-packs.md) and the [toy pack](forge/tests/toypack/packs/toy/__init__.py).
- **Write a plugin** using the [plugin guide](docs/plugins.md) and the [dice example](examples/plugins/dice/). Plugins can add tools, prompt lines and output filters, or observe speaker activity, live text and history changes. Each hook receives a [shared context](docs/plugins.md#context) with optional [pack data](docs/corpus-packs.md#extension-data).

## Licence

Code in this repository is licensed under [Apache-2.0](LICENSE), copyright 2026 [alkalimc](https://github.com/alkalimc). The pinned source projects carry their own `LICENSE` files. Include `frontend/docs/lucide-LICENSE.txt` when distributing the UI. Compiled corpora retain the terms of the source material. Run `./forge report attribution` for per-page provenance.
