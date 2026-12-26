# Plugin developer guide

[Client setup](../README.md) · [Development](development.md) · [Corpus packs](corpus-packs.md)

A plugin is an external program that `sermo` starts on demand and talks to over UTF-8 JSON lines (`stdin` / `stdout`). A plugin can:

- append context lines to a user-started turn (`prompt`),
- expose custom tools to the host, to character sessions, or to both (`tool`),
- inspect or rewrite any tool's output before the model reads it (`tool_result`), and
- observe every posted message asynchronously (`message`).

The host runs plugins as child processes under your account. Enable only programs you trust. They may receive chat text and tool results. The host keeps credential storage separate from the plugin protocol and bounds how long it waits for replies.

## Quickstart

Copy the working reference plugin (`examples/plugins/dice/`) into `$SERMO_HOME/plugins/` (default `~/.sermo/plugins/`):

```sh
mkdir -p ~/.sermo/plugins
cp -r examples/plugins/dice ~/.sermo/plugins/dice
# On Windows, edit plugin.toml so command = ["python", "dice.py"]
```

Plugins start **disabled**. Enable `dice` in **Settings → Plugins** in the desktop app, or create `~/.sermo/plugins/enabled.toml` if you only use the terminal client:

```toml
enabled = ["dice"]
```

Ask a character to roll two six-sided dice. With a tool-capable model, the turn can call `dice__roll`.

### Minimal loop in any language

Any language that can read lines from `stdin` and flush lines to `stdout` works:

1. Read one UTF-8 line from `stdin` and parse it as JSON. Exit cleanly when `stdin` closes.
2. If the object has **no `id`**, it is a notification (`message`) — handle it and write nothing back.
3. Otherwise dispatch on `method` (`initialize`, `prompt`, `tool`, `tool_result`), write `{"id": <id>, "result": ...}\n` (or `{"id": <id>, "error": {"message": "..."}}\n`), and **flush `stdout` immediately**.
4. Send all diagnostics to `stderr` (`$SERMO_HOME/logs/plugin-<name>.log`), never `stdout`.

## Protocol overview

| Method | Kind | When called | Request `params` | Expected `result` | Limits |
| --- | --- | --- | --- | --- | --- |
| `initialize` | Request | Process start | `{protocol, app, version, plugin}` | `{}` | 3 s startup timeout |
| `prompt` | Request | User starts a turn | `{channel, persons, text}` | `{"lines": ["..."]}` | `timeout_ms`, shared 4 s per prompt, up to 5 lines × 400 chars (1,500 chars total) |
| `tool` | Request | Model calls `<plugin>__<tool>` | `{tool, arguments, context}` | `{"output": "..."}` | `timeout_ms`, `output` ≤ 8,000 chars |
| `tool_result` | Request | After any tool runs | `{tool, arguments, output, context}` | `{}` or `{"output": "..."}` | `timeout_ms`, shared 4 s per result, `output` ≤ 8,000 chars |
| `message` | Notification | Any message posted | `{id, channel, author, text, service, at}` | *(no reply)* | 256-event shared queue, drops newest when full |

The host rejects requests over **48 KiB** before sending them. Replies over **64 KiB** or containing invalid UTF-8 fail the call. Use a single line of UTF-8 JSON per message and flush after each reply.

## Directory layout and manifest (`plugin.toml`)

Each plugin lives in `$SERMO_HOME/plugins/<name>/` (dot-prefixed folders are ignored; directory changes are rescanned every second):

```text
plugins/
  enabled.toml          # written by the app (or by hand for CLI): enabled = ["dice"]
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
- **Validation**: unknown top-level keys are ignored; an unknown hook name, bad tool name, or `protocol != 1` marks the manifest invalid (shown with the reason in Settings).

## Process lifecycle, wire format, and environment

The engine starts an enabled plugin on the first hook or tool call that needs it. Calls to a single process run one at a time. Each pipe has a bounded queue of 16 entries.

The four-second limit applies independently to each `prompt` invocation and each `tool_result` invocation. All plugins handling that invocation share its deadline, including the wait for a busy plugin, the startup handshake and the reply. Unused time does not carry over to the next hook. A direct `tool` request has an overall deadline of three seconds plus `timeout_ms`. Its reply is still limited to `timeout_ms` after startup.

### Handshake

The protocol version is still 1. The `app` field now contains `sermo`. If your plugin checks this field and supports earlier clients, accept both `sermo` and `dramatis`. For plugin paths and names, the host exports both the `SERMO_PLUGIN_` and `DRAMATIS_PLUGIN_` variables.

Immediately after spawning, the engine sends `initialize` and waits up to **3 seconds**:

```json
{"id": 1, "method": "initialize", "params": {"protocol": 1, "app": "sermo", "version": "1.2.0", "plugin": "dice"}}
{"id": 1, "result": {}}
```

### Requests, errors, and notifications

Reply exactly once with the matching integer `id` and one outcome. A successful reply contains a `result` object, including an empty object when the method has nothing to add. An error reply contains an `error` object with a string `message`. A missing outcome, both outcomes, a mismatched ID or a malformed object fails the call.

Here is one exchange.

```json
{"id": 2, "method": "prompt", "params": {"channel": {"id": 4, "kind": "direct"}, "persons": ["ann"], "text": "hello"}}
{"id": 2, "result": {"lines": ["It is raining."]}}
```

If the request fails, send only this reply for that ID.

```json
{"id": 2, "error": {"message": "weather service unavailable"}}
```

Notifications omit `id` and must not be answered:

```json
{"method": "message", "params": {"id": 17, "channel": 4, "author": {"kind": "user"}, "text": "hello", "service": false, "at": "2026-03-05T12:00:00+00:00"}}
```

### Environment variables

The child process starts with a cleared environment containing only:

- System essentials: `PATH`, `PATHEXT`, `SystemRoot`, `SYSTEMROOT`, `TEMP`, `TMP`, `TMPDIR`, `LANG`, `LC_ALL`
- Plugin metadata: `SERMO_PLUGIN_DIR` (absolute path to the plugin folder) and `SERMO_PLUGIN_NAME`

User variables (`HOME`, `USERPROFILE`, `PYTHONPATH`, `VIRTUAL_ENV`, `APPDATA`, etc.) are **not** inherited.

## Hook reference

### `prompt` — append per-turn context lines

Called in plugin name order when the user posts a message that starts a turn (`direct`, `group`, or `host`). Proactive openings, interjections, reminders, and wrap-up turns do not call `prompt`.

- **Params**:
  - `channel`: `{"id": <int>, "kind": "direct" | "group" | "host"}`
  - `persons`: array of roster IDs in the channel (empty for `host`)
  - `text`: user message text (clipped to 8,000 characters)
- **Result**: `{"lines": ["...", "..."]}` (empty array to add nothing).
- **Behavior & limits**:
  - Up to **5 lines** per plugin; control characters are turned into spaces, lines are trimmed and clipped to **400 characters**, and total text across all plugins is capped at **1,500 characters**.
  - Shares a **4-second total wall-clock budget** across all enabled plugins; remaining plugins are skipped once the budget is spent.
  - Lines are appended to the turn's harness entry (alongside the timestamp line), **never** to the conversation's cached prefix, so prompt caching stays intact. Stored lines remain part of that turn's history.

### `tool` — custom model tools

Tools declared under `[[tools]]` appear as `<plugin>__<tool>` (for example `dice__roll`), ordered by plugin name then declaration order. The host checks `audience` (`"host"`, `"persons"` or `"all"`) both when listing tools and when dispatching a call. A guessed tool name cannot bypass that check. Wrap-up turns cannot use plugin tools. The audience setting applies only to that tool. The separate `message` and `tool_result` subscriptions have their own data access.

```json
{"id": 9, "method": "tool", "params": {"tool": "roll", "arguments": {"sides": 6}, "context": {"channel": {"id": 4, "kind": "direct"}, "persons": ["ann"]}}}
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
  - `context`: `{"channel": ..., "persons": ...}`
- **Result**: `{}` to keep `output` unchanged, or `{"output": "replacement text"}` (clipped to 8,000 characters).
- **Limits & care**: shares a **4-second total budget** across plugins per tool call. Be careful not to strip citation markers such as `[#u12]` from retrieval outputs if you want characters to cite sources.

### `message` — observe posted messages

Queued for every message written to any channel (user, character, host, and `service: true` harness notes; attachments excluded).

- **Params**: `id` (message ID), `channel` (channel ID), `author` (`{"kind": "user"}`, `{"kind": "host"}`, or `{"kind": "person", "id": "..."}`), `text` (clipped to 8,000 characters), `service` (boolean), `at` (ISO-8601 timestamp).
- Fire-and-forget: queued on a bounded 256-item buffer so a slow plugin never stalls chat delivery.

## Failure handling and security

- **Process faults** include startup failure, a missed response deadline, a broken pipe, malformed protocol data and oversized lines. The host discards the process and can start another on the next call. After three consecutive process faults it stops the plugin until the user toggles it off and back on in Settings.
- **A busy process** can outlast a waiting caller's deadline. That caller skips the result. Expiring while waiting for the process lock does not count as a process fault.
- **An explicit error** indicates that the process answered. It resets the consecutive fault count. A failed prompt contributes no text. A failed output filter preserves the previous result. Only an explicit tool refusal can send the plugin's explanation to the model.
- **Account permissions** apply to plugins. The host limits inherited environment variables and supplies no API credentials through the protocol. A child still runs with the user's filesystem and network permissions. Keep secrets out of message text, tool output and diagnostics.
- **Data access** depends on the declared hooks. `prompt` and `message` receive chat text. `tool_result` receives arguments and outputs, potentially including passages and memories. A plugin with no hooks or tools stays idle.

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
    '{"id":2,"method":"tool","params":{"tool":"roll","arguments":{"sides":6,"count":2},"context":{"channel":{"id":1,"kind":"direct"},"persons":["ann"]}}}' \
    | python3 examples/plugins/dice/dice.py
  ```

- **Logs and reference tests**: check `$SERMO_HOME/logs/plugin-<name>.log` (reset on each process start). For edge cases, read `examples/plugins/dice/` alongside the integration suites in `engine/crates/plugin/tests/hooks.rs` and `engine/crates/agent/tests/plugins.rs`.
