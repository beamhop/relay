/// <reference types="vitest/config" />
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { defineConfig, type Plugin } from "vite";

/** Fills in the service worker's file list and version once everything else is written. */
function serviceWorker(): Plugin {
  let out = "dist";
  return {
    name: "service-worker",
    apply: "build",
    configResolved: (c) => void (out = c.build.outDir),
    async writeBundle() {
      const files: string[] = [];
      const walk = (d: string) => {
        for (const f of readdirSync(d)) {
          const p = join(d, f);
          if (statSync(p).isDirectory()) walk(p);
          else files.push(p);
        }
      };
      walk(out);
      files.sort();
      const hash = createHash("sha256");
      const shell: string[] = [];
      for (const f of files) {
        const name = relative(out, f).replaceAll("\\", "/");
        if (name === "sw.js" || name.endsWith(".txt")) continue;
        hash.update(name).update(readFileSync(f));
        if (!name.startsWith("icons/")) shell.push(name);
      }
      const src = readFileSync("src/sw.js", "utf8");
      const { writeFileSync } = await import("node:fs");
      hash.update(src);
      writeFileSync(join(out, "sw.js"), src.replace("__VERSION__", hash.digest("hex").slice(0, 12)).replace("__FILES__", JSON.stringify(shell)));
    },
  };
}

export default defineConfig({
  base: "/admin/",
  plugins: [svelte(), serviceWorker()],
  build: { target: "es2022", modulePreload: { polyfill: false }, assetsInlineLimit: 0, reportCompressedSize: true },
  server: { proxy: { "/admin/api": { target: process.env.RELAY ?? "http://127.0.0.1:3334", changeOrigin: false } } },
  test: { environment: "node", include: ["test/*.test.ts"] },
});
