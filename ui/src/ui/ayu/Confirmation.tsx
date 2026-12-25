import { ActionRow } from "./Primitives";
import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useT } from "../../i18n";
import { Dialog } from "../Dialog";
import { Button } from "./Button";

type Request = { action: string; detail: ReactNode; danger: boolean };
type Ask = (action: string, detail: ReactNode, danger?: boolean) => Promise<boolean>;
const Context = createContext<Ask | null>(null);

/** Lives above menus so closing a menu cannot unmount its confirmation. */
export function ConfirmationProvider({ children }: { children: ReactNode }) {
  const t = useT();
  const [request, setRequest] = useState<Request | null>(null);
  const pending = useRef<((yes: boolean) => void) | null>(null);
  const ask = useCallback<Ask>((action, detail, danger = true) => new Promise((resolve) => {
    if (pending.current) return resolve(false);
    pending.current = resolve;
    setRequest({ action, detail, danger });
  }), []);
  useEffect(() => () => { pending.current?.(false); pending.current = null; }, []);
  const finish = (yes: boolean) => {
    pending.current?.(yes);
    pending.current = null;
    setRequest(null);
  };
  return <Context.Provider value={ask}>
    {children}
    {request && createPortal(
      <Dialog title={request.action} onClose={() => finish(false)} className="ayu-confirm">
        {typeof request.detail === "string" ? <p>{request.detail}</p> : request.detail}
        <ActionRow>
          <Button variant="secondary" onClick={() => finish(false)}>{t("group.cancel")}</Button>
          <Button variant={request.danger ? "danger" : "primary"} onClick={() => finish(true)}>{request.action}</Button>
        </ActionRow>
      </Dialog>, document.body)}
  </Context.Provider>;
}

export function useConfirm() {
  const ask = useContext(Context);
  if (!ask) throw new Error("ConfirmationProvider missing");
  return ask;
}
