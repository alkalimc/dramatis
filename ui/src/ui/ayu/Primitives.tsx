import type { ComponentPropsWithoutRef, ReactNode } from "react";
import { Dialog } from "../Dialog";
import { Icon, type IconName } from "../Icon";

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

export type BarProps = { title: string; onBack?: () => void; onClose?: () => void; children?: ReactNode };

export function PanelBar({ title, onBack, onClose, children, back, close }: BarProps & { back: string; close: string }) {
  return (
    <header className="ayu-bar">
      {onBack && <IconButton icon="back" label={back} onClick={onBack} />}
      <span className="ayu-title" title={title}>{title}</span>
      {children}
      {onClose && <IconButton icon="close" label={close} onClick={onClose} />}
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

/** Keep secondary actions first and the primary action last, including when wrapping. */
export function ActionRow({ children }: { children: ReactNode }) {
  return <div className="row end wrap">{children}</div>;
}

export function FieldNotice({ id, urgent, children }: { id?: string; urgent?: boolean; children: ReactNode }) {
  return <p id={id} className="inline-error" role={urgent ? "alert" : "status"}>{children}</p>;
}
