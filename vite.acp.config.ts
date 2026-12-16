import { copyFileSync, mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

// Bundle only the self-contained ACP adapter. Codex itself is the installed CLI.
// This front end runs outside Tauri and has no desktop IPC permissions.
const outDir = resolve("opencodex-engine/acp/dist");
const adapter = resolve("node_modules/@agentclientprotocol/codex-acp");

export default defineConfig({
  root: "src/acp",
  publicDir: false,
  plugins: [vue(), {
    name: "bundle-codex-acp",
    writeBundle() {
      mkdirSync(outDir, { recursive: true });
      copyFileSync(resolve(adapter, "dist/index.js"), resolve(outDir, "adapter.mjs"));
      copyFileSync(resolve(adapter, "LICENSE"), resolve(outDir, "adapter-LICENSE"));
    },
  }],
  build: {
    outDir,
    emptyOutDir: true,
    rollupOptions: { output: { entryFileNames: "app.js", assetFileNames: "style[extname]" } },
  },
});
