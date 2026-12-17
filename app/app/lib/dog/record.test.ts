import { describe, expect, it } from "vitest";
import { CLIPS, type ClipSpec } from "./catalog";
import { recordAll, recordClip, type PoseClip, type PosesFile } from "./record";

function spec(name: string): ClipSpec {
  const found = CLIPS[name];
  if (!found) throw new Error(`the catalog is missing ${name}`);
  return found;
}

function first(file: PosesFile): PoseClip {
  const clip = file.clips[0];
  if (!clip) throw new Error("the recorded file has no clip");
  return clip;
}

describe("recorder", () => {
  it("records a clip deterministically, with a stable SHA-256 hash", () => {
    const a = recordClip("walk", 1);
    const b = recordClip("walk", 1);
    expect(JSON.stringify(a)).toBe(JSON.stringify(b));
    expect(first(a).pose_hash).toBe(first(b).pose_hash);
    expect(first(a).pose_hash).toMatch(/^[0-9a-f]{64}$/);
  });

  it("uses the catalog's frame-count rule", () => {
    const walk = spec("walk");
    const clip = first(recordClip("walk", 1));
    expect(clip.frames.length).toBe(Math.round(walk.seconds * walk.fps));
    expect(clip.frames.length).toBe(41);
  });

  it("copies the clip's catalog metadata", () => {
    const walk = spec("walk");
    const clip = first(recordClip("walk", 1));
    expect(clip.posture).toBe(walk.posture);
    expect(clip.gaze).toBe(walk.gaze);
    expect(clip.loop).toBe(walk.loop);
    expect(clip.ground_speed).toBe(walk.ground_speed);
    expect(clip).toMatchObject({
      name: "walk",
      posture: "stand",
      gaze: "front",
      loop: true,
      ground_speed: 0.55,
      fps: 30,
    });
  });

  it("stores the file version and growth", () => {
    const file = recordClip("walk", 0.5);
    expect(file.version).toBe(1);
    expect(file.growth).toBe(0.5);
    expect(file.fps).toBe(spec("walk").fps);
  });

  it("records every catalog clip in catalog order with distinct hashes", () => {
    const file = recordAll(1);
    expect(file.clips.map((clip) => clip.name)).toEqual(Object.keys(CLIPS));
    const hashes = new Set(file.clips.map((clip) => clip.pose_hash));
    expect(hashes.size).toBe(file.clips.length);
    expect(first(recordAll(1)).pose_hash).toBe(first(file).pose_hash);
  });

  it("gives different clips different hashes and the same clip the same hash", () => {
    const walk = first(recordClip("walk", 1)).pose_hash;
    const stand = first(recordClip("stand_idle", 1)).pose_hash;
    expect(walk).not.toBe(stand);
    expect(first(recordClip("walk", 1)).pose_hash).toBe(walk);
  });

  it("records no lower-joint channels for a standing clip", () => {
    const clip = first(recordClip("stand_idle", 1));
    const lower = [
      "frontLLower", "frontRLower", "frontLPaw", "frontRPaw",
      "hindLLower", "hindRLower", "hindLFoot", "hindRFoot", "hindLPaw", "hindRPaw",
    ];
    for (const frame of clip.frames) {
      for (const channel of lower) {
        expect(channel in frame, `stand_idle carries ${channel}`).toBe(false);
      }
    }
  });

  it("records the lower-joint channels for a sitting clip", () => {
    const clip = first(recordClip("sit_idle", 1));
    const frame = clip.frames[0];
    if (!frame) throw new Error("the recorded sit clip has no frame");
    expect(frame.hindLLower).toBeCloseTo(-85);
    expect(frame.hindLFoot).toBeCloseTo(130);
  });

  it("records the sampler's own frame rate for a 60 fps clip", () => {
    const shake = spec("shake");
    const clip = first(recordClip("shake", 1));
    expect(clip.fps).toBe(60);
    expect(clip.frames.length).toBe(Math.round(shake.seconds * 60));
    expect(clip.frames.length).toBe(120);
  });
});
