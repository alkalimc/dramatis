import { useReplyGesture } from "./useReplyGesture";
import { clearHighlight, jumpTo } from "../lib/jump";
import { MenuEntries } from "../ui/Menu";
import { IconButton } from "../ui/ayu";
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { settle } from "../api";
import type { ChannelId, ChannelSummary, Message, PersonRef } from "../api";
import { useT, useUserName } from "../i18n";
import { channelTitle } from "../lib/chats";
import { authorName, dayKey, dayLabel, sameAuthor, typingText } from "../lib/format";
import { createPortal } from "react-dom";
import { IMAGE_ACCEPT, transferredFiles } from "../lib/attachment";
import { AttachmentReview, useAttachment } from "./Attachment";
import { insertNewline, isMac, isNewlineKey, isSendKey } from "../lib/keys";
import { filterMembers, insertMention, mentionAt } from "../lib/mention";
import { isBlank } from "../lib/scene";
import { useActions, useApi, useDispatch, useStore } from "../store";
import { quotaExhaustedLine } from "../lib/quota";
import { Badge } from "../ui/Badge";
import { InlineError } from "../ui/ErrorBar";
import { Icon } from "../ui/Icon";
import { ActionLines, MessageView, StreamView, QuoteBlock } from "./Message";
import { useChatMenu } from "./chatMenu";
import { PersonRow, personEntry } from "./PeopleList";

const NO_MESSAGES: Message[] = [];

/** Ids of this channel's streams. Selecting the joined string keeps the body from re-rendering on every token. */
function useStreamIds(channel: ChannelId): string[] {
  const key = useStore((s) =>
    Object.entries(s.streams)
      .filter(([, st]) => st.channel === channel)
      .map(([id]) => id)
      .join("\n"),
  );
  return useMemo(() => (key ? key.split("\n") : []), [key]);
}

/** Messages by one speaker this close together read as one run of bubbles. */
const RUN_GAP_MS = 5 * 60_000;

function continues(a: Message, b: Message): boolean {
  return !a.service && !b.service && sameAuthor(a.author, b.author) && Math.abs(Date.parse(b.at) - Date.parse(a.at)) < RUN_GAP_MS;
}

/** One conversation: the header, the log, anything being written, and the composer. */
export function ChannelView({ channel, pinned, after }: { channel: ChannelId; pinned?: ReactNode; after?: (m: Message, i: number) => ReactNode }) {
  const t = useT();
  const actions = useActions();
  const dispatch = useDispatch();
  const messages = useStore((s) => s.messages[channel] ?? NO_MESSAGES);
  const done = useStore((s) => s.historyDone[channel] ?? false);
  const tts = useStore((s) => Boolean(s.endpoints?.roles?.tts));
  const streams = useStreamIds(channel);
  const log = useRef<HTMLDivElement>(null);
  useReplyGesture(log, messages);
  const stick = useRef(true);
  const historyError = useStore((s) => s.loadErrors[`history:${channel}`]);
  const typing = useStore((s) => Boolean(s.typing[channel]));
  const waiting = useStore((s) => Boolean(s.awaiting[channel]));
  const isHost = useStore((s) => s.hostChannel === channel);
  const favorites = useStore((s) => s.channels.find((c) => c.id === channel)?.kind === "favorites");
  const quota = useStore((s) => s.quota);
  const exhausted = isHost ? quotaExhaustedLine(quota, t) : null;
  const lastMessage = messages[messages.length - 1];
  const find = useStore((s) => s.find);
  const shown = messages;
  const marker = useStore((s) => s.wording.scene_marker);
  // Runs are read across messages that draw nothing: their neighbours are the ones on screen.
  const { prev, next } = useMemo(() => {
    const drawn = shown.map((m) => !isBlank(m, marker));
    const prev: number[] = [];
    const next: number[] = [];
    let last = -1;
    for (let i = 0; i < shown.length; i++) {
      prev[i] = last;
      if (drawn[i]) last = i;
    }
    last = -1;
    for (let i = shown.length - 1; i >= 0; i--) {
      next[i] = last;
      if (drawn[i]) last = i;
    }
    return { prev, next };
  }, [shown, marker]);

  useEffect(() => {
    void actions.loadHistory(channel);
  }, [actions, channel]);

  // Follow new messages only when the reader is already at the bottom.
  useLayoutEffect(() => {
    const el = log.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [messages, streams, waiting]);
  const follow = useCallback(() => {
    const el = log.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, []);

  // How far from the newest message the reader is, and how many arrived while away.
  const [away, setAway] = useState(0);
  const [unseen, setUnseen] = useState(0);
  const seen = useRef(messages.length);
  useEffect(() => {
    if (stick.current) setUnseen(0);
    else setUnseen((n) => n + Math.max(0, messages.length - seen.current));
    seen.current = messages.length;
  }, [messages.length]);

  const onScroll = () => {
    const el = log.current;
    if (!el) return;
    const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
    stick.current = gap < 48;
    setAway(gap < 160 ? 0 : gap);
    if (gap < 48) setUnseen(0);
  };
  const toBottom = () => {
    const el = log.current;
    if (el) el.scrollTop = el.scrollHeight;
  };

  return (
    <section className="channel" aria-label={t("composer.label")}>
      <ChannelHeader channel={channel} finding={find !== null} onFind={() => dispatch({ type: "find", query: find === null ? "" : null })} />
      {pinned}
      <div className="log-wrap">
      <div ref={log} className="log" onScroll={onScroll} role="log" aria-live="polite" aria-relevant="additions" tabIndex={0}>
        {!done && messages.length > 0 && (
          <button type="button" className="link earlier" onClick={() => actions.loadHistory(channel, true)}>
            {t("channel.earlier")}
          </button>
        )}
        {messages.length === 0 && streams.length === 0 && <p className="muted empty">{t(favorites ? "favorites.empty" : "channel.empty")}</p>}
        {shown.map((m, i) => (
          <div key={m.id} className="log-item">
            {(i === 0 || dayKey(m.at) !== dayKey(shown[i - 1].at)) && (
              <p className="date-pill" role="separator">
                <time dateTime={m.at}>{dayLabel(m.at, t)}</time>
              </p>
            )}
            <MessageView
              message={m}
              showPlay={tts}
              first={!(prev[i] >= 0 && continues(shown[prev[i]], m))}
              last={!(next[i] >= 0 && continues(m, shown[next[i]]))}
            />
            {after?.(m, i)}
          </div>
        ))}
        {streams.map((id) => (
          <PendingActions key={id} id={id} channel={channel} last={lastMessage} onGrow={follow} />
        ))}
        {waiting && streams.length === 0 && !typing && (
          <p className="muted awaiting" role="status">
            {t("message.awaiting")}
          </p>
        )}
        <TurnFailed channel={channel} />
        {exhausted && <p className="host-line">{exhausted}</p>}
        {historyError && <InlineError error={historyError} onRetry={() => void actions.loadHistory(channel)} />}
      </div>
      {away > 0 && (
        <button type="button" className="to-bottom round" aria-label={t("channel.latest")} title={t("channel.latest")} onClick={toBottom}>
          {unseen > 0 && <Badge count={unseen} className="to-bottom-count" decorative />}
          <Icon name="down" size={24} />
        </button>
      )}
      </div>
      <Composer key={channel} channel={channel} />
    </section>
  );
}

/** Why the last turn here ended without a reply, until the next send or activity. */
function TurnFailed({ channel }: { channel: ChannelId }) {
  const t = useT();
  const failure = useStore((s) => s.failures[channel]);
  const names = useStore((s) => s.names);
  const user = useStore((s) => s.settings?.user_name ?? null);
  const actions = useActions();
  // The user's message the failed turn answered, when nothing came after it.
  const unanswered = useStore((s) => {
    const list = s.messages[channel] ?? [];
    const last = list[list.length - 1];
    return last && last.author.kind === "user" && !last.service ? last : null;
  });
  if (!failure) return null;
  return (
    <p className="turn-failed" role="alert">
      {t(`error.turn.${failure.reason}`, { name: authorName(failure.author, t, names, user) })}
      {unanswered && (
        <>
          {" "}
          <button type="button" className="link" onClick={() => void actions.resendNow(channel, unanswered.id)}>
            {t("error.turn.resend")}
          </button>
        </>
      )}
    </p>
  );
}

function PendingActions({ id, channel, last, onGrow }: { id: string; channel: ChannelId; last?: Message; onGrow: () => void }) {
  const stream = useStore((s) => s.streams[id]);
  const pending = useStore((s) => s.pendingActions[id]);
  const text = stream?.text;
  useLayoutEffect(onGrow, [text, pending, onGrow]);
  if (!stream) return null;
  const first = !(last && sameAuthor(last.author, stream.author));
  return (
    <>
      {pending && <ActionLines author={stream.author} actions={pending} />}
      <StreamView author={stream.author} text={stream.text} channel={channel} first={first} />
    </>
  );
}

export function Composer({ channel }: { channel: ChannelId }) {
  const t = useT();
  const sendKey = useStore((s) => s.sendKey);
  const api = useApi();
  const actions = useActions();
  const dispatch = useDispatch();
  const id = useId();
  const saved = useStore((s) => s.drafts[channel] ?? "");
  const [text, setText] = useState(saved);
  const transfer = useRef<AbortController | null>(null);
  const [upload, setUpload] = useState<{ bytes?: number } | null>(null);
  useEffect(() => () => transfer.current?.abort(), []);
  const [originalFile, setOriginalFile] = useState<File | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [tray, setTray] = useState(false);
  const file = useRef<HTMLInputElement>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  const form = useRef<HTMLFormElement>(null);
  const pending = useAttachment(form, box, busy);
  const item = pending.attachment;
  const image = item?.kind === "picture" ? item.image : null;
  const original = !!item && item.file === originalFile;
  const error = pending.error ? t(pending.error === "unsupported" && api.documents ? "attach.unsupported_file" : `attach.${pending.error}`) : failed ? t("attach.failed") : "";
  useEffect(() => {
    setOriginalFile(null);
    setFailed(false);
  }, [item]);
  useEffect(() => {
    const input = file.current;
    const cancel = () => { if (!pending.review) box.current?.focus(); };
    input?.addEventListener("cancel", cancel);
    return () => input?.removeEventListener("cancel", cancel);
  }, [pending.review]);
  const restore = useStore((s) => (s.restore?.channel === channel ? s.restore : null));
  const kind = useStore((s) => s.channels.find((c) => c.id === channel)?.kind);
  const members = useStore((s) => (s.channels.find((c) => c.id === channel)?.kind === "group" ? s.channels.find((c) => c.id === channel)?.participants : undefined));
  const history = useStore((s) => s.messages[channel] ?? NO_MESSAGES);
  const replyTo = useStore((s) => s.replies[channel]);
  const names = useStore((s) => s.names);
  const user = useStore((s) => s.settings?.user_name ?? null);
  const marker = useStore((s) => s.wording.scene_marker);
  const note = kind === "favorites";

  // `@` in a group opens the members; the caret says which word is being typed.
  const [caret, setCaret] = useState(0);
  const [pick, setPick] = useState(0);
  const [dismissed, setDismissed] = useState<number | null>(null);
  const typed = members ? mentionAt(text, caret) : null;
  const options = useMemo(() => (typed && members ? filterMembers(members, typed.query) : []), [typed?.query, members]);
  const listing = typed !== null && typed.start !== dismissed && options.length > 0;
  const chosen = Math.min(pick, Math.max(0, options.length - 1));
  const after = useRef<number | null>(null);

  // A message taken back returns here: ahead of whatever was already being typed.
  useEffect(() => {
    if (!restore) return;
    setText((cur) => (cur.trim() ? `${restore.text}\n${cur}` : restore.text));
    dispatch({ type: "restore", restore: null });
    box.current?.focus();
  }, [restore, dispatch]);

  // What is typed stays with the conversation: leaving and coming back finds it again.
  useEffect(() => {
    if (saved !== text) dispatch({ type: "draft", channel, text });
  }, [saved, channel, text, dispatch]);

  // Grow with the text up to the CSS max height, then scroll.
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${el.scrollHeight}px`;
  }, [text]);

  // A reply asked for from a message: write straight away.
  useEffect(() => {
    if (replyTo) box.current?.focus();
  }, [replyTo]);
  useLayoutEffect(() => {
    if (replyTo) return () => clearHighlight(replyTo.id);
  }, [replyTo?.id]);

  // The caret goes after an inserted `@name` or line break.
  useLayoutEffect(() => {
    if (after.current === null || !box.current) return;
    box.current.setSelectionRange(after.current, after.current);
    setCaret(after.current);
    after.current = null;
  }, [text]);

  const take = (m: PersonRef) => {
    if (!typed) return;
    const next = insertMention(text, typed, caret, m.name);
    after.current = next.caret;
    setText(next.text);
    setPick(0);
    box.current?.focus();
  };

  const send = async () => {
    if (busy || pending.reading || (!text.trim() && !item)) return;
    const document = item && (item.kind === "document" || original) ? item.file : null;
    if (document && !api.documents) return setFailed(true);
    setBusy(true);
    // Replies arrive as events; until the first one, say so. Set before the call so an
    // early event cannot be overtaken, and undone if the send itself fails. A note in
    // the favorites is answered by no one.
    if (!note) dispatch({ type: "awaiting", channel, on: true });
    setFailed(false);
    const reply = replyTo?.id ?? null;
    let sent: boolean;
    let stopped = false;
    if (document && api.documents) {
      const controller = new AbortController();
      transfer.current = controller;
      setUpload({});
      const transport = api.documents;
      const result = await settle(Promise.resolve().then(() => transport.send(channel, document, text.trim(), reply, {
        signal: controller.signal,
        onProgress(bytes) {
          if (transfer.current !== controller || controller.signal.aborted || !Number.isFinite(bytes)) return;
          setUpload((prev) => ({ bytes: Math.min(document.size, Math.max(prev?.bytes ?? 0, bytes)) }));
        },
      })));
      sent = result.ok;
      stopped = controller.signal.aborted;
      transfer.current = null;
      setUpload(null);
    } else {
      sent = await actions.attempt(api.commands.sendMessage(channel, text.trim(), image, reply)) !== undefined;
    }
    setBusy(false);
    if (!sent) {
      if (item && !stopped) setFailed(true);
      if (!note) dispatch({ type: "awaiting", channel, on: false });
      return;
    }
    setText("");
    pending.reset();
    if (replyTo) dispatch({ type: "reply", channel, message: null });
  };

  const replyName = replyTo ? authorName(replyTo.author, t, names, user) : "";

  return (
    <>
      {pending.dragging && <div className="file-drop" role="status">
        <Icon name="attach" size={44} />
        <strong>{t(api.documents ? "attach.drop.files" : "attach.drop")}</strong>
        <span>{t("attach.drop.hint")}</span>
        {!api.documents && <small>{t("attach.pictureHint")}</small>}
      </div>}
      {pending.review && item && createPortal(
        <AttachmentReview item={item} caption={text} onCaption={setText} onCancel={pending.reset} upload={upload} onStop={() => transfer.current?.abort()}
          onReplace={() => file.current?.click()} onSend={() => void send()} busy={busy || pending.reading}
          sendKey={sendKey} error={error} original={original} onOriginal={(on) => setOriginalFile(on ? item.file : null)} />, document.body)}
      <form ref={form}
        className="composer"
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        {replyTo && (
          <div className="reply-bar" role="group" aria-label={t("composer.reply", { name: replyName })}>
            <Icon name="reply" size={20} />
            <QuoteBlock quote={replyTo} onJump={() => box.current?.focus()} />
            <button type="button" className="round small" aria-label={t("composer.reply.cancel")} title={t("composer.reply.cancel")} onClick={() => dispatch({ type: "reply", channel, message: null })}>
              <Icon name="close" size={16} />
            </button>
          </div>
        )}
        {pending.reading && !pending.review && <span role="status">{t("attach.reading")}</span>}
        {error && !pending.review && <div role="alert" className="row danger">{error}
          <button type="button" className="round small" aria-label={t("group.cancel")} onClick={() => { pending.setError(null); setFailed(false); }}><Icon name="close" size={16} /></button>
        </div>}
        {image && !pending.review && (
          <div className="attached chip-attached">
            <button type="button" disabled={busy} aria-label={t("attach.review")} onClick={() => pending.setReview(true)}>
              <img src={`data:${image.mime};base64,${image.data_base64}`} alt={t("composer.image.preview")} />
            </button>
            <button type="button" className="round small" aria-label={t("composer.image.remove")} title={t("composer.image.remove")} disabled={busy} onClick={pending.reset}>
              <Icon name="close" size={16} />
            </button>
          </div>
        )}
        <div className="composer-row">
          <input
            ref={file}
            type="file"
            accept={[IMAGE_ACCEPT, ...(api.documents?.accept ?? [])].join(",")} disabled={busy}
            className="sr-only"
            tabIndex={-1}
            aria-hidden="true"
            onChange={(e) => {
              const files = Array.from(e.currentTarget.files ?? []);
              e.currentTarget.value = "";
              void pending.stage(files);
            }}
          />
          {/* The paperclip opens the picker at once; hovering or focusing it lists the kinds that work. */}
          <div
            className="attach"
            onMouseEnter={() => setTray(true)}
            onMouseLeave={() => setTray(false)}
            onFocus={() => setTray(true)}
            onBlur={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setTray(false);
            }}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                setTray(true);
                const anchor = e.currentTarget;
                requestAnimationFrame(() => anchor.querySelector<HTMLElement>('[role="menuitem"]')?.focus());
              }
              if (e.key === "Escape" && tray) {
                e.currentTarget.querySelector("button")?.focus();
                e.stopPropagation();
                setTray(false);
              }
            }}
          >
            <button
              type="button"
              className="round"
              disabled={busy}
              aria-haspopup="menu" aria-expanded={tray}
              aria-label={t("composer.attach")}
              title={t("composer.attach")}
              onClick={() => {
                setTray(false);
                file.current?.click();
              }}
            >
              <Icon name="attach" />
            </button>
            {tray && (
              <div className="attach-tray">
                <div className="menu-pop" role="menu" aria-label={t("composer.attach")}>
                  <MenuEntries onClose={() => setTray(false)} items={[{
                    label: t(api.documents ? "attach.pick" : "composer.image"),
                    icon: "image",
                    onSelect: () => file.current?.click(),
                  }]} />
                </div>
              </div>
            )}
          </div>
          <label htmlFor={id} className="sr-only">
            {t("composer.label")}
          </label>
          <div className="composer-field">
            {listing && (
              <ul className="mention-pop" role="listbox" aria-label={t("composer.mention")}>
                {options.map((m, i) => (
                  <li key={m.id} id={`${id}-m${i}`} role="option" aria-selected={i === chosen} className={i === chosen ? "on" : undefined}>
                    <PersonRow entry={personEntry(m)} size="s" tabIndex={-1} keepFocus onPick={() => take(m)} />
                  </li>
                ))}
              </ul>
            )}
            <textarea
              ref={box}
              onBlur={() => { if (replyTo) clearHighlight(replyTo.id); }}
              id={id}
              rows={1}
              aria-describedby={`${id}-hint`}
              aria-keyshortcuts={sendKey === "enter" ? "Enter" : isMac() ? "Meta+Enter" : "Control+Enter"}
              aria-autocomplete={members ? "list" : undefined}
              aria-activedescendant={listing ? `${id}-m${chosen}` : undefined}
              value={text}
              placeholder={t(note ? "composer.note" : "composer.placeholder")}
              onChange={(e) => {
                setText(e.target.value);
                setCaret(e.target.selectionStart);
                setPick(0);
                setDismissed(null);
              }}
              onSelect={(e) => setCaret(e.currentTarget.selectionStart)}
              readOnly={busy}
              onPaste={(e) => {
                // A picture on the clipboard becomes the attachment; plain text pastes as usual.
                const files = transferredFiles(e.clipboardData);
                if (!files.length) return;
                e.preventDefault();
                void pending.stage(files, false);
              }}
              onKeyDown={(e) => {
                // A bare Enter that sends still picks from the mention list when it is open.
                if (isSendKey(e, sendKey) && !(listing && sendKey === "enter")) {
                  e.preventDefault();
                  void send();
                  return;
                }
                if (isNewlineKey(e, sendKey)) {
                  e.preventDefault();
                  insertNewline(e.currentTarget, (value, at) => {
                    after.current = at;
                    setText(value);
                  });
                  return;
                }
                if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                if (!busy && !listing && !e.altKey && !e.shiftKey && (isMac() ? e.metaKey : e.ctrlKey)
                  && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
                  const visible = history.filter(m => !isBlank(m, marker));
                  const index = replyTo ? visible.findIndex(m => m.id === replyTo.id) : visible.length;
                  const step = e.key === "ArrowUp" ? -1 : 1;
                  if (index < 0 || (!replyTo && step > 0) || !visible.length) return;
                  e.preventDefault();
                  const message = visible[Math.max(0, index + step)] ?? null;
                  dispatch({ type: "reply", channel, message });
                  if (message) jumpTo(message.id);
                  return;
                }
                if (e.key === "Escape" && !listing && item && !busy) {
                  e.stopPropagation();
                  pending.reset();
                  return;
                }
                if (listing) {
                  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                    e.preventDefault();
                    setPick((chosen + (e.key === "ArrowDown" ? 1 : options.length - 1)) % options.length);
                  } else if ((e.key === "Enter" || e.key === "Tab") && !e.shiftKey) {
                    e.preventDefault();
                    take(options[chosen]);
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    e.stopPropagation();
                    setDismissed(typed?.start ?? null);
                  }
                  return;
                }
                // Escape drops the reply being written.
                if (e.key === "Escape" && replyTo) {
                  e.stopPropagation();
                  dispatch({ type: "reply", channel, message: null });
                }
              }}
            />
          </div>
          <button type="submit" className="round send" aria-label={t("composer.send")} title={t("composer.send")} disabled={busy || pending.reading || (!text.trim() && !item)} aria-busy={busy}>
            <Icon name="send" />
          </button>
        </div>
        <p id={`${id}-hint`} className="sr-only">
          {t(`composer.hint.${sendKey === "enter" ? "enter." : ""}${isMac() ? "mac" : "other"}` as const)}
        </p>
      </form>
    </>
  );
}

/** Title bar of a conversation: picture, name, who is typing or how many are here, and the tools. */
export function ChannelHeader({ channel, finding = false, onFind }: { channel: ChannelId; finding?: boolean; onFind?: () => void }) {
  const t = useT();
  const dispatch = useDispatch();
  const view = useStore((s) => s.listView);
  const listed = useStore((s) => s.channels.find((c) => c.id === channel) ?? (s.temp?.id === channel ? s.temp : undefined));
  const isHost = useStore((s) => s.hostChannel === channel);
  const who = useStore((s) => s.typing[channel]);
  const names = useStore((s) => s.names);
  const user = useStore((s) => s.settings?.user_name ?? null);
  const drawer = useStore((s) => s.drawer);
  const menu = useChatMenu();
  const typing = typingText(who, t, names, user);
  const me = useUserName();

  const summary: ChannelSummary | undefined = listed ?? (isHost ? ({ id: channel, kind: "host", origin: "system", participants: [], topic: null, mode: "enabled", last_at: null, name: null, avatar: null, archived: false, unread: 0 } satisfies ChannelSummary) : undefined);
  if (!summary) return typing ? <header className="channel-header"><p className="subtitle typing" role="status">{typing}</p></header> : null;

  const person = summary.kind === "direct" ? summary.participants[0] : undefined;
  const info =
    summary.kind === "group" ? ({ kind: "channel", id: channel } as const) : summary.kind === "host" ? ({ kind: "host" } as const) : person ? ({ kind: "person", id: person.id } as const) : null;
  // The same icon opens the info panel and closes it again.
  const infoOpen = Boolean(info && drawer && drawer.kind === info.kind && (info.kind === "host" || (drawer.kind !== "host" && drawer.id === info.id)));
  // The user is a member of every group they are in.
  const fallback =
    summary.kind === "host"
      ? t("host.role")
      : summary.kind === "favorites"
        ? t("favorites.subtitle")
        : summary.kind === "group"
          ? t("group.members.count", { count: summary.participants.length + 1 })
          : t(`mode.${summary.mode}`);

  return (
    <header className="channel-header">
      <IconButton icon="back" className="list-back" label={t("chatlist.back")} onClick={() => dispatch({ type: "listView", view })} />
      <div className="titles">
        <h2 title={channelTitle(summary, t, me)}>{channelTitle(summary, t, me)}</h2>
        <p className={`subtitle${typing ? " typing" : ""}`} role="status">
          {typing ?? fallback}
        </p>
      </div>
      {onFind && <IconButton icon="search" label={t("channel.find")} aria-pressed={finding} onClick={onFind} />}
      {info && (
        <IconButton
          icon="panel"
          label={t(summary.kind === "group" ? "channel.group_info" : "channel.person_page")}
          aria-pressed={infoOpen}
          onClick={() => dispatch({ type: "drawer", drawer: infoOpen ? null : info })}
        />
      )}
      {summary.kind !== "favorites" && (
        <IconButton
          icon="more"
          label={t("channel.more")}
          aria-haspopup="menu"
          onClick={(e) => {
            const r = e.currentTarget.getBoundingClientRect();
            menu.show(summary, r.right - 200, r.bottom + 4);
          }}
        />
      )}
      {menu.menu}
    </header>
  );
}
