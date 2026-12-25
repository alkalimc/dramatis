import { Icon, SearchField } from "../ui/ayu";
import { useEffect, useId, useMemo, useState, type KeyboardEvent } from "react";
import type { ChannelSummary, Message } from "../api";
import { useT, useUserName } from "../i18n";
import { activityText, authorName, typingText, when } from "../lib/format";
import { LIST_FOLDS } from "../lib/breakpoints";
import { jumpTo } from "../lib/jump";
import { byActivity, channelTitle, lastActivity, previewOf, unreadOf } from "../lib/chats";
import { snippet, termsOf } from "../lib/snippet";
import { useActions, useApi, useDispatch, useStore } from "../store";
import { AuthorAvatar, ChannelAvatar } from "../ui/Avatar";
import { Highlight } from "../ui/Highlight";
import { Badge } from "../ui/Badge";
import { useChatMenu } from "./chatMenu";

/** Arrow keys move between rows; each row is an ordinary button, so Tab works as well. */
function onListKey(e: KeyboardEvent<HTMLElement>) {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const rows = [...e.currentTarget.querySelectorAll<HTMLButtonElement>("button.chat-row")];
  const at = rows.indexOf(document.activeElement as HTMLButtonElement);
  const next = rows[at + (e.key === "ArrowDown" ? 1 : -1)];
  if (next) {
    e.preventDefault();
    next.focus();
  }
}

/** The in-world date and time on one quiet line, with the demo tag when the data is canned. */
function ClockLine() {
  const t = useT();
  const { mock } = useApi();
  const actions = useActions();
  const clock = useStore((s) => s.clock);

  // The clock is pure data; refresh it on the minute.
  useEffect(() => {
    const timer = setInterval(() => void actions.refreshClock(), 30_000);
    return () => clearInterval(timer);
  }, [actions]);

  const pad = (n: number) => String(n).padStart(2, "0");
  return (
    <footer className="list-foot">
      {clock && (
        <time className="clock" aria-label={t("clock.label")}>
          {t("clock.in_world", { year: clock.in_world.year, month: pad(clock.in_world.month), day: pad(clock.in_world.day), time: clock.local_time })}
          {clock.holiday ? ` · ${clock.holiday}` : ""}
        </time>
      )}
      <span className="spacer" />
      {mock && <span className="tag">{t("app.mock")}</span>}
    </footer>
  );
}

/** Search inside the open conversation: takes over the list column, as in the reference. */
function SearchPanel({ query }: { query: string }) {
  const t = useT();
  const dispatch = useDispatch();
  const channel = useStore((s) => s.channel ?? s.hostChannel);
  const messages = useStore((s) => (channel ? (s.messages[channel] ?? []) : []));
  const summary = useStore((s) => s.channels.find((c) => c.id === channel));
  const names = useStore((s) => s.names);
  const user = useStore((s) => s.settings?.user_name ?? null);
  const me = useUserName();
  const marker = useStore((s) => s.wording.scene_marker);
  const needle = query.trim().toLowerCase();
  const terms = termsOf(query);
  // Match what the reader sees, not the citation marks and scene markers in the stored text.
  const results = needle
    ? messages.flatMap((m) => {
        if (m.service) return [];
        const text = previewOf(m, marker);
        return terms.every((w) => text.toLowerCase().includes(w)) ? [{ m, text }] : [];
      })
    : [];
  const stand = summary ?? ({ id: channel ?? "", kind: "host", origin: "system", participants: [], topic: null, mode: "enabled", last_at: null, name: null, avatar: null, archived: false, unread: 0 } satisfies ChannelSummary);
  const close = () => {
    dispatch({ type: "find", query: null });
    requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>(".composer textarea")?.focus());
  };

  const jump = (mid: string) => {
    if (window.innerWidth <= LIST_FOLDS) {
      close();
      requestAnimationFrame(() => jumpTo(mid));
      return;
    }
    jumpTo(mid);
  };

  return (
    <nav className="chat-list search-panel" aria-label={t("channel.find")}>
      <header className="list-head">
        <SearchField label={t("channel.find")} autoFocus value={query} placeholder={t("chatlist.search")}
          onChange={(e) => dispatch({ type: "find", query: e.target.value })} onKeyDown={(e) => { if (!e.nativeEvent.isComposing && e.keyCode !== 229 && e.key === "Escape") { e.preventDefault(); close(); } }} />
      </header>
      <p className="scope-title">{t("search.scope")}</p>
      <div className="scope-row">
        <ChannelAvatar channel={stand} size="s" />
        <span className="scope-name" title={channelTitle(stand, t, me)}>{channelTitle(stand, t, me)}</span>
        <button type="button" className="round small" aria-label={t("drawer.close")} title={t("drawer.close")} onClick={close}>
          <Icon name="close" size={18} />
        </button>
      </div>
      <div className="list-scroll">
        {needle && results.length === 0 && <p className="muted pad">{t("channel.find.none")}</p>}
        {results.length > 0 && (
          <ul>
            {results.map(({ m, text }) => {
              const name = authorName(m.author, t, names, user);
              return (
                <li key={m.id}>
                  <button type="button" className="chat-row result" onClick={() => jump(m.id)}>
                    <AuthorAvatar author={m.author} name={name} />
                    <span className="chat-main">
                      <span className="chat-top">
                        <span className="chat-name">
                          <span className="chat-title" title={name}>{name}</span>
                        </span>
                        <time className="chat-time" dateTime={m.at}>{when(m.at, t)}</time>
                      </span>
                      <span className="chat-snippet">
                        <Highlight text={snippet(text, terms)} terms={terms} />
                      </span>
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
        {!needle && (
          <div className="search-empty">
            <Icon name="search" size={72} />
            <p className="muted">{t("search.hint")}</p>
          </div>
        )}
      </div>
    </nav>
  );
}

/** The channels, most recent first: pinned on top, then direct chats, groups and the host. */
/** Messages across every conversation that hold all the words of the list's search. */
function MessageHits({ query }: { query: string }) {
  const t = useT();
  const api = useApi();
  const actions = useActions();
  const names = useStore((s) => s.names);
  const user = useStore((s) => s.settings?.user_name ?? null);
  const channels = useStore((s) => s.channels);
  const marker = useStore((s) => s.wording.scene_marker);
  const me = useUserName();
  const [hits, setHits] = useState<Message[] | null>(null);
  const terms = termsOf(query);
  useEffect(() => {
    let live = true;
    setHits(null);
    // A short pause so each keystroke does not search the whole save.
    const timer = setTimeout(() => {
      void api.commands.searchMessages(query).then((r) => {
        if (live) setHits(r.status === "ok" ? r.data : []);
      });
    }, 200);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [api, query]);
  const go = async (m: Message) => {
    await actions.open(m.channel);
    // The log renders after the history loads; try again a moment later if needed.
    if (!jumpTo(m.id)) setTimeout(() => jumpTo(m.id), 300);
  };
  if (hits === null) return null;
  return (
    <>
      <p className="scope-title">{t("chatlist.search.messages")}</p>
      {hits.length === 0 ? (
        <p className="muted pad">{t("chatlist.search.messages.none")}</p>
      ) : (
        <ul>
          {hits.map((m) => {
            const name = authorName(m.author, t, names, user);
            const where = channels.find((c) => c.id === m.channel);
            const text = previewOf(m, marker);
            return (
              <li key={m.id}>
                <button type="button" className="chat-row result" onClick={() => void go(m)}>
                  <AuthorAvatar author={m.author} name={name} />
                  <span className="chat-main">
                    <span className="chat-top">
                      <span className="chat-name">
                        <span className="chat-title" title={name}>{name}</span>
                      </span>
                      <time className="chat-time" dateTime={m.at}>{when(m.at, t)}</time>
                    </span>
                    {where && where.kind === "group" && <span className="chat-where muted small">{channelTitle(where, t, me)}</span>}
                    <span className="chat-snippet">
                      <Highlight text={snippet(text, terms)} terms={terms} />
                    </span>
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </>
  );
}

export function ChatList() {
  const t = useT();
  const actions = useActions();
  const dispatch = useDispatch();
  const searchId = useId();
  const channels = useStore((s) => s.channels);
  const messages = useStore((s) => s.messages);
  const host = useStore((s) => s.hostChannel);
  const temp = useStore((s) => s.temp);
  const open = useStore((s) => s.channel);
  const pinned = useStore((s) => s.pinned);
  const view = useStore((s) => s.listView);
  const compact = useStore((s) => s.singlePane);
  const browsing = useStore((s) => s.browsing);
  const [query, setQuery] = useState("");
  const find = useStore((s) => s.find);
  const me = useUserName();

  const all = useMemo(() => {
    const list: ChannelSummary[] = host && !channels.some((c) => c.id === host) ? [{ id: host, kind: "host", origin: "system", participants: [], topic: null, mode: "enabled", last_at: null, name: null, avatar: null, archived: false, unread: 0 } satisfies ChannelSummary, ...channels] : channels;
    // A conversation opened before anyone spoke has no row yet; it gets one while it is open.
    return temp && temp.id === open && !list.some((c) => c.id === temp.id) ? [...list, temp] : list;
  }, [channels, host, temp, open]);

  useEffect(() => setQuery(""), [view]);
  useEffect(() => {
    if (compact && !browsing) setQuery("");
  }, [compact, browsing]);
  const archived = byActivity(all.filter((c) => c.archived), messages);
  const archivedCount = archived.length;
  const q = query.trim().toLowerCase();
  const rows = useMemo(() => {
    // Searching looks everywhere, archived chats included; otherwise one list at a time.
    const scope = q ? all.filter((c) => channelTitle(c, t, me).toLowerCase().includes(q)) : all.filter((c) => view === "archived"
      ? c.archived && c.kind !== "favorites"
      : !c.archived && (view === "chats" || c.kind === view));
    const sorted = byActivity(scope, messages);
    // The favorites stay at the very top of the main list, ahead of the pinned chats.
    const kept = sorted.filter((c) => c.kind === "favorites");
    const rest = sorted.filter((c) => c.kind !== "favorites");
    return [...kept, ...rest.filter((c) => pinned.includes(c.id)), ...rest.filter((c) => !pinned.includes(c.id))];
  }, [all, messages, pinned, view, q, t, me]);

  // Previews need the newest message of each channel; this loads it once per channel.
  // Keyed on the ids: loading changes `rows` (it re-sorts), and an empty log reloads.
  const ids = all.map((c) => c.id).join("\n");
  useEffect(() => {
    for (const id of ids.split("\n")) if (id) void actions.loadHistory(id);
  }, [actions, ids]);

  useEffect(() => {
    const shortcut = (e: globalThis.KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.altKey || e.shiftKey || !(e.metaKey || e.ctrlKey)) return;
      if (document.querySelector('[role="dialog"], [role="menu"], .left-drawer')) return;
      switch (e.key.toLowerCase()) {
        case "f":
          if (!document.querySelector(".channel .composer") || (compact && browsing)) return;
          if (find === null) dispatch({ type: "find", query: "" });
          else document.querySelector<HTMLInputElement>(".search-panel input")?.select();
          break;
        case "k":
          dispatch({ type: "listView", view: "chats" });
          requestAnimationFrame(() => document.getElementById(searchId)?.focus());
          break;
        case ",":
          dispatch({ type: "drawer", drawer: { kind: "system", tab: "root" } });
          break;
        default: return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, [dispatch, searchId, find, compact, browsing]);

  const menu = useChatMenu();
  if (find !== null) return <SearchPanel query={find} />;
  const archivedView = view === "archived" && !q;

  return (
    <nav className={`chat-list${q ? " searching" : ""}`} aria-label={t("chatlist.label")} onKeyDown={onListKey}>
      <header className="list-head">
        {compact && (browsing ? (
          <button type="button" className="round resume-chat" aria-label={t("drawer.close")} title={t("drawer.close")}
            onClick={() => dispatch({ type: "resumeChat" })}>
            <Icon name="back" />
          </button>
        ) : (
          <button type="button" className="round strip-search" aria-label={t("chatlist.search")} title={t("chatlist.search")}
            onClick={() => {
              dispatch({ type: "listView", view });
              requestAnimationFrame(() => document.getElementById(searchId)?.focus());
            }}>
            <Icon name="search" />
          </button>
        ))}
        <SearchField
            label={t("chatlist.search")}
            id={searchId}
            value={query}
            placeholder={t("chatlist.search")}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                if (!query && window.innerWidth <= LIST_FOLDS) dispatch({ type: "resumeChat" });
                setQuery("");
                e.currentTarget.blur();
              }
            }}
          />
      </header>
      {archivedView && (
        <div className="list-sub">
          <button type="button" className="round" aria-label={t("chatlist.back")} title={t("chatlist.back")} onClick={() => dispatch({ type: "listView", view: "chats" })}>
            <Icon name="back" />
          </button>
          <h2>{t("chatlist.archived")}</h2>
        </div>
      )}
      <div className="list-scroll">
        {view === "chats" && !q && archivedCount > 0 && (
          <button type="button" className="chat-row archived-row" title={t("chatlist.archived")} onClick={() => dispatch({ type: "listView", view: "archived" })}>
            <span className="avatar avatar-l archive-badge" aria-hidden="true">
              <Icon name="archive" size={24} />
            </span>
            <span className="chat-main">
              <span className="chat-top">
                <span className="chat-name">{t("chatlist.archived")}</span>
              </span>
              <span className="chat-bottom">
                <span className="chat-preview">{archived.slice(0, 3).map((c) => channelTitle(c, t, me)).join(t("group.name.separator"))}</span>
                <Badge count={archivedCount} quiet />
              </span>
            </span>
          </button>
        )}
        {q && <p className="scope-title">{t("chatlist.search.chats")}</p>}
        {rows.length === 0 ? (
          <p className="muted pad">{q ? t("chatlist.search.empty") : archivedView ? t("chatlist.archived.empty") : t("chatlist.empty")}</p>
        ) : (
          <ul>
            {rows.map((c) => (
              <li key={c.id}>
                <ChatRow channel={c} onMenu={menu.show} pinned={pinned.includes(c.id)} />
              </li>
            ))}
          </ul>
        )}
        {q && <MessageHits query={query.trim()} />}
        {rows.length > 0 && !q && !archivedView && rows.every((c) => c.kind === "favorites") && <p className="muted pad">{t("chatlist.empty")}</p>}
      </div>
      <ClockLine />
      {menu.menu}
    </nav>
  );
}

function ChatRow({ channel, onMenu, pinned }: { channel: ChannelSummary; onMenu: (c: ChannelSummary, x: number, y: number) => void; pinned: boolean }) {
  const t = useT();
  const actions = useActions();
  const names = useStore((s) => s.names);
  const user = useStore((s) => s.settings?.user_name ?? null);
  const marker = useStore((s) => s.wording.scene_marker);
  const list = useStore((s) => s.messages[channel.id]);
  const shown = useStore((s) => (s.channel ?? s.hostChannel) === channel.id);
  const unread = useStore((s) => unreadOf(channel, s.unread));
  const waiting = useStore((s) => s.digest.items.find((w) => w.channel === channel.id));
  const who = useStore((s) => s.typing[channel.id]);

  const host = channel.kind === "host";
  const favorites = channel.kind === "favorites";
  const title = channelTitle(channel, t, useUserName());
  const last = list?.[list.length - 1];
  const at = lastActivity(channel, list);
  const typing = typingText(who, t, names, user);

  const draft = useStore((s) => (shown ? undefined : s.drafts[channel.id]));
  let preview = "";
  if (draft) {
    preview = t("chatlist.preview.draft", { text: draft.replace(/\s+/g, " ").trim() });
  } else if (last) {
    const text = previewOf(last, marker);
    preview =
      last.author.kind === "user"
        ? t("chatlist.preview.you", { text })
        : channel.kind === "group" || favorites
          ? t("chatlist.preview.author", { name: authorName(last.author, t, names, user), text })
          : text;
  } else if (waiting) {
    preview = activityText(waiting.activity, t);
  }

  return (
    <div className="chat-item">
      <button
        type="button"
        className={`chat-row${shown ? " selected" : ""}${unread > 0 ? " unread" : ""}`}
        title={title}
        aria-current={shown ? "true" : undefined}
        onClick={() => void actions.open(host ? null : channel.id)}
        aria-haspopup={favorites ? undefined : "menu"}
        onKeyDown={(e) => {
          if (favorites || !(e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey))) return;
          e.preventDefault();
          const rect = e.currentTarget.getBoundingClientRect();
          onMenu(channel, rect.left + 24, rect.top + 24);
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          e.currentTarget.focus({ preventScroll: true });
          // The favorites are always on top and always read: there is nothing to do to the row.
          if (!favorites) onMenu(channel, e.clientX, e.clientY);
        }}
      >
        <ChannelAvatar channel={channel} size="l" />
        <span className="chat-main">
          <span className="chat-top">
            <span className="chat-name">
              {channel.kind === "group" && <Icon name="people" size={18} />}
              <span className="chat-title" title={title}>{title}</span>
            </span>
            {at && <time className="chat-time" dateTime={at}>{when(at, t)}</time>}
          </span>
          <span className="chat-bottom">
            <span className={`chat-preview${typing ? " typing" : draft ? " draft" : ""}`} title={typing ?? preview}>{typing ?? preview}</span>
            {(pinned || favorites) && (
              <span className="chat-pin" role="img" aria-label={t("chatlist.pinned")}>
                <Icon name="pin" size={14} />
              </span>
            )}
          </span>
        </span>
      </button>
      {unread > 0 && (
        // A sibling of the row, not inside it: a button cannot hold a button.
        <Badge count={unread} quiet={channel.archived || channel.mode === "disabled"} label={t("chatlist.unread", { count: unread })} title={t("chatlist.mark_read")} onClick={() => void actions.clearUnread(channel.id)} />
      )}
    </div>
  );
}
