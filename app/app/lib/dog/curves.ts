// Small numeric helpers the motion modules share. Pure and deterministic: a recording is the
// same on every run and platform.

export const TAU = Math.PI * 2;

export function clamp(value: number, lo: number, hi: number): number {
  return value < lo ? lo : value > hi ? hi : value;
}

export function lerp(a: number, b: number, t: number): number {
  return a + (b - a) * t;
}

export function smoothstep(edge0: number, edge1: number, x: number): number {
  const t = clamp((x - edge0) / Math.max(1e-9, edge1 - edge0), 0, 1);
  return t * t * (3 - 2 * t);
}

/** 0 before `a`, eased to 1 at `b`, held to `c`, eased back to 0 at `d`. */
export function envelope(x: number, a: number, b: number, c: number, d: number): number {
  return smoothstep(a, b, x) * (1 - smoothstep(c, d, x));
}

/**
 * A curve through `points` (sorted by time) with a continuous speed. The tangents are limited so
 * the curve never leaves the range of the two points it runs between: a body moving through key
 * poses neither stops at each one nor swings past it.
 */
export function spline(points: readonly (readonly [number, number])[], x: number): number {
  const last = points.length - 1;
  if (x <= points[0]![0]) return points[0]![1];
  if (x >= points[last]![0]) return points[last]![1];
  let i = 0;
  while (x > points[i + 1]![0]) i += 1;
  const slope = (k: number) =>
    (points[k + 1]![1] - points[k]![1]) / (points[k + 1]![0] - points[k]![0]);
  const tangent = (k: number) => {
    if (k === 0 || k === last) return 0;
    const before = slope(k - 1);
    const after = slope(k);
    return before * after <= 0 ? 0 : (2 * before * after) / (before + after);
  };
  const [x0, y0] = points[i]!;
  const [x1, y1] = points[i + 1]!;
  const h = x1 - x0;
  const t = (x - x0) / h;
  const t2 = t * t;
  const t3 = t2 * t;
  return (
    (2 * t3 - 3 * t2 + 1) * y0 +
    (t3 - 2 * t2 + t) * h * tangent(i) +
    (3 * t2 - 2 * t3) * y1 +
    (t3 - t2) * h * tangent(i + 1)
  );
}

/** A deterministic PRNG: integer-only so a recording is stable across runs (and platforms). */
export function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** FNV-1a: a stable per-clip seed, so each clip's idle noise is its own but never changes. */
export function seedForClip(name: string): number {
  let hash = 2166136261;
  for (let i = 0; i < name.length; i += 1) {
    hash ^= name.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}
