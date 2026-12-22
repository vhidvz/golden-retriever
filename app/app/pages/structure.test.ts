import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// Structural checks over the source, not a mounted page: the dog, the store and the styles
// are properties of the files themselves, so reading them is the honest test.

/** A file's text, resolved next to this test. */
function source(file: string): string {
  return readFileSync(fileURLToPath(new URL(file, import.meta.url)), "utf8");
}

const PAGES = ["talk.vue", "train.vue", "journal.vue", "about.vue", "skills.vue", "notices.vue", "apps.vue"];

describe("The mind pages' structure", () => {
  it("renders no desktop dog (D-039)", () => {
    for (const page of PAGES) {
      expect(source(page), page).not.toContain("DogCanvas");
    }
  });

  it("opens no store; the shell is the only database client", () => {
    for (const page of PAGES) {
      const text = source(page);
      // The pages reach the core only through the typed wrappers in ~/lib/api.
      expect(text, page).toContain('from "~/lib/api"');
      expect(text, page).not.toContain("@tauri-apps");
      expect(text, page).not.toMatch(/rusqlite|SqlitePool|buddy_core/);
    }
  });

  it("gives every control a visible focus ring", () => {
    const css = source("../assets/css/main.css");
    expect(css).toMatch(/:focus-visible/);
    for (const selector of [
      "a:focus-visible",
      "button:focus-visible",
      "input:focus-visible",
      "select:focus-visible",
      "textarea:focus-visible",
    ]) {
      expect(css, selector).toContain(selector);
    }
  });

  it("keeps the live regions in the accessibility tree, hidden but not display:none", () => {
    const css = source("../assets/css/main.css");
    const start = css.indexOf(".sr-only");
    expect(start).toBeGreaterThan(-1);
    const open = css.indexOf("{", start);
    const body = css.slice(open, css.indexOf("}", open));
    expect(body).toContain("position: absolute");
    expect(body).not.toContain("display: none");
  });

  // A command registered in the Tauri handler but missing from build.rs or a window's
  // capability is rejected at runtime; this happened once with skill_approval_revoke.
  it("registers every Tauri command in build.rs and a window capability", () => {
    const lib = source("../../src-tauri/src/lib.rs");
    const start = lib.indexOf("tauri::generate_handler![");
    expect(start).toBeGreaterThan(-1);
    const handlers: string[] = [];
    for (const line of lib.slice(start).split("\n").slice(1)) {
      const trimmed = line.trim();
      if (trimmed.startsWith("])")) break;
      if (!trimmed || trimmed.startsWith("//")) continue;
      const name = trimmed.replace(/,$/, "").split("::").pop();
      if (name) handlers.push(name);
    }
    expect(handlers.length).toBeGreaterThan(0);

    const build = source("../../src-tauri/build.rs");
    const bStart = build.indexOf("const COMMANDS");
    const bEnd = build.indexOf("];", bStart);
    const declared = [...build.slice(bStart, bEnd).matchAll(/"([^"]+)"/g)].map((match) => match[1] ?? "");
    expect([...declared].sort()).toEqual([...handlers].sort());

    const permissions = new Set(
      ["panel.json", "overlay.json"].flatMap((file) => {
        const document = JSON.parse(source(`../../src-tauri/capabilities/${file}`)) as { permissions: string[] };
        return document.permissions;
      }),
    );
    const missing = handlers.filter((name) => !permissions.has(`allow-${name.replace(/_/g, "-")}`));
    expect(missing, "every command needs an allow permission in a window capability").toEqual([]);
  });

  it("uses one list pattern across the Models, Train and Journal lists", () => {
    const css = source("../assets/css/main.css");
    for (const selector of [".known", ".memories", ".days ul"]) {
      const start = css.indexOf(selector);
      expect(start, selector).toBeGreaterThan(-1);
      const open = css.indexOf("{", start);
      const body = css.slice(open, css.indexOf("}", open));
      expect(body, selector).toContain("list-style: none");
      expect(body, selector).toContain("display: flex");
    }
  });
});
