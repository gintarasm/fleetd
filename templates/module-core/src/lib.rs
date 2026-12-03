//! The `hello` module's core part: `run` gets every call of the actions
//! `module.toml` declares, already checked against their params.

use fleet_module_sdk::prelude::*;

struct Hello;

impl Guest for Hello {
    fn run(call: Call) -> Result<Outcome, Error> {
        // The action's name without the module's (`greet` for `hello.greet`).
        match call.action.as_str() {
            "greet" => {
                // Has a default in module.toml, so it is always set.
                let name = call.require_str("name")?;
                Ok(Outcome::done(format!("hello, {name}")))
            }
            "count" => {
                // A host call; it fails with `Error::Forbidden` without
                // the `storage:own` capability.
                let n = match host::storage_get("count")? {
                    Some(bytes) => String::from_utf8_lossy(&bytes).parse::<u64>().unwrap_or(0),
                    None => 0,
                } + 1;
                host::storage_put("count", n.to_string().as_bytes())?;
                Ok(Outcome::done(format!("called {n} times")))
            }
            other => Err(Error::invalid(format!("no action {other}"))),
        }
    }
}

fleet_module_sdk::export!(Hello);
