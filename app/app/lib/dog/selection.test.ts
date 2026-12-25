import { describe, expect, it } from "vitest";
import { lookForEvent, nextClip, paceClip, targetClip, turnClip } from "./selection";
import { state } from "./__fixtures__/state";

describe("paceClip", () => {
  it("follows the core's activity and variant, not a guessed speed", () => {
    expect(paceClip("zoomies", 0)).toBe("gallop");
    expect(paceClip("walk", 1)).toBe("trot");
    expect(paceClip("walk", 2)).toBe("walk_sniff");
    expect(paceClip("walk", 0)).toBe("walk");
  });
});

describe("turnClip", () => {
  it("names the drawn turn for a change of facing direction", () => {
    expect(turnClip(1, -1)).toBe("turn_left");
    expect(turnClip(-1, 1)).toBe("turn_right");
    expect(turnClip(1, 1)).toBeNull();
    expect(turnClip(-1, -1)).toBeNull();
  });
});

describe("lookForEvent", () => {
  it("maps the core's four look targets", () => {
    expect(lookForEvent("you", 0)).toBe("front");
    expect(lookForEvent("screen", 0)).toBe("front");
    expect(lookForEvent("notification", 0)).toBe("up");
    expect(lookForEvent("sound", 1)).toBe("left");
    expect(lookForEvent("sound", 2)).toBe("right");
    expect(lookForEvent("down", 0)).toBe("down");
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
      previous: "lie_chin", previousElapsed: 1, lookUntil: 0, lookGaze: "front" }).clip)
      .toBe("sleep_curl");
  });

  it("goes by way of the lie where no transition is drawn", () => {
    const from = (previous: string, activity: string, variant = 0) =>
      nextClip({ state: state({ activity, variant }), now: 5, previous, previousElapsed: 60,
        lookUntil: 0, lookGaze: "front" }).clip;
    expect(from("stand_idle", "sleep", 1)).toBe("stand_to_lie");
    expect(from("sit_idle", "sleep", 2)).toBe("sit_to_lie");
    expect(from("sleep_side", "stand")).toBe("sleep_side_to_lie");
    expect(from("sleep_side", "sleep", 1)).toBe("sleep_side_to_lie");
    expect(from("sleep_curl", "stand")).toBe("lie_to_stand");
    expect(from("sleep_chin", "lie")).toBe("lie_chin");
  });

  it("finishes a transition even when he changes his mind half way", () => {
    expect(nextClip({ state: state({ activity: "stand" }), now: 5, previous: "stand_to_lie",
      previousElapsed: 1, lookUntil: 0, lookGaze: "front" }).clip).toBe("stand_to_lie");
  });

  it("finishes a yawn that began late", () => {
    // He stood up first, so the activity's clock is past the clip's 2.5 s and he is mid-yawn.
    const s = state({ activity: "yawn", started: 990, planned_secs: 4 });
    const at = (previousElapsed: number) => nextClip({ state: s, now: 993, previous: "yawn_stand",
      previousElapsed, lookUntil: 0, lookGaze: "front" }).clip;
    expect(at(1)).toBe("yawn_stand");
    expect(at(2.6)).toBe("stand_idle");
  });

  it("does not replace a moving clip with a look", () => {
    expect(nextClip({ state: state({ activity: "walk", variant: 0, speed_px: 231 }), now: 10,
      previous: "walk", previousElapsed: 1, lookUntil: 12, lookGaze: "left" }).clip)
      .toBe("walk");
  });

  it("settles a one-shot activity into its posture idle after the clip ends", () => {
    // A 9 s greeting outlasts the 3 s greet clip: after the greeting he stands instead of
    // holding its last frame (the known gap the pilot review left open).
    const early = state({ activity: "greet", variant: 0, started: 991, planned_secs: 9 });
    expect(targetClip(early, "stand", 992).clip).toBe("greet");
    expect(targetClip(early, "stand", 995).clip).toBe("stand_idle");
    const bow = state({ activity: "play_bow", started: 990, planned_secs: 5 });
    expect(targetClip(bow, "stand", 992).clip).toBe("play_bow");
    expect(targetClip(bow, "stand", 994.5).clip).toBe("stand_idle");
    // A yawn returns to the posture it was drawn in.
    const sit = state({ activity: "yawn", started: 990, planned_secs: 3 });
    expect(targetClip(sit, "sit", 991).clip).toBe("yawn_sit");
    expect(targetClip(sit, "sit", 993).clip).toBe("sit_idle");
    const lie = state({ activity: "yawn", started: 990, planned_secs: 3 });
    expect(targetClip(lie, "lie", 991).clip).toBe("yawn_lie");
    expect(targetClip(lie, "lie", 993).clip).toBe("lie_chin");
    // A progress clip keeps following the activity instead of settling early.
    const stretch = state({ activity: "stretch", started: 990, planned_secs: 6 });
    expect(targetClip(stretch, "stand", 995).clip).toBe("stretch");
  });

  it("never settles the clips that spread, repeat or turn", () => {
    const late = (activity: string, variant = 0) => state({ activity, variant, started: 900, planned_secs: 20 });
    expect(targetClip(late("stretch"), "stand", 1_000).clip).toBe("stretch");
    expect(targetClip(late("shake"), "stand", 1_000).clip).toBe("shake");
    expect(targetClip(late("roll"), "lie", 1_000).clip).toBe("roll");
    expect(targetClip(late("greet", 1), "stand", 1_000).clip).toBe("greet_turn");
    expect(targetClip(late("scratch"), "sit", 1_000).clip).toBe("scratch_l");
    expect(targetClip(late("tail_chase"), "stand", 1_000).clip).toBe("tail_chase");
    expect(targetClip(late("invite", 2), "stand", 1_000).clip).toBe("invite");
  });

  it("plays a posture transition before taking a look", () => {
    const input = { state: state({ activity: "sit" }), now: 5, previous: "stand_idle",
      previousElapsed: 1, lookUntil: 12, lookGaze: "front" as const };
    expect(nextClip(input).clip).toBe("stand_to_sit");
    expect(nextClip({ ...input, previous: "stand_to_sit", previousElapsed: 1.6 }).clip)
      .toBe("look_front_sit");
  });

  it("plays a pending drawn turn once he is standing or walking, ahead of a look", () => {
    const stand = { state: state({ activity: "stand" }), now: 5, previous: "stand_idle",
      previousElapsed: 2, lookUntil: 12, lookGaze: "left" as const, turn: "turn_left" };
    expect(nextClip(stand)).toEqual({ clip: "turn_left", posture: "stand" });

    const walk = { state: state({ activity: "walk", speed_px: 231 }), now: 5, previous: "walk",
      previousElapsed: 1, lookUntil: 0, lookGaze: "front" as const, turn: "turn_right" };
    expect(nextClip(walk)).toEqual({ clip: "turn_right", posture: "stand" });

    // It is held for its whole authored length and not restarted or cut by a look; once done
    // the waiting look (or the activity) resumes.
    const midTurn = { ...stand, previous: "turn_left", previousElapsed: 0.2, turn: null };
    expect(nextClip(midTurn).clip).toBe("turn_left");
    expect(nextClip({ ...midTurn, previousElapsed: 1 }).clip).toBe("look_left_stand");
    expect(nextClip({ ...midTurn, lookUntil: 0, previousElapsed: 1 }).clip).toBe("stand_idle");
  });

  it("does not turn while sitting, lying, asleep or in a one-shot movement", () => {
    for (const activity of ["sit", "lie", "sleep"] as const) {
      const clip = nextClip({ state: state({ activity }), now: 5, previous: "stand_idle",
        previousElapsed: 60, lookUntil: 0, lookGaze: "front", turn: "turn_left" });
      expect(clip.clip, activity).not.toBe("turn_left");
    }
    // A one-shot still playing delays the turn; the posture transition comes first too.
    const busy = nextClip({ state: state({ activity: "stand" }), now: 5, previous: "shake",
      previousElapsed: 0.5, lookUntil: 0, lookGaze: "front", turn: "turn_left" });
    expect(busy.clip).not.toBe("turn_left");
    const transition = nextClip({ state: state({ activity: "stand" }), now: 5,
      previous: "sit_idle", previousElapsed: 60, lookUntil: 0, lookGaze: "front", turn: "turn_left" });
    expect(transition.clip).toBe("sit_to_stand");
  });
});
