//! No modules called, no engine (spec §7): its own test binary, so no
//! other test has started the engine first.

mod common;

use std::collections::HashMap;

use common::*;
use fleet_module::Caller;
use fleet_module_host::{Limits, engine_started};

#[tokio::test]
async fn the_engine_starts_on_the_first_wasm_call_only() {
    let reg = registry(fixture(&[], Limits::default()));
    let host = TestHost::new(Caller::User);
    assert!(!reg.list(Caller::User).is_empty());
    // A manifest-only action of the package needs no engine either.
    run(&reg, &host, "fixture.date", HashMap::new())
        .await
        .unwrap();
    assert!(!engine_started());
    assert_eq!(
        run(&reg, &host, "fixture.notify", HashMap::new())
            .await
            .map(|_| ())
            .unwrap_err()
            .to_string(),
        "forbidden: the module did not declare the capability `notify`"
    );
    assert!(engine_started());
}
