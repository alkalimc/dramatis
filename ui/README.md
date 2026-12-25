# Dramatis UI

This React and TypeScript desktop chat client can run in a browser with fictional people and conversations held in memory. Reloading resets messages. The theme, font size and some interaction preferences persist locally. Browser mode needs no Rust installation, model service, account or corpus pack.

## Run independently

Use the Node version in `.node-version` and the pnpm version in `package.json`. Run these commands from this directory.

```sh
pnpm install --frozen-lockfile
pnpm dev
```

Open [Favorites](http://127.0.0.1:5173/?view=favorites&theme=dark), drag a PNG into the chat, add a caption and send it. The browser writes only to the mock conversation. The development server uses local port 5173.

| Development view | What to check |
| --- | --- |
| [Replies](http://127.0.0.1:5173/?view=direct&theme=dark) | Swipe to reply, change the quoted message with the keyboard and jump to the original |
| [Sources](http://127.0.0.1:5173/?view=sources&theme=dark) | Expand a citation, inspect the source revision and press Esc to back out one level at a time |
| [Mock document upload](http://127.0.0.1:5173/?view=favorites&documents=1) | Drop a TXT or PDF file, watch progress, cancel and retry. The mock records only the filename and caption |
| [Control gallery](http://127.0.0.1:5173/?view=controls&theme=light) | Light and dark themes, choice rows, button states, text fields and the searchable icon catalog |
| [Mock unlock](http://127.0.0.1:5173/?locked=1&view=unlock&theme=dark) | Floating labels, errors, focus restoration and return to the save picker. Use test data only |
| [Settings](http://127.0.0.1:5173/?view=system&theme=dark) | Back navigation across levels, search, focus and scroll position |
| [Storage](http://127.0.0.1:5173/?view=storage&theme=dark) | Usage, category selection, cleanup confirmation and folder migration entry point |
| [Chat appearance](http://127.0.0.1:5173/?view=appearance&theme=light) | Font size preview and reduced motion |
| [Shortcuts](http://127.0.0.1:5173/?view=shortcuts&theme=dark) | Key combinations for each platform and send preference |
| [Profile](http://127.0.0.1:5173/?view=profile-edit&theme=dark) · [Contacts](http://127.0.0.1:5173/?view=contacts&theme=light) · [Groups](http://127.0.0.1:5173/?view=group&theme=dark) | Forms, long lists and side panels |

These links work only in development. The main app's theme parameter updates local display preferences. The gallery changes only its own preview. Run `pnpm check` for type checking and `pnpm test` for interaction and layout tests. Run `pnpm build` to write the production build to `dist/`.

## Code boundaries

- Build up from [design tokens](src/styles/tokens.css) to [basic controls](src/ui/ayu/index.tsx), [settings rows](src/ui/ayu/Rows.tsx) and [dialogs](src/ui/Dialog.tsx). Use [useConfirm](src/ui/ayu/Confirmation.tsx) for actions that require a decision. Put page text in the [English dictionary](src/i18n/en.ts).
- [App](src/App.tsx) accepts an `api` and an optional `store`. The [adapter](src/api/index.ts) selects the browser mock or Tauri bindings. For new services, provide equivalent behavior in the [mock](src/api/mock/index.ts) and tests first. The UI ships with `src/api/gen.ts`, so a standalone build can use the generated bindings as supplied.
- When porting the client, keep `src/`, `index.html`, `package.json`, `pnpm-lock.yaml`, `.node-version`, `tsconfig.json` and `vite.config.ts`. Include the root Apache-2.0 license and the Lucide license in `docs/` when distributing it. Review dependency declarations, the project name and links. Exclude local configuration, build directories and real user data.

## Build a frontend from a single configuration

Start with the [working example](src/Gallery.tsx) and its [preview](http://127.0.0.1:5173/?view=controls&theme=dark). Keep the entry point's existing CSS imports when editing the example. You can replace `src/Gallery.tsx` with the following code. It needs only React and local controls and runs without a save or messaging service.

```tsx
import { useState } from "react";
import { Workspace, type PanelPages } from "./ui/ayu";

export default function Gallery() {
  const [notify, setNotify] = useState(true);
  const pages: PanelPages<"alerts"> = {
    root: { title: "Preferences", sections: [{ rows: ["alerts"] }] },
    alerts: {
      title: "Notifications", icon: "bell",
      sections: [{ rows: [
        { kind: "toggle", label: "Messages", checked: notify, onChange: setNotify },
        { kind: "info", label: "Delivery", value: notify ? "On" : "Off" },
      ] }],
    },
  };
  return <Workspace title="Demo" tabs={[
    { id: "settings", title: "Settings", icon: "system", pages },
    { id: "about", title: "About", icon: "info",
      pages: { root: { title: "About", sections: [
        { rows: [{ kind: "info", label: "Version", value: "1.0" }] },
      ] } } },
  ]} />;
}
```

| Feature | What to supply |
| --- | --- |
| Responsive navigation | Give `Workspace` an ordered `tabs` array. Each tab needs a unique ID, title, icon, optional badge `count` and either `pages` or custom `content` |
| Nested menus | Start at `root`. Put destination page keys in each section's `rows`. The control builds navigation rows and infers the return path. Give each child a single parent |
| Standard controls | Put [RowProps](src/ui/ayu/Rows.tsx) directly in `rows`. Give a radio group a `title` and `options`. The control generates a group name. The application owns state, persistence and error handling |
| Custom interactions | Insert any React component in `content`. When navigating from custom content, specify the page to keep behind the child with `parent`. Use `onOpen` to trigger an external action |
| Existing applications | Use `Navigation` or `Panel` separately. Pass `onClose` for a modal panel or omit it for an embedded panel. Pass `page` and `onNavigate` to control routing, `search` for title search and `labels` for localized control text |

Dramatis configures main navigation in [frontend.config.ts](src/frontend.config.ts) and settings in [Settings.tsx](src/screens/Settings.tsx). Dedicated components handle chat, storage charts and the model editor. The configuration is compile-time TypeScript data with callbacks and JSX. It requires no runtime script parser. The controls live in this project and have yet to ship as a separate package.

## Compose pages

Reuse existing components for interactions shared by several pages. Pages supply content and callbacks. Controls handle layout, focus and feedback.

| Task | Components |
| --- | --- |
| Forms and dialogs | Import `ActionRow` from the [Ayu controls](src/ui/ayu/index.tsx). Put secondary actions first and the primary action last. Use `FieldNotice` for hints and pass `urgent` for immediate announcements |
| Chat and search | [ChatHeading and SearchResult](src/screens/ChatList.tsx) share the title, time, author avatar and highlighted summary layout. Global search can also include a group name |
| Quotes and previews | [QuoteBlock](src/screens/Message.tsx) accepts an original message or a quote snapshot. It shares [previewOf](src/lib/chats.ts) with the chat list and uses only the first line for quotes |
| Message menu | Adjust the order and visibility of existing commands in `messageMenu` in [frontend.config.ts](src/frontend.config.ts). Right-click and Shift+F10 open the same menu. Independent shortcuts remain available |

## Reply to a message

Write a draft in the [direct chat preview](http://127.0.0.1:5173/?view=direct&theme=dark) before trying the following interactions. Selecting a quote preserves the draft and returns focus to the composer.

- **Mouse** — Drag left from the bubble padding or timestamp. The message body supports text selection by default. Hold Option or Alt to drag from the text.
- **Touchscreen and trackpad** — Swipe left on the message and release when the reply icon lights up. Drag back to cancel. A trackpad gesture can pause briefly.
- **Keyboard** — In the composer, press ⌘↑ or ⌘↓ on macOS, or Ctrl+↑ or Ctrl+↓ elsewhere, to move between loaded messages with content. Go past the newest message or press Esc to stop quoting.
- **Navigation** — Click the quote summary to jump to the original. Only the current target stays highlighted as you move between messages.

See the [chat integration guide](../docs/chat-ui-handoff.md) for gesture settings, integration checks and the document upload interface.
