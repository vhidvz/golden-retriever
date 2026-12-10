import type { RouterConfig } from "@nuxt/schema";
import { createWebHashHistory } from "vue-router";

// Hash history keeps the panel's internal navigation inside its bundled index.html document.
// The overlay loads its own generated overlay/index.html document, so it needs no hash route.
// Nuxt evaluates this module during `nuxt generate` too, where a browser history does not
// exist; null keeps Nuxt's default (memory history) on that side.
export default {
  history: (base) => (import.meta.client ? createWebHashHistory(base) : null),
} satisfies RouterConfig;
