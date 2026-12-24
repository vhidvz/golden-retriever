// The overlay's frame math, extracted from the React overlay
// (7eb50ab:app/src/overlay/main.ts) so the numbers can be pinned by unit tests. The drawing
// component is the only caller.

import type { StateMsg } from "./api";

/** The body is never drawn smaller than this, however young the buddy is. */
const MIN_HEIGHT = 24;
/** The body is a little longer than it is tall. */
const LENGTH_RATIO = 1.35;
/** The walking margin on each side, as a fraction of the body's length. */
const MARGIN_RATIO = 0.6;

/**
 * The horizontal centre a `x_frac` position maps to, in CSS pixels, inside the margin the
 * body needs on each side.
 */
export function targetX(state: StateMsg, width: number): number {
  const height = Math.max(MIN_HEIGHT, state.size_px * state.scale);
  const length = height * LENGTH_RATIO;
  const margin = length * MARGIN_RATIO;
  return margin + state.x_frac * Math.max(1, width - 2 * margin);
}

/**
 * One easing step towards the reported position, so the 4 Hz state updates still read as
 * walking: a sixth of a second covers any remaining distance.
 */
export function easeX(shown: number, target: number, dt: number): number {
  return shown + (target - shown) * Math.min(1, dt * 6);
}

/**
 * How far his nearest paw comes below the ground line, in standing heights. He is seen a little from
 * above, so what is nearer to the person is lower in the picture; on his side his legs lie nearest.
 */
export const BELOW_GROUND = 0.042;
export const BELOW_GROUND_ON_SIDE = 0.078;

/** The ground line for a body this tall: high enough that no paw is cut by the edge of the window. */
export function groundY(height: number, body: number, below = BELOW_GROUND): number {
  return height - 2 - below * Math.max(MIN_HEIGHT, body);
}
