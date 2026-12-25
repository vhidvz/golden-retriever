import { describe, expect, it } from "vitest";
import type { Manifest, Shot } from "./types";
import { SET_G00, SET_G09 } from "./__fixtures__/manifest";
import { state } from "./__fixtures__/state";
import { CLIPS } from "./catalog";
import { framesAhead, planDraw, setFor } from "./plan";

const SHOT: Shot = {
  clip: "stand_idle",
  posture: "stand",
  clipElapsed: 0,
  fadeFrom: null,
  fadeFromElapsed: 0,
  fade: 0,
  mirrored: false,
};

const base = {
  state: state({ size_px: 420, scale: 1 }),
  shot: SHOT,
  set: SET_G09,
  previousSet: null,
  previousShot: null,
  width: 800,
  height: 500,
  shownX: 400,
};

describe("planDraw", () => {
  it("places the paws on the ground line and scales from the bake height", () => {
    const frames = planDraw({
      state: state({ size_px: 420, scale: 1 }),
      shot: SHOT,
      set: SET_G09,
      previousSet: null,
      previousShot: null,
      width: 800,
      height: 500,
      shownX: 400,
    });
    expect(frames).toHaveLength(1);
    expect(frames[0]!.dh).toBeCloseTo((SET_G09.frame.height * 420) / SET_G09.bake_height_px);
    expect(frames[0]!.dy + frames[0]!.dh * SET_G09.ground).toBeCloseTo(500 - 2 - 0.042 * 420);
  });

  it("mirrors when the shot faces left and does not move the anchor", () => {
    const frames = planDraw({ ...base, shot: { ...SHOT, mirrored: true }, shownX: 400 });
    expect(frames[0]!.mirrored).toBe(true);
    expect(frames[0]!.dx + frames[0]!.dw / 2).toBeCloseTo(400);
  });

  it("takes the facing from the shot rather than the state", () => {
    // The engine holds the old side in Shot.mirrored while a drawn turn clip plays, even
    // though the state already names the new facing.
    const held = planDraw({ ...base, state: state({ facing: -1 }), shot: { ...SHOT, mirrored: false } });
    expect(held[0]!.mirrored).toBe(false);
  });

  it("keeps each faded shot's own facing through a crossfade", () => {
    const frames = planDraw({
      ...base,
      state: state({ facing: -1 }),
      shot: { ...SHOT, mirrored: true, fade: 0.4 },
      previousSet: SET_G09,
      previousShot: { ...SHOT, mirrored: false },
    });
    expect(frames).toHaveLength(2);
    expect(frames[0]!.mirrored).toBe(true);
    expect(frames[1]!.mirrored).toBe(false);
  });

  it("draws the previous set behind the new one during a growth change", () => {
    const frames = planDraw({
      ...base,
      previousSet: SET_G00,
      previousShot: SHOT,
      shot: { ...SHOT, fade: 0.4 },
    });
    expect(frames).toHaveLength(2);
    expect(frames[1]!.alpha).toBeCloseTo(0.4);
  });

  it("scales a 600 px dog from the same bake", () => {
    const frames = planDraw({ ...base, state: state({ size_px: 600, scale: 1 }), shownX: 400 });
    expect(frames[0]!.dh).toBeCloseTo((SET_G09.frame.height * 600) / SET_G09.bake_height_px);
  });

  it("returns no frames for a clip the set does not have", () => {
    const frames = planDraw({ ...base, shot: { ...SHOT, clip: "gallop" } });
    expect(frames).toEqual([]);
  });

  it("wraps a loop's frame and clamps a one-shot to its last frame", () => {
    const walk = { ...SHOT, clip: "walk" };
    const loop = planDraw({ ...base, shot: { ...walk, clipElapsed: 41 / 30 } });
    expect(loop[0]!.url).toMatch(/\/000\.webp$/);

    const oneShot: Shot = { ...SHOT, clip: "greet" };
    const set = {
      ...SET_G09,
      clips: [
        ...SET_G09.clips,
        {
          name: "greet",
          posture: "stand" as const,
          fps: 30,
          frames: 3,
          loop: false,
          gaze: "front" as const,
          ground_speed: null,
          pose_hash: "2".repeat(64),
        },
      ],
    };
    const clamped = planDraw({ ...base, set, shot: { ...oneShot, clipElapsed: 10 } });
    expect(clamped[0]!.url).toMatch(/\/002\.webp$/);
  });
});

describe("setFor", () => {
  const manifest: Manifest = {
    version: 1,
    sets: [SET_G00, { ...SET_G00, id: "g0125", growth: 0.125 }, SET_G09],
  };

  it("keeps the current set while growth stays within the tolerance", () => {
    expect(setFor(manifest, 0.07, SET_G00).id).toBe("g00");
  });

  it("switches to the nearest set once growth leaves the tolerance", () => {
    expect(setFor(manifest, 0.1, SET_G00).id).toBe("g0125");
  });

  it("chooses the nearest set when there is no previous set", () => {
    expect(setFor(manifest, 0.9, null).id).toBe("g09");
  });

  it("switches to the old-age set only when the mature flag is on", () => {
    const old = { ...SET_G09, id: "g100-old", old: true };
    const withOld: Manifest = { version: 1, sets: [SET_G00, SET_G09, old] };
    expect(setFor(withOld, 1.0, SET_G09, false).id).toBe("g09");
    expect(setFor(withOld, 1.0, SET_G09, true).id).toBe("g100-old");
    expect(setFor(withOld, 1.0, old, false).id).toBe("g09");
  });
});

describe("framesAhead", () => {
  const set = SET_G09;
  const names = (urls: string[]) => urls.map((url) => url.split("/").pop());

  it("names the next frames of a loop, round its end", () => {
    const clip = set.clips.find((item) => item.name === "stand_idle")!;
    const last = (clip.frames - 1 + 0.5) / clip.fps;
    const ahead = framesAhead(set, { ...SHOT, clip: "stand_idle", clipElapsed: last }, 3);
    expect(names(ahead)).toEqual(["000.webp", "001.webp", "002.webp"]);
  });

  it("names both ways on at the end of a hold: round again, and out", () => {
    const [from, until] = CLIPS.lie_chin!.hold!;
    const held = { ...set, clips: [{ ...set.clips[0]!, name: "lie_chin", fps: 15, frames: 200, loop: true }] };
    const ahead = framesAhead(held, { ...SHOT, clip: "lie_chin", clipElapsed: until - 0.5 / 15 }, 1);
    const frame = (secs: number) => `${String(Math.floor(secs * 15)).padStart(3, "0")}.webp`;
    expect(names(ahead)).toEqual([frame(until + 0.5 / 15), frame(from + 0.5 / 15)]);
  });

  it("asks for nothing when the set lacks the clip", () => {
    expect(framesAhead(set, { ...SHOT, clip: "no_such_clip" })).toEqual([]);
  });
});
