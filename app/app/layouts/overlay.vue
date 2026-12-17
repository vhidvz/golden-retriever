<template>
  <slot />
</template>

<style>
/* The overlay window floats over the desktop: no page background, no scrollbars. The
   rules live here rather than in global CSS so the panel keeps its paper background.
   `html:root` outranks the `:root` token rule that paints the panel's paper colour. */
html:root,
body {
  margin: 0;
  padding: 0;
  background: transparent;
  overflow: hidden;
}

.overlay-canvas {
  display: block;
  width: 100vw;
  height: 100vh;
  cursor: grab;
  touch-action: none;
}

.overlay-canvas:active {
  cursor: grabbing;
}
</style>
