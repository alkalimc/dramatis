import type { T } from "../i18n";

/** Kilobytes as a short size, in the corpus's own unit words. */
export function sizeText(t: T, kb: number): string {
  if (kb < 1024) return t("storage.kb", { n: kb });
  if (kb < 1024 * 1024) return t("storage.mb", { n: (kb / 1024).toFixed(1) });
  return t("storage.gb", { n: (kb / 1024 / 1024).toFixed(1) });
}
