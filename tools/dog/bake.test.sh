#!/usr/bin/env bash
# The bake pipeline check: record one clip, bake it with the fixture body, and validate the
# set with check.mjs. Skips when Blender is not installed. Run from anywhere:
#   bash tools/dog/bake.test.sh
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

command -v blender >/dev/null || { echo "SKIP: blender not installed"; exit 0; }
command -v pnpm >/dev/null || { echo "SKIP: pnpm not installed"; exit 0; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cd "$root/app"
pnpm exec tsx "$root/tools/dog/record.ts" --clip stand_idle --growth 1 --out "$tmp/poses.json"

cd "$root"
blender -b --factory-startup --python tools/dog/bake.py -- --poses "$tmp/poses.json" \
  --out "$tmp/set" --fixture --fps 4 --frames 4 --adult-height 140 --samples 4

node tools/dog/check.mjs "$tmp/set"
test -f "$tmp/set/manifest.json"
echo "OK: $(ls "$tmp/set/stand_idle" | wc -l | tr -d ' ') frames"
