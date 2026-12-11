// Regenerate app/public/sounds/index.json from the recordings committed beside it. The
// runtime imports the index at build time (lib/dog/voice.ts); it never scans the folder, so
// a recording added without regenerating the index is never played. A take's group is its
// file name without a trailing `_<digits>`: `bark_2.ogg` is `bark`, `whine_pup_1.ogg` is
// `whine_pup`.
//
// Usage:
//   node tools/sounds/index.mjs          regenerate the committed index
//   node tools/sounds/index.mjs --check  exit 1 when the committed index is stale

import { readdir, readFile, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const soundsDir = join(root, "app", "public", "sounds");
const indexPath = join(soundsDir, "index.json");

/** The kind a recording belongs to: its file name without a trailing take number. */
function groupOf(file) {
  const base = file.slice(0, file.lastIndexOf("."));
  return base.replace(/_\d+$/, "");
}

const names = (await readdir(soundsDir))
  .filter((name) => /\.(ogg|wav)$/i.test(name))
  .sort();

const groups = {};
for (const name of names) {
  const group = groupOf(name);
  (groups[group] ??= []).push(name);
}
const sorted = {};
for (const group of Object.keys(groups).sort()) sorted[group] = groups[group];
const text = `${JSON.stringify(sorted, null, 2)}\n`;

if (process.argv.includes("--check")) {
  const current = await readFile(indexPath, "utf8").catch(() => "");
  if (current === text) {
    console.log("sounds index: up to date");
    process.exit(0);
  }
  console.error("sounds index: out of date; run node tools/sounds/index.mjs");
  process.exit(1);
}

await writeFile(indexPath, text);
console.log(
  `sounds index: ${names.length} recording(s) in ${Object.keys(sorted).length} group(s)`,
);
