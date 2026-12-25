import { CardBar, Card, IconButton, Note, Row, SearchField, Section, SettingsPage, type IconName } from "../ui/ayu";
import { useLayoutEffect, useState, useRef, type KeyboardEvent } from "react";
import { useT, type T } from "../i18n";
import { isDark } from "../lib/prefs";
import { useDispatch, useStore, type SystemPage } from "../store";
import { UserAvatar } from "../ui/Avatar";
import { AboutPage } from "./About";
import { EndpointsPage } from "./Endpoints";
import { AppearancePage, ShortcutsPage, InputPage, NightPage, comboText } from "./ChatSettings";
import { LanguagePage } from "./Language";
import { NetworkPage } from "./Network";
import { QuietSection, QuotaSection } from "./Quota";
import { PluginsPage } from "./Plugins";
import { PrivacyPage } from "./Privacy";
import { SavesPage } from "./Saves";
import { LocationForm } from "./Location";
import { StoragePage } from "./Storage";
import { statusLine, useCurrentSave } from "./Profile";

export type Sub = Exclude<SystemPage, "root">;

const ICON: Record<Sub, IconName> = {
  appearance: "chat",
  shortcuts: "keyboard",
  chats: "chat",
  night: "moon",
  input: "keyboard",
  quiet: "bell",
  endpoints: "server",
  quota: "gauge",
  saves: "bookmark",
  privacy: "lock",
  plugins: "plugin",
  advanced: "system",
  storage: "archive",
  location: "folder",
  network: "network",
  language: "language",
  about: "info",
};

/** The main page, in bands: who and what the app talks to, the user's data, the app itself. */
const ROOT: Sub[][] = [
  ["chats", "endpoints", "quota"],
  ["saves", "privacy", "plugins"],
  ["advanced", "language", "about"],
];

/** Pages that are lists of sub-pages. */
export const CHILDREN: Partial<Record<Sub, Sub[]>> = {
  chats: ["appearance", "night", "input", "shortcuts", "quiet"],
  advanced: ["storage", "network"],
};

/** The page one level up from `page`; the main page for the top pages. */
export function parentOf(page: Sub): SystemPage {
  if (page === "location") return "storage";
  for (const [parent, kids] of Object.entries(CHILDREN)) if (kids?.includes(page)) return parent as Sub;
  return "root";
}

const label = (t: T, p: Sub) => t(`settings.page.${p}`);

/** Keys that are the user typing or choosing in a control, not the card. */
const editing = (el: EventTarget) => el instanceof HTMLElement && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) && !(el instanceof HTMLInputElement && /^(checkbox|radio|button)$/.test(el.type)));

/**
 * Settings as a centred card of one size: a header (back, title, close) over a scrolling
 * body that is the main list or one page. Escape goes up one level, then closes the root card.
 */
export function SettingsCard({ page }: { page: SystemPage }) {
  const t = useT();
  const dispatch = useDispatch();
  const settings = useStore((s) => s.settings);
  const tier = useStore((s) => s.quota?.tier);
  const newer = useStore((s) => s.update?.newer ?? false);
  const language = useStore((s) => s.language);
  const sendKey = useStore((s) => s.sendKey);
  const theme = useStore((s) => s.theme);
  const save = useCurrentSave();
  const close = () => dispatch({ type: "drawer", drawer: null });
  const go = (p: SystemPage) => dispatch({ type: "drawer", drawer: { kind: "system", tab: p } });
  const name = settings?.user_name?.trim() || t("user.you");
  const status = statusLine(t, settings?.user_name ?? null);
  const subtitle = status && status !== name ? status : save;
  const [search, setSearch] = useState<string | null>(null);
  const query = search?.trim().toLowerCase() ?? "";
  const matches = (Object.keys(ICON) as Sub[]).filter((key) => label(t, key).toLowerCase().includes(query));
  const accountMatch = t("settings.page.account").toLowerCase().includes(query);
  const up = page === "root" ? null : parentOf(page);
  // Moving to another page removes the button that was pressed; focus goes to the page so Escape and Backspace keep working.
  const body = useRef<HTMLDivElement>(null);
  const shown = useRef<SystemPage | null>(page === "root" ? page : null);
  const offsets = useRef(new Map<SystemPage, number>());
  useLayoutEffect(() => {
    if (shown.current !== page && body.current) {
      body.current.scrollTop = offsets.current.get(page) ?? 0;
      body.current.focus({ preventScroll: true });
      setSearch(null);
    }
    shown.current = page;
  }, [page]);

  const valueOf = (p: Sub): string | undefined => {
    switch (p) {
      case "quota":
        return tier ? t(`quota.tier.${tier}`) : undefined;
      case "saves":
        return save ?? undefined;
      case "language":
        return t(language === "english" ? "lang.english" : "lang.corpus");
      case "input":
        return sendKey === "enter" ? t("chat.send.value.enter") : comboText(t);
      case "night":
        return t(theme === "system" ? "night.system" : isDark(theme) ? "night.dark" : "night.light");
      case "about":
        return newer ? t("menu.update") : undefined;
      default:
        return undefined;
    }
  };
  const nav = (p: Sub) => <Row key={p} icon={ICON[p]} label={label(t, p)} value={valueOf(p)} onClick={() => go(p)} />;

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === "Escape" && search !== null) {
      e.stopPropagation();
      setSearch(null);
      body.current?.focus();
      return;
    }
    if (up !== null && (e.key === "Escape" || (e.key === "Backspace" && !editing(e.target)))) {
      e.stopPropagation();
      e.preventDefault();
      go(up);
    }
  };

  return (
    <Card layout="panel" title={t("menu.settings")} onClose={close} className="settings-card">
      <div className="settings-shell" onKeyDown={onKeyDown}>
        <CardBar title={page === "root" ? t("menu.settings") : label(t, page)} onBack={up === null ? undefined : () => go(up)} onClose={close}>
          {page === "root" && <IconButton icon="search" label={t("settings.search")} aria-pressed={search !== null} onClick={() => setSearch(search === null ? "" : null)} />}
        </CardBar>
        {search !== null && (
          <div className="ayu-search">
            <SearchField label={t("settings.search")} autoFocus value={search} onChange={(e) => setSearch(e.target.value)} />
          </div>
        )}
        <div className="settings-scroll" ref={body} onScroll={(e) => { if (search === null) offsets.current.set(page, e.currentTarget.scrollTop); }} tabIndex={-1}>
          {page === "root" && query ? (
            <Section>
              {accountMatch && <Row icon="profile" label={t("settings.page.account")} onClick={() => dispatch({ type: "profile", mode: "view" })} />}
              {matches.map(nav)}
              {!accountMatch && !matches.length && <Note role="status">{t("settings.search.empty")}</Note>}
            </Section>
          ) : page === "root" ? (
            <>
              <button type="button" className="settings-head" aria-label={t("menu.profile")} onClick={() => dispatch({ type: "profile", mode: "view" })}>
                <UserAvatar size="l" />
                <span className="left-who">
                  <span className="left-name">{name}</span>
                  {subtitle && <span className="left-sub">{subtitle}</span>}
                </span>
              </button>
              {ROOT.map((group, i) => (
                <Section key={i}>
                  {i === 0 && <Row icon="profile" label={t("settings.page.account")} onClick={() => dispatch({ type: "profile", mode: "view" })} />}
                  {group.map(nav)}
                </Section>
              ))}
            </>
          ) : page === "storage" || page === "location" ? (
            <>
              <div hidden={page !== "storage"}>
                <SettingsPage label={label(t, "storage")}><StoragePage /></SettingsPage>
              </div>
              {page === "location" && <SettingsPage label={label(t, page)}><LocationForm /></SettingsPage>}
            </>
          ) : (
            <SettingsPage label={label(t, page)}>{CHILDREN[page] ? <Section>{CHILDREN[page]!.map(nav)}</Section> : <PageBody page={page} />}</SettingsPage>
          )}
        </div>
      </div>
    </Card>
  );
}

/** The page behind a leaf of the tree. */
function PageBody({ page }: { page: Sub }) {
  switch (page) {
    case "night":
      return <NightPage />;
    case "appearance":
      return <AppearancePage />;
    case "shortcuts":
      return <ShortcutsPage />;
    case "input":
      return <InputPage />;
    case "quiet":
      return <QuietSection />;
    case "quota":
      return <QuotaSection />;
    case "endpoints":
      return <EndpointsPage />;
    case "saves":
      return <SavesPage />;
    case "privacy":
      return <PrivacyPage />;
    case "plugins":
      return <PluginsPage />;
    case "network":
      return <NetworkPage />;
    case "language":
      return <LanguagePage />;
    case "about":
      return <AboutPage />;
    default:
      return null;
  }
}
