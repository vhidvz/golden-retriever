// The pure pose recorder: it samples `applyActivity` at each clip's catalog frame rate and
// stamps a SHA-256 per clip. The Blender bake (Task 13) reads this file; the runtime never does.
// Each clip carries its catalog metadata (posture, gaze, loop, ground speed, fps) so the Python
// side never needs to import the TypeScript catalog. Poses are in standing heights and degrees.

import { createHash } from "node:crypto";
import { CLIPS } from "./catalog";
import { applyActivity, posturePose, seedForClip, type Channels } from "./channels";
import { applySecondary } from "./secondary";
import { REPEAT_CLIPS } from "./selection";
import type { Gaze, Posture } from "./types";

/** One recorded clip: the catalog metadata, the sampled frames, and the hash the manifest keeps. */
export interface PoseClip {
  name: string;
  posture: Posture;
  gaze: Gaze;
  loop: boolean;
  ground_speed: number | null;
  /** The rate the frames were sampled at (30 baseline, 60 for the fast clips). */
  fps: number;
  frames: Channels[];
  /** SHA-256 of the frames JSON, stable across runs. */
  pose_hash: string;
}

/** The file `tools/dog/record.ts` writes and `bake.py` consumes. Each frame carries the pose
 * channels plus `spin` (body yaw in degrees), which the bake applies to the whole dog: that is how
 * the tail chase and the turn clips draw a whole turn. The ten lower-joint channels are optional;
 * an absent one is neutral 0. */
export interface PosesFile {
  version: 1;
  growth: number;
  /** The file's nominal rate: the clip's rate for one clip, the 30 fps baseline for `--all`. */
  fps: number;
  clips: PoseClip[];
}

/** The catalog's baseline bake rate; a clip's own `fps` is authoritative when it differs. */
const BASELINE_FPS = 30;

/** The hash over exactly the frames JSON, so the same poses give the same hash on every run. */
export function poseHash(frames: Channels[]): string {
  return createHash("sha256").update(JSON.stringify(frames)).digest("hex");
}

function recordOne(name: string, growth: number): PoseClip {
  const spec = CLIPS[name];
  if (!spec) throw new Error(`unknown clip "${name}": not in the catalog`);
  const base = posturePose(spec.posture);
  const seed = seedForClip(name);
  // The manifest's frame-count rule: round(seconds x the clip's fps).
  const count = Math.round(spec.seconds * spec.fps);
  const poses: Channels[] = [];
  for (let index = 0; index < count; index += 1) {
    poses.push(applyActivity(base, name, index / spec.fps, 1, seed, growth));
  }
  // A clip with a hold starts and ends at its resting posture, like a one-shot. The scratch and
  // the tail chase are one-shots the engine repeats, so their springs must close like a loop's.
  const repeats = (spec.loop && !spec.hold) || REPEAT_CLIPS.has(name);
  const frames = applySecondary(poses, spec.fps, repeats);
  return {
    name,
    posture: spec.posture,
    gaze: spec.gaze,
    loop: spec.loop,
    ground_speed: spec.ground_speed,
    fps: spec.fps,
    frames,
    pose_hash: poseHash(frames),
  };
}

/** Record one catalog clip at its own frame rate. */
export function recordClip(clip: string, growth: number): PosesFile {
  const spec = CLIPS[clip];
  if (!spec) throw new Error(`unknown clip "${clip}": not in the catalog`);
  return { version: 1, growth, fps: spec.fps, clips: [recordOne(clip, growth)] };
}

/** Record every catalog clip, in catalog order, into one file for the full bake. */
export function recordAll(growth: number): PosesFile {
  return {
    version: 1,
    growth,
    fps: BASELINE_FPS,
    clips: Object.keys(CLIPS).map((name) => recordOne(name, growth)),
  };
}
