import { describe, expect, it, vi } from "vitest";
import { drawVectorDog } from "./vector";
import { state } from "./__fixtures__/state";

/** A recording stand-in for the 2d context, as in the overlay page test. */
function fakeContext() {
  return {
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 0,
    save: vi.fn(),
    restore: vi.fn(),
    translate: vi.fn(),
    scale: vi.fn(),
    rotate: vi.fn(),
    beginPath: vi.fn(),
    roundRect: vi.fn(),
    ellipse: vi.fn(),
    fill: vi.fn(),
    stroke: vi.fn(),
    fillRect: vi.fn(),
    arc: vi.fn(),
  };
}

describe("drawVectorDog", () => {
  it("draws a body for a visible state and leaves the hidden guard to the caller", () => {
    const ctx = fakeContext();
    drawVectorDog(ctx as unknown as CanvasRenderingContext2D, state({ hidden: false }), 0, 400, 800, 500);

    // The body is placed at the given spot on the ground line (the window height less 4).
    expect(ctx.save).toHaveBeenCalled();
    expect(ctx.translate).toHaveBeenCalledWith(400, 500 - 2 - 0.042 * 420);
    expect(ctx.scale).toHaveBeenCalledWith(1, 1);
    expect(ctx.ellipse).toHaveBeenCalled();
    expect(ctx.fill).toHaveBeenCalled();
    expect(ctx.stroke).toHaveBeenCalled();
    expect(ctx.restore).toHaveBeenCalled();

    // Hidden is handled by the caller; the function still draws when called. The caller test
    // (overlay) proves the hidden path clears without drawing.
    ctx.fill.mockClear();
    drawVectorDog(ctx as unknown as CanvasRenderingContext2D, state({ hidden: true }), 0, 400, 800, 500);
    expect(ctx.fill).toHaveBeenCalled();
  });
});
