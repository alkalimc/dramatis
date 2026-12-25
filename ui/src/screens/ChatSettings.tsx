import { useContext, useId } from "react";
import { AppearanceContext } from "../lib/appearance";
import { Choices, Note, Row, Section } from "../ui/ayu";
import { useT, type T } from "../i18n";
import { isMac, type SendKey } from "../lib/keys";
import type { Theme } from "../store";
import { useActions, useStore } from "../store";

const CHOICES: SendKey[] = ["mod", "enter"];
const THEMES: Theme[] = ["system", "light", "dark"];

/** The key combination that sends when a bare Enter does not: Cmd+Enter on a Mac, Ctrl+Enter elsewhere. */
export const comboText = (t: T) => t(isMac() ? "chat.send.combo.mac" : "chat.send.combo.other");

/** Chat settings, typing page: which Enter sends a message, and the other one adds a line. */
export function InputPage() {
  const t = useT();
  const actions = useActions();
  const sendKey = useStore((s) => s.sendKey);
  const name = useId();
  const combo = comboText(t);
  return (
    <Section title={t("chat.send.legend")}>
      <Choices label={t("chat.send.legend")}>
        {CHOICES.map((c) => (
          <Row key={c} kind="choice" group={name} checked={sendKey === c} onChange={() => actions.setSendKey(c)} label={t(c === "enter" ? "chat.send.enter" : "chat.send.mod", { combo })} />
        ))}
      </Choices>
      <Note>{t("chat.send.hint")}</Note>
    </Section>
  );
}

/** Chat settings, night mode page: follow the system, or stay light or dark. */
export function NightPage() {
  const t = useT();
  const actions = useActions();
  const theme = useStore((s) => s.theme);
  const name = useId();
  return (
    <Section title={t("menu.night")}>
      <Choices label={t("menu.night")}>
        {THEMES.map((c) => (
          <Row key={c} kind="choice" group={name} checked={theme === c} onChange={() => actions.setTheme(c)} label={t(`night.${c}`)} hint={c === "system" ? t("night.system.hint") : undefined} />
        ))}
      </Choices>
    </Section>
  );
}

export function AppearancePage() {
  const t = useT();
  const [prefs, set] = useContext(AppearanceContext);
  const group = useId();
  return <>
    <Section title={t("appearance.size")}>
      <p className="message-sample">{t("appearance.sample")}</p>
      <Choices label={t("appearance.size")}>
        {(["small", "regular", "large"] as const).map((size) =>
          <Row key={size} kind="choice" group={group} label={t(`appearance.${size}`)} checked={size === prefs.size}
            onChange={() => set({ ...prefs, size })} />)}
      </Choices>
    </Section>
    <Section>
      <Row kind="toggle" label={t("appearance.motion")} checked={prefs.reduce} onChange={(reduce) => set({ ...prefs, reduce })} />
    </Section>
  </>;
}

export function ShortcutsPage() {
  const t = useT();
  const enter = useStore((s) => s.sendKey === "enter");
  const mod = isMac() ? "⌘" : "Ctrl + ";
  return <Section>
    {[
      [t("shortcut.all"), mod + "K"], [t("channel.find"), mod + "F"], [t("menu.settings"), mod + ","],
      [t("composer.send"), enter ? "Enter" : comboText(t)], [t("shortcut.line"), enter ? "Shift + Enter" : "Enter"],
      [t("shortcut.back"), "Esc"],
    ].map(([label, value]) => <Row key={label} kind="info" label={label} value={<kbd>{value}</kbd>} />)}
  </Section>;
}
