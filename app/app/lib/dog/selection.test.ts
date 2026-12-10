import { describe, expect, it } from "vitest";
import { lookForEvent, nextClip, paceClip } from "./selection";
import { state } from "./__fixtures__/state";

describe("paceClip", () => {
  it("follows the core's activity and variant, not a guessed speed", () => {
    expect(paceClip("zoomies", 0)).toBe("gallop");
    expect(paceClip("walk", 1)).toBe("trot");
    expect(paceClip("walk", 2)).toBe("walk_sniff");
    expect(paceClip("walk", 0)).toBe("walk");
  });
});

describe("lookForEvent", () => {
  it("maps the core's four look targets", () => {
    expect(lookForEvent("you", 0)).toBe("front");
    expect(lookForEvent("screen", 0)).toBe("front");
    expect(lookForEvent("notification", 0)).toBe("up");
    expect(lookForEvent("sound", 1)).toBe("left");
    expect(lookForEvent("sound", 2)).toBe("right");
  });
});

describe("nextClip", () => {
  it("uses a look clip while the look lasts and returns afterwards", () => {
    const input = { state: state({ activity: "stand" }), now: 10, previous: "stand_idle",
      previousElapsed: 1, lookUntil: 12, lookGaze: "left" as const };
    expect(nextClip(input).clip).toBe("look_left_stand");
    expect(nextClip({ ...input, now: 12.1 }).clip).toBe("stand_idle");
  });

  it("does not restart a brief look when the same gaze arrives again", () => {
    const input = { state: state({ activity: "stand" }), now: 10, previous: "look_left_stand",
      previousElapsed: 0.2, lookUntil: 10.4, lookGaze: "left" as const };
    expect(nextClip(input).clip).toBe("look_left_stand");
  });

  it("plays the posture transition before the target idle", () => {
    expect(nextClip({ state: state({ activity: "sit" }), now: 5, previous: "stand_idle",
      previousElapsed: 3, lookUntil: 0, lookGaze: "front" }).clip).toBe("stand_to_sit");
  });

  it("keeps a one-shot activity for its duration", () => {
    const sit = state({ activity: "sit" });
    expect(nextClip({ state: sit, now: 5, previous: "sit_idle", previousElapsed: 2,
      lookUntil: 0, lookGaze: "front" }).clip).toBe("sit_idle");
  });

  it("does not let a look cut a one-shot activity short", () => {
    const input = { state: state({ activity: "shake" }), now: 10, previous: "shake",
      previousElapsed: 0.5, lookUntil: 11, lookGaze: "left" as const };
    expect(nextClip(input).clip).toBe("shake");
  });

  it("keeps the resting variant the core names", () => {
    expect(nextClip({ state: state({ activity: "lie", variant: 1 }), now: 5,
      previous: "lie_chin", previousElapsed: 1, lookUntil: 0, lookGaze: "front" }).clip)
      .toBe("lie_side");
    expect(nextClip({ state: state({ activity: "sleep", variant: 1 }), now: 5,
      previous: "sleep_side", previousElapsed: 1, lookUntil: 0, lookGaze: "front" }).clip)
      .toBe("sleep_curl");
  });

  it("does not replace a moving clip with a look", () => {
    expect(nextClip({ state: state({ activity: "walk", variant: 0, speed_px: 231 }), now: 10,
      previous: "walk", previousElapsed: 1, lookUntil: 12, lookGaze: "left" }).clip)
      .toBe("walk");
  });

  it("plays a posture transition before taking a look", () => {
    const input = { state: state({ activity: "sit" }), now: 5, previous: "stand_idle",
      previousElapsed: 1, lookUntil: 12, lookGaze: "front" as const };
    expect(nextClip(input).clip).toBe("stand_to_sit");
    expect(nextClip({ ...input, previous: "stand_to_sit", previousElapsed: 1.6 }).clip)
      .toBe("look_front_sit");
  });
});
