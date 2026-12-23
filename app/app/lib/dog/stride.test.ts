import { describe, expect, it } from "vitest";
import { Stride } from "./stride";
import { state } from "./__fixtures__/state";

const walk = (over = {}) => state({ activity: "walk", speed_px: 231, size_px: 420, scale: 1, ...over });

describe("Stride", () => {
  it("starts where the core says he is", () => {
    expect(new Stride().advance(0.016, 500, state(), false).x).toBe(500);
  });

  it("keeps his feet still while he is getting up, then walks after the core's position", () => {
    const stride = new Stride();
    stride.advance(0.016, 100, state(), false);
    for (let i = 0; i < 60; i += 1) {
      expect(stride.advance(1 / 60, 100 + i * 3.85, walk(), false).x).toBe(100);
    }
    let x = 100;
    for (let i = 60; i < 600; i += 1) x = stride.advance(1 / 60, 100 + i * 3.85, walk(), true).x;
    expect(Math.abs(x - (100 + 599 * 3.85))).toBeLessThan(40);
  });

  it("moves evenly between the core's four position updates a second", () => {
    const stride = new Stride();
    stride.advance(0.016, 0, walk(), true);
    const steps: number[] = [];
    let last = 0;
    for (let i = 1; i <= 360; i += 1) {
      const target = Math.floor(i / 15) * (231 / 4);
      const { x } = stride.advance(1 / 60, target, walk(), true);
      if (i > 120) steps.push(x - last);
      last = x;
    }
    const mean = steps.reduce((a, b) => a + b) / steps.length;
    expect(mean * 60).toBeCloseTo(231, -1.3);
    expect(Math.max(...steps)).toBeLessThan(mean * 1.35);
    expect(Math.min(...steps)).toBeGreaterThan(mean * 0.65);
  });

  it("reports the speed he is drawn at, so the paws match the ground", () => {
    const stride = new Stride();
    stride.advance(0.016, 0, walk(), true);
    let before = 0;
    for (let i = 1; i <= 60; i += 1) {
      const now = stride.advance(1 / 60, i * 3.85, walk(), true);
      expect(now.state.speed_px).toBeCloseTo((now.x - before) * 60, 3);
      before = now.x;
    }
  });

  it("walks the last of the way when the core has already arrived, never slides", () => {
    const stride = new Stride();
    stride.advance(0.016, 0, state(), false);
    const first = stride.advance(1 / 60, 300, state({ activity: "sit", facing: -1 }), false);
    expect(first.x).toBe(0);
    expect(first.state).toMatchObject({ activity: "walk", variant: 0, facing: 1 });
    let out = first;
    for (let i = 0; i < 60 * 4; i += 1) {
      out = stride.advance(1 / 60, 300, state({ activity: "sit", facing: -1 }), true);
    }
    expect(out.state.activity).toBe("sit");
    expect(Math.abs(out.x - 300)).toBeLessThan(420 * 0.05);
  });

  it("leaves a small difference alone while he rests", () => {
    const stride = new Stride();
    stride.advance(0.016, 100, state({ activity: "lie" }), false);
    const out = stride.advance(1 / 60, 120, state({ activity: "lie" }), false);
    expect(out.x).toBe(100);
    expect(out.state.activity).toBe("lie");
  });

  it("follows the hand while he is dragged, and jumps when the screen changed", () => {
    const stride = new Stride();
    stride.advance(0.016, 100, state(), false);
    const held = stride.advance(1 / 12, 200, state({ being_dragged: true }), false);
    expect(held.x).toBeCloseTo(150);
    stride.reset();
    expect(stride.advance(0.016, 900, state(), false).x).toBe(900);
  });
});
