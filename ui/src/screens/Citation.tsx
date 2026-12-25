import { useId, useEffect, useRef, useState } from "react";
import type { Api, Citation, CitationView } from "../api";
import { useT } from "../i18n";
import { useApi } from "../store";
import { Icon } from "../ui/Icon";
import { ExternalLink } from "../ui/ExternalLink";

// Resolving a citation is a local lookup, never a model call; one request per citation.
const caches = new WeakMap<Api, Map<string, Promise<CitationView | null>>>();
const identity = (c: Citation) => JSON.stringify([c.page, c.revid, c.chunk_id, c.span_from, c.span_to]);

function resolve(api: Api, c: Citation): Promise<CitationView | null> {
  let cache = caches.get(api);
  if (!cache) caches.set(api, cache = new Map());
  const key = identity(c);
  let p = cache.get(key);
  if (!p) {
    // A lookup that failed (or threw) is `null`, and is not remembered: the next try asks again.
    p = api.commands
      .resolveCitation(c)
      .then((r) => (r.status === "ok" ? r.data : null))
      .catch(() => null)
      .then((v) => {
        if (v === null) cache.delete(key);
        return v;
      });
    cache.set(key, p);
  }
  return p;
}

/** `null` while the sources are being looked up; a source that could not be found is `null` inside. */
export function useCitations(cites: Citation[], retry = 0): (CitationView | null)[] | null {
  const api = useApi();
  const key = JSON.stringify(cites.map(identity));
  const [result, setResult] = useState<{ api: Api; key: string; views: (CitationView | null)[] }>();
  useEffect(() => {
    let live = true;
    void Promise.all(cites.map((c) => resolve(api, c))).then((v) => live && setResult({ api, key, views: v }));
    return () => {
      live = false;
    };
    // `key` stands for `cites`, which is a fresh array on every render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, key, retry]);
  return result?.api === api && result.key === key ? result.views : cites.length ? null : [];
}

/** Everything about one source: page, revision, passage, links out. */
export function CitationDetail({ citation, view }: { citation: Citation; view: CitationView | null }) {
  const t = useT();
  if (view === null) return <p className="muted">{t("citation.loading")}</p>;
  return (
    <div className="citation-detail">
      <dl className="citation-meta">
        <div>
          <dt>{t("citation.page")}</dt>
          <dd>{citation.page}</dd>
        </div>
        <div>
          <dt>{t("citation.revid")}</dt>
          <dd>{citation.revid}</dd>
        </div>
      </dl>
      <Passage view={view} />
    </div>
  );
}

function Passage({ view, inline }: { view: CitationView; inline?: boolean }) {
  const t = useT();
  return (
    <>
      {view.status === "updated" && <p className="muted small">{t("citation.stale")}</p>}
      {view.status === "gone" && <p className="muted small">{t("citation.gone")}</p>}
      {view.passage && (
        <blockquote className="passage">
          {!inline && view.passage.header && <p className="passage-header">{view.passage.header}</p>}
          <p>{view.passage.text}</p>
        </blockquote>
      )}
      <p className="citation-links">
        {view.source_url && (
          <ExternalLink href={view.source_url}>
            {t("citation.open")}
          </ExternalLink>
        )}
        {view.revision_url && (
          <ExternalLink href={view.revision_url}>
            {t("citation.open_revision")}
          </ExternalLink>
        )}
      </p>
    </>
  );
}

/**
 * The second fold of a reply's sources: one line per entry (title and page); an entry opens
 * to its original text and page link, and closes again on a second click.
 */
export function SourceEntries({ cites }: { cites: Citation[] }) {
  const t = useT();
  const id = useId();
  const [retry, setRetry] = useState(0);
  const views = useCitations(cites, retry);
  const list = useRef<HTMLOListElement>(null);
  const [open, setOpen] = useState<number | null>(null);
  useEffect(() => {
    if (open === null) return;
    const row = list.current?.children[open];
    const log = row?.closest(".log");
    const fits = (el: Element | null | undefined) => el && log && el.clientHeight <= log.clientHeight;
    const target = [row?.closest(".bubble"), row?.closest(".sources-panel")].find(fits) ?? row;
    target?.scrollIntoView?.({ block: fits(target) ? "nearest" : "start" });
  }, [open, views]);
  return (
    <ol ref={list} className="sources-list" onKeyDown={(event) => {
      if (event.key !== "Escape" || open === null) return;
      event.stopPropagation();
      list.current?.children[open]?.querySelector("button")?.focus();
      setOpen(null);
    }}>
      {cites.map((c, i) => {
        const v = views?.[i] ?? null;
        const title = v?.passage?.header || c.page;
        const here = open === i;
        return (
          <li key={`${c.chunk_id}-${i}`} className="source">
            <button type="button" className="source-line" aria-expanded={here} aria-controls={`${id}-${i}`} onClick={() => setOpen(here ? null : i)}>
              <span aria-hidden="true" className="source-index">{i + 1}</span>
              <span className="source-title">{title}
                {title !== c.page && <small className="muted">{c.page}</small>}
              </span>
              <Icon name="chevron" size={16} />
            </button>
            {here && (
              <div id={`${id}-${i}`} className="source-body">
                {views === null ? (
                  <p className="muted small">{t("citation.loading")}</p>
                ) : v === null ? (
                  <p className="muted small">{t("citation.unavailable")}{" "}
                    <button type="button" className="link" onClick={() => setRetry(retry + 1)}>{t("app.retry")}</button>
                  </p>
                ) : (
                  <>
                    <small className="muted">{t("citation.revid")} {c.revid}</small>
                    <Passage view={v} inline />
                  </>
                )}
              </div>
            )}
          </li>
        );
      })}
    </ol>
  );
}

export function SourcesPanel({ cites, onClose }: { cites: Citation[]; onClose: () => void }) {
  const t = useT();
  const ref = useRef<HTMLElement>(null);

  useEffect(() => {
    ref.current?.focus({ preventScroll: true });
    ref.current?.scrollIntoView?.({ block: "nearest" });
  }, []);

  return (
    <aside ref={ref} className="sources-panel" tabIndex={-1} aria-label={t("sources.title")} onKeyDown={(e) => { if (e.key === "Escape") { e.stopPropagation(); onClose(); } }}>
      <button type="button" className="sources-head" aria-expanded="true" aria-label={t("sources.collapse")} title={t("sources.collapse")} onClick={onClose}>
        <span>{t("sources.title")}</span>
        <span className="sources-chevron">
          <Icon name="chevron" size={18} />
        </span>
      </button>
      <SourceEntries cites={cites} />
    </aside>
  );
}

