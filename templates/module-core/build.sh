#!/bin/sh
# Builds hello.wasm, the component module.toml names. Needs the
# wasm32-unknown-unknown target (`rustup target add wasm32-unknown-unknown`)
# and wasm-tools (`cargo install wasm-tools --locked`). fleetd's host links
# no WASI (ADR 0183), so the module is built for wasm32-unknown-unknown and
# made a component here, not built for wasm32-wasip2.
#
# Cargo's target folder is kept out of this folder by default:
# `fleet module add` copies (and fleetd hashes) every file in it.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
target=${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}/fleet-module-hello-target}
cargo build --manifest-path "$here/Cargo.toml" --release \
    --target wasm32-unknown-unknown --target-dir "$target"
wasm-tools component new \
    "$target/wasm32-unknown-unknown/release/hello.wasm" \
    -o "$here/hello.wasm"
wasm-tools validate --features component-model "$here/hello.wasm"
