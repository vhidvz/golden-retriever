import { describe, expect, it } from "vitest";
import { ManifestError, chooseSet, clipByName, parseManifest } from "./manifest";
import { FIXTURE, SET_G00, SET_G09 } from "./__fixtures__/manifest";

describe("parseManifest", () => {
  it("accepts the fixture and returns both sets", () => {
    const manifest = parseManifest(FIXTURE);
    expect(manifest.sets.map((s) => s.id)).toEqual(["g00", "g09"]);
  });

  it("rejects an unknown version with a message that names it", () => {
    expect(() => parseManifest({ version: 2, sets: [] })).toThrow(ManifestError);
    expect(() => parseManifest({ version: 2, sets: [] })).toThrow(/version 2/);
  });

  it("rejects a clip without a frame count or posture", () => {
    expect(() => parseManifest({ version: 1, sets: [{ ...SET_G09,
      clips: [{ name: "walk", fps: 30 }] }] })).toThrow(/frames/);
  });
});

describe("chooseSet", () => {
  it("picks the nearest growth point inside the tolerance", () => {
    expect(chooseSet(FIXTURE, 0.0).id).toBe("g00");
    expect(chooseSet(FIXTURE, 0.9).id).toBe("g09");
  });

  it("prefers a complete set over a closer incomplete one", () => {
    const set = { ...SET_G09, id: "g09", growth: 0.5, complete: false };
    const manifest = { version: 1 as const, sets: [SET_G00, set] };
    expect(chooseSet(manifest, 0.5).id).toBe("g00");
  });

  it("falls back to the nearest set outside the tolerance rather than throwing", () => {
    expect(chooseSet(FIXTURE, 0.45).id).toBe("g09"); // both sets are 0.45 away; newer wins
  });

  it("chooses the old-age set only in the mature stage and keeps the adult set otherwise", () => {
    const old = { ...SET_G09, id: "g100-old", old: true };
    const manifest = { version: 1 as const, sets: [SET_G00, SET_G09, old] };
    expect(chooseSet(manifest, 1.0, false).id).toBe("g09");
    expect(chooseSet(manifest, 1.0, true).id).toBe("g100-old");
  });
});

describe("clipByName", () => {
  it("returns the clip or undefined", () => {
    expect(clipByName(SET_G09, "walk")?.fps).toBe(30);
    expect(clipByName(SET_G09, "missing")).toBeUndefined();
  });
});
