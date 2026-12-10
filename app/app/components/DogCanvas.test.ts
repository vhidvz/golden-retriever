import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, mount } from "@vue/test-utils";
import DogCanvas from "./DogCanvas.vue";
import type { LifeStatus } from "~/lib/api";
import { FIXTURE } from "~/lib/dog/__fixtures__/manifest";
import { state } from "~/lib/dog/__fixtures__/state";

// The component talks to the core only through the two Tauri modules; these mocks stand in
// for the IPC bridge. The pictures are stubbed at `fetch` and `createImageBitmap`, so the
// real plan, cache and engine run.

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ Channel: class {}, invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

const STATUS: LifeStatus = {
  state: state(),
  needs: { fatigue: 0.1, hunger: 0.2, thirst: 0.3, boredom: 0.4, social: 0.5, itch: 0.6, stiffness: 0.7 },
  asleep_by_user: false,
  data_dir: "",
};

/** A picture bitmap stand-in; the cache only reads its decoded size. */
const BITMAP = { width: 1075, height: 974 };

/** A recording stand-in for the 2d context, so the real drawing path can run headlessly. */
function fakeContext() {
  return {
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 0,
    globalAlpha: 1,
    setTransform: vi.fn(),
    clearRect: vi.fn(),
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
    drawImage: vi.fn(),
  };
}

function jsonResponse(body: unknown): Response {
  return { ok: true, status: 200, json: async () => body } as unknown as Response;
}

function blobResponse(): Response {
  return {
    ok: true,
    status: 200,
    blob: async () => new Blob(),
  } as unknown as Response;
}

const FRAME_ID = 777;

const realDpr = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");
const realRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
const realCancel = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
const realWidth = window.innerWidth;
const realHeight = window.innerHeight;

let frames: FrameRequestCallback[] = [];
let cancelled: number[] = [];
let contextSpy: ReturnType<typeof vi.spyOn> | null = null;
let fetchMock: ReturnType<typeof vi.fn>;
let bitmapMock: ReturnType<typeof vi.fn>;
let warnSpy: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  vi.resetAllMocks();
  tauri.invoke.mockImplementation((command: string) => {
    if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
    if (command === "dog_assets_base") return Promise.resolve("/dog");
    return Promise.reject(new Error(`unknown command ${command}`));
  });
  tauri.listen.mockImplementation(async () => vi.fn());

  fetchMock = vi.fn((url: string) =>
    Promise.resolve(url.endsWith("/manifest.json") ? jsonResponse(FIXTURE) : blobResponse()),
  );
  vi.stubGlobal("fetch", fetchMock);
  bitmapMock = vi.fn(async () => BITMAP);
  vi.stubGlobal("createImageBitmap", bitmapMock);
  warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

  frames = [];
  cancelled = [];
  Object.defineProperty(window, "requestAnimationFrame", {
    configurable: true,
    value: (cb: FrameRequestCallback) => {
      frames.push(cb);
      return FRAME_ID;
    },
  });
  Object.defineProperty(window, "cancelAnimationFrame", {
    configurable: true,
    value: (id: number) => {
      cancelled.push(id);
    },
  });
  Object.defineProperty(window, "devicePixelRatio", { configurable: true, value: 2 });
  window.innerWidth = 800;
  window.innerHeight = 500;
});

afterEach(() => {
  contextSpy?.mockRestore();
  contextSpy = null;
  warnSpy.mockRestore();
  vi.unstubAllGlobals();
  if (realDpr) Object.defineProperty(window, "devicePixelRatio", realDpr);
  if (realRaf) Object.defineProperty(window, "requestAnimationFrame", realRaf);
  if (realCancel) Object.defineProperty(window, "cancelAnimationFrame", realCancel);
  window.innerWidth = realWidth;
  window.innerHeight = realHeight;
});

/** The frame the loop is waiting on: the newest scheduled callback. */
function nextFrame(): FrameRequestCallback {
  return frames[frames.length - 1]!;
}

/** A listener registered on the component, found by its event name. */
function listener(name: string): (event: { payload: unknown }) => void {
  const call = tauri.listen.mock.calls.find(([event]) => event === name);
  if (!call) throw new Error(`no ${name} listener`);
  return call[1] as (event: { payload: unknown }) => void;
}

describe("DogCanvas", () => {
  it("sizes the canvas in device pixels and follows window resizes", async () => {
    const wrapper = mount(DogCanvas);
    await flushPromises();

    const canvas = wrapper.find("canvas").element as HTMLCanvasElement;
    expect(canvas.width).toBe(1600);
    expect(canvas.height).toBe(1000);

    window.innerWidth = 1000;
    window.innerHeight = 600;
    window.dispatchEvent(new Event("resize"));
    expect(canvas.width).toBe(2000);
    expect(canvas.height).toBe(1200);

    wrapper.unmount();
  });

  it("draws the baked frame once its picture is decoded", async () => {
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    // The first frame finds the manifest but not the picture: it falls back to the vector
    // body while the load is in flight.
    nextFrame()(performance.now());
    await flushPromises();
    expect(fetchMock).toHaveBeenCalledWith("/dog/g09/stand_idle/000.webp");

    // The decoded picture is drawn on the next frame, at the bake's scale.
    nextFrame()(performance.now() + 16);
    expect(context.drawImage).toHaveBeenCalled();
    const call = context.drawImage.mock.calls[0]!;
    expect(call[0]).toBe(BITMAP);
    expect(call[4]).toBeCloseTo((FIXTURE.sets[1]!.frame.height * 420) / FIXTURE.sets[1]!.bake_height_px);

    wrapper.unmount();
  });

  it("keeps drawing the vector body and warns once when a frame is missing", async () => {
    fetchMock.mockImplementation((url: string) =>
      url.endsWith("/manifest.json")
        ? Promise.resolve(jsonResponse(FIXTURE))
        : Promise.reject(new Error("missing frame")),
    );
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    nextFrame()(performance.now());
    await flushPromises();
    nextFrame()(performance.now() + 16);
    await flushPromises();

    expect(context.drawImage).not.toHaveBeenCalled();
    expect(context.ellipse).toHaveBeenCalled();
    expect(warnSpy).toHaveBeenCalledTimes(1);
    expect(String(warnSpy.mock.calls[0]![0])).toContain("cannot load");

    wrapper.unmount();
  });

  it("keeps the last drawn frame when the next clip's picture is missing", async () => {
    fetchMock.mockImplementation((url: string) => {
      if (url.endsWith("/manifest.json")) return Promise.resolve(jsonResponse(FIXTURE));
      if (url.includes("/walk/")) return Promise.reject(new Error("not baked"));
      return Promise.resolve(blobResponse());
    });
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    // Load and draw the idle frame.
    nextFrame()(performance.now());
    await flushPromises();
    nextFrame()(performance.now() + 16);
    expect(context.drawImage).toHaveBeenCalledTimes(1);
    const first = context.drawImage.mock.calls[0]![0];
    expect(first).toBe(BITMAP);

    // Walking needs a frame that is not baked: the idle picture stays on screen.
    listener("buddy-state")({ payload: state({ activity: "walk", speed_px: 120 }) });
    nextFrame()(performance.now() + 32);
    await flushPromises();
    expect(context.drawImage).toHaveBeenCalledTimes(2);
    expect(context.drawImage.mock.calls[1]![0]).toBe(first);
    expect(warnSpy).toHaveBeenCalledTimes(1);

    wrapper.unmount();
  });

  it("draws at most 15 fps while he is asleep", async () => {
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    const start = performance.now();
    nextFrame()(start);
    expect(context.clearRect).toHaveBeenCalledTimes(1);

    listener("buddy-state")({ payload: state({ activity: "sleep" }) });
    context.clearRect.mockClear();
    nextFrame()(start + 16);
    expect(context.clearRect).not.toHaveBeenCalled();
    nextFrame()(start + 70);
    expect(context.clearRect).toHaveBeenCalledTimes(1);

    wrapper.unmount();
  });

  it("queues a buddy-event payload and never throws on it", async () => {
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    const onEvent = listener("buddy-event");
    expect(() =>
      onEvent({ payload: { name: "vocalize", args: { kind: "bark", intensity: 0.8 } } }),
    ).not.toThrow();
    expect(() => nextFrame()(performance.now())).not.toThrow();

    wrapper.unmount();
  });

  it("unmounts cleanly: unlistens both events and cancels the frame", async () => {
    const unlisten = vi.fn();
    tauri.listen.mockResolvedValue(unlisten);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    expect(tauri.listen).toHaveBeenCalledTimes(2);
    wrapper.unmount();
    expect(unlisten).toHaveBeenCalledTimes(2);
    expect(cancelled).toContain(FRAME_ID);
  });
});
