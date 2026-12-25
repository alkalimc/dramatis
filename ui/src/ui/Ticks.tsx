import { Icon } from "./Icon";
import { useT } from "../i18n";
import type { Delivery } from "../lib/ticks";

/** The delivery marks of the user's own message: one tick once a reply is under way, two when it is done. */
export function Ticks({ delivery }: { delivery: Delivery }) {
  const t = useT();
  if (delivery === 0) return null;
  return (
    <span className={`ticks ticks-${delivery}`} role="img" aria-label={t(delivery === 1 ? "message.status.sent" : "message.status.answered")}>
      <Icon name={delivery === 1 ? "check" : "answered"} size={18} />
    </span>
  );
}
