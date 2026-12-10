import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import App from "~/app.vue";
import type { LifeStatus, StateMsg } from "~/lib/api";

// The overlay talks to the core only through the two Tauri modules; these mocks stand in
// for the IPC bridge, so the test proves the page's wiring and lifecycle, not Tauri. The
// generated client uses the real modules.
const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ Channel: class {}, invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

/** A complete StateMsg, so the drawing path never reads an absent field. */
function state(overrides: Partial<StateMsg> = {}): StateMsg {
  return {
    name: "Rex",
    activity: "walk",
    variant: 1,
    intensity: 0.5,
    started: 0,
    planned_secs: 0,
    seed: 1,
    x_frac: 0.5,
    speed_px: 120,
    facing: 1,
    hidden: false,
    privacy: false,
    quiet: false,
    growth: 0.5,
    scale: 1,
    stage: "adult",
    age_days: 365,
    size_px: 40,
    valence: 0.4,
    arousal: 0.3,
    sleepiness: 0.2,
    confusion: 0,
    being_dragged: false,
    ducked: false,
    user_here: true,
    food_out: false,
    water_out: false,
    load: 0,
    ...overrides,
  };
}

const STATUS: LifeStatus = {
  state: state(),
  needs: { fatigue: 0.1, hunger: 0.2, thirst: 0.3, boredom: 0.4, social: 0.5, itch: 0.6, stiffness: 0.7 },
  asleep_by_user: false,
  data_dir: "",
};

/** A promise whose settlement the test controls, for a listener that resolves late. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** A recording stand-in for the 2d context, so the real drawing path can run headlessly. */
function fakeContext() {
  return {
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 0,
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
  };
}

/** The id the stubbed requestAnimationFrame returns, so the cancel assertion is exact. */
const FRAME_ID = 777;

const realDpr = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");
const realRaf = Object.getOwnPropertyDescriptor(window, "requestAnimationFrame");
const realCancel = Object.getOwnPropertyDescriptor(window, "cancelAnimationFrame");
const realWidth = window.innerWidth;
const realHeight = window.innerHeight;

let frames: FrameRequestCallback[] = [];
let cancelled: number[] = [];
let contextSpy: ReturnType<typeof vi.spyOn> | null = null;

beforeEach(() => {
  vi.resetAllMocks();
  tauri.invoke.mockResolvedValue(JSON.parse(JSON.stringify(STATUS)));
  tauri.listen.mockResolvedValue(vi.fn());

  // The overlay's loop must be observable, not run: capture the callbacks and hand back a
  // fixed id. Happy-dom's 2d context is null, which is the guard under test.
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

  // A HiDPI window, 800 by 500 CSS pixels.
  Object.defineProperty(window, "devicePixelRatio", { configurable: true, value: 2 });
  window.innerWidth = 800;
  window.innerHeight = 500;
});

afterEach(() => {
  contextSpy?.mockRestore();
  contextSpy = null;
  if (realDpr) Object.defineProperty(window, "devicePixelRatio", realDpr);
  if (realRaf) Object.defineProperty(window, "requestAnimationFrame", realRaf);
  if (realCancel) Object.defineProperty(window, "cancelAnimationFrame", realCancel);
  window.innerWidth = realWidth;
  window.innerHeight = realHeight;
});

describe("Overlay page", () => {
  it("asks for the initial state and follows exactly one buddy-state listener", async () => {
    const wrapper = await mountSuspended(App, { route: "/overlay" });
    await flushPromises();

    expect(tauri.invoke).toHaveBeenCalledWith("life_status");
    expect(tauri.listen).toHaveBeenCalledTimes(1);
    expect(tauri.listen).toHaveBeenCalledWith("buddy-state", expect.any(Function));

    wrapper.unmount();
  });

  it("sizes the canvas in device pixels and follows window resizes", async () => {
    const wrapper = await mountSuspended(App, { route: "/overlay" });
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

  it("unmounts cleanly: stops the listener, cancels the frame and draws without a context", async () => {
    const unlisten = vi.fn();
    tauri.listen.mockResolvedValue(unlisten);

    const wrapper = await mountSuspended(App, { route: "/overlay" });
    await flushPromises();

    // The placeholder drawing needs a real canvas; without one it must not throw.
    expect(frames).toHaveLength(1);
    expect(() => frames[0]!(performance.now())).not.toThrow();

    wrapper.unmount();
    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(cancelled).toContain(FRAME_ID);
  });

  it("stops a listener that only resolves after unmount", async () => {
    const pending = deferred<() => void>();
    tauri.listen.mockReturnValue(pending.promise);

    const wrapper = await mountSuspended(App, { route: "/overlay" });
    await flushPromises();
    expect(tauri.listen).toHaveBeenCalledTimes(1);

    // The page goes away while `listen` is still pending: the listener must not be left
    // registered, and no frame may be started once it arrives.
    wrapper.unmount();
    const unlisten = vi.fn();
    pending.resolve(unlisten);
    await flushPromises();

    expect(unlisten).toHaveBeenCalledTimes(1);
    expect(frames).toHaveLength(0);
    expect(cancelled).not.toContain(FRAME_ID);
  });

  it("removes its resize listener on unmount", async () => {
    // A canvas-size assertion after a post-unmount resize is vacuous: Vue nulls the
    // template ref on unmount, so `resize()` returns before touching the canvas. Assert
    // the call itself, with the same function the component registered.
    const add = vi.spyOn(window, "addEventListener");
    const remove = vi.spyOn(window, "removeEventListener");
    try {
      const wrapper = await mountSuspended(App, { route: "/overlay" });
      await flushPromises();

      // `vi.spyOn` resolves the overloaded `addEventListener` to a worker-scope signature,
      // so compare through String rather than the narrowed event-name union.
      const registration = add.mock.calls.find(([type]) => String(type) === "resize");
      expect(registration).toBeDefined();
      const handler = registration![1];

      wrapper.unmount();
      expect(remove).toHaveBeenCalledWith("resize", handler);
    } finally {
      add.mockRestore();
      remove.mockRestore();
    }
  });

  it("draws the life_status payload and follows the buddy-state payload", async () => {
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = await mountSuspended(App, { route: "/overlay" });
    await flushPromises();

    // The initial snapshot reached the drawing: the body is painted, not skipped as when
    // the state is missing. (The 2d context is fake; every drawing call is recorded.)
    const draw = frames[0]!;
    draw(performance.now());
    expect(context.clearRect).toHaveBeenCalledTimes(1);
    expect(context.fill).toHaveBeenCalled();

    // The event payload replaces the state: a hidden buddy clears the strip and draws
    // nothing, which proves the listener's payload is what the frame reads.
    const onEvent = tauri.listen.mock.calls[0]![1] as (event: { payload: StateMsg }) => void;
    context.fill.mockClear();
    context.clearRect.mockClear();
    onEvent({ payload: state({ hidden: true }) });
    draw(performance.now() + 16);
    expect(context.clearRect).toHaveBeenCalledTimes(1);
    expect(context.fill).not.toHaveBeenCalled();

    wrapper.unmount();
  });
});
