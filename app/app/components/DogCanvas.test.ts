import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises, mount } from "@vue/test-utils";
import DogCanvas from "./DogCanvas.vue";
import type { LifeStatus } from "~/lib/api";
import { FIXTURE } from "~/lib/dog/__fixtures__/manifest";
import { state } from "~/lib/dog/__fixtures__/state";
import type { Manifest } from "~/lib/dog/types";

// The component talks to the core only through the two Tauri modules; these mocks stand in
// for the IPC bridge. The pictures are stubbed at `fetch` and `createImageBitmap`, so the
// real plan, cache and engine run.

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn(), convertFileSrc: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({
  Channel: class {},
  invoke: tauri.invoke,
  convertFileSrc: tauri.convertFileSrc,
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: tauri.listen }));

// The voice player is faked here: the component's contract is when it asks for a sound and
// when it silences him, not how the recording sounds (voice.test.ts owns that).
const voice = vi.hoisted(() => ({
  construct: vi.fn(),
  say: vi.fn(),
  silence: vi.fn(),
  resume: vi.fn(),
}));
vi.mock("~/lib/dog/voice", () => ({
  DogVoice: class {
    constructor(...args: unknown[]) {
      voice.construct(...args);
    }
    say(...args: unknown[]) {
      voice.say(...args);
    }
    silence() {
      voice.silence();
    }
    resume() {
      voice.resume();
    }
  },
  createSoundLoader: vi.fn(() => vi.fn()),
}));

/** The browser's sound context, absent from happy-dom; the component may create it lazily. */
class FakeAudioContext {
  state: AudioContextState = "running";
  destination = {};
  resume = vi.fn(async () => {});
  close = vi.fn(async () => {});
}

const STATUS: LifeStatus = {
  state: state(),
  needs: { fatigue: 0.1, hunger: 0.2, thirst: 0.3, boredom: 0.4, social: 0.5, itch: 0.6, stiffness: 0.7 },
  asleep_by_user: false,
  show_desktop_dog: true,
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
  vi.stubGlobal("AudioContext", FakeAudioContext);
  tauri.invoke.mockImplementation((command: string) => {
    if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
    if (command === "dog_assets_base") return Promise.resolve("/dog");
    return Promise.reject(new Error(`unknown command ${command}`));
  });
  tauri.listen.mockImplementation(async () => vi.fn());
  // The command answers with a filesystem path; this stand-in returns it unchanged, so the
  // assertions below read the same URLs the real asset protocol would serve.
  tauri.convertFileSrc.mockImplementation((path: string) => path);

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
    // body while the load is in flight. The installed folder is reached only through the
    // asset protocol, so the command's path was wrapped by convertFileSrc.
    // One reading of the clock: on a busy machine a second one could be a frame later.
    const start = performance.now();
    nextFrame()(start);
    await flushPromises();
    expect(tauri.convertFileSrc).toHaveBeenCalledWith("/dog");
    expect(fetchMock).toHaveBeenCalledWith("/dog/g09/stand_idle/000.webp");

    // Two pictures later the one that is due is there already: it was asked for ahead of time.
    nextFrame()(start + 70);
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

    // The clock is frozen so the clip stays on the same frame index across draws, which is
    // what the retry policy is about; a moving index would be a new URL each time.
    const now = performance.now();
    nextFrame()(now);
    await flushPromises();
    nextFrame()(now);
    await flushPromises();
    nextFrame()(now);
    await flushPromises();

    expect(context.drawImage).not.toHaveBeenCalled();
    expect(context.ellipse).toHaveBeenCalled();
    expect(warnSpy).toHaveBeenCalledTimes(1);
    expect(String(warnSpy.mock.calls[0]![0])).toContain("cannot load");
    // The failed frame is requested once per clip, not once per drawn frame.
    const frameCalls = fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/g09/stand_idle/000.webp"),
    );
    expect(frameCalls).toHaveLength(1);

    wrapper.unmount();
  });

  it("crossfades the outgoing clip inside one set at the engine's fade", async () => {
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);
    const alphas: number[] = [];
    context.drawImage.mockImplementation(() => {
      alphas.push(context.globalAlpha);
    });

    const wrapper = mount(DogCanvas);
    await flushPromises();

    const start = performance.now();
    nextFrame()(start);
    await flushPromises();
    nextFrame()(start + 16);
    expect(context.drawImage).toHaveBeenCalledTimes(1);

    // The idle→walk change stays inside the g09 set (growth 0.9), so only the engine's fade
    // can carry the outgoing idle frame; without it the switch would be a hard cut.
    listener("buddy-state")({ payload: state({ activity: "walk", speed_px: 120 }) });
    nextFrame()(start + 32);
    await flushPromises();
    context.drawImage.mockClear();
    alphas.length = 0;
    nextFrame()(start + 48);

    // The incoming walk frame first, then the outgoing idle frame at the fade weight
    // (the change advance plus one more: 1 − 2 × 0.016/0.25).
    expect(context.drawImage).toHaveBeenCalledTimes(2);
    expect(alphas[0]).toBe(1);
    expect(alphas[1]!).toBeGreaterThan(0);
    expect(alphas[1]!).toBeLessThan(1);
    expect(alphas[1]!).toBeCloseTo(0.872, 5);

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

  it("plays a vocalize event through the voice and silences him when quiet or hidden", async () => {
    const wrapper = mount(DogCanvas);
    await flushPromises();

    // A vocalize event names the kind; the component adds the growth the voice player needs.
    listener("buddy-event")({ payload: { name: "vocalize", args: { kind: "bark", intensity: 0.8 } } });
    expect(voice.say).toHaveBeenCalledWith("bark", 0.8, 0.9);

    // Quiet silences what is sounding and drops a vocalize that arrives while it holds.
    listener("buddy-state")({ payload: state({ quiet: true }) });
    expect(voice.silence).toHaveBeenCalledTimes(1);
    voice.say.mockClear();
    listener("buddy-event")({ payload: { name: "vocalize", args: { kind: "bark", intensity: 0.8 } } });
    expect(voice.say).not.toHaveBeenCalled();

    // Hidden, ducked and away at the park are silent too; a visible state lets him speak again.
    listener("buddy-state")({ payload: state({ hidden: true }) });
    expect(voice.silence).toHaveBeenCalledTimes(2);
    listener("buddy-state")({ payload: state({ ducked: true }) });
    expect(voice.silence).toHaveBeenCalledTimes(3);
    listener("buddy-state")({ payload: state({ at_park: true }) });
    expect(voice.silence).toHaveBeenCalledTimes(4);
    listener("buddy-state")({ payload: state({ hidden: false, ducked: false, at_park: false }) });
    expect(voice.resume).toHaveBeenCalledTimes(1);
    listener("buddy-event")({ payload: { name: "vocalize", args: { kind: "whine", intensity: 0.4 } } });
    expect(voice.say).toHaveBeenCalledWith("whine", 0.4, 0.9);

    wrapper.unmount();
  });

  it("takes no click while he is away at the park", async () => {
    tauri.invoke.mockImplementation((command: string) => {
      if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
      if (command === "dog_assets_base") return Promise.resolve("/dog");
      if (command === "overlay_pet" || command === "overlay_listen") return Promise.resolve();
      return Promise.reject(new Error(`unknown command ${command}`));
    });
    const wrapper = mount(DogCanvas);
    await flushPromises();
    listener("buddy-state")({ payload: state({ at_park: true }) });
    const canvas = wrapper.find("canvas");
    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 1 });
    await canvas.trigger("pointerup", { clientX: 400, clientY: 400, pointerId: 1 });
    await flushPromises();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet")).toHaveLength(0);
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_listen")).toHaveLength(0);
    wrapper.unmount();
  });

  it("never loads the development fixture in a release and draws the vector body", async () => {
    tauri.invoke.mockImplementation((command: string) => {
      if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
      if (command === "dog_assets_base") return Promise.reject(new Error("no bake"));
      return Promise.reject(new Error(`unknown command ${command}`));
    });
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();
    nextFrame()(performance.now());
    await flushPromises();

    // A release has no fixture: the component never fetches /dog-fixture and never ships
    // four placeholder blocks. The installed failure warns once, then the vector draws.
    const fixtureCalls = fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/dog-fixture"),
    );
    expect(fixtureCalls).toHaveLength(0);
    expect(context.ellipse).toHaveBeenCalled();
    expect(warnSpy).toHaveBeenCalledTimes(1);
    expect(String(warnSpy.mock.calls[0]![0])).toContain("installed picture manifest");

    wrapper.unmount();
  });

  it("drops a look that arrives while hidden, so it does not replay on wake", async () => {
    const withLook: Manifest = {
      version: 1,
      sets: FIXTURE.sets.map((set) =>
        set.id === "g09"
          ? {
              ...set,
              clips: [
                ...set.clips,
                {
                  name: "look_front_stand",
                  posture: "stand" as const,
                  fps: 30,
                  frames: 60,
                  loop: true,
                  gaze: "front" as const,
                  ground_speed: null,
                  pose_hash: "3".repeat(64),
                },
              ],
            }
          : set,
      ),
    };
    fetchMock.mockImplementation((url: string) =>
      Promise.resolve(url.endsWith("/manifest.json") ? jsonResponse(withLook) : blobResponse()),
    );
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();

    // Load and draw the idle frame so the loop runs and its picture is cached.
    const now = performance.now();
    nextFrame()(now);
    await flushPromises();
    nextFrame()(now + 16);
    await flushPromises();
    expect(context.drawImage).toHaveBeenCalled();

    // Hide him, send a look while the loop is stopped, then wake him.
    listener("buddy-state")({ payload: state({ hidden: true }) });
    listener("buddy-event")({ payload: { name: "look", args: { at: "you", secs: 2 } } });
    fetchMock.mockClear();
    context.drawImage.mockClear();
    context.ellipse.mockClear();
    listener("buddy-state")({ payload: state({ hidden: false }) });

    nextFrame()(now + 1_000);
    await flushPromises();
    nextFrame()(now + 1_016);
    await flushPromises();

    // A replayed stale look would select a look clip and fetch its picture; the idle frame
    // is drawn instead.
    const lookCalls = fetchMock.mock.calls.filter(([url]) =>
      String(url).includes("/look_front_stand/"),
    );
    expect(lookCalls).toHaveLength(0);
    expect(context.drawImage).toHaveBeenCalled();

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

  it("opens the pet-to-talk window on a double pet, and a single click still only pets him", async () => {
    tauri.invoke.mockImplementation((command: string) => {
      if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
      if (command === "dog_assets_base") return Promise.resolve("/dog");
      if (command === "overlay_pet" || command === "overlay_listen" || command === "overlay_drag" || command === "overlay_drop")
        return Promise.resolve();
      return Promise.reject(new Error(`unknown command ${command}`));
    });
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();
    const canvas = wrapper.find("canvas");
    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 1 });
    await canvas.trigger("pointerup", { clientX: 400, clientY: 400, pointerId: 1 });
    await flushPromises();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet")).toHaveLength(1);

    // A deliberate second click on the same spot, a moment later, opens listening; it is
    // not a second pet.
    await new Promise((resolve) => setTimeout(resolve, 260));
    await canvas.trigger("pointerdown", { button: 0, clientX: 401, clientY: 399, pointerId: 2 });
    await canvas.trigger("pointerup", { clientX: 401, clientY: 399, pointerId: 2 });
    await flushPromises();
    expect(tauri.invoke).toHaveBeenCalledWith("overlay_listen");
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet")).toHaveLength(1);

    // A duplicate delivery of that second click must be ignored: it must not pet him and
    // cancel the window that was just opened.
    await canvas.trigger("pointerdown", { button: 0, clientX: 401, clientY: 399, pointerId: 3 });
    await canvas.trigger("pointerup", { clientX: 401, clientY: 399, pointerId: 3 });
    await flushPromises();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet")).toHaveLength(1);
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_listen")).toHaveLength(1);

    wrapper.unmount();
  });

  it("a double pet while listening cancels the window instead of reopening it", async () => {
    tauri.invoke.mockImplementation((command: string) => {
      if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
      if (command === "dog_assets_base") return Promise.resolve("/dog");
      if (command === "overlay_pet" || command === "overlay_listen" || command === "overlay_drag" || command === "overlay_drop")
        return Promise.resolve();
      return Promise.reject(new Error(`unknown command ${command}`));
    });
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();
    const onEvent = listener("buddy-event");
    onEvent({ payload: { name: "listen", args: { secs: 5 } } });
    const canvas = wrapper.find("canvas");
    // First click pets him, which closes the open window; the second click of the double
    // pet a moment later must not reopen it.
    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 1 });
    await canvas.trigger("pointerup", { clientX: 400, clientY: 400, pointerId: 1 });
    await flushPromises();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet")).toHaveLength(1);
    await new Promise((resolve) => setTimeout(resolve, 260));
    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 2 });
    await canvas.trigger("pointerup", { clientX: 400, clientY: 400, pointerId: 2 });
    await flushPromises();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_listen")).toHaveLength(0);

    wrapper.unmount();
  });

  it("holds the old facing through a drawn turn and takes the new facing when it ends", async () => {
    fetchMock.mockImplementation((url: string) =>
      url.endsWith("/manifest.json")
        ? Promise.resolve(jsonResponse(FIXTURE))
        : Promise.reject(new Error("not baked")),
    );
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();
    const start = performance.now();
    nextFrame()(start);
    await flushPromises();
    context.scale.mockClear();

    // The picture is missing, so the vector fallback draws every frame; its horizontal scale
    // reports the shot's facing. Flipping the core's facing queues the 0.9 s turn_left clip.
    listener("buddy-state")({ payload: state({ activity: "stand", facing: -1 }) });
    for (let i = 1; i <= 10; i += 1) {
      nextFrame()(start + i * 16);
      await flushPromises();
    }
    const scales = (): [number, number][] =>
      context.scale.mock.calls
        .map(([x, y]) => [x, y] as [number, number])
        .filter(([x, y]) => y === 1 && (x === 1 || x === -1));
    const during = scales();
    expect(during.length).toBeGreaterThan(0);
    expect(during.every(([x]) => x === 1)).toBe(true);

    // Past the clip's end he is drawn on the core's new left-facing side.
    for (let i = 11; i <= 80; i += 1) {
      nextFrame()(start + i * 16);
      await flushPromises();
    }
    expect(scales().some(([x]) => x === -1)).toBe(true);

    wrapper.unmount();
  });

  it("draws a listening cue only while the shell's listen event is active", async () => {
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);
    const wrapper = mount(DogCanvas);
    await flushPromises();
    const onEvent = listener("buddy-event");
    const body = Math.max(24, STATUS.state.size_px * STATUS.state.scale);
    const listeningArcs = () => context.arc.mock.calls.filter((call: unknown[]) => Number(call[2]) > body * 0.1).length;

    nextFrame()(performance.now() + 16);
    await flushPromises();
    const before = listeningArcs();

    onEvent({ payload: { name: "listen", args: { secs: 2 } } });
    nextFrame()(performance.now() + 32);
    await flushPromises();
    expect(listeningArcs()).toBeGreaterThanOrEqual(before + 3);

    const shown = listeningArcs();
    onEvent({ payload: { name: "listen", args: { secs: 0 } } });
    nextFrame()(performance.now() + 48);
    await flushPromises();
    expect(listeningArcs()).toBe(shown);
    wrapper.unmount();
  });

  it("pets him on a click and drags him on a move, sending only overlay commands", async () => {
    tauri.invoke.mockImplementation((command: string) => {
      if (command === "life_status") return Promise.resolve(JSON.parse(JSON.stringify(STATUS)));
      if (command === "dog_assets_base") return Promise.resolve("/dog");
      if (command === "overlay_pet" || command === "overlay_drag" || command === "overlay_drop") return Promise.resolve();
      return Promise.reject(new Error(`unknown command ${command}`));
    });
    const context = fakeContext();
    contextSpy = vi.spyOn(HTMLCanvasElement.prototype, "getContext");
    contextSpy.mockReturnValue(context as unknown as CanvasRenderingContext2D);

    const wrapper = mount(DogCanvas);
    await flushPromises();
    const canvas = wrapper.find("canvas");
    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 1 });
    await canvas.trigger("pointerup", { clientX: 400, clientY: 400, pointerId: 1 });
    await flushPromises();
    expect(tauri.invoke).toHaveBeenCalledWith("overlay_pet");
    const firstPets = tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet").length;
    // A compositor/shaped-window duplicate of the same click must not pet him twice.
    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 9 });
    await canvas.trigger("pointerup", { clientX: 400, clientY: 400, pointerId: 9 });
    await flushPromises();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "overlay_pet").length).toBe(firstPets);

    await canvas.trigger("pointerdown", { button: 0, clientX: 400, clientY: 400, pointerId: 2 });
    await canvas.trigger("pointermove", { clientX: 460, clientY: 400, pointerId: 2 });
    await canvas.trigger("pointerup", { clientX: 460, clientY: 400, pointerId: 2 });
    await flushPromises();
    const drag = tauri.invoke.mock.calls.find(([command]) => command === "overlay_drag");
    expect(drag).toBeDefined();
    expect((drag![1] as { xFrac: number }).xFrac).toBeGreaterThan(0.5);
    expect(tauri.invoke).toHaveBeenCalledWith("overlay_drop");

    tauri.invoke.mockImplementation((command: string) => {
      if (command === "overlay_context_menu") return Promise.resolve();
      return Promise.reject(new Error(`unknown command ${command}`));
    });
    await canvas.trigger("contextmenu");
    expect(tauri.invoke).toHaveBeenCalledWith("overlay_context_menu");
    wrapper.unmount();
  });
});
