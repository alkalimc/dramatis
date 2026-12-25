let highlight: { element: HTMLElement; timer: ReturnType<typeof setTimeout> } | undefined;

export function clearHighlight(id?: string) {
  if (!highlight || (id !== undefined && highlight.element.id !== `m-${id}`)) return;
  clearTimeout(highlight.timer);
  highlight.element.classList.remove("flash");
  highlight = undefined;
}

/** Scroll the open log to a message. Only the latest target can be highlighted. */
export function jumpTo(id: string): boolean {
  clearHighlight();
  const el = document.getElementById(`m-${id}`);
  if (!el) return false;
  el.scrollIntoView?.({ block: "center" });
  el.classList.add("flash");
  highlight = { element: el, timer: setTimeout(clearHighlight, 1600) };
  return true;
}
