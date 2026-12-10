<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { LifeStatus, StateMsg } from "~/lib/api";
import { drawVectorDog } from "~/lib/dog/vector";
import { easeX, targetX } from "~/lib/frame";

// The overlay renderer: a transparent, click-through strip along the bottom of the screen.
// The placeholder body it draws, and why it is still a placeholder (D-011), live with the
// drawing in lib/dog/vector.ts.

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

  const target = targetX(state, w);
  // Ease towards the reported position so 4 Hz updates still read as walking.
  shownX = shownX < 0 ? target : easeX(shownX, target, dt);
  drawVectorDog(ctx, state, now, shownX, w, h);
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
