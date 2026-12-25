import {
  Archive, ArrowLeft, Bell, BellOff, Bookmark, BookOpen, CalendarDays, Camera, Check, CheckCheck,
  ChevronDown, ChevronRight, ChevronUp, CircleUserRound, Copy, EllipsisVertical, FileText, Folder, Forward,
  Gauge, Globe, Image, Info, Keyboard, Languages, LockKeyhole, LogOut, Mail, Menu, MessageCircle,
  MessagesSquare, Moon, PanelRight, Paperclip, Pencil, Pin, Play, Plug, Plus, Reply, RotateCcw,
  Search, SendHorizontal, Server, Settings, Shield, Snowflake, Trash2, UserRound, UsersRound,
  Wifi, X, type LucideIcon,
} from "lucide-react";

// Semantic names keep the icon family and optical weights out of individual screens.
const icons = {
  chats: MessagesSquare, chat: MessageCircle, folder: Folder, people: UsersRound, library: BookOpen,
  world: Globe, system: Settings, attach: Paperclip, send: SendHorizontal, more: EllipsisVertical,
  panel: PanelRight, group: UsersRound, menu: Menu, search: Search, close: X, back: ArrowLeft,
  archive: Archive, pin: Pin, check: Check, answered: CheckCheck, trash: Trash2, camera: Camera,
  moon: Moon, pencil: Pencil, user: UserRound, bookmark: Bookmark, plus: Plus, bell: Bell,
  gauge: Gauge, server: Server, lock: LockKeyhole, shield: Shield, image: Image, mute: BellOff,
  leave: LogOut, chevronRight: ChevronRight, down: ChevronDown, up: ChevronUp, snow: Snowflake,
  language: Languages, chevron: ChevronDown, calendar: CalendarDays, profile: CircleUserRound,
  reset: RotateCcw, unread: Mail, info: Info, copy: Copy, reply: Reply, network: Wifi, plugin: Plug,
  document: FileText, keyboard: Keyboard, forward: Forward, play: Play,
} satisfies Record<string, LucideIcon>;

export type IconName = keyof typeof icons;

export const iconNames = () => Object.keys(icons) as IconName[];

export function Icon({ name, size = 22 }: { name: IconName; size?: number }) {
  const Glyph = icons[name];
  return <Glyph className="icon-svg" size={size} strokeWidth={size <= 18 ? 2 : 1.75} aria-hidden="true" focusable="false" />;
}
