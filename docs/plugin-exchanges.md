# Event, query and presentation API

Start with the [process guide](plugins.md). The manifest is the upper bound on host access. The enabled subset comes from user approval. This protocol controls host data, callbacks and effects. A native plugin runs with the user's OS access. Install trusted code only.

## Choose the smallest set

| Use case | Request | Extra access only when needed |
| --- | --- | --- |
| Portrait or subtitles | `message.committed` and `chat.portrait` | `message.delta` for streaming, audio events for lip sync, a declared model tool to choose an action |
| Glossary | `message.committed` and `corpus.search` | `chat.message_attachment` for a definition |
| Clock or map | `world.time_changed` and `sidebar.panel` | `corpus.catalog` and one approved extension |
| Story guest | `message.committed` and `conversation.interject` | Recent messages, model cost, sharing with characters and background access are independent grants |
| A button and its settings | `save.opened`, `view.activated` and `settings.section` | Session data, local preferences or portable state |

A minimal manifest can attach a glossary to messages. Keep top-level keys before the first table.

```toml
name = "glossary"
protocol = 1
command = ["python3", "main.py"]
packs = { toy = ">=1.2.0, <2" }

[capabilities]
required = ["rpc", "views.chat.message_attachment"]
optional = ["events.message.delta"]

[permissions]
events = ["message.committed", "message.delta"]
queries = ["corpus.search"]
views = ["chat.message_attachment"]
```

`initialize.params` includes `client` (desktop or terminal), `granted` and the supported subset of declared `capabilities`. An unavailable requirement pauses the plugin without modifying approval. An unknown event, query, action or view must be explicitly listed as a required or optional capability under `events.`, `queries.`, `actions.` or `views.`. Unknown optional entries are ignored. The additional feature names are `client.desktop`, `client.terminal`, `rpc`, `tools.register`, `actors.register` and `state.save`. Terminal clients can show text fallbacks on commands. Require a visual slot for GUI-only behavior. Required capabilities describe host support. Always inspect grants separately.

## Request and callback lifetime

Each subscribed `event` is a request. Passive `hooks` notifications continue to have no ID and take no reply. An event includes `event_id`, `generation`, `origin`, `event`, `context` and `payload`. Treat IDs as opaque. The context for a lifecycle event can contain just public pack details and a null channel. The example below alternates host, child, host, child, host, child.

```json
{"id":8,"method":"event","params":{"event":"message.committed","origin":"host","event_id":"0-3","generation":"0","context":{"channel":{"id":"4"},"speaker":{"kind":"user"},"pack":{"name":"toy","version":"1.2.0"}},"payload":{"id":"42","text":"Dock"}}}
{"id":8,"call":"corpus.search","args":{"query":"Dock"}}
{"id":8,"return":[{"id":"dock","text":"North landing","page":"Port"}]}
{"id":8,"call":"view.show","args":{"slot":"chat.message_attachment","text":"North landing"}}
{"id":8,"return":true}
{"id":8,"result":{}}
```

While answering `event`, `prompt`, `tool` or `tool_result`, send up to eight callbacks sequentially under the original deadline. Flush and read one `return` or `denied` before continuing. Denials include `permission`, `unavailable`, `invalid`, `conflict`, `limit`, `too_large` and `loop`. Handle unknown denials by skipping the operation. Finish with the original request's result. Successful actions take effect independently of the final reply. Unsolicited commands, wrong IDs or excess calls fail the request.

The host supplies the plugin identity, approval revision, save generation and source channel. A child cannot pass `channel` to switch targets. Events, hooks, tool dispatch and callbacks use the foreground chat. Optional `background = ["person-id"]` inside `[permissions]` also admits that person's direct chat. `["*"]` includes all open chats, excluding favorites. Approval uses `background:<id>`. Avoid broad background access. The older passive hooks have their own grants for locally produced activity. No chat events are replayed on start.

## Events and scoped queries

Use `event:<name>` grants from `permissions.events` and `query:<name>` from `permissions.queries`.

- `app.started`, `corpus.opened` and `save.opened` initialize a session, including activation after approval. `save.closed` allows cleanup only. Never reuse cached data across generations.
- `channel.opened` and `channel.members_changed` announce focus or roster changes. Request `channel.get` for ID, kind, name and topic or `channel.members` for participant IDs.
- `message.committed`, `message.delta` and `message.changed` carry the message, delta and history payloads from the process guide. `turn.completed` carries the final activity state. `messages.recent` or `messages.search` with `query` returns up to 20 recent text excerpts (512 characters each), oldest first, without attachments or tool arguments. Search looks back 100 rows. Pass `limit` for fewer.
- `world.time_changed` reports a changed minute on the next client refresh. `world.get_time` returns `ms`. `audio.started` and `audio.ended` identify a played message and speaker on desktop.
- `corpus.get_info` lists the name, release and extension versions. `corpus.search` accepts `query` and returns up to five public excerpts. `people.list` takes a zero-based `offset` and returns up to 50 IDs and display names. `people.get` takes `id`. `corpus.catalog` additionally requires `extension:<namespace>`. Pass `namespace` and optional `person` for a matching public record and defaults. [Creating catalogues](corpus-packs.md#public-catalogues).
- `event.trigger` and `event.schedule` actions target the same plugin's `timer.fired` subscription. Supply `id` and, for delay, `delay_ms` from 250 through 86400000. A repeated ID replaces the pending timer. Limit eight timers per plugin and 64 total. Timers cannot directly schedule timers. Pending effects are best effort at client refresh, expire on save change and do not run while the application is closed.

## Presentation and storage

`view.show` and `view.clear` require `view:<slot>` from `permissions.views`. Address a card by `slot` and optional `id` (default `main`). Supply `title`, `text`, `image` or `action`. Images are inline PNG, GIF, JPEG or WebP data URLs up to 48 KiB encoded. Use a small animated asset or a native companion for continuous rendering. The host renders text and a single action button. A click sends `view.activated` with the original `id` and `slot` to its owner only. No HTML, scripts or external URLs are interpreted. The host limits each plugin to 12 live cards and the session to 64.

Slots are `chat.background`, `chat.overlay`, `chat.portrait`, `chat.toolbar`, `chat.message_attachment`, `sidebar.panel`, `navigation.page` (expandable panel) and `settings.section`. An attachment uses the committed message by default or an explicit `anchor` from the same channel. A card with a source chat remains tied to it. `notification.show` and `presentation.play` are separate short-lived actions. The latter uses `duration_ms` between 500 and 15000.

`plugin_state.get` is a query and `plugin_state.set` is an action. Pass `scope` and, on writes, the exact previous `expected` value plus object `data` or null to clear. First value is null. A conflict requires a fresh read. The size ceiling is 8192 bytes per record.

| Scope | Lifetime and additional grant |
| --- | --- |
| `session` (default) | Memory only, reset on save change or reapproval |
| `local` | Shared across saves on this machine. Requires `action:plugin_state.local`. Keep secrets out. |
| `save` | Requires `state_version` and `save_state`. Reads and expected values use `{version,data}`. Newer schemas are preserved. |

The settings page and `/plugins clear NAME` remove managed preferences for this session, machine and current save. They leave historical story records and other saves intact.

## Guest dialogue

Declare one or more `[[actors]]` tables with a stable `id`, display `name` and optional `persona`. Actors are local to the plugin. Action grants come from `permissions.actions`.

- `conversation.interject` accepts `actor` and `text`. `visibility` defaults to `user_only`. Choose `presentation_only` for a transient overlay.
- `conversation.request_turn` takes `actor` and `prompt`. It spends the normal interjection budget on one isolated, tool-free request using the declared persona. It receives no history automatically. With `channel.members` granted, `person:<id>` can request a line from a current, enabled participant with a corpus persona. The response becomes an attributed story line. The plugin never receives the participant's system prompt.
- `conversation.share` additionally authorizes `channel` or `selected` visibility. For `selected`, grant `channel.members` and supply a nonempty `selected` array of current person IDs. Only eligible speakers receive excerpts in their own request copies. A recipient may subsequently refer to what they saw.
- `queued` means accepted for later validation. The engine waits for an idle point, checks the live approval, source message, membership and save again, and drops stale jobs. Allow one intervention per plugin per 30 seconds, at most one stored per message per plugin. Stories never publish fresh message events. They are attributed separately from ordinary authors, survive plugin removal, follow the anchor on rewind, and do not grant membership. The client displays the latest 64 records in a channel. Model context uses at most three excerpts from the latest 12 records.
