import { useEffect, useEffectEvent, type RefObject } from "react";
import type { Message } from "../api";
import { useDispatch } from "../store";

const threshold = 64;
const controls = "button, a, input, textarea, .sources-panel, .choices, .message-avatar";

export function useReplyGesture(ref: RefObject<HTMLElement | null>, messages: Message[]) {
  const dispatch = useDispatch();
  // New messages can arrive while fingers are down. Keep the gesture alive and
  // resolve its original target against the latest history only on release.
  const reply = useEffectEvent((row: HTMLElement) => {
    const message = messages.find(m => row.id === `m-${m.id}`);
    if (!message) return;
    dispatch({ type: "reply", channel: message.channel, message });
    row.closest(".channel")?.querySelector<HTMLTextAreaElement>(".composer textarea")?.focus();
  });
  useEffect(() => {
    const log = ref.current;
    if (!log) return;
    let drag: { row: HTMLElement; id: number; x: number; y: number } | undefined;
    let active: HTMLElement | undefined;
    let distance = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;

    function target(e: Event) {
      const el = e.target;
      if (!(el instanceof Element) || el.closest(controls)) return;
      return el.closest<HTMLElement>("article.message[id]") ?? undefined;
    }
    function show(row: HTMLElement, dx: number) {
      active = row;
      distance = Math.min(80, Math.max(0, dx));
      row.dataset.swipe = distance >= threshold ? "ready" : "moving";
      row.style.setProperty("--reply-pull", String(distance));
    }
    function cancel() {
      clearTimeout(timer);
      if (active) {
        delete active.dataset.swipe;
        active.style.removeProperty("--reply-pull");
      }
      active = drag = undefined;
      distance = 0;
    }
    function finish() {
      const row = active;
      const ready = distance >= threshold;
      cancel();
      if (!ready || !row?.isConnected) return;
      reply(row);
    }
    function down(e: PointerEvent) {
      cancel();
      const row = target(e);
      if (!row || e.button !== 0 || e.isPrimary === false || e.shiftKey) return;
      // Keep ordinary mouse text selection. Alt-drag also works directly on text.
      if (e.pointerType === "mouse" && !e.altKey && (e.target as Element).closest(".speech, .scene")) return;
      drag = { row, id: e.pointerId, x: e.clientX, y: e.clientY };
      row.setPointerCapture?.(e.pointerId);
    }
    function move(e: PointerEvent) {
      if (!drag || drag.id !== e.pointerId) return;
      const dx = drag.x - e.clientX, dy = Math.abs(drag.y - e.clientY);
      if (!active && Math.max(Math.abs(dx), dy) < 8) return;
      if ((!active && dx <= dy * 1.4) || (dy > 48 && dy * 1.4 > Math.abs(dx))) return cancel();
      show(drag.row, dx);
    }
    function up(e: PointerEvent) {
      if (drag?.id !== e.pointerId) return;
      move(e);
      finish();
    }
    function wheel(e: WheelEvent) {
      if (drag || e.ctrlKey || e.shiftKey || e.deltaMode !== 0) return;
      const horizontal = Math.abs(e.deltaX);
      const vertical = Math.abs(e.deltaY);
      // Wheel events have no portable finger-up phase. Lock the axis once,
      // tolerate small diagonal samples and allow pauses during a slow pull.
      if (!active && (e.deltaX <= 0 || horizontal <= vertical * 1.4)) return;
      if (active && vertical > Math.max(12, horizontal * 2)) return cancel();
      const row = active ?? target(e);
      if (!row) return;
      e.preventDefault();
      if (!horizontal) return;
      show(row, distance + e.deltaX);
      clearTimeout(timer);
      if (!distance) return cancel();
      timer = setTimeout(finish, distance >= threshold ? 180 : 600);
    }
    function escape(e: KeyboardEvent) {
      if (e.key === "Escape" && (drag || active)) {
        e.stopPropagation();
        cancel();
      }
    }
    const controller = new AbortController();
    const { signal } = controller;
    log.addEventListener("pointerdown", down, { signal });
    log.addEventListener("pointermove", move, { signal });
    log.addEventListener("pointerup", up, { signal });
    log.addEventListener("pointercancel", cancel, { signal });
    log.addEventListener("lostpointercapture", cancel, { signal });
    log.addEventListener("wheel", wheel, { passive: false, signal });
    window.addEventListener("blur", cancel, { signal });
    window.addEventListener("keydown", escape, { capture: true, signal });
    return () => {
      cancel();
      controller.abort();
    };
  }, [ref]);
}
