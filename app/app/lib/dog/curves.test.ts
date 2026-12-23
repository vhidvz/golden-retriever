import { describe, expect, it } from "vitest";
import { envelope, spline } from "./curves";
import { applySecondary } from "./secondary";
import { NEUTRAL } from "./channels";

describe("spline", () => {
  const keys: [number, number][] = [[0, 0], [0.3, 1], [0.6, 1], [1, 0.2]];

  it("passes through its keys and never overshoots them", () => {
    for (const [x, y] of keys) expect(spline(keys, x)).toBeCloseTo(y);
    for (let x = 0; x <= 1; x += 0.01) {
      expect(spline(keys, x)).toBeGreaterThanOrEqual(-1e-9);
      expect(spline(keys, x)).toBeLessThanOrEqual(1 + 1e-9);
    }
  });

  it("does not stop at a key it passes on its way", () => {
    const through: [number, number][] = [[0, 0], [0.5, 0.5], [1, 1]];
    expect((spline(through, 0.51) - spline(through, 0.49)) / 0.02).toBeGreaterThan(0.5);
  });
});

describe("envelope", () => {
  it("rises, holds and falls", () => {
    expect([0, 0.2, 0.5, 0.8, 1].map((x) => envelope(x, 0, 0.2, 0.8, 1))).toEqual([0, 1, 1, 1, 0]);
  });
});

describe("applySecondary", () => {
  it("lets the ears trail a sudden turn and then come to rest", () => {
    const frames = Array.from({ length: 90 }, (_, i) => ({ ...NEUTRAL, head: i < 20 ? 0 : 30 }));
    const swing = applySecondary(frames, 30, false).map((pose) => pose.earSwing);
    expect(Math.max(...swing.slice(20, 40).map(Math.abs))).toBeGreaterThan(0.5);
    expect(Math.abs(swing.at(-1)!)).toBeLessThan(0.5);
  });

  it("closes a loop", () => {
    const frames = Array.from({ length: 30 }, (_, i) => ({ ...NEUTRAL, head: 10 * Math.sin((2 * Math.PI * i) / 30) }));
    const out = applySecondary(frames, 30, true);
    const step = (a: number, b: number) => Math.abs(out[a]!.earSwing - out[b]!.earSwing);
    const usual = Math.max(...out.slice(1).map((_, i) => step(i, i + 1)));
    expect(step(29, 0)).toBeLessThanOrEqual(usual * 1.05);
  });
});
