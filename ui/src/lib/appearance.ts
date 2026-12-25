import { createContext, useLayoutEffect, useState } from "react";

type Appearance = { size: "small" | "regular" | "large"; reduce: boolean };
const defaults: Appearance = { size: "regular", reduce: false };
const key = "ui.appearance";

function read(): Appearance {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? "{}");
    return { size: value.size === "small" || value.size === "large" ? value.size : "regular", reduce: value.reduce === true };
  } catch {
    return defaults;
  }
}

export const AppearanceContext = createContext<[Appearance, (next: Appearance) => void]>([defaults, () => {}]);

export function useAppearance() {
  const state = useState(read);
  const [appearance] = state;
  useLayoutEffect(() => {
    const root = document.documentElement;
    root.dataset.chatSize = appearance.size;
    root.dataset.motion = appearance.reduce ? "reduce" : "system";
    try { localStorage.setItem(key, JSON.stringify(appearance)); } catch { /* Session only. */ }
    return () => {
      delete root.dataset.chatSize;
      delete root.dataset.motion;
    };
  }, [appearance]);
  return state;
}

export const reducedMotion = () => document.documentElement.dataset.motion === "reduce"
  || (typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches);
