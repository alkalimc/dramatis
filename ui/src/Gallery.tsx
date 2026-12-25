import { useId, useState } from "react";
import { isDark } from "./lib/prefs";
import { useActions, useStore } from "./store";
import { Body, Button, Card, CardBar, Choices, Field, Icon, Row, SearchField, Section } from "./ui/ayu";
import { iconNames } from "./ui/Icon";
import "./gallery.css";

/** Developer-only catalogue. No file, message, account or storage commands. */
export default function Gallery() {
  const actions = useActions();
  const dark = useStore((s) => isDark(s.theme));
  const [open, setOpen] = useState(true);
  const [enabled, setEnabled] = useState(true);
  const [size, setSize] = useState(22);
  const [example, setExample] = useState("A message in Favorites");
  const [filter, setFilter] = useState("");
  const id = useId();
  const icons = iconNames().filter((name) => name.toLowerCase().includes(filter.trim().toLowerCase()));
  const close = () => setOpen(false);
  if (!open) return null;
  return (
    <Card layout="panel" title="Ayu controls" onClose={close}>
      <CardBar title="Ayu controls" onClose={close} />
      <div className="settings-scroll">
        <Section title="Settings rows">
          <Row kind="toggle" icon="moon" label="Night mode" checked={dark} onChange={(on) => actions.setTheme(on ? "dark" : "light")} />
          <Row kind="check" icon="pencil" label="Enable input" hint="Try keyboard focus and disabled states" checked={enabled} onChange={setEnabled} />
          <Body>
            <Field label="Preview text" htmlFor={id}>
              <input id={id} disabled={!enabled} value={example} onChange={(e) => setExample(e.target.value)} />
            </Field>
            <div className="row gallery-actions">
              <Button disabled={!enabled} onClick={() => setEnabled(false)}>Disable</Button>
              <Button variant="secondary" onClick={() => { setEnabled(true); setSize(22); setFilter(""); setExample("A message in Favorites"); }}>Reset controls</Button>
              <Button variant="text" onClick={close}>Close</Button>
            </div>
          </Body>
        </Section>
        <Section title="Icon size">
          <Choices label="Icon size">
            {[18, 22, 24].map((n) => <Row key={n} kind="choice" group={id} label={n + " px"} checked={size === n} onChange={() => setSize(n)} />)}
          </Choices>
        </Section>
        <Section title={`Icons · ${icons.length}`}>
          <Body>
            <SearchField label="Filter icons" placeholder="Filter icons" value={filter} onChange={(e) => setFilter(e.target.value)} />
            <div className="gallery-icons">
              {icons.map((name) => <div key={name}><Icon name={name} size={size} /><span>{name}</span></div>)}
            </div>
          </Body>
        </Section>
      </div>
    </Card>
  );
}
