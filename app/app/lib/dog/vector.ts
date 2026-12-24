// The placeholder vector body: the dog silhouette drawn from the renderer contract
// (`StateMsg`), moved out of the overlay component so the sprite canvas can fall back to it.
// It only draws; the caller owns the loop, the hidden/ducked guard and clearing the strip.
//
// PLACEHOLDER BODY. This draws a simple silhouette from the renderer contract (`StateMsg`)
// so the whole loop — simulation, events, window — runs end to end. The real body (the
// previous project's skinned model and baked coat sprites) needs the renderer spike recorded
// in the superrepo's docs/golden-retriever/decisions.md (D-011) before it is ported.
//
// Plain TypeScript with relative imports only, so the unit test and the overlay build share
// it without a Nuxt alias.

import type { StateMsg } from "../api";
import { groundY } from "../frame";

/**
 * Draw the placeholder dog for `state` at the eased position `shownX`, on the ground line of
 * a `width` by `height` strip (in CSS pixels). The caller has already decided the body is
 * visible and cleared the canvas, so this draws only.
 */
export function drawVectorDog(
  ctx: CanvasRenderingContext2D,
  state: StateMsg,
  now: number,
  shownX: number,
  width: number,
  height: number,
): void {
  // The caller framed the strip it cleared; the body is placed by `shownX` and the ground
  // line, so the width is part of the shared renderer signature only.
  void width;

  const bodyHeight = Math.max(24, state.size_px * state.scale);
  const length = bodyHeight * 1.35;
  const ground = groundY(height, bodyHeight);
  const lying = ["lie", "sleep", "roll"].includes(state.activity);
  const sitting = state.activity === "sit";
  const moving = Math.abs(state.speed_px) > 1;

  ctx.save();
  ctx.translate(shownX, ground);
  ctx.scale(state.facing < 0 ? -1 : 1, 1);
  const coat = `hsl(38 ${55 + state.growth * 10}% ${62 - state.growth * 8}%)`;
  ctx.fillStyle = coat;
  ctx.strokeStyle = "rgba(60, 40, 15, 0.35)";
  ctx.lineWidth = 1.5;

  const bodyY = lying ? -bodyHeight * 0.28 : -bodyHeight * 0.62;
  const legLen = lying ? 0 : bodyHeight * 0.42;
  const stride = moving ? Math.sin(now / 90) * bodyHeight * 0.12 : 0;

  // Legs.
  if (!lying) {
    for (const [x, phase] of [[-length * 0.32, 1], [-length * 0.22, -1], [length * 0.22, -1], [length * 0.3, 1]] as const) {
      const back = x < 0;
      const len = sitting && back ? legLen * 0.35 : legLen;
      ctx.beginPath();
      ctx.roundRect(x + stride * phase - bodyHeight * 0.05, bodyY + bodyHeight * 0.1, bodyHeight * 0.1, len, bodyHeight * 0.04);
      ctx.fill();
      ctx.stroke();
    }
  }
  // Body.
  ctx.beginPath();
  const tilt = sitting ? -0.35 : 0;
  ctx.save();
  ctx.translate(0, bodyY + bodyHeight * 0.12);
  ctx.rotate(tilt);
  ctx.ellipse(0, 0, length * 0.42, bodyHeight * (lying ? 0.22 : 0.26), 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.stroke();
  ctx.restore();
  // Tail: wags faster when he is pleased and excited.
  const wag = Math.sin(now / (120 - 60 * state.arousal)) * (0.2 + 0.5 * Math.max(0, state.valence));
  ctx.save();
  ctx.translate(-length * 0.42, bodyY + (sitting ? bodyHeight * 0.3 : 0));
  ctx.rotate(-0.6 + wag);
  ctx.beginPath();
  ctx.ellipse(-bodyHeight * 0.2, 0, bodyHeight * 0.24, bodyHeight * 0.06, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
  // Head.
  const headY = lying ? bodyY - bodyHeight * 0.05 : bodyY - bodyHeight * (sitting ? 0.45 : 0.3);
  const headX = length * (sitting ? 0.25 : 0.42);
  ctx.beginPath();
  ctx.ellipse(headX, headY, bodyHeight * 0.2, bodyHeight * 0.17, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.stroke();
  ctx.beginPath();
  ctx.ellipse(headX + bodyHeight * 0.2, headY + bodyHeight * 0.05, bodyHeight * 0.12, bodyHeight * 0.08, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.stroke();
  // Ear, eye, nose.
  ctx.fillStyle = `hsl(32 55% 45%)`;
  ctx.beginPath();
  ctx.ellipse(headX - bodyHeight * 0.06, headY + bodyHeight * 0.04, bodyHeight * 0.06, bodyHeight * 0.13, 0.2, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = "#2a1c10";
  const eyesClosed = state.activity === "sleep" || state.sleepiness > 0.8;
  if (eyesClosed) {
    ctx.fillRect(headX + bodyHeight * 0.05, headY - bodyHeight * 0.04, bodyHeight * 0.06, bodyHeight * 0.012);
  } else {
    ctx.beginPath();
    ctx.arc(headX + bodyHeight * 0.08, headY - bodyHeight * 0.04, bodyHeight * 0.025, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.beginPath();
  ctx.arc(headX + bodyHeight * 0.31, headY + bodyHeight * 0.03, bodyHeight * 0.035, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
}
