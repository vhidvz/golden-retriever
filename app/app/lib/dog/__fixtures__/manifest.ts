import type { AssetSet, ClipInfo, Manifest } from "../types";

/** The idle the two fixture sets share. A fixture clip, not a real bake. */
const STAND_IDLE: ClipInfo = {
  name: "stand_idle",
  posture: "stand",
  fps: 30,
  frames: 41,
  loop: true,
  gaze: "front",
  ground_speed: null,
  pose_hash: "0".repeat(64),
};

/** The newborn set: a small body in the same baked frame. */
export const SET_G00: AssetSet = {
  id: "g00",
  growth: 0,
  bake_height_px: 280,
  frame: { width: 1075, height: 974 },
  ground: 0.92,
  complete: true,
  clips: [{ ...STAND_IDLE }],
};

/** The adult set, with a locomotion clip so ground speed has a value. */
export const SET_G09: AssetSet = {
  id: "g09",
  growth: 0.9,
  bake_height_px: 672,
  frame: { width: 1075, height: 974 },
  ground: 0.92,
  complete: true,
  clips: [
    { ...STAND_IDLE },
    {
      name: "walk",
      posture: "stand",
      fps: 30,
      frames: 41,
      loop: true,
      gaze: "front",
      ground_speed: 0.55,
      pose_hash: "1".repeat(64),
    },
  ],
};

export const FIXTURE: Manifest = { version: 1, sets: [SET_G00, SET_G09] };
