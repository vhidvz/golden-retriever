import { describe, expect, it } from "vitest";
import { CLIPS } from "./catalog";
import { DogEngine } from "./engine";
import type { StateMsg } from "../api";
import { state } from "./__fixtures__/state";

describe("DogEngine", () => {
  it("is deterministic for the same state, seed and events", () => {
    const run = () => {
      const engine = new DogEngine({ seed: 7 });
      const out = [];
      for (let i = 0; i < 30; i++) {
        out.push(engine.advance(1 / 30, state({ activity: "walk", speed_px: 231,
          x_frac: i / 30 }), []).clip);
      }
      return out;
    };
    expect(run()).toEqual(run());
  });

  it("resumes an activity already in progress instead of restarting it", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "walk", started: 996, planned_secs: 10, speed_px: 231 });
    const shot = engine.advance(1 / 30, s, []);
    expect(shot.clipElapsed).toBeGreaterThan(3.5);
    expect(shot.clipElapsed).toBeLessThanOrEqual(4.1);
  });

  it("resumes a sit into its idle instead of a posture transition", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "sit", started: 997, planned_secs: 10 });
    const shot = engine.advance(1 / 30, s, []);
    expect(shot.clip).toBe("sit_idle");
    expect(shot.clip).not.toBe("stand_to_sit");
  });

  it("clamps a huge dt so a sleep-resume does not fast-forward the clip", () => {
    const engine = new DogEngine({ seed: 1 });
    engine.advance(1 / 30, state({ activity: "sit" }), []);
    const shot = engine.advance(600, state({ activity: "sit" }), []);
    expect(shot.clipElapsed).toBeLessThan(1);
  });

  it("turns a look event into a look clip for its duration", () => {
    const engine = new DogEngine({ seed: 1 });
    engine.advance(1 / 30, state({ activity: "stand" }), []);
    const shot = engine.advance(1 / 30, state({ activity: "stand" }),
      [{ name: "look", args: { at: "you", secs: 2 } }]);
    expect(shot.clip).toBe("look_front_stand");
    const later = engine.advance(3, state({ activity: "stand" }), []);
    expect(later.clip).toBe("stand_idle");
  });

  it("plays the small ear-drop look for a down event", () => {
    const engine = new DogEngine({ seed: 1 });
    engine.advance(1 / 30, state({ activity: "stand" }), []);
    const shot = engine.advance(1 / 30, state({ activity: "stand" }), [{ name: "look", args: { at: "down", secs: 1.5 } }]);
    expect(shot.clip).toBe("look_down_stand");
  });

  it("picks a sound look's side from the core's per-instance seed", () => {
    const left = new DogEngine({ seed: 1, clock: () => 1_000 });
    left.advance(1 / 30, state({ activity: "stand", seed: 1 }), []);
    const leftShot = left.advance(1 / 30, state({ activity: "stand", seed: 1 }),
      [{ name: "look", args: { at: "sound", secs: 2 } }]);
    expect(leftShot.clip).toBe("look_left_stand");

    const right = new DogEngine({ seed: 1, clock: () => 1_000 });
    right.advance(1 / 30, state({ activity: "stand", seed: 2 }), []);
    const rightShot = right.advance(1 / 30, state({ activity: "stand", seed: 2 }),
      [{ name: "look", args: { at: "sound", secs: 2 } }]);
    expect(rightShot.clip).toBe("look_right_stand");
  });

  it("mirrors when the core says he faces left", () => {
    const engine = new DogEngine({ seed: 1 });
    expect(engine.advance(1 / 30, state({ facing: -1 }), []).mirrored).toBe(true);
  });

  it("restarts a short scratch clip across the activity", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "scratch", variant: 0, started: 999.9, planned_secs: 5 });
    const first = engine.advance(0.02, s, []);
    expect(first.clip).toBe("scratch_l");
    expect(first.clipElapsed).toBeCloseTo(0.12, 2);
    // 0.22 s into a 5 s scratch: the 0.175 s clip has wrapped and started again.
    const second = engine.advance(0.1, s, []);
    expect(second.clip).toBe("scratch_l");
    expect(second.clipElapsed).toBeLessThan(first.clipElapsed);
    expect(second.clipElapsed).toBeCloseTo(0.045, 2);
  });

  it("restarts a tail-chase turn across an activity longer than its clip", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "tail_chase", variant: 0, started: 999.1, planned_secs: 3 });
    const first = engine.advance(0.02, s, []);
    expect(first.clip).toBe("tail_chase");
    expect(first.clipElapsed).toBeCloseTo(0.92, 2);
    // 1.12 s into a 3 s tail chase: the 1.0 s turn has wrapped and starts a new one.
    const second = engine.advance(0.2, s, []);
    expect(second.clip).toBe("tail_chase");
    expect(second.clipElapsed).toBeLessThan(first.clipElapsed);
    expect(second.clipElapsed).toBeCloseTo(0.12, 2);
  });

  it("spreads a one-shot stretch across the activity's planned length", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "stretch", started: 997.52, planned_secs: 5 });
    const first = engine.advance(0.02, s, []);
    expect(first.clip).toBe("stretch");
    // Half of a 5 s stretch maps to half of the clip's 3 s.
    expect(first.clipElapsed).toBeCloseTo(1.5, 2);
    const later = engine.advance(1, s, []);
    expect(later.clipElapsed).toBeCloseTo(2.1, 2);
  });

  it("settles a long greeting into standing instead of freezing on the last frame", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "greet", variant: 0, started: 999.5, planned_secs: 9 });
    const first = engine.advance(0.02, s, []);
    expect(first.clip).toBe("greet");
    // Watch the greeting play; past the greet clip's 3 s the selector settles him into idle.
    let shot = first;
    for (let i = 0; i < 16; i++) shot = engine.advance(0.25, s, []);
    expect(shot.clip).toBe("stand_idle");
  });

  it("turns invite variant 2 once, then continues as invite", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    const s = state({ activity: "invite", variant: 2, started: 999, planned_secs: 5 });
    expect(engine.advance(0.02, s, []).clip).toBe("invite_turn");
    // Past the turn's 2.4 s the selector continues as variant 0's invitation.
    expect(engine.advance(2, s, []).clip).toBe("invite");
  });

  it("keeps the locomotion rate near one at the core's walk speed", () => {
    const engine = new DogEngine({ seed: 1 });
    const s = state({ activity: "walk", variant: 0, speed_px: 231, size_px: 420, scale: 1 });
    const first = engine.advance(0.1, s, []);
    const second = engine.advance(0.1, s, []);
    expect(second.clipElapsed - first.clipElapsed).toBeCloseTo(0.1, 1);
  });

  it("repeats only the held part of a clip, and lifts his head before he moves on", () => {
    const engine = new DogEngine({ seed: 1 });
    const eating = state({ activity: "eat" });
    engine.advance(1 / 30, state({ activity: "stand" }), []);
    const [from, until] = CLIPS.eat!.hold!;
    let shot = engine.advance(1 / 30, eating, []);
    expect(shot.clip).toBe("eat");
    expect(shot.clipElapsed).toBeLessThan(0.1);
    for (let i = 0; i < 300; i += 1) {
      shot = engine.advance(1 / 30, eating, []);
      if (i > 60) {
        expect(shot.clipElapsed).toBeGreaterThanOrEqual(from - 0.05);
        expect(shot.clipElapsed).toBeLessThan(until);
      }
    }
    // The bowl is empty: the head comes up first, then he stands.
    let ticks = 0;
    do {
      shot = engine.advance(1 / 30, state({ activity: "stand" }), []);
      ticks += 1;
      if (shot.clip === "eat") expect(shot.clipElapsed).toBeGreaterThanOrEqual(until);
    } while (shot.clip === "eat" && ticks < 100);
    expect(shot.clip).toBe("stand_idle");
    expect(ticks / 30).toBeCloseTo(CLIPS.eat!.seconds - until, 0);
  });

  it("turns back from where he is when he is called back while leaving", () => {
    const engine = new DogEngine({ seed: 1 });
    const eating = state({ activity: "eat" });
    engine.advance(1 / 30, eating, []);
    for (let i = 0; i < 60; i += 1) engine.advance(1 / 30, eating, []);
    engine.advance(1 / 30, state({ activity: "stand" }), []);
    engine.advance(0.2, state({ activity: "stand" }), []);
    const shot = engine.advance(1 / 30, eating, []);
    expect(shot.clip).toBe("eat");
    expect(shot.clipElapsed).toBeLessThan(CLIPS.eat!.hold![0]);
  });

  it("does not jump when the same resting activity begins again", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    let before = 0;
    for (let i = 0; i < 90; i += 1) {
      before = engine.advance(1 / 30, state({ activity: "stand", started: 999 }), []).clipElapsed;
    }
    const shot = engine.advance(1 / 30, state({ activity: "stand", started: 1_003 }), []);
    expect(shot.clipElapsed - before).toBeCloseTo(1 / 30, 3);
  });

  it("plays a stretch from its beginning when he first had to stand up", () => {
    const engine = new DogEngine({ seed: 1, clock: () => 1_000 });
    for (let i = 0; i < 5; i += 1) engine.advance(1 / 30, state({ activity: "sit", started: 990 }), []);
    const s = state({ activity: "stretch", started: 1_000.2, planned_secs: 6 });
    let shot = engine.advance(1 / 30, s, []);
    expect(shot.clip).toBe("sit_to_stand");
    for (let i = 0; i < 90 && shot.clip !== "stretch"; i += 1) shot = engine.advance(1 / 30, s, []);
    expect(shot.clip).toBe("stretch");
    expect(shot.clipElapsed).toBeLessThan(0.1);
  });

  it("finishes a movement he is in the middle of, a little faster, before the next one", () => {
    let now = 1_000;
    const engine = new DogEngine({ clock: () => now });
    const greeting = state({ activity: "greet", variant: 1, started: now, planned_secs: 8 });
    const play = (secs: number, what: StateMsg) => {
      const shots = [];
      for (let t = 0; t < secs; t += 0.05) {
        now += 0.05;
        shots.push(engine.advance(0.05, what, []));
      }
      return shots;
    };
    play(6, greeting);
    const { seconds } = CLIPS.greet_turn!;
    const after = play(3, state({ activity: "sniff", variant: 0, started: now, planned_secs: 6 }));
    const changed = after.findIndex((shot) => shot.clip !== "greet_turn");
    expect(changed).toBeGreaterThan(0);
    // He was three quarters through; the last second takes less than that, and nothing is skipped.
    expect(changed * 0.05).toBeLessThan(0.8);
    const steps = after.slice(0, changed).map((shot) => shot.clipElapsed);
    for (let i = 1; i < steps.length; i += 1) expect(steps[i]! - steps[i - 1]!).toBeLessThan(0.15);
    expect(after[changed]!.fadeFromElapsed).toBeGreaterThan(seconds - 0.1);
  });

  it("finishes a greeting before the next greeting begins", () => {
    let now = 1_000;
    const engine = new DogEngine({ clock: () => now });
    engine.advance(0.05, state({ activity: "greet", variant: 0, started: now, planned_secs: 6 }), []);
    now += 1.5;
    for (let t = 0; t < 1.5; t += 0.05) engine.advance(0.05, state({ activity: "greet", variant: 0, started: 1_000, planned_secs: 6 }), []);
    const shot = engine.advance(0.05, state({ activity: "greet", variant: 1, started: now, planned_secs: 8 }), []);
    expect(shot.clip).toBe("greet");
  });
});
