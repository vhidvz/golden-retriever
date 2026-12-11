// Record the dog's poses for the Blender bake. Build-time only; the runtime never runs this.
//
// Usage (run from the app directory, where tsx is installed):
//   pnpm exec tsx ../tools/dog/record.ts --clip walk --growth 1 --out /tmp/poses-walk.json
//   pnpm exec tsx ../tools/dog/record.ts --all --growth 1 --out /tmp/poses-all.json
//
// Exit 0 on success, 2 on a usage or argument error, 1 when a clip is not in the catalog.

import { writeFileSync } from "node:fs";
import { recordAll, recordClip, type PosesFile } from "../../app/app/lib/dog/record";

interface Args {
  clip: string | null;
  all: boolean;
  growth: number;
  out: string;
}

function fail(message: string): never {
  console.error(message);
  process.exit(2);
}

function parseArgs(argv: string[]): Args {
  let clip: string | null = null;
  let all = false;
  let growth = 1;
  let out: string | null = null;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--clip") {
      clip = argv[i + 1] ?? fail("--clip needs a clip name");
      i += 1;
    } else if (arg === "--all") {
      all = true;
    } else if (arg === "--growth") {
      const value = argv[i + 1];
      if (value === undefined) fail("--growth needs a number between 0 and 1");
      growth = Number(value);
      i += 1;
    } else if (arg === "--out") {
      out = argv[i + 1] ?? fail("--out needs a file path");
      i += 1;
    } else {
      fail(`unknown argument "${arg}"`);
    }
  }

  if (out === null) fail("--out <file> is required");
  if (all === (clip !== null)) fail("pass exactly one of --clip <name> or --all");
  if (!Number.isFinite(growth) || growth < 0 || growth > 1) {
    fail("--growth must be a number between 0 and 1");
  }
  return { clip, all, growth, out };
}

const args = parseArgs(process.argv.slice(2));

let file: PosesFile;
try {
  file = args.all ? recordAll(args.growth) : recordClip(args.clip ?? "", args.growth);
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
}

writeFileSync(args.out, `${JSON.stringify(file)}\n`);
for (const clip of file.clips) {
  console.log(`${clip.name}: ${clip.frames.length} frames @ ${clip.fps} fps`);
}
console.log(`${args.out}: ${file.clips.length} clip(s), growth ${file.growth}`);
