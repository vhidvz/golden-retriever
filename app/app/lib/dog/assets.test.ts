import { describe, expect, it } from "vitest";
import { FrameCache, assetUrl } from "./assets";

describe("assetUrl", () => {
  it("builds the numbered frame URL", () => {
    expect(assetUrl("/dog", "g09", "walk", 7)).toBe("/dog/g09/walk/007.webp");
  });
});

describe("FrameCache", () => {
  it("evicts the least recently used frame under the cap", async () => {
    const cache = new FrameCache({ maxBytes: 4, load: async (url) => ({ url, bytes: 2 }) as never });
    await cache.get("a");
    await cache.get("b");
    await cache.get("a");
    await cache.get("c");
    expect(cache.has("b")).toBe(false);
    expect(cache.has("a")).toBe(true);
  });

  it("keeps a frame that does not fit out of the cache and rethrows its failure", async () => {
    const cache = new FrameCache({
      maxBytes: 4,
      load: async (url) => {
        if (url === "broken") throw new Error("missing");
        return { url, bytes: 2 } as never;
      },
    });
    await cache.get("a");
    await expect(cache.get("broken")).rejects.toThrow("missing");
    expect(cache.has("broken")).toBe(false);
    // A failed frame is not remembered: the next request tries the loader again.
    await expect(cache.get("broken")).rejects.toThrow("missing");
    expect(cache.peek("a")).toBeDefined();
  });
});
