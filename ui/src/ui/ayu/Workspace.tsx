import { useState, type ReactNode } from "react";
import type { IconName } from "../Icon";
import { Navigation } from "./Navigation";
import { Panel, type PanelPages } from "./Panel";

export type WorkspaceTab = {
  id: string;
  title: string;
  icon: IconName;
  count?: number;
} & ({ pages: PanelPages<string>; content?: never } | { content: ReactNode; pages?: never });

/** Minimal host for configured pages. Applications with their own routing can use Navigation and Panel separately. */
export function Workspace({ title, tabs }: { title: string; tabs: readonly WorkspaceTab[] }) {
  const [selected, select] = useState(tabs[0]?.id);
  const current = tabs.find(tab => tab.id === selected) ?? tabs[0];
  if (!current) return null;
  return (
    <div className="app ayu-workspace">
      <header className="rail">
        <h1 className="sr-only">{title}</h1>
        <Navigation label={title} active={current.id} items={tabs.map(({ id, title, icon, count }) =>
          ({ id, label: title, icon, count, onSelect: () => select(id) }))} />
      </header>
      <main className="stage" key={current.id}>
        {current.pages ? <Panel pages={current.pages} /> : current.content}
      </main>
    </div>
  );
}
