import tailwindcss from "@tailwindcss/vite";

// One client-only app, statically generated into app/dist as two documents: the panel
// (index.html, with hash routing for its internal pages) and the overlay (overlay/index.html,
// loaded through the Tauri URL "overlay").
export default defineNuxtConfig({
  ssr: false,
  srcDir: "app",
  compatibilityDate: "2026-12-10",
  css: ["~/assets/css/main.css"],
  devtools: { enabled: false },
  // Keep the strictness the React-era tsconfig had; Nuxt 4 merges this into the
  // generated project-reference configs.
  typescript: {
    tsConfig: {
      compilerOptions: {
        noUnusedLocals: true,
        noUnusedParameters: true,
      },
    },
  },
  vite: { plugins: [tailwindcss()] },
});
