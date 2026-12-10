// Clip selection: the pure layer that turns the core's state into the clip the renderer
// plays. It reads the catalog and nothing else, so the engine can call it every frame and
// the Node bake tools can import it. The rules are dog-motion.md sections 4.4, 5.3 and 7;
// that document is the authority. Plain TypeScript with relative imports only.

import type { StateMsg } from "../api";
import { CLIPS, baseClip, lookClip, transitionClip } from "./catalog";
import type { Gaze, Posture } from "./types";

/** The allowed playback-rate clamp for a locomotion clip (dog-motion.md 4.4). */
export const PLAYBACK_MIN = 0.6;
export const PLAYBACK_MAX = 1.6;

/** The core's look targets. */
export type LookAt = "you" | "screen" | "notification" | "sound";

/**
 * The gaze a look event asks for (dog-motion.md 5.2). A `sound` carries no direction in the
 * event, so the core's seed picks a side; `you` and `screen` are the person in front.
 */
export function lookForEvent(at: LookAt, seed: number): Gaze {
  switch (at) {
    case "you":
    case "screen":
      return "front";
    case "notification":
      return "up";
    case "sound":
      return seed % 2 === 0 ? "right" : "left";
  }
}

/** The locomotion clip the core's activity and variant name (dog-motion.md 4.4). */
export function paceClip(activity: string, variant: number): string {
  if (activity === "zoomies") return "gallop";
  if (activity === "walk") {
    if (variant === 1) return "trot";
    if (variant === 2) return "walk_sniff";
  }
  return "walk";
}

/** The resting clip each posture activity settles into (dog-motion.md 7.1). */
const RESTING_CLIPS: Readonly<Record<string, string>> = {
  stand: "stand_idle",
  sit: "sit_idle",
  lie: "lie_chin",
  sleep: "sleep_side",
};

const POSTURES: readonly Posture[] = [
  "stand",
  "sit",
  "lie",
  "sleep_side",
  "sleep_curl",
  "sleep_chin",
];

/** The drawn transitions, so a transition in flight can be recognized by name. */
const TRANSITIONS: ReadonlySet<string> = new Set(
  POSTURES.flatMap((from) =>
    POSTURES.map((to) => transitionClip(from, to)).filter(
      (name): name is string => name !== null,
    ),
  ),
);

/** A clip name and the posture the clip is drawn in. */
export interface ClipChoice {
  clip: string;
  posture: Posture;
}

export interface NextClipInput {
  state: StateMsg;
  now: number;
  previous: string | null;
  previousElapsed: number;
  lookUntil: number;
  lookGaze: Gaze;
}

function spec(name: string) {
  const clip = CLIPS[name];
  if (!clip) throw new Error(`no clip "${name}" in the catalog`);
  return clip;
}

/** Only the resting postures have look clips; an asleep dog does not look (5.3). */
function lookPosture(posture: Posture): Posture | null {
  if (posture === "stand" || posture === "sit" || posture === "lie") return posture;
  return null;
}

/** The clip the core's activity asks for, and the posture it is drawn in. */
function targetClip(state: StateMsg, restingPosture: Posture): ClipChoice {
  const resting = RESTING_CLIPS[state.activity];
  if (resting !== undefined) {
    return { clip: resting, posture: spec(resting).posture };
  }
  if (state.activity === "walk" || state.activity === "zoomies") {
    const clip = paceClip(state.activity, state.variant);
    return { clip, posture: spec(clip).posture };
  }
  // A one-shot clip takes the resting posture for the clips the posture picks (a yawn).
  const clip = baseClip(state.activity, state.variant, restingPosture);
  return { clip, posture: spec(clip).posture };
}

/**
 * The clip to show now, and the posture it is drawn in. Order: a one-shot clip is played to
 * its authored end; a drawn transition already under way is held to its end; a look wins
 * while its event lasts; a posture change plays its drawn transition first; then the target.
 */
export function nextClip(input: NextClipInput): ClipChoice {
  const { state, now, previous, previousElapsed, lookUntil, lookGaze } = input;
  const previousPosture = previous === null ? "stand" : spec(previous).posture;
  const target = targetClip(state, previousPosture);
  const targetSpec = spec(target.clip);

  // A one-shot clip is played to its authored end; a look never cuts it short (7.2, 5.3).
  if (previous === target.clip && !targetSpec.loop && previousElapsed < targetSpec.seconds) {
    return target;
  }

  // A drawn transition already under way is held for its authored length.
  if (previous !== null && TRANSITIONS.has(previous)) {
    const inFlight = spec(previous);
    if (previousElapsed < inFlight.seconds && inFlight.posture === target.posture) {
      return { clip: previous, posture: inFlight.posture };
    }
  }

  // A look wins over an idle or looping clip while its event lasts (5.3). The resting
  // posture picks the look clip; a repeated look in the same direction returns the same
  // name, so the engine keeps the clip's elapsed time instead of restarting the fade.
  if (now < lookUntil) {
    const posture = lookPosture(target.posture);
    if (posture !== null) return { clip: lookClip(lookGaze, posture), posture };
  }

  // A posture change plays its drawn transition first, then the target (7.4).
  if (previousPosture !== target.posture) {
    const transition = transitionClip(previousPosture, target.posture);
    if (transition !== null) return { clip: transition, posture: spec(transition).posture };
  }

  return target;
}
