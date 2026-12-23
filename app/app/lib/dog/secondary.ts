// The parts that have weight but no will: the ears, the tail tip and the soft belly. They are not
// posed; each is a damped spring driven by how the body and head really move from frame to frame,
// so a landing makes them swing and a still dog lets them hang.

import type { Channels } from "./channels";

interface Spring {
  /** Stiffness and damping, per second squared and per second. */
  k: number;
  c: number;
}

const EAR: Spring = { k: 170, c: 11 };
const TAIL: Spring = { k: 90, c: 9 };
const BELLY: Spring = { k: 260, c: 17 };
/** The solver's step; the springs are integrated finer than any clip is sampled. */
const STEP = 1 / 240;

/** The heights and angles whose acceleration drives the springs. */
function drivers(pose: Channels): { rise: number; nod: number } {
  return {
    // Standing heights: the body's height (the hip pivot rests at about 0.6 of it) and its pitch.
    rise: 0.6 * pose.hip + pose.lift + 0.0065 * pose.pitch,
    nod: pose.pitch + pose.neck + pose.head,
  };
}

/**
 * Add the swings to a recording. `loop` runs it until the springs repeat, so the last frame runs
 * into the first; a one-shot starts and ends at rest.
 */
export function applySecondary(frames: Channels[], fps: number, loop: boolean): Channels[] {
  const count = frames.length;
  if (count < 3) return frames;
  const track = frames.map(drivers);
  const at = (index: number) =>
    track[loop ? ((index % count) + count) % count : Math.min(count - 1, Math.max(0, index))]!;
  const pull = (index: number) => {
    const [a, b, c] = [at(index - 1), at(index), at(index + 1)];
    return {
      rise: (a.rise - 2 * b.rise + c.rise) * fps * fps,
      nod: (a.nod - 2 * b.nod + c.nod) * fps * fps,
    };
  };
  const state = { ear: [0, 0], tail: [0, 0], belly: [0, 0] } as Record<string, [number, number]>;
  const drive = (name: string, spring: Spring, force: number) => {
    const [x, v] = state[name]!;
    const speed = v + (force - spring.k * x - spring.c * v) * STEP;
    state[name] = [x + speed * STEP, speed];
  };
  const steps = Math.max(1, Math.round(1 / fps / STEP));
  const out: Channels[] = [];
  const passes = loop ? Math.max(2, Math.ceil(3 / (count / fps))) : 1;
  for (let pass = 0; pass < passes; pass += 1) {
    for (let index = 0; index < count; index += 1) {
      const { rise, nod } = pull(index);
      for (let step = 0; step < steps; step += 1) {
        // The ears stay behind a nodding head and lift as the body drops under them.
        drive("ear", EAR, -0.75 * nod - 420 * rise);
        drive("tail", TAIL, 330 * rise);
        // The belly keeps falling when the body stops.
        drive("belly", BELLY, 24 * rise);
      }
      if (pass < passes - 1) continue;
      // A one-shot hands over to a still posture, so the swing is let go at its very end.
      const left = loop ? 1 : Math.min(1, ((count - 1 - index) / fps) * 6);
      const limit = (value: number, most: number) => most * Math.tanh(value / most) * left;
      out.push({
        ...frames[index]!,
        earSwing: frames[index]!.earSwing + limit(state.ear![0], 26),
        tailTip: frames[index]!.tailTip + limit(state.tail![0], 24),
        sag: frames[index]!.sag + limit(state.belly![0], 0.9),
      });
    }
  }
  return out;
}
