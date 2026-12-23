// Where he is drawn along the strip. The core moves him by its own clock, but a dog who is lying
// down must get up before he can go, and one who arrived late must walk the rest. This keeps the
// drawn body on its own feet: he moves only while a walking clip plays, at the speed the clip is
// played at, and never slides (dog-motion.md 4.4). Pure: a target in, a place and the state to
// animate out.

import type { StateMsg } from "../api";
import { easeX } from "../frame";

/** Behind by less than this many standing heights, a resting dog stays where he is. */
const SETTLED = 0.12;
/** Farther behind than this he was not walking: the strip or the machine jumped. */
const LOST = 8;
/** His unhurried pace when he walks the last of the way, in standing heights per second. */
const HOMEWARD = 0.6;
/** He makes up lost ground by at most this much over the core's own speed. */
const CATCH_UP = 1.5;
/** The core reports its position about four times a second; a guess is good for this long. */
const GUESS_SECS = 0.5;

export interface Drawn {
  x: number;
  /** The state to animate: the core's own, or a walk while he still has some way to go. */
  state: StateMsg;
}

export class Stride {
  private x = -1;
  private speed = 0;
  private target = -1;
  private sinceTarget = 0;
  private homeward = false;

  /** Forget his place, e.g. after the window changed size: the next call puts him there. */
  reset(): void {
    this.x = -1;
    this.target = -1;
    this.speed = 0;
    this.homeward = false;
  }

  /**
   * One step of `dt` seconds toward `target`. `moving` says whether the clip on screen is a
   * walking one: until it is, his feet stay where they are.
   */
  advance(dt: number, target: number, state: StateMsg, moving: boolean): Drawn {
    const height = Math.max(24, state.size_px * state.scale);
    if (target !== this.target) {
      this.target = target;
      this.sinceTarget = 0;
    } else {
      this.sinceTarget = Math.min(GUESS_SECS, this.sinceTarget + dt);
    }
    if (this.x < 0 || Math.abs(target - this.x) > LOST * height) {
      this.x = target;
      this.speed = 0;
      this.homeward = false;
      return { x: this.x, state };
    }
    if (state.being_dragged) {
      this.x = easeX(this.x, target, dt);
      this.speed = 0;
      this.homeward = false;
      return { x: this.x, state };
    }

    const travelling = state.activity === "walk" || state.activity === "zoomies";
    if (travelling) {
      this.homeward = false;
      if (!moving) {
        this.speed = 0;
        return { x: this.x, state };
      }
      const pace = Math.max(Math.abs(state.speed_px), 0.2 * height);
      // Between two reports the core keeps walking, and so does the point he follows.
      const ahead = target + Math.sign(state.facing || 1) * Math.abs(state.speed_px) * this.sinceTarget;
      return this.walk(dt, ahead, pace, pace * CATCH_UP, state);
    }

    const left = target - this.x;
    if (Math.abs(left) > SETTLED * height) this.homeward = true;
    else if (Math.abs(left) < 0.02 * height) this.homeward = false;
    if (!this.homeward) {
      this.speed = 0;
      return { x: this.x, state };
    }
    const facing = left < 0 ? -1 : 1;
    const going: StateMsg = { ...state, activity: "walk", variant: 0, facing };
    if (!moving) {
      this.speed = 0;
      return { x: this.x, state: { ...going, speed_px: HOMEWARD * height } };
    }
    return this.walk(dt, target, HOMEWARD * height, HOMEWARD * height, going);
  }

  /** Walk toward `to`: at the pace when he is on it, a little faster or slower when he is not. */
  private walk(dt: number, to: number, pace: number, most: number, state: StateMsg): Drawn {
    const lag = to - this.x;
    const toward = Math.sign(state.facing || 1) * lag;
    const want = Math.min(most, Math.max(0, pace + 1.6 * toward));
    this.speed += (want - this.speed) * Math.min(1, dt * 5);
    const step = Math.min(this.speed * dt, Math.max(0, toward));
    this.x += Math.sign(state.facing || 1) * step;
    return { x: this.x, state: { ...state, speed_px: dt > 0 ? step / dt : this.speed } };
  }
}
