import path from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// Static files loaded by the Tauri web view. Fonts and scripts stay separate files so the
// Content-Security-Policy in src-tauri/tauri.conf.json can stay strict (no inline scripts).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": path.resolve(import.meta.dirname, "src") } },
  clearScreen: false,
  build: { outDir: "dist", assetsInlineLimit: 0, sourcemap: false, modulePreload: { polyfill: false }, target: "es2022" },
  server: { port: 5181, strictPort: true, host: "127.0.0.1" },
  test: { environment: "node", include: ["src/**/*.test.ts", "src/**/*.test.tsx"] },
});
