// The deterministic behavior engine: the core's state and one-off events in, the shot the
// renderer draws out. It owns the clock, the look linger, the crossfade and the resume of an
// activity already under way; the clip choice stays in selection.ts. Determinism is a
// requirement (the bake tool and the runtime share this module): the same state, seed and
// elapsed time always produce the same shot, with no wall-clock randomness.
//
// Plain TypeScript with relative imports only: the Node bake tools import this module too.

import type { StateMsg } from "../api";
import { CLIPS } from "./catalog";
import {
  PLAYBACK_MAX,
  PLAYBACK_MIN,
  PROGRESS_CLIPS,
  REPEAT_CLIPS,
  activityElapsed,
  lookForEvent,
  nextClip,
  targetClip,
} from "./selection";
import type { LookAt } from "./selection";
import type { DogEvent, Gaze, Shot } from "./types";

/** How long a look holds after its event ends, so it reads as a glance (dog-motion.md 5.3). */
const LOOK_LINGER_SECS = 0.3;

/** The crossfade between two clips (dog-motion.md 7.4). */
const FADE_SECS = 0.25;

/** The most animation time one frame may advance: a sleep or a clock jump skips no clip. */
const MAX_ANIMATION_DT = 0.25;

export interface DogEngineOptions {
  /**
   * Reserved for renderer-local variation (not used yet). A look's side follows the core's
   * per-instance `state.seed`, never this one.
   */
  seed?: number;
  /** Seconds since the epoch; the wall clock by default. Injected so tests are deterministic. */
  clock?: () => number;
}

const LOOK_TARGETS: readonly LookAt[] = ["you", "screen", "notification", "sound", "down"];

function lookTarget(value: unknown): LookAt | null {
  return typeof value === "string" && (LOOK_TARGETS as readonly string[]).includes(value)
    ? (value as LookAt)
    : null;
}

/**
 * A clip's animation rate. A locomotion clip plays as fast as he crosses the ground, so the
 * paws do not slide (dog-motion.md 4.4); every other clip plays at its authored rate. A zero,
 * negative or unusable denominator falls back to 1.
 */
function playbackRate(state: StateMsg, groundSpeed: number | null): number {
  if (groundSpeed === null) return 1;
  const denominator = state.size_px * state.scale * groundSpeed;
  const rate = Math.abs(state.speed_px) / denominator;
  if (!(denominator > 0) || !Number.isFinite(rate)) return 1;
  return Math.min(PLAYBACK_MAX, Math.max(PLAYBACK_MIN, rate));
}

export class DogEngine {
  private readonly clock: () => number;
  /** Seconds since the epoch on the engine's own clock; advances by the full `dt`. */
  private now: number;
  /** The clip being played and how far into it the animation is. */
  private clip: string | null = null;
  private elapsed = 0;
  private lookUntil = 0;
  private lookGaze: Gaze = "front";
  private fadeFrom: string | null = null;
  private fadeFromElapsed = 0;
  private fade = 0;
  /** The activity instance whose first frame was seen; a new instance is resumed (R13). */
  private lastActivity: { activity: string; started: number } | null = null;

  constructor(options: DogEngineOptions = {}) {
    this.clock = options.clock ?? (() => Date.now() / 1000);
    this.now = this.clock();
  }

  /**
   * Advance by `dt` seconds and return the shot to draw. The clock moves by the full `dt`;
   * the animation moves by at most `MAX_ANIMATION_DT` of it, so a machine that slept does not
   * fast-forward the clip. A `look` event sets the gaze and its linger; `vocalize` and every
   * other event belong to the voice player, not here.
   */
  advance(dt: number, state: StateMsg, events: DogEvent[]): Shot {
    const step = Number.isFinite(dt) && dt > 0 ? dt : 0;
    this.now += step;

    for (const event of events) {
      if (!event || event.name !== "look") continue;
      const args = event.args ?? {};
      const at = lookTarget(args.at);
      const secs = args.secs;
      if (at === null || typeof secs !== "number" || !Number.isFinite(secs) || secs < 0) continue;
      this.lookUntil = this.now + secs + LOOK_LINGER_SECS;
      // The core's per-instance seed picks the side when the event names no direction
      // (selection.ts's lookForEvent contract); the constructor seed stays renderer-local.
      this.lookGaze = lookForEvent(at, state.seed);
    }

    // On the first shot, seed the selector with the activity's own clip: an overlay that
    // mounted mid-activity resumes that clip instead of playing a posture change he never
    // made. The synthetic previous posture is the target's, so no transition is chosen,
    // while an active look still applies because he is settled in it.
    let previous = this.clip;
    let previousElapsed = this.elapsed;
    let resumed: number | null = null;
    if (previous === null) {
      const target = targetClip(state, "stand", this.now);
      const targetSpec = CLIPS[target.clip];
      if (!targetSpec) throw new Error(`no clip "${target.clip}" in the catalog`);
      resumed = this.takeResume(state, targetSpec.seconds, targetSpec.loop);
      previous = target.clip;
      previousElapsed = targetSpec.loop ? (resumed ?? 0) : 0;
    }

    const choice = nextClip({
      state,
      now: this.now,
      previous,
      previousElapsed,
      lookUntil: this.lookUntil,
      lookGaze: this.lookGaze,
    });
    const spec = CLIPS[choice.clip];
    if (!spec) throw new Error(`no clip "${choice.clip}" in the catalog`);

    // A new activity instance seen while a shot is already showing is resumed onto the clip
    // the selector chose for it.
    if (this.clip !== null) resumed = this.takeResume(state, spec.seconds, spec.loop);

    if (choice.clip !== this.clip) {
      if (this.clip !== null) {
        this.fadeFrom = this.clip;
        this.fadeFromElapsed = this.elapsed;
        this.fade = 1;
      }
      this.clip = choice.clip;
      this.elapsed = 0;
    }
    if (resumed !== null) this.elapsed = resumed;
    // A short one-shot restarts across its activity, and a long one spreads across it: the
    // activity's own clock, not the clip's, sets the frame (dog-motion.md 7.2).
    const activitySeconds = activityElapsed(state, this.now);
    if (PROGRESS_CLIPS.has(this.clip) && activitySeconds !== null && state.planned_secs > 0) {
      // `progress` 0..1 maps onto the clip's authored seconds, so a 5 s stretch uses its
      // whole 5 s instead of freezing at its 3 s end; the frame index follows progress.
      const progress = Math.min(1, activitySeconds / state.planned_secs);
      this.elapsed = progress * spec.seconds;
    } else if (REPEAT_CLIPS.has(this.clip) && activitySeconds !== null) {
      // The scratch's 0.175 s and the tail chase's 1.0 s turn wrap while the activity runs,
      // so each repeats instead of freezing on its last frame.
      this.elapsed = activitySeconds % spec.seconds;
    } else {
      this.elapsed += Math.min(step, MAX_ANIMATION_DT) * playbackRate(state, spec.ground_speed);
    }

    if (this.fadeFrom !== null) {
      this.fade = Math.max(0, this.fade - step / FADE_SECS);
      if (this.fade === 0) {
        this.fadeFrom = null;
        this.fadeFromElapsed = 0;
      }
    }

    return {
      clip: this.clip,
      posture: spec.posture,
      clipElapsed: this.elapsed,
      fadeFrom: this.fadeFrom,
      fadeFromElapsed: this.fadeFromElapsed,
      fade: this.fade,
      mirrored: state.facing < 0,
    };
  }

  /** Forget the current shot and return the clock to the wall clock (a renderer remount). */
  reset(): void {
    this.now = this.clock();
    this.clip = null;
    this.elapsed = 0;
    this.lookUntil = 0;
    this.lookGaze = "front";
    this.fadeFrom = null;
    this.fadeFromElapsed = 0;
    this.fade = 0;
    this.lastActivity = null;
  }

  /**
   * The elapsed time to start a newly seen activity at, or null when this is not the first
   * frame of an activity in progress. A looping clip wraps its frame index, so it keeps the
   * activity's full progress; a one-shot cannot run past its authored end. `started <= 0` and
   * a start in the future mean "just started" (R13).
   */
  private takeResume(state: StateMsg, seconds: number, loop: boolean): number | null {
    const same =
      this.lastActivity !== null &&
      this.lastActivity.activity === state.activity &&
      this.lastActivity.started === state.started;
    if (same) return null;
    this.lastActivity = { activity: state.activity, started: state.started };
    if (!Number.isFinite(state.started) || state.started <= 0 || state.started > this.now) {
      return null;
    }
    const elapsed = Math.max(0, this.now - state.started);
    return loop ? elapsed : Math.min(elapsed, seconds);
  }
}
