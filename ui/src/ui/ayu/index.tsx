import type { ComponentPropsWithoutRef, ReactNode } from "react";
import { Dialog } from "../Dialog";
import { useT } from "../../i18n";
import { Icon, type IconName } from "../Icon";

export { Row, Body, Choices, Field, FieldPair, InlineField, Note, Section, SettingsPage } from "./Rows";
export { Dialog };
export { Icon, type IconName } from "../Icon";

type ToolProps = Omit<ComponentPropsWithoutRef<"button">, "children" | "type"> & {
  icon: IconName;
  label: string;
};

export function IconButton({ icon, label, className = "", ...props }: ToolProps) {
  return (
    <button type="button" className={`round ayu-tool ${className}`.trim()} aria-label={label} title={label} {...props}>
      <Icon name={icon} />
    </button>
  );
}

type CardProps = {
  title: string;
  onClose: () => void;
  children: ReactNode;
  className?: string;
  layout?: "content" | "panel";
};

/** A content card grows to fit. A panel reserves space for a scrollable list or page stack. */
export function Card({ layout = "content", className = "", ...props }: CardProps) {
  return <Dialog {...props} hideTitle className={`ayu-card ayu-${layout} ${className}`.trim()} />;
}

type BarProps = { title: string; onBack?: () => void; onClose: () => void; children?: ReactNode };

export function CardBar({ title, onBack, onClose, children }: BarProps) {
  const t = useT();
  return (
    <header className="ayu-bar">
      {onBack && <IconButton icon="back" label={t("chatlist.back")} onClick={onBack} />}
      <span className="ayu-title" title={title}>{title}</span>
      {children}
      <IconButton icon="close" label={t("drawer.close")} onClick={onClose} />
    </header>
  );
}

type SearchProps = Omit<ComponentPropsWithoutRef<"input">, "type"> & { label: string };
export function SearchField({ label, ...props }: SearchProps) {
  return (
    <div className="search-field">
      <Icon name="search" size={18} />
      <input type="search" aria-label={label} placeholder={label} {...props} />
    </div>
  );
}

export { Switch } from "./Switch";
export { Button } from "./Button";
export { Page } from "./Page";
