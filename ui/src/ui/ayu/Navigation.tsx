import { useEffect, useRef } from "react";
import { Badge } from "../Badge";
import { Icon, type IconName } from "../Icon";

export type Destination = {
  id: string;
  label: string;
  icon: IconName;
  count?: number;
  onSelect: () => void;
};

/** Vertical on desktop, horizontal on narrow screens. Keep the active tab reachable. */
export function Navigation({ label, items, active }: { label: string; items: Destination[]; active: string }) {
  const current = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    current.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [active]);
  return <nav aria-label={label}>
    <ul>
      {items.map(({ id, label, icon, count, onSelect }) => (
        <li key={id}>
          <button ref={active === id ? current : undefined} type="button" className={active === id ? "rail-item on" : "rail-item"}
            aria-pressed={active === id} title={label} onClick={onSelect}>
            <span className="rail-icon">
              <Icon name={icon} size={30} />
              {!!count && <Badge count={count} decorative />}
            </span>
            <span className="rail-label">{label}</span>
          </button>
        </li>
      ))}
    </ul>
  </nav>;
}
