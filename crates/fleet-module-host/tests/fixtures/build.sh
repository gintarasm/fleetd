#!/bin/sh
# Rebuilds fixture.wasm from guest/ (ADR 0183). Needs the
# wasm32-unknown-unknown target (`rustup target add wasm32-unknown-unknown`)
# and wasm-tools (`cargo install wasm-tools --locked`).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
target=${CARGO_TARGET_DIR:-$here/../../../../target/fixture-guest}
cargo build --manifest-path "$here/guest/Cargo.toml" --release \
    --target wasm32-unknown-unknown --target-dir "$target"
wasm-tools component new \
    "$target/wasm32-unknown-unknown/release/fleet_module_fixture.wasm" \
    -o "$here/fixture.wasm"
wasm-tools validate --features component-model "$here/fixture.wasm"
# A component importing WASI, which the host must refuse to load.
wasm-tools parse "$here/imports-wasi.wat" -o "$here/imports-wasi.wasm"
