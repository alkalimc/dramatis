import type { FactKind, FactView } from "../api";

/** The classes the world page groups memories into, in the order they show. */
export const CLASSES: FactKind[] = ["fact", "plan", "event", "hurt"];

/** How a plan stands: waiting or raised and still to settle (open), or ended. */
export type PlanState = "open" | "raised" | "done" | "dropped" | "lapsed";

export function planState(f: FactView): PlanState {
  return f.outcome ?? "open";
}

/** A plan still to be settled: not yet raised, or raised and not ended. */
export function isOpenPlan(f: FactView): boolean {
  return f.kind === "plan" && !f.retracted && (f.outcome === null || f.outcome === "raised");
}

/**
 * The memories grouped by class, classes with nothing left out. Newest first, except plans:
 * the open ones come first, soonest due first, then the ended ones, newest first.
 */
export function byClass(facts: FactView[]): { kind: FactKind; items: FactView[] }[] {
  const newest = (a: FactView, b: FactView) => b.created_at.localeCompare(a.created_at);
  const soonest = (a: FactView, b: FactView) => (a.due ?? "").localeCompare(b.due ?? "");
  const group = (kind: FactKind) => {
    const items = facts.filter((f) => f.kind === kind);
    if (kind !== "plan") return items.sort(newest);
    return [...items.filter(isOpenPlan).sort(soonest), ...items.filter((f) => !isOpenPlan(f)).sort(newest)];
  };
  return CLASSES.map((kind) => ({ kind, items: group(kind) })).filter((g) => g.items.length > 0);
}
