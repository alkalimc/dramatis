# Plugin developer guide

[Client setup](../README.md) · [Development](development.md) · [Corpus packs](corpus-packs.md)

A plugin is an external program that `sermo` starts on demand and talks to over UTF-8 JSON lines (`stdin` / `stdout`). A plugin can:

- append context lines to a user-started turn (`prompt`),
- expose custom tools to the host, to character sessions, or to both (`tool`),
- inspect or rewrite any tool's output before the model reads it (`tool_result`), and
- observe speaker activity (`turn`), provisional text (`message_delta`), posted messages (`message`) and removals (`history`) asynchronously.

The host runs plugins as child processes under your account. Enable only programs you trust. They may receive chat text and tool results. The host keeps credential storage separate from the plugin protocol and bounds how long it waits for replies.

For interactive events, queries, guest dialogue, storage and interface slots, see the [event and callback guide](plugin-exchanges.md).

## Quickstart

Copy the working reference plugin (`examples/plugins/dice/`) into `$SERMO_HOME/plugins/` (default `~/.sermo/plugins/`):

```sh
mkdir -p ~/.sermo/plugins
cp -r examples/plugins/dice ~/.sermo/plugins/dice
# On Windows, edit plugin.toml so command = ["python", "dice.py"]
```

Copying a folder only installs the files. The app reads `plugin.toml` without starting a process. In **Settings → Plugins** turn on `dice`, review the requested access, deselect anything unnecessary, then choose **Allow selected and enable**. Cancelling sends nothing. To try just the dice tool in terminal chat, run

```text
/plugins
/plugins grant dice tool:roll:all
```

`/plugins grant NAME SCOPE...` replaces this plugin's grants. Copy the exact scope IDs from `/plugins`. `/plugins off dice` revokes all of them. The desktop and terminal share one local approval file. See [permission scopes](#permission-scopes).

Ask a character to roll two six-sided dice. With a tool-capable model, the turn can call `dice__roll`.

### Minimal loop in any language

Any language that can read lines from `stdin` and flush lines to `stdout` works:

1. Read one UTF-8 line from `stdin` and parse it as JSON. Exit cleanly when `stdin` closes.
2. If the object has **no `id`**, it is a notification — handle it and write nothing back.
3. Otherwise dispatch on `method` (`initialize`, `event`, `prompt`, `tool`, `tool_result`), write `{"id": <id>, "result": ...}\n` (or `{"id": <id>, "error": {"message": "..."}}\n`), and **flush `stdout` immediately**.
4. Send all diagnostics to `stderr` (`$SERMO_HOME/logs/plugin-<name>.log`), never `stdout`.

## Protocol overview

| Method | Kind | When called | Request `params` | Expected `result` | Limits |
| --- | --- | --- | --- | --- | --- |
| `initialize` | Request | Process start | `{protocol, app, version, plugin, client, capabilities, granted}` | `{}` | 3 s |
| `event` | Request | Approved subscription | `{event, event_id, generation, origin, context, payload}` | `{}` after any callbacks | 8 callbacks under the request deadline |
| `prompt` | Request | User starts a turn | `{text, context}` | `{"lines": ["..."]}` | 5 lines × 400 chars per plugin, 1,500 total |
| `tool` | Request | Model calls `<plugin>__<tool>` | `{tool, arguments, context}` | `{"output": "..."}` | 8,000 chars |
| `tool_result` | Request | Tool returns | `{tool, arguments, output, context}` | `{}` or `{"output": "..."}` | 8,000 chars |
| `turn` | Notification | Activity changes | `{state, context}` | No reply | No wrap-up |
| `message_delta` | Notification | Visible text streams | `{id, index, delta, truncated, context}` | No reply | 8,000 chars per piece |
| `message` | Notification | Local agent posts a message | `{id, text, truncated, service, at, context}` | No reply | 8,000 chars |
| `history` | Notification | Removal or rewind | `{kind, id or from, context}` | No reply | IDs only |

The host rejects requests over **48 KiB** before sending them. Replies over **64 KiB** or containing invalid UTF-8 fail the call. Use a single line of UTF-8 JSON per message and flush after each reply.

## Directory layout and manifest (`plugin.toml`)

Each plugin lives in `$SERMO_HOME/plugins/<name>/` (dot-prefixed folders are ignored; directory changes are rescanned every second):

```text
plugins/
  enabled.toml          # local approvals, never shipped with a plugin
  dice/
    plugin.toml         # manifest (max 64 KiB)
    dice.py             # executable or script
```

```toml
name = "dice"                         # [a-z0-9][a-z0-9-]*, 1..32 chars; must match folder name
version = "0.1.0"
description = "Shown in Settings."
protocol = 1                          # must be 1
command = ["python3", "dice.py"]      # argv (no shell); each arg <= 512 bytes
hooks = ["prompt", "tool_result", "message"]
# Optional top-level keys, before the first [[tools]] table:
# packs = ["toy"]                    # exact pack names, omit for all
# extension = "voice"                # request one pack namespace
# channel_members = true             # request the channel roster on synchronous calls
# state_version = 1                  # request portable preferences at this schema
timeout_ms = 1000                     # per-call timeout; default 1000, clamped to 50..5000

[[tools]]                             # optional, up to 8 tools per plugin
name = "roll"                         # [a-z][a-z0-9_]*, 1..32 chars, no trailing "_", no "__"
description = "Roll dice for the user."   # required, <= 1000 chars
audience = "all"                      # "all" (default) | "host" | "persons"

[tools.parameters]                    # optional JSON Schema object; defaults to empty object
type = "object"
required = ["sides"]

[tools.parameters.properties.sides]
type = "integer"
description = "Sides on each die."
```

Manifest rules:

- **`command` resolution**: runs with the plugin directory as working directory. If `command[0]` contains a path separator (`./run.sh`, `.venv/bin/python`), it is resolved inside the plugin directory and may not traverse outside it (`..` and rooted paths are rejected). Otherwise `command[0]` is looked up on `PATH`.
- **Static tool declaration**: tools live in `plugin.toml` rather than in `initialize` so Settings can display a plugin's capabilities before starting it and conversation tool lists never depend on a live child process.
- The optional `packs` filter applies to **all** subscriptions and tools. The host checks it during tool discovery, dispatch and notification delivery. An omitted filter permits any corpus. An empty list, a blank entry, unknown manifest or tool keys, unknown hooks and invalid names fail validation. Arbitrary schema keys belong inside `tools.parameters`.
- `extension` selects one [pack namespace](corpus-packs.md#extension-data). Multiple implementations may use the same namespace. Selection alone neither enables the plugin nor makes any request. With no required schema, missing data leaves ordinary hooks and tools usable.
- Settings shows subscriptions and tool names without starting a process. A changed manifest is reread on the next scan. Before sending data under the new manifest, the host starts a fresh process.

### Permission scopes

Describe your plugin's purpose in `description`. The host derives its requests from hooks, tools and optional fields, so the declaration and dispatch cannot disagree. Chat requests carry speaker, session, channel ID and public pack context. Lifecycle events can omit channel and speaker. A program still runs under your account. These controls limit what the host sends and accepts. They do not sandbox the process.

| Manifest declaration | Approval ID | Access |
| --- | --- | --- |
| `hooks = ["message"]` | `hook:message` | Posted text including user messages, timestamps and IDs |
| `message_delta` | `hook:message_delta` | Visible streaming text |
| `turn` | `hook:turn` | Speaker activity including tool names and failure categories |
| `history` | `hook:history` | Message removal and rewind boundaries |
| `prompt` | `hook:prompt` | User input and the ability to append prompt lines |
| `tool_result` | `hook:tool_result` | Tool names, arguments, outputs and the ability to replace output |
| `[[tools]]` | `tool:NAME:AUDIENCE` | Offer that tool and receive its arguments for `host`, `persons` or `all` |
| `channel_members = true` | `channel_members` | Include participant IDs on requests |
| `extension = "voice"` | `extension:voice` | The public defaults and current speaker's record for that namespace |
| `state_version = 1` | `save_state` | Read and change this plugin's preferences in the current save |

An approval needs at least one event, hook or tool. An upgrade adding a hook, a tool, a different tool audience or an optional data scope needs new consent for that access. Existing approvals remain usable. Settings shows `requested` and `granted` separately and lets users revise grants. A revoked request already delivered to a child cannot be recalled. The host checks approval before queuing data and accepting replies.

`plugins/enabled.toml` stores grants by plugin ID on this computer. A legacy list of names grants no permissions. For example, tool-only access looks like

```toml
[grants]
dice = ["tool:roll:all"]
```

### Portable preferences

Use a positive `state_version` up to 65535 with at least one event, synchronous request hook or tool. With `save_state` granted, the host adds `params.state` to `prompt`, `tool` and `tool_result` requests. Notifications never read the database. A new save supplies `null`. Existing state looks like

```json
{"version":1,"data":{"appearance":"winter"}}
```

The plugin can migrate an earlier version and return an object in `result.state` alongside its normal reply. The host supplies the current schema version. For example, a tool can return

```json
{"id":9,"result":{"output":"Applied","state":{"appearance":"summer"}}}
```

Omit `result.state` to retain the previous value, or send `null` to clear it. A prompt reply includes `lines`, even if empty. A `tool_result` reply may omit `output` to leave the result unchanged. Missing `params.state` means storage is unavailable. Denied access, a newer schema or unreadable data must leave the old value untouched.

The UTF-8 JSON envelope is limited to 8 KiB per plugin per save. Concurrent changes, a busy database or invalid data can prevent an update. Treat state as optional and check the next request. Local settings, credentials, paths and caches do not belong here. Preferences follow the save through encryption, copying, export and import. Removing a plugin preserves its data, and a missing plugin never prevents a save from opening. Approval never travels with the save.

### Release dependencies

Put the dependencies at the top level, before any tool tables. Omit constraints that the plugin can work without. For example, a controller with resources for two different packs could declare

```toml
requires_app = ">=1.2.0, <2.0.0"
packs = { toy = ">=1.0.0, <2.0.0", sample = "=3.0.0" }
extension = "presentation"
extension_versions = [1, 3]
```

- The app range, the pack filter and the extension requirement must all match. Entries within the pack map are alternatives. Choose either the map or the simple list `packs = ["toy"]`. The list works even for a legacy pack without a release number. A map entry requires a parseable release.
- Plugin ranges follow Cargo SemVer requirements. Use `=1.2.0` for exactly that release. Bare `1.2.0` means `^1.2.0`. A comma means both comparisons must hold. Prereleases need a matching prerelease comparator. The plugin's own `version` is descriptive. The JSON Lines protocol is checked separately.
- An optional `extension` only selects public data. Adding `extension_versions` requires that namespace and one of the listed positive schema numbers. Missing per-person data is still allowed. If your plugin uses local resources only, omit both fields.
- Settings exposes the saved preference as `enabled`, a temporary dependency mismatch as `inactive` (`code`, `subject`, `required`, `actual`), a bad manifest as `problem` and a process failure as `status`. Incompatible plugins receive no hooks, notifications or tool calls. On the next compatible corpus the user's switch applies automatically. A broken update can still be switched off.
- Issue codes are `app`, `no_pack`, `pack`, `pack_version` and `extension`. A missing actual version is `null`. Render a generic dependency warning for unknown codes.
- Compatibility is evaluated against each opened corpus. Reopen the corpus after replacing its file. Neither a pack nor a save installs or runs a plugin by naming it.

## Process lifecycle, wire format, and environment

The engine starts an enabled plugin on the first event, hook or tool call that needs it. Calls to a single process run one at a time. Each pipe has a bounded queue of 16 entries.

The four-second limit applies independently to each `prompt` invocation and each `tool_result` invocation. All plugins handling that invocation share its deadline, including the wait for a busy plugin, the startup handshake and the reply. Unused time does not carry over to the next hook. A direct `tool` request has an overall deadline of three seconds plus `timeout_ms`. Its reply is still limited to `timeout_ms` after startup.

### Handshake

The process serves multiple channels and can outlive a save switch. Use the `context` on each call. Unknown response fields can be ignored. Plugins should tolerate additional fields and skip unfamiliar notifications.

Immediately after spawning, the engine sends `initialize` and waits up to **3 seconds**:

```json
{"id": 1, "method": "initialize", "params": {"protocol": 1, "app": "sermo", "version": "1.2.0", "plugin": "dice"}}
{"id": 1, "result": {}}
```

### Requests, errors, and notifications

Reply exactly once with the matching integer `id` and one outcome. A successful reply contains a `result` object, including an empty object when the method has nothing to add. An error reply contains an `error` object with a string `message`. A missing outcome, both outcomes, a mismatched ID or a malformed object fails the call.

Here is one exchange.

```json
{"id": 2, "method": "prompt", "params": {"text":"hello","context":{"session_id":"1","channel":{"id":"4","kind":"direct","persons":["Alice"]},"turn_id":"8","speaker":{"kind":"person","id":"Alice","name":"Alice"},"pack":{"name":"toy","version":"1.0.0","scene_marker":["*","*"]},"extension":null}}}
{"id": 2, "result": {"lines": ["It is raining."]}}
```

If the request fails, send only this reply for that ID.

```json
{"id": 2, "error": {"message": "weather service unavailable"}}
```

Notifications omit `id` and must not be answered:

```json
{"method": "message", "params": {"id":"17","text":"hello","truncated":false,"service":false,"at":"2026-03-05T12:00:00+00:00","context":{"session_id":"1","channel":{"id":"4"},"turn_id":null,"speaker":{"kind":"user"},"pack":{"name":"toy","version":"1.0.0","scene_marker":["*","*"]},"extension":null}}}
```

### Environment variables

The child process starts with a cleared environment containing only:

- System essentials: `PATH`, `PATHEXT`, `SystemRoot`, `SYSTEMROOT`, `TEMP`, `TMP`, `TMPDIR`, `LANG`, `LC_ALL`
- Plugin metadata: `SERMO_PLUGIN_DIR` (absolute path to the plugin folder) and `SERMO_PLUGIN_NAME`. The `DRAMATIS_PLUGIN_` aliases are also set.

User variables (`HOME`, `USERPROFILE`, `PYTHONPATH`, `VIRTUAL_ENV`, `APPDATA`, etc.) are **not** inherited.

## Context

Every method after initialization carries the same `params.context` structure. A tool can run before a single word appears. Associate it with a speaker using this object, even when the channel contains several people.

```json
{
  "session_id": "1",
  "channel": {"id":"4", "kind":"group", "persons":["Alice","Bob"]},
  "turn_id": "8",
  "speaker": {"kind":"person", "id":"Alice", "name":"Alice"},
  "pack": {"name":"toy", "version":"1.0.0", "scene_marker":["*","*"]},
  "extension": {"namespace":"voice","version":1,"defaults":{"locale":"en"},"person":{"profile":"keeper"}}
}
```

- `session_id` is opaque and local to this running client. It changes when the agent is recreated, including on a save switch. Scope transient state by session and channel. Discard it on process restart.
- `channel.id` is always a string. Requests also supply `kind` (`host`, `direct` or `group`) and add `persons` only when `channel_members` is declared and approved. Notifications carry the ID alone.
- `turn_id` identifies one speaker's run from prompt assembly through tools, streaming and completion. Hand-offs get a new ID. A posted user message, an independent post or a history event has `null`. Message IDs may be reused after a rewind.
- `speaker` is the responding character on requests and the event's author on notifications. It is a person as above, `{"kind":"host","name":"Keeper"}`, `{"kind":"user"}` or `null` on history events. Use the pair `(pack.name, speaker.id)` for a person's resource mapping. Only persons have a roster ID.
- `pack` supplies identity, version and the two delimiters for scene descriptions. `extension` is `null` unless the selected namespace is approved, present and valid. Its `person` is `null` when the speaker has no record. Check the namespace's schema version and fall back to local defaults when unsupported. No other speaker's record, persona, file path or executable is provided by this mechanism.

## Choosing hooks

| Use | Subscribe to | Consumer behavior |
| --- | --- | --- |
| Live captions | `message_delta`, `message`, `turn` | Draft by turn, replace with stored text, clear unfinished drafts on failure. |
| Read-aloud | `message` | Skip service notes and users. Pick a local voice from the speaker record. |
| Activity display | `turn` | Show who is thinking or writing without collecting chat text. |
| Transcript mirror | `message`, `history` | Upsert by session, channel and message ID. Invalidate removals and rewinds. |
| Model-selected cues | Declare a tool, optionally add `turn` and `message` | Choose from plugin-owned actions using the supplied speaker. |

For example, the following declaration goes in `plugin.toml`. No engine-specific action or change to a corpus is required.

```toml
[[tools]]
name = "select_cue"
description = "Choose a presentation cue for the current speaker."
audience = "persons"
[tools.parameters]
type = "object"
required = ["cue"]
additionalProperties = false
[tools.parameters.properties.cue]
type = "string"
enum = ["greet", "pause", "idle"]
```

The plugin receives `{"cue":"greet"}` in `params.arguments`. Validate the value locally against the permitted choices for `context.speaker`. A schema guides the model. The host requires a JSON object and the plugin must enforce its semantics. Return a short result promptly and do long-running work separately. A prompt hook may describe the current speaker's allowed subset. Keep the static tool schema stable across speakers in a group. Character sessions using emulated tools omit the tool list, so text observation should work independently of tool calls.

## Hook reference

### `prompt` — append per-turn context lines

Called in plugin name order when the user posts a message that starts a turn (`direct`, `group`, or `host`). Proactive openings, interjections, reminders, and wrap-up turns do not call `prompt`.

- **Params**:
  - `context` includes the intended responder, even though `text` is the user’s question.
  - `text`: user message text (clipped to 8,000 characters)
- **Result**: `{"lines": ["...", "..."]}` (empty array to add nothing).
- **Behavior & limits**:
  - Up to **5 lines** per plugin; control characters are turned into spaces, lines are trimmed and clipped to **400 characters**, and total text across all plugins is capped at **1,500 characters**.
  - Shares a **4-second total wall-clock budget** across all enabled plugins; remaining plugins are skipped once the budget is spent.
  - Lines are appended to the turn's harness entry (alongside the timestamp line), **never** to the conversation's cached prefix, so prompt caching stays intact. These lines live only in the current session cache. A regenerated turn rebuilt from the save can invoke the hook again. Keep any durable plugin data in approved plugin state.

### `tool` — custom model tools

Tools declared under `[[tools]]` appear as `<plugin>__<tool>` (for example `dice__roll`), ordered by plugin name then declaration order. The host checks `audience` (`"host"`, `"persons"` or `"all"`) both when listing tools and when dispatching a call. A guessed tool name cannot bypass that check. Wrap-up turns cannot use plugin tools. The audience setting applies only to that tool. The separate `message` and `tool_result` subscriptions have their own data access.

```json
{"id": 9, "method": "tool", "params": {"tool": "roll", "arguments": {"sides": 6}, "context": {"session_id":"1","turn_id":"8","channel":{"id":"4","kind":"direct","persons":["Alice"]},"speaker":{"kind":"person","id":"Alice","name":"Alice"},"pack":{"name":"toy","version":"1.0.0","scene_marker":["*","*"]},"extension":null}}}
{"id": 9, "result": {"output": "4 (total 4)"}}
```

- `params.tool` is the local name (`"roll"`, without `<plugin>__`).
- `result.output` is required and clipped to **8,000 characters**.
- Returning `{"error": {"message": "..."}}` surfaces a graceful tool refusal (clipped to 300 characters) to the model without counting as a process crash. Other failures use the pack’s generic unavailable message.
- **Prompt-cache note**: tool schemas live in the conversation segment's cached prefix. Enabling or disabling a plugin that declares `[[tools]]` rolls active conversations over on their next turn (summarizing the old segment once before starting a fresh cache). Plugins without `[[tools]]` never trigger rollover.

### `tool_result` — inspect or rewrite tool outputs

Called in plugin name order after any built-in or plugin tool finishes (except during wrap-up turns), before the model sees the output. Each plugin receives the output left by the previous one.

- **Params**:
  - `tool`: full tool name as called by the model (e.g. `"search"` or `"dice__roll"`)
  - `arguments`: parsed JSON object, or raw string (clipped to 8,000 characters) if malformed
  - `output`: tool output text (clipped to 8,000 characters)
  - `context` identifies the speaker who called the tool.
- **Result**: `{}` to keep `output` unchanged, or `{"output": "replacement text"}` (clipped to 8,000 characters).
- **Limits & care**: shares a **4-second total budget** across plugins per tool call. Be careful not to strip citation markers such as `[#u12]` from retrieval outputs if you want characters to cite sources.

### Turn and message notifications

- `turn` sends `state.kind` as `thinking`, `writing`, `tool` (with `state.name`), `done` or `failed` (with `state.reason`, including `cancelled`). Thinking and writing may recur. A turn can end without a posted message. The host never sends hidden wrap-up activity.
- `message_delta` follows the same provisional text as the UI after its streaming filters. Append `delta` in ascending `index` order starting at 1 for this turn. A gap or `truncated: true` means the preview is incomplete. The model's raw response and hidden reasoning are excluded.
- `message` gives the authoritative text for `id`, limited to 8,000 characters, with `truncated`, `service` and ISO-8601 `at`. Replace the draft instead of appending twice. Service notes, user posts and other standalone messages can arrive without deltas. Attachments are excluded.
- `history` carries `kind: "removed"` with `id` for one removed message, or `kind: "rewound"` with `from` for that ID and every later message on this channel. Compare decimal IDs numerically. A failed regeneration can restore a removed message via `message`.

Notifications originate from this client's agent. They do not replay previous messages or mirror another client's save refresh. One FIFO preserves notification order. A synchronous tool request can overtake a queued notification. Cancellation cannot retract a request already submitted to a worker. Use the pair of `session_id` and `turn_id` to ignore late cues after a turn ends.

Delivery is best effort. The shared queue holds 256 items and each process pipe holds 16. Deltas occupy at most three quarters of either output queue, reserving room for final messages. Expire stale indicators locally if notifications are lost.

## Failure handling and security

- **Process faults** include startup failure, a missed response deadline, a broken pipe, malformed protocol data and oversized lines. The host discards the process and can start another on the next call. After three consecutive process faults it stops the plugin until the user toggles it off and back on in Settings.
- **A busy process** can outlast a waiting caller's deadline. That caller skips the result. Expiring while waiting for the process lock does not count as a process fault.
- **An explicit error** indicates that the process answered. It resets the consecutive fault count. A failed prompt contributes no text. A failed output filter preserves the previous result. Only an explicit tool refusal can send the plugin's explanation to the model.
- **Account permissions** apply to plugins. The host limits inherited environment variables and supplies no API credentials through the protocol. A child still runs with the user's filesystem and network permissions. Keep secrets out of message text, tool output and diagnostics.
- **Data access** depends on the declared hooks. `prompt`, `message_delta` and `message` receive chat text. `turn` exposes speaker activity and tool names. `history` exposes changed IDs. `tool_result` receives arguments and outputs, potentially including passages and memories. A plugin with no events, hooks or tools stays idle. The same foreground scope applies to all three.

## Rust integration

External plugin authors need only the JSON Lines protocol above. Within the engine, `runtime` creates one `plugin::Host`. The application receives `plugin_api::Settings` for listing and enabling plugins. The agent receives `plugin_api::Hooks` for conversation operations. `plugin-api` carries declarations and result types. `plugin` owns the process lifecycle and wire protocol. Blocking requests run on workers, and message notifications are queued.

From the product root, use these checks after changing the protocol or integration.

```sh
cargo test --locked --manifest-path engine/Cargo.toml -p plugin -p plugin-api
cargo test --locked --manifest-path engine/Cargo.toml -p agent --test plugins
```

The Cargo workspace requires `engine/core`. The [portable checks](development.md#portable-checks) also cover the plugin interface and host without the shared source repositories.

## Practical tips and debugging

- **Unbuffered UTF-8 stdio**: buffered `stdout` is the #1 cause of timeouts. Always flush after writing each line. In Python, call `sys.stdin.reconfigure(encoding="utf-8")` and `sys.stdout.reconfigure(encoding="utf-8")` at startup so Windows does not default to a legacy code page.
- **Virtual environments & local binaries**: because `HOME` and `VIRTUAL_ENV` are stripped, point `command` directly at a relative interpreter inside your plugin directory (e.g. `[".venv/bin/python", "main.py"]` on Unix or `[".venv/Scripts/python.exe", "main.py"]` on Windows) and resolve data files through `os.environ["SERMO_PLUGIN_DIR"]`.
- **Windows commands**: Python is usually `python` rather than `python3` on `PATH`; child processes launch with `CREATE_NO_WINDOW` so no console window flashes.
- **Smoke-test from a shell**: pipe lines directly into your script before enabling it in the app:

  ```sh
  printf '%s\n%s\n' \
    '{"id":1,"method":"initialize","params":{"protocol":1,"app":"sermo","version":"1.2.0","plugin":"dice"}}' \
    '{"id":2,"method":"tool","params":{"tool":"roll","arguments":{"sides":6,"count":2},"context":{"session_id":"1","turn_id":"8","channel":{"id":"4","kind":"direct","persons":["Alice"]},"speaker":{"kind":"person","id":"Alice","name":"Alice"},"pack":{"name":"toy","version":"1.0.0","scene_marker":["*","*"]},"extension":null}}}' \
    | python3 examples/plugins/dice/dice.py
  ```

- **Logs and reference tests**: check `$SERMO_HOME/logs/plugin-<name>.log` (reset on each process start). For edge cases, read `examples/plugins/dice/` alongside the integration suites in `engine/crates/plugin/tests/hooks.rs` and `engine/crates/agent/tests/plugins.rs`.
