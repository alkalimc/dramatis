import type { FactView } from "../api";
import { byClass, isOpenPlan, planState } from "./world";

const fact = (id: string, over: Partial<FactView>, minutesAgo = 0): FactView => ({
  id,
  author: { kind: "user" },
  audience: { kind: "world" },
  kind: "fact",
  subject: null,
  owner: null,
  due: null,
  delivered: false,
  outcome: null,
  text: id,
  retracted: false,
  created_at: new Date(Date.UTC(2026, 0, 1, 12, 0) - minutesAgo * 60_000).toISOString(),
  ...over,
});

const plan = (id: string, over: Partial<FactView>, minutesAgo = 0) => fact(id, { kind: "plan", owner: "both", due: "2026-02-01T10:00:00Z", ...over }, minutesAgo);

test("memories group by class in a fixed order, empty classes left out", () => {
  const groups = byClass([fact("h", { kind: "hurt" }), fact("e", { kind: "event" }), plan("p", {}), fact("f1", {}, 1), fact("f2", {}, 0)]);
  expect(groups.map((g) => g.kind)).toEqual(["fact", "plan", "event", "hurt"]);
  expect(groups[0].items.map((f) => f.id)).toEqual(["f2", "f1"]);
  expect(byClass([fact("e", { kind: "event" })]).map((g) => g.kind)).toEqual(["event"]);
});

test("open plans come first, soonest due first, then the ended ones", () => {
  const later = plan("later", { due: "2026-03-01T10:00:00Z" }, 5);
  const soon = plan("soon", { due: "2026-02-01T10:00:00Z", outcome: "raised" }, 6);
  const done = plan("done", { outcome: "done" }, 0);
  const dropped = plan("dropped", { outcome: "dropped" }, 3);
  const [{ items }] = byClass([done, later, dropped, soon]);
  expect(items.map((f) => f.id)).toEqual(["soon", "later", "done", "dropped"]);
});

test("a plan is open until it is done, dropped or lapsed; a raised one is still open", () => {
  expect(planState(plan("a", {}))).toBe("open");
  expect(planState(plan("a", { outcome: "raised" }))).toBe("raised");
  expect(isOpenPlan(plan("a", { outcome: "raised" }))).toBe(true);
  for (const outcome of ["done", "dropped", "lapsed"] as const) expect(isOpenPlan(plan("a", { outcome }))).toBe(false);
  expect(isOpenPlan(plan("a", { retracted: true }))).toBe(false);
  expect(isOpenPlan(fact("a", {}))).toBe(false);
});
