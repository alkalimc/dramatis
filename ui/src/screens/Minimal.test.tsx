import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { version } from "../../package.json";
import type { Api, Passage } from "../api";
import { renderApp, renderWith } from "../test/render";
import { Library } from "./Library";
import { RosterList } from "./Roster";

// A corpus of only the required parts: no people, no pictures, no credits, no pack version and
// no wording of its own. Every screen shows its empty state and nothing fails.

test("the first screen waits for nobody and offers nobody", async () => {
  renderApp("corpus=minimal");
  await screen.findByRole("heading", { name: "Who's waiting" });
  expect(await screen.findByText("Nobody is waiting on you.")).toBeDefined();
  expect(screen.queryByRole("alert")).toBeNull();
});

test("the roster is empty and says so", async () => {
  const view = renderWith(<RosterList />, { query: "corpus=minimal" });
  await view.actions.refreshRoster();
  expect(await screen.findByText("No people on the roster yet.")).toBeDefined();
});

test("About shows the app and leaves out the corpus credit and pack version", async () => {
  const user = userEvent.setup();
  renderApp("corpus=minimal");
  await screen.findByRole("heading", { name: "Who's waiting" });
  await user.click(screen.getByRole("button", { name: "Menu" }));
  const drawer = await screen.findByRole("complementary", { name: "Menu" });
  await waitFor(() => expect(within(drawer).getByText(`Version ${version}`)).toBeDefined());
  await user.click(within(drawer).getByRole("button", { name: new RegExp(`Dramatis\\s*Version ${version}`) }));
  const page = await screen.findByRole("region", { name: "About" });
  expect(within(page).getByText("Licence: Apache-2.0")).toBeDefined();
  expect(within(page).queryByText(/Corpus built by/)).toBeNull();
  expect(within(page).queryByText(/Corpus pack/)).toBeNull();
});

const bare: Passage = {
  citation: { page: "Harbour", revid: 0, span_from: 0, span_to: 0, chunk_id: "m1" },
  template: "note",
  header: "",
  text: "The lantern burns at the harbour.",
  persons: [],
  source_url: null,
};

test("a library hit with no people, no header and no source link is a plain card", async () => {
  const user = userEvent.setup();
  const patch = (api: Api): Api => ({
    ...api,
    commands: {
      ...api.commands,
      searchCorpus: async () => ({ status: "ok", data: { hits: [bare], confidence: "high", understood_as: null } }),
    } as Api["commands"],
  });
  renderWith(<Library />, { query: "corpus=minimal", patch });
  await user.type(screen.getByRole("searchbox"), "lantern");
  await user.click(screen.getByRole("button", { name: "Search" }));
  expect(await screen.findByText(/lantern/)).toBeDefined();
  expect(screen.queryByRole("link")).toBeNull();
});

test("a corpus missing a required part is refused with the part named", async () => {
  renderApp("corpus=incomplete");
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("chunks_fts");
});

test("the chat list holds only the host, and the host can be talked to", async () => {
  const user = userEvent.setup();
  renderApp("corpus=minimal");
  const nav = await screen.findByRole("navigation", { name: "Chats" });
  const rows = [...nav.querySelectorAll<HTMLButtonElement>("button.chat-row")].filter((r) => !/Favorites/.test(r.textContent ?? ""));
  expect(rows).toHaveLength(1);
  await user.click(rows[0]!);
  const box = await screen.findByRole("textbox");
  await user.type(box, "hello there{Enter}");
  expect(await screen.findByText("hello there")).toBeDefined();
});
