# Module template: core part in Rust

A fleetd module whose actions run in a WASM component (ADR 0180, 0183),
written with [`fleet-module-sdk`](../../crates/fleet-module-sdk).

- `module.toml`: the module's name, its actions and their params, and the
  capabilities its code needs (schema 1, ADR 0181).
- `src/lib.rs`: `run`, called once per action call with the params
  already checked and defaults filled in. It reaches fleetd only through
  `host::…` calls, each needing a capability from `module.toml`.

## Build

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-tools --locked
./build.sh            # makes hello.wasm, the file module.toml names
```

Cargo's target folder goes to `$TMPDIR` (or `$CARGO_TARGET_DIR`), not
into this folder, because installing copies the whole folder. Commit
`hello.wasm` and `Cargo.lock`: fleetd does not build modules, so a
module installed from a git URL must carry its component.

fleetd links no WASI (ADR 0183), so the code is built for
`wasm32-unknown-unknown` and made a component with
`wasm-tools component new`. A `wasm32-wasip2` build imports WASI and
fleetd refuses to load it.

## Make it yours

1. Copy this folder outside the fleetd repository and switch
   `fleet-module-sdk` in `Cargo.toml` to the git dependency shown there,
   pinned to the fleetd commit you run.
2. Rename `hello` in `module.toml`, `Cargo.toml` and `build.sh` (cargo
   names the build `my_mod.wasm` for a crate `my-mod`).
3. Declare each action in `module.toml` and handle it in `run`.

## Install

```sh
fleet module add /path/to/your-module     # shows its capabilities to approve
fleet action run hello.greet name=Ada
```

A module can be installed only from a folder outside any git repository
(or from a git URL).

## Not yet

Events and timers (ADR 0185) need a WASM `handle` export that the
`fleet:module@1` world does not have yet; a WASM module cannot subscribe
to them today.
