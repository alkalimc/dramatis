import { useContext, useId } from "react";
import { AppearanceContext } from "../lib/appearance";
import { Choices, Row, Section } from "../ui/ayu";
import { useT, type T } from "../i18n";
import { isMac } from "../lib/keys";
import { useStore } from "../store";

/** The key combination that sends when a bare Enter does not: Cmd+Enter on a Mac, Ctrl+Enter elsewhere. */
export const comboText = (t: T) => t(isMac() ? "chat.send.combo.mac" : "chat.send.combo.other");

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
      [t("shortcut.reply"), mod + "↑ / ↓"], [t("message.actions"), "Shift + F10"],
      [t("shortcut.back"), "Esc"],
    ].map(([label, value]) => <Row key={label} kind="info" label={label} value={<kbd>{value}</kbd>} />)}
  </Section>;
}
