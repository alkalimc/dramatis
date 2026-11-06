import { useId, useRef, useState } from "react";
import type { FactScope, FactView, PlanMark } from "../api";
import { useT } from "../i18n";
import { audienceText, when } from "../lib/format";
import { useQuery } from "../lib/useQuery";
import { byClass, isOpenPlan, planState } from "../lib/world";
import { BackToTop } from "../ui/BackToTop";
import { InlineError } from "../ui/ErrorBar";
import { useActions, useApi, useStore } from "../store";

const SCOPES: FactScope[] = ["all", "world", "own", "plan", "hurt", "deleted"];

/** Every emergent memory with who can recall it: the one place visibility surfaces. */
export function WorldPage() {
  const t = useT();
  const api = useApi();
  const version = useStore((s) => s.worldVersion);
  const [scope, setScope] = useState<FactScope>("all");
  const scroll = useRef<HTMLDivElement>(null);
  const { data: list, error, loading, reload } = useQuery(() => api.commands.facts({ scope, person: null }), [api, scope, version]);
  // Cards by class: facts, plans (the open ones first), events, relationship. Each is deletable.
  const groups = byClass(list?.items ?? []);

  return (
    <div className="main page">
      <div ref={scroll} className="page-scroll">
        <div className="drawer-body page-body world">
          <header className="drawer-head">
            <h2>{t("world.title")}</h2>
            {list && <p className="muted">{t("world.counts", { total: list.total, deleted: list.deleted })}</p>}
          </header>
          <div className="chips" role="group" aria-label={t("world.filter")}>
            {SCOPES.map((s) => (
              <button key={s} type="button" className={`chip${scope === s ? " on" : ""}`} aria-pressed={scope === s} onClick={() => setScope(s)}>
                {t(`world.scope.${s}`)}
              </button>
            ))}
          </div>
          {error && <InlineError error={error} onRetry={reload} />}
          {loading && !list && (
            <p className="muted" role="status">
              {t("app.loading")}
            </p>
          )}
          {list && groups.length === 0 && <p className="muted">{t("world.empty")}</p>}
          {groups.map((g) => (
            <section key={g.kind} className="memory-class" aria-label={t(`world.class.${g.kind}`)}>
              <h3>
                {t(`world.class.${g.kind}`)} <span className="muted small">{g.items.length}</span>
              </h3>
              <ul className="facts">
                {g.items.map((f) => (
                  <FactRow key={f.id} fact={f} onChange={reload} />
                ))}
              </ul>
            </section>
          ))}
        </div>
      </div>
      <BackToTop scroller={scroll} />
    </div>
  );
}

function FactRow({ fact, onChange }: { fact: FactView; onChange: () => void }) {
  const t = useT();
  const api = useApi();
  const { attempt } = useActions();
  const names = useStore((s) => s.names);
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(fact.text);
  const id = useId();

  const run = async (p: ReturnType<typeof api.commands.deleteFact>) => {
    if ((await attempt(p)) !== undefined) onChange();
  };
  const save = async () => {
    if (!text.trim()) return;
    if ((await attempt(api.commands.editFact(fact.id, text.trim()))) !== undefined) {
      setEditing(false);
      onChange();
    }
  };

  const hurt = fact.kind === "hurt";
  const about = fact.subject?.kind === "person" ? (names[fact.subject.id] ?? t("person.unknown")) : t("person.unknown");
  const isPlan = fact.kind === "plan";
  const settle = async (mark: PlanMark) => {
    if ((await attempt(api.commands.settlePlan(fact.id, mark))) !== undefined) onChange();
  };
  // Only the user's own kinds of memory are re-wordable; a hurt is a quote, kept or dropped.
  const editable = !hurt && !fact.retracted;

  return (
    <li className={`fact${fact.retracted ? " retracted" : ""}`}>
      {editing ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <label htmlFor={id} className="sr-only">
            {t("world.edit.label")}
          </label>
          <textarea id={id} rows={2} value={text} onChange={(e) => setText(e.target.value)} autoFocus />
          <p className="row end">
            <button type="button" className="ghost" onClick={() => setEditing(false)}>
              {t("world.edit.cancel")}
            </button>
            <button type="submit">{t("world.edit.save")}</button>
          </p>
        </form>
      ) : (
        <p className="fact-text">
          {fact.retracted ? <del>{fact.text}</del> : hurt ? <q>{fact.text}</q> : fact.text}
          {fact.retracted && <span className="sr-only"> ({t("world.deleted")})</span>}
        </p>
      )}
      <p className="fact-meta">
        <span>{t(`world.kind.${fact.kind}`)}</span>
        {" · "}
        <span>{hurt ? t("world.hurt.effect", { name: about }) : audienceText(fact.audience, t)}</span>
        {fact.due && (
          <>
            {" · "}
            <span>{t("world.due", { when: when(fact.due, t) })}</span>
          </>
        )}
        {isPlan && fact.owner && (
          <>
            {" · "}
            <span>{t(`world.plan.owner.${fact.owner}`)}</span>
          </>
        )}
        {isPlan && (
          <>
            {" · "}
            <span>{t(`world.plan.state.${planState(fact)}`)}</span>
          </>
        )}
      </p>
      {!editing && (
        <p className="row fact-actions">
          {fact.retracted ? (
            <button type="button" className="ghost" onClick={() => run(api.commands.restoreFact(fact.id))}>
              {t("world.restore")}
            </button>
          ) : (
            <>
              {isOpenPlan(fact) && (
                <>
                  <button type="button" className="ghost" onClick={() => settle("done")}>
                    {t("world.plan.done")}
                  </button>
                  <button type="button" className="ghost" onClick={() => settle("dropped")}>
                    {t("world.plan.drop")}
                  </button>
                </>
              )}
              {editable && (
                <button type="button" className="ghost" onClick={() => setEditing(true)}>
                  {t("world.edit")}
                </button>
              )}
              <button type="button" className="ghost" onClick={() => run(api.commands.deleteFact(fact.id))}>
                {t("world.delete")}
              </button>
            </>
          )}
        </p>
      )}
    </li>
  );
}
