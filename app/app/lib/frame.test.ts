import { describe, expect, it } from "vitest";
import type { StateMsg } from "./api";
import { BELOW_GROUND_ON_SIDE, easeX, groundY, targetX } from "./frame";

/** A complete StateMsg; the frame math reads only a few fields, but the type has no partial. */
function state(overrides: Partial<StateMsg> = {}): StateMsg {
  return {
    name: "Rex",
    activity: "walk",
    variant: 1,
    intensity: 0,
    started: 0,
    planned_secs: 0,
    seed: 1,
    x_frac: 0,
    speed_px: 0,
    facing: 1,
    hidden: false,
    privacy: false,
    quiet: false,
    growth: 0.5,
    scale: 1,
    stage: "adult",
    age_days: 100,
    size_px: 40,
    valence: 0,
    arousal: 0,
    sleepiness: 0,
    confusion: 0,
    being_dragged: false,
    ducked: false,
    user_here: true,
    food_out: false,
    water_out: false,
    at_park: false,
    load: 0,
    ...overrides,
  };
}

describe("targetX", () => {
  it("places the body at the left margin when x_frac is 0", () => {
    const length = 40 * 1.35;
    const margin = length * 0.6;
    expect(targetX(state({ x_frac: 0 }), 800)).toBe(margin);
  });

  it("places the body at the right margin when x_frac is 1", () => {
    const length = 40 * 1.35;
    const margin = length * 0.6;
    expect(targetX(state({ x_frac: 1 }), 800)).toBe(800 - margin);
  });

  it("scales the body with the reported size and scale", () => {
    // height = 20 * 2 = 40, length = 54, margin = 32.4; at x_frac 0 the body sits on the
    // left margin. Dropping `scale` would fall to the 24-pixel floor (margin 19.44), so this
    // distinguishes the scaled height instead of collapsing to width / 2 at x_frac 0.5.
    expect(targetX(state({ x_frac: 0, size_px: 20, scale: 2 }), 800)).toBe(32.4);
  });

  it("keeps a 24-pixel body even when the reported size is smaller", () => {
    const length = 24 * 1.35;
    const margin = length * 0.6;
    expect(targetX(state({ x_frac: 0, size_px: 4, scale: 1 }), 800)).toBe(margin);
  });
});

describe("easeX", () => {
  it("does not move when no time has passed", () => {
    expect(easeX(0, 100, 0)).toBe(0);
  });

  it("reaches the target once dt reaches one sixth of a second", () => {
    expect(easeX(0, 100, 1 / 6)).toBe(100);
  });

  it("moves a fraction of the remaining distance in between", () => {
    expect(easeX(0, 100, 1 / 12)).toBe(50);
  });
});

describe("groundY", () => {
  it("leaves room for the paws nearest to the person, measured on the grown dog's pictures", () => {
    // The pictures are 609 high with the ground at 0.92; standing paws reach row 577, and 592 on
    // his side. Drawn at their own size, none of it may fall below the window.
    const top = (ground: number) => ground - 609 * 0.92;
    expect(top(groundY(550, 420)) + 577).toBeLessThanOrEqual(550);
    expect(top(groundY(550, 420, BELOW_GROUND_ON_SIDE)) + 592).toBeLessThanOrEqual(550);
    // His tail in a bow is the highest thing he has: 514 above the ground.
    expect(groundY(550, 420) - 514).toBeGreaterThan(0);
  });

  it("shrinks with a small dog", () => {
    expect(groundY(550, 200)).toBeGreaterThan(groundY(550, 420));
  });
});
