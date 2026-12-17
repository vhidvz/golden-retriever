#!/usr/bin/env bash
# Bake the adult picture set from the free CC0 rigged Golden Retriever (Grab3D, 2026-12-14),
# adapt it to the app's pose contract, merge the rate groups and install it into the app's
# resource folder.
#
#   tools/dog/body/bake_cc0.sh
#
# Runs from anywhere; everything is repository-relative. The source GLB is a git-ignored build
# input (assets/dog/cc0/) fetched and SHA-256-checked by fetch_cc0.sh. The bake uses EEVEE at
# the 420 px standing height (672x609 frame) because the body carries its fur in painted
# textures; slow clips are baked at 10 fps, transitions at 15 fps, and the gaits and quick
# shakes/chases at their authored 30/60 fps. Intermediate set groups live in
# assets/dog/build/sets/cc0-{slow,fast,trans}; the merged set is sets/cc0-adult; the install
# manifest and pictures land in app/src-tauri/resources/dog/.
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"
build="assets/dog/build"
model="$root/assets/dog/cc0/golden-retriever-rigged.glb"
blend="$build/cc0_bake.blend"
map="$build/cc0_bone_map.json"
poses="$build/poses_cc0.json"

if [ ! -f "$model" ]; then
  tools/dog/body/fetch_cc0.sh
fi
mkdir -p "$build/sets"

# Blender's embedded Python on this machine needs the system site-packages for numpy when a
# virtualenv is active in the calling shell.
run_blender() {
  env -u VIRTUAL_ENV -u PYTHONPATH PATH=/usr/bin:/bin:/usr/local/bin blender -b --factory-startup "$@"
}

if [ ! -f "$blend" ] || [ ! -f "$map" ]; then
  run_blender --python tools/dog/body/adapt_cc0.py -- \
    --model "$model" --out "$blend" --bone-map "$map"
fi
if [ ! -f "$poses" ]; then
  (cd app && pnpm exec tsx ../tools/dog/record.ts --all --growth 1 --out "../$poses")
fi

slow="stand_idle,sit_idle,lie_chin,lie_side,sleep_side,sleep_curl,sleep_chin,eat,drink,sniff_ground,sniff_air,play_bow,stretch,stretch_back,yawn_stand,yawn_sit,yawn_lie,roll,groom_paw,groom_flank,greet,greet_turn,invite,invite_bow,invite_turn,seek_attention,seek_paw,look_front_stand,look_left_stand,look_right_stand,look_up_stand,look_down_stand,look_front_sit,look_left_sit,look_right_sit,look_up_sit,look_down_sit,look_front_lie,look_left_lie,look_right_lie,look_up_lie,look_down_lie"
fast="walk,trot,gallop,walk_sniff,shake,scratch_l,scratch_r,tail_chase,tail_chase_back"
trans="stand_to_sit,sit_to_stand,stand_to_lie,lie_to_stand,sit_to_lie,lie_to_sit,lie_to_sleep_side,sleep_side_to_lie"

bake_group() {
  local name="$1" clips="$2" fps_args=("${@:3}")
  run_blender --python tools/dog/bake.py -- \
    --poses "$poses" --out "$build/sets/$name" \
    --model "$blend" --bone-map "$map" \
    --clips "$clips" --adult-height 420 --engine eevee --samples 8 --resume "${fps_args[@]}"
  node tools/dog/check.mjs "$build/sets/$name"
}

if [ "${1:-}" != "--install-only" ]; then
  bake_group cc0-slow "$slow" --fps 10
  bake_group cc0-fast "$fast"
  bake_group cc0-trans "$trans" --fps 15
  node tools/dog/merge.mjs \
    --set "$build/sets/cc0-slow" --set "$build/sets/cc0-fast" --set "$build/sets/cc0-trans" \
    --out "$build/sets/cc0-adult"
fi
node tools/dog/check.mjs "$build/sets/cc0-adult"
node tools/dog/install.mjs --set "$build/sets/cc0-adult" --out app/src-tauri/resources/dog
echo "bake_cc0: done"
