#!/usr/bin/env bash
# Bake a picture set from the free CC BY base (D-034), resumably.
#
#   tools/dog/body/bake_base.sh <set-name> <clip,clip,...> [extra bake.py options]
#
# Runs from the repository root. Every intermediate lives in assets/dog/build/ (git-ignored):
# the rigged blend, the bake blend and bone map, the recorded poses, and the set itself in
# assets/dog/build/sets/<set-name>. Each step is skipped when its output already exists, and the
# bake runs with --resume, so running the same command again after a shutdown continues where it
# stopped. Defaults: 672 px, 250k strands, 8 samples with denoise; later options override them.
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: $0 <set-name> <clip,clip,...> [extra bake.py options]" >&2
  exit 2
fi
name="$1"
clips="$2"
shift 2

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"
build="assets/dog/build"
model="assets/dog/source/scene.gltf"
if [ ! -f "$model" ]; then
  echo "bake_base: $model is missing; see assets/dog/README.md for the download" >&2
  exit 2
fi
mkdir -p "$build/sets"

if [ ! -f "$build/base_rigged.blend" ]; then
  blender -b --factory-startup --python tools/dog/body/rig_base.py -- \
    --model "$model" --out "$build/base_rigged.blend"
fi
if [ ! -f "$build/base_bake.blend" ] || [ ! -f "$build/base_bone_map.json" ]; then
  blender -b --factory-startup --python tools/dog/body/prep_bake.py -- \
    --blend "$build/base_rigged.blend" --out "$build/base_bake.blend" \
    --bone-map "$build/base_bone_map.json"
fi
if [ ! -f "$build/poses_all.json" ]; then
  (cd app && pnpm exec tsx ../tools/dog/record.ts --all --growth 1 --out "../$build/poses_all.json")
fi

blender -b --factory-startup --python tools/dog/bake.py -- \
  --poses "$build/poses_all.json" --out "$build/sets/$name" \
  --model "$build/base_bake.blend" --bone-map "$build/base_bone_map.json" \
  --clips "$clips" --coat 250000 --samples 8 --denoise --adult-height 672 --resume "$@"

node tools/dog/check.mjs "$build/sets/$name"
