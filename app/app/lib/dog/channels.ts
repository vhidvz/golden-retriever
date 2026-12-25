// The pose channels and the bake-side motion math. The authority is
// `docs/golden-retriever/dog-motion.md` sections 2-8: this module copies the channels, their
// neutral values, the posture dictionaries, the gait/gaze/tail/blink rules and the activity
// recipes into deterministic functions. Plain TypeScript with relative imports only: the Node
// recorder (`tools/dog/record.ts`) imports it, and the runtime never does. Poses are in
// standing heights and degrees; the Blender bake maps each channel to a joint.

import { CLIPS, type ClipSpec } from "./catalog";
import { applyGait, gaitOf } from "./gait";
import { TAU, clamp, envelope, lerp, mulberry32, smoothstep, spline } from "./curves";
import type { Gaze, Posture } from "./types";

/** The pose channels (dog-motion.md section 2): the 20 whole-body channels and the ten
 * lower-joint channels. A channel not supplied by a posture or activity stays at its neutral
 * value; an absent lower-joint channel is neutral 0. The standing clips omit the lower-joint
 * channels, so their frames and pose hashes stay unchanged. */
export interface Channels {
  /** Body height as a multiplier on the hip pivot's rest height (0.44 at adult). */
  hip: number;
  /** Whole-body vertical offset added after `hip`; positive up. */
  lift: number;
  /** Body pitch; positive lifts the nose. */
  pitch: number;
  /** Body roll about the forward axis; 76 lies on his side, belly toward the person. */
  roll: number;
  /** Chest yaw relative to the hips; positive toward the viewer. */
  spineYaw: number;
  /** Chest pitch relative to the hips. */
  spinePitch: number;
  /** Chest roll relative to the hips: on his side the hips lie flat and the chest half way. */
  spineRoll: number;
  /** Foreleg swing at the shoulder; positive forward. */
  frontL: number;
  frontR: number;
  /** Front lower joint (the elbow); positive swings the lower leg forward. Optional: an
   * absent channel is neutral 0, and the standing clips leave it absent. */
  frontLLower?: number;
  frontRLower?: number;
  /** Front paw; positive tips the paw forward. Optional: absent is 0. */
  frontLPaw?: number;
  frontRPaw?: number;
  /** Hind-leg swing at the hip; positive forward. */
  hindL: number;
  hindR: number;
  /** Hind knee (the stifle); positive swings the shin forward. Optional: absent is 0. */
  hindLLower?: number;
  hindRLower?: number;
  /** Hind hock; positive swings the metatarsus forward. Optional: absent is 0. */
  hindLFoot?: number;
  hindRFoot?: number;
  /** Hind paw; positive tips the paw forward. Optional: absent is 0. */
  hindLPaw?: number;
  hindRPaw?: number;
  /** Neck angle; positive raises the neck and lifts the nose. */
  neck: number;
  /** Head pitch at the neck joint; positive lifts the nose. */
  head: number;
  /** Head yaw; positive toward the viewer. */
  headYaw: number;
  /** Head roll, one ear toward the shoulder. */
  headTilt: number;
  /** Tail-base angle; positive lowers the tail from horizontal. */
  tail: number;
  /** Tail swing sideways; positive toward the viewer. */
  tailYaw: number;
  /** Mouth opening, 0..1. */
  jaw: number;
  /** Eyelid opening, 0..1; 0 is closed. */
  eyes: number;
  /** Ear set, -1 pricked to +1 laid back. */
  ears: number;
  /** How far the body turns from its three-quarter view toward the person, 0..1. */
  faceViewer: number;
  /** Body yaw (degrees) the bake applies to the rig root's Y axis, for the turn clips. Unlike
   * the other channels it is cumulative: the tail chase accumulates a whole turn over its span,
   * and a turn clip holds the turn after it finishes. */
  spin: number;
  /** Fore-aft shift of the body over the paws, in standing heights; positive forward. */
  shift: number;
  /** How far the trunk rests on the ground, 0..1: the bake sets the body down on its lowest
   * point, whatever the age's proportions, and the flesh flattens where it touches. */
  weight: number;
  /** Ribcage swell, -1 (out) to 1 (in). */
  breath: number;
  /** Sag of the soft parts (belly, flank, chest) after a landing or a step, about -1..1. */
  sag: number;
  /** How far the neck lengthens down and forward, in standing heights: the reach to a bowl, or
   * the chin laid on the paws. */
  neckDown: number;
  neckOut: number;
  /** How far the legs fall open to the sides when they carry nothing, in degrees. */
  splay: number;
  /** How far the muscles have let go, 0..1: legs that carry nothing (`limp`) and the head
   * (`headRest`) fall until the ground, or the leg beneath, holds them. */
  limp: number;
  headRest: number;
  /** How far the head is kept upright whatever the body's roll, 0..1. */
  headLevel: number;
  /** The tail tip's own lagging lift and swing, and the ears' pendulum swing, in degrees. */
  tailTip: number;
  tailTipYaw: number;
  earSwing: number;
  earLift: number;
  /** How firmly each paw is planted, 0..1. A planted leg is solved from the hip to its paw
   * target, so the joints fold as the body sinks and the paw never slides or floats; at 0 the
   * leg follows its joint channels. */
  plantFL: number;
  plantFR: number;
  plantHL: number;
  plantHR: number;
  /** Paw targets from their standing places: forward (X) and up (Z) in standing heights, the
   * pastern or hock's pitch (M) and the paw's own pitch (T) in degrees. */
  pawFLX: number;
  pawFLZ: number;
  pawFLM: number;
  pawFLT: number;
  pawFRX: number;
  pawFRZ: number;
  pawFRM: number;
  pawFRT: number;
  pawHLX: number;
  pawHLZ: number;
  pawHLM: number;
  pawHLT: number;
  pawHRX: number;
  pawHRZ: number;
  pawHRM: number;
  pawHRT: number;
}

/** The neutral pose: standing, awake, tail at its 18 degree droop. Every value from section 2. */
export const NEUTRAL: Channels = Object.freeze({
  hip: 1.0,
  lift: 0.0,
  pitch: 0.0,
  roll: 0.0,
  spineYaw: 0.0,
  spinePitch: 0.0,
  frontL: 0.0,
  frontR: 0.0,
  hindL: 0.0,
  hindR: 0.0,
  neck: 0.0,
  head: 0.0,
  headYaw: 0.0,
  headTilt: 0.0,
  tail: 18.0,
  tailYaw: 0.0,
  jaw: 0.0,
  eyes: 1.0,
  ears: 0.0,
  faceViewer: 0.0,
  spin: 0.0,
  shift: 0.0,
  weight: 0.0,
  breath: 0.0,
  sag: 0.0,
  neckDown: 0.0,
  neckOut: 0.0,
  splay: 0.0,
  limp: 0.0,
  headRest: 0.0,
  headLevel: 0.0,
  spineRoll: 0.0,
  tailTip: 0.0,
  tailTipYaw: 0.0,
  earSwing: 0.0,
  earLift: 0.0,
  plantFL: 1.0,
  plantFR: 1.0,
  plantHL: 1.0,
  plantHR: 1.0,
  pawFLX: 0.0,
  pawFLZ: 0.0,
  pawFLM: 0.0,
  pawFLT: 0.0,
  pawFRX: 0.0,
  pawFRZ: 0.0,
  pawFRM: 0.0,
  pawFRT: 0.0,
  pawHLX: 0.0,
  pawHLZ: 0.0,
  pawHLM: 0.0,
  pawHLT: 0.0,
  pawHRX: 0.0,
  pawHRZ: 0.0,
  pawHRM: 0.0,
  pawHRT: 0.0,
});

export { seedForClip } from "./curves";

const STAND: Channels = { ...NEUTRAL };

/** Sitting: the rump rests on the ground, the hocks lie flat and the forelegs stand under a
 * raised chest. The joint channels stay beside the paw targets for a rig that has no leg solver
 * and for a leg that leaves the ground. */
const SIT: Channels = {
  ...NEUTRAL,
  hip: 0.45,
  shift: -0.02,
  weight: 1.0,
  pitch: 41.0,
  frontL: -28.0,
  frontR: -28.0,
  frontLLower: 0.0,
  frontRLower: -15.0,
  frontLPaw: 0.0,
  frontRPaw: 25.0,
  hindL: 12.0,
  hindR: 18.0,
  hindLLower: -85.0,
  hindRLower: -95.0,
  hindLFoot: 130.0,
  hindRFoot: 150.0,
  hindLPaw: 0.0,
  hindRPaw: 0.0,
  neck: -20.0,
  head: -20.0,
  tail: 6.0,
  pawFLX: -0.1,
  pawFRX: -0.075,
  pawHLX: 0.2,
  pawHLM: -80.0,
  pawHRX: 0.225,
  pawHRM: -80.0,
};

/** The sphinx: chest and belly on the ground, forearms flat ahead, haunches folded beside. */
const SPHINX: Channels = {
  ...NEUTRAL,
  hip: 0.42,
  weight: 1.0,
  pitch: 8.5,
  frontL: 80.0,
  frontR: 80.0,
  frontLLower: -18.0,
  frontRLower: -15.0,
  frontLPaw: -76.0,
  frontRPaw: -80.0,
  hindL: 75.0,
  hindR: 75.0,
  hindLLower: -115.0,
  hindRLower: -115.0,
  hindLFoot: 140.0,
  hindRFoot: 140.0,
  hindLPaw: 0.0,
  hindRPaw: 0.0,
  neck: 0.0,
  head: -6.0,
  tail: 26.0,
  pawFLX: 0.2,
  pawFLZ: -0.012,
  pawFLM: 82.0,
  pawFRX: 0.235,
  pawFRZ: -0.012,
  pawFRM: 82.0,
  // The hocks lie just ahead of the hips: farther forward, the knees stand up like a chair's.
  pawHLX: 0.09,
  pawHLM: -82.0,
  pawHRX: 0.115,
  pawHRM: -82.0,
};

/** Lying on the side, section 3. The hips lie flat, the chest half way, and the head is upright
 * with the chin on the ground, as a dog keeps it. He lies across the view with his belly toward
 * the person. The legs carry nothing: the upper pair has slid forward and folded over the lower
 * pair, and the bake lets every one of them fall to the ground. */
const SIDE: Channels = {
  ...NEUTRAL,
  hip: 0.27,
  shift: 0.075,
  weight: 1.0,
  limp: 1.0,
  headRest: 1.0,
  headLevel: 1.0,
  roll: 76.0,
  spineRoll: -36.0,
  spin: -32.0,
  spinePitch: -13.0,
  spineYaw: -7.0,
  frontL: 44.0,
  frontR: 6.0,
  frontLLower: 6.0,
  frontRLower: 52.0,
  frontLPaw: -58.0,
  frontRPaw: -66.0,
  hindL: 50.0,
  hindR: 8.0,
  hindLLower: -74.0,
  hindRLower: -30.0,
  hindLFoot: 52.0,
  hindRFoot: 26.0,
  hindLPaw: -20.0,
  hindRPaw: -14.0,
  neck: -8.0,
  head: 3.0,
  neckOut: 0.05,
  tail: 22.0,
  tailYaw: 34.0,
  tailTipYaw: 40.0,
  plantFL: 0,
  plantFR: 0,
  plantHL: 0,
  plantHR: 0,
};

/** The chin laid down from the sphinx: the chest settles lower and the neck reaches out along the
 * ground. The bake lowers the neck itself, until the head's weight is on the ground. */
const CHIN_DOWN = { pitch: -2.0, head: 4.0, neckDown: 0.03, neckOut: 0.12, headRest: 1.0 } as const;

function layChin(pose: Channels, on = 1): void {
  for (const [name, add] of Object.entries(CHIN_DOWN)) pose[name as keyof typeof CHIN_DOWN] += add * on;
}

// The sleep dictionaries add to the sphinx; sleep closes the eyes in every variant (section 3).
const SLEEP_CHIN: Channels = { ...SPHINX, eyes: 0 };
layChin(SLEEP_CHIN);

/** Curled: the spine bends round, the head is laid back beside the haunch, the tail comes to it. */
const SLEEP_CURL: Channels = {
  ...SLEEP_CHIN,
  spineYaw: 40.0,
  headYaw: 58.0,
  headTilt: 12.0,
  neckOut: 0.05,
  tailYaw: 70.0,
  tailTipYaw: 60.0,
  pawFLX: 0.1,
  pawFRX: 0.12,
};

const SLEEP_SIDE: Channels = { ...SIDE, eyes: 0 };

/** The posture dictionary the pose blends to (section 3). A fresh object each call. */
export function posturePose(posture: Posture): Channels {
  switch (posture) {
    case "stand":
      return { ...STAND };
    case "sit":
      return { ...SIT };
    case "lie":
      return { ...SPHINX };
    case "sleep_side":
      return { ...SLEEP_SIDE };
    case "sleep_curl":
      return { ...SLEEP_CURL };
    case "sleep_chin":
      return { ...SLEEP_CHIN };
    default:
      return { ...SPHINX };
  }
}

const TRANSITION_NAME = /^(stand|sit|lie|sleep_side)_to_(stand|sit|lie|sleep_side)$/;
const LOOK_NAME = /^look_(front|left|right|up|down)_(stand|sit|lie)$/;

/** The look direction offsets (section 5.2); the horizontal angles are 0 and +/-60 degrees. */
const LOOKS: Record<Gaze, { yaw: number; pitch: number }> = {
  front: { yaw: 0, pitch: 0 },
  left: { yaw: 60, pitch: 0 },
  right: { yaw: -60, pitch: 0 },
  up: { yaw: 0, pitch: 35 },
  down: { yaw: 0, pitch: -28 },
};

/** Where a clip is in its own time. A clip with a `hold` eases in, repeats the hold and eases
 * out; `beat` runs once over whatever part repeats, so a wave with a whole number of beats
 * always closes its loop. */
interface Moment {
  t: number;
  progress: number;
  /** 0 at the resting posture, 1 fully in the action. */
  on: number;
  /** The repeating part's progress, unclamped and continuous. */
  beat: number;
  /** The repeating part's length in seconds. */
  span: number;
}

function momentOf(spec: ClipSpec, t: number): Moment {
  const progress = clamp(t / spec.seconds, 0, 1);
  if (spec.hold) {
    const [from, to] = spec.hold;
    const span = to - from;
    const on = smoothstep(0, from, t) * (1 - smoothstep(to, spec.seconds, t));
    return { t, progress, on, beat: (t - from) / span, span };
  }
  return { t, progress, on: 1, beat: t / spec.seconds, span: spec.seconds };
}

/** A wave with a whole number of cycles over the repeating part. */
function wave(at: Moment, cycles: number, offset = 0): number {
  return Math.sin(TAU * Math.round(cycles) * at.beat + offset);
}

/** The whole number of cycles nearest a rate in cycles per second, at least one. */
function cyclesFor(at: Moment, perSecond: number): number {
  return Math.max(1, Math.round(perSecond * at.span));
}

/** One breath: the chest fills faster than it empties and rests before the next. */
function breathe(pose: Channels, at: Moment, perSecond: number, depth: number): void {
  const phase = (((at.beat * cyclesFor(at, perSecond)) % 1) + 1) % 1;
  const fill = smoothstep(0, 0.38, phase) * (1 - smoothstep(0.42, 0.9, phase));
  pose.breath += depth * fill;
  pose.spinePitch += 0.5 * depth * fill;
  pose.neck += 0.7 * depth * fill;
  if (pose.weight < 0.5) pose.hip += 0.004 * depth * fill;
}

/** A standing dog is never a statue: his weight drifts between the legs over planted paws. */
function shiftWeight(pose: Channels, at: Moment, amount: number): void {
  pose.shift += 0.012 * amount * wave(at, 1);
  pose.roll += 1.4 * amount * wave(at, 1, 0.6) - 1.4 * amount * Math.sin(0.6);
  pose.hip -= 0.008 * amount * (0.5 - 0.5 * Math.cos(TAU * 2 * at.beat));
}

/** The body lowered onto bent forelegs with the head at the floor: eating, drinking, sniffing. */
function reachDown(pose: Channels, on: number, depth: number): void {
  pose.pitch -= 13 * on * depth;
  pose.hip -= 0.09 * on * depth;
  pose.shift += 0.03 * on * depth;
  pose.spinePitch -= 12 * on * depth;
  pose.neck -= 76 * on * depth;
  pose.neckDown += 0.13 * on * depth;
  pose.neckOut += 0.06 * on * depth;
  pose.head += 6 * on * depth;
  pose.pawFLX += 0.05 * on;
  pose.pawFRX -= 0.04 * on;
  pose.tail += 10 * on;
}

/** The play bow: chest down on flat forearms, rump up. */
function bow(pose: Channels, dip: number): void {
  pose.pitch -= 25 * dip;
  pose.shift -= 0.03 * dip;
  pose.neck += 22 * dip;
  pose.head += 10 * dip;
  pose.pawFLX += 0.19 * dip;
  pose.pawFRX += 0.215 * dip;
  pose.pawFLM += 72 * dip;
  pose.pawFRM += 72 * dip;
  pose.tail -= 34 * dip;
}

/** Small steps in place while he turns or dances: the paws lift in diagonal pairs. */
function treads(pose: Channels, phase: number, amount: number): void {
  const a = Math.max(0, Math.sin(phase));
  const b = Math.max(0, -Math.sin(phase));
  for (const [leg, up] of [["FL", a], ["HR", a], ["FR", b], ["HL", b]] as const) {
    pose[`paw${leg}Z`] += 0.075 * amount * up;
    pose[`paw${leg}M`] -= (leg[0] === "F" ? 52 : 26) * amount * up;
    pose[`paw${leg}T`] -= 34 * amount * up;
  }
  pose.hip -= 0.03 * amount;
  pose.lift += 0.012 * amount * Math.abs(Math.sin(phase));
}

/**
 * The cumulative body yaw in degrees, applied by the bake to the whole dog (7.2, 8). The tail
 * chase turns steadily because its clip repeats a whole turn at a time; `greet_turn` turns a
 * full circle in its first 35%, and `invite_turn` in its first 30%. The drawn turn clips
 * (`turn_left`, `turn_right`) ease through a half turn: negative yaw turns screen-left, positive
 * screen-right, so a clip's end already faces the direction the core's new `facing` names.
 */
function spinAt(clip: string, spec: ClipSpec, t: number): number {
  const progress = clamp(t / spec.seconds, 0, 1);
  if (clip === "tail_chase") return -360 * progress;
  if (clip === "tail_chase_back") return 360 * progress;
  if (clip === "greet_turn") return 360 * smoothstep(0, 0.35, progress);
  if (clip === "invite_turn") return 360 * smoothstep(0, 0.3, progress);
  if (clip === "turn_left") return -180 * smoothstep(0, 1, progress);
  if (clip === "turn_right") return 180 * smoothstep(0, 1, progress);
  return 0;
}

/**
 * Keep a turning dog in the middle of his picture. He turns about a point nearer his hips, so half
 * way round his nose would leave the frame. The body and all four paws move together along him, and
 * nothing bends.
 *
 * A full turn (360) keeps shifting until it comes back round. A drawn half turn (`turn_left` /
 * `turn_right`) settles back to its place at both ends: its 180 degree end is where the next clip
 * takes over, so `span` closes the offset there instead of holding it.
 */
function centreTurn(pose: Channels, halfTurn = false): void {
  const limit = halfTurn ? 180 : 360;
  const turned = Math.abs(pose.spin) % limit;
  if (turned === 0) return;
  // 35 degrees is how far he stands turned from the camera before he starts.
  const across = Math.sin(((35 - pose.spin) * Math.PI) / 180);
  const span = Math.min(turned, limit - turned);
  const along = 0.11 * across * smoothstep(0, 70, span);
  pose.shift += along;
  for (const leg of ["FL", "FR", "HL", "HR"] as const) pose[`paw${leg}X`] += along;
}

/** The activity recipes of section 8, added on top of the starting pose. */
function applyClipRecipe(
  pose: Channels,
  clip: string,
  spec: ClipSpec,
  at: Moment,
  intensity: number,
): void {
  const { progress, on } = at;
  switch (clip) {
    case "stand_idle":
      shiftWeight(pose, at, 1);
      // One unhurried glance per loop rather than a constant sway of the head.
      pose.headYaw += 13 * envelope(at.beat, 0.46, 0.56, 0.72, 0.84);
      pose.head += 3 * envelope(at.beat, 0.16, 0.24, 0.32, 0.42);
      break;
    case "sit_idle":
      pose.roll += 0.7 * wave(at, 1);
      pose.headYaw -= 12 * envelope(at.beat, 0.3, 0.39, 0.56, 0.68);
      pose.headTilt += 6 * envelope(at.beat, 0.36, 0.44, 0.54, 0.66);
      break;
    case "lie_chin":
      // The resting lie: the sphinx with the chin down on the forelegs.
      layChin(pose, at.on);
      pose.eyes = Math.min(pose.eyes, 1 - 0.25 * at.on);
      break;
    case "walk":
      pose.neck -= 6;
      pose.head += 3;
      pose.tail += 4;
      break;
    case "trot":
      pose.neck += 4;
      pose.head += 2;
      pose.tail -= 8;
      pose.ears += 0.3;
      break;
    case "walk_sniff":
      reachDown(pose, 1, 0.92);
      pose.pawFLX -= 0.05;
      pose.pawFRX += 0.04;
      pose.headYaw += 11 * wave(at, 2);
      pose.head += 2 * wave(at, 5);
      break;
    case "gallop":
      // Zoomies: the run with the head up and the mouth open.
      pose.neck -= 14;
      pose.head += 10;
      pose.tail -= 4;
      pose.ears += 1;
      pose.jaw += 0.3;
      break;
    case "eat":
    case "drink": {
      reachDown(pose, on, 1);
      const chew = wave(at, cyclesFor(at, clip === "eat" ? 2.2 : 3.0)) * on;
      pose.head += (clip === "eat" ? 3.5 : 2) * chew;
      pose.neck += 1.5 * wave(at, 2, 1) * on;
      pose.jaw += Math.max(0, 0.2 + 0.18 * chew) * on;
      break;
    }
    case "sniff_ground":
      reachDown(pose, on, 1);
      pose.headYaw += (12 * wave(at, 1) + 4 * wave(at, 3)) * on;
      pose.shift += 0.012 * wave(at, 1, 0.8) * on;
      pose.head += 1.2 * wave(at, cyclesFor(at, 4)) * on;
      break;
    case "sniff_air":
      pose.neck += 13 * on;
      pose.head += 20 * on + 1.2 * wave(at, cyclesFor(at, 4)) * on;
      pose.headYaw += 9 * wave(at, 1) * on;
      pose.shift += 0.015 * on;
      pose.ears -= 0.5 * on;
      break;
    case "play_bow": {
      const dip = envelope(progress, 0, 0.13, 0.84, 1);
      bow(pose, dip);
      pose.pitch += 2.5 * Math.sin(TAU * 7 * progress) * dip;
      pose.lift += 0.012 * Math.abs(Math.sin(TAU * 3.5 * progress)) * dip;
      pose.headTilt += 11 * Math.sin(TAU * 1.5 * progress) * dip;
      pose.jaw += 0.3 * dip;
      pose.faceViewer += 0.6 * envelope(progress, 0, 0.2, 0.8, 1);
      break;
    }
    case "stretch": {
      const reach = envelope(progress, 0, 0.3, 0.72, 1);
      bow(pose, reach);
      pose.pawFLX += 0.03 * reach;
      pose.pawFRX += 0.02 * reach;
      pose.spinePitch += 9 * reach;
      pose.tail += 16 * reach;
      pose.eyes = Math.min(pose.eyes, 1 - 0.6 * reach);
      // The strain of a real stretch: a fine tremble at its height.
      pose.pitch += 0.35 * Math.sin(TAU * 11 * progress) * reach;
      break;
    }
    case "stretch_back": {
      // Forward over the forelegs, then one hind leg at a time trails out behind.
      const reach = envelope(progress, 0, 0.25, 0.75, 1);
      const left = envelope(progress, 0.12, 0.3, 0.44, 0.56);
      const right = envelope(progress, 0.48, 0.62, 0.76, 0.92);
      pose.shift += 0.09 * reach;
      pose.hip -= 0.07 * reach;
      pose.pitch += 4 * reach;
      pose.spinePitch += 7 * reach;
      pose.neck += 14 * reach;
      pose.head += 8 * reach;
      for (const [leg, out] of [["HL", left], ["HR", right]] as const) {
        pose[`paw${leg}X`] -= 0.2 * out;
        pose[`paw${leg}Z`] += 0.075 * out;
        pose[`paw${leg}M`] -= 48 * out;
        pose[`paw${leg}T`] -= 80 * out;
      }
      break;
    }
    case "yawn_stand":
    case "yawn_sit":
    case "yawn_lie": {
      const gape = envelope(progress, 0.08, 0.42, 0.62, 0.86);
      pose.jaw += gape;
      pose.neck += 9 * gape;
      pose.head += 14 * gape;
      pose.headTilt += 6 * envelope(progress, 0.4, 0.55, 0.62, 0.8);
      pose.ears += 0.8 * gape;
      pose.breath += 1.6 * envelope(progress, 0.05, 0.45, 0.55, 0.9);
      pose.eyes = Math.min(pose.eyes, 1 - 0.95 * gape);
      break;
    }
    case "scratch_l":
    case "scratch_r": {
      const left = clip === "scratch_l";
      const side = left ? 1 : -1;
      const angle = TAU * progress;
      const stroke = Math.sin(angle);
      const follow = Math.sin(angle + 0.85);
      // The supporting side braces while the other leg lifts and scratches: the torso leans
      // away from the working leg and rocks with each stroke; the head tilts toward it.
      pose.roll += side * (7 + 1.6 * stroke);
      pose.spineYaw += side * (-9 + 1.8 * follow);
      pose.neck += -10 + 1.8 * follow;
      pose.headTilt += side * 24;
      pose.headYaw += side * 14;
      pose.head += 2 * Math.sin(angle + 1.1);
      pose.eyes = Math.min(pose.eyes, 0.5);
      pose.jaw += 0.12;
      const leg = left ? "HL" : "HR";
      pose[`plant${leg}`] = 0;
      const upper = left ? "hindL" : "hindR";
      pose[upper] = 92 + 8 * stroke;
      pose[`${upper}Lower`] = -58 + 14 * Math.sin(angle + 0.75);
      pose[`${upper}Foot`] = 66 - 20 * Math.sin(angle + 1.45);
      pose[`${upper}Paw`] = 14 * Math.sin(angle + 0.25);
      break;
    }
    case "groom_paw":
      pose.spinePitch -= 7 * on;
      pose.neck -= 50 * on;
      pose.neckDown += 0.12 * on;
      pose.head += (8 - 5 * wave(at, cyclesFor(at, 1.6))) * on;
      pose.headYaw += (9 + 5 * wave(at, cyclesFor(at, 0.8))) * on;
      pose.jaw += (0.12 + 0.1 * wave(at, cyclesFor(at, 1.6), 0.8)) * on;
      pose.eyes = Math.min(pose.eyes, 1 - 0.55 * on);
      break;
    case "groom_flank":
      pose.spineYaw += 34 * on;
      pose.neck -= 20 * on;
      pose.head -= (8 + 4 * wave(at, cyclesFor(at, 1.8))) * on;
      pose.headYaw += (66 + 5 * wave(at, cyclesFor(at, 0.9))) * on;
      pose.jaw += (0.12 + 0.1 * wave(at, cyclesFor(at, 1.8), 0.8)) * on;
      pose.eyes = Math.min(pose.eyes, 1 - 0.6 * on);
      break;
    case "shake": {
      // The shake travels: it starts at the head, runs through the body and ends in the tail.
      const strength = lerp(0.7, 1, clamp(intensity, 0, 1));
      const angle = TAU * 9 * progress;
      const front = envelope(progress, 0.03, 0.2, 0.6, 0.82) * strength;
      const middle = envelope(progress, 0.12, 0.3, 0.7, 0.9) * strength;
      const back = envelope(progress, 0.22, 0.42, 0.8, 0.98) * strength;
      pose.headTilt += 30 * Math.sin(angle) * front;
      pose.roll += 9 * Math.sin(angle - 0.9) * middle;
      pose.spineYaw += 5 * Math.sin(angle - 0.5) * middle;
      pose.tailYaw += 34 * Math.sin(angle - 1.8) * back;
      pose.tailTipYaw += 40 * Math.sin(angle - 2.6) * back;
      pose.earLift += 5 * front * (0.6 + 0.4 * Math.sin(2 * angle));
      pose.hip -= 0.07 * middle;
      pose.pawFLX += 0.05 * middle;
      pose.pawHLX -= 0.04 * middle;
      pose.neck -= 12 * front;
      pose.eyes = Math.min(pose.eyes, 1 - 0.9 * front);
      break;
    }
    case "roll": {
      // Down onto his side, over onto his back, a happy wriggle with the wrists folded and the
      // haunches fallen open, and back the same way.
      const over = envelope(progress, 0.24, 0.42, 0.64, 0.8);
      const wriggle = over * (0.6 + 0.4 * clamp(intensity, 0, 1));
      const swing = (phase: number) => Math.sin(TAU * 6 * progress + phase) * wriggle;
      pose.roll += 92 * over + 11 * swing(0);
      pose.spineYaw += 13 * swing(0.9);
      pose.spinePitch += 8 * over;
      pose.neck += 14 * over;
      pose.head += 10 * over;
      pose.headYaw += 15 * swing(1.7);
      pose.jaw += 0.4 * over;
      pose.splay = lerp(pose.splay, 19, over);
      pose.limp *= 1 - over;
      pose.headRest = lerp(pose.headRest, 1, over);
      pose.headLevel *= 1 - over;
      pose.spineRoll *= 1 - over;
      const to = (from: number | undefined, value: number) => lerp(from ?? 0, value, over);
      pose.frontL = to(pose.frontL, 26) + 9 * swing(0);
      pose.frontR = to(pose.frontR, 20) + 9 * swing(1.2);
      pose.frontLLower = to(pose.frontLLower, 58) + 12 * swing(0.6);
      pose.frontRLower = to(pose.frontRLower, 66) + 12 * swing(1.8);
      pose.frontLPaw = to(pose.frontLPaw, -104);
      pose.frontRPaw = to(pose.frontRPaw, -96);
      pose.hindL = to(pose.hindL, 46) + 12 * swing(2.2);
      pose.hindR = to(pose.hindR, 38) + 12 * swing(3.4);
      pose.hindLLower = to(pose.hindLLower, -78) + 12 * swing(2.8);
      pose.hindRLower = to(pose.hindRLower, -70) + 12 * swing(4);
      pose.hindLFoot = to(pose.hindLFoot, 52);
      pose.hindRFoot = to(pose.hindRFoot, 46);
      pose.tail += 20 * over;
      pose.eyes = Math.min(pose.eyes, 1 - 0.4 * over);
      break;
    }
    case "turn_left":
    case "turn_right": {
      // The head and shoulders lead the half turn, the body leans into it, and the paws step in
      // diagonal pairs; the `spin` channel does the whole-body rotation. Everything eases out to
      // the resting stand at both ends.
      const side = clip === "turn_left" ? -1 : 1;
      const live = Math.sin(Math.PI * progress);
      pose.headYaw += side * 16 * live;
      pose.neck += side * 5 * live;
      pose.spineYaw += side * 10 * live;
      pose.roll += side * 3 * live;
      treads(pose, TAU * 4 * progress, 0.9 * live);
      break;
    }
    case "tail_chase":
    case "tail_chase_back": {
      // He bends toward the tail he is after; the side matches the way he turns.
      const side = clip === "tail_chase_back" ? 1 : -1;
      pose.spineYaw += side * (30 + 4 * wave(at, 3));
      pose.headYaw += side * (44 + 6 * wave(at, 3, 1));
      pose.neck -= 12;
      pose.tailYaw -= side * 40;
      pose.tailTipYaw -= side * 24 * wave(at, 3);
      pose.jaw += 0.25;
      treads(pose, TAU * 4 * at.beat, 1);
      break;
    }
    case "greet":
    case "greet_turn": {
      const live = envelope(progress, 0, 0.1, 0.88, 1);
      const turning = clip === "greet_turn" ? 1 - smoothstep(0.35, 0.42, progress) : 0;
      const dip = clip === "greet_turn" ? envelope(progress, 0.52, 0.64, 0.84, 0.98) : 0;
      const dance = live * (1 - dip);
      const hop = Math.sin(TAU * 6 * progress);
      pose.faceViewer += 0.8 * live;
      pose.ears += 0.8 * live;
      pose.jaw += 0.3 * live;
      pose.neck += 8 * dance;
      // The whole back end wags, as a glad dog's does.
      pose.spineYaw += 9 * hop * dance;
      pose.roll += 2.5 * Math.sin(TAU * 6 * progress + 0.7) * dance;
      treads(pose, TAU * (turning > 0 ? 5 : 3.5) * progress * (spec.seconds / 3), dance);
      if (dip > 0) bow(pose, dip);
      break;
    }
    case "invite":
    case "invite_bow":
    case "invite_turn": {
      const live = clip === "invite" ? on : envelope(progress, 0, 0.1, 0.88, 1);
      const dip = clip === "invite_bow" ? envelope(progress, 0.1, 0.32, 0.68, 0.92) : 0;
      pose.faceViewer += 0.9 * live;
      pose.ears -= 0.6 * live;
      pose.jaw += 0.25 * live;
      pose.neck += 8 * live * (1 - dip);
      pose.headTilt += 12 * (clip === "invite" ? wave(at, 1) : Math.sin(TAU * progress)) * live;
      const phase = clip === "invite" ? TAU * 4 * at.beat : TAU * 4 * progress;
      treads(pose, phase, 0.8 * live * (1 - dip));
      if (dip > 0) bow(pose, dip);
      break;
    }
    case "seek_attention":
    case "seek_paw": {
      pose.faceViewer += on;
      pose.ears -= 0.5 * on;
      pose.neck += 6 * on;
      // The head tilt goes one way, waits, then the other.
      const one = envelope(at.beat, 0.02, 0.1, 0.42, 0.52);
      const other = envelope(at.beat, 0.52, 0.6, 0.9, 0.99);
      pose.headTilt += (17 * one - 15 * other) * on;
      if (clip === "seek_paw") {
        const up = on * (0.72 + 0.28 * envelope(at.beat, 0.1, 0.24, 0.34, 0.5));
        pose.pawFLX += 0.16 * up;
        pose.pawFLZ += 0.2 * up;
        pose.pawFLM -= 26 * up;
        pose.pawFLT -= 42 * up;
        pose.roll -= 3 * up;
        pose.pawFRX += 0.03 * up;
      }
      break;
    }
    default:
      break;
  }
}

/** A calm/curious arousal and pleasure for each clip, driving the tail and ear layers (6.3, 6.4). */
function motionProfile(clip: string): {
  arousal: number;
  pleased: number;
  wag: number;
  attention: number;
} {
  switch (clip) {
    case "gallop":
      return { arousal: 0.9, pleased: 0.6, wag: 0.3, attention: 0 };
    case "trot":
      return { arousal: 0.45, pleased: 0.5, wag: 0.2, attention: 0 };
    case "walk":
      return { arousal: 0.3, pleased: 0.4, wag: 0.1, attention: 0 };
    case "walk_sniff":
      return { arousal: 0.4, pleased: 0.4, wag: 0.1, attention: 0 };
    case "greet":
    case "greet_turn":
    case "invite":
    case "invite_bow":
    case "invite_turn":
    case "seek_attention":
    case "seek_paw":
    case "play_bow":
    case "tail_chase":
    case "tail_chase_back":
      return { arousal: 0.75, pleased: 0.85, wag: 1, attention: 1 };
    case "turn_left":
    case "turn_right":
      return { arousal: 0.35, pleased: 0.5, wag: 0.4, attention: 0.8 };
    case "roll":
      return { arousal: 0.6, pleased: 0.8, wag: 0.4, attention: 0 };
    case "eat":
    case "drink":
      return { arousal: 0.3, pleased: 0.6, wag: 0.2, attention: 0 };
    case "sniff_ground":
    case "sniff_air":
      return { arousal: 0.5, pleased: 0.4, wag: 0.1, attention: 0 };
    case "scratch_l":
    case "scratch_r":
    case "groom_paw":
    case "groom_flank":
      return { arousal: 0.2, pleased: 0.4, wag: 0.1, attention: 0 };
    case "shake":
      return { arousal: 0.6, pleased: 0.3, wag: 0.4, attention: 0 };
    case "stretch":
    case "stretch_back":
    case "yawn_stand":
    case "yawn_sit":
    case "yawn_lie":
      return { arousal: 0.2, pleased: 0.3, wag: 0.05, attention: 0 };
    case "sleep_side":
    case "sleep_curl":
    case "sleep_chin":
      return { arousal: 0, pleased: 0, wag: 0, attention: 0 };
    default:
      // The looks and the drawn transitions are calm and attentive.
      return { arousal: 0.28, pleased: 0.35, wag: 0.05, attention: 0.5 };
  }
}

/** How closed the lids are at `t`, 0..1: a blink shuts in 0.06 s and opens in 0.12 s (6.2). The
 * schedule repeats with the clip, and never straddles its seam. */
function blinkAt(t: number, spec: ClipSpec, seed: number): number {
  const next = mulberry32(seed);
  let when = 0.5 + 0.5 * (1 - next());
  let closed = 0;
  while (when < spec.seconds - 0.25) {
    if (!acrossSeam(spec, when, 0.25)) closed = Math.max(closed, envelope(t, when, when + 0.06, when + 0.09, when + 0.2));
    when += 2 + next() * 4;
  }
  return closed;
}

/** Whether something lasting `length` seconds from `when` would be cut by the hold's seam, where
 * the playback jumps back to its beginning. */
function acrossSeam(spec: ClipSpec, when: number, length: number): boolean {
  return (spec.hold ?? []).some((seam) => when < seam && when + length > seam);
}

/** The ear flick: a quick lift that falls back, once or twice in a long clip (6.4). */
function earFlick(t: number, spec: ClipSpec, seed: number): number {
  const next = mulberry32((seed ^ 0x2f6e2b1) >>> 0);
  let when = 1.5 + next() * 3;
  let value = 0;
  while (when < spec.seconds - 0.6) {
    if (!acrossSeam(spec, when, 0.45)) value = Math.max(value, envelope(t, when, when + 0.05, when + 0.08, when + 0.4));
    when += 4 + next() * 6;
  }
  return value;
}

function applyQuickLayers(pose: Channels, clip: string, spec: ClipSpec, at: Moment, seed: number): void {
  // `sleep_side_to_lie` is a waking transition, so the sleep test is the exact clip set, not a
  // name prefix.
  const asleep = clip === "sleep_side" || clip === "sleep_curl" || clip === "sleep_chin";
  const transition = TRANSITION_NAME.test(clip);
  const gait = gaitOf(spec);
  const { arousal, pleased, wag, attention } = motionProfile(clip);

  if (asleep) {
    breathe(pose, at, 0.2, 1.25);
    // A dream twitch now and then: the paws paddle a little and stop.
    const dream = envelope(at.beat, 0.62, 0.66, 0.7, 0.78);
    pose.frontL += 4 * Math.sin(TAU * 26 * at.beat) * dream;
    pose.hindR += 4 * Math.sin(TAU * 26 * at.beat + 1.7) * dream;
    pose.ears = clamp(pose.ears + 0.4, -1, 1);
    return;
  }

  pose.eyes = Math.min(pose.eyes, 1 - 0.95 * blinkAt(at.t, spec, seed));
  const panting = arousal > 0.62 || gait > 1.5;
  // A transition starts and ends exactly on its postures, so no free-running wave rides on it.
  if (!transition) {
    if (panting) {
      const beat = wave(at, cyclesFor(at, 2.6));
      pose.jaw += (0.3 + 0.06 * beat) * at.on;
      pose.breath += 0.5 * beat * at.on;
    } else {
      breathe(pose, at, 0.28, gait > 0 ? 0.6 : 1);
    }
    const excitement = arousal * pleased;
    const amplitude = 3 + 40 * excitement + 7 * Math.min(gait, 1) + 24 * wag + 6 * attention * pleased;
    // A trotting tail keeps the stride's time; a glad one keeps its own.
    const cycles = gait > 0 ? 2 : cyclesFor(at, wag > 0.5 ? 2.4 : 0.35 + 2.4 * excitement);
    const live = spec.loop ? 1 : envelope(at.progress, 0, 0.08, 0.92, 1);
    pose.tailYaw += amplitude * live * wave(at, cycles);
    // The tip follows late and swings wider: a tail bends, it does not hinge.
    pose.tailTipYaw += 1.15 * amplitude * live * wave(at, cycles, -1.15);
    pose.tail -= 26 * excitement * (spec.hold ? at.on : live);
    pose.earLift += 1.1 * earFlick(at.t, spec, seed);
  }

  // The effective ear set (6.4): attention pricks them, high arousal pricks them a little.
  const prick = 0.5 * attention * (1 - pleased) + 0.3 * clamp(arousal - 0.5, 0, 0.5);
  pose.ears = clamp(pose.ears - prick * (transition ? 0 : at.on), -1, 1);
  pose.eyes = clamp(pose.eyes, 0, 1);
  pose.jaw = clamp(pose.jaw, 0, 1);
  pose.faceViewer = clamp(pose.faceViewer, 0, 1);
}

function poseWith(base: Channels, overrides: Partial<Channels>): Channels {
  return { ...base, ...overrides };
}

/** Halfway to a sit: the rump goes back and down over bending hocks, the forelegs stay put. */
const CROUCH = poseWith(STAND, {
  hip: 0.74,
  shift: -0.045,
  pitch: 13,
  hindL: 10,
  hindR: 14,
  hindLLower: -45,
  hindRLower: -50,
  hindLFoot: 75,
  hindRFoot: 85,
  neck: -1,
  head: -10,
  tail: 12,
  pawFLX: -0.02,
  pawHLX: 0.05,
  pawHRX: 0.07,
  pawHLM: -36,
  pawHRM: -40,
});

/** Rising: the weight goes forward over the forelegs first, then the hocks open. */
const PUSH_UP = poseWith(CROUCH, { shift: 0.05, pitch: 7, hip: 0.72, neck: -16, head: -2 });

/** From the sit toward the ground: the forelegs walk out and the chest comes down over them. */
const LOWER_FRONT = poseWith(SPHINX, {
  hip: 0.44,
  pitch: 15,
  neck: -8,
  head: -8,
  pawFLX: 0.1,
  pawFLZ: 0,
  pawFLM: 40,
  pawFRX: 0.13,
  pawFRZ: 0,
  pawFRM: 44,
  tail: 16,
});

/** Between the sphinx and the side: he leans onto one hip and the legs loosen. */
const SIDE_PREP = poseWith(SPHINX, {
  roll: 28,
  spin: -18,
  spineYaw: -8,
  limp: 0.35,
  headLevel: 0.8,
  spineRoll: -8,
  neck: -4,
  head: 0,
  frontL: 58,
  frontR: 34,
  frontLLower: 0,
  frontRLower: 30,
  frontLPaw: -40,
  frontRPaw: -34,
  hindL: 62,
  hindR: 40,
  hindLLower: -88,
  hindRLower: -88,
  hindLFoot: 86,
  hindRFoot: 72,
  plantFL: 0.35,
  plantFR: 0.35,
  plantHL: 0.3,
  plantHR: 0.3,
});

interface KeyPose {
  at: number;
  pose: Channels;
}

/** Staged key poses for the drawn transitions, and `land`: the moment the weight meets the
 * ground, from which the flesh, the head and the ears settle. */
const TRANSITIONS: Record<string, { keys: KeyPose[]; land: number }> = {
  stand_to_sit: { land: 0.6, keys: [
    { at: 0, pose: STAND }, { at: 0.34, pose: CROUCH }, { at: 0.62, pose: SIT }, { at: 1, pose: SIT },
  ] },
  sit_to_stand: { land: 0.72, keys: [
    { at: 0, pose: SIT }, { at: 0.42, pose: PUSH_UP }, { at: 0.8, pose: STAND }, { at: 1, pose: STAND },
  ] },
  stand_to_lie: { land: 0.76, keys: [
    { at: 0, pose: STAND }, { at: 0.2, pose: CROUCH }, { at: 0.4, pose: SIT },
    { at: 0.6, pose: LOWER_FRONT }, { at: 0.78, pose: SPHINX }, { at: 1, pose: SPHINX },
  ] },
  lie_to_stand: { land: 0.84, keys: [
    { at: 0, pose: SPHINX }, { at: 0.26, pose: LOWER_FRONT }, { at: 0.46, pose: SIT },
    { at: 0.66, pose: PUSH_UP }, { at: 0.87, pose: STAND }, { at: 1, pose: STAND },
  ] },
  sit_to_lie: { land: 0.68, keys: [
    { at: 0, pose: SIT }, { at: 0.38, pose: LOWER_FRONT }, { at: 0.7, pose: SPHINX }, { at: 1, pose: SPHINX },
  ] },
  lie_to_sit: { land: 0.74, keys: [
    { at: 0, pose: SPHINX }, { at: 0.42, pose: LOWER_FRONT }, { at: 0.8, pose: SIT }, { at: 1, pose: SIT },
  ] },
  lie_to_sleep_side: { land: 0.7, keys: [
    { at: 0, pose: SPHINX }, { at: 0.38, pose: SIDE_PREP }, { at: 0.72, pose: SIDE }, { at: 1, pose: SIDE },
  ] },
  sleep_side_to_lie: { land: 0.7, keys: [
    { at: 0, pose: SIDE }, { at: 0.42, pose: SIDE_PREP }, { at: 0.76, pose: SPHINX }, { at: 1, pose: SPHINX },
  ] },
};

/** How late each part follows the body: the head is heavy and the tail is last. */
function lagOf(channel: string): number {
  if (channel.startsWith("tail")) return 0.1;
  if (channel === "neck" || channel.startsWith("head")) return 0.05;
  return 0;
}

function transitionPose(clip: string, seconds: number, progress: number): Channels {
  const { keys, land } = TRANSITIONS[clip]!;
  const names = new Set(keys.flatMap((key) => Object.keys(key.pose))) as Set<keyof Channels>;
  const pose = {} as Channels;
  for (const name of names) {
    const points = keys.map((key): [number, number] => [key.at, key.pose[name] ?? 0]);
    // The lag closes at both ends, so a clip still starts and ends exactly on its postures.
    pose[name] = spline(points, progress - lagOf(name) * 4 * progress * (1 - progress));
  }
  // A paw that changes place is lifted there, never dragged.
  for (const leg of ["FL", "FR", "HL", "HR"] as const) {
    const points = keys.map((key): [number, number] => [key.at, key.pose[`paw${leg}X`]]);
    const pace = Math.abs(spline(points, progress + 0.01) - spline(points, progress - 0.01)) / 0.02;
    pose[`paw${leg}Z`] += Math.min(0.035, 0.07 * pace) * pose[`plant${leg}`];
  }
  // Landing: the body gives and comes back, softer each time.
  const since = (progress - land) * seconds;
  if (since > 0) {
    const fade = Math.exp(-5.5 * since) * (1 - smoothstep(0.85, 1, progress));
    const ring = Math.sin(15 * since) * fade;
    pose.sag += 0.9 * ring;
    pose.neck -= 5 * ring;
    pose.head -= 3 * Math.sin(15 * since - 0.8) * fade * smoothstep(0, 0.06, since);
    if (pose.weight < 0.5) pose.hip -= 0.022 * ring;
  }
  return pose;
}

function between(from: Channels, to: Channels, part: number): Channels {
  const pose = { ...to };
  for (const name of Object.keys(to) as (keyof Channels)[]) {
    pose[name] = lerp(from[name] ?? 0, to[name] ?? 0, part);
  }
  return pose;
}

/** From the lie onto the side until `down`, on it until `up`, and back to the lie by `end`. */
function onSide(t: number, down: number, up: number, end: number): Channels {
  if (t < down) return transitionPose("lie_to_sleep_side", down, t / down);
  if (t > up) return transitionPose("sleep_side_to_lie", end - up, (t - up) / (end - up));
  return { ...SIDE };
}

/**
 * The pose of `clip` at elapsed time `t` seconds. `base` is the starting posture (the recorder
 * passes `posturePose` of the clip's posture); a drawn transition ignores it and moves between
 * its two postures, and a look clip starts from its resting posture. `growth` gives a puppy his
 * loose, bouncing way of going. Pure and deterministic: the same arguments always produce the
 * same pose.
 */
export function applyActivity(
  base: Channels,
  clip: string,
  phase: number,
  intensity: number,
  seed: number,
  growth = 1,
): Channels {
  const spec = CLIPS[clip];
  if (!spec) throw new Error(`unknown clip "${clip}": not in the catalog`);
  const at = momentOf(spec, phase);
  const look = LOOK_NAME.exec(clip);

  let pose: Channels;
  if (TRANSITION_NAME.test(clip)) {
    pose = transitionPose(clip, spec.seconds, at.progress);
  } else if (look) {
    pose = posturePose(spec.posture);
  } else if (clip === "lie_side" && spec.hold) {
    pose = onSide(phase, spec.hold[0], spec.hold[1], spec.seconds);
  } else if (clip === "roll") {
    pose = onSide(phase, 0.26 * spec.seconds, 0.78 * spec.seconds, spec.seconds);
  } else if ((clip === "sleep_curl" || clip === "sleep_chin") && at.on < 1) {
    // He goes down to sleep from the lie and comes back to it.
    pose = between(SPHINX, base, at.on);
  } else {
    pose = { ...base };
  }

  applyClipRecipe(pose, clip, spec, at, intensity);
  applyGait(pose, spec, phase, growth);
  // The body turn is root motion, not a joint channel; the bake applies it to the whole dog.
  pose.spin += spinAt(clip, spec, phase);
  if (spec.posture === "stand") centreTurn(pose, clip === "turn_left" || clip === "turn_right");

  if (look) {
    const gaze = look[1] as Gaze;
    const offset = LOOKS[gaze];
    // The eyes and ears are there first; the head follows, passes the mark a little and settles.
    const settle = at.t > 0 ? 1 + 0.1 * Math.exp(-7 * at.t) * Math.sin(9 * at.t) : 1;
    pose.headYaw += offset.yaw * at.on * settle;
    pose.head += offset.pitch * 0.62 * at.on * settle;
    pose.neck += offset.pitch * 0.38 * at.on;
    pose.spineYaw += offset.yaw * 0.1 * at.on;
    // The down look is the small ear-drop after a failed action (D-070): ears ease back a
    // little instead of staying pricked like the attentive front/side looks.
    if (gaze === "down") pose.ears += 0.45 * at.on;
  }

  applyQuickLayers(pose, clip, spec, at, seed);
  return pose;
}
