import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { Button, Card, IconButton, Row, SearchField } from ".";

test("actions and tools inside forms never submit unless requested", async () => {
  const user = userEvent.setup();
  const submit = vi.fn();
  render(
    <form onSubmit={(event) => { event.preventDefault(); submit(); }}>
      <Button variant="secondary">Pick</Button>
      <IconButton label="Edit" icon="pencil" />
      <Button type="submit">Save</Button>
    </form>,
  );
  await user.click(screen.getByRole("button", { name: "Pick" }));
  await user.click(screen.getByRole("button", { name: "Edit" }));
  expect(submit).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Save" }));
  expect(submit).toHaveBeenCalledTimes(1);
});

test("a switch has distinct label and hint, and the whole row toggles once", async () => {
  const user = userEvent.setup();
  const change = vi.fn();
  render(<Row kind="toggle" icon="bell" label="Alerts" hint="From contacts" checked={false} onChange={change} />);
  const control = screen.getByRole("switch", { name: "Alerts", description: "From contacts" });
  await user.click(screen.getByText("Alerts"));
  expect(change).toHaveBeenCalledExactlyOnceWith(true);
  control.focus();
  await user.keyboard(" ");
  expect(change).toHaveBeenCalledTimes(2);
});

test("panel search is named independently of its placeholder and Escape closes the panel", async () => {
  const user = userEvent.setup();
  const close = vi.fn();
  render(
    <Card layout="panel" title="Contacts" onClose={close}>
      <SearchField label="Find people" placeholder="Name" />
    </Card>,
  );
  const search = screen.getByRole("searchbox", { name: "Find people" });
  expect(document.activeElement).toBe(search);
  await user.keyboard("Mira{Escape}");
  expect((search as HTMLInputElement).value).toBe("Mira");
  expect(close).toHaveBeenCalledOnce();
});

test("tool glyphs share the same centred grid and hide decorative paths from assistive tech", () => {
  const { container } = render(<>{(["back", "close", "search", "panel", "more", "answered"] as const).map((icon) =>
    <IconButton key={icon} icon={icon} label={icon} />
  )}</>);
  const glyphs = container.querySelectorAll("svg");
  expect(glyphs).toHaveLength(6);
  for (const glyph of glyphs) {
    expect(glyph.getAttribute("viewBox")).toBe("0 0 24 24");
    expect(glyph.getAttribute("width")).toBe(glyph.getAttribute("height"));
    expect(glyph.getAttribute("stroke-linecap")).toBe("round");
    expect(glyph.getAttribute("aria-hidden")).toBe("true");
  }
});
