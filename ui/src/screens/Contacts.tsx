import { CardBar, Card } from "../ui/ayu";
import { useState } from "react";
import { useT } from "../i18n";
import { activityText } from "../lib/format";
import { hasPersona } from "../lib/persona";
import { useActions, useDispatch, useStore } from "../store";
import { PeopleSearch, personEntry } from "./PeopleList";

/** Everyone on the roster in one searchable list; a click opens the conversation with them. */
export function ContactsCard() {
  const t = useT();
  const dispatch = useDispatch();
  const actions = useActions();
  const roster = useStore((s) => s.roster);
  const [q, setQ] = useState("");
  const close = () => dispatch({ type: "drawer", drawer: null });
  const term = q.trim().toLowerCase();
  const rows = (roster?.groups ?? []).flatMap((g) => g.rows).filter((r) => r.mode !== "disabled" && (!term || r.person.name.toLowerCase().includes(term)));

  return (
    <Card layout="panel" title={t("menu.contacts")} onClose={close} className="contacts-card">
      <CardBar title={t("menu.contacts")} onClose={close} />
      <PeopleSearch
        value={q}
        onChange={setQ}
        placeholder={t("chatlist.search")}
        listLabel={t("menu.contacts")}
        entries={rows.map((r) => personEntry(r.person, { secondary: r.recent ? activityText(r.recent, t) : t(`mode.${r.mode}`), disabled: !hasPersona(r) }))}
        empty={term ? t("chatlist.search.empty") : t("roster.empty")}
        size="l"
        autoFocus
        onPick={(e) => void actions.openDirect(e.key)}
      />
    </Card>
  );
}
