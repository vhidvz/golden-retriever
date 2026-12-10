#!/usr/bin/env node
// Fails if a vendor name could reach the interface (requirements NFR-BRAND-1).
//
// Scans everything that ships text to a person: the web front end, the HTML entry points,
// the Rust shell (tray words, window titles, command errors) and the Tauri configuration
// (product name, installer text). The gateway crates are not scanned: they name the
// protocols they implement in comments and docs, which never reach the interface; their
// errors cross into the app only as codes.
//
// Usage: node scripts/check-ui-brands.mjs   (from the repository root; exits 1 on a finding)

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const root = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");
const roots = ["app/src", "app/index.html", "app/overlay.html", "app/src-tauri/src", "app/src-tauri/tauri.conf.json", "app/src-tauri/capabilities"];
const extensions = new Set([".ts", ".tsx", ".html", ".css", ".rs", ".json"]);
// Lines in this list may name a vendor on purpose: the guards themselves.
const allowed = [
  { file: "app/src/lib/i18n.test.ts", reason: "the test that asserts the dictionaries are clean" },
  { file: "app/src-tauri/src/models.rs", pattern: /names_a_vendor|squeezed\.contains|"openrouter\/auto"|OpenRouter: Auto Router|"Open Router"|"open-router"|"STRIPE"/, reason: "the app's own vendor filter and its test" },
];
const brand = /open[\s_-]*router|stripe|ollama/i;

function* files(path) {
  const full = join(root, path);
  const info = statSync(full, { throwIfNoEntry: false });
  if (!info) return;
  if (info.isFile()) {
    yield path;
    return;
  }
  for (const entry of readdirSync(full)) {
    if (entry === "node_modules" || entry === "gen" || entry === "target") continue;
    yield* files(join(path, entry));
  }
}

const findings = [];
for (const start of roots) {
  for (const file of files(start)) {
    if (![...extensions].some((ext) => file.endsWith(ext))) continue;
    const rel = relative(root, join(root, file)).split("\\").join("/");
    const rule = allowed.find((a) => a.file === rel);
    if (rule && !rule.pattern) continue;
    readFileSync(join(root, file), "utf8")
      .split("\n")
      .forEach((line, i) => {
        if (brand.test(line) && !(rule && rule.pattern.test(line))) findings.push(`${rel}:${i + 1}: ${line.trim()}`);
      });
  }
}

if (findings.length) {
  console.error("Vendor names found where the interface could show them (NFR-BRAND-1):");
  for (const f of findings) console.error("  " + f);
  process.exit(1);
}
console.log("No vendor names in interface sources.");
