import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWith } from "../test/render";
import { WorldPage } from "./World";

test("memories sit in cards grouped by class, each class under its own heading", async () => {
  renderWith(<WorldPage />);
  const facts = await screen.findByRole("region", { name: "Facts" });
  expect(within(facts).getByText(/Oren mentioned the east ward/)).toBeDefined();
  const plans = screen.getByRole("region", { name: "Plans" });
  expect(within(plans).getByText(/bring Oren the new rota/)).toBeDefined();
  const events = screen.getByRole("region", { name: "Events" });
  expect(within(events).getByText(/handed in the supply form/)).toBeDefined();
  expect(screen.getByRole("region", { name: "Relationship" })).toBeDefined();
  // The classes follow each other: facts, plans, events, relationship.
  const order = screen.getAllByRole("region").map((r) => r.getAttribute("aria-label"));
  expect(order).toEqual(["Facts", "Plans", "Events", "Relationship"]);
});

test("every card can be deleted, and comes back from Deleted", async () => {
  const user = userEvent.setup();
  renderWith(<WorldPage />);
  for (const [region, text] of [
    ["Facts", /Oren mentioned the east ward/],
    ["Plans", /bring Oren the new rota/],
    ["Events", /handed in the supply form/],
  ] as const) {
    const row = within(await screen.findByRole("region", { name: region })).getByText(text).closest("li")!;
    await user.click(within(row).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(screen.queryByText(text)).toBeNull());
  }
  await user.click(screen.getByRole("button", { name: "Deleted" }));
  const gone = (await screen.findByText(/handed in the supply form/)).closest("li")!;
  await user.click(within(gone).getByRole("button", { name: "Restore" }));
  await waitFor(() => expect(screen.queryByText(/handed in the supply form/)).toBeNull());
  await user.click(screen.getByRole("button", { name: "All" }));
  expect(await screen.findByText(/handed in the supply form/)).toBeDefined();
});

test("an open plan is marked done or dropped from its card, and shows how it stands", async () => {
  const user = userEvent.setup();
  renderWith(<WorldPage />);
  const plans = await screen.findByRole("region", { name: "Plans" });
  const open = within(plans).getByText(/bring Oren the new rota/).closest("li")!;
  expect(within(open).getByText("open")).toBeDefined();
  expect(within(open).getByText("for you")).toBeDefined();
  // The plan the talk settled is done and has no buttons to settle it again.
  const settled = within(plans).getByText(/walk the east ward/).closest("li")!;
  expect(within(settled).getByText("done")).toBeDefined();
  expect(within(settled).queryByRole("button", { name: "Done" })).toBeNull();

  await user.click(within(open).getByRole("button", { name: "Done" }));
  await waitFor(() => expect(within(screen.getByRole("region", { name: "Plans" }).querySelector("li")!.parentElement!).getAllByText("done").length).toBe(2));
  const after = within(screen.getByRole("region", { name: "Plans" })).getByText(/bring Oren the new rota/).closest("li")!;
  expect(within(after).queryByRole("button", { name: "Done" })).toBeNull();
  expect(within(after).queryByRole("button", { name: "Drop" })).toBeNull();
});

test("the Plans chip shows only plans", async () => {
  const user = userEvent.setup();
  renderWith(<WorldPage />);
  await screen.findByRole("region", { name: "Facts" });
  await user.click(screen.getByRole("button", { name: "Plans" }));
  await waitFor(() => expect(screen.queryByRole("region", { name: "Facts" })).toBeNull());
  expect(screen.getByRole("region", { name: "Plans" })).toBeDefined();
});
