#!/usr/bin/env bash
# The bake pipeline check: record one clip, bake it with the fixture body, prove the render is
# not blank, and validate the set with check.mjs. Skips when Blender is not installed. Run from
# anywhere:
#   bash tools/dog/bake.test.sh
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

command -v blender >/dev/null || { echo "SKIP: blender not installed"; exit 0; }
command -v pnpm >/dev/null || { echo "SKIP: pnpm not installed"; exit 0; }

# As in body/bake_cc0.sh: with a virtualenv active in the calling shell, Blender's Python would not
# find numpy.
run_blender() {
  env -u VIRTUAL_ENV -u PYTHONPATH PATH=/usr/bin:/bin:/usr/local/bin blender -b --factory-startup "$@"
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cd "$root/app"
pnpm exec tsx "$root/tools/dog/record.ts" --clip stand_idle --growth 1 --out "$tmp/poses.json"

cd "$root"
run_blender --python tools/dog/bake.py -- --poses "$tmp/poses.json" \
  --out "$tmp/set" --fixture --fps 4 --frames 4 --adult-height 140 --samples 4

# File existence is not a render: a blank WebP would pass every schema check. Load the first
# frame the same way an image tool would and require real opaque pixels.
cat > "$tmp/coverage.py" <<'PY'
import sys

import bpy

path = sys.argv[sys.argv.index("--") + 1]
try:
    image = bpy.data.images.load(path)
    pixels = image.pixels[:]
except Exception as error:  # any load failure is a failed frame
    print(f"FAIL: cannot read {path}: {error}", file=sys.stderr)
    raise SystemExit(1)
alpha = pixels[3::4]
opaque = sum(1 for value in alpha if value > 0.5)
coverage = opaque / max(1, len(alpha))
print(f"COVERAGE {coverage:.4f}")
if coverage < 0.05:
    print(f"FAIL: frame coverage {coverage:.4f} is below 0.05", file=sys.stderr)
    raise SystemExit(1)
PY
run_blender --python "$tmp/coverage.py" -- "$tmp/set/stand_idle/000.webp" 2>&1 |
  grep '^COVERAGE'

node tools/dog/check.mjs "$tmp/set"
test -f "$tmp/set/manifest.json"
echo "OK: $(ls "$tmp/set/stand_idle" | wc -l | tr -d ' ') frames"
