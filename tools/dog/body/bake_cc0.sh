#!/usr/bin/env bash
# Bake the dog's picture sets, one per age, from the free CC0 rigged Golden Retriever (Grab3D,
# 2026-12-14), and install them into the app's resource folder.
#
#   tools/dog/body/bake_cc0.sh                 bake what is missing or changed, check, install
#   tools/dog/body/bake_cc0.sh --install-only  check and install the sets already baked
#   tools/dog/body/bake_cc0.sh --stop          ask a running bake to stop after its current frame
#   JOBS=2 tools/dog/body/bake_cc0.sh          two renders at a time (default 1)
#
# Stop it with --stop, never by killing it: a render killed on 2026-12-23, with three running on a
# 4 GB card, hung inside the graphics driver until the computer was restarted.
#
# Runs from anywhere; everything is repository-relative. The source GLB is a git-ignored build
# input (assets/dog/cc0/) fetched and SHA-256-checked by fetch_cc0.sh. Each age has its own body
# (body/age_body.py), its own recording of the motion (a puppy moves looser) and its own picture
# height, his standing height at that age, so a small dog does not cost an adult's pixels. Every
# clip is baked at its own catalog rate. A stopped bake resumes; a changed body, pose, solver or
# rate rebakes only what it changed.
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"
build="assets/dog/build"
model="$root/assets/dog/cc0/golden-retriever-rigged.glb"

# growth : standing height in pixels, 420 x (0.45 + 0.55 x growth). They stand for about three
# weeks, twelve weeks, five and a half months, and the grown dog; manifest.ts picks the nearest.
ages=("0.12:217" "0.40:281" "0.70:351" "1.00:420")
old="1.0:420:g100-old:--old"

stop="$root/$build/STOP"
if [ "${1:-}" = "--stop" ]; then
  touch "$stop"
  echo "bake_cc0: it stops after the frame it is on"
  exit 0
fi

tag() { printf 'g%03d' "$(awk -v g="$1" 'BEGIN { printf "%d", g * 100 + 0.5 }')"; }

# Blender's embedded Python needs the system site-packages for numpy when a virtualenv is active
# in the calling shell.
run_blender() {
  env -u VIRTUAL_ENV -u PYTHONPATH PATH=/usr/bin:/bin:/usr/local/bin blender -b --factory-startup "$@"
}

prepare() {
  local growth="$1" name="$2" oldflag="${3:-}" source fresh=1
  # A saved .blend differs byte for byte every time, and the bake's resume key covers it: the
  # body is rebuilt only when something it is made from is newer.
  for source in "$model" tools/dog/body/{adapt_cc0,age_body,eyelids,mouth}.py; do
    [ "$build/$name.json" -nt "$source" ] || fresh=0
  done
  local extra=()
  [ "$oldflag" = "--old" ] && extra=(--old)
  [ "$fresh" = 1 ] || run_blender --python-exit-code 1 --python tools/dog/body/adapt_cc0.py -- \
    --model "$model" --out "$build/$name.blend" --bone-map "$build/$name.json" --growth "$growth" "${extra[@]}"
  (cd app && pnpm exec tsx ../tools/dog/record.ts --all --growth "$growth" \
    --out "../$build/poses_$name.json")
}

bake_age() {
  local height="$1" name="$2" clips="$3" part="$4" oldflag="${5:-}"
  local extra=()
  [ "$oldflag" = "--old" ] && extra=(--old)
  run_blender --python-exit-code 1 --python tools/dog/bake.py -- \
    --poses "$build/poses_$name.json" --out "$build/sets/$name-$part" \
    --model "$build/$name.blend" --bone-map "$build/$name.json" \
    --clips "$clips" --adult-height "$height" --engine eevee --samples 8 --resume --stop-file "$stop" "${extra[@]}" && return
  # 255 keeps xargs from starting the next part of a bake that was asked to stop.
  [ -e "$stop" ] && return 255
  return 1
}

sets=()
for age in "${ages[@]}"; do sets+=("$(tag "${age%%:*}")"); done
old_growth="${old%%:*}"; old_rest="${old#*:}"; old_height="${old_rest%%:*}"; old_name="${old_rest#*:}"; old_name="${old_name%%:*}"; old_flag="${old##*:}"
sets+=("$old_name")

if [ "${1:-}" != "--install-only" ]; then
  [ -f "$model" ] || tools/dog/body/fetch_cc0.sh
  mkdir -p "$build/sets"
  rm -f "$stop"
  for age in "${ages[@]}"; do
    prepare "${age%%:*}" "$(tag "${age%%:*}")"
  done
  prepare "$old_growth" "$old_name" "$old_flag"
  # Two halves per age, so that two renders keep each other company to the end.
  names="$(cd app && pnpm exec tsx -e 'import("./app/lib/dog/catalog.ts").then((m) => {
    const clips = Object.values(m.CLIPS).sort((a, b) => b.seconds * b.fps - a.seconds * a.fps);
    const halves = [[], []]; const load = [0, 0];
    for (const c of clips) { const i = load[0] <= load[1] ? 0 : 1; halves[i].push(c.name); load[i] += c.seconds * c.fps; }
    console.log(halves.map((h) => h.join(",")).join("\n"));
  })')"
  mapfile -t halves <<<"$names"
  export build stop
  export -f run_blender bake_age
  for age in "${ages[@]}"; do
    for part in 0 1; do
      printf '%s\0%s\0%s\0%s\0\0' "${age##*:}" "$(tag "${age%%:*}")" "${halves[$part]}" "$part"
    done
  done > "$build/bake-jobs"
  for part in 0 1; do
    printf '%s\0%s\0%s\0%s\0%s\0' "$old_height" "$old_name" "${halves[$part]}" "$part" "$old_flag" >> "$build/bake-jobs"
  done
  xargs -0 -n 5 -P "${JOBS:-1}" bash -c 'bake_age "$@"' _ < "$build/bake-jobs"
  for name in "${sets[@]}"; do
    node tools/dog/merge.mjs --set "$build/sets/$name-0" --set "$build/sets/$name-1" \
      --out "$build/sets/$name"
  done
fi

install=()
for name in "${sets[@]}"; do
  node tools/dog/check.mjs "$build/sets/$name"
  install+=(--set "$build/sets/$name")
done
node tools/dog/install.mjs "${install[@]}" --out app/src-tauri/resources/dog
echo "bake_cc0: done"
