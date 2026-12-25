import { Panel, type PanelPages } from "../ui/ayu";
import { useT } from "../i18n";
import { isDark } from "../lib/prefs";
import { useActions, useDispatch, useStore, type SystemPage } from "../store";
import { UserAvatar } from "../ui/Avatar";
import { AboutPage } from "./About";
import { EndpointsPage } from "./Endpoints";
import { AppearancePage, ShortcutsPage, comboText } from "./ChatSettings";
import { LanguagePage } from "./Language";
import { NetworkPage } from "./Network";
import { QuietSection, QuotaSection } from "./Quota";
import { PluginsPage } from "./Plugins";
import { PrivacyPage } from "./Privacy";
import { SavesPage } from "./Saves";
import { LocationForm } from "./Location";
import { StoragePage } from "./Storage";
import { statusLine, useCurrentSave } from "./Profile";

export function SettingsCard({ page }: { page: SystemPage }) {
  const t = useT();
  const dispatch = useDispatch();
  const actions = useActions();
  const combo = comboText(t);
  const settings = useStore((s) => s.settings);
  const tier = useStore((s) => s.quota?.tier);
  const newer = useStore((s) => s.update?.newer ?? false);
  const language = useStore((s) => s.language);
  const sendKey = useStore((s) => s.sendKey);
  const theme = useStore((s) => s.theme);
  const save = useCurrentSave();
  const close = () => dispatch({ type: "drawer", drawer: null });
  const name = settings?.user_name?.trim() || t("user.you");
  const status = statusLine(t, settings?.user_name ?? null);
  const subtitle = status && status !== name ? status : save;
  const profile = () => dispatch({ type: "profile", mode: "view" });
  const pages: PanelPages<SystemPage | "account"> = {
    root: {
      title: t("menu.settings"),
      content: <button type="button" className="settings-head" aria-label={t("menu.profile")} onClick={profile}>
        <UserAvatar size="l" />
        <span className="left-who">
          <span className="left-name">{name}</span>
          {subtitle && <span className="left-sub">{subtitle}</span>}
        </span>
      </button>,
      sections: [
        { rows: ["account", "chats", "endpoints", "quota"] },
        { rows: ["saves", "privacy", "plugins"] },
        { rows: ["advanced", "language", "about"] },
      ],
    },
    account: { title: t("settings.page.account"), icon: "profile", onOpen: profile },
    chats: { title: t("settings.page.chats"), icon: "chat", sections: [
      { rows: ["appearance", "night"] }, { rows: ["input", "shortcuts"] }, { rows: ["quiet"] },
    ] },
    appearance: { title: t("settings.page.appearance"), icon: "chat", content: <AppearancePage /> },
    night: {
      title: t("settings.page.night"), icon: "moon",
      value: t(theme === "system" ? "night.system" : isDark(theme) ? "night.dark" : "night.light"),
      sections: [{
        title: t("menu.night"),
        options: (["system", "light", "dark"] as const).map(mode => ({
          label: t(`night.${mode}`), hint: mode === "system" ? t("night.system.hint") : undefined,
          checked: theme === mode, onChange: () => actions.setTheme(mode),
        })),
      }],
    },
    input: {
      title: t("settings.page.input"), icon: "keyboard",
      value: sendKey === "enter" ? t("chat.send.value.enter") : combo,
      sections: [{
        title: t("chat.send.legend"), note: t("chat.send.hint"),
        options: (["mod", "enter"] as const).map(key => ({
          label: t(`chat.send.${key}`, { combo }), checked: sendKey === key, onChange: () => actions.setSendKey(key),
        })),
      }],
    },
    shortcuts: { title: t("settings.page.shortcuts"), icon: "keyboard", content: <ShortcutsPage /> },
    quiet: { title: t("settings.page.quiet"), icon: "bell", content: <QuietSection /> },
    endpoints: { title: t("settings.page.endpoints"), icon: "server", content: <EndpointsPage /> },
    quota: { title: t("settings.page.quota"), icon: "gauge", content: <QuotaSection />, value: tier ? t(`quota.tier.${tier}`) : undefined },
    saves: { title: t("settings.page.saves"), icon: "bookmark", content: <SavesPage />, value: save ?? undefined },
    privacy: { title: t("settings.page.privacy"), icon: "lock", content: <PrivacyPage /> },
    plugins: { title: t("settings.page.plugins"), icon: "plugin", content: <PluginsPage /> },
    advanced: { title: t("settings.page.advanced"), icon: "system", sections: [{ rows: ["storage", "network"] }] },
    storage: { title: t("settings.page.storage"), icon: "archive", content: <StoragePage /> },
    location: { title: t("settings.page.location"), icon: "folder", parent: "storage", content: <LocationForm /> },
    network: { title: t("settings.page.network"), icon: "network", content: <NetworkPage /> },
    language: { title: t("settings.page.language"), icon: "language", content: <LanguagePage />,
      value: t(language === "english" ? "lang.english" : "lang.corpus") },
    about: { title: t("settings.page.about"), icon: "info", content: <AboutPage />, value: newer ? t("menu.update") : undefined },
  };
  return <Panel pages={pages} page={page} search labels={t} onClose={close}
    onNavigate={tab => { if (tab !== "account") dispatch({ type: "drawer", drawer: { kind: "system", tab } }); }} />;
}
