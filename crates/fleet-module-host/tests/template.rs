//! `templates/module-core/` as fleetd loads it: its own `module.toml` and
//! `tests/fixtures/template.wasm`, the component its `build.sh` makes
//! (rebuilt by `tests/fixtures/build.sh`), so the template, built with
//! `fleet-module-sdk`, links against the host (no WASI) and runs.

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use common::*;
use fleet_module::package::{self, LOCAL_NODE};
use fleet_module::{ActionError, Caller, Registry};
use fleet_module_host::{Limits, WasmModule};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../templates/module-core");
const WASM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/template.wasm");

fn template() -> Registry {
    let manifest = std::fs::read_to_string(format!("{DIR}/module.toml")).unwrap();
    let package = package::parse(&manifest, &[LOCAL_NODE]).unwrap();
    let wasm = std::fs::read(WASM).expect("tests/fixtures/template.wasm (rebuild with build.sh)");
    let module = WasmModule::new(package, wasm, Limits::default()).unwrap();
    Registry::new(vec![Arc::new(module)]).unwrap()
}

#[tokio::test]
async fn the_template_greets_with_its_default_and_a_given_name() {
    let reg = template();
    let host = TestHost::new(Caller::Agent(3));
    assert_eq!(
        run(&reg, &host, "hello.greet", HashMap::new()).await,
        done("hello, world")
    );
    let params = HashMap::from([("name".to_string(), string("Ada"))]);
    assert_eq!(
        run(&reg, &host, "hello.greet", params).await,
        done("hello, Ada")
    );
}

#[tokio::test]
async fn the_template_counts_through_its_storage() {
    let reg = template();
    let host = TestHost::new(Caller::User);
    for n in 1..=2 {
        assert_eq!(
            run(&reg, &host, "hello.count", HashMap::new()).await,
            done(&format!("called {n} times"))
        );
    }
}

#[tokio::test]
async fn the_templates_count_is_user_only() {
    let reg = template();
    let host = TestHost::new(Caller::Agent(3));
    let r = run(&reg, &host, "hello.count", HashMap::new()).await;
    assert!(matches!(r, Err(ActionError::Forbidden(_))), "{r:?}");
}
