// The pure draw plan: which baked frame to draw where. It turns the engine's shot and the
// manifest's geometry into canvas rectangles, so the placement, scaling, mirroring and the
// growth-set crossfade are unit-testable without a canvas. The canvas fetches, draws and
// falls back; this module only computes.
//
// A DrawFrame's `url` is relative to the manifest base: the canvas prefixes the base it
// resolved (`invoke("dog_assets_base")` or the development fixture).
//
// Plain TypeScript with relative imports only: the unit test runs it without Nuxt.

import type { StateMsg } from "../api";
import { groundY } from "../frame";
import { CLIPS } from "./catalog";
import { GROWTH_TOLERANCE, chooseSet, clipByName } from "./manifest";
import type { AssetSet, ClipInfo, Manifest, Shot } from "./types";

/** One frame to draw in CSS pixels: the picture, its rectangle, weight and facing. The facing
 * comes from the shot, which holds the old side while a drawn turn clip plays and switches to
 * the core's new facing when it ends. */
export interface DrawFrame {
  /** The numbered frame's path below the manifest base (`g09/walk/007.webp`). */
  url: string;
  dx: number;
  dy: number;
  dw: number;
  dh: number;
  /** 0..1; the outgoing set's frame is drawn over the incoming one at this weight. */
  alpha: number;
  mirrored: boolean;
}

export interface PlanInput {
  state: StateMsg;
  shot: Shot;
  set: AssetSet;
  previousSet: AssetSet | null;
  previousShot: Shot | null;
  width: number;
  height: number;
  shownX: number;
  /** Room under the ground line in standing heights; more when he lies on his side. */
  below?: number;
}

/** The frame path below the manifest base. */
function frameUrl(setId: string, clip: string, frame: number): string {
  return `${setId}/${clip}/${String(frame).padStart(3, "0")}.webp`;
}

/**
 * The frame index a clip shows at this elapsed time: a loop wraps, a one-shot holds its last
 * frame. -1 when the clip has no frames, so the caller treats it as missing.
 */
function frameIndex(clip: ClipInfo, elapsed: number): number {
  if (clip.frames <= 0) return -1;
  const raw = Math.max(0, Math.floor(elapsed * clip.fps));
  return clip.loop ? raw % clip.frames : Math.min(raw, clip.frames - 1);
}

/** How many frames are asked for before they are due: about a tenth of a second and more. */
export const FRAMES_AHEAD = 4;

/**
 * The pictures due after this one. A picture takes a moment to read and decode, and a clip is
 * larger than the cache, so one that is only asked for when it is due comes too late and the
 * motion stutters. At the end of a hold both ways on are named: round again, and out.
 */
export function framesAhead(set: AssetSet, shot: Shot, count = FRAMES_AHEAD): string[] {
  const clip = clipByName(set, shot.clip);
  if (clip === undefined || clip.frames <= 0) return [];
  const until = CLIPS[shot.clip]?.hold?.[1];
  const urls = new Set<string>();
  for (let step = 1; step <= count; step += 1) {
    const next = shot.clipElapsed + step / clip.fps;
    urls.add(frameUrl(set.id, clip.name, frameIndex(clip, next)));
    if (until === undefined || shot.clipElapsed >= until || next < until) continue;
    const again = CLIPS[shot.clip]!.hold![0] + (next - until);
    urls.add(frameUrl(set.id, clip.name, frameIndex(clip, again)));
  }
  urls.delete(frameUrl(set.id, clip.name, frameIndex(clip, shot.clipElapsed)));
  return [...urls];
}

/**
 * The set to draw at this growth. A set within GROWTH_TOLERANCE of the present growth is kept
 * as it is, so a growth step at a boundary does not flicker between two sets; outside it the
 * nearest set wins (chooseSet).
 */
export function setFor(
  manifest: Manifest,
  growth: number,
  previous: AssetSet | null,
  old = false,
): AssetSet {
  if (
    previous !== null &&
    Boolean(previous.old) === old &&
    Math.abs(previous.growth - growth) <= GROWTH_TOLERANCE
  ) {
    return previous;
  }
  return chooseSet(manifest, growth, old);
}

/** The frames one set contributes for its shot, or [] when the set lacks the clip. */
function planSet(
  set: AssetSet,
  shot: Shot,
  state: StateMsg,
  height: number,
  shownX: number,
  alpha: number,
  below?: number,
): DrawFrame[] {
  const clip = clipByName(set, shot.clip);
  if (clip === undefined) return [];
  const index = frameIndex(clip, shot.clipElapsed);
  if (index < 0) return [];

  const dh = (set.frame.height * state.size_px * state.scale) / set.bake_height_px;
  const dw = dh * (set.frame.width / set.frame.height);
  return [
    {
      url: frameUrl(set.id, clip.name, index),
      dx: shownX - dw / 2,
      dy: groundY(height, state.size_px * state.scale, below) - dh * set.ground,
      dw,
      dh,
      alpha,
      mirrored: shot.mirrored,
    },
  ];
}

/**
 * The frame list for one draw: the new set's frame first, then — while a change of set is
 * fading — the previous set's frame at the shot's fade weight. [] means the canvas falls back
 * to the vector body (a missing clip is never drawn half-way).
 */
export function planDraw(input: PlanInput): DrawFrame[] {
  const frames = planSet(
    input.set,
    input.shot,
    input.state,
    input.height,
    input.shownX,
    1,
    input.below,
  );
  if (frames.length === 0) return [];

  const { previousSet, previousShot } = input;
  if (previousSet !== null && previousShot !== null && input.shot.fade > 0) {
    frames.push(
      ...planSet(
        previousSet,
        previousShot,
        input.state,
        input.height,
        input.shownX,
        input.shot.fade,
        input.below,
      ),
    );
  }
  return frames;
}
