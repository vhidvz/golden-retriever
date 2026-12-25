<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { BuddyEvent, LifeStatus, StateMsg } from "~/lib/api";
import { createFrameCache } from "~/lib/dog/assets";
import { CLIPS } from "~/lib/dog/catalog";
import type { FrameCache } from "~/lib/dog/assets";
import { DogEngine } from "~/lib/dog/engine";
import { parseManifest } from "~/lib/dog/manifest";
import { framesAhead, planDraw, setFor } from "~/lib/dog/plan";
import type { DrawFrame } from "~/lib/dog/plan";
import type { AssetSet, DogEvent, Manifest, Posture, Shot } from "~/lib/dog/types";
import { drawVectorDog } from "~/lib/dog/vector";
import { createSoundLoader, DogVoice } from "~/lib/dog/voice";
import { Stride } from "~/lib/dog/stride";
import { BELOW_GROUND, BELOW_GROUND_ON_SIDE, groundY, targetX } from "~/lib/frame";

/**
 * `devFixture` lets a development build fall back to `app/public/dog-fixture` while the
 * installed bake is absent; a release leaves it false, so the vector body is the only
 * fallback and the fixture is never shipped or fetched.
 */
const props = withDefaults(defineProps<{ devFixture?: boolean }>(), { devFixture: false });

// The overlay renderer: a transparent, click-through strip along the bottom of the screen.
// It plays the engine's shot as baked frames from the picture manifest, and falls back to the
// vector body (lib/dog/vector.ts) whenever a manifest, clip or frame is not available, so the
// overlay is never blank. The drawing itself is pure in lib/dog/plan.ts and assets.ts; this
// component owns the manifest lookup, the clock and the listeners.

/** The development fixture under app/public/dog-fixture, when no installed bake answers. */
const FIXTURE_BASE = "/dog-fixture";
/** Awake-asleep: the breathing clips need no more than this while he is asleep. */
const SLEEP_FPS = 15;
/** The cadence while the machine reports a high load. */
const BUSY_FPS = 30;
/** Above this `state.load`, the loop draws at BUSY_FPS. */
const BUSY_LOAD = 0.7;

/** How far his shadow reaches to each side in each posture, in standing heights. */
const SHADOW_LENGTH: Record<Posture, number> = {
  stand: 0.42,
  sit: 0.4,
  lie: 0.5,
  sleep_side: 0.68,
  sleep_curl: 0.42,
  sleep_chin: 0.5,
};

const stage = ref<HTMLCanvasElement | null>(null);

let ctx: CanvasRenderingContext2D | null = null;
let state: StateMsg | null = null;
/** The one-off events since the last drawn frame; handed to the engine, then cleared. */
let events: DogEvent[] = [];

/** The engine is constructed once; it owns its clock and survives across state messages. */
const engine = new DogEngine();
/** One decoded-frame cache for the component's life; nothing loads until a manifest exists. */
const cache: FrameCache = createFrameCache();

/** The manifest base the frame paths are relative to, e.g. `/dog-fixture`. */
let base = "";
let manifest: Manifest | null = null;
/** The set being drawn, and the one fading out until the engine's fade reaches zero. */
let set: AssetSet | null = null;
let previousSet: AssetSet | null = null;
let previousShot: Shot | null = null;
/** The facing the last frame was drawn with, so a crossfade keeps the outgoing picture's side. */
let lastMirrored = false;
/** The picture last actually drawn, kept across a frame that is missing. */
let lastDrawn: { image: ImageBitmap; frame: DrawFrame } | null = null;
/** One warning per missing URL, never one per frame. */
const warned = new Set<string>();
/** URLs that failed since the current set and clip began; a change retries them once. */
const failed = new Set<string>();
/** The set/clip the failure memory belongs to; a different one clears it. */
let requestKey = "";

let shownX = -1;
/** He is drawn on his own feet: the core names the place, this walks him there. */
const stride = new Stride();
/** Whether the clip last drawn was a walking one. */
let walking = false;
/** The shadow's half length in standing heights, eased from posture to posture. */
let shadowLength = 0.42;
/** The room under his ground line, eased the same way: he needs more of it on his side. */
let below: number | null = null;
let lastTick = 0;
let lastDraw = 0;
let frame = 0;
let disposed = false;
let stops: Array<() => void> = [];

/** The sound player, created on the first vocalize; null while a browser has no audio. */
let voice: DogVoice | null = null;
/** The context the voice plays through, kept so a suspended context can be woken again. */
let audio: AudioContext | null = null;
/** A refused or absent context is warned about once, then he is simply silent. */
let audioUnavailable = false;

/** The pointer gesture on the dog: a click pets him, a drag moves him along the strip. */
type Pointer = { id: number; startX: number; startY: number; dragging: boolean; lastX: number; started: number; sent: number };
let pointer: Pointer | null = null;
/** A click that reaches the webview twice through the shaped window still pets him once. */
let lastPetAt = 0;
let lastMenuAt = 0;
/** The last settled click, for a deliberate double pet (D-064) and duplicate delivery. */
let lastClickAt = -Infinity;
let lastClickX = 0;
let lastClickY = 0;
/** After a pet that cancelled an open window, the second click of a double pet must not reopen it. */
let swallowNextDouble = false;
/** While now is before this, the pet-to-talk listening cue is drawn. */
let listenUntil = -Infinity;

/** The strip fraction under a client x, the inverse of `targetX`'s margin. */
function dragFraction(clientX: number): number {
  const s = state;
  if (s === null) return 0.5;
  const body = Math.max(24, s.size_px * s.scale);
  const margin = body * 1.35 * 0.6;
  const width = window.innerWidth;
  return Math.min(1, Math.max(0, (clientX - margin) / Math.max(1, width - 2 * margin)));
}

function onPointerDown(event: PointerEvent): void {
  const s = state;
  if (event.button !== 0 || s === null || s.hidden || s.ducked || s.at_park || pointer !== null) return;
  pointer = {
    id: event.pointerId,
    startX: event.clientX,
    startY: event.clientY,
    dragging: false,
    lastX: dragFraction(event.clientX),
    started: performance.now(),
    sent: 0,
  };
  try {
    stage.value?.setPointerCapture?.(event.pointerId);
  } catch {
    // Pointer capture is an optimization; moves still reach the canvas within the window.
  }
  event.preventDefault();
}

function onPointerMove(event: PointerEvent): void {
  const p = pointer;
  const s = state;
  if (p === null || s === null) return;
  if (!p.dragging && Math.hypot(event.clientX - p.startX, event.clientY - p.startY) > 4) {
    p.dragging = true;
  }
  if (!p.dragging) return;
  p.lastX = dragFraction(event.clientX);
  const sentAt = performance.now();
  if (sentAt - p.sent >= 40) {
    p.sent = sentAt;
    void invoke("overlay_drag", { xFrac: p.lastX }).catch(() => {});
  }
}

function onPointerUp(event: PointerEvent): void {
  const p = pointer;
  pointer = null;
  if (p === null) return;
  try {
    stage.value?.releasePointerCapture?.(event.pointerId);
  } catch {
    // Already released or never captured.
  }
  if (p.dragging) {
    p.lastX = dragFraction(event.clientX);
    void invoke("overlay_drag", { xFrac: p.lastX }).catch(() => {});
    void invoke("overlay_drop").catch(() => {});
  } else if (performance.now() - p.started < 600) {
    const now = performance.now();
    // A duplicate delivery of the same click arrives at once; a deliberate second click a
    // moment later on the same spot opens the pet-to-talk listening window (D-064). After a
    // pet that cancelled an open window, the second click of a double pet stays swallowed so
    // the gesture closes the window instead of reopening it.
    if (now - lastClickAt < 120) return;
    const swallow = swallowNextDouble;
    swallowNextDouble = false;
    const isDouble = now - lastClickAt <= 600 && Math.hypot(event.clientX - lastClickX, event.clientY - lastClickY) <= 28;
    lastClickAt = now;
    lastClickX = event.clientX;
    lastClickY = event.clientY;
    if (isDouble) {
      if (!swallow) void invoke("overlay_listen").catch(() => {});
      return;
    }
    const wasListening = now < listenUntil;
    if (now - lastPetAt >= 250) {
      lastPetAt = now;
      void invoke("overlay_pet").catch(() => {});
    }
    if (wasListening) swallowNextDouble = true;
  }
}

function onContextMenu(event: MouseEvent): void {
  event.preventDefault();
  const now = performance.now();
  if (now - lastMenuAt < 300) return;
  lastMenuAt = now;
  void invoke("overlay_context_menu").catch(() => {});
}

function onPointerCancel(): void {
  if (pointer?.dragging) {
    void invoke("overlay_drop").catch(() => {});
  }
  pointer = null;
}

/**
 * The audio context is created on the first sound, never at mount: a browser may refuse to
 * start one without a user gesture, and this overlay never takes focus. A suspended context
 * is asked to resume before each sound; the drawing never waits for audio.
 */
function ensureVoice(): DogVoice | null {
  if (voice !== null || audioUnavailable) return voice;
  try {
    const Ctor = (globalThis as { AudioContext?: typeof AudioContext }).AudioContext;
    if (Ctor === undefined) throw new Error("this browser has no AudioContext");
    audio = new Ctor();
    voice = new DogVoice(createSoundLoader(audio), audio);
  } catch (error) {
    audioUnavailable = true;
    console.warn("dog: audio is not available; he will be silent", error);
  }
  return voice;
}

/** Ask a suspended context to play; a refusal is silence until the next sound tries again. */
function wakeAudio(): void {
  const context = audio;
  if (context === null || context.state !== "suspended") return;
  try {
    void context.resume().catch(() => {
      // Waiting for a user gesture; the next vocalize retries.
    });
  } catch {
    // Some engines throw instead of rejecting; the result is the same: silence.
  }
}

/**
 * Play one `vocalize` event's recording. The event is dropped, not queued, while he is
 * quiet, hidden or ducked; a kind with no recording is silent inside the player.
 */
function playVocalize(event: BuddyEvent): void {
  if (event.name !== "vocalize") return;
  const s = state;
  if (s === null || s.quiet || s.hidden || s.ducked || s.at_park) return;
  const kind = event.args.kind;
  if (typeof kind !== "string" || kind === "") return;
  const raw = event.args.intensity;
  const intensity = typeof raw === "number" && Number.isFinite(raw)
    ? Math.min(1, Math.max(0, raw))
    : 0.5;
  const player = ensureVoice();
  if (player === null) return;
  wakeAudio();
  player.say(kind, intensity, s.growth);
}

function resize(): void {
  const canvas = stage.value;
  if (!canvas) return;
  const ratio = window.devicePixelRatio || 1;
  canvas.width = Math.round(window.innerWidth * ratio);
  canvas.height = Math.round(window.innerHeight * ratio);
  ctx?.setTransform(ratio, 0, 0, ratio, 0, 0);
  stride.reset();
}

function clear(): void {
  ctx?.clearRect(0, 0, window.innerWidth, window.innerHeight);
}

/** Stop the clock. A hidden or ducked dog draws nothing until a state wakes him. */
function stopLoop(): void {
  if (frame !== 0) {
    cancelAnimationFrame(frame);
    frame = 0;
  }
}

/** Keep the clock running. It never runs while the dog is hidden or ducked. */
function schedule(): void {
  if (disposed || frame !== 0) return;
  if (!state || state.hidden || state.ducked || state.at_park) return;
  frame = requestAnimationFrame(draw);
}

/** The minimum time between draws at this state's cadence (0 = every animation frame). */
function minInterval(s: StateMsg): number {
  if (s.activity === "sleep") return 1000 / SLEEP_FPS;
  if (s.load > BUSY_LOAD) return 1000 / BUSY_FPS;
  return 0;
}

/**
 * A soft contact shadow under him. The EEVEE-baked frames keep a transparent background with
 * no shadow plane, so drawing it here (a few nested translucent ellipses) grounds the body on
 * the desktop without baking it into every picture.
 */
function drawShadow(context: CanvasRenderingContext2D, s: StateMsg, x: number, height: number): void {
  const bodyHeight = Math.max(24, s.size_px * s.scale);
  const ground = groundY(height, bodyHeight, below ?? undefined);
  context.save();
  context.fillStyle = "#1c1208";
  for (let i = 0; i < 5; i += 1) {
    const t = i / 4;
    context.globalAlpha = 0.05 + 0.05 * t;
    context.beginPath();
    context.ellipse(x, ground + 1, bodyHeight * shadowLength * (1 - t * 0.18), bodyHeight * 0.055 * (1 - t * 0.2), 0, 0, Math.PI * 2);
    context.fill();
  }
  context.restore();
}

/**
 * A soft amber listening arc above his head while a pet-to-talk window is open (D-064).
 * It is part of him, not chrome: no text, no button, no focus.
 */
function drawListening(s: StateMsg, now: number): void {
  if (!ctx || now >= listenUntil) return;
  const height = window.innerHeight;
  const bodyHeight = Math.max(24, s.size_px * s.scale);
  const ground = groundY(height, bodyHeight, below ?? undefined);
  const headX = shownX + bodyHeight * 0.16;
  const headY = ground - bodyHeight * 1.0;
  const pulse = 0.55 + 0.35 * Math.sin(now / 180);
  ctx.save();
  ctx.strokeStyle = "#d99a2b";
  ctx.lineWidth = Math.max(1.5, bodyHeight * 0.012);
  ctx.globalAlpha = pulse;
  for (let i = 0; i < 3; i += 1) {
    const radius = bodyHeight * (0.14 + 0.09 * i);
    ctx.beginPath();
    ctx.arc(headX, headY, radius, -Math.PI * 0.78, -Math.PI * 0.22);
    ctx.stroke();
  }
  ctx.restore();
}

/** Draw one decoded frame, mirrored around its own centre when the dog faces left. */
function drawSprite(image: ImageBitmap, drawFrame: DrawFrame): void {
  if (!ctx) return;
  ctx.save();
  ctx.globalAlpha = drawFrame.alpha;
  if (drawFrame.mirrored) {
    ctx.translate(drawFrame.dx + drawFrame.dw, drawFrame.dy);
    ctx.scale(-1, 1);
    ctx.drawImage(image, 0, 0, drawFrame.dw, drawFrame.dh);
  } else {
    ctx.drawImage(image, drawFrame.dx, drawFrame.dy, drawFrame.dw, drawFrame.dh);
  }
  ctx.restore();
}

/**
 * Ask the cache for a frame. A URL that failed is not requested again until the clip or set
 * changes, so a permanently missing picture never becomes a fetch per frame. A success
 * redraws; a failure warns once per URL, when the picture is due and not when it is asked for
 * ahead.
 */
function request(url: string, due = true): void {
  if (failed.has(url)) {
    if (due) warnMissing(url);
    return;
  }
  void cache.get(url).then(
    () => schedule(),
    (error: unknown) => {
      failed.add(url);
      if (due) warnMissing(url, error);
    },
  );
}

function warnMissing(url: string, error?: unknown): void {
  if (warned.has(url)) return;
  warned.add(url);
  console.warn(`dog: cannot load ${url}; keeping the last frame`, error);
}

/**
 * The frames of one drawn shot. The new set's frame is requested first; while it is missing
 * the last drawn picture (or the vector body) stands in. The outgoing picture is drawn over
 * the incoming one at the engine's fade weight, so a clip or set change is a crossfade.
 */
function drawShot(s: StateMsg, shot: Shot, now: number): void {
  if (!ctx) return;
  const width = window.innerWidth;
  const height = window.innerHeight;

  // A new clip or set is a fresh chance for pictures that failed under the old one.
  const key = `${set?.id ?? ""}/${shot.clip}`;
  if (key !== requestKey) {
    requestKey = key;
    failed.clear();
  }

  let plan: DrawFrame[] = [];
  if (manifest !== null && set !== null) {
    plan = planDraw({
      state: s,
      shot,
      set,
      previousSet,
      previousShot,
      width,
      height,
      shownX,
      below: below ?? undefined,
    });
  }

  if (plan.length === 0) {
    // The vector fallback has no turn clips; it still keeps the shot's facing while one plays.
    drawVectorDog(ctx, { ...s, facing: shot.mirrored ? -1 : 1 }, now, shownX, width, height);
    return;
  }

  const urls = plan.map((drawFrame) => `${base}/${drawFrame.url}`);
  const primary = cache.peek(urls[0]!);
  if (primary === undefined) {
    request(urls[0]!);
    if (urls.length > 1) request(urls[1]!);
    requestAhead(shot);
    if (lastDrawn !== null) drawSprite(lastDrawn.image, lastDrawn.frame);
    else drawVectorDog(ctx, { ...s, facing: shot.mirrored ? -1 : 1 }, now, shownX, width, height);
    return;
  }

  for (const [index, drawFrame] of plan.entries()) {
    const url = urls[index]!;
    const image = cache.peek(url);
    if (image === undefined) {
      request(url);
      continue;
    }
    drawSprite(image, drawFrame);
    if (index === 0) lastDrawn = { image, frame: drawFrame };
  }
  requestAhead(shot);
}

/** Ask for the pictures that are due next, after the ones on screen. */
function requestAhead(shot: Shot): void {
  if (set === null) return;
  for (const next of framesAhead(set, shot)) {
    const url = `${base}/${next}`;
    if (!cache.has(url)) request(url, false);
  }
}

function draw(now: number): void {
  frame = 0;
  if (disposed) return;
  schedule();
  if (!ctx) return;

  const s = state;
  if (!s) {
    clear();
    return;
  }
  if (s.hidden || s.ducked || s.at_park) {
    clear();
    stopLoop();
    return;
  }
  // The last drawn frame stays on screen between throttled draws; clearing here would blink.
  if (now - lastDraw < minInterval(s)) return;

  const dt = Math.min(0.1, (now - lastTick) / 1000);
  lastTick = now;
  lastDraw = now;
  const width = window.innerWidth;
  const height = window.innerHeight;
  const target = targetX(s, width);
  const drawn = stride.advance(dt, target, s, walking);
  shownX = drawn.x;

  const oldSet = set;
  let setChanged = false;
  if (manifest !== null) {
    const next = setFor(manifest, s.growth, set, s.stage === "mature");
    if (set === null) {
      set = next;
    } else if (next !== set) {
      setChanged = true;
      set = next;
    }
  }

  const shot = engine.advance(dt, drawn.state, events);
  walking = CLIPS[shot.clip]?.ground_speed != null;
  events = [];
  // The engine names the clip fading out and how far it got; draw that picture at the fade
  // weight. A change of set fades the old set's picture; a change of clip inside one set
  // fades the old clip's picture too (idle→walk, looks, posture idles). No fade is a cut.
  // The outgoing picture keeps the facing it was drawn with, so a drawn turn ends into the
  // new facing rather than flipping both sides mid-crossfade.
  if (shot.fade > 0 && shot.fadeFrom !== null) {
    previousSet = setChanged ? oldSet : set;
    previousShot = { ...shot, clip: shot.fadeFrom, clipElapsed: shot.fadeFromElapsed, mirrored: lastMirrored };
  } else {
    previousSet = null;
    previousShot = null;
  }
  lastMirrored = shot.mirrored;
  clear();
  const onSide = /side|^roll$/.test(shot.clip);
  const length = SHADOW_LENGTH[onSide ? "sleep_side" : shot.posture];
  const room = onSide ? BELOW_GROUND_ON_SIDE : BELOW_GROUND;
  below = below === null ? room : below + (room - below) * Math.min(1, dt * 4);
  shadowLength += (length - shadowLength) * Math.min(1, dt * 3);
  drawShadow(ctx, s, shownX, height);
  drawShot(drawn.state, shot, now);
  drawListening(s, now);
}

/** Read and validate a manifest; any failure (network, HTTP, schema) rejects. */
async function fetchManifest(url: string): Promise<Manifest> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  return parseManifest(await response.json());
}

/**
 * Resolve the pictures: the installed base and its manifest first. Only a development build
 * may then try the fixture; a release without a bake draws the vector body, which never
 * blanks the overlay. The installed-manifest failure is warned once.
 */
async function loadManifest(): Promise<void> {
  try {
    // The command names a folder on disk, outside the web root; only the asset protocol can
    // serve it, so the path is wrapped before the manifest and frames are fetched.
    const resolved = convertFileSrc(await invoke<string>("dog_assets_base"));
    if (disposed) return;
    const root = resolved.replace(/\/+$/, "");
    manifest = await fetchManifest(`${root}/manifest.json`);
    base = root;
    return;
  } catch (error) {
    // No bake, or a bare browser. A release stops here: the vector body is its fallback.
    console.warn("dog: no installed picture manifest; drawing the vector body", error);
  }
  if (disposed) return;
  if (props.devFixture) {
    try {
      manifest = await fetchManifest(`${FIXTURE_BASE}/manifest.json`);
      base = FIXTURE_BASE;
      return;
    } catch {
      // The development fixture is optional; fall through to the vector body.
    }
  }
  manifest = null;
  set = null;
  previousSet = null;
  previousShot = null;
  lastDrawn = null;
}

async function initialize(): Promise<void> {
  try {
    const status = await invoke<LifeStatus>("life_status");
    state = status.state;
  } catch {
    // The core will push a state shortly; until then nothing is drawn.
  }
  if (disposed) return;

  let stopState: (() => void) | null = null;
  try {
    stopState = await listen<StateMsg>("buddy-state", (event) => {
      state = event.payload;
      // Quiet is sound only; hidden and ducked stop the drawing too. Both silence what is
      // already sounding, and a sounding event arriving in this state is dropped above.
      if (state.quiet || state.hidden || state.ducked || state.at_park) {
        voice?.silence();
      } else {
        voice?.resume();
      }
      if (state.hidden || state.ducked || state.at_park) {
        // Nothing queued while the loop is stopped may fire on wake: a look from before the
        // hide is stale, and the engine would replay it as if it had just happened.
        events = [];
        listenUntil = -Infinity;
        stopLoop();
        clear();
      } else {
        schedule();
      }
    });
  } catch {
    return;
  }
  if (disposed) {
    stopState();
    return;
  }

  let stopEvent: (() => void) | null = null;
  try {
    stopEvent = await listen<BuddyEvent>("buddy-event", (event) => {
      const payload = event.payload;
      // Pet to talk (D-064): the shell opens or clears the listening cue for a few seconds.
      if (payload.name === "listen") {
        const secs = payload.args?.secs;
        const value = typeof secs === "number" && Number.isFinite(secs) ? secs : 0;
        listenUntil = value > 0 ? performance.now() + value * 1000 : -Infinity;
        if (value > 0) swallowNextDouble = false;
        return;
      }
      // A look that arrives while he is hidden or ducked would only replay on wake; it is
      // stale by then, so it is dropped rather than queued.
      if (payload.name === "look" && state !== null && (state.hidden || state.ducked || state.at_park)) return;
      events.push(payload);
      // The engine ignores `vocalize`; its recording is consumed here, without waiting.
      playVocalize(payload);
    });
  } catch {
    stopState();
    return;
  }
  if (disposed) {
    stopState();
    stopEvent();
    return;
  }

  stops = [stopState, stopEvent];
  lastTick = performance.now();
  schedule();
  void loadManifest();
}

onMounted(() => {
  ctx = stage.value?.getContext("2d") ?? null;
  lastTick = performance.now();
  lastDraw = 0;
  resize();
  window.addEventListener("resize", resize);
  const canvas = stage.value;
  canvas?.addEventListener("pointerdown", onPointerDown);
  canvas?.addEventListener("pointermove", onPointerMove);
  canvas?.addEventListener("pointerup", onPointerUp);
  canvas?.addEventListener("pointercancel", onPointerCancel);
  canvas?.addEventListener("contextmenu", onContextMenu);
  void initialize();
});

onUnmounted(() => {
  disposed = true;
  stopLoop();
  voice?.silence();
  voice = null;
  try {
    void audio?.close().catch(() => {});
  } catch {
    // The context may already be closed with the window.
  }
  audio = null;
  for (const stop of stops) stop();
  stops = [];
  window.removeEventListener("resize", resize);
  const canvas = stage.value;
  canvas?.removeEventListener("pointerdown", onPointerDown);
  canvas?.removeEventListener("pointermove", onPointerMove);
  canvas?.removeEventListener("pointerup", onPointerUp);
  canvas?.removeEventListener("pointercancel", onPointerCancel);
  canvas?.removeEventListener("contextmenu", onContextMenu);
  pointer = null;
});
</script>

<template>
  <canvas ref="stage" class="overlay-canvas" />
</template>
