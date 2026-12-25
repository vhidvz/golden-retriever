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

/** The core's look targets. `down` is the small ear-drop look after a failed action. */
export type LookAt = "you" | "screen" | "notification" | "sound" | "down";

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
    case "down":
      return "down";
  }
}

/**
 * Seconds since the core's activity started, or null when the start is absent, in the future
 * or unusable. The engine and the selector share it so an activity's progress is read the
 * same way in both (dog-motion.md 7.2: `progress = elapsed / planned`).
 */
export function activityElapsed(state: StateMsg, now: number): number | null {
  if (!Number.isFinite(state.started) || state.started <= 0 || state.started > now) return null;
  return Math.max(0, now - state.started);
}

/**
 * One-shot clips whose frames follow the activity's progress over `planned_secs`, so the
 * movement takes the activity's whole planned length instead of freezing at its authored end
 * (dog-motion.md 7.2). `stretch_back` is variant 1's stretch.
 */
export const PROGRESS_CLIPS: ReadonlySet<string> = new Set([
  "stretch",
  "stretch_back",
  "shake",
  "roll",
  "greet_turn",
]);

/**
 * A one-shot clip much shorter than its activity restarts while the activity continues
 * (dog-motion.md 7.2): a 0.175 s scratch across a 3–8 s scratch, and a one-turn tail-chase
 * clip (1.0 s) that repeats a whole turn at a time across a longer tail chase.
 */
export const REPEAT_CLIPS: ReadonlySet<string> = new Set([
  "scratch_l",
  "scratch_r",
  "tail_chase",
  "tail_chase_back",
]);

/**
 * Movements with a beginning and an end, away from the resting posture in between. One that is
 * called off is played out before the next begins; cut half way, two dogs would show through each
 * other for the length of the crossfade.
 */
export const FINISHED_CLIPS: ReadonlySet<string> = new Set([
  "greet",
  "greet_turn",
  "play_bow",
  "invite_bow",
  "invite_turn",
  "yawn_stand",
  "yawn_sit",
  "yawn_lie",
  "stretch",
  "stretch_back",
  "shake",
  "roll",
  "tail_chase",
  "tail_chase_back",
  "turn_left",
  "turn_right",
]);

/** The drawn turn clips (OQ-28); one-shot half turns of the standing posture. */
export const TURN_CLIPS: ReadonlySet<string> = new Set(["turn_left", "turn_right"]);

/**
 * Activities during which a change of facing earns a drawn turn: he is on his feet and free to
 * turn (standing, walking, or running zoomies). Sitting, lying, sleeping, eating and a one-shot
 * movement keep their clip and mirror instead.
 */
export const TURN_ACTIVITIES: ReadonlySet<string> = new Set(["stand", "walk", "zoomies"]);

/**
 * The drawn turn for a change of facing direction, or null when the direction did not change.
 * With +1 facing right and -1 facing left, right→left plays `turn_left` and left→right
 * `turn_right`, matching the sign of the clip's own `spin`.
 */
export function turnClip(fromFacing: number, toFacing: number): string | null {
  const from = fromFacing < 0 ? -1 : 1;
  const to = toFacing < 0 ? -1 : 1;
  if (from === to) return null;
  return to < from ? "turn_left" : "turn_right";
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

/** The activities that settle into a resting posture (dog-motion.md 7.1). */
const RESTING_ACTIVITIES: ReadonlySet<string> = new Set(["stand", "sit", "lie", "sleep"]);

/** The activities whose clip may end before they do, and then give way to the posture's idle. */
const SETTLING_ACTIVITIES: ReadonlySet<string> = new Set(["greet", "play_bow", "yawn"]);

/** Only the awake resting activities have look clips; an asleep dog does not look (5.3). */
const LOOK_ACTIVITIES: ReadonlySet<string> = new Set(["stand", "sit", "lie"]);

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
  /** A drawn turn waiting to play for a facing change, or null/absent. */
  turn?: string | null;
}

function spec(name: string) {
  const clip = CLIPS[name];
  if (!clip) throw new Error(`no clip "${name}" in the catalog`);
  return clip;
}

/**
 * The clip the core's activity asks for, and the posture it is drawn in. The engine uses it
 * as the synthetic previous clip on its first shot, so a dog whose activity was already under
 * way resumes that clip instead of playing a posture transition he never made. `now` places
 * `invite` variant 2, whose turn gives way to variant 0's invitation once its turn is over
 * (dog-motion.md 7.1/7.2).
 */
export function targetClip(state: StateMsg, restingPosture: Posture, now: number): ClipChoice {
  // Resting activities honor the variant: lie 1 is the side lie, sleep 1 and 2 are the curl
  // and the chin (dog-motion.md 7.1). The posture argument only picks a yawn's clip.
  if (RESTING_ACTIVITIES.has(state.activity)) {
    const clip = baseClip(state.activity, state.variant, restingPosture);
    return { clip, posture: spec(clip).posture };
  }
  if (state.activity === "walk" || state.activity === "zoomies") {
    const clip = paceClip(state.activity, state.variant);
    return { clip, posture: spec(clip).posture };
  }
  // Invite variant 2 turns once, then continues as variant 0's invitation (7.1/7.2).
  if (state.activity === "invite" && state.variant === 2) {
    const elapsed = activityElapsed(state, now);
    const clip = elapsed !== null && elapsed >= spec("invite_turn").seconds
      ? "invite"
      : "invite_turn";
    return { clip, posture: spec(clip).posture };
  }
  // A one-shot clip takes the resting posture for the clips the posture picks (a yawn).
  const clip = baseClip(state.activity, state.variant, restingPosture);
  const info = spec(clip);
  // A one-shot the activity outlasts settles into the posture's idle after its authored end
  // instead of holding the last frame (a greeting, a play bow, a yawn). The progress and
  // repeat clips are spread or restarted by the engine over the activity's own clock.
  if (!info.loop && !PROGRESS_CLIPS.has(clip) && !REPEAT_CLIPS.has(clip)) {
    const elapsed = activityElapsed(state, now);
    if (elapsed !== null && elapsed >= info.seconds) {
      const idle = info.posture === "sit" ? "sit_idle" : info.posture === "lie" ? "lie_chin" : "stand_idle";
      return { clip: idle, posture: info.posture };
    }
  }
  return { clip, posture: info.posture };
}

/**
 * The clip to show now, and the posture it is drawn in. Order: a one-shot clip is played to
 * its authored end; a drawn transition already under way is held to its end; a posture
 * change plays its drawn transition before a look; a look wins while its event lasts and he
 * is settled in the target resting posture; then the target.
 */
export function nextClip(input: NextClipInput): ClipChoice {
  const { state, now, previous, previousElapsed, lookUntil, lookGaze } = input;
  const turn = input.turn ?? null;
  const previousPosture = previous === null ? "stand" : spec(previous).posture;
  const target = targetClip(state, previousPosture, now);
  const targetSpec = spec(target.clip);

  // A one-shot clip is played to its authored end; a look never cuts it short (7.2, 5.3).
  if (previous === target.clip && !targetSpec.loop && previousElapsed < targetSpec.seconds) {
    return target;
  }
  if (previous !== null && previousElapsed < spec(previous).seconds) {
    // So is one that began late because he had to stand up for it: the activity's clock has
    // passed the clip's length, but he has not finished yawning.
    const own = SETTLING_ACTIVITIES.has(state.activity)
      && baseClip(state.activity, state.variant, previousPosture) === previous
      && !spec(previous).loop;
    // A drawn transition is always finished. Cut off half way, he would jump back to a posture
    // he has already left. A drawn turn is likewise played once to its end rather than looping.
    if (own || TRANSITIONS.has(previous) || TURN_CLIPS.has(previous)) {
      return { clip: previous, posture: previousPosture };
    }
  }

  // A posture change plays its drawn transition first, then the target (7.4). Where none is
  // drawn the way leads through the lie, as it does for a dog.
  if (previousPosture !== target.posture) {
    const from = lyingBase(previousPosture);
    const to = lyingBase(target.posture);
    const transition = transitionClip(from, to) ?? transitionClip(from, "lie");
    if (transition !== null) return { clip: transition, posture: spec(transition).posture };
  }

  // A drawn turn wins once he is settled on his feet and no other one-shot movement is still
  // playing; it plays once, then the activity's clip resumes. A look waits for the turn.
  const busyOneShot = previous !== null
    && previousElapsed < spec(previous).seconds
    && FINISHED_CLIPS.has(previous);
  if (
    turn !== null &&
    TURN_CLIPS.has(turn) &&
    TURN_ACTIVITIES.has(state.activity) &&
    previousPosture === "stand" &&
    target.posture === "stand" &&
    !busyOneShot
  ) {
    return { clip: turn, posture: spec(turn).posture };
  }

  // A look wins only once he is settled in the target resting posture: stand, sit and lie
  // have look clips, and a pending posture change or a moving/busy activity keeps its clip
  // (5.3). The resting posture picks the look clip; a repeated look in the same direction
  // returns the same name, so the engine keeps the clip's elapsed time instead of
  // restarting the fade.
  if (
    now < lookUntil &&
    LOOK_ACTIVITIES.has(state.activity) &&
    previousPosture === target.posture
  ) {
    return { clip: lookClip(lookGaze, target.posture), posture: target.posture };
  }

  return target;
}

/** The curl and the chin-down sleep ease in from the lie and back out to it within their own
 * clips, so to a transition they are the lie. */
function lyingBase(posture: Posture): Posture {
  return posture === "sleep_curl" || posture === "sleep_chin" ? "lie" : posture;
}
