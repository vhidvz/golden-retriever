// Validation and choice for the picture manifest. The runtime loads one manifest per install;
// parseManifest turns the unknown JSON into the typed shape and names the field that is wrong,
// so a broken bake is reported instead of half-drawn. Plain TypeScript with relative imports
// only: the Node bake tools import this module too.

import type { AssetSet, ClipInfo, Gaze, Manifest, Posture } from "./types";

/**
 * How near a growth point counts as the set for that growth in the design: close enough that a
 * change of set is a growth step, not a jump (the runtime may crossfade across it). chooseSet
 * still returns the nearest set outside it rather than failing.
 */
export const GROWTH_TOLERANCE = 0.08;

const POSTURES: readonly Posture[] = [
  "stand",
  "sit",
  "lie",
  "sleep_side",
  "sleep_curl",
  "sleep_chin",
];
const GAZES: readonly Gaze[] = ["front", "left", "right", "up", "down"];

/** A manifest that does not match the schema. The message names the offending path. */
export class ManifestError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ManifestError";
  }
}

interface NumberRule {
  /** What the value must be, phrased for the error message. */
  expected: string;
  min?: number;
  max?: number;
  /** The value must be strictly greater than this. */
  above?: number;
  integer?: boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function record(value: unknown, path: string): Record<string, unknown> {
  if (!isRecord(value)) throw new ManifestError(`${path} must be an object`);
  return value;
}

function array(value: unknown, path: string): unknown[] {
  if (!Array.isArray(value)) throw new ManifestError(`${path} must be an array`);
  return value;
}

function text(value: unknown, path: string, nonEmpty = false): string {
  if (typeof value !== "string") throw new ManifestError(`${path} must be a string`);
  if (nonEmpty && value.length === 0) throw new ManifestError(`${path} must be a non-empty string`);
  return value;
}

function number(value: unknown, path: string, rule: NumberRule): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    throw new ManifestError(`${path} must be ${rule.expected}`);
  }
  if (rule.integer && !Number.isInteger(value)) {
    throw new ManifestError(`${path} must be ${rule.expected}`);
  }
  if (rule.min !== undefined && value < rule.min) {
    throw new ManifestError(`${path} must be ${rule.expected}`);
  }
  if (rule.max !== undefined && value > rule.max) {
    throw new ManifestError(`${path} must be ${rule.expected}`);
  }
  if (rule.above !== undefined && value <= rule.above) {
    throw new ManifestError(`${path} must be ${rule.expected}`);
  }
  return value;
}

function boolean(value: unknown, path: string): boolean {
  if (typeof value !== "boolean") throw new ManifestError(`${path} must be a boolean`);
  return value;
}

function oneOf<T extends string>(value: unknown, allowed: readonly T[], path: string): T {
  if (typeof value !== "string" || !(allowed as readonly string[]).includes(value)) {
    throw new ManifestError(`${path} must be one of ${allowed.join(", ")}`);
  }
  return value as T;
}

function parseClip(value: unknown, path: string): ClipInfo {
  const raw = record(value, path);
  const name = text(raw.name, `${path}.name`, true);
  const fps = number(raw.fps, `${path}.fps`, { expected: "a positive number", above: 0 });
  // Before the posture: a clip without a frame count has no usable playback length.
  const frames = number(raw.frames, `${path}.frames`, {
    expected: "a non-negative integer",
    min: 0,
    integer: true,
  });
  const posture = oneOf(raw.posture, POSTURES, `${path}.posture`);
  const loop = boolean(raw.loop, `${path}.loop`);
  const gaze = oneOf(raw.gaze, GAZES, `${path}.gaze`);
  const groundSpeed =
    raw.ground_speed === null
      ? null
      : number(raw.ground_speed, `${path}.ground_speed`, {
          expected: "null or a positive number",
          above: 0,
        });
  const poseHash = text(raw.pose_hash, `${path}.pose_hash`);
  return {
    name,
    posture,
    fps,
    frames,
    loop,
    gaze,
    ground_speed: groundSpeed,
    pose_hash: poseHash,
  };
}

function parseFrame(value: unknown, path: string): { width: number; height: number } {
  const raw = record(value, path);
  return {
    width: number(raw.width, `${path}.width`, { expected: "a positive number", above: 0 }),
    height: number(raw.height, `${path}.height`, { expected: "a positive number", above: 0 }),
  };
}

function parseSet(value: unknown, path: string): AssetSet {
  const raw = record(value, path);
  const id = text(raw.id, `${path}.id`, true);
  const growth = number(raw.growth, `${path}.growth`, {
    expected: "a number between 0 and 1",
    min: 0,
    max: 1,
  });
  const bakeHeight = number(raw.bake_height_px, `${path}.bake_height_px`, {
    expected: "a positive number",
    above: 0,
  });
  const frame = parseFrame(raw.frame, `${path}.frame`);
  const ground = number(raw.ground, `${path}.ground`, {
    expected: "a number between 0 and 1",
    min: 0,
    max: 1,
  });
  const complete = boolean(raw.complete, `${path}.complete`);
  const old = raw.old === undefined ? false : boolean(raw.old, `${path}.old`);
  const clips = array(raw.clips, `${path}.clips`).map((clip, index) =>
    parseClip(clip, `${path}.clips[${index}]`),
  );
  return { id, growth, bake_height_px: bakeHeight, frame, ground, complete, old, clips };
}

/**
 * Validate unknown JSON as a Manifest. Every known field is checked; unknown extra fields are
 * ignored. Throws ManifestError naming the first offending path and what it must be.
 */
export function parseManifest(json: unknown): Manifest {
  const raw = record(json, "manifest");
  if (raw.version !== 1) {
    throw new ManifestError(
      `manifest.version ${String(raw.version)} is not supported (expected 1)`,
    );
  }
  const sets = array(raw.sets, "manifest.sets");
  if (sets.length === 0) throw new ManifestError("manifest.sets must contain at least one set");
  return {
    version: 1,
    sets: sets.map((set, index) => parseSet(set, `manifest.sets[${index}]`)),
  };
}

/**
 * The set the runtime draws at this growth: the nearest one, except that a complete set always
 * outranks an incomplete one, even when the incomplete one is closer. Equal distances go to the
 * newer (higher-growth) set, so a boundary never flickers. Outside GROWTH_TOLERANCE the nearest
 * set is still returned; an unknown growth never throws.
 */
export function chooseSet(manifest: Manifest, growth: number, old = false): AssetSet {
  const nonOld = manifest.sets.filter((set) => !set.old);
  const oldSets = manifest.sets.filter((set) => set.old);
  const pool = old ? (oldSets.length > 0 ? oldSets : manifest.sets) : nonOld.length > 0 ? nonOld : manifest.sets;
  const complete = pool.filter((set) => set.complete);
  const candidates = complete.length > 0 ? complete : pool;
  const first = candidates[0];
  if (first === undefined) throw new ManifestError("manifest.sets must contain at least one set");
  let best = first;
  for (const set of candidates) {
    const distance = Math.abs(set.growth - growth);
    const bestDistance = Math.abs(best.growth - growth);
    if (distance < bestDistance || (distance === bestDistance && set.growth > best.growth)) {
      best = set;
    }
  }
  return best;
}

/** The clip with this name in the set, or undefined when the set lacks it. */
export function clipByName(set: AssetSet, name: string): ClipInfo | undefined {
  return set.clips.find((clip) => clip.name === name);
}
