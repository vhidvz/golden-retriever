#!/usr/bin/env node
// Merge several partial bakes of the same set (same id, growth and frame geometry) into one
// complete set directory.
//
//   node tools/dog/merge.mjs --set /tmp/cc0-slow --set /tmp/cc0-fast --set /tmp/cc0-trans \
//       --out assets/dog/build/sets/cc0-adult
//
// A bake run can cover a group of clips at its own rate (slow clips at 10 fps, gaits at their
// native rate, transitions at 15 fps) without slowing the fast clips down or speeding the
// slow ones up. Each input is validated by check.mjs; duplicate clip names and mismatched set
// metadata are refused; the merged set is validated again before the tool reports success.
import { cpSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkSet } from "./check.mjs";

export function parseArgs(argv) {
  const args = { sets: [], out: "" };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === "--set") {
      const value = argv[++i];
      if (!value || value.startsWith("--")) return { error: "--set needs a directory" };
      args.sets.push(value);
    } else if (flag === "--out") {
      const value = argv[++i];
      if (!value || value.startsWith("--")) return { error: "--out needs a directory" };
      args.out = value;
    } else {
      return { error: `unknown argument ${flag}` };
    }
  }
  if (args.sets.length === 0) return { error: "pass at least one --set <dir>" };
  if (!args.out) return { error: "pass --out <dir>" };
  return args;
}

function sameGeometry(a, b) {
  return (
    a.id === b.id &&
    a.growth === b.growth &&
    a.bake_height_px === b.bake_height_px &&
    a.ground === b.ground &&
    a.frame?.width === b.frame?.width &&
    a.frame?.height === b.frame?.height
  );
}

export async function mergeSets(setDirs, outDir) {
  const parts = [];
  for (const dir of setDirs) {
    const { findings } = await checkSet(dir);
    if (findings.length > 0) throw new Error(`${dir} is not a shippable set:\n  ${findings.join("\n  ")}`);
    const manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
    if (manifest.complete !== true) throw new Error(`${dir} is incomplete; finish the bake before merging`);
    parts.push({ dir, manifest });
  }
  const base = parts[0].manifest;
  const clips = [];
  const names = new Set();
  const sources = [];
  for (const { dir, manifest } of parts) {
    if (!sameGeometry(base, manifest)) throw new Error(`${dir} does not share the set geometry of ${parts[0].dir}`);
    for (const clip of manifest.clips) {
      if (names.has(clip.name)) throw new Error(`two parts both contain clip "${clip.name}"`);
      names.add(clip.name);
      clips.push(clip);
      sources.push({ dir, clip: clip.name });
    }
  }
  const target = resolve(outDir);
  const staging = `${target}.staging-${process.pid}`;
  rmSync(staging, { recursive: true, force: true });
  mkdirSync(staging, { recursive: true });
  for (const { dir, clip } of sources) {
    cpSync(join(resolve(dir), clip), join(staging, clip), { recursive: true });
  }
  const merged = { ...base, clips, complete: true };
  writeFileSync(join(staging, "manifest.json"), `${JSON.stringify(merged, null, 2)}\n`, "utf8");
  const { findings } = await checkSet(staging);
  if (findings.length > 0) {
    rmSync(staging, { recursive: true, force: true });
    throw new Error(`merged set failed its check:\n  ${findings.join("\n  ")}`);
  }
  rmSync(target, { recursive: true, force: true });
  cpSync(staging, target, { recursive: true });
  rmSync(staging, { recursive: true, force: true });
  return { manifest: merged, target };
}

/** True when this file is the process's entry point; realpath keeps a symlinked checkout working. */
function isMain() {
  if (process.argv[1] === undefined) return false;
  try {
    return realpathSync(process.argv[1]) === fileURLToPath(import.meta.url);
  } catch {
    return false;
  }
}

if (isMain()) {
  const args = parseArgs(process.argv.slice(2));
  if (args.error) {
    console.error(`merge: ${args.error}`);
    console.error("usage: node tools/dog/merge.mjs --set <dir> [--set <dir>...] --out <dir>");
    process.exit(2);
  }
  try {
    const { manifest, target } = await mergeSets(args.sets, args.out);
    console.log(`merge: ${manifest.clips.length} clip(s), ${manifest.frame.width}x${manifest.frame.height} -> ${target}`);
  } catch (error) {
    console.error(`merge: ${error.message}`);
    process.exit(1);
  }
}
