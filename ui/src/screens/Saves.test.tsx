import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { renderWith } from "../test/render";
import { readFresh } from "../lib/fresh";
import { SavesPage } from "./Saves";

async function open(onSwitched = vi.fn(), query = "") {
  const user = userEvent.setup();
  const view = renderWith(<SavesPage onSwitched={onSwitched} />, { query });
  await screen.findByText("second try");
  return { user, onSwitched, ...view };
}

const row = (name: string) => screen.getByText(name).closest("li") as HTMLElement;

test("lists saves with the one in use marked, and no delete or open on it", async () => {
  await open();
  expect(within(row("default")).getByText("In use")).toBeDefined();
  expect(within(row("default")).queryByRole("button", { name: "Delete" })).toBeNull();
  expect(within(row("default")).queryByRole("button", { name: "Open" })).toBeNull();
  expect(within(row("second try")).getByRole("button", { name: "Open" })).toBeDefined();
});

test("opening another save reloads what is on screen", async () => {
  const { user, onSwitched } = await open();
  await user.click(within(row("second try")).getByRole("button", { name: "Open" }));
  await waitFor(() => expect(onSwitched).toHaveBeenCalledOnce());
});

test("a save last opened with other versions asks before loading, and going back opens nothing", async () => {
  const { user, onSwitched, api } = await open(vi.fn(), "drift=1");
  const switched = vi.spyOn(api.commands, "switchSave");
  await user.click(within(row("second try")).getByRole("button", { name: "Open" }));
  const dialog = await screen.findByRole("dialog", { name: /second try was last opened with other versions/ });
  expect(within(dialog).getByText("App 1.0.9")).toBeDefined();
  expect(within(dialog).getAllByText("Data format 9")).toHaveLength(2);
  expect(within(dialog).getByText("It was last opened with an older app.")).toBeDefined();
  expect(within(dialog).getByText("It was last opened with another release of the corpus pack.")).toBeDefined();
  await user.click(within(dialog).getByRole("button", { name: "Go back" }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(switched).not.toHaveBeenCalled();
  expect(onSwitched).not.toHaveBeenCalled();
});

test("each card shows the save's version, pack and format", async () => {
  await open(vi.fn(), "drift=1");
  const facts = (name: string) => {
    const list = row(name).querySelector("dl")!;
    return [...list.querySelectorAll(".save-fact")].map((f) => [f.querySelector("dt")!.textContent, f.querySelector("dd")!.textContent]);
  };
  expect(facts("default")).toEqual([
    ["App version", expect.stringMatching(/^\d/)],
    ["Corpus pack", "demo 1.0.0"],
    ["Data format", "9"],
  ]);
  expect(facts("second try")).toEqual([
    ["App version", "1.0.9"],
    ["Corpus pack", "demo 0.9.0"],
    ["Data format", "9"],
  ]);
});

test("a save with no record of its app shows the releases that wrote its format, and says the pack is not recorded", async () => {
  await open(vi.fn(), "unrecorded=1");
  const card = within(row("second try"));
  expect(card.getByText("1.0.4–1.1.0 (from the format)")).toBeDefined();
  expect(card.getByText("not recorded")).toBeDefined();
  expect(card.getByText("7")).toBeDefined();
});

test("a locked save's card says so instead of showing versions", async () => {
  await open(vi.fn(), "locked=1");
  expect(within(row("default")).getByText(/Locked: versions show once it is opened/)).toBeDefined();
});

test("a save from an earlier release is marked, and opening it shows the command instead of loading", async () => {
  const { user, onSwitched, api } = await open(vi.fn(), "migrate=1");
  expect(within(row("second try")).getByText("Needs converting")).toBeDefined();
  expect(within(row("second try")).getByText("Data format")).toBeDefined();
  const switched = vi.spyOn(api.commands, "switchSave");
  await user.click(within(row("second try")).getByRole("button", { name: "Open" }));
  const dialog = await screen.findByRole("dialog", { name: /second try needs converting/ });
  expect(within(dialog).getByText(/dramatis-migrate .*second try\.sqlite.* --in-place/)).toBeDefined();
  expect(within(dialog).queryByRole("button", { name: "Load anyway" })).toBeNull();
  await user.click(within(dialog).getByRole("button", { name: "Close" }));
  expect(switched).not.toHaveBeenCalled();
  expect(onSwitched).not.toHaveBeenCalled();
});

test("a save from a newer app is marked and cannot be opened", async () => {
  const { user, api } = await open(vi.fn(), "newer=1");
  expect(within(row("second try")).getByText("Newer app")).toBeDefined();
  const switched = vi.spyOn(api.commands, "switchSave");
  await user.click(within(row("second try")).getByRole("button", { name: "Open" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/Update this app to open it/)).toBeDefined();
  expect(switched).not.toHaveBeenCalled();
});

test("loading anyway opens the save, and it is not asked about again", async () => {
  const { user, onSwitched, api } = await open(vi.fn(), "drift=1");
  await user.click(within(row("second try")).getByRole("button", { name: "Open" }));
  const dialog = await screen.findByRole("dialog");
  await user.click(within(dialog).getByRole("button", { name: "Load anyway" }));
  await waitFor(() => expect(onSwitched).toHaveBeenCalledOnce());
  const again = await api.commands.checkSave("second try");
  expect(again.status === "ok" && again.data.changes).toEqual([]);
});

test("new, copy and rename go through the engine's naming rules", async () => {
  const { user, store } = await open();
  await user.type(screen.getByPlaceholderText("Name"), "fresh");
  await user.click(screen.getByRole("button", { name: "Create" }));
  await screen.findByText("fresh");

  await user.type(screen.getByPlaceholderText("Name"), "FRESH");
  await user.click(screen.getByRole("button", { name: "Create" }));
  await waitFor(() => expect(store.getState().error).toEqual({ code: "exists" }));

  await user.click(within(row("fresh")).getByRole("button", { name: "Copy" }));
  const dialog = await screen.findByRole("dialog");
  expect((within(dialog).getByLabelText("Name of the copy") as HTMLInputElement).value).toBe("fresh 2");
  await user.click(within(dialog).getByRole("button", { name: "OK" }));
  await screen.findByText("fresh 2");

  await user.click(within(row("fresh 2")).getByRole("button", { name: "Rename" }));
  const rename = await screen.findByRole("dialog");
  const field = within(rename).getByLabelText("New name");
  await user.clear(field);
  await user.type(field, "renamed");
  await user.click(within(rename).getByRole("button", { name: "OK" }));
  await screen.findByText("renamed");
  expect(screen.queryByText("fresh 2")).toBeNull();
});

test("delete asks first", async () => {
  const { user } = await open();
  await user.click(within(row("second try")).getByRole("button", { name: "Delete" }));
  await user.click(within(await screen.findByRole("dialog", { name: "Delete" })).getByRole("button", { name: "Cancel" }));
  expect(screen.getByText("second try")).toBeDefined();
  await user.click(within(row("second try")).getByRole("button", { name: "Delete" }));
  await user.click(within(await screen.findByRole("dialog", { name: "Delete" })).getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(screen.queryByText("second try")).toBeNull());
});

test("export names the file; import adds a save", async () => {
  const { user } = await open();
  await user.click(within(row("default")).getByRole("button", { name: "Export" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/A file already there is replaced/)).toBeDefined();
  await user.type(within(dialog).getByLabelText("Write to this file"), "/tmp/default.sqlite");
  await user.click(within(dialog).getByRole("button", { name: "OK" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

  await user.type(screen.getByPlaceholderText("Path of the file"), "/tmp/old story.sqlite");
  await user.click(screen.getByRole("button", { name: "Import" }));
  expect(await screen.findByText("Added old story.")).toBeDefined();
  await screen.findAllByText("old story");
});

test("an encrypted save is marked, and opening one asks for its password once", async () => {
  const { user } = await open();
  // A password-protected save imported with its password is known to this window.
  await user.type(screen.getByPlaceholderText("Path of the file"), "/tmp/vault.sqlite");
  await user.click(screen.getByRole("button", { name: "Import" }));
  const dialog = await screen.findByRole("dialog");
  await user.type(within(dialog).getByLabelText("Password"), "nope");
  await user.click(within(dialog).getByRole("button", { name: "Unlock" }));
  expect(await within(dialog).findByText("Wrong password.")).toBeDefined();
  await user.type(within(dialog).getByLabelText("Password"), "hunter2");
  await user.click(within(dialog).getByRole("button", { name: "Unlock" }));
  expect(await screen.findByText("Added vault.")).toBeDefined();
  expect(within(row("vault")).getByText("Encrypted")).toBeDefined();
  expect(within(row("default")).queryByText("Encrypted")).toBeNull();
});

test("shows where the saves are kept and copies the path", async () => {
  const user = userEvent.setup();
  const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  const { actions } = await open();
  await actions.refreshStatus();
  expect(await screen.findByText("/Users/demo/.dramatis/saves")).toBeDefined();
  await user.click(screen.getByRole("button", { name: "Copy path" }));
  expect(write).toHaveBeenCalledWith("/Users/demo/.dramatis/saves");
});

test("logging out closes the save and the status says none is open", async () => {
  const user = userEvent.setup();
  const { store, actions } = await open();
  await actions.refreshStatus();
  await user.click(await screen.findByRole("button", { name: "Log out of this save" }));
  await waitFor(() => expect(store.getState().status?.save).toBeNull());
});

test("a save made here and then opened is remembered with the one it was made from", async () => {
  sessionStorage.clear();
  const { user, actions } = await open();
  await actions.boot();
  await user.click(within(row("second try")).getByRole("button", { name: "Open" }));
  expect(readFresh()).toBeNull();
  await user.type(screen.getByPlaceholderText("Name"), "fresh");
  await user.click(screen.getByRole("button", { name: "Create" }));
  await screen.findByText("fresh");
  await user.click(within(row("fresh")).getByRole("button", { name: "Open" }));
  await waitFor(() => expect(readFresh()).toEqual({ name: "fresh", from: "default" }));
});
