// How he goes: the footfall, each paw's path over the ground and the body's answer to it. The
// authority is `docs/golden-retriever/dog-motion.md` section 4. A paw on the ground moves back at
// exactly the speed the body moves forward, so it never slides; the legs are then solved from the
// hips to the paws by the bake (`tools/dog/rig_motion.py`).

import type { ClipSpec } from "./catalog";
import type { Channels } from "./channels";
import { TAU, lerp, smoothstep, spline } from "./curves";

/** The walk's pace in standing heights per second; the gait unit (4.1). */
export const WALK_SPEED = 0.55;

export type Leg = "FL" | "FR" | "HL" | "HR";
export const LEGS: readonly Leg[] = ["FL", "FR", "HL", "HR"];

export interface Footfall {
  /** Strides in the clip. */
  strides: number;
  /** The part of a stride each paw is on the ground. */
  duty: number;
  /** When in the stride each paw lands. */
  lands: Record<Leg, number>;
  /** How high a paw is carried, in standing heights. */
  lift: number;
}

/** Walk: four separate beats, left hind, left fore, right hind, right fore. Trot: diagonal pairs.
 * Gallop: the hinds together, then the fores, with all four paws off the ground between. */
export const FOOTFALLS: Record<string, Footfall> = {
  walk: { strides: 2, duty: 0.63, lands: { HL: 0, FL: 0.24, HR: 0.5, FR: 0.74 }, lift: 0.075 },
  walk_sniff: { strides: 2, duty: 0.7, lands: { HL: 0, FL: 0.24, HR: 0.5, FR: 0.74 }, lift: 0.055 },
  trot: { strides: 2, duty: 0.44, lands: { HL: 0, FR: 0.02, HR: 0.5, FL: 0.52 }, lift: 0.105 },
  gallop: { strides: 2, duty: 0.27, lands: { HL: 0, HR: 0.1, FR: 0.44, FL: 0.55 }, lift: 0.13 },
};

export function gaitOf(spec: ClipSpec): number {
  return spec.ground_speed === null ? 0 : spec.ground_speed / WALK_SPEED;
}

/** The ground covered in one stride, in standing heights. */
export function strideLength(spec: ClipSpec): number {
  const footfall = FOOTFALLS[spec.name];
  if (!footfall || spec.ground_speed === null) return 0;
  return (spec.ground_speed * spec.seconds) / footfall.strides;
}

/** One paw's place in its own cycle; `on` is true while it carries weight. */
export interface PawPath {
  x: number;
  z: number;
  /** The pastern or hock's pitch and the paw's own pitch, in degrees. */
  meta: number;
  toe: number;
  on: boolean;
}

export function pawPath(cycle: number, duty: number, reach: number, lift: number, hind: boolean): PawPath {
  const u = ((cycle % 1) + 1) % 1;
  const metaLand = hind ? 10 : 9;
  const metaLeave = hind ? -30 : -24;
  if (u < duty) {
    const s = u / duty;
    // The heel comes up before the toes leave: the paw rolls off the ground.
    const roll = smoothstep(0.62, 1, s);
    return {
      x: reach * (1 - 2 * s),
      z: 0.018 * roll,
      meta: lerp(metaLand, metaLeave, smoothstep(0, 1, s)),
      toe: -30 * roll,
      on: true,
    };
  }
  const s = (u - duty) / (1 - duty);
  // The paw keeps some of its backward speed as it leaves and is already moving back as it lands.
  const carry = -reach * ((1 - duty) / duty);
  const s2 = s * s;
  const s3 = s2 * s;
  const x =
    (2 * s3 - 3 * s2 + 1) * -reach + (s3 - 2 * s2 + s) * carry + (3 * s2 - 2 * s3) * reach + (s3 - s2) * carry;
  const arc = Math.sin(Math.PI * Math.pow(s, 0.82));
  const fold = lift / 0.075;
  return {
    x,
    z: 0.018 * (1 - smoothstep(0, 0.3, s)) + lift * (hind ? 0.8 : 1) * Math.max(0, arc),
    meta: spline(
      hind
        ? [[0, metaLeave], [0.34, -44 - 8 * fold], [0.74, -6], [1, metaLand]]
        : [[0, metaLeave], [0.36, -52 - 18 * fold], [0.78, -4], [1, metaLand]],
      s,
    ),
    toe: spline([[0, -30], [0.32, hind ? -48 : -62], [0.8, 8], [1, 0]], s),
    on: false,
  };
}

/** Lay the stride onto the pose. A clip that does not travel is left alone. */
export function applyGait(pose: Channels, spec: ClipSpec, t: number, growth: number): void {
  const footfall = FOOTFALLS[spec.name];
  if (!footfall || spec.ground_speed === null) return;
  const { strides, duty, lands, lift } = footfall;
  const phase = (t / spec.seconds) * strides;
  const reach = (strideLength(spec) * duty) / 2;
  // A puppy picks his feet up too high and rolls and bounces; it passes with growth.
  const loose = lerp(1.55, 1, smoothstep(0.1, 0.85, growth));

  for (const leg of LEGS) {
    const path = pawPath(phase - lands[leg], duty, reach, lift * lerp(1.25, 1, growth), leg[0] === "H");
    pose[`paw${leg}X`] += path.x;
    pose[`paw${leg}Z`] += path.z;
    pose[`paw${leg}M`] += path.meta;
    pose[`paw${leg}T`] += path.toe;
  }

  const once = (offset: number) => Math.cos(TAU * (phase - offset));
  const twice = (offset: number) => Math.cos(2 * TAU * (phase - offset));
  if (spec.name === "gallop") {
    // The back is the spring: gathered with the hinds under him, stretched as the fores reach.
    pose.hip -= 0.07;
    pose.pitch += 6.5 * loose * once(0.2);
    pose.spinePitch += 13 * once(0.42);
    pose.lift += 0.032 * loose * (0.5 + 0.5 * twice(0.38));
    pose.neck -= 8 * once(0.2) + 6 * once(0.42);
    pose.tail -= 10 * once(0.6);
    return;
  }
  const trot = spec.name === "trot";
  const swing = trot ? 0.7 : 1;
  pose.hip -= trot ? 0.035 : 0.05;
  // Lowest just after a paw takes the weight, highest as the legs pass under him.
  pose.lift -= (trot ? 0.014 : 0.006) * loose * twice(trot ? 0.1 : 0.12);
  // The hips drop and swing toward the leg that is reaching; the shoulders answer the other way.
  pose.roll += 2.0 * loose * swing * once(0.36);
  pose.spineYaw += 4.2 * loose * swing * once(0.06);
  pose.shift += 0.005 * twice(0.3);
  // The head dips as each foreleg takes the weight: the walk's nod.
  pose.neck += (trot ? 1.2 : 3.4) * twice(0.02);
  pose.head -= (trot ? 0.8 : 1.8) * twice(0.06);
  pose.headYaw -= 2.2 * swing * once(0.06);
  pose.headTilt -= 1.2 * loose * once(0.36);
  pose.tail += 2.5 * twice(0.2);
}
