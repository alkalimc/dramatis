import type { ComponentType } from "react";
import type { ListView, Page } from "./store";
import type { IconName } from "./ui/Icon";
import { RosterPage } from "./screens/Roster";
import { WorldPage } from "./screens/World";

/** Ordered workspace destinations. Archive stays in the drawer, with no unread counter of its own. */
export const folders = ["chats", "direct", "group"] as const satisfies readonly Exclude<ListView, "archived">[];
export const destinations = {
  roster: { icon: "people", screen: RosterPage },
  world: { icon: "world", screen: WorldPage },
} satisfies Record<Page, { icon: IconName; screen: ComponentType }>;

/** Order or omit existing commands here. MessageView enforces availability and confirmation. */
export type MessageCommand = "reply" | "copy" | "forward" | "play" | "resend" | "regenerate" | "sources" | "delete";
export const messageMenu: readonly MessageCommand[] = [
  "reply", "copy", "forward", "play", "resend", "regenerate", "sources", "delete",
];
