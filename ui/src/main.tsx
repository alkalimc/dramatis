import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { ErrorBoundary } from "./ui/ErrorBoundary";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/layout.css";
import "./styles/chat.css";
import "./styles/panels.css";
import "./styles/ayu.css";

// The webview's own right-click menu (reload, inspect) has no place in the app; text fields
// keep theirs for cut and paste. Runs on window, after the app's handlers have had their turn.
window.addEventListener("contextmenu", (e) => {
  if (!(e.target instanceof Element) || !e.target.closest("input, textarea, [contenteditable]")) e.preventDefault();
});

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ErrorBoundary>
      <App />
    </ErrorBoundary>
  </StrictMode>,
);

// A stray file drop must never navigate the webview away from an unsaved draft.
function preventFileNavigation(e: DragEvent) {
  if (Array.from(e.dataTransfer?.types ?? []).includes("Files")) e.preventDefault();
}
window.addEventListener("dragover", preventFileNavigation);
window.addEventListener("drop", preventFileNavigation);
