import { useId, useLayoutEffect, useState } from "react";
import { Body, Button, Field, Icon, SearchField, Section, Workspace, type WorkspaceTab } from "./ui/ayu";
import { iconNames } from "./ui/Icon";
import "./gallery.css";

/** Standalone development example. No application provider, engine calls or stored preferences. */
export default function Gallery() {
  const [dark, setDark] = useState(new URLSearchParams(location.search).get("theme") !== "light");
  const [enabled, setEnabled] = useState(true);
  const [size, setSize] = useState(22);
  const [example, setExample] = useState("A message in Favorites");
  const [filter, setFilter] = useState("");
  const id = useId();
  const icons = iconNames().filter(name => name.toLowerCase().includes(filter.trim().toLowerCase()));
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = dark ? "dark" : "light";
  }, [dark]);

  const tabs: WorkspaceTab[] = [
    {
      id: "controls", icon: "system", title: "Controls",
      pages: {
        root: {
          title: "Ayu controls",
          sections: [
            { title: "Appearance", rows: [
              { kind: "toggle", icon: "moon", label: "Night mode", checked: dark, onChange: setDark },
              "size",
            ] },
            { title: "Interaction", rows: [
              { kind: "check", icon: "pencil", label: "Enable input", checked: enabled, onChange: setEnabled },
              "form",
            ] },
          ],
        },
        size: { title: "Icon size", icon: "image", value: size + " px", sections: [{
          title: "Size in the icon catalogue",
          options: [18, 22, 24].map(n => ({ label: n + " px", checked: size === n, onChange: () => setSize(n) })),
        }] },
        form: { title: "Form preview", icon: "keyboard", content: <Section><Body>
          <Field label="Preview text" htmlFor={id}>
            <input id={id} disabled={!enabled} value={example} onChange={e => setExample(e.target.value)} />
          </Field>
          <div className="row gallery-actions">
            <Button disabled={!enabled} onClick={() => setEnabled(false)}>Disable</Button>
            <Button variant="secondary" onClick={() => { setEnabled(true); setExample("A message in Favorites"); }}>Reset</Button>
          </div>
        </Body></Section> },
      },
    },
    {
      id: "icons", icon: "image", title: "Icons",
      pages: { root: { title: `Icons · ${icons.length}`, content: <Body>
        <SearchField label="Filter icons" placeholder="Filter icons" value={filter} onChange={e => setFilter(e.target.value)} />
        <div className="gallery-icons">
          {icons.map(name => <div key={name}><Icon name={name} size={size} /><span>{name}</span></div>)}
        </div>
      </Body> } },
    },
  ];
  return <Workspace title="Ayu" tabs={tabs} />;
}
