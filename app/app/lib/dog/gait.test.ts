import { describe, expect, it } from "vitest";
import { CLIPS } from "./catalog";
import { applyActivity, posturePose } from "./channels";
import { FOOTFALLS, pawPath } from "./gait";

const LEGS = ["FL", "FR", "HL", "HR"] as const;

describe("gaits", () => {
  for (const name of ["walk", "trot", "walk_sniff", "gallop"]) {
    it(`${name}: a paw on the ground goes back exactly as fast as he goes forward`, () => {
      const spec = CLIPS[name]!;
      const dt = 1 / 240;
      let planted = 0;
      let worst = 0;
      for (let t = 0; t < spec.seconds - dt; t += dt) {
        const a = applyActivity(posturePose("stand"), name, t, 1, 1);
        const b = applyActivity(posturePose("stand"), name, t + dt, 1, 1);
        for (const leg of LEGS) {
          if (a[`paw${leg}Z`] > 1e-4 || b[`paw${leg}Z`] > 1e-4) continue;
          planted += 1;
          const slide = (b[`paw${leg}X`] - a[`paw${leg}X`]) / dt + spec.ground_speed!;
          worst = Math.max(worst, Math.abs(slide));
        }
      }
      expect(planted).toBeGreaterThan(50);
      // Standing heights per second.
      expect(worst).toBeLessThan(0.05 * spec.ground_speed!);
    });
  }

  it("a walk always has two paws carrying weight, flat or on the toes", () => {
    const { duty, lands, lift } = FOOTFALLS.walk!;
    for (let phase = 0; phase < 1; phase += 1 / 120) {
      const down = LEGS.filter((leg) => pawPath(phase - lands[leg], duty, 0.2, lift, leg[0] === "H").on);
      expect(down.length, `at ${phase}`).toBeGreaterThanOrEqual(2);
    }
  });
});
