import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

// The CLI guards once compared `import.meta.url` with `file://${process.argv[1]}`, which never
// matched on Windows (backslashes and a drive letter): the tools exited 0 and did nothing.
test("the merge and install CLIs run when invoked as scripts", (t) => {
  const usage = [
    ["tools/dog/merge.mjs", "usage: node tools/dog/merge.mjs"],
    ["tools/dog/install.mjs", "usage: node tools/dog/install.mjs"],
  ];
  for (const [script, expected] of usage) {
    const result = spawnSync(process.execPath, [script], { encoding: "utf8" });
    assert.equal(result.status, 2, `${script}: no arguments is a usage error`);
    assert.match(result.stderr, new RegExp(expected), `${script}: names its usage`);
  }

  const a = tempCopy(t);
  const b = tempCopy(t);
  const manifest = JSON.parse(readFileSync(join(b, "manifest.json"), "utf8"));
  manifest.clips = [{ ...manifest.clips[1], name: "sit_idle" }];
  writeFileSync(join(b, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
  cpSync(join(b, "stand_idle"), join(b, "sit_idle"), { recursive: true });
  const merged = mkdtempSync(join(tmpdir(), "dog-merge-cli-"));
  t.after(() => rmSync(merged, { recursive: true, force: true }));
  const result = spawnSync(process.execPath, ["tools/dog/merge.mjs", "--set", a, "--set", b, "--out", merged], { encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /merge: 3 clip\(s\)/);
  assert.equal(JSON.parse(readFileSync(join(merged, "manifest.json"), "utf8")).clips.length, 3);

  const installed = mkdtempSync(join(tmpdir(), "dog-install-cli-"));
  t.after(() => rmSync(installed, { recursive: true, force: true }));
  const install = spawnSync(process.execPath, ["tools/dog/install.mjs", "--set", merged, "--out", installed], { encoding: "utf8" });
  assert.equal(install.status, 0, install.stderr);
  assert.match(install.stdout, /install: 1 set\(s\), 3 clip\(s\)/);
  assert.equal(JSON.parse(readFileSync(join(installed, "manifest.json"), "utf8")).sets.length, 1);
});
