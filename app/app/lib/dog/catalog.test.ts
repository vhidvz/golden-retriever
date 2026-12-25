import { describe, expect, it } from "vitest";
import { ACTIVITIES, CLIPS, baseClip, lookClip, transitionClip } from "./catalog";

describe("catalog", () => {
  it("covers exactly the core's 20 activities", () => {
    expect([...ACTIVITIES].sort()).toEqual([
      "drink", "eat", "greet", "groom", "invite", "lie", "play_bow", "roll", "scratch",
      "seek_attention", "shake", "sit", "sleep", "sniff", "stand", "stretch", "tail_chase",
      "walk", "yawn", "zoomies",
    ].sort());
  });

  it("maps the variants the core uses", () => {
    expect(baseClip("walk", 1, "stand")).toBe("trot");
    expect(baseClip("walk", 2, "stand")).toBe("walk_sniff");
    expect(baseClip("walk", 0, "stand")).toBe("walk");
    expect(baseClip("scratch", 1, "sit")).toBe("scratch_r");
    expect(baseClip("sniff", 0, "stand")).toBe("sniff_ground");
    expect(baseClip("sleep", 0, "lie")).toBe("sleep_side");
  });

  it("has a spec for every clip a mapping can return", () => {
    for (const activity of ACTIVITIES) {
      for (const variant of [0, 1, 2]) {
        for (const posture of ["stand", "sit", "lie"] as const) {
          const name = baseClip(activity, variant, posture);
          expect(CLIPS[name], `${activity}/${variant}/${posture} -> ${name}`).toBeDefined();
        }
      }
    }
    for (const gaze of ["front", "left", "right", "up", "down"] as const) {
      for (const posture of ["stand", "sit", "lie"] as const) {
        expect(CLIPS[lookClip(gaze, posture)]).toBeDefined();
      }
    }
  });

  it("names transitions only where the bake will have them", () => {
    expect(transitionClip("stand", "sit")).toBe("stand_to_sit");
    expect(transitionClip("sit", "sit")).toBeNull();
    expect(transitionClip("sleep_side", "sleep_curl")).toBeNull();
  });

  it("defines the two drawn turns as short standing one-shots", () => {
    for (const name of ["turn_left", "turn_right"] as const) {
      const clip = CLIPS[name]!;
      expect(clip, name).toBeDefined();
      expect(clip.posture, name).toBe("stand");
      expect(clip.gaze, name).toBe("front");
      expect(clip.loop, name).toBe(false);
      expect(clip.fps, name).toBe(30);
      expect(clip.ground_speed, name).toBeNull();
      expect(clip.seconds, name).toBeGreaterThanOrEqual(0.8);
      expect(clip.seconds, name).toBeLessThanOrEqual(1.0);
    }
  });
});
