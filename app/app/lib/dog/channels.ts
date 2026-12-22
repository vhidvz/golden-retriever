// The pose channels and the bake-side motion math. The authority is
// `docs/golden-retriever/dog-motion.md` sections 2-8: this module copies the channels, their
// neutral values, the posture dictionaries, the gait/gaze/tail/blink rules and the activity
// recipes into deterministic functions. Plain TypeScript with relative imports only: the Node
// recorder (`tools/dog/record.ts`) imports it, and the runtime never does. Poses are in
// standing heights and degrees; the Blender bake maps each channel to a joint.

import { CLIPS, type ClipSpec } from "./catalog";
import type { Gaze, Posture } from "./types";

/** The 30 pose channels (dog-motion.md section 2): the 20 whole-body channels and the ten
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
  /** Body roll about the forward axis; -80 lies on the side. */
  roll: number;
  /** Chest yaw relative to the hips; positive toward the viewer. */
  spineYaw: number;
  /** Chest pitch relative to the hips. */
  spinePitch: number;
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
});

const TAU = Math.PI * 2;
/** The walk's pace in standing heights per second; the gait unit (4.1). */
const WALK_SPEED = 0.55;
const WALK_STRIDE = 0.75;

function clamp(value: number, lo: number, hi: number): number {
  return value < lo ? lo : value > hi ? hi : value;
}

function lerp(a: number, b: number, t: number): number {
  return a + (b - a) * t;
}

function smoothstep(edge0: number, edge1: number, x: number): number {
  const t = clamp((x - edge0) / (edge1 - edge0), 0, 1);
  return t * t * (3 - 2 * t);
}

/** A deterministic PRNG: integer-only so a recording is stable across runs (and platforms). */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** FNV-1a: a stable per-clip seed, so each clip's idle noise is its own but never changes. */
export function seedForClip(name: string): number {
  let hash = 2166136261;
  for (let i = 0; i < name.length; i += 1) {
    hash ^= name.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

const STAND: Channels = { ...NEUTRAL };

const SIT: Channels = {
  ...NEUTRAL,
  hip: 0.45,
  pitch: 21.0,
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
  neck: -8.0,
  head: -20.0,
  tail: 10.0,
};

/** The sphinx (the lie dictionary), section 3. */
const SPHINX: Channels = {
  ...NEUTRAL,
  hip: 0.28,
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
  neck: 6.0,
  head: -4.0,
  tail: 15.0,
};

/** Lying on the side, section 3: the lower legs are more bent than the upper ones. */
const SIDE: Channels = {
  ...NEUTRAL,
  hip: 0.27,
  roll: -80.0,
  frontL: 55.0,
  frontR: 38.0,
  frontLLower: -70.0,
  frontRLower: -70.0,
  frontLPaw: 30.0,
  frontRPaw: 30.0,
  hindL: 50.0,
  hindR: 32.0,
  hindLLower: -90.0,
  hindRLower: -90.0,
  hindLFoot: 115.0,
  hindRFoot: 115.0,
  hindLPaw: -25.0,
  hindRPaw: -25.0,
  neck: 4.0,
  head: 12.0,
  tail: 5.0,
};

// The sleep dictionaries add to the sphinx; sleep closes the eyes in every variant (section 3).
const SLEEP_CURL: Channels = {
  ...SPHINX,
  spineYaw: 20.0,
  headYaw: 45.0,
  neck: SPHINX.neck - 34.0,
  head: SPHINX.head - 10.0,
  tailYaw: 70.0,
  eyes: 0,
};

const SLEEP_CHIN: Channels = {
  ...SPHINX,
  neck: SPHINX.neck - 30.0,
  head: SPHINX.head - 12.0,
  eyes: 0,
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

/** The stepping cue's rate in rad/s for the activities that cycle their legs in place (section 2
 * cue table, section 8). Locomotion clips get their phase from ground speed instead. */
const STEP_RATE: Record<string, number> = {
  tail_chase: 16,
  tail_chase_back: 16,
  greet: 8.25,
  greet_turn: 8.25,
  invite: 6,
  invite_bow: 6,
  invite_turn: 6,
};

function gaitFor(spec: ClipSpec): number {
  if (spec.ground_speed === null) return 0;
  return clamp(spec.ground_speed / WALK_SPEED, 0, 3.6);
}

/** The stride phase in radians, the swing, and the body beat (sections 4.1-4.3). */
function stride(spec: ClipSpec, clip: string, t: number) {
  const gait = gaitFor(spec);
  const stepRate = STEP_RATE[clip] ?? 0;
  const stepping = clamp(gait + (stepRate > 0 ? 1 : 0), 0, 1);
  const galloping = smoothstep(2.4, 3.0, gait);
  const strideLength = WALK_STRIDE * (1 + 1.2 * galloping);
  const travelled = (spec.ground_speed ?? 0) * t;
  const phase = (travelled * TAU) / strideLength + stepRate * t;
  const swing = lerp(26, 44, clamp((gait - 1) / 2, 0, 1)) * stepping;
  const beat: [number, number, number, number] = [
    0,
    lerp(Math.PI, 0.4, galloping),
    Math.PI,
    lerp(0, Math.PI + 0.4, galloping),
  ];
  return { gait, stepping, galloping, phase, swing, beat };
}

function legSwing(phase: number, offset: number): number {
  return Math.sin(phase + offset);
}

/** Positive part of a swing: the leg is lifting or reaching forward, so its joints flex. */
function liftPart(value: number): number {
  return Math.max(0, value);
}

function applyGait(pose: Channels, spec: ClipSpec, clip: string, t: number): void {
  const { gait, stepping, galloping, phase, swing, beat } = stride(spec, clip, t);
  if (stepping === 0) return;
  const lift = clamp(gait, 0.4, 1.8);
  const frontL = legSwing(phase, beat[0]);
  const frontR = legSwing(phase, beat[1]);
  const hindL = legSwing(phase, beat[2]);
  const hindR = legSwing(phase, beat[3]);
  pose.frontL += swing * frontL;
  pose.frontR += swing * frontR;
  pose.hindL += swing * hindL;
  pose.hindR += swing * hindR;

  // Articulate the lower chains with the same cycle: the elbow, knee, hock and paw flex while
  // a leg is lifted through its swing and extend again as it reaches for the ground. The
  // phases lead the hip slightly, so the leg folds before it swings forward instead of moving
  // as one straight stick.
  pose.frontLLower = (pose.frontLLower ?? 0) - 16 * lift * liftPart(legSwing(phase, beat[0] - 0.45));
  pose.frontRLower = (pose.frontRLower ?? 0) - 16 * lift * liftPart(legSwing(phase, beat[1] - 0.45));
  pose.frontLPaw = (pose.frontLPaw ?? 0) + 10 * lift * liftPart(legSwing(phase, beat[0] - 0.9));
  pose.frontRPaw = (pose.frontRPaw ?? 0) + 10 * lift * liftPart(legSwing(phase, beat[1] - 0.9));
  pose.hindLLower = (pose.hindLLower ?? 0) - 24 * lift * liftPart(legSwing(phase, beat[2] - 0.5));
  pose.hindRLower = (pose.hindRLower ?? 0) - 24 * lift * liftPart(legSwing(phase, beat[3] - 0.5));
  pose.hindLFoot = (pose.hindLFoot ?? 0) + 28 * lift * liftPart(legSwing(phase, beat[2] - 0.95));
  pose.hindRFoot = (pose.hindRFoot ?? 0) + 28 * lift * liftPart(legSwing(phase, beat[3] - 0.95));
  pose.hindLPaw = (pose.hindLPaw ?? 0) + 10 * lift * liftPart(legSwing(phase, beat[2] - 1.3));
  pose.hindRPaw = (pose.hindRPaw ?? 0) + 10 * lift * liftPart(legSwing(phase, beat[3] - 1.3));

  // Weight transfer: the body rises a little at each push, sways over the supporting side and
  // the spine/neck counter it so the head stays level. The gallop adds one longer nose nod.
  const bounce = 0.5 - 0.5 * Math.cos(2 * phase);
  pose.lift += (0.010 + 0.025 * clamp(gait - 1, 0, 1)) * stepping * bounce;
  pose.pitch += 5 * galloping * Math.sin(phase) + 1.2 * Math.min(gait, 1) * Math.sin(2 * phase + 0.4);
  pose.roll += 1.8 * Math.min(gait, 1.5) * Math.sin(phase + 0.3);
  pose.spineYaw += 2.6 * Math.min(gait, 1.2) * Math.sin(phase + 0.2);
  pose.neck += 2.8 * Math.min(gait, 1) * Math.sin(2 * phase + 0.7);
  pose.head += -1.8 * Math.min(gait, 1) * Math.sin(2 * phase + 0.4);
}

/**
 * The cumulative body yaw in degrees, applied by the bake to the rig root's Y axis (7.2, 8).
 * The tail chase integrates the documented spin-rate shape (`0.4 + 0.6 * sin(pi * progress)`)
 * and normalizes it to one whole turn over the clip; `greet_turn` turns a full circle in its
 * first 35%, and `invite_turn` in its first 30%. The other clips do not turn.
 */
function spinAt(clip: string, spec: ClipSpec, t: number): number {
  const progress = clamp(t / spec.seconds, 0, 1);
  if (clip === "tail_chase" || clip === "tail_chase_back") {
    const total = 0.4 + 1.2 / Math.PI;
    const integral = 0.4 * progress + (0.6 * (1 - Math.cos(Math.PI * progress))) / Math.PI;
    // The document's chase spins one way; the `_back` variant turns the other.
    const sign = clip === "tail_chase" ? -1 : 1;
    return sign * 360 * (integral / total);
  }
  if (clip === "greet_turn") return 360 * smoothstep(0, 0.35, progress);
  if (clip === "invite_turn") return 360 * smoothstep(0, 0.3, progress);
  return 0;
}

/** The activity recipes of section 8, added on top of the starting pose. */
function applyClipRecipe(
  pose: Channels,
  clip: string,
  spec: ClipSpec,
  t: number,
  intensity: number,
): void {
  const progress = clamp(t / spec.seconds, 0, 1);
  switch (clip) {
    case "stand_idle":
      pose.roll += 1.5 * Math.sin(0.7 * t);
      pose.headYaw += 4 * Math.sin(0.31 * t + 1.2);
      break;
    case "sit_idle":
      pose.roll += 1.0 * Math.sin(0.6 * t);
      break;
    case "lie_chin":
      // The resting lie: the sphinx with the chin down.
      pose.neck -= 30;
      pose.head -= 12;
      break;
    case "lie_side":
      pose.roll += 0.5 * Math.sin(0.5 * t);
      break;
    case "sleep_side":
    case "sleep_curl":
    case "sleep_chin":
      // The sleep dictionary carries the pose; a slow roll is the breathing the channels can show.
      pose.roll += 0.4 * Math.sin(0.35 * t);
      break;
    case "walk":
      pose.neck += -6;
      pose.head += 4;
      pose.tail += 8;
      break;
    case "trot":
      pose.neck += 4;
      pose.head += 2;
      pose.tail += -8;
      pose.ears += 0.3;
      break;
    case "walk_sniff":
      pose.neck += -50;
      pose.head += -25;
      pose.tail += 20;
      pose.headYaw += 8 * Math.sin(1.9 * t);
      break;
    case "gallop":
      // Zoomies: the run with the head up and the mouth open.
      pose.neck += -14;
      pose.head += 10;
      pose.tail += -4;
      pose.ears += 1;
      pose.jaw += 0.3;
      break;
    case "eat":
    case "drink": {
      pose.neck += -52;
      pose.head += -26;
      pose.tail += 20;
      const rate = clip === "eat" ? 14 : 20;
      pose.head += 5 * Math.sin(rate * t);
      pose.jaw += Math.max(0, 0.18 + 0.16 * Math.sin(rate * t));
      break;
    }
    case "sniff_ground":
      pose.neck += -55;
      pose.head += -28;
      pose.tail += 15;
      pose.headYaw += 10 * Math.sin(1.3 * t) + 4 * Math.sin(3.1 * t);
      break;
    case "sniff_air":
      pose.neck += 15;
      pose.head += 24;
      pose.ears += -0.5;
      pose.head += 1.5 * Math.sin(19 * t);
      break;
    case "play_bow":
      pose.pitch += -26;
      pose.frontL += 62;
      pose.frontR += 62;
      pose.hindL += 26;
      pose.hindR += 26;
      pose.neck += 14;
      pose.head += 16;
      pose.tail += -10;
      pose.jaw += 0.3;
      pose.faceViewer += 0.6;
      pose.pitch += 4 * Math.sin(9 * t);
      pose.headTilt += 10 * Math.sin(1.7 * t);
      break;
    case "stretch": {
      const reach = smoothstep(0, 0.25, progress) * (1 - smoothstep(0.8, 1, progress));
      pose.pitch += -24;
      pose.frontL += 70;
      pose.frontR += 70;
      pose.hindL += 24;
      pose.hindR += 24;
      pose.neck += 10;
      pose.head += 12;
      pose.tail += 35 - 60 * reach;
      pose.pitch += 0.8 * Math.sin(23 * t);
      break;
    }
    case "stretch_back": {
      const reach = smoothstep(0, 0.25, progress) * (1 - smoothstep(0.8, 1, progress));
      pose.pitch += 8;
      pose.hindL += -38;
      pose.hindR += -30;
      pose.hip -= 0.1 * reach;
      pose.neck += 18;
      pose.head += 10;
      pose.pitch += 0.8 * Math.sin(23 * t);
      break;
    }
    case "yawn_stand":
    case "yawn_sit":
    case "yawn_lie": {
      // The lie's resting posture is the chin-down lie (3, 8); a yawn uses it.
      if (clip === "yawn_lie") {
        pose.neck -= 30;
        pose.head -= 12;
      }
      const gape = Math.pow(Math.sin(Math.PI * clamp(progress * 1.1, 0, 1)), 0.7);
      pose.jaw += gape;
      pose.head += 16 * gape;
      pose.ears += 0.8 * gape;
      pose.eyes = Math.min(pose.eyes, 1 - 0.9 * gape);
      break;
    }
    case "scratch_l":
    case "scratch_r": {
      const left = clip === "scratch_l";
      const wave = TAU * progress;
      const stroke = Math.sin(wave);
      const follow = Math.sin(wave + 0.85);
      // The supporting side braces while the other leg lifts and scratches: the torso leans
      // away from the working leg and rolls back with each stroke; the head tilts toward it.
      pose.roll += (left ? 7 : -7) + (left ? 2.4 : -2.4) * stroke;
      pose.spineYaw += (left ? -5 : 5) + (left ? 2.2 : -2.2) * follow;
      pose.pitch += 2.2 * Math.sin(wave + 0.5);
      pose.neck += -15 + 2.2 * follow;
      pose.headTilt += left ? 24 : -24;
      pose.head += 2.5 * Math.sin(wave + 1.1);
      pose.eyes = Math.min(pose.eyes, 0.5);
      pose.jaw += 0.12;
      // Hip lifts the leg beside the chest; the knee and hock open and close in sequence so
      // the paw scrapes instead of the whole leg rotating as one piece.
      // Geometry from the rig: hip about 108 degrees brings the stifle to the flank, with the
      // hock and paw reaching the shoulder; the knee and hock flex in sequence for the scrape.
      const hip = 108 + 7 * stroke;
      const knee = -25 + 12 * Math.sin(wave + 0.75);
      const hock = 62 - 18 * Math.sin(wave + 1.45);
      const paw = 22 * Math.sin(wave + 0.25);
      if (left) {
        pose.hindL = hip;
        pose.hindLLower = knee;
        pose.hindLFoot = hock;
        pose.hindLPaw = paw;
        pose.frontL -= 4 * Math.abs(stroke);
        pose.frontR += 2.5 * Math.abs(stroke);
      } else {
        pose.hindR = hip;
        pose.hindRLower = knee;
        pose.hindRFoot = hock;
        pose.hindRPaw = paw;
        pose.frontR -= 4 * Math.abs(stroke);
        pose.frontL += 2.5 * Math.abs(stroke);
      }
      break;
    }
    case "groom_paw":
      pose.neck += -38;
      pose.head += -30;
      pose.jaw += 0.22;
      pose.headYaw += 12 * Math.sin(6.5 * t);
      break;
    case "groom_flank":
      pose.spineYaw += 32;
      pose.neck += -22;
      pose.jaw += 0.22;
      pose.headYaw += 70 + 12 * Math.sin(6.5 * t);
      break;
    case "shake": {
      const burst = Math.sin(Math.PI * progress) * lerp(0.7, 1, clamp(intensity, 0, 1));
      pose.roll += 16 * Math.sin(52 * t) * burst;
      pose.headTilt += 24 * Math.sin(52 * t) * burst;
      pose.ears += 0.5 * burst;
      pose.eyes = Math.min(pose.eyes, 0.3);
      break;
    }
    case "roll": {
      const over = smoothstep(0, 0.2, progress) * (1 - smoothstep(0.85, 1, progress));
      pose.roll = -80 - 95 * over;
      pose.hip = 0.42 + 0.3 * over;
      pose.neck = 4 - 70 * over;
      pose.head = 12 - 30 * over;
      pose.jaw = 0.3 * over;
      pose.frontL = 45;
      pose.frontR = 45;
      pose.hindL = 50;
      pose.hindR = 50;
      const wriggle = over * (0.6 + 0.4 * clamp(intensity, 0, 1));
      pose.roll += 22 * Math.sin(4.5 * t) * wriggle;
      pose.frontL += 20 * Math.sin(4.5 * t) * wriggle;
      pose.frontR += 20 * Math.sin(4.5 * t + 1) * wriggle;
      pose.hindL += 20 * Math.sin(4.5 * t + 2) * wriggle;
      pose.hindR += 20 * Math.sin(4.5 * t + 3) * wriggle;
      break;
    }
    case "tail_chase":
    case "tail_chase_back": {
      const sign = clip === "tail_chase_back" ? -1 : 1;
      const osc = Math.sin(3.0 * t) * sign;
      pose.spineYaw += 34 * osc;
      pose.headYaw += 45 * osc;
      pose.neck += -8;
      pose.tailYaw += -50 * osc;
      pose.jaw += 0.25;
      break;
    }
    case "greet":
    case "greet_turn": {
      pose.faceViewer += 0.8;
      pose.ears += 0.8;
      pose.jaw += 0.3;
      pose.neck += 6;
      const hop = Math.sin(8 * t);
      pose.spineYaw += 12 * hop;
      pose.roll += 5 * hop;
      pose.frontL += 16 * Math.max(hop, 0);
      pose.frontR += 16 * Math.max(-hop, 0);
      pose.lift += 0.03 * Math.max(hop, 0);
      if (clip === "greet_turn" && progress > 0.6) {
        // The turn-and-bow ends in a play bow.
        const dip = smoothstep(0.6, 0.72, progress) * (1 - smoothstep(0.9, 1, progress));
        pose.pitch += -22 * dip;
        pose.frontL += 70 * dip;
        pose.frontR += 70 * dip;
        pose.hindL += 18 * dip;
        pose.hindR += 18 * dip;
        pose.lift += -0.05 * dip;
      }
      break;
    }
    case "invite": {
      pose.faceViewer += 0.9;
      pose.ears += -0.6;
      pose.jaw += 0.25;
      pose.neck += 8;
      const bounce = Math.sin(6 * t);
      const up = Math.max(bounce, 0);
      pose.lift += 0.05 * up;
      pose.frontL += 12 * up;
      pose.frontR += 12 * up;
      pose.headTilt += 14 * Math.sin(2.1 * t);
      break;
    }
    case "invite_bow": {
      applyClipRecipe(pose, "invite", spec, t, intensity);
      const dip = Math.sin(Math.PI * progress);
      pose.pitch += -18 * dip;
      pose.frontL += 70 * dip;
      pose.frontR += 70 * dip;
      pose.hindL += 18 * dip;
      pose.hindR += 18 * dip;
      break;
    }
    case "invite_turn":
      // The turn is carried by `spin` (see spinAt); the pose goes on as the plain invite.
      applyClipRecipe(pose, "invite", spec, t, intensity);
      break;
    case "seek_attention":
    case "seek_paw": {
      pose.faceViewer += 1.0;
      pose.ears += -0.5;
      pose.headTilt += Math.floor(t / 1.7) % 2 === 0 ? 16 : -14;
      if (clip === "seek_paw") pose.frontL += 30 + 8 * Math.sin(3 * t);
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
    case "roll":
      return { arousal: 0.6, pleased: 0.8, wag: 0.8, attention: 0 };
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

/** 1 while a blink's 0.12 s closure covers `t`, else 0 (6.2). The first blink lands in 0.5..1.0 s
 * and later ones every 2..6 s; the seed fixes the schedule. */
function blinkAt(t: number, seed: number): number {
  const next = mulberry32(seed);
  const period = 2 + next() * 4;
  const first = 0.5 + 0.5 * (1 - next());
  if (t < first) return 0;
  const k = Math.floor((t - first) / period);
  return t - (first + k * period) < 0.12 ? 1 : 0;
}

/** The ear flick: one ear flicks every 4..15 s and decays at 5 per second (6.4). */
function earFlick(t: number, seed: number): number {
  const next = mulberry32((seed ^ 0x2f6e2b1) >>> 0);
  let when = 4 + next() * 11;
  let value = 0;
  while (when <= t) {
    const age = t - when;
    if (age < 0.6) value = Math.max(value, 0.25 * Math.exp(-5 * age));
    when += 4 + next() * 11;
  }
  return value;
}

/** A dream starts every 40..120 s (6.5). A 5 s sleep clip usually carries none. */
function dreamEnvelope(t: number, seed: number): number {
  const next = mulberry32((seed ^ 0x51ed2701) >>> 0);
  const start = 40 + next() * 80;
  if (t < start) return 0;
  return Math.max(0, 1 - 0.4 * (t - start));
}

function applyQuickLayers(
  pose: Channels,
  clip: string,
  spec: ClipSpec,
  t: number,
  seed: number,
  phaseOffset: number,
): void {
  // `sleep_side_to_lie` is a waking transition, so the sleep test is the exact clip set, not a
  // name prefix.
  const asleep =
    clip === "sleep_side" || clip === "sleep_curl" || clip === "sleep_chin";
  const awake = asleep ? 0 : 1;

  if (awake) {
    pose.eyes = Math.min(pose.eyes, 1 - 0.9 * blinkAt(t, seed));
  } else {
    const dream = dreamEnvelope(t, seed);
    if (dream > 0) {
      pose.frontL += 7 * Math.sin(44 * t) * dream;
      pose.frontR += 7 * Math.sin(44 * t + 1.7) * dream;
      pose.hindL += 7 * Math.sin(44 * t + 3.4) * dream;
      pose.hindR += 7 * Math.sin(44 * t + 5.1) * dream;
      pose.tailYaw += 12 * Math.sin(30 * t) * dream;
    }
  }

  const { gait, stepping, phase } = stride(spec, clip, t);
  const { arousal, pleased, wag, attention } = motionProfile(clip);
  const amplitude =
    (4 + 42 * arousal * pleased + 9 * Math.min(gait, 1) + 30 * wag + 14 * attention * pleased) *
    awake;
  const wagRate = 1 + 4.2 * arousal * pleased + 2 * wag;
  pose.tail -= 30 * arousal * pleased * awake;
  pose.tailYaw += amplitude * Math.sin(TAU * wagRate * t + phaseOffset);

  // The effective ear set (6.4): sleep lays them back, attention pricks them, high arousal
  // pricks them a little. The flick and the gait flap ride on top.
  const sleepiness = asleep ? 1 : 0;
  pose.ears = clamp(
    pose.ears +
      0.4 * sleepiness -
      0.5 * attention * (1 - pleased) -
      0.3 * clamp(arousal - 0.5, 0, 0.5),
    -1,
    1,
  );
  if (awake) pose.ears += earFlick(t, seed);
  pose.ears += 0.08 * stepping * Math.sin(2 * phase);

  // Panting opens the jaw; the breath phase comes from the same curve (6.1).
  const panting = awake === 1 && (arousal > 0.62 || gait > 1.5) ? 1 : 0;
  if (panting) {
    const breathRate = lerp(lerp(0.3, 0.6, awake), 2.6, panting);
    pose.jaw += 0.32 + 0.06 * Math.sin(TAU * breathRate * t + phaseOffset);
  }

  pose.eyes = clamp(pose.eyes, 0, 1);
  pose.jaw = clamp(pose.jaw, 0, 1);
  pose.ears = clamp(pose.ears, -1, 1);
  pose.faceViewer = clamp(pose.faceViewer, 0, 1);
}

/** Blend two poses. The union of their keys is kept, so a transition into a posture with
 * lower-joint channels carries them in: a key absent from one side lerps from its neutral 0. */
function blendPose(a: Channels, b: Channels, weight: number): Channels {
  const out = {} as Channels;
  const keys = new Set([...Object.keys(a), ...Object.keys(b)]) as Set<keyof Channels>;
  for (const key of keys) {
    out[key] = lerp(a[key] ?? 0, b[key] ?? 0, weight);
  }
  return out;
}

function poseWith(overrides: Partial<Channels>): Channels {
  return { ...NEUTRAL, ...overrides };
}

/** A crouch between standing and sitting: weight moves forward, hocks and knees start folding
 * while the front paws stay planted. */
const CROUCH = poseWith({
  hip: 0.78,
  pitch: 12,
  frontL: -14,
  frontR: -14,
  frontLLower: -8,
  frontRLower: -8,
  frontLPaw: 4,
  frontRPaw: 8,
  hindL: 10,
  hindR: 14,
  hindLLower: -45,
  hindRLower: -50,
  hindLFoot: 75,
  hindRFoot: 85,
  neck: -3,
  head: -8,
  tail: 12,
});

/** Between sitting and lying: the chest lowers while the front legs stretch forward to meet
 * the floor and the hindquarters settle under the body. */
const LOWER_FRONT = poseWith({
  hip: 0.34,
  pitch: 8,
  frontL: 30,
  frontR: 30,
  frontLLower: -4,
  frontRLower: -6,
  frontLPaw: -20,
  frontRPaw: -22,
  hindL: 35,
  hindR: 40,
  hindLLower: -105,
  hindRLower: -110,
  hindLFoot: 138,
  hindRFoot: 142,
  neck: 0,
  head: -8,
  tail: 14,
});

/** Between the sphinx and the side: the legs tuck before the torso rolls over. */
const SIDE_PREP = poseWith({
  hip: 0.30,
  roll: -35,
  frontL: 60,
  frontR: 46,
  frontLLower: -45,
  frontRLower: -45,
  frontLPaw: -20,
  frontRPaw: -20,
  hindL: 60,
  hindR: 46,
  hindLLower: -95,
  hindRLower: -95,
  hindLFoot: 125,
  hindRFoot: 125,
  neck: 3,
  head: 4,
  tail: 10,
});

interface KeyPose {
  at: number;
  pose: Channels;
}

/** Staged key poses for the drawn transitions. Each starts and ends exactly at its posture
 * dictionary; the intermediate poses carry the weight shift and the limb support that a single
 * linear blend of the two dictionaries loses. */
const TRANSITION_KEYS: Record<string, KeyPose[]> = {
  stand_to_sit: [
    { at: 0, pose: STAND },
    { at: 0.35, pose: CROUCH },
    { at: 1, pose: SIT },
  ],
  sit_to_stand: [
    { at: 0, pose: SIT },
    { at: 0.55, pose: CROUCH },
    { at: 1, pose: STAND },
  ],
  stand_to_lie: [
    { at: 0, pose: STAND },
    { at: 0.24, pose: CROUCH },
    { at: 0.52, pose: SIT },
    { at: 0.80, pose: LOWER_FRONT },
    { at: 1, pose: SPHINX },
  ],
  lie_to_stand: [
    { at: 0, pose: SPHINX },
    { at: 0.20, pose: LOWER_FRONT },
    { at: 0.48, pose: SIT },
    { at: 0.76, pose: CROUCH },
    { at: 1, pose: STAND },
  ],
  sit_to_lie: [
    { at: 0, pose: SIT },
    { at: 0.42, pose: LOWER_FRONT },
    { at: 1, pose: SPHINX },
  ],
  lie_to_sit: [
    { at: 0, pose: SPHINX },
    { at: 0.58, pose: LOWER_FRONT },
    { at: 1, pose: SIT },
  ],
  lie_to_sleep_side: [
    { at: 0, pose: SPHINX },
    { at: 0.36, pose: SIDE_PREP },
    { at: 1, pose: SIDE },
  ],
  sleep_side_to_lie: [
    { at: 0, pose: SIDE },
    { at: 0.64, pose: SIDE_PREP },
    { at: 1, pose: SPHINX },
  ],
};

function transitionPose(from: Posture, to: Posture, clip: string, progress: number): Channels {
  const endPose = posturePose(to);
  const keys = TRANSITION_KEYS[clip];
  if (!keys) return blendPose(posturePose(from), endPose, smoothstep(0, 1, progress));
  for (let i = 0; i < keys.length - 1; i += 1) {
    const a = keys[i]!;
    const b = keys[i + 1]!;
    if (progress <= b.at) {
      const local = smoothstep(0, 1, (progress - a.at) / Math.max(1e-6, b.at - a.at));
      // Keep the full lower-joint key set present from the very first frame (the postures it
      // blends toward have those keys), with an absent side at zero.
      return blendPose(blendPose(a.pose, b.pose, local), endPose, 0);
    }
  }
  return { ...keys[keys.length - 1]!.pose };
}

/**
 * The pose of `clip` at elapsed time `t` seconds. `base` is the starting posture (the recorder
 * passes `posturePose` of the clip's posture); a drawn transition ignores it and blends its two
 * postures, and a look clip starts from its resting posture. Pure and deterministic: the same
 * arguments always produce the same pose.
 */
export function applyActivity(
  base: Channels,
  clip: string,
  phase: number,
  intensity: number,
  seed: number,
): Channels {
  const spec = CLIPS[clip];
  if (!spec) throw new Error(`unknown clip "${clip}": not in the catalog`);
  const t = phase;

  const transition = TRANSITION_NAME.exec(clip);
  const look = LOOK_NAME.exec(clip);

  let pose: Channels;
  if (transition) {
    const progress = clamp(t / spec.seconds, 0, 1);
    pose = transitionPose(transition[1] as Posture, transition[2] as Posture, clip, progress);
  } else if (look) {
    pose = posturePose(spec.posture);
  } else if (clip === "lie_side" || clip === "roll") {
    pose = { ...SIDE };
  } else {
    pose = { ...base };
  }

  applyClipRecipe(pose, clip, spec, t, intensity);
  applyGait(pose, spec, clip, t);
  // The body turn is root motion, not a joint channel; the bake applies it to the rig root.
  pose.spin = spinAt(clip, spec, t);

  if (look) {
    const gaze = look[1] as Gaze;
    const offset = LOOKS[gaze];
    pose.headYaw += offset.yaw;
    pose.head += offset.pitch;
    // The down look is the small ear-drop after a failed action (D-070): ears ease back a
    // little instead of staying pricked like the attentive front/side looks.
    if (gaze === "down") pose.ears += 0.45;
  }

  const phaseOffset = mulberry32(seed)() * TAU;
  applyQuickLayers(pose, clip, spec, t, seed, phaseOffset);
  return pose;
}
