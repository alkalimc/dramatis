# Chat UI integration guide

## Current behavior

Run `cd ui && pnpm dev` and open the [mock direct chat](http://127.0.0.1:5173/?view=direct&theme=dark). The browser uses built-in demo data. The desktop shell's minimum width dropped from 720 to 420. Its default size remains 1100 × 760. The UI requires no new Rust commands.

The measurements below are approximate logical pixels from an empty AyuGram chat window in dark mode on a local 2× display. Only layout was recorded. No user avatars, conversations or data were imported. The category rail measured about 79 px wide, the header 59 px high, the search field 38 px high, a conversation row 68 px high and the avatar 51 px across.

| Window width | AyuGram list | Dramatis layout |
| --- | --- | --- |
| 1280 and 967 | About 286 px at both widths | Starts at 286 px and shrinks to about 225 px near a window width of 760 px to leave room for chat |
| 640 | Full list beside the category rail | At 521–760 px, opening a chat leaves an avatar rail. Select the magnifier or a category to expand the list |
| 420 | Horizontal categories below search | At ≤520 px, navigation scrolls horizontally. The list and chat alternate, with a back button to the left of the title |

Dramatis defines its own breakpoints. The profile panel sits beside the content when more than 50rem remains. At smaller widths it overlays the content, filling the area at 34rem or less. See `ui/src/styles/layout.css` and `ui/src/lib/breakpoints.ts`. Existing settings control theme switching. Packs can localize `nav.direct` and `nav.group` for direct chats and groups. The default labels are English.

## Data and events

- Derive categories from `ChannelSummary.kind` and `archived` returned by `channels()`. Direct and group views exclude archived conversations. The All unread count includes them. A category badge counts conversations with unread messages, a row badge counts messages and the archive entry shows the total number of archived conversations. Pinning uses the existing preferences.
- In `ui/src/store/state.ts`, `visibleChannel` distinguishes the selected conversation from the one on screen. While the compact list or conversation search covers the chat, `messageAdded` still updates history and unread counts. When restoring a conversation, call `markRead` with the last loaded message of the most recently visible conversation. The backend should accept repeated cursors and ignore attempts to move the cursor backward.
- Global search uses `searchMessages(query)`. In-chat search scans only loaded messages. The list calls `history(channel, before, limit)` per conversation for previews. Avatars use the existing media API with a stable color derived from the ID when no image is available.

## Optional backend work

These are proposed interfaces. The UI does not call them yet. Use conversation volume to decide whether they are needed.

1. For large saves, `channel_previews(ids: ChannelId[]) -> Vec<ChannelPreview>` could return `channel` and `latest: Option<Message>` for each entry. Return an empty option for an empty conversation. Keep the existing access, deletion and scene marker rules. Replace per-conversation preloading in `screens/ChatList.tsx` and cache previews separately. A preview alone cannot count as a loaded history page. Update or invalidate it on arrival, edit, deletion or save change.
2. To jump to search hits before the loaded pages, `history_around(channel, message_id, limit)` could return messages in ascending time order with pagination cursors at both ends. Verify that the target belongs to the current save and conversation. Return a clear missing-message error for a deleted target. Merge the results before calling `lib/jump.ts` and keep any gaps in history unread.
3. Define commands in Rust, regenerate bindings as described in the [development guide](https://github.com/alkalimc/dramatis/blob/main/docs/development.md) and update `ui/src/api/mock`. Keep the current history pagination path for older versions. Never edit generated files by hand.

## Integration checks

In a narrow window, open a direct chat, enter a draft and return to the list. Inject an incoming message from a test client. Check that the unread count increases and that reopening the chat preserves the draft and advances the read cursor. Switch between the archive, groups and global search, then widen the window and check the selection and category. Test cross-page navigation separately in a chat with over 50 messages. On desktop, also check the native file picker, input method editor and profile panel at 420 × 480.

## Ayu controls and page maintenance

Settings, profiles, contacts, group creation, forwarding, character and world pages share a control library. Settings search matches page names in the current language, including nested entries. Esc exits search first. Packs can translate `settings.search` and `settings.search.empty` as “Search settings” and “No matching settings.” Search runs locally without a model or backend call.

| Layer | Entry point | Responsibilities |
| --- | --- | --- |
| Design tokens | [tokens.css](../ui/src/styles/tokens.css) | The default unit is 4 px. Standard buttons measure 36 px, icon buttons 40 px, settings rows at least 44 px and chat rows 68 px. A standard card is 432 px wide with 24 px horizontal padding, reduced to 16 px on narrow screens. Both themes use the same sizes |
| Basic controls | [ui/ayu](../ui/src/ui/ayu/index.tsx) | Button, IconButton, Switch and SearchField. A Button needs an explicit `type` to submit a form. Icon buttons use a localized `label` for the tooltip and accessible name |
| Composite controls | [Rows.tsx](../ui/src/ui/ayu/Rows.tsx) | Section, Row, Choices, Field and FieldPair. Settings and profile rows share icon, text and trailing control columns. Apply padding once around paired fields. Choice rows can extend their click targets to the card edge |
| Page containers | [Page.tsx](../ui/src/ui/ayu/Page.tsx), Card and CardBar | Use `panel` with internal scrolling for long lists and nested settings. Use `content` for short forms that grow with their contents. Page handles full-page scrolling and returning to the top |
| Graphics | [Icon.tsx](../ui/src/ui/Icon.tsx) | Choose Lucide icons by semantic name on a 24 × 24 canvas. Storage charts draw from live data. See the [icon license](lucide-LICENSE.txt) |

See [ayu.css](../ui/src/styles/ayu.css) for control layout. Compose settings pages from existing Row and Field controls first. For new interaction types, implement keyboard, focus and disabled behavior at the control level before using them on a page. After changing tokens, run `cd ui && pnpm exec tsc --noEmit && pnpm exec vitest run`. Check [control behavior](../ui/src/ui/ayu/controls.test.tsx), [layout constraints](../ui/src/styles/shell.test.ts) and [color contrast](../ui/src/styles/contrast.test.ts).

Open [Settings](http://127.0.0.1:5173/?view=system&theme=dark), [Do Not Disturb](http://127.0.0.1:5173/?view=settings-quiet&theme=dark), [light-theme contacts](http://127.0.0.1:5173/?view=contacts&theme=light), [profile editing](http://127.0.0.1:5173/?view=profile-edit&theme=dark) or [group details](http://127.0.0.1:5173/?view=group&theme=dark). These links work only with development mock data.

## Storage, actions and attachments

The [standalone UI guide and control gallery](../ui/README.md) list direct links to demo pages. The behavior below assumes a local save.

| Observed AyuGram interaction | Dramatis behavior | Backend considerations |
| --- | --- | --- |
| Separate network, folder and cache management in advanced settings | Advanced contains Network and Data and storage. Open Storage folder from storage. Selections and scroll position survive back navigation | Existing commands suffice. The UI displays the configured cache limit as read-only |
| Chat font size, shortcuts and animation | Chat settings includes appearance, night mode, input, shortcuts and notifications. Font size and reduced motion persist locally in `ui.appearance` | None |
| Chat search, back and confirmation | Use Cmd or Ctrl with F for the current chat, K for all chats and comma for settings. Esc closes the topmost confirmation, search or subpage first. Dangerous actions never receive initial focus | In-chat search covers loaded history only. See the pagination proposal above |
| Image selection and file preview in Favorites | Images support captions, replacement, cancellation and retry. Chosen and dropped images open a preview. Pasted images show an expandable thumbnail. Canceling keeps the text | Documents and sending an image as its original file require DocumentTransport |
| Automatic downloads, cloud export, calls and channel rules | Data stays local. The app has no remote transfer or calling model and omits empty menus | Before adding remote media, distinguish on-demand downloads, local cache and user files exempt from automatic cleanup |

### Existing commands

- Use `total_kb` from `storageUsage()` as the chart denominator. Enable categories only when `clearable && kb > 0`. The backend must check the allowlist again in `clearStorage(kinds)` and return updated usage. Show the KB difference for selected categories before and after cleanup. On failure, keep the previous data and allow retry. Folder changes use `homeLocation`, `chooseHomeFolder` and `setHomeLocation`. Commit only after confirmation.
- `sendMessage(channel, text, image, replyTo)` accepts one PNG, JPEG, GIF or WebP image up to 8 MiB. The client checks the header and byte count. The backend must validate them independently. Only the active composer holds the file in memory. Select it again after switching conversations. Preserve text on read or send failure. The browser demo never touches real Favorites.

### Document transport

[DocumentTransport](../ui/src/api/index.ts) is optional. The host supplies an exact MIME list in `accept`, `maxBytes` and an asynchronous `send(channel, file, caption, replyTo, { signal, onProgress })`. Return a message ID on success, update the list through existing message events and report failures as ApiError. Without the adapter, allow images only. Offer to send an image as a file only when its MIME type and size meet these limits.

Call `onProgress(bytes)` with cumulative bytes uploaded. If progress is unavailable, show an indeterminate indicator. On `signal.abort`, stop the transfer, release temporary files and settle the Promise promptly. If the upload has already committed, return its success ID to avoid duplicate messages on retry. Switching conversations unmounts the composer and triggers cancellation. In the same conversation, both cancellation and failure preserve the file, caption and reply target. The backend must recheck content and size. The development preview `?view=favorites&documents=1` allows TXT, PDF, PNG and JPEG files up to 16 MiB, with an 8 MiB image preview limit. Only the filename and caption enter the in-memory chat.

Production support requires separate image and document attachment types. Each document needs an opaque file ID, display name, type and byte count. Enforce permissions when reading or saving a copy. Never build a path from a display name. Update history, quotes, forwarding, Favorites, deletion and disk usage together. Prefer streaming for large files. Receiving documents, batch albums, image editing and resumable uploads remain unimplemented. After changing a Rust contract, run `cd engine && cargo test -p dramatis --test bindings` and update mocks and tests.

### Message actions and sources

The `messageMenu` entry in [frontend.config.ts](../ui/src/frontend.config.ts) controls menu order for right-click and Shift+F10. Restore an existing command by adding its key. Omitting an item leaves its independent shortcut active. For new capabilities, wire up handlers, availability checks, labels and any confirmation in [MessageView](../ui/src/screens/Message.tsx).

- Resend only your own messages outside Favorites. While awaiting a reply, only the most recent send qualifies.
- Rewrite only an ordinary reply at the end of a conversation outside Favorites. Disable rewriting during generation.
- Copy prefers a selection within the current message. Reading aloud requires a character voice and readable content. Deletion checks generation state and Favorites rules.

`resolveCitation` should return the original text and link for a page, revision, fragment and start/end range. The sources panel caches by these fields and API instance. Allow retry on failure. Replace the API instance when switching saves. Esc collapses the original text first, then closes sources and restores focus to the message.

### Navigation and reply regression checks

At a fixed window width, only [layout breakpoints](../ui/src/styles/layout.css) and [design tokens](../ui/src/styles/tokens.css) should determine navigation size when switching between the chat list, a conversation, characters and the world page. At the default font size, the top bar measured 45 px high at 390 px wide. At 699, 760 and 1100 px wide, the rail measured 79 px across, rows 68 px high and icons 30 px. The extra avatar column at medium widths belongs to the chat list.

[Gestures](../ui/src/screens/useReplyGesture.ts) and keyboard actions share the existing `reply` state. Sending still passes the `replyTo` message ID and requires no new backend command. Keep the original gesture target when new messages arrive. Cancel on release if the target disappeared.

| Check | Expected behavior |
| --- | --- |
| Slow left swipe | Determine direction before accumulating horizontal distance. Trackpads lack a universal release event. Allow a 600 ms pause below threshold and confirm after 180 ms of inactivity above it. Evaluate mouse and touch gestures on release |
| Icon and return animation | [Chat styles](../ui/src/styles/chat.css) drive bubble, avatar and icon with one `--reply-pull` value. Begin fading in at 40 px, allow reply at 64 px and cap movement at 80 px. The return animation shares `--motion-control` with basic controls. Check reduced motion |
| Repeated switching | Press ⌘↑ and ⌘↓ repeatedly in the composer. The previous outline should disappear immediately when passing a message with action buttons. Check for leftover highlights after Esc, blur and quote cancellation. [jump.ts](../ui/src/lib/jump.ts) centralizes navigation |
| Selection and cancellation | Selecting text, clicking links or buttons, and scrolling vertically must never trigger a quote. Dragging back below threshold before release preserves the draft and any existing quote |

Browser measurements gave icon opacity values of 0, 0.5 and 1 at 30, 52 and 80 px respectively. The ⌘↑, ⌘↓ and Esc shortcuts were checked in AyuGram Favorites. Dramatis defines its own distances and timings. [Composer event tests](../ui/src/screens/Composer.test.tsx) cover slow trackpad swipes and touchscreen cancellation. Physical trackpad and touchscreen behavior still needs hands-on testing.

### Attachment test coverage

In local AyuGram Favorites, test PNG and TXT files were previewed and canceled before sending. The browser mock was used to check image selection, captions, sending and focus restoration. DOM event tests cover drag entry and exit, paste, rejection of multiple files and retry after failure. The desktop shell sets `dragDropEnabled: false` to delegate drops to HTML5. Check real drag operations from macOS Finder and Windows Explorer, native picker cancellation and input method candidate selection on both platforms. No real save was cleaned or migrated.

## Controls, menus and lock screen regression checks

The UI requires no new backend commands. See the [UI development guide](../ui/README.md) for an example page configuration. Navigation and panels share icons, spacing, scrolling and keyboard rules. Message markers, attachment icons and badges have their own styles to keep large form corner radii and full-row widths out of small controls.

- Right-click message text or a timestamp, or focus a message and press Shift+F10. Check reply, copy, forward, read aloud, resend, sources and delete against permissions and message state. Copy the selection when it lies entirely within that message. Esc restores message focus. Scrolling the outer list closes the menu. The Favorites list row has no archive or delete menu.
- Use the local time zone and `h23` so midnight reads `00:00`. Prefer a custom group avatar. If loading fails, combine up to four other members in membership order. Include yourself if there is only one other member.
- Toggle Away in both a 420 × 480 window and a regular window. Check that the switch stays in place and that the bottom of the menu is reachable in a short window. An unread count above 99 should leave the row visible. Changes to chat settings, proxy or storage values should preserve panel bounds.
- At logical sizes of 1280 × 803 and 479 × 560, the local AyuGram lock screen button measured approximately 247 × 46 px, with its top at y=400 and y=319 respectively. At the same sizes, Dramatis retains the save name, error feedback area and exit control. Incorrect input was tested only with a mock browser save. The real client was observed for layout and restored to its original size without submitting a password.
- Fingerprint authentication is unavailable. Future support should delegate system authentication and decryption authorization to the host and explicitly report availability, cancellation, failure and unavailability. The UI must never store passwords itself or simulate a successful unlock.
