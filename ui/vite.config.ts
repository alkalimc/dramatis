import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// The Tauri app's `devUrl` points at this port; a different free port would load nothing.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 5173, strictPort: true, host: "127.0.0.1" },
  build: {
    target: "safari16", outDir: "dist", emptyOutDir: true,
    // Keep the framework cacheable across changes to screens and wording.
    rolldownOptions: {
      output: {
        codeSplitting: { groups: [{ name: "react", test: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/ }] },
      },
    },
  },
  // The contrast and shell tests read these stylesheets as text; vitest otherwise hands CSS imports back empty.
  test: { environment: "jsdom", globals: true, css: { include: [/(tokens|base|layout|chat|panels|ayu)\.css/] } },
});
