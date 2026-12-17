import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildInstallManifest, installSets } from "./install.mjs";
import { mergeSets } from "./merge.mjs";

const COMPLETE = "tools/dog/fixtures/complete";

function tempCopy(t) {
  const dir = mkdtempSync(join(tmpdir(), "dog-install-"));
  cpSync(COMPLETE, dir, { recursive: true });
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test("an install manifest wraps the checked set and copies it under its id", async (t) => {
  const out = mkdtempSync(join(tmpdir(), "dog-install-out-"));
  t.after(() => rmSync(out, { recursive: true, force: true }));
  const { install, target } = await installSets([COMPLETE], out);
  assert.equal(install.version, 1);
  assert.equal(install.sets.length, 1);
  assert.equal(install.sets[0].id, "fixture_complete");
  const onDisk = JSON.parse(readFileSync(join(target, "manifest.json"), "utf8"));
  assert.equal(onDisk.version, 1);
  assert.equal(onDisk.sets[0].clips.length, 2);
  assert.match(readFileSync(join(target, "fixture_complete", "manifest.json"), "utf8"), /fixture_complete/);
});

test("a broken set is refused and the previous install is preserved", async (t) => {
  const broken = mkdtempSync(join(tmpdir(), "dog-install-broken-"));
  t.after(() => rmSync(broken, { recursive: true, force: true }));
  cpSync("tools/dog/fixtures/broken", broken, { recursive: true });
  const out = tempCopy(t);
  await assert.rejects(async () => {
    await installSets([broken], out);
  }, /not a shippable set/);
  assert.match(readFileSync(join(out, "manifest.json"), "utf8"), /fixture_complete/);
});

test("merging identical geometry parts unions their clips and refuses duplicates", async (t) => {
  const a = tempCopy(t);
  const b = tempCopy(t);
  const out = mkdtempSync(join(tmpdir(), "dog-merge-out-"));
  t.after(() => rmSync(out, { recursive: true, force: true }));
  await assert.rejects(async () => {
    await mergeSets([a, b], out);
  }, /both contain clip/);
  // A distinct clip name in the second part merges cleanly.
  const manifest = JSON.parse(readFileSync(join(b, "manifest.json"), "utf8"));
  manifest.clips = [{ ...manifest.clips[1], name: "sit_idle" }];
  const { writeFileSync } = await import("node:fs");
  writeFileSync(join(b, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
  cpSync(join(b, "stand_idle"), join(b, "sit_idle"), { recursive: true });
  const merged = await mergeSets([a, b], out);
  assert.equal(merged.manifest.clips.length, 3);
  assert.equal(merged.manifest.complete, true);
});
