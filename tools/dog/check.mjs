// Check one baked picture set before it ships. A set directory holds a single `manifest.json`
// shaped like the runtime's `AssetSet` and one directory per clip of numbered WebP frames:
// `<set>/<clip>/000.webp`, `001.webp`, ... The bake (Tasks 12-13) writes this layout; this tool
// reads it independently of the app's TypeScript (no build, no import) so a schema drift is
// caught rather than shared. Findings are stable-ordered strings, each naming the offending
// path relative to the set directory.
//
// Usage: node tools/dog/check.mjs <set-dir>
// Exit 0 clean, 1 with every finding printed, 2 on usage.

import { readFileSync, readdirSync, realpathSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// Mirrors app/app/lib/dog/types.ts. Kept in plain JS on purpose (the checker must not depend on
// the app's build); a change to the schema updates both sides.
const POSTURES = ["stand", "sit", "lie", "sleep_side", "sleep_curl", "sleep_chin"];
const GAZES = ["front", "left", "right", "up", "down"];
const FRAME_FILE = /^\d{3}\.webp$/;

function isRecord(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isFiniteNumber(value) {
  return typeof value === "number" && Number.isFinite(value);
}

function isPositive(value) {
  return isFiniteNumber(value) && value > 0;
}

/** A clip name is used as a directory name, so it must not escape the set directory. */
function isPlainName(name) {
  return name !== "." && name !== ".." && !name.includes("/") && !name.includes("\\");
}

function frameName(index) {
  return `${String(index).padStart(3, "0")}.webp`;
}

/**
 * Check a clip's declared frames. Returns true when every declared frame exists and is
 * non-empty (the clip is whole, whatever other findings it has); extra files are reported but
 * do not make the declared frames incomplete.
 */
function checkFrames(dir, name, count, findings) {
  const clipDir = join(dir, name);
  let entries;
  try {
    if (!statSync(clipDir).isDirectory()) {
      findings.push(`${name}: frame directory missing`);
      return false;
    }
    entries = readdirSync(clipDir);
  } catch {
    findings.push(`${name}: frame directory missing`);
    return false;
  }

  let whole = true;
  for (let index = 0; index < count; index += 1) {
    const file = frameName(index);
    const shown = `${name}/${file}`;
    let stat;
    try {
      stat = statSync(join(clipDir, file));
    } catch {
      findings.push(`${shown}: missing`);
      whole = false;
      continue;
    }
    if (!stat.isFile()) {
      findings.push(`${shown}: missing`);
      whole = false;
    } else if (stat.size === 0) {
      findings.push(`${shown}: empty`);
      whole = false;
    }
  }

  const extras = entries
    .filter((entry) => FRAME_FILE.test(entry) && Number(entry.slice(0, 3)) >= count)
    .sort();
  for (const entry of extras) {
    findings.push(`${name}/${entry}: extra frame (clip declares ${count})`);
  }

  return whole;
}

/** Validate the schema fields of one clip; frame files are checked by the caller. */
function checkClipFields(clip, base, findings) {
  if (!POSTURES.includes(clip.posture)) {
    findings.push(`${base}.posture must be one of ${POSTURES.join(", ")}`);
  }
  if (!isPositive(clip.fps)) {
    findings.push(`${base}.fps must be a positive number`);
  }
  if (!Number.isInteger(clip.frames) || clip.frames < 0) {
    findings.push(`${base}.frames must be a non-negative integer`);
  }
  if (typeof clip.loop !== "boolean") {
    findings.push(`${base}.loop must be a boolean`);
  }
  if (!GAZES.includes(clip.gaze)) {
    findings.push(`${base}.gaze must be one of ${GAZES.join(", ")}`);
  }
  if (clip.ground_speed !== null && !isPositive(clip.ground_speed)) {
    findings.push(`${base}.ground_speed must be null or a positive number`);
  }
  if (typeof clip.pose_hash !== "string" || clip.pose_hash.length === 0) {
    findings.push(`${base}.pose_hash must be a non-empty string`);
  }
}

/**
 * Validate the baked set at `dir`. Returns `{ findings }`: an empty array means the set is
 * shippable; each string names its path relative to `dir`. Never throws for a bad set.
 */
export async function checkSet(dir) {
  const findings = [];
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
  } catch (error) {
    if (error && error.code === "ENOENT") {
      findings.push("manifest.json: missing");
    } else if (error instanceof SyntaxError) {
      findings.push(`manifest.json: invalid JSON (${error.message})`);
    } else {
      findings.push(`manifest.json: cannot read (${error.message})`);
    }
    return { findings };
  }

  if (!isRecord(manifest)) {
    findings.push("manifest.json: must be a JSON object");
    return { findings };
  }

  // The AssetSet fields, in the schema's order.
  if (typeof manifest.id !== "string" || manifest.id.length === 0) {
    findings.push("manifest.json: id must be a non-empty string");
  }
  if (!isFiniteNumber(manifest.growth) || manifest.growth < 0 || manifest.growth > 1) {
    findings.push("manifest.json: growth must be a number between 0 and 1");
  }
  if (!isPositive(manifest.bake_height_px)) {
    findings.push("manifest.json: bake_height_px must be a positive number");
  }
  if (!isRecord(manifest.frame)) {
    findings.push("manifest.json: frame must be an object with positive width and height");
  } else {
    if (!isPositive(manifest.frame.width)) {
      findings.push("manifest.json: frame.width must be a positive number");
    }
    if (!isPositive(manifest.frame.height)) {
      findings.push("manifest.json: frame.height must be a positive number");
    }
  }
  if (!isFiniteNumber(manifest.ground) || manifest.ground < 0 || manifest.ground > 1) {
    findings.push("manifest.json: ground must be a number between 0 and 1");
  }
  const complete = typeof manifest.complete === "boolean" ? manifest.complete : null;
  if (complete === null) {
    findings.push("manifest.json: complete must be a boolean");
  }
  if (!Array.isArray(manifest.clips)) {
    findings.push("manifest.json: clips must be an array");
    return { findings };
  }

  // Per clip: true when its declared frames are whole, false when they are not (or cannot be
  // checked), or null for a duplicate name (not a clip of its own).
  const states = [];
  const seen = new Set();
  manifest.clips.forEach((clip, index) => {
    const base = `manifest.json: clips[${index}]`;
    if (!isRecord(clip)) {
      findings.push(`${base} must be an object`);
      states.push(false);
      return;
    }
    if (typeof clip.name !== "string" || clip.name.length === 0) {
      findings.push(`${base}.name must be a non-empty string`);
      checkClipFields(clip, base, findings);
      states.push(false);
      return;
    }
    if (!isPlainName(clip.name)) {
      findings.push(`${base}.name must be a plain directory name, not "${clip.name}"`);
      checkClipFields(clip, base, findings);
      states.push(false);
      return;
    }
    if (seen.has(clip.name)) {
      findings.push(`${base}.name is a duplicate clip name "${clip.name}"`);
      states.push(null);
      return;
    }
    seen.add(clip.name);

    checkClipFields(clip, base, findings);
    const framesWhole =
      Number.isInteger(clip.frames) && clip.frames >= 0
        ? checkFrames(dir, clip.name, clip.frames, findings)
        : false;
    states.push(framesWhole);
  });

  // A complete set has no excuses: every clip's declared frames must be whole. Missing or empty
  // frames also produce their own per-frame finding above; extra files are not incompleteness.
  if (complete === true) {
    states.forEach((whole, index) => {
      if (whole !== false) return;
      const clip = manifest.clips[index];
      const label =
        isRecord(clip) && typeof clip.name === "string" && clip.name.length > 0
          ? `clip "${clip.name}"`
          : `clips[${index}]`;
      findings.push(`manifest.json: complete is true but ${label} is not whole`);
    });
  }

  return { findings };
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
  const args = process.argv.slice(2);
  if (args.length !== 1) {
    console.error("usage: node tools/dog/check.mjs <set-dir>");
    process.exit(2);
  }
  const { findings } = await checkSet(args[0]);
  for (const finding of findings) console.log(finding);
  if (findings.length > 0) {
    console.error(`${args[0]}: ${findings.length} finding(s)`);
    process.exit(1);
  }
  console.log(`${args[0]}: ok`);
}
