// The picture manifest's shape. The bake tool (`tools/dog/`) writes it; the runtime parses it
// and draws from it. Both sides read these types, so the pictures and the selector cannot
// disagree about what a set or a clip is. Plain TypeScript with relative imports only: no DOM,
// no framework (the Node bake tools import this module too).

export type Posture = "stand" | "sit" | "lie" | "sleep_side" | "sleep_curl" | "sleep_chin";
export type Gaze = "front" | "left" | "right" | "up" | "down";

export interface ClipInfo {
  name: string;
  posture: Posture;
  fps: number;
  frames: number;
  loop: boolean;
  gaze: Gaze;
  ground_speed: number | null; // standing heights per second; null for in-place clips
  pose_hash: string;
}

export interface AssetSet {
  id: string;
  growth: number;
  bake_height_px: number; // the dog's standing height in this set's baked frame (adult 672)
  frame: { width: number; height: number };
  ground: number; // 0..1: where the paws sit in the frame
  complete: boolean;
  /** An old-age set (grey muzzle, heavier gait), selected only in the mature stage. */
  old?: boolean;
  clips: ClipInfo[];
}

export interface Manifest {
  version: 1;
  sets: AssetSet[];
}

export interface DogEvent {
  name: string;
  args: Record<string, unknown>;
}

export interface Shot {
  clip: string;
  posture: Posture;
  clipElapsed: number; // seconds of the clip played
  fadeFrom: string | null; // the clip fading out
  fadeFromElapsed: number;
  fade: number; // 0..1 weight of fadeFrom
  mirrored: boolean;
}
