import { ConfirmationProvider } from "./ui/ayu/Confirmation";
import { AppearanceContext, useAppearance } from "./lib/appearance";
import { useEffect, useMemo, useRef, useState } from "react";
import { api as defaultApi, type Api } from "./api";
import { useT } from "./i18n";
import { createActions, createStore, Provider, subscribe, useActions, useDispatch, useStore, type Drawer, type Page, type Store } from "./store";
import { ErrorBar, InlineError } from "./ui/ErrorBar";
import { unreadOf } from "./lib/chats";
import { DOCK_MIN_REM, LIST_FOLDS } from "./lib/breakpoints";
import { inLibrary } from "./lib/library";
import { readFresh } from "./lib/fresh";
import { isDark } from "./lib/prefs";
import { Icon, IconButton, Navigation, type Destination } from "./ui/ayu";
import { BackToTop } from "./ui/BackToTop";
import { ErrorBoundary } from "./ui/ErrorBoundary";
import { ChatList } from "./screens/ChatList";
import { FirstOpen } from "./screens/FirstOpen";
import { ForwardDialog } from "./screens/Forward";
import { GroupDialog } from "./screens/Group";
import { destinations, folders } from "./frontend.config";
import { GroupInfo } from "./screens/GroupInfo";
import { Main } from "./screens/Home";
import { HostCard, HostDrawer, PersonCard, PersonDrawer } from "./screens/Person";
import { LeftDrawer, ProfileCard } from "./screens/Profile";
import { ContactsCard } from "./screens/Contacts";
import { SettingsCard } from "./screens/Settings";
import { ChangedScreen } from "./screens/Changed";
import { UnlockScreen } from "./screens/Unlock";
import { AvatarStep, CorpusSetup, SavePicker, UpdateStep } from "./screens/Welcome";
import { ConnectStep } from "./screens/Connect";
import { needsSetup } from "./screens/EndpointEditor";

/** Wire a store and actions to an api, subscribe to its events, and render the app. */
export function App({ api = defaultApi, store: given }: { api?: Api; store?: Store }) {
  const store = useMemo(() => given ?? createStore(), [given]);
  const actions = useMemo(() => createActions(api, store), [api, store]);

  useEffect(() => {
    let off: (() => void) | undefined;
    let live = true;
    void subscribe(api, store, actions).then((unsub) => {
      if (live) off = unsub;
      else unsub();
    });
    void actions.boot();
    const view = import.meta.env.DEV && api.mock ? new URLSearchParams(location.search).get("view") : null;
    if (view) void import("./dev").then((m) => m.applyDevView(view, store, actions));
    return () => {
      live = false;
      off?.();
    };
  }, [api, store, actions]);

  return (
    <Provider store={store} api={api} actions={actions}>
      <ConfirmationProvider><Guarded /></ConfirmationProvider>
    </Provider>
  );
}

/** A crash inside the app shows the error in the corpus wording once that has loaded. */
function Guarded() {
  const t = useT();
  return (
    <ErrorBoundary t={t}>
      <Shell />
    </ErrorBoundary>
  );
}

function Shell() {
  const appearance = useAppearance();
  return <AppearanceContext.Provider value={appearance}><Workspace /></AppearanceContext.Provider>;
}

function Workspace() {
  const dispatch = useDispatch();
  const listOnly = useStore((s) => s.singlePane && (s.browsing || s.find !== null));
  useEffect(() => {
    if (typeof matchMedia !== "function") return;
    const media = matchMedia(`(max-width: ${LIST_FOLDS}px)`);
    const sync = () => dispatch({ type: "singlePane", on: media.matches });
    sync();
    media.addEventListener("change", sync);
    return () => media.removeEventListener("change", sync);
  }, [dispatch]);
  const t = useT();
  const status = useStore((s) => s.status);
  const personCard = useStore((s) => s.personCard);
  const hostCard = useStore((s) => s.hostCard);
  const update = useStore((s) => s.update);
  const group = useStore((s) => s.groupDialog);
  const forwarding = useStore((s) => s.forwarding);
  const drawer = useStore((s) => s.drawer);
  const statusError = useStore((s) => s.loadErrors.status);
  const wordingError = useStore((s) => s.loadErrors.wording);
  const full = useStore((s) => s.status?.form === "full" && Boolean(s.hostChannel));
  const menuOpen = useStore((s) => s.menuOpen);
  const profile = useStore((s) => s.profile);
  const actions = useActions();
  // Opening a row marks it read in actions.open. Also handle resuming the same
  // conversation by closing the list or widening the window without opening a row.
  const selected = useStore((s) => s.channel ?? s.hostChannel);
  const covered = useRef<string | null>(null);
  useEffect(() => {
    if (!listOnly && selected && covered.current === selected) void actions.markShownRead();
    covered.current = listOnly ? selected : null;
  }, [actions, listOnly, selected]);
  const endpoints = useStore((s) => s.endpoints);
  // Whether this window began on the first-run name form, so the model step can follow it.
  const firstRun = useRef(false);
  if (status?.needs_setup) firstRun.current = true;
  const [avatarDone, setAvatarDone] = useState(false);
  const [modelDone, setModelDone] = useState(false);
  // A step the user went back to, when the usual order would skip it.
  const [forced, setForced] = useState<"name" | "model" | null>(null);
  const modelMissing = endpoints !== null && needsSetup(endpoints);
  usePresence();
  useTheme();
  const [body, setBody] = useState<HTMLElement | null>(null);
  useNarrowPanel(body);
  // Native controls and screen readers follow the document's language.
  const locale = t("locale");
  useEffect(() => {
    document.documentElement.lang = locale;
  }, [locale]);

  if (!status) {
    return statusError ? (
      <main className="refused">
        <InlineError error={statusError} onRetry={() => void actions.boot()} />
      </main>
    ) : (
      <p className="loading" role="status">
        {t("app.loading")}
      </p>
    );
  }
  if (status.changed_elsewhere) return <ChangedScreen />;
  if (status.locked) return <UnlockScreen />;
  if (status.corpus.state !== "loaded") return <CorpusSetup corpus={status.corpus} />;
  if (status.save === null) return <SavePicker />;
  // The model step follows the name on a first run, and only then: afterwards the
  // endpoints page in settings is where this lives.
  // Each step can go back one. The first one can only leave the new-save flow, when this
  // window began with a save made by it: back to where the user came from, empty save deleted.
  const fresh = readFresh();
  const leave =
    fresh && fresh.name === status.save
      ? async () => {
          if ((await actions.cancelFresh(fresh)) === "switched") window.location.reload();
        }
      : undefined;
  if (forced === "name") {
    return (
      <FirstOpen
        onBack={leave}
        onDone={() => {
          setForced(null);
          setAvatarDone(false);
        }}
      />
    );
  }
  if (status.needs_setup) return <FirstOpen onBack={leave} />;
  if (firstRun.current && !avatarDone) return <AvatarStep onDone={() => setAvatarDone(true)} onBack={() => setForced("name")} />;
  if (firstRun.current && (forced === "model" || (!modelDone && modelMissing))) {
    return (
      <ConnectStep
        onDone={() => {
          setModelDone(true);
          setForced(null);
          void actions.boot();
        }}
        onBack={() => {
          setForced(null);
          setModelDone(false);
          setAvatarDone(false);
        }}
      />
    );
  }

  // The one question about checking for updates, asked once per home, after any first-run steps.
  if (update && !update.asked) return <UpdateStep onBack={firstRun.current ? () => setForced("model") : undefined} />;

  return (
    <div className={`app${full ? listOnly ? " list-only" : " detail" : ""}`}>
      <Rail full={full} />
      {full && <ChatList />}
      <div className="stage">
        {wordingError && <p className="banner">{t("app.wording.failed")}</p>}
        <div className="body" ref={setBody}>
          <Main />
          {drawer && drawer.kind !== "system" && drawer.kind !== "contacts" && <DrawerPane drawer={drawer} />}
        </div>
      </div>
      <ErrorBar />
      {menuOpen && <LeftDrawer />}
      {drawer?.kind === "contacts" && <ContactsCard />}
      {drawer?.kind === "system" && <SettingsCard page={drawer.tab} />}
      {profile && <ProfileCard mode={profile} />}
      {personCard && <PersonCard id={personCard} />}
      {hostCard && <HostCard />}
      {group && <GroupDialog />}
      {forwarding && <ForwardDialog message={forwarding} />}
    </div>
  );
}

/** Coming back to a hidden window is a presence event; the engine decides if it counts. */
function usePresence() {
  const actions = useActions();
  const full = useStore((s) => s.status?.form === "full" && !s.status.needs_setup);
  useEffect(() => {
    if (!full) return;
    const onVisible = () => {
      if (document.hidden) return;
      void actions.markShownRead();
      void actions.presence();
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [actions, full]);
}

/** The stored light/dark choice (or the system's) onto the page, following the system live. */
function useTheme() {
  const theme = useStore((s) => s.theme);
  useEffect(() => {
    const root = document.documentElement;
    const apply = () => {
      root.dataset.theme = isDark(theme) ? "dark" : "light";
    };
    apply();
    if (theme !== "system" || typeof matchMedia !== "function") return;
    const query = matchMedia("(prefers-color-scheme: light)");
    query.addEventListener("change", apply);
    return () => query.removeEventListener("change", apply);
  }, [theme]);
}

/**
 * Shrinking the window closes the right panel first (the chat list folds after that, see
 * `layout.css`). The panel docks only while the box it sits in, beside the chat list, is
 * `DOCK_MIN_REM` wide; when that box gets narrower than this, an open panel is closed once
 * and can then be opened again as an overlay. The same number is the container query in
 * the stylesheet, so what is seen and what is closed agree.
 */
function useNarrowPanel(body: HTMLElement | null) {
  const dispatch = useDispatch();
  useEffect(() => {
    if (!body || typeof ResizeObserver !== "function") return;
    let docked: boolean | null = null;
    const watch = new ResizeObserver((entries) => {
      const width = entries[entries.length - 1]?.contentRect.width ?? 0;
      const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 15;
      const now = width >= DOCK_MIN_REM * rem;
      if (docked === true && !now) dispatch({ type: "narrow" });
      docked = now;
    });
    watch.observe(body);
    return () => watch.disconnect();
  }, [body, dispatch]);
}

/** The narrow left rail: the main sections as icon and short label. */
function Rail({ full }: { full: boolean }) {
  const t = useT();
  const dispatch = useDispatch();
  const view = useStore((s) => s.listView);
  const channels = useStore((s) => s.channels);
  const unread = useStore((s) => s.unread);
  const visibleFolders = full ? folders : (["chats"] as const);
  const away = useStore((s) => s.away);
  const library = useStore((s) => s.library);
  const libOn = useStore(inLibrary);
  const page = useStore((s) => s.page);
  const current = page ?? (libOn ? "library" : view === "archived" ? "chats" : view);
  const items: Destination[] = visibleFolders.map(folder => ({
    id: folder,
    label: t(`nav.${folder}`),
    icon: folder === "chats" ? "chats" : "folder",
    count: channels.filter(c => (folder === "chats" || (!c.archived && c.kind === folder)) && unreadOf(c, unread) > 0).length,
    onSelect: () => {
      dispatch({ type: "library", on: false });
      dispatch({ type: "page", page: null });
      dispatch({ type: "listView", view: folder });
    },
  }));
  items.push({ id: "library", icon: "library", label: t("nav.library"), onSelect: () => dispatch({ type: "library", on: !library }) });
  for (const id of Object.keys(destinations) as Page[]) {
    items.push({ id, icon: destinations[id].icon, label: t(`nav.${id}`),
      onSelect: () => dispatch({ type: "page", page: page === id ? null : id }) });
  }

  return (
    <header className="rail">
      <h1 className="sr-only">{t("host.name")}</h1>
      <button type="button" className="rail-menu" aria-label={t("menu.open")} title={t("menu.open")} aria-haspopup="dialog" onClick={() => dispatch({ type: "menu", open: true })}>
        <Icon name="menu" size={26} />
        {away && <span className="rail-away" aria-hidden="true" />}
      </button>
      <Navigation label={t("nav.label")} active={current} items={items} />
    </header>
  );
}

function DrawerPane({ drawer }: { drawer: Drawer }) {
  const t = useT();
  const dispatch = useDispatch();
  const ref = useRef<HTMLElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const kind = drawer.kind;
  useEffect(() => {
    ref.current?.focus({ preventScroll: true });
    scroll.current?.scrollTo?.({ top: 0 });
  }, [kind]);
  return (
    <aside
      ref={ref}
      className="drawer"
      tabIndex={-1}
      aria-label={drawer.kind === "channel" ? t("channel.group_info") : drawer.kind === "host" ? t("host.name") : t("nav.roster")}
      onKeyDown={(e) => e.key === "Escape" && dispatch({ type: "drawer", drawer: null })}
    >
      <IconButton className="close" icon="close" label={t("drawer.close")} onClick={() => dispatch({ type: "drawer", drawer: null })} />
      <div ref={scroll} className="drawer-scroll">
        {drawer.kind === "person" && <PersonDrawer id={drawer.id} />}
        {drawer.kind === "host" && <HostDrawer />}
        {drawer.kind === "channel" && <GroupInfo id={drawer.id} />}
      </div>
      <BackToTop scroller={scroll} />
    </aside>
  );
}
