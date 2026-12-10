<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { LifeStatus, StateMsg } from "~/lib/api";
import { easeX, groundY, targetX } from "~/lib/frame";

// The overlay renderer: a transparent, click-through strip along the bottom of the screen.
//
// PLACEHOLDER BODY. This draws a simple silhouette from the renderer contract (`StateMsg`)
// so the whole loop — simulation, events, window — runs end to end. The real body (the
// previous project's skinned model and baked coat sprites) needs the renderer spike recorded
// in the superrepo's docs/golden-retriever/decisions.md (D-011) before it is ported.

const stage = ref<HTMLCanvasElement | null>(null);

let ctx: CanvasRenderingContext2D | null = null;
let state: StateMsg | null = null;
let shownX = -1;
let lastFrame = 0;
let frame = 0;
let disposed = false;
let stopListening: (() => void) | null = null;

function resize(): void {
  const canvas = stage.value;
  if (!canvas) return;
  const ratio = window.devicePixelRatio || 1;
  canvas.width = Math.round(window.innerWidth * ratio);
  canvas.height = Math.round(window.innerHeight * ratio);
  ctx?.setTransform(ratio, 0, 0, ratio, 0, 0);
}

function draw(now: number): void {
  const dt = Math.min(0.1, (now - lastFrame) / 1000);
  lastFrame = now;
  frame = requestAnimationFrame(draw);
  if (!ctx) return;
  const w = window.innerWidth;
  const h = window.innerHeight;
  ctx.clearRect(0, 0, w, h);
  if (!state || state.hidden || state.ducked) return;

  const height = Math.max(24, state.size_px * state.scale);
  const length = height * 1.35;
  const target = targetX(state, w);
  // Ease towards the reported position so 4 Hz updates still read as walking.
  shownX = shownX < 0 ? target : easeX(shownX, target, dt);
  const ground = groundY(h);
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

  const bodyY = lying ? -height * 0.28 : -height * 0.62;
  const legLen = lying ? 0 : height * 0.42;
  const stride = moving ? Math.sin(now / 90) * height * 0.12 : 0;

  // Legs.
  if (!lying) {
    for (const [x, phase] of [[-length * 0.32, 1], [-length * 0.22, -1], [length * 0.22, -1], [length * 0.3, 1]] as const) {
      const back = x < 0;
      const len = sitting && back ? legLen * 0.35 : legLen;
      ctx.beginPath();
      ctx.roundRect(x + stride * phase - height * 0.05, bodyY + height * 0.1, height * 0.1, len, height * 0.04);
      ctx.fill();
      ctx.stroke();
    }
  }
  // Body.
  ctx.beginPath();
  const tilt = sitting ? -0.35 : 0;
  ctx.save();
  ctx.translate(0, bodyY + height * 0.12);
  ctx.rotate(tilt);
  ctx.ellipse(0, 0, length * 0.42, height * (lying ? 0.22 : 0.26), 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.stroke();
  ctx.restore();
  // Tail: wags faster when he is pleased and excited.
  const wag = Math.sin(now / (120 - 60 * state.arousal)) * (0.2 + 0.5 * Math.max(0, state.valence));
  ctx.save();
  ctx.translate(-length * 0.42, bodyY + (sitting ? height * 0.3 : 0));
  ctx.rotate(-0.6 + wag);
  ctx.beginPath();
  ctx.ellipse(-height * 0.2, 0, height * 0.24, height * 0.06, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
  // Head.
  const headY = lying ? bodyY - height * 0.05 : bodyY - height * (sitting ? 0.45 : 0.3);
  const headX = length * (sitting ? 0.25 : 0.42);
  ctx.beginPath();
  ctx.ellipse(headX, headY, height * 0.2, height * 0.17, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.stroke();
  ctx.beginPath();
  ctx.ellipse(headX + height * 0.2, headY + height * 0.05, height * 0.12, height * 0.08, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.stroke();
  // Ear, eye, nose.
  ctx.fillStyle = `hsl(32 55% 45%)`;
  ctx.beginPath();
  ctx.ellipse(headX - height * 0.06, headY + height * 0.04, height * 0.06, height * 0.13, 0.2, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = "#2a1c10";
  const eyesClosed = state.activity === "sleep" || state.sleepiness > 0.8;
  if (eyesClosed) {
    ctx.fillRect(headX + height * 0.05, headY - height * 0.04, height * 0.06, height * 0.012);
  } else {
    ctx.beginPath();
    ctx.arc(headX + height * 0.08, headY - height * 0.04, height * 0.025, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.beginPath();
  ctx.arc(headX + height * 0.31, headY + height * 0.03, height * 0.035, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
}

async function initialize(): Promise<void> {
  try {
    const status = await invoke<LifeStatus>("life_status");
    state = status.state;
  } catch {
    // The core will push a state shortly; until then nothing is drawn.
  }
  if (disposed) return;
  let stop: (() => void) | null = null;
  try {
    stop = await listen<StateMsg>("buddy-state", (event) => {
      state = event.payload;
    });
  } catch {
    return;
  }
  if (disposed) {
    stop();
    return;
  }
  stopListening = stop;
  frame = requestAnimationFrame(draw);
}

onMounted(() => {
  ctx = stage.value?.getContext("2d") ?? null;
  lastFrame = performance.now();
  resize();
  window.addEventListener("resize", resize);
  void initialize();
});

onUnmounted(() => {
  disposed = true;
  stopListening?.();
  stopListening = null;
  window.removeEventListener("resize", resize);
  if (frame !== 0) cancelAnimationFrame(frame);
});
</script>

<template>
  <canvas ref="stage" class="overlay-canvas" />
</template>
