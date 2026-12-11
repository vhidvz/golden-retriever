import { describe, expect, it } from "vitest";
import { CLIPS } from "./catalog";
import { NEUTRAL, applyActivity, posturePose } from "./channels";

describe("channels", () => {
  it("sits as a dog sits", () => {
    const sit = posturePose("sit");
    expect(sit.hip).toBeCloseTo(0.45);
    expect(sit.frontL).toBeCloseTo(-28);
    expect(sit.hindL).toBeCloseTo(57);
  });

  it("closes the eyes on a blink and opens them after", () => {
    const blink = applyActivity(NEUTRAL, "stand_idle", 1.0, 0.5, 3);
    const open = applyActivity(NEUTRAL, "stand_idle", 3.0, 0.5, 3);
    expect(open.eyes).toBeGreaterThan(blink.eyes);
  });

  it("moves the legs through a walk cycle, and the same seed twice is identical", () => {
    const a = applyActivity(NEUTRAL, "walk", 0.25, 0.5, 9);
    const b = applyActivity(NEUTRAL, "walk", 0.75, 0.5, 9);
    expect(a.frontL).not.toBeCloseTo(b.frontL);
    expect(applyActivity(NEUTRAL, "walk", 0.25, 0.5, 9)).toEqual(a);
  });

  it("lies the sphinx flat with the legs forward", () => {
    const lie = posturePose("lie");
    expect(lie.hip).toBeCloseTo(0.24);
    expect(lie.frontL).toBeCloseTo(80);
    expect(lie.hindL).toBeCloseTo(75);
    expect(lie.roll).toBeCloseTo(0);
  });

  it("rolls onto the side and closes the eyes to sleep", () => {
    const side = posturePose("sleep_side");
    expect(side.hip).toBeCloseTo(0.4);
    expect(side.roll).toBeCloseTo(-80);
    expect(side.eyes).toBe(0);
    expect(posturePose("sleep_curl").eyes).toBe(0);
    expect(posturePose("sleep_chin").eyes).toBe(0);
  });

  it("turns the head toward a look and blends the drawn transitions", () => {
    const left = applyActivity(NEUTRAL, "look_left_stand", 1.0, 1, 1);
    const right = applyActivity(NEUTRAL, "look_right_stand", 1.0, 1, 1);
    expect(Math.abs(left.headYaw)).toBeGreaterThan(30);
    expect(Math.sign(left.headYaw)).toBe(-Math.sign(right.headYaw));

    const transition = CLIPS["stand_to_sit"];
    if (!transition) throw new Error("the catalog is missing stand_to_sit");
    const start = applyActivity(NEUTRAL, "stand_to_sit", 0, 1, 1);
    const end = applyActivity(NEUTRAL, "stand_to_sit", transition.seconds, 1, 1);
    expect(start.hip).toBeCloseTo(posturePose("stand").hip);
    expect(end.hip).toBeCloseTo(posturePose("sit").hip);
    expect(end.frontL).toBeCloseTo(posturePose("sit").frontL);
  });

  it("stays finite and in range for every clip and frame", () => {
    const inRange = (value: number, lo: number, hi: number) =>
      Number.isFinite(value) && value >= lo && value <= hi;
    for (const [name, spec] of Object.entries(CLIPS)) {
      const base = posturePose(spec.posture);
      const frames = Math.max(1, Math.round(spec.seconds * spec.fps));
      for (let i = 0; i < frames; i += 1) {
        const pose = applyActivity(base, name, i / spec.fps, 1, 1);
        for (const [channel, value] of Object.entries(pose)) {
          expect(Number.isFinite(value), `${name}/${i} ${channel}`).toBe(true);
        }
        expect(inRange(pose.eyes, 0, 1), `${name}/${i} eyes`).toBe(true);
        expect(inRange(pose.jaw, 0, 1), `${name}/${i} jaw`).toBe(true);
        expect(inRange(pose.ears, -1, 1), `${name}/${i} ears`).toBe(true);
        expect(inRange(pose.faceViewer, 0, 1), `${name}/${i} faceViewer`).toBe(true);
      }
    }
  });
});
