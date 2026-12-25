import { useConfirm } from "../ui/ayu/Confirmation";
import { Button, IconButton, Note, Row, Section } from "../ui/ayu";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { StorageKind, StorageUsage } from "../api";
import { useT } from "../i18n";
import { useActions, useApi, useDispatch, useStore } from "../store";
import { Icon } from "../ui/Icon";

import { sizeText } from "../lib/size";

const R = 50 / Math.PI; // a circle whose circumference is 100, so a dash length is a percent
const GAP = 0.6;

/** A ring of the shares, drawn in plain SVG; the legend beside it carries the same numbers in words. */
function Donut({ parts, label, centre }: { parts: { kind: StorageKind; pct: number }[]; label: string; centre: string }) {
  let at = 0;
  return (
    <div className="storage-donut" role="img" aria-label={label}>
      <svg viewBox="0 0 42 42" aria-hidden="true">
        <circle className="storage-track" cx="21" cy="21" r={R} />
        {parts.map((p) => {
          const len = p.pct - (parts.length > 1 ? Math.min(GAP, p.pct / 4) : 0);
          const el = <circle key={p.kind} className={`storage-arc storage-k-${p.kind}`} cx="21" cy="21" r={R} strokeDasharray={`${len} ${100 - len}`} strokeDashoffset={-at} />;
          at += p.pct;
          return el;
        })}
      </svg>
      <span className="storage-centre" aria-hidden="true">
        {centre}
      </span>
    </div>
  );
}

/** The overview is read-only apart from explicitly selected, regenerable caches. */
export function StoragePage() {
  const t = useT();
  const api = useApi();
  const actions = useActions();
  const dispatch = useDispatch();
  const folder = useStore((s) => s.status?.home_dir);
  const confirmAction = useConfirm();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const sequence = useRef(0);
  const [usage, setUsage] = useState<StorageUsage | null>(null);
  const [off, setOff] = useState<Set<StorageKind>>(new Set());
  const [note, setNote] = useState("");

  const refresh = useCallback(async () => {
    const request = ++sequence.current;
    setBusy(true);
    setFailed(false);
    setNote("");
    const u = await actions.attempt(api.commands.storageUsage());
    if (request !== sequence.current) return;
    if (u) setUsage(u);
    else setFailed(true);
    setBusy(false);
  }, [actions, api]);
  useEffect(() => {
    void refresh();
    return () => { sequence.current++; };
  }, [refresh]);

  const picked = useMemo(() => usage?.categories.filter((c) => c.clearable && c.kb > 0 && !off.has(c.kind)) ?? [], [usage, off]);
  const pickedKb = picked.reduce((sum, c) => sum + c.kb, 0);
  if (!usage) return (
    <Section>
      <Note role="status">{t(failed ? "storage.failed" : "app.loading")}</Note>
      {failed && <Row kind="button" icon="reset" onClick={refresh} label={t("app.retry")} />}
    </Section>
  );

  const shown = usage.categories.filter((c) => c.kb > 0);
  const total = Math.max(usage.total_kb, 1);
  const cache = usage.categories.filter((c) => c.clearable).reduce((sum, c) => sum + c.kb, 0);
  const pct = (kb: number) => kb && kb * 100 < total ? "<1%" : `${Math.round(kb * 100 / total)}%`;
  const kinds = (k: StorageKind) => t(`storage.kind.${k}`);
  const clear = async () => {
    if (busy || !pickedKb) return;
    const accepted = await confirmAction(t("storage.confirmAction"), <>
      <p>{t("storage.clear.confirm", { size: sizeText(t, pickedKb) })}</p>
      <ul>{picked.map((c) => <li key={c.kind}>{kinds(c.kind)} · {sizeText(t, c.kb)}</li>)}</ul>
    </>);
    if (!accepted) return;
    setBusy(true);
    setNote(t("storage.clearing"));
    const next = await actions.attempt(api.commands.clearStorage(picked.map((c) => c.kind)));
    setBusy(false);
    if (!next) return setNote(t("storage.clear.failed"));
    const remaining = next.categories.filter((c) => picked.some((p) => p.kind === c.kind)).reduce((n, c) => n + c.kb, 0);
    setUsage(next);
    setNote(t("storage.cleared", { size: sizeText(t, Math.max(0, pickedKb - remaining)) }));
  };

  return (
    <>
      <Section className="storage">
        <div className="storage-overview">
          <Donut
            parts={shown.map((c) => ({ kind: c.kind, pct: (c.kb / total) * 100 }))}
            label={t("storage.chart", { parts: shown.map((c) => `${kinds(c.kind)} ${pct(c.kb)}`).join(", ") || t("storage.empty") })}
            centre={sizeText(t, usage.total_kb)}
          />
          <div>
            <h3>{t("storage.usage")}</h3>
            <p>{t("storage.cacheSize", { size: sizeText(t, cache) })}</p>
          </div>
          <IconButton icon="reset" label={t("storage.refresh")} disabled={busy} onClick={refresh} />
        </div>
        {failed && <Note role="alert">{t("storage.failed")}</Note>}
        {[true, false].map((clearable) => (
          <div key={String(clearable)} className="storage-group">
            <h3 className="sx-title">{t(clearable ? "storage.manage" : "storage.kept")}</h3>
            <ul className="storage-list">
              {usage.categories.filter((c) => c.clearable === clearable).map((c) => {
                const Wrap = clearable ? "label" : "div";
                return (
                  <li key={c.kind}>
                    <Wrap className={`storage-row storage-k-${c.kind}`}>
                      <span className="storage-swatch" aria-hidden="true" />
                      <span className="storage-what">
                        <span className="storage-name">{kinds(c.kind)} <span className="storage-pct">{pct(c.kb)}</span></span>
                        <span className="muted small">
                          {t(`storage.note.${c.kind}`)} · {c.files === 1 ? t("storage.file") : t("storage.files", { count: c.files })}
                        </span>
                      </span>
                      <span className="storage-size">{sizeText(t, c.kb)}</span>
                      {clearable && (
                        <span className="storage-select">
                          <input type="checkbox" aria-label={kinds(c.kind)} disabled={busy || !c.kb}
                            checked={c.kb > 0 && !off.has(c.kind)}
                            onChange={(e) => {
                              const next = new Set(off);
                              if (e.target.checked) next.delete(c.kind);
                              else next.add(c.kind);
                              setOff(next);
                              setNote("");
                            }} />
                          <Icon name="check" size={16} />
                        </span>
                      )}
                    </Wrap>
                  </li>
                );
              })}
            </ul>
            {clearable && (
              <div className="cache-actions">
                <Button wide disabled={busy || !pickedKb} onClick={clear}>
                  {pickedKb ? t("storage.clear", { size: sizeText(t, pickedKb) }) : t("storage.nothing")}
                </Button>
                <p className="muted small" role="status">{note || t("storage.hint")}</p>
              </div>
            )}
          </div>
        ))}
      </Section>
      <Section>
        <Row icon="folder" label={t("settings.page.location")} hint={folder}
          onClick={() => dispatch({ type: "drawer", drawer: { kind: "system", tab: "location" } })} />
      </Section>

      <Section title={t("storage.saves")}>
        {usage.saves.map((s) => (
          <Row key={s.name} kind="info" icon="bookmark" label={s.name} hint={s.current ? t("saves.current") : undefined} value={sizeText(t, s.kb)} />
        ))}
        <Note>{t("storage.pictures", { count: usage.pictures, size: sizeText(t, usage.picture_kb) })}</Note>
      </Section>

      <Section title={t("storage.limit.title")}>
        <Note>{t("storage.limit", { size: sizeText(t, usage.cache_limit_kb) })}</Note>
      </Section>
    </>
  );
}
