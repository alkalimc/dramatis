import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWith } from "../test/render";
import { subscribe } from "../store";
import { ChannelView } from "./Channel";

async function mounted() {
  const r = renderWith(<ChannelView channel="host" />);
  await act(() => r.actions.loadHistory("host"));
  return r;
}

const box = () => screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;

test("Enter adds a line and sends nothing; Cmd+Enter and Ctrl+Enter send", async () => {
  const user = userEvent.setup();
  const { api } = await mounted();
  const sent = vi.spyOn(api.commands, "sendMessage");
  await user.type(box(), "first{Enter}second");
  expect(box().value).toBe("first\nsecond");
  expect(sent).not.toHaveBeenCalled();
  await user.keyboard("{Meta>}{Enter}{/Meta}");
  expect(sent).toHaveBeenCalledTimes(1);
  expect(sent.mock.calls[0][1]).toBe("first\nsecond");
  await waitFor(() => expect(box().value).toBe(""));
  await user.type(box(), "again");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(2));
});

test("an Enter that commits an input-method candidate never sends", async () => {
  const user = userEvent.setup();
  const { api } = await mounted();
  const sent = vi.spyOn(api.commands, "sendMessage");
  await user.type(box(), "ni");
  fireEvent.keyDown(box(), { key: "Enter", isComposing: true });
  fireEvent.keyDown(box(), { key: "Enter", keyCode: 229 });
  fireEvent.keyDown(box(), { key: "Enter", metaKey: true, isComposing: true });
  expect(sent).not.toHaveBeenCalled();
  expect(box().value).toBe("ni");
});

test("the shortcut is shown next to the box", async () => {
  await mounted();
  expect(screen.getByText(/Enter adds a line, .*Enter sends/)).toBeDefined();
});

test("Send again takes a message and what followed back, and puts its text in the box", async () => {
  const user = userEvent.setup();
  const { api, store, actions } = await mounted();
  // The echo and the take-back arrive as events, as they do in the app.
  await subscribe(api, store, actions);
  const sent = await api.commands.sendMessage("host", "Who can help with ledgers?", null, null);
  expect(sent.status).toBe("ok");
  const log = await screen.findByRole("log");
  await within(log).findByText("Who can help with ledgers?");
  await waitFor(() => expect(store.getState().typing.host).toBeUndefined());
  const before = store.getState().messages.host.length;
  const mine = within(log).getAllByRole("article").find((a) => a.className.includes("from-user") && a.textContent?.includes("Who can help"))!;
  await user.pointer({ keys: "[MouseRight]", target: mine });
  await user.click(await screen.findByRole("menuitem", { name: "Send again" }));
  await user.click(within(await screen.findByRole("dialog", { name: "Send again" })).getByRole("button", { name: "Send again" }));
  await waitFor(() => expect(box().value).toBe("Who can help with ledgers?"));
  expect(store.getState().messages.host.length).toBeLessThan(before);
  expect(within(log).queryByText("Who can help with ledgers?")).toBeNull();
  expect(store.getState().restore).toBeNull();
});

test("a send that fails leaves nothing waiting, and keeps the draft", async () => {
  const user = userEvent.setup();
  const { api, store } = await mounted();
  vi.spyOn(api.commands, "sendMessage").mockResolvedValue({ status: "error", error: { code: "no_endpoint" } });
  await user.type(box(), "hello");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await waitFor(() => expect(store.getState().error?.code).toBe("no_endpoint"));
  expect(store.getState().awaiting.host).toBeUndefined();
  expect(box().value).toBe("hello");
});

test("a picture pasted into the box becomes a removable preview and is sent with the text", async () => {
  const user = userEvent.setup();
  const { api } = await mounted();
  const sent = vi.spyOn(api.commands, "sendMessage");
  const file = new File([new Uint8Array([137, 80, 78, 71])], "shot.png", { type: "image/png" });
  fireEvent.paste(box(), { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: () => file }], files: [file] } });
  const preview = await screen.findByRole("img", { name: "Attached image" });
  expect(preview.getAttribute("src")).toMatch(/^data:image\/png;base64,/);
  await user.click(screen.getByRole("button", { name: "Remove image" }));
  expect(screen.queryByRole("img", { name: "Attached image" })).toBeNull();

  fireEvent.paste(box(), { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: () => file }], files: [file] } });
  await screen.findByRole("img", { name: "Attached image" });
  await user.type(box(), "look");
  await user.keyboard("{Meta>}{Enter}{/Meta}");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][2]).toMatchObject({ mime: "image/png" });
});

test("pasting plain text is left alone", async () => {
  await mounted();
  const ev = fireEvent.paste(box(), { clipboardData: { items: [{ kind: "string", type: "text/plain", getAsFile: () => null }], files: [] } });
  expect(ev).toBe(true);
  expect(screen.queryByRole("img", { name: "Attached image" })).toBeNull();
});

test("the paperclip opens the image picker at once", async () => {
  const user = userEvent.setup();
  await mounted();
  const input = document.querySelector<HTMLInputElement>('input[type="file"]')!;
  const picker = vi.spyOn(input, "click");
  await user.click(screen.getByRole("button", { name: "Attach" }));
  expect(picker).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("menu")).toBeNull();
});

test("hovering the paperclip lists the kinds that work, and the item opens the picker", async () => {
  const user = userEvent.setup();
  await mounted();
  const input = document.querySelector<HTMLInputElement>('input[type="file"]')!;
  const picker = vi.spyOn(input, "click");
  expect(screen.queryByRole("menu", { name: "Attach" })).toBeNull();
  await user.hover(screen.getByRole("button", { name: "Attach" }));
  const tray = await screen.findByRole("menu", { name: "Attach" });
  const items = within(tray).getAllByRole("menuitem");
  expect(items.map((i) => i.textContent)).toEqual(["Picture"]);
  fireEvent.click(items[0]);
  expect(picker).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("menu", { name: "Attach" })).toBeNull();
});

test("the tray closes when the pointer leaves", async () => {
  const user = userEvent.setup();
  await mounted();
  await user.hover(screen.getByRole("button", { name: "Attach" }));
  await screen.findByRole("menu", { name: "Attach" });
  await user.unhover(screen.getByRole("button", { name: "Attach" }));
  expect(screen.queryByRole("menu", { name: "Attach" })).toBeNull();
});

test("the tray is reachable from the keyboard: focus shows it, the item opens the picker", async () => {
  const user = userEvent.setup();
  await mounted();
  const input = document.querySelector<HTMLInputElement>('input[type="file"]')!;
  const picker = vi.spyOn(input, "click");
  screen.getByRole("button", { name: "Attach" }).focus();
  await screen.findByRole("menu", { name: "Attach" });
  await user.tab();
  await user.keyboard("{Enter}");
  expect(picker).toHaveBeenCalledTimes(1);
});

test("a reply shows who and what it answers above the box, goes with the send, and ends there", async () => {
  const user = userEvent.setup();
  const { api, store } = await mounted();
  const sent = vi.spyOn(api.commands, "sendMessage");
  const quoted = store.getState().messages.host.find((m) => m.author.kind === "host")!;
  act(() => store.dispatch({ type: "reply", channel: "host", message: quoted }));
  const bar = screen.getByRole("group", { name: /Replying to/ });
  expect(bar.textContent).toContain(quoted.text.split("\n")[0].slice(0, 20));
  await user.type(box(), "and then?");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][3]).toBe(quoted.id);
  await waitFor(() => expect(screen.queryByRole("group", { name: /Replying to/ })).toBeNull());
  expect(store.getState().replies.host).toBeUndefined();
  // The next one answers nothing.
  await user.type(box(), "plain");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(2));
  expect(sent.mock.calls[1][3]).toBeNull();
});

test("the close button and Escape drop the reply", async () => {
  const user = userEvent.setup();
  const { store } = await mounted();
  const quoted = store.getState().messages.host[0];
  act(() => store.dispatch({ type: "reply", channel: "host", message: quoted }));
  await user.click(screen.getByRole("button", { name: "Cancel the reply" }));
  expect(screen.queryByRole("group", { name: /Replying to/ })).toBeNull();
  act(() => store.dispatch({ type: "reply", channel: "host", message: quoted }));
  box().focus();
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("group", { name: /Replying to/ })).toBeNull();
});

test("a failed send keeps the reply and the draft", async () => {
  const user = userEvent.setup();
  const { api, store } = await mounted();
  vi.spyOn(api.commands, "sendMessage").mockResolvedValue({ status: "error", error: { code: "no_endpoint" } });
  const quoted = store.getState().messages.host[0];
  act(() => store.dispatch({ type: "reply", channel: "host", message: quoted }));
  await user.type(box(), "hello");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await waitFor(() => expect(store.getState().error?.code).toBe("no_endpoint"));
  expect(store.getState().replies.host?.id).toBe(quoted.id);
});

async function inGroup() {
  const r = renderWith(<ChannelView channel="g-rota" />);
  await act(() => r.actions.refreshChannels());
  await act(() => r.actions.loadHistory("g-rota"));
  return r;
}

test("typing @ in a group lists its members, filtered as you type; Enter puts @name in the text", async () => {
  const user = userEvent.setup();
  const { api } = await inGroup();
  const sent = vi.spyOn(api.commands, "sendMessage");
  await user.type(box(), "hi @");
  const list = await screen.findByRole("listbox", { name: "Members to mention" });
  const shown = () => within(list).getAllByRole("option").map((o) => o.querySelector("button > span:last-child")!.textContent);
  expect(shown()).toEqual(["Oren Lark", "Mira Vale", "Tess Arden"]);
  await user.type(box(), "mi");
  expect(shown()).toEqual(["Mira Vale"]);
  await user.keyboard("{Enter}");
  expect(box().value).toBe("hi @Mira Vale ");
  expect(screen.queryByRole("listbox")).toBeNull();
  // The text goes as typed: the engine finds the member's name in it.
  await user.keyboard("are you there?{Control>}{Enter}{/Control}");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][1]).toBe("hi @Mira Vale are you there?");
});

test("arrows move through the members, a click picks one, Escape closes the list", async () => {
  const user = userEvent.setup();
  await inGroup();
  await user.type(box(), "@");
  const list = await screen.findByRole("listbox");
  await user.keyboard("{ArrowDown}");
  expect(within(list).getAllByRole("option").map((o) => o.getAttribute("aria-selected"))).toEqual(["false", "true", "false"]);
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(box().value).toBe("@");
  await user.type(box(), "t");
  await user.click(within(await screen.findByRole("listbox")).getByRole("button", { name: "Tess Arden" }));
  expect(box().value).toBe("@Tess Arden ");
});

test("a direct chat has no member list", async () => {
  const user = userEvent.setup();
  await mounted();
  await user.type(box(), "@");
  expect(screen.queryByRole("listbox")).toBeNull();
});

test("the favorites take notes: a different prompt, and nothing is awaited", async () => {
  const user = userEvent.setup();
  const r = renderWith(<ChannelView channel="favorites" />);
  await subscribe(r.api, r.store, r.actions);
  await act(() => r.actions.refreshChannels());
  await act(() => r.actions.loadHistory("favorites"));
  const field = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
  expect(field.placeholder).toBe("Write a note...");
  await user.type(field, "remember the stairs");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await waitFor(() => expect(r.store.getState().messages.favorites.some((m) => m.text === "remember the stairs")).toBe(true));
  expect(r.store.getState().awaiting.favorites).toBeUndefined();
});

test("a turn that timed out says so, and Send again sends the same words at once", async () => {
  const { api, store, actions } = await mounted();
  await subscribe(api, store, actions);
  // The mock fails a turn whose text says so; no reply comes.
  await api.commands.sendMessage("host", "Please fail this", null, null);
  await screen.findByRole("alert");
  act(() => store.dispatch({ type: "turnActivity", event: { channel: "host", author: { kind: "host" }, state: { kind: "failed", reason: "timed_out" } } }));
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("did not answer in time");
  const sent = vi.spyOn(api.commands, "sendMessage");
  const rewind = vi.spyOn(api.commands, "rewind");
  await userEvent.setup().click(within(alert).getByRole("button", { name: "Send again" }));
  await waitFor(() => expect(sent).toHaveBeenCalledWith("host", "Please fail this", null, null));
  expect(rewind).toHaveBeenCalledTimes(1);
  // Sent at once: nothing waits in the box.
  expect(box().value).toBe("");
});

test("with Enter set to send, Enter sends and Cmd/Ctrl+Enter or Shift+Enter add a line", async () => {
  const user = userEvent.setup();
  const { api, actions } = await mounted();
  actions.setSendKey("enter");
  const sent = vi.spyOn(api.commands, "sendMessage");
  expect(await screen.findByText(/^Enter sends, .*Enter adds a line$/)).toBeDefined();
  await user.type(box(), "one");
  await user.keyboard("{Meta>}{Enter}{/Meta}");
  await user.type(box(), "two");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await user.type(box(), "three{Shift>}{Enter}{/Shift}four");
  expect(sent).not.toHaveBeenCalled();
  expect(box().value).toBe("one\ntwo\nthree\nfour");
  await user.keyboard("{Enter}");
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  expect(sent.mock.calls[0][1]).toBe("one\ntwo\nthree\nfour");
  // The choice is the window's: it is kept for the next start.
  expect(JSON.parse(localStorage.getItem("ui.prefs")!).sendKey).toBe("enter");
});

test("the new line goes where the caret is, and an input method's Enter still never sends", async () => {
  const user = userEvent.setup();
  const { api, actions } = await mounted();
  actions.setSendKey("enter");
  const sent = vi.spyOn(api.commands, "sendMessage");
  await user.type(box(), "ab");
  box().setSelectionRange(1, 1);
  await user.keyboard("{Meta>}{Enter}{/Meta}");
  expect(box().value).toBe("a\nb");
  fireEvent.keyDown(box(), { key: "Enter", isComposing: true });
  fireEvent.keyDown(box(), { key: "Enter", keyCode: 229 });
  expect(sent).not.toHaveBeenCalled();
});

const screenshotFile = () => new File([new Uint8Array([137, 80, 78, 71])], "sample.png", { type: "image/png" });

test("dragging across a chat previews before sending and Escape preserves the draft", async () => {
  const { api } = await mounted();
  const send = vi.spyOn(api.commands, "sendMessage");
  const user = userEvent.setup();
  await user.type(box(), "draft");
  const transfer = { dataTransfer: { types: ["Files"], files: [screenshotFile()] } };
  const log = screen.getByRole("log");
  fireEvent.dragEnter(log, transfer);
  expect(screen.getByText("Drop a picture here")).toBeDefined();
  fireEvent.dragLeave(log);
  expect(screen.queryByText("Drop a picture here")).toBeNull();
  fireEvent.dragOver(log, transfer);
  expect(fireEvent.drop(log, transfer)).toBe(false);
  const dialog = await screen.findByRole("dialog", { name: "Send picture" });
  const caption = within(dialog).getByLabelText("Add a caption");
  expect(document.activeElement).toBe(caption);
  await user.type(caption, " retained");
  fireEvent.keyDown(caption, { key: "Escape", isComposing: true });
  expect(screen.getByRole("dialog")).toBe(dialog);
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(document.activeElement).toBe(box());
  expect(box().value).toBe("draft retained");
  expect(send).not.toHaveBeenCalled();
});

test("picker keeps a failed attachment for retry and sends caption exactly once per attempt", async () => {
  const { api, container } = await mounted();
  const send = vi.spyOn(api.commands, "sendMessage").mockRejectedValueOnce(new Error("offline"));
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Attach" }));
  await user.upload(container.querySelector<HTMLInputElement>('input[type="file"]')!, screenshotFile());
  const dialog = await screen.findByRole("dialog", { name: "Send picture" });
  await user.type(within(dialog).getByLabelText("Add a caption"), "hello");
  await user.keyboard("{Control>}{Enter}{/Control}");
  await within(dialog).findByRole("alert");
  await user.click(within(dialog).getByRole("button", { name: "Send" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(document.activeElement).toBe(box());
  expect(screen.queryByRole("menu")).toBeNull();
  expect(send).toHaveBeenCalledTimes(2);
  expect(send).toHaveBeenLastCalledWith("host", "hello", expect.objectContaining({ mime: "image/png" }), null);
  expect(box().value).toBe("");
});

test("unsupported and multiple files never replace text or trigger a send", async () => {
  const { api } = await mounted();
  const send = vi.spyOn(api.commands, "sendMessage");
  fireEvent.drop(box(), { dataTransfer: { files: [new File(["hello"], "file.txt", { type: "text/plain" })] } });
  await screen.findByText(/Only PNG/);
  fireEvent.drop(box(), { dataTransfer: { files: [screenshotFile(), screenshotFile()] } });
  await screen.findByText(/one file at a time/);
  expect(send).not.toHaveBeenCalled();
});

test("a document adapter enables review and routes the original file to the adapter", async () => {
  const send = vi.fn().mockResolvedValue({ status: "ok", data: "doc" });
  const { actions } = renderWith(<ChannelView channel="host" />, {
    patch: (api) => ({ ...api, documents: { accept: ["text/plain"], maxBytes: 1024, send } }),
  });
  await act(() => actions.loadHistory("host"));
  const file = new File(["note"], "note.txt", { type: "text/plain" });
  fireEvent.drop(box(), { dataTransfer: { files: [file] } });
  const dialog = await screen.findByRole("dialog", { name: "Send file" });
  const user = userEvent.setup();
  await user.type(within(dialog).getByLabelText("Add a caption"), "label");
  await user.click(within(dialog).getByRole("button", { name: "Send" }));
  expect(send).toHaveBeenCalledWith("host", file, "label", null, expect.objectContaining({ signal: expect.any(AbortSignal), onProgress: expect.any(Function) }));
});

test("the keyboard can enter and dismiss the attachment tray without opening the picker", async () => {
  const user = userEvent.setup();
  const { container } = await mounted();
  const trigger = screen.getByRole("button", { name: "Attach" });
  const picker = vi.spyOn(container.querySelector<HTMLInputElement>('input[type="file"]')!, "click");
  await act(async () => trigger.focus());
  await user.keyboard("{ArrowDown}");
  await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Picture" })));
  await user.keyboard("{Escape}");
  expect(document.activeElement).toBe(trigger);
  expect(trigger.getAttribute("aria-expanded")).toBe("false");
  expect(picker).not.toHaveBeenCalled();
});

test("document progress, cancellation and retry keep the file and caption together", async () => {
  const send = vi.fn<import("../api").DocumentTransport["send"]>()
    .mockImplementationOnce((_channel, _file, _caption, _reply, { signal, onProgress }) => {
      onProgress(2);
      return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
    })
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce({ status: "ok", data: "done" });
  const { actions } = renderWith(<ChannelView channel="host" />, {
    patch: api => ({ ...api, documents: { accept: ["text/plain"], maxBytes: 100, send } }),
  });
  await act(() => actions.loadHistory("host"));
  const file = new File(["note"], "note.txt", { type: "text/plain" });
  fireEvent.drop(box(), { dataTransfer: { files: [file] } });
  const dialog = within(await screen.findByRole("dialog", { name: "Send file" }));
  const user = userEvent.setup();
  await user.type(dialog.getByLabelText("Add a caption"), "draft");
  const submit = dialog.getByRole("button", { name: "Send" });
  await user.click(submit);
  expect((await dialog.findByRole("progressbar") as HTMLProgressElement).position).toBe(0.5);
  await user.click(dialog.getByRole("button", { name: "Stop upload" }));
  expect(dialog.queryByRole("alert")).toBeNull();
  await user.click(submit);
  expect(await dialog.findByRole("alert")).toBeDefined();
  await user.click(submit);
  expect(send).toHaveBeenLastCalledWith("host", file, "draft", null, expect.anything());
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("swiping left quotes the touched message without losing a draft, reversing or scrolling cancels", async () => {
  const { store } = await mounted();
  const row = screen.getAllByRole("article")[0];
  fireEvent.change(box(), { target: { value: "draft" } });
  const swipe = (x: number, y: number) => {
    const at = (clientX: number, clientY: number) => ({ pointerId: 1, isPrimary: true, pointerType: "touch", button: 0, clientX, clientY });
    fireEvent.pointerDown(row, at(150, 0));
    fireEvent.pointerMove(row, at(70, 0));
    expect(row.dataset.swipe).toBe("ready");
    fireEvent.pointerUp(row, at(x, y));
    expect(row.dataset.swipe).toBeUndefined();
  };
  swipe(130, 0);
  swipe(40, 90);
  expect(store.getState().replies.host).toBeUndefined();
  swipe(60, 3);
  expect(row.id).toBe("m-" + store.getState().replies.host?.id);
  expect(document.activeElement).toBe(box());
  expect(box().value).toBe("draft");
});

test("horizontal trackpad gesture quotes once and vertical scrolling stays native", async () => {
  const { store } = await mounted();
  const row = screen.getAllByRole("article")[0];
  expect(fireEvent.wheel(row, { deltaY: 90, deltaX: 3 })).toBe(true);
  expect(row.dataset.swipe).toBeUndefined();
  vi.useFakeTimers();
  try {
    fireEvent.wheel(row, { deltaX: 26 });
    act(() => vi.advanceTimersByTime(300));
    fireEvent.wheel(row, { deltaX: 0, deltaY: 2 });
    fireEvent.wheel(row, { deltaX: 14, deltaY: 12 });
    expect(row.style.getPropertyValue("--reply-pull")).toBe("40");
    fireEvent.wheel(row, { deltaX: 38 });
    expect(row.dataset.swipe).toBe("ready");
    act(() => vi.advanceTimersByTime(200));
  } finally {
    vi.useRealTimers();
  }
  await waitFor(() => expect(store.getState().replies.host?.id).toBe(row.id.slice(2)));
});

test("modified up and down step through rendered messages and exit at the newest", async () => {
  const { store } = await mounted();
  const rows = screen.getAllByRole("article").reverse();
  const step = (key: string) => fireEvent.keyDown(box(), { key, ctrlKey: true, metaKey: true });
  step("ArrowUp");
  expect(store.getState().replies.host?.id).toBe(rows[0].id.slice(2));
  step("ArrowUp");
  expect(store.getState().replies.host?.id).toBe(rows[1].id.slice(2));
  expect(rows[0].classList.contains("flash")).toBe(false);
  expect(rows[1].classList.contains("flash")).toBe(true);
  step("ArrowDown");
  expect(rows[1].classList.contains("flash")).toBe(false);
  expect(rows[0].classList.contains("flash")).toBe(true);
  step("ArrowDown");
  expect(document.querySelector(".message.flash")).toBeNull();
  expect(store.getState().replies.host).toBeUndefined();
});
