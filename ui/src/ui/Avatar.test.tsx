import { fireEvent } from "@testing-library/react";
import type { ChannelSummary } from "../api";
import { renderWith } from "../test/render";
import { ChannelAvatar } from "./Avatar";

function group(count: number): ChannelSummary {
  return {
    id: "room", kind: "group", origin: "user", mode: "enabled", archived: false, unread: 0,
    participants: Array.from("ABCDE".slice(0, count), name => ({ id: name, name })),
  };
}

test.each([[1, 2], [2, 2], [3, 3], [4, 4], [5, 4]])("avatar for %i other members has %i tiles", (count, tiles) => {
  const { container } = renderWith(<ChannelAvatar channel={group(count)} />);
  const grid = container.querySelector(".avatar-grid")!;
  expect(grid.children).toHaveLength(tiles);
  expect(!!grid.querySelector('[data-tone="7"]')).toBe(count === 1);
});

test("a broken custom picture falls back to members, preserving their order", () => {
  const { container } = renderWith(<ChannelAvatar channel={{ ...group(5), avatar: { path: "missing.png" } }} />);
  fireEvent.error(container.querySelector("img")!);
  expect(container.querySelector(".avatar-grid")?.textContent).toBe("ABCD");
});
