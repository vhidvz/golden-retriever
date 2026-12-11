import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkSet } from "./check.mjs";

const COMPLETE = "tools/dog/fixtures/complete";

function tempCopy(t) {
  const dir = mkdtempSync(join(tmpdir(), "dog-check-"));
  cpSync(COMPLETE, dir, { recursive: true });
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function readManifest(dir) {
  return JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
}

function writeManifest(dir, manifest) {
  writeFileSync(join(dir, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
}

test("a complete fixture has no findings", async () => {
  const { findings } = await checkSet("tools/dog/fixtures/complete");
  assert.deepEqual(findings, []);
});

test("a missing frame is named with its path", async () => {
  const { findings } = await checkSet("tools/dog/fixtures/broken");
  assert.equal(findings.length, 1);
  assert.match(findings[0], /walk\/007\.webp/);
});

test("a duplicate clip name is rejected once", async (t) => {
  const dir = tempCopy(t);
  const manifest = readManifest(dir);
  manifest.clips.push(structuredClone(manifest.clips[1]));
  writeManifest(dir, manifest);

  const { findings } = await checkSet(dir);
  assert.equal(findings.length, 1);
  assert.match(findings[0], /duplicate clip name "stand_idle"/);
});

test("an extra frame file beyond the declared count is named", async (t) => {
  const dir = tempCopy(t);
  cpSync(join(dir, "walk", "000.webp"), join(dir, "walk", "008.webp"));

  const { findings } = await checkSet(dir);
  assert.equal(findings.length, 1);
  assert.match(findings[0], /walk\/008\.webp/);
  assert.match(findings[0], /extra frame/);
});
