#!/usr/bin/env bash
# Download the free CC0 Golden Retriever body used by the bake pipeline.
#
#   tools/dog/body/fetch_cc0.sh
#
# The file is a build input (git-ignored), not app content. The license is CC0 1.0; the
# attribution note and the AI-assist disclosure are recorded in assets/dog/MODEL-LICENSE.md.
# The download is pinned by its SHA-256 so a changed remote file is refused.
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
dir="$root/assets/dog/cc0"
file="$dir/golden-retriever-rigged.glb"
url="https://grab3d.com/dl/golden-retriever-rigged/golden-retriever-rigged.glb"
sha="ea6bbd0ef7d023dedfbe2390fc17e96eb78063b398ace7fb25d3a25d0c51dc8b"

mkdir -p "$dir"
if [ -f "$file" ] && [ "$(sha256sum "$file" | cut -d' ' -f1)" = "$sha" ]; then
  echo "fetch_cc0: $file is present and matches $sha"
  exit 0
fi
curl -L --fail --max-time 300 -o "$file.tmp" "$url"
actual="$(sha256sum "$file.tmp" | cut -d' ' -f1)"
if [ "$actual" != "$sha" ]; then
  rm -f "$file.tmp"
  echo "fetch_cc0: checksum mismatch: expected $sha, got $actual" >&2
  exit 1
fi
mv "$file.tmp" "$file"
curl -L --fail --max-time 60 -o "$dir/LICENSE.txt" https://grab3d.com/dl/golden-retriever/LICENSE.txt || true
echo "fetch_cc0: saved $file"
