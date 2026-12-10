import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";
import { defineVitestProject } from "@nuxt/test-utils/config";

// Two projects, so the pure library tests stay independent of Nuxt: the unit project runs
// them on plain Vitest with happy-dom, and only the page tests that mount components are
// built in Nuxt's test environment.
export default defineConfig({
  test: {
    projects: [
      {
        test: {
          name: "unit",
          include: ["app/lib/**/*.test.ts"],
          environment: "happy-dom",
        },
      },
      await defineVitestProject({
        test: {
          name: "nuxt",
          include: [
            "app/pages/**/*.test.ts",
            "app/components/**/*.test.ts",
            "app/composables/**/*.test.ts",
          ],
          environment: "nuxt",
          environmentOptions: {
            nuxt: {
              rootDir: fileURLToPath(new URL(".", import.meta.url)),
              domEnvironment: "happy-dom",
            },
          },
        },
      }),
    ],
  },
});
