#!/usr/bin/env node
// Assemble the install-wide dog manifest from one or more baked set directories and copy the
// pictures into the app's resource folder (`app/src-tauri/resources/dog/`).
//
//   node tools/dog/install.mjs --set assets/dog/build/sets/cc0-adult [--set ...]
//       [--out app/src-tauri/resources/dog]
//
// Each set directory holds one AssetSet manifest (`manifest.json`, checked by check.mjs). The
// runtime expects an install Manifest: { "version": 1, "sets": [AssetSet, ...] }. A set that
// fails the checker is refused, never installed half-way.
import { cpSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkSet } from "./check.mjs";

export function parseArgs(argv) {
  const args = { sets: [], out: "app/src-tauri/resources/dog" };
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
  return args;
}

/** Read and validate the sets, returning one install Manifest. Throws with every finding. */
export async function buildInstallManifest(setDirs) {
  const sets = [];
  const seen = new Set();
  for (const dir of setDirs) {
    const { findings } = await checkSet(dir);
    if (findings.length > 0) {
      throw new Error(`${dir} is not a shippable set:\n  ${findings.join("\n  ")}`);
    }
    let manifest;
    try {
      manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
    } catch (error) {
      throw new Error(`${dir}/manifest.json could not be read: ${error.message}`);
    }
    if (seen.has(manifest.id)) throw new Error(`two sets share the id "${manifest.id}"`);
    seen.add(manifest.id);
    sets.push({ dir, manifest });
  }
  sets.sort((a, b) => a.manifest.growth - b.manifest.growth);
  const install = { version: 1, sets: sets.map((entry) => entry.manifest) };
  return { install, dirs: sets };
}

export async function installSets(setDirs, outDir) {
  const { install, dirs } = await buildInstallManifest(setDirs);
  // Copy into a sibling temporary folder, then replace the old picture folder, so a failed
  // copy never leaves a stale half-install.
  const target = resolve(outDir);
  const staging = `${target}.staging-${process.pid}`;
  rmSync(staging, { recursive: true, force: true });
  mkdirSync(staging, { recursive: true });
  for (const { dir, manifest } of dirs) {
    cpSync(resolve(dir), join(staging, manifest.id), { recursive: true });
  }
  writeFileSync(join(staging, "manifest.json"), `${JSON.stringify(install, null, 2)}\n`, "utf8");
  rmSync(target, { recursive: true, force: true });
  cpSync(staging, target, { recursive: true });
  rmSync(staging, { recursive: true, force: true });
  return { install, target };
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
    console.error(`install: ${args.error}`);
    console.error("usage: node tools/dog/install.mjs --set <dir> [--set <dir>] [--out <dir>]");
    process.exit(2);
  }
  try {
    const { install, target } = await installSets(args.sets, args.out);
    const clips = install.sets.reduce((sum, set) => sum + set.clips.length, 0);
    console.log(`install: ${install.sets.length} set(s), ${clips} clip(s) -> ${target} (${basename(target)})`);
  } catch (error) {
    console.error(`install: ${error.message}`);
    process.exit(1);
  }
}
