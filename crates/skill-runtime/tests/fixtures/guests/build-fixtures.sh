#!/usr/bin/env bash
# Regenerate the committed fixture components. Requires Rust with the wasm32-wasip2 target and
# network access for the wit-bindgen crate the first time. Tests never run this script.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
crate_root=$(cd "$here/../../.." && pwd)
fixtures_dir=$(cd "$here/.." && pwd)
work=${SKILL_FIXTURE_BUILD_DIR:-${TMPDIR:-/tmp}/skill-runtime-fixture-build}
mkdir -p "$work"
target_dir="$work/target"

for source in "$here"/src/*.rs; do
    name=$(basename "$source" .rs)
    dir="$work/$name"
    rm -rf "$dir"
    mkdir -p "$dir/src" "$dir/wit"
    cat > "$dir/Cargo.toml" <<'TOML'
[package]
name = "skill-guest"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
wit-bindgen = { version = "=0.57.1", default-features = false, features = ["macros", "realloc"] }

[profile.release]
opt-level = "s"
lto = true
strip = true
panic = "abort"
TOML
    cp "$here/common.rs" "$dir/src/common.rs"
    cp "$source" "$dir/src/lib.rs"
    if [ "$name" = "forbidden_extra" ]; then
        cp "$here/wit-forbidden/run.wit" "$dir/wit/run.wit"
    else
        cp "$crate_root/wit/skill.wit" "$dir/wit/skill.wit"
    fi
    (cd "$dir" && CARGO_TARGET_DIR="$target_dir" cargo build --release --target wasm32-wasip2)
    cp "$target_dir/wasm32-wasip2/release/skill_guest.wasm" "$fixtures_dir/$name.wasm"
    echo "built $fixtures_dir/$name.wasm"
done

# The std guest imports WASI Preview 2 from the wasm32-wasip2 std runtime.
for source in "$here"/src-std/*.rs; do
    name=$(basename "$source" .rs)
    dir="$work/std-$name"
    rm -rf "$dir"
    mkdir -p "$dir/src" "$dir/wit"
    cat > "$dir/Cargo.toml" <<'TOML'
[package]
name = "skill-guest"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
wit-bindgen = "=0.57.1"

[profile.release]
opt-level = "s"
lto = true
strip = true
TOML
    cp "$source" "$dir/src/lib.rs"
    cp "$crate_root/wit/skill.wit" "$dir/wit/skill.wit"
    (cd "$dir" && CARGO_TARGET_DIR="$target_dir" cargo build --release --target wasm32-wasip2)
    cp "$target_dir/wasm32-wasip2/release/skill_guest.wasm" "$fixtures_dir/$name.wasm"
    echo "built $fixtures_dir/$name.wasm"
done
