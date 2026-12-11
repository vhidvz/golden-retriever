# The baked set checker

`check.mjs` validates one baked picture set before it ships. The bake (Tasks 12–13) writes one
directory per growth set; the installer and the app consume it. This tool is plain Node — the
standard library only, no build step, no import of the app's TypeScript. It mirrors the manifest
schema from `app/app/lib/dog/types.ts` on purpose (recorded in the plan's R4): a schema change
must update both sides, and the independence is what lets the checker catch a drift rather than
share it.

## Usage

```sh
node tools/dog/check.mjs <set-dir>
```

Exit codes:

- `0` — the set is clean; the tool prints `<set-dir>: ok`.
- `1` — the set has findings; every finding is printed on stdout, one per line, and a summary
  (`<set-dir>: N finding(s)`) on stderr.
- `2` — usage error (the argument is missing or there is more than one).

The function form is exported for the tests and for the bake:

```js
import { checkSet } from "./tools/dog/check.mjs";
const { findings } = await checkSet("path/to/set");
```

`checkSet` never throws for a bad set; it collects findings. An empty array means the set is
shippable.

## Layout of a set directory

```text
<set-dir>/
  manifest.json          one AssetSet (below)
  <clip>/000.webp        frames are %03d.webp, zero-based, count = clip.frames
  <clip>/001.webp
  ...
```

A clip name is a directory name: a plain name — not `.` or `..`, and containing no `/` or `\`.
Each declared frame must exist and be non-empty; the checker does not decode images (Task 12–13
and the bake's own checks own image validity). An extra `%03d.webp` beyond the declared count is
a finding; an empty or missing one is too.

## The manifest shape

The set directory's `manifest.json` is one `AssetSet` — not the install-wide `Manifest`
(`{ version: 1, sets: [...] }`) that the runtime loads. The bake writes each set separately and
the packaging step assembles the install manifest.

```json
{
  "id": "g09",
  "growth": 1,
  "bake_height_px": 672,
  "frame": { "width": 1075, "height": 974 },
  "ground": 0.92,
  "complete": true,
  "clips": [
    {
      "name": "walk",
      "posture": "stand",
      "fps": 30,
      "frames": 8,
      "loop": true,
      "gaze": "front",
      "ground_speed": 0.55,
      "pose_hash": "1111…"
    }
  ]
}
```

| Field | Rule |
| --- | --- |
| `id` | non-empty string |
| `growth` | number, 0..1 |
| `bake_height_px` | positive number: the dog's standing height in the baked frame |
| `frame.width`, `frame.height` | positive numbers |
| `ground` | number, 0..1: where the paws sit in the frame |
| `complete` | boolean: true only when every clip's declared frames are whole |
| `clips[]` | array of clips, validated in order |

Each clip:

| Field | Rule |
| --- | --- |
| `name` | non-empty string, a plain directory name, unique within the set |
| `posture` | `stand`, `sit`, `lie`, `sleep_side`, `sleep_curl`, `sleep_chin` |
| `fps` | positive number |
| `frames` | non-negative integer |
| `loop` | boolean |
| `gaze` | `front`, `left`, `right`, `up`, `down` |
| `ground_speed` | `null` (in-place) or a positive number (standing heights per second) |
| `pose_hash` | non-empty string; the bake stamps the SHA-256 of the frames JSON |

## What it checks, in order

1. `manifest.json` exists, is readable and parses as a JSON object.
2. The set fields above, in schema order.
3. Each clip in manifest order: duplicate name, the field rules, then its frames — the declared
   `%03d.webp` files exist and are non-empty, and no numbered frame file exists beyond the
   declared count.
4. Completeness: when `complete` is true, every clip's declared frames must be whole; a declared
   complete set with a missing or empty frame gets a finding naming the clip. Missing frames
   produce their own per-file finding too. Extra files do not make a clip incomplete.

Findings are stable-ordered strings, each naming the offending path relative to the set
directory (`walk/007.webp: missing`, `manifest.json: complete is true but clip "walk" is not
whole`), so a diff of two runs is meaningful.

## Fixtures

- `fixtures/complete/` — `walk` with 8 frames and `stand_idle` with 4, `complete: true`; no
  findings.
- `fixtures/broken/` — the same set without `walk/007.webp`, `complete: false`; one finding
  naming `walk/007.webp`. A set that is missing a frame must not claim to be complete, which is
  why its flag is false (a true flag would correctly add the completeness finding).

The frame files are placeholders (small text files); the checker checks existence and size, not
the image format. The tests create temporary copies to add a duplicate clip name or an extra
frame, so only the two fixtures are committed.

Run the tests from the repository root:

```sh
node --test tools/dog/check.test.mjs
```

## The pose recorder (`record.ts`)

`record.ts` runs the app's pure motion math (`app/app/lib/dog/channels.ts`) and writes the poses
the bake consumes. It is run through `tsx` from the app directory (the app's `devDependencies`
carry it):

```sh
cd app
pnpm exec tsx ../tools/dog/record.ts --clip walk --growth 1 --out /tmp/poses-walk.json
pnpm exec tsx ../tools/dog/record.ts --all --growth 1 --out /tmp/poses-all.json
```

`--clip <name>` records one catalog clip; `--all` records every clip in catalog order into one
file. `--growth` is 0..1 and is stamped on the file for the bake.

The file is a `PosesFile`:

```json
{
  "version": 1,
  "growth": 1,
  "fps": 30,
  "clips": [
    {
      "name": "walk",
      "posture": "stand",
      "gaze": "front",
      "loop": true,
      "ground_speed": 0.55,
      "fps": 30,
      "frames": [{ "hip": 1, "lift": 0, "...": 0, "spin": 0 }],
      "pose_hash": "c6f7…"
    }
  ]
}
```

- `frames` has `round(seconds × fps)` entries, sampled at the clip's own `fps` (30 baseline, 60
  for the fast clips). The per-clip `fps` is authoritative; the top-level `fps` is nominal (the
  clip's rate for `--clip`, the 30 baseline for `--all`).
- `pose_hash` is the SHA-256 of exactly the frames JSON, so a repeat run gives the same hash.
- Each frame carries the 20 pose channels (degrees, or the documented fractions) **plus `spin`**:
  the body yaw in degrees that the bake applies to the rig root's Y axis. It is cumulative, not
  a rate. `tail_chase` and `tail_chase_back` accumulate one whole turn (+/-360 degrees) over the
  clip; `greet_turn` completes its turn in the first 35% and holds it, and `invite_turn` in the
  first 30%. Every other clip has `spin: 0`, so a bake that ignores the field still gets the
  other channels right.
