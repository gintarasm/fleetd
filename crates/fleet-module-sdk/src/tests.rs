//! The helpers, on the host target (host calls are not reachable here:
//! wit-bindgen's import stubs only work inside a component).

use super::prelude::*;

fn call(params: Vec<Param>) -> Call {
    Call {
        action: "greet".into(),
        params,
        cwd: "/work".into(),
        caller: Caller::User,
    }
}

#[test]
fn values_convert_from_rust_types() {
    assert_eq!(Value::from("a"), Value::Str("a".into()));
    assert_eq!(Value::from(String::from("b")), Value::Str("b".into()));
    assert_eq!(Value::from(true), Value::Flag(true));
    assert_eq!(Value::from(-3i64), Value::Int(-3));
    assert_eq!(
        Value::from(vec!["git".to_string(), "log".to_string()]),
        Value::Items(vec!["git".into(), "log".into()])
    );
    assert_eq!(
        Param::new("force", true),
        Param {
            key: "force".into(),
            value: Value::Flag(true)
        }
    );
}

#[test]
fn values_read_back_only_as_their_kind() {
    let v = Value::from("x");
    assert_eq!(v.as_str(), Some("x"));
    assert_eq!(v.as_flag(), None);
    assert_eq!(Value::Flag(true).as_flag(), Some(true));
    assert_eq!(Value::Int(5).as_int(), Some(5));
    assert_eq!(Value::Int(5).as_str(), None);
    let items = Value::Items(vec!["a".into()]);
    assert_eq!(items.as_items(), Some(&["a".to_string()][..]));
    let pairs = Value::Pairs(vec![("k".into(), "v".into())]);
    assert_eq!(
        pairs.as_pairs(),
        Some(&[("k".to_string(), "v".to_string())][..])
    );
}

#[test]
fn a_call_finds_params_by_key() {
    let c = call(vec![
        Param::new("name", "Ada"),
        Param::new("loud", true),
        Param::new("times", 3i64),
        Param::new("argv", vec!["ls".to_string()]),
        Param::new(
            "labels",
            Value::Pairs(vec![("team".into(), "infra".into())]),
        ),
    ]);
    assert_eq!(c.param("name"), Some(&Value::Str("Ada".into())));
    assert_eq!(c.param("nope"), None);
    assert_eq!(c.str("name"), Some("Ada"));
    assert_eq!(c.flag("loud"), Some(true));
    assert_eq!(c.int("times"), Some(3));
    assert_eq!(c.items("argv"), Some(&["ls".to_string()][..]));
    assert_eq!(c.pairs("labels").map(<[_]>::len), Some(1));
    // The wrong kind reads as absent.
    assert_eq!(c.str("loud"), None);
    assert_eq!(c.int("name"), None);
}

#[test]
fn a_required_param_that_is_missing_is_invalid() {
    let c = call(vec![Param::new("name", "Ada"), Param::new("n", 1i64)]);
    assert_eq!(c.require_str("name"), Ok("Ada"));
    assert_eq!(
        c.require_str("other"),
        Err(Error::Invalid("missing string param other".into()))
    );
    assert_eq!(
        c.require_str("n"),
        Err(Error::Invalid("missing string param n".into()))
    );
    assert_eq!(c.require_int("n"), Ok(1));
    assert_eq!(
        c.require_int("name"),
        Err(Error::Invalid("missing int param name".into()))
    );
}

#[test]
fn the_caller_is_an_agent_or_the_user() {
    let mut c = call(Vec::new());
    assert_eq!(c.agent(), None);
    c.caller = Caller::Agent(7);
    assert_eq!(c.agent(), Some(7));
}

#[test]
fn errors_read_as_the_daemon_shows_them() {
    assert_eq!(Error::forbidden("no").message(), "forbidden: no");
    assert_eq!(Error::invalid("bad").message(), "invalid: bad");
    assert_eq!(Error::failed("broke").message(), "failed: broke");
    assert_eq!(Error::Cancelled.message(), "cancelled");
}

#[test]
fn outcomes_have_short_constructors() {
    assert_eq!(Outcome::done("ok"), Outcome::Done("ok".into()));
    assert_eq!(Outcome::data("{}"), Outcome::Data("{}".into()));
    assert_eq!(
        Outcome::text("t", "hello"),
        Outcome::View(View::Text(TextView {
            title: "t".into(),
            text: "hello".into()
        }))
    );
    assert_eq!(
        Outcome::table("t", ["a", "b"], vec![TableRow::new(["1", "2"])]),
        Outcome::View(View::Table(TableView {
            title: "t".into(),
            columns: vec!["a".into(), "b".into()],
            rows: vec![TableRow {
                cells: vec!["1".into(), "2".into()],
                agent_id: None,
                path: String::new(),
            }],
        }))
    );
    assert_eq!(
        Outcome::refused("dirty", vec![Param::new("force", true)]),
        Outcome::Refused(Refused {
            reason: "dirty".into(),
            retry: vec![Param::new("force", true)],
        })
    );
}

#[test]
fn an_exec_request_defaults_to_the_nodes_limits() {
    let req = ExecRequest::new(["git", "status"], "/work");
    assert_eq!(req.argv, ["git", "status"]);
    assert_eq!(req.cwd, "/work");
    assert!(req.env.is_empty() && !req.clear_env && req.stdin.is_none());
    assert_eq!((req.timeout_ms, req.max_output), (0, 0));
}

/// `export!` compiles for a type implementing `Guest` (the export only
/// links inside a component).
#[allow(dead_code)]
mod exported {
    use crate::prelude::*;

    struct Hello;

    impl Guest for Hello {
        fn run(call: Call) -> Result<Outcome, Error> {
            Ok(Outcome::done(format!(
                "hello, {}",
                call.require_str("name")?
            )))
        }
    }

    crate::export!(Hello);
}
