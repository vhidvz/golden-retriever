// A complete `StateMsg` for the selector and engine tests, so a test overrides only the
// fields it reads. The type import is erased at compile time: the unit tests and the Node
// bake tools never load the Tauri module. Task 6 extends this factory with the fields the
// engine needs beyond what the core sends today.

import type { StateMsg } from "../../api";

export function state(overrides: Partial<StateMsg> = {}): StateMsg {
  return {
    name: "Rex",
    activity: "stand",
    variant: 0,
    intensity: 0.5,
    started: 0,
    planned_secs: 0,
    seed: 1,
    x_frac: 0.5,
    speed_px: 0,
    facing: 1,
    hidden: false,
    privacy: false,
    quiet: false,
    growth: 0.9,
    scale: 1,
    stage: "adult",
    age_days: 365,
    size_px: 420,
    valence: 0.5,
    arousal: 0.3,
    sleepiness: 0.2,
    confusion: 0,
    being_dragged: false,
    ducked: false,
    user_here: true,
    food_out: false,
    water_out: false,
    at_park: false,
    load: 0,
    ...overrides,
  };
}
