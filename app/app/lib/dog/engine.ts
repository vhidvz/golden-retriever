// The deterministic behavior engine: the core's state and one-off events in, the shot the
// renderer draws out. It owns the clock, the look linger, the crossfade and the resume of an
// activity already under way; the clip choice stays in selection.ts. Determinism is a
// requirement (the bake tool and the runtime share this module): the same state, seed and
// elapsed time always produce the same shot, with no wall-clock randomness.
//
// Plain TypeScript with relative imports only: the Node bake tools import this module too.

import type { StateMsg } from "../api";
import { CLIPS, type ClipSpec } from "./catalog";
import {
  FINISHED_CLIPS,
  PLAYBACK_MAX,
  PLAYBACK_MIN,
  PROGRESS_CLIPS,
  REPEAT_CLIPS,
  TURN_ACTIVITIES,
  TURN_CLIPS,
  activityElapsed,
  lookForEvent,
  nextClip,
  targetClip,
  turnClip,
} from "./selection";
import type { LookAt } from "./selection";
import type { DogEvent, Gaze, Shot } from "./types";

/** How long a look holds after its event ends, so it reads as a glance (dog-motion.md 5.3). */
const LOOK_LINGER_SECS = 0.3;

/** The crossfade between two clips (dog-motion.md 7.4). */
const FADE_SECS = 0.25;

/** The most animation time one frame may advance: a sleep or a clock jump skips no clip. */
const MAX_ANIMATION_DT = 0.25;

/** With less of its activity left than this, a clip plays at its authored rate instead of being
 * squeezed into it. */
const MIN_SPREAD_SECS = 0.5;

/** What is left of a movement that was called off is played this much faster, at most. */
const HURRY = 2.2;
/** And in about this many seconds, when that is no faster than the most. */
const HURRY_SECS = 0.7;
/** A movement called off sooner than this after it began is simply dropped. */
const BARELY_SECS = 0.15;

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

function isTurnClip(clip: string | null): boolean {
  return clip !== null && TURN_CLIPS.has(clip);
}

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
  /** The clip on screen is playing its way out: the head comes up from the bowl, the chin from
   * the ground, before the next clip begins. */
  private leaving = false;
  /** How fast a movement that was called off is being played out. */
  private pace = 1;
  /** Where in the activity a progress clip took over, so it plays from its own beginning. */
  private progressFrom = 0;
  /** The facing the core last reported (+1 right, -1 left), or null before the first shot. */
  private lastFacing: number | null = null;
  /** The facing the renderer mirrors by; held at the old side while a turn is pending or running. */
  private shownFacing = 1;
  /** The drawn turn waiting to play for the latest change of facing, if any. */
  private pendingTurn: string | null = null;
  /** The side he was showing when the running turn clip began. */
  private turnFromFacing: number | null = null;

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
      // A look that first has to lift the head off his paws lasts as long as any other.
      this.lookUntil = this.now + secs + LOOK_LINGER_SECS + this.timeToLeave();
      // The core's per-instance seed picks the side when the event names no direction
      // (selection.ts's lookForEvent contract); the constructor seed stays renderer-local.
      this.lookGaze = lookForEvent(at, state.seed);
    }

    // A change of facing while he is on his feet queues a drawn turn. The first shot only
    // adopts the facing, and an ineligible moment (sitting, lying, asleep) mirrors at once.
    // Until the turn clip starts and while it runs, the old facing is held so the picture does
    // not snap to the mirror while he turns; when the clip is done the new facing takes over.
    const facing = state.facing < 0 ? -1 : 1;
    if (this.lastFacing === null) {
      this.lastFacing = facing;
      this.shownFacing = facing;
    } else if (facing !== this.lastFacing) {
      this.lastFacing = facing;
      if (isTurnClip(this.clip)) {
        // A turn is already playing; it finishes and then takes the core's current facing.
        this.pendingTurn = null;
      } else if (TURN_ACTIVITIES.has(state.activity)) {
        this.pendingTurn = facing === this.shownFacing ? null : turnClip(this.shownFacing, facing);
      } else {
        this.pendingTurn = null;
        this.shownFacing = facing;
      }
    }
    if (!isTurnClip(this.clip)) {
      if (this.pendingTurn !== null && !TURN_ACTIVITIES.has(state.activity)) {
        this.pendingTurn = null;
      }
      if (this.pendingTurn === null) this.shownFacing = this.lastFacing;
    }
    if (isTurnClip(this.clip) && this.turnFromFacing !== null) {
      this.shownFacing = this.turnFromFacing;
    }

    // On the first shot, seed the selector with the activity's own clip: an overlay that
    // mounted mid-activity resumes that clip instead of playing a posture change he never
    // made. The synthetic previous posture is the target's, so no transition is chosen,
    // while an active look still applies because he is settled in it.
    let previous = this.clip;
    let previousElapsed = this.elapsed;
    if (previous === null) {
      const target = targetClip(state, "stand", this.now);
      const targetSpec = CLIPS[target.clip];
      if (!targetSpec) throw new Error(`no clip "${target.clip}" in the catalog`);
      const resumed = this.resumeAt(state, targetSpec);
      previous = target.clip;
      previousElapsed = targetSpec.loop ? resumed : 0;
      this.elapsed = resumed;
    }

    const choice = nextClip({
      state,
      now: this.now,
      previous,
      previousElapsed,
      lookUntil: this.lookUntil,
      lookGaze: this.lookGaze,
      turn: this.pendingTurn,
    });
    const activitySeconds = activityElapsed(state, this.now);

    let switched = false;
    if (this.clip === null) {
      this.clip = choice.clip;
      this.progressFrom = 0;
      switched = true;
    } else if (this.leave(choice.clip, step, activitySeconds ?? 0)) {
      this.fadeFrom = this.clip;
      this.fadeFromElapsed = this.elapsed;
      this.fade = 1;
      this.clip = choice.clip;
      this.elapsed = 0;
      this.leaving = false;
      this.progressFrom = activitySeconds ?? 0;
      switched = true;
    }
    if (switched && isTurnClip(choice.clip)) {
      const from = this.shownFacing;
      this.turnFromFacing = from;
      if (this.pendingTurn === choice.clip) this.pendingTurn = null;
      this.shownFacing = from;
    }
    if (!isTurnClip(this.clip)) {
      this.turnFromFacing = null;
      if (this.pendingTurn === null && this.lastFacing !== null) this.shownFacing = this.lastFacing;
    } else if (this.turnFromFacing !== null) {
      this.shownFacing = this.turnFromFacing;
    }
    const clip = this.clip;
    const spec = CLIPS[clip];
    if (!spec) throw new Error(`no clip "${clip}" in the catalog`);

    // A short one-shot restarts across its activity, and a long one spreads across it: the
    // activity's own clock, not the clip's, sets the frame (dog-motion.md 7.2).
    const left = state.planned_secs - this.progressFrom;
    if (this.leaving) {
      // `leave` has moved it already.
    } else if (PROGRESS_CLIPS.has(clip) && activitySeconds !== null && left > MIN_SPREAD_SECS) {
      // What is left of the activity maps onto the clip's authored seconds, so a 5 s stretch uses
      // its whole 5 s instead of freezing at its 3 s end.
      const progress = Math.min(1, Math.max(0, (activitySeconds - this.progressFrom) / left));
      this.elapsed = progress * spec.seconds;
    } else if (REPEAT_CLIPS.has(clip) && activitySeconds !== null) {
      // The scratch's 0.175 s and the tail chase's 1.0 s turn wrap while the activity runs,
      // so each repeats instead of freezing on its last frame.
      this.elapsed = activitySeconds % spec.seconds;
    } else {
      this.elapsed += Math.min(step, MAX_ANIMATION_DT) * playbackRate(state, spec.ground_speed);
      this.elapsed = withinHold(spec, this.elapsed);
    }

    if (this.fadeFrom !== null) {
      this.fade = Math.max(0, this.fade - step / FADE_SECS);
      if (this.fade === 0) {
        this.fadeFrom = null;
        this.fadeFromElapsed = 0;
      }
    }

    return {
      clip,
      posture: spec.posture,
      clipElapsed: this.elapsed,
      fadeFrom: this.fadeFrom,
      fadeFromElapsed: this.fadeFromElapsed,
      fade: this.fade,
      mirrored: this.shownFacing < 0,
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
    this.leaving = false;
    this.progressFrom = 0;
    this.lastFacing = null;
    this.shownFacing = 1;
    this.pendingTurn = null;
    this.turnFromFacing = null;
  }

  /** How long the clip on screen needs to come back to its resting posture, in seconds. */
  private timeToLeave(): number {
    const spec = this.clip === null ? undefined : CLIPS[this.clip];
    if (spec && !spec.hold && FINISHED_CLIPS.has(spec.name)) {
      const left = spec.seconds - this.elapsed;
      return left / (this.leaving ? this.pace : hurry(left));
    }
    if (!spec?.hold) return 0;
    const out = spec.seconds - spec.hold[1];
    return this.leaving ? Math.max(0, spec.seconds - this.elapsed) : out;
  }

  /**
   * Whether the clip on screen may give way to `next` now. A clip with a hold plays its way out
   * first; this moves it there, by the full step, for a machine that slept has long finished it.
   */
  private leave(next: string, step: number, activitySeconds: number): boolean {
    const spec = this.clip === null ? undefined : CLIPS[this.clip];
    if (spec && !spec.hold && FINISHED_CLIPS.has(spec.name)) return this.finish(spec, next, step, activitySeconds);
    if (!spec?.hold) return next !== this.clip;
    const [from, until] = spec.hold;
    const out = spec.seconds - until;
    if (next === this.clip) {
      // Called back while leaving: he turns round where he is.
      if (this.leaving) this.elapsed = (from * Math.max(0, spec.seconds - this.elapsed)) / out;
      this.leaving = false;
      return false;
    }
    if (!this.leaving) {
      this.leaving = true;
      if (this.elapsed < from) {
        // Not all the way in yet: out from the same depth.
        this.elapsed = spec.seconds - (out * this.elapsed) / from;
      } else {
        this.fadeFrom = this.clip;
        this.fadeFromElapsed = this.elapsed;
        this.fade = 1;
        this.elapsed = until;
      }
    }
    this.elapsed += step;
    if (this.elapsed < spec.seconds) return false;
    this.elapsed = spec.seconds - 1 / spec.fps;
    return true;
  }

  /** Play a movement that was called off to its end. True once the next clip may begin. */
  private finish(spec: ClipSpec, next: string, step: number, activitySeconds: number): boolean {
    if (!this.leaving) {
      if (next === spec.name) return false;
      // Hardly begun, he is still where he rests.
      if (this.elapsed < BARELY_SECS) return true;
      this.leaving = true;
      this.elapsed = Math.min(this.elapsed, spec.seconds);
      this.pace = hurry(spec.seconds - this.elapsed);
    }
    this.elapsed += step * this.pace;
    if (this.elapsed < spec.seconds) return false;
    if (next === spec.name) {
      // The same movement was asked for again in the meantime: it begins anew.
      this.leaving = false;
      this.elapsed = 0;
      this.progressFrom = activitySeconds;
      return false;
    }
    this.elapsed = spec.seconds - 1 / spec.fps;
    return true;
  }

  /**
   * How far into its clip an activity already under way is when the engine first sees it: an
   * overlay that mounted mid-walk joins the walk. A loop wraps, a one-shot cannot run past its
   * end. `started <= 0` and a start in the future mean "just started" (R13). Later activities are
   * seen from their start, and their clips begin at their beginning.
   */
  private resumeAt(state: StateMsg, spec: ClipSpec): number {
    const elapsed = activityElapsed(state, this.now);
    if (elapsed === null) return 0;
    return spec.loop ? withinHold(spec, elapsed) : Math.min(elapsed, spec.seconds);
  }
}

/** How fast to play what is left of a movement that was called off. */
function hurry(left: number): number {
  return Math.min(HURRY, Math.max(1, left / HURRY_SECS));
}

/** A clip with a hold repeats the hold and nothing else until he leaves it. */
function withinHold(spec: ClipSpec, elapsed: number): number {
  if (!spec.hold) return elapsed;
  const [from, until] = spec.hold;
  return elapsed < until ? elapsed : from + ((elapsed - from) % (until - from));
}
