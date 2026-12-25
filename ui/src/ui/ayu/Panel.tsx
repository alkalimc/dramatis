import { useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { en } from "../../i18n/en";
import type { IconName } from "../Icon";
import { Card, IconButton, PanelBar, SearchField } from "./Primitives";
import { Choices, Note, Row, Section, SettingsPage, type RowProps } from "./Rows";

type Option = { label: string; hint?: string; checked: boolean; onChange: () => void };
type Group<K> = { note?: string } & (
  | { title?: string; rows: readonly (K | RowProps)[] }
  | { title: string; options: readonly Option[] }
);

/** A string links to a page. An object uses the same contract as a hand-written Row. */
type PanelPage<K extends string> = {
  title: string;
  icon?: IconName;
  value?: string;
  sections?: readonly Group<K>[];
  content?: ReactNode;
  /** For a link inside custom content. Keep that content mounted on the child page. */
  parent?: K;
  onOpen?: () => void;
};
export type PanelPages<K extends string> = Record<K, PanelPage<NoInfer<K> | "root">> & { root: PanelPage<NoInfer<K> | "root"> };

type Props<K extends string> = {
  pages: PanelPages<K>;
  /** Omit for an embedded, non-modal page. */
  onClose?: () => void;
  search?: boolean;
  labels?: (key: "chatlist.back" | "drawer.close" | "settings.search" | "settings.search.empty") => string;
} & ({ page: K | "root"; onNavigate: (id: K | "root") => void } | { page?: never; onNavigate?: never });

const editing = (el: EventTarget) => el instanceof HTMLElement && (el.isContentEditable ||
  el.matches('textarea,select,input:not([type="checkbox"],[type="radio"],[type="button"])'));

/** Works without the application store. Supply page/onNavigate only for external routing. */
export function Panel<K extends string>({ pages, page, onNavigate, onClose, search = false, labels = key => en[key] }: Props<K>) {
  type Id = K | "root";
  const groupId = useId();
  const [local, setLocal] = useState<Id>("root");
  const current = page ?? local;
  const ids = Object.keys(pages) as Id[];
  const active = pages[current];
  const parent = active.parent ?? ids.find(id => pages[id].sections?.some(s => "rows" in s && s.rows.includes(current))) ?? "root";
  const [query, setQuery] = useState<string | null>(null);
  const term = query?.trim().toLowerCase();
  const body = useRef<HTMLDivElement>(null);
  const offsets = useRef(new Map<Id, number>());
  const previous = useRef<Id | null>(current === "root" ? current : null);
  useLayoutEffect(() => {
    if (previous.current !== current && body.current) {
      body.current.scrollTop = offsets.current.get(current) ?? 0;
      body.current.focus({ preventScroll: true });
      setQuery(null);
    }
    previous.current = current;
  }, [current]);

  const go = (id: Id) => {
    const action = pages[id].onOpen;
    if (action) action();
    else (onNavigate ?? setLocal)(id);
  };
  const back = current === "root" ? undefined : () => go(parent);
  const keyDown = (e: KeyboardEvent) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229 || e.defaultPrevented) return;
    if (e.key === "Escape" && query !== null) {
      setQuery(null);
      body.current?.focus();
    } else if (back && (e.key === "Escape" || (e.key === "Backspace" && !editing(e.target)))) back();
    else return;
    e.preventDefault();
    e.stopPropagation();
  };
  const link = (id: Id) => {
    const item = pages[id];
    if (!item) throw new Error(`Unknown panel page "${id}" linked from "${current}"`);
    return <Row key={id} label={item.title} icon={item.icon} value={item.value} onClick={() => go(id)} />;
  };
  const render = (id: Id) => {
    const item = pages[id];
    const children = <>
      {item.content}
      {item.sections?.map((group, i) => (
        <Section title={group.title} key={i}>
          {"rows" in group ? group.rows.map((row, j) => typeof row === "string" ? link(row) : <Row key={j} {...row} />) :
            <Choices label={group.title}>
              {group.options.map((option, j) => <Row key={j} kind="choice" group={`${groupId}-${id}-${i}`} {...option} />)}
            </Choices>}
          {group.note && <Note>{group.note}</Note>}
        </Section>
      ))}
    </>;
    return id === "root" ? children : <SettingsPage label={item.title}>{children}</SettingsPage>;
  };
  const matches = term ? ids.filter(id => id !== "root" && pages[id].title.toLowerCase().includes(term)) : [];
  const base = active.parent ?? current;
  const shell = (
    <div className="settings-shell" onKeyDown={keyDown}>
      <PanelBar title={active.title} onBack={back} onClose={onClose} back={labels("chatlist.back")} close={labels("drawer.close")}>
        {search && current === "root" && <IconButton icon="search" label={labels("settings.search")} aria-pressed={query !== null}
          onClick={() => setQuery(query === null ? "" : null)} />}
      </PanelBar>
      {query !== null && <div className="ayu-search">
        <SearchField autoFocus label={labels("settings.search")} value={query} onChange={e => setQuery(e.target.value)} />
      </div>}
      <div className="settings-scroll" ref={body} tabIndex={-1}
        onScroll={e => { if (query === null) offsets.current.set(current, e.currentTarget.scrollTop); }}>
        {term ? <Section>{matches.length ? matches.map(link) : <Note role="status">{labels("settings.search.empty")}</Note>}</Section> : <>
          <div key={base} hidden={base !== current}>{render(base)}</div>
          {base !== current && render(current)}
        </>}
      </div>
    </div>
  );
  return onClose
    ? <Card layout="panel" title={pages.root.title} onClose={onClose} className="settings-card">{shell}</Card>
    : shell;
}
