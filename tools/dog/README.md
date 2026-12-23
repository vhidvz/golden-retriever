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

## Merging and installing sets (`merge.mjs`, `install.mjs`)

A bake can be split into groups at different frame rates and then merged:

```sh
node tools/dog/merge.mjs --set /tmp/cc0-slow --set /tmp/cc0-fast --set /tmp/cc0-trans \
  --out assets/dog/build/sets/cc0-adult
node tools/dog/install.mjs --set assets/dog/build/sets/cc0-adult \
  --out app/src-tauri/resources/dog
```

`merge.mjs` requires complete, checked parts with the same set geometry and unique clip names;
`install.mjs` validates the set with `checkSet`, writes the install-wide manifest
(`{ "version": 1, "sets": [...] }`) and copies the pictures into the app's resource folder.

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
- Each frame carries every channel of `dog-motion.md` section 2 **plus `spin`**:
  the body yaw in degrees that the bake applies to the rig root's Y axis. It is cumulative, not
  a rate. `tail_chase` and `tail_chase_back` accumulate one whole turn (+/-360 degrees) over the
  clip; `greet_turn` completes its turn in the first 35% and holds it, and `invite_turn` in the
  first 30%. Every other clip has `spin: 0`, so a bake that ignores the field still gets the
  other channels right.

## The bake (`bake.py`)

`bake.py` turns a `PosesFile` into one set directory: numbered WebP frames and a
`manifest.json` in the shape above. It runs under Blender, from the repository root:

```sh
cd app
pnpm exec tsx ../tools/dog/record.ts --clip stand_idle --growth 1 --out /tmp/poses.json
cd ..
blender -b --factory-startup --python tools/dog/bake.py -- --poses /tmp/poses.json \
  --out /tmp/set --fixture
node tools/dog/check.mjs /tmp/set
```

```text
blender -b --factory-startup --python tools/dog/bake.py -- --poses <file> --out <dir>
  --fixture | --model <blend> [--clip <name>] [--stage <growth>] [--fps N] [--frames N]
  [--adult-height N] [--samples N] [--bone-map <json>] [--coat N] [--denoise] [--resume]
  [--clips a,b,c]
```

| Option | Effect |
| --- | --- |
| `--fixture` | Build the throwaway fixture body (`fixture_model.py`). Exactly one of `--fixture` / `--model` is required. |
| `--model <blend>` | Load the sourced rig instead; needs a bone map that names its bones (below). |
| `--clip <name>` | Bake only that clip from the poses file. |
| `--clips a,b,c` | Bake just these clips, in the poses file's order, into one set. |
| `--stage <growth>` | Override the poses file's growth (default: the file's). |
| `--fps N`, `--frames N` | Override each clip's recorded rate/count (the integration check keeps itself quick this way); frames are resampled from the recording by time. |
| `--adult-height N` | The adult's standing height in pixels; default 672. The frame size and `bake_height_px` scale with it. |
| `--samples N` | Cycles samples; default 4 for the fixture, 32 for a model. |
| `--denoise` | Denoise each frame (OpenImageDenoise), so a low sample count can stand. |
| `--resume` | Keep a clip's finished frames when its poses and render settings are unchanged (recorded in the clip's `.pose_hash`), and render only the rest. Each frame is written under a `.tmp` name and renamed when whole, so a frame cut off by a shutdown is never kept. |
| `--stop-file <path>` | Stop after the current frame once this file exists, with exit code 3. `SIGTERM` and `SIGINT` do the same. |
| `--bone-map <json>` | The channel-to-bone map for `--model`. |
| `--coat N` | For `--model`: grow a curve coat of N strands on every posed frame (`body/coat.py`). The sculpt's painted fur is the skin; the coat is what makes the silhouette fluffy. Each frame rebuilds it from the armature-deformed mesh, because hair curves cannot carry a deform modifier. |

The frame is 1.9 × the adult height wide, because he stretches out on his side, and 1.45 × tall
(420 → 798 × 609), orthographic, from a
front-left three-quarter view with a slight downward tilt. `ground` is measured through the camera
(0.92 for this camera) and `bake_height_px` is the camera's measure of the standing height at the
baked growth point (the adult is 672, a puppy is proportionally smaller). The background is
transparent with a soft contact shadow under the paws.

The manifest is written **before** the first frame, with `complete: false` and every clip's
declared count, and rewritten with `complete: true` once every declared `%03d.webp` exists. Each
clip copies `pose_hash` from the poses file. The set's `id` is `g` plus the growth as a
zero-padded percentage (`g100` at growth 1, `g050` at 0.5). A rerun into the same directory removes
stale numbered frames before rendering, so the checker never sees extras.

Blender 5.2 writes WebP directly with alpha (`RGBA`); no conversion step is needed. On the
development machine the fixture renders in about 0.08 s per frame at 224 × 203 with 4 samples.

### The fixture versus the professional model

`fixture_model.py` builds a capsule-and-ellipsoid dog bound rigidly to an armature whose bones
carry the channels: `root` (height from `hip`/`lift`, body yaw from `spin` and `faceViewer`),
`chest` (`pitch`, `roll`, `spineYaw`, `spinePitch`), `frontL/R`, `hindL/R`, `neck`, `head`
(`head`, `headYaw`, `headTilt`), `jaw`, `earL/R` (`ears`), `tail` (`tail`, `tailYaw`), and two eye
objects scaled by `eyes`. It exists only to prove the pipeline; it never judges the look.

### Channel mapping

The bake applies each recorded channel to the rig through the bone map. The fixture's bone names
are the channel keys where they map one to one; a professional rig renames them at the map. The
fixture faces +Y, up is +Z, and the axes below are its world axes (X = side, Y = forward, Z = up).

| Channel(s) | Joint / object | Applied as |
| --- | --- | --- |
| `hip`, `lift` | root, translation | height `0.44 × (hip − 1) + lift`, in standing heights, along the up axis |
| `spin`, `faceViewer` | root, rotation | body yaw about the up axis: `spin` degrees **plus** `faceViewer × 0.8 × 35°` — the dog turns its body up to 80% of the way from the baked three-quarter view toward the person (`dog-motion.md` section 1) |
| `pitch`, `roll`, `spineYaw`, `spinePitch` | chest, rotation | body pitch (nose up), side roll, chest yaw, chest pitch |
| `frontL`, `frontR`, `hindL`, `hindR` | its leg bone, rotation | swing about the side axis; positive forward |
| `neck` | neck, rotation | neck angle; positive raises the nose |
| `head`, `headYaw`, `headTilt` | head, rotation | head pitch, head yaw and head roll; `faceViewer` is **not** mixed into the head |
| `jaw` | jaw, rotation | `jaw × 30°` down |
| `ears` | every ear bone, rotation | `ears × 25°`; positive lays the ears back |
| `tail`, `tailYaw` | tail, rotation | tail-base droop (18° at rest) and sideways swing |
| `eyes` | the eye objects, scale | `eyes` scales them on the up axis; 0 closes them |

A channel mapped to a list drives every named bone (the ears above); a channel absent from the
map is skipped.

The professional path loads the sourced `.blend` with `--model` and maps the canonical channels
onto its bones with `--bone-map`. The map is the contract between the bake and the rig:

```json
{
  "armature": "DogRig",
  "height": 1.0,
  "ground_z": 0.0,
  "bones": {
    "root": "root",
    "hips": "hips",
    "chest": "spine_01",
    "frontL": "foreleg.L",
    "frontR": "foreleg.R",
    "hindL": "hindleg.L",
    "hindR": "hindleg.R",
    "neck": "neck_01",
    "head": "head",
    "jaw": "jaw",
    "ears": ["ear.L", "ear.R"],
    "tail": "tail_01"
  },
  "eye_objects": ["eyelid.L", "eyelid.R"]
}
```

Requirements on the model and its map:

- one armature, named by `armature` (or the scene's only one), with every mapped bone present;
- the meshes bound to it with armature modifiers and vertex groups (the bake writes no weights);
- `height`: the model's adult standing height in world units, ground to top of the head. The
  camera and `bake_height_px` derive from it, so it must be the real measurement;
- `ground_z`: the z of the model's ground plane (default 0);
- a channel mapped to a list drives every named bone (the ears above); a channel absent from the
  map is skipped, so a partial map is legal while the rig is being fitted;
- `eye_objects` are scaled on Z by the `eyes` channel (0..1) until the rig's own eyelid bones or
  shape keys are wired in Task 15.

**A map with `legs` chains uses the motion solver** (`rig_motion.py`): planted paws, resting weight and
flesh, on a body that comes shaped for its age. Without them each channel turns its bone as in the
table above, and `growth` scales the rig uniformly. The bake sets `Standard` color
management so a frame's colors are the material's, not a filmic transform's.

### The free CC BY base (D-034)

An earlier body, kept for the record; the current one is in [body/README.md](body/README.md). This is
the free EllX6 sculpt (licence in `assets/dog/MODEL-LICENSE.md`). The
driver runs the whole chain, resumably, with every intermediate in the git-ignored
`assets/dog/build/`:

```sh
tools/dog/body/bake_base.sh stand stand_idle,walk,trot   # writes assets/dog/build/sets/stand
```

Each step is skipped when its output exists, and the bake runs with `--resume`, so the same
command after a shutdown continues where it stopped. Extra arguments go to `bake.py` and override
its defaults (672 px, 250k strands, 8 samples, denoise). The steps it runs, from the repository
root:

```sh
# 1. rig it on the canonical bone set (writes a pose test beside the blend)
blender -b --factory-startup --python tools/dog/body/rig_base.py -- \
  --model assets/dog/source/scene.gltf --out /tmp/base_rigged.blend --render /tmp/pose

# 2. face it +Y for the bake and write the bone map
blender -b --factory-startup --python tools/dog/body/prep_bake.py -- \
  --blend /tmp/base_rigged.blend --out /tmp/base_bake.blend --bone-map /tmp/base_bone_map.json

# 3. bake, growing the coat on every posed frame
blender -b --factory-startup --python tools/dog/bake.py -- \
  --poses /tmp/poses.json --out /tmp/set --model /tmp/base_bake.blend \
  --bone-map /tmp/base_bone_map.json --coat 120000 --adult-height 336
```

`body/rig_base.py` joins the sculpt, turns it so the paws-to-nose axis is +X and the paws rest on
z=0, builds the same 25 bones the in-house body uses, and skins them by a distance falloff (top
four bones per vertex). `body/prep_bake.py` adds the quarter turn to +Y and measures the height
for the map. `body/coat.py` is the groom, shared with `groom_base.py`: roots by area, only on
golden fur, flowing toward the tail, short on the face and legs, long on the ears, tail and chest.

The bake rebuilds the coat per frame from the armature-deformed mesh: at 531k vertices a frame
costs roughly 20 s of coat growth at 120k strands, plus the render. The particle-hair route was
tested and rejected: the strands grow along the normals, so at this strand count they read as
noise rather than a combed coat.

## Integration check

`bash tools/dog/bake.test.sh` records `stand_idle` at growth 1, bakes four frames with the fixture
at `--adult-height 140 --samples 4`, runs `check.mjs` and prints `OK: 4 frames`. It skips with
`SKIP: blender not installed` when Blender is absent (or pnpm is).
