// The clip catalog: every clip the bake produces, and the activity-to-clip mapping the runtime
// selects from. The values are copied from `docs/golden-retriever/dog-motion.md` section 7; that
// document is the authority. Plain TypeScript with relative imports only: the Node bake tools
// import this module too.

import type { Gaze, Posture } from "./types";

export interface ClipSpec {
  name: string;
  posture: Posture;
  gaze: Gaze;
  fps: number;
  /** The clip's authored length in seconds. The bake derives its frame count from it. */
  seconds: number;
  loop: boolean;
  /** Standing heights per second for a locomotion clip; null for an in-place clip. */
  ground_speed: number | null;
}

/** The core's 20 activities, `snake_case`. */
export const ACTIVITIES: readonly string[] = [
  "drink",
  "eat",
  "greet",
  "groom",
  "invite",
  "lie",
  "play_bow",
  "roll",
  "scratch",
  "seek_attention",
  "shake",
  "sit",
  "sleep",
  "sniff",
  "stand",
  "stretch",
  "tail_chase",
  "walk",
  "yawn",
  "zoomies",
];

/**
 * The base clip for an activity variant (dog-motion.md section 7.1). The posture decides only
 * where the document has a posture-specific one-shot (a yawn); every other activity keeps the
 * posture its clip is drawn in, and the engine transitions first when it must. A variant the
 * core does not define folds into the activity's base clip. An unknown activity is a
 * programming error, not a missing clip.
 */
export function baseClip(activity: string, variant: number, posture: Posture): string {
  switch (activity) {
    case "drink":
      return "drink";
    case "eat":
      return "eat";
    case "greet":
      return variant === 1 ? "greet_turn" : "greet";
    case "groom":
      return variant === 1 ? "groom_flank" : "groom_paw";
    case "invite":
      // Variant 2 turns once as `invite_turn`, then continues as variant 0's `invite`.
      return variant === 1 ? "invite_bow" : variant === 2 ? "invite_turn" : "invite";
    case "lie":
      return variant === 1 ? "lie_side" : "lie_chin";
    case "play_bow":
      return "play_bow";
    case "roll":
      return "roll";
    case "scratch":
      return variant === 1 ? "scratch_r" : "scratch_l";
    case "seek_attention":
      return variant === 1 ? "seek_paw" : "seek_attention";
    case "shake":
      return "shake";
    case "sit":
      return "sit_idle";
    case "sleep":
      return variant === 1 ? "sleep_curl" : variant === 2 ? "sleep_chin" : "sleep_side";
    case "sniff":
      return variant === 1 ? "sniff_air" : "sniff_ground";
    case "stand":
      return "stand_idle";
    case "stretch":
      return variant === 1 ? "stretch_back" : "stretch";
    case "tail_chase":
      return variant === 1 ? "tail_chase_back" : "tail_chase";
    case "walk":
      return variant === 1 ? "trot" : variant === 2 ? "walk_sniff" : "walk";
    case "yawn":
      // The only posture-specific one-shot: the resting posture picks the clip (7.1). Sleep
      // postures are lying, so a yawn in one uses the lying clip.
      if (posture === "stand") return "yawn_stand";
      if (posture === "sit") return "yawn_sit";
      return "yawn_lie";
    case "zoomies":
      return "gallop";
    default:
      throw new Error(`unknown activity "${activity}": not one of the core's 20`);
  }
}

/** The look clip for a gaze direction in a resting posture: `look_<gaze>_<posture>` (7.3). */
export function lookClip(gaze: Gaze, posture: Posture): string {
  return `look_${gaze}_${posture}`;
}

/** The drawn posture transitions, from → to (7.4). Nothing else has a baked transition. */
const TRANSITIONS: readonly (readonly [Posture, Posture])[] = [
  ["stand", "sit"],
  ["sit", "stand"],
  ["stand", "lie"],
  ["lie", "stand"],
  ["sit", "lie"],
  ["lie", "sit"],
  ["lie", "sleep_side"],
  ["sleep_side", "lie"],
];

function transitionName(from: Posture, to: Posture): string {
  return `${from}_to_${to}`;
}

const DRAWN_TRANSITIONS: ReadonlySet<string> = new Set(
  TRANSITIONS.map(([from, to]) => transitionName(from, to)),
);

/**
 * The drawn transition between two postures, or null when the posture is unchanged or the bake
 * has none; the engine crossfades for 0.55 s in that case (7.4).
 */
export function transitionClip(from: Posture, to: Posture): string | null {
  if (from === to) return null;
  const name = transitionName(from, to);
  return DRAWN_TRANSITIONS.has(name) ? name : null;
}

function clip(
  name: string,
  posture: Posture,
  seconds: number,
  fps: number,
  loop: boolean,
  groundSpeed: number | null = null,
): ClipSpec {
  return { name, posture, gaze: "front", fps, seconds, loop, ground_speed: groundSpeed };
}

/** The 36 base clips, one per row of the clip specification table (7.2). */
const BASE_CLIPS: readonly ClipSpec[] = [
  clip("stand_idle", "stand", 4.0, 30, true),
  clip("sit_idle", "sit", 4.0, 30, true),
  clip("lie_chin", "lie", 4.0, 30, true),
  clip("lie_side", "lie", 4.0, 30, true),
  clip("sleep_side", "sleep_side", 5.0, 30, true),
  clip("sleep_curl", "sleep_curl", 5.0, 30, true),
  clip("sleep_chin", "sleep_chin", 5.0, 30, true),
  clip("walk", "stand", 1.36, 30, true, 0.55),
  clip("trot", "stand", 0.71, 30, true, 1.05),
  clip("walk_sniff", "stand", 2.68, 30, true, 0.28),
  clip("gallop", "stand", 0.88, 60, true, 1.87),
  clip("eat", "stand", 4.0, 30, true),
  clip("drink", "stand", 4.0, 30, true),
  clip("sniff_ground", "stand", 4.0, 30, true),
  clip("sniff_air", "stand", 3.0, 30, true),
  clip("play_bow", "stand", 3.7, 30, false),
  clip("stretch", "stand", 3.0, 30, false),
  clip("stretch_back", "stand", 3.0, 30, false),
  clip("yawn_stand", "stand", 2.5, 30, false),
  clip("yawn_sit", "sit", 2.5, 30, false),
  clip("yawn_lie", "lie", 2.5, 30, false),
  clip("shake", "stand", 2.0, 60, false),
  clip("roll", "lie", 4.0, 30, false),
  clip("scratch_l", "sit", 0.175, 60, false),
  clip("scratch_r", "sit", 0.175, 60, false),
  clip("groom_paw", "lie", 0.97, 30, true),
  clip("groom_flank", "sit", 0.97, 30, true),
  clip("tail_chase", "stand", 1.0, 60, false),
  clip("tail_chase_back", "stand", 1.0, 60, false),
  clip("greet", "stand", 3.0, 30, false),
  clip("greet_turn", "stand", 4.0, 30, false),
  clip("invite", "stand", 3.0, 30, true),
  clip("invite_bow", "stand", 2.6, 30, true),
  clip("invite_turn", "stand", 2.4, 30, false),
  clip("seek_attention", "sit", 3.4, 30, true),
  clip("seek_paw", "sit", 3.4, 30, true),
];

const GAZES: readonly Gaze[] = ["front", "left", "right", "up", "down"];
const RESTING_POSTURES: readonly Posture[] = ["stand", "sit", "lie"];

/** The 15 look clips: 2.0 s, 30 fps, looping, gaze is the direction (7.3). */
const LOOK_CLIPS: readonly ClipSpec[] = RESTING_POSTURES.flatMap((posture) =>
  GAZES.map(
    (gaze): ClipSpec => ({
      name: lookClip(gaze, posture),
      posture,
      gaze,
      fps: 30,
      seconds: 2.0,
      loop: true,
      ground_speed: null,
    }),
  ),
);

/** The 8 drawn transitions: 1.5 s, 30 fps, one-shot, recorded in the posture settled into (7.4). */
const TRANSITION_CLIPS: readonly ClipSpec[] = TRANSITIONS.map(([from, to]) =>
  clip(transitionName(from, to), to, 1.5, 30, false),
);

function byName(specs: readonly ClipSpec[]): Record<string, ClipSpec> {
  const clips: Record<string, ClipSpec> = {};
  for (const spec of specs) clips[spec.name] = spec;
  return clips;
}

/** Every clip the bake produces, keyed by name: 36 base clips, 15 looks, 8 transitions. */
export const CLIPS: Record<string, ClipSpec> = byName([
  ...BASE_CLIPS,
  ...LOOK_CLIPS,
  ...TRANSITION_CLIPS,
]);
