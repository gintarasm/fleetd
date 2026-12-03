use std::time::Duration;

use fleet_proto::param_value::Value;
use fleet_proto::{ActionCallers, ParamKind};

use super::*;
use crate::manifest::Capability;

const NODES: &[&str] = &[LOCAL_NODE];

fn parse(text: &str) -> Result<Package, String> {
    super::parse(text, NODES)
}

/// `text` is refused with an error that mentions every one of `needles`.
#[track_caller]
fn refused(text: &str, needles: &[&str]) {
    let e = parse(text).expect_err("should be refused");
    for n in needles {
        assert!(e.contains(n), "{e:?} should mention {n:?}");
    }
}

const HEADER: &str = r#"
schema = 1
name = "k8s"
version = "0.1.0"
api = "fleet:module@1"
"#;

fn with_header(rest: &str) -> String {
    format!("{HEADER}\n{rest}")
}

/// The modules spec §3 example, verbatim.
const SPEC_EXAMPLE: &str = r#"
# ~/.fleet/modules/k8s/module.toml
schema = 1
name = "k8s"
version = "0.1.0"
api = "fleet:module@1"
description = "Kubernetes pods, logs and exec"

[core]
wasm = "core.wasm"                 # or: command = ["./k8s-core"]  (subprocess)
capabilities = ["exec:kubectl", "storage:own", "notify", "labels:k8s.", "ui:pane"]

[[core.actions]]                   # manifest-only action: no wasm needed
name = "k8s.exec"
title = "Exec into pod"
callers = ["user"]
pane = ["kubectl", "exec", "-it", "{pod}", "--", "sh"]
params = [{ key = "pod", kind = "string", required = true }]

[[core.timers]]
name = "refresh"
every = "15s"                      # or: cron = "0 9 * * 1-5"

[[core.events]]
on = "agent.state"
selector = "project=infra"

[core.settings]
context = { kind = "string", default = "", help = "kubectl context" }
namespace = { kind = "string", default = "default" }

[ui]
wasm = "ui.wasm"
capabilities = ["action:k8s.*", "action:git-worktree.new-agent"]

[[ui.slots]]
slot = "sidebar"
view = "pods"
title = "Pods"

[[ui.slots]]
slot = "pane"
view = "cluster-map"               # a canvas view

[[ui.keys]]
key = "cmd-k p"
run = "view:pods"

[[ui.palette]]
title = "k8s: restart deployment"
run = "action:k8s.restart"

roles = ["roles/sre.toml"]
"#;

#[test]
fn the_spec_example_parses() {
    let p = parse(SPEC_EXAMPLE).unwrap();
    assert_eq!(p.name, "k8s");
    assert_eq!(p.version, "0.1.0");
    assert_eq!(p.description, "Kubernetes pods, logs and exec");
    assert_eq!(p.core.code, Code::Wasm("core.wasm".into()));
    let m = &p.core.manifest;
    assert!(m.allows_exec("kubectl") && m.allows_storage() && m.allows_notify());
    assert!(m.allows_pane());
    assert_eq!(m.owned_prefix(), Some("k8s."));

    let [action] = p.core.actions.as_slice() else {
        panic!("one action: {:?}", p.core.actions)
    };
    assert_eq!(action.spec.name, "k8s.exec");
    assert_eq!(action.spec.title, "Exec into pod");
    assert_eq!(action.spec.callers(), ActionCallers::User);
    let [pod] = action.spec.params.as_slice() else {
        panic!("one param")
    };
    assert_eq!(
        (pod.key.as_str(), pod.kind(), pod.required),
        ("pod", ParamKind::ParamString, true)
    );
    assert_eq!(
        action.run,
        Some(ActionRun::Pane(
            ["kubectl", "exec", "-it", "{pod}", "--", "sh"]
                .map(String::from)
                .to_vec()
        ))
    );

    assert_eq!(
        p.core.timers,
        [Timer {
            name: "refresh".into(),
            schedule: Schedule::Every(Duration::from_secs(15)),
        }]
    );
    assert_eq!(p.core.events.len(), 1);
    assert_eq!(p.core.events[0].on, EventKind::AgentState);
    assert_eq!(
        p.core.events[0].selector,
        Labels::from([("project".into(), "infra".into())])
    );

    let keys: Vec<_> = p.core.settings.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["context", "namespace"], "in the file's order");
    let ns = &p.core.settings[1];
    assert_eq!(ns.kind(), ParamKind::ParamString);
    assert_eq!(
        ns.default.as_ref().and_then(|d| d.value.clone()),
        Some(Value::String("default".into()))
    );
    assert_eq!(p.core.settings[0].help, "kubectl context");

    let ui = p.ui.as_ref().expect("[ui] is kept");
    assert_eq!(ui.get("wasm").and_then(|v| v.as_str()), Some("ui.wasm"));
    // TOML puts the example's trailing `roles` inside the last
    // `[[ui.palette]]` table, not at the top level.
    assert!(p.roles.is_empty());
}

#[test]
fn only_the_header_is_required() {
    let p = parse(HEADER).unwrap();
    assert_eq!(p.name, "k8s");
    assert_eq!(p.description, "");
    assert_eq!(p.core, Core::default());
    assert_eq!(p.core.code, Code::None);
    assert!(p.ui.is_none() && p.roles.is_empty());
    assert!(parse(&with_header("[core]")).is_ok(), "an empty [core]");
    for field in ["schema", "name", "version", "api"] {
        let text: String = HEADER
            .lines()
            .filter(|l| !l.starts_with(field))
            .collect::<Vec<_>>()
            .join("\n");
        refused(&text, &[field]);
    }
}

#[test]
fn unsupported_schema_and_api_are_refused_naming_the_supported_ones() {
    let two = HEADER.replace("schema = 1", "schema = 2");
    refused(&two, &["schema 2", "supported: 1"]);
    // Refused for the schema, not for fields schema 1 does not know.
    refused(&format!("{two}\nnew_field = true"), &["schema 2"]);
    let api = HEADER.replace("fleet:module@1", "fleet:module@2");
    refused(&api, &["fleet:module@2", "supported: fleet:module@1"]);
    refused(&HEADER.replace("schema = 1", "schema = \"1\""), &["schema"]);
}

#[test]
fn unknown_fields_are_refused() {
    refused(&with_header("colour = \"red\""), &["colour"]);
    refused(&with_header("[core]\nwasmm = \"x.wasm\""), &["wasmm"]);
    refused(
        &with_header("[[core.actions]]\nname = \"k8s.a\"\nrun = [\"true\"]\nrnu = 1"),
        &["rnu"],
    );
}

#[test]
fn names_are_lowercase_letters_digits_and_dashes() {
    for bad in ["K8s", "k8s_x", "k8s.x", "", "k 8s", "kübe", "../x"] {
        let text = HEADER.replace("name = \"k8s\"", &format!("name = {bad:?}"));
        refused(&text, &["name"]);
    }
    let ok = HEADER.replace("name = \"k8s\"", "name = \"my-mod-2\"");
    assert_eq!(parse(&ok).unwrap().name, "my-mod-2");
    refused(
        &HEADER.replace("version = \"0.1.0\"", "version = \"\""),
        &["version"],
    );
}

fn action(body: &str) -> String {
    with_header(&format!(
        "[core]\ncapabilities = [\"exec:gh\", \"ui:pane\"]\n\n[[core.actions]]\n{body}"
    ))
}

#[test]
fn action_names_are_prefixed_by_the_module_name() {
    let ok = parse(&action(
        "name = \"k8s.list-prs\"\nrun = [\"gh\", \"pr\", \"list\"]",
    ))
    .unwrap();
    assert_eq!(ok.core.actions[0].spec.name, "k8s.list-prs");
    for bad in [
        "list",
        "gh.list",
        "k8sx.list",
        "k8s.",
        "k8s.List",
        "k8s.a.b",
        ".list",
    ] {
        refused(
            &action(&format!("name = {bad:?}\nrun = [\"gh\"]")),
            &["k8s.", "action name"],
        );
    }
    refused(
        &with_header(
            "[core]\ncapabilities = [\"exec:gh\"]\n\
             [[core.actions]]\nname = \"k8s.a\"\nrun = [\"gh\"]\n\
             [[core.actions]]\nname = \"k8s.a\"\nrun = [\"gh\"]",
        ),
        &["k8s.a", "repeated"],
    );
}

#[test]
fn a_manifest_only_run_needs_exec_of_its_program() {
    let text = with_header(
        "[core]\ncapabilities = [\"exec:kubectl\"]\n\
         [[core.actions]]\nname = \"k8s.prs\"\nrun = [\"gh\", \"pr\", \"list\"]",
    );
    refused(&text, &["k8s.prs", "exec:gh"]);
    let star = text.replace("exec:kubectl", "exec:*");
    assert!(parse(&star).is_ok(), "exec:* runs anything");
    refused(&action("name = \"k8s.a\"\nrun = []"), &["k8s.a", "empty"]);
    refused(
        &action("name = \"k8s.a\"\nrun = [\"{p}\"]\nparams = [{ key = \"p\", kind = \"string\" }]"),
        &["k8s.a", "program"],
    );
}

#[test]
fn a_pane_needs_ui_pane_and_exec() {
    let pane = "name = \"k8s.sh\"\npane = [\"gh\", \"repo\", \"view\"]";
    let p = parse(&action(pane)).unwrap();
    assert!(matches!(p.core.actions[0].run, Some(ActionRun::Pane(_))));
    let no_pane = with_header(&format!(
        "[core]\ncapabilities = [\"exec:gh\"]\n[[core.actions]]\n{pane}"
    ));
    refused(&no_pane, &["k8s.sh", "ui:pane"]);
    let no_exec = with_header(&format!(
        "[core]\ncapabilities = [\"ui:pane\"]\n[[core.actions]]\n{pane}"
    ));
    refused(&no_exec, &["k8s.sh", "exec:gh"]);
    refused(
        &action("name = \"k8s.a\"\nrun = [\"gh\"]\npane = [\"gh\"]"),
        &["k8s.a", "run", "pane"],
    );
}

#[test]
fn an_action_without_run_or_pane_needs_code() {
    refused(&action("name = \"k8s.a\""), &["k8s.a", "run", "pane"]);
    let wasm = with_header("[core]\nwasm = \"core.wasm\"\n[[core.actions]]\nname = \"k8s.a\"");
    assert_eq!(parse(&wasm).unwrap().core.actions[0].run, None);
}

#[test]
fn placeholders_name_declared_params() {
    let ok = action(
        "name = \"k8s.v\"\nrun = [\"gh\", \"pr\", \"view\", \"{pr}\", \"--repo={repo}\", \"{{literal}}\"]\n\
         params = [{ key = \"pr\", kind = \"int\", required = true }, { key = \"repo\", kind = \"string\", default = \"o/r\" }]",
    );
    assert!(parse(&ok).is_ok(), "{:?}", parse(&ok));
    refused(
        &action("name = \"k8s.v\"\nrun = [\"gh\", \"{pr}\"]"),
        &["k8s.v", "{pr}", "param"],
    );
    refused(
        &action(
            "name = \"k8s.v\"\nrun = [\"gh\", \"{pr\"]\nparams = [{ key = \"pr\", kind = \"int\" }]",
        ),
        &["k8s.v", "unclosed"],
    );
    refused(
        &action("name = \"k8s.v\"\nrun = [\"gh\", \"pr}\"]"),
        &["k8s.v", "}"],
    );
    // A list or map is not one argv element.
    for kind in ["argv", "labels"] {
        refused(
            &action(&format!(
                "name = \"k8s.v\"\nrun = [\"gh\", \"{{x}}\"]\nparams = [{{ key = \"x\", kind = \"{kind}\" }}]"
            )),
            &["k8s.v", "{x}", kind],
        );
    }
}

#[test]
fn params_take_every_kind_and_check_defaults() {
    let p = parse(&action(
        r#"name = "k8s.all"
run = ["gh"]
callers = ["user", "agents"]
destructive = true
target = "who"
params = [
  { key = "s", kind = "string", title = "S", help = "h", placeholder = "p" },
  { key = "t", kind = "text" },
  { key = "b", kind = "bool", default = true },
  { key = "i", kind = "int", default = -3 },
  { key = "d", kind = "duration", default = "30s" },
  { key = "c", kind = "choice", choices = ["a", "b"], default = "b" },
  { key = "path", kind = "path", default = "/tmp" },
  { key = "who", kind = "agent" },
  { key = "cmd", kind = "argv", default = ["ls", "-l"] },
  { key = "l", kind = "labels", default = { role = "rev" }, user_only = true },
  { key = "n", kind = "node", default = "local" },
]"#,
    ))
    .unwrap();
    let spec = &p.core.actions[0].spec;
    assert_eq!(spec.callers(), ActionCallers::UserAndAgents);
    assert!(spec.destructive);
    assert_eq!(spec.target_param, "who");
    let kinds: Vec<_> = spec.params.iter().map(|p| p.kind()).collect();
    use ParamKind::*;
    assert_eq!(
        kinds,
        [
            ParamString,
            ParamText,
            ParamBool,
            ParamInt,
            ParamDuration,
            ParamChoice,
            ParamPath,
            ParamAgent,
            ParamArgv,
            ParamLabels,
            ParamNode
        ]
    );
    let default = |k: &str| {
        spec.params
            .iter()
            .find(|p| p.key == k)
            .and_then(|p| p.default.clone())
            .and_then(|d| d.value)
    };
    assert_eq!(default("d"), Some(Value::Int(30_000)));
    assert_eq!(default("i"), Some(Value::Int(-3)));
    assert_eq!(default("n"), Some(Value::String("local".into())));
    let s = &spec.params[0];
    assert_eq!(
        (s.title.as_str(), s.help.as_str(), s.placeholder.as_str()),
        ("S", "h", "p")
    );
    assert!(spec.params[9].user_only);

    let bad_param = |param: &str, needles: &[&str]| {
        refused(
            &action(&format!(
                "name = \"k8s.a\"\nrun = [\"gh\"]\nparams = [{param}]"
            )),
            needles,
        )
    };
    bad_param(r#"{ key = "x", kind = "colour" }"#, &["\"x\"", "colour"]);
    bad_param(r#"{ key = "x" }"#, &["kind"]);
    bad_param(r#"{ kind = "string" }"#, &["key"]);
    bad_param(r#"{ key = "x", kind = "choice" }"#, &["\"x\"", "choices"]);
    bad_param(
        r#"{ key = "x", kind = "choice", choices = ["a"], default = "z" }"#,
        &["\"x\"", "\"z\""],
    );
    bad_param(
        r#"{ key = "x", kind = "bool", default = "yes" }"#,
        &["\"x\"", "bool"],
    );
    bad_param(
        r#"{ key = "x", kind = "path", default = "rel" }"#,
        &["\"x\"", "absolute"],
    );
    bad_param(
        r#"{ key = "x", kind = "duration", default = "soon" }"#,
        &["\"x\"", "duration"],
    );
    bad_param(
        r#"{ key = "x", kind = "argv", default = [] }"#,
        &["\"x\"", "empty"],
    );
    bad_param(
        r#"{ key = "x", kind = "string" }, { key = "x", kind = "int" }"#,
        &["\"x\""],
    );
    refused(
        &action("name = \"k8s.a\"\nrun = [\"gh\"]\ncallers = [\"agents\"]"),
        &["callers"],
    );
    refused(
        &action("name = \"k8s.a\"\nrun = [\"gh\"]\ntarget = \"who\""),
        &["target"],
    );
}

#[test]
fn a_node_param_names_a_known_node() {
    let node = |default: &str| {
        action(&format!(
            "name = \"k8s.a\"\nrun = [\"gh\"]\nparams = [{{ key = \"on\", kind = \"node\", default = {default:?} }}]"
        ))
    };
    assert!(parse(&node(LOCAL_NODE)).is_ok());
    refused(&node("mac-mini"), &["\"on\"", "mac-mini", "local"]);
    // Known nodes come from the caller (M6 adds remote ones).
    assert!(super::parse(&node("mac-mini"), &["local", "mac-mini"]).is_ok());
}

#[test]
fn capabilities_are_checked() {
    refused(
        &with_header("[core]\ncapabilities = [\"fs:write:/\"]"),
        &["fs:write:/"],
    );
    refused(
        &with_header("[core]\ncapabilities = [\"teleport\"]"),
        &["teleport"],
    );
    refused(
        &with_header("[core]\ncapabilities = [\"labels:a.\", \"labels:b.\"]"),
        &["label prefix"],
    );
    let p = parse(&with_header(
        "[core]\ncapabilities = [\"net:api.github.com\", \"action:projects.*\", \"spawn\"]",
    ))
    .unwrap();
    assert!(p.core.manifest.allows_action("projects.ls"));
    assert!(
        p.core
            .manifest
            .capabilities()
            .contains(&Capability::Net("api.github.com".into()))
    );
}

#[test]
fn wasm_and_command_are_exclusive_and_paths_stay_in_the_package() {
    let cmd = parse(&with_header(
        "[core]\ncommand = [\"./k8s-core\", \"--stdio\"]",
    ))
    .unwrap();
    assert_eq!(
        cmd.core.code,
        Code::Command(vec!["./k8s-core".into(), "--stdio".into()])
    );
    let nested = parse(&with_header("[core]\nwasm = \"bin/core.wasm\"")).unwrap();
    assert_eq!(nested.core.code, Code::Wasm("bin/core.wasm".into()));
    refused(
        &with_header("[core]\nwasm = \"core.wasm\"\ncommand = [\"./c\"]"),
        &["wasm", "command"],
    );
    refused(&with_header("[core]\ncommand = []"), &["command", "empty"]);
    for bad in [
        "../core.wasm",
        "/abs/core.wasm",
        "a/../../core.wasm",
        "",
        "a\\..\\b.wasm",
    ] {
        refused(&with_header(&format!("[core]\nwasm = {bad:?}")), &["wasm"]);
    }
    for bad in ["../c", "/usr/bin/c", "bin/../../c"] {
        refused(
            &with_header(&format!("[core]\ncommand = [{bad:?}]")),
            &["command"],
        );
    }
    let roles = format!("roles = [\"roles/sre.toml\"]\n{HEADER}");
    assert_eq!(parse(&roles).unwrap().roles, ["roles/sre.toml"]);
    for bad in ["../sre.toml", "/etc/sre.toml", "roles/../../x.toml"] {
        refused(&format!("roles = [{bad:?}]\n{HEADER}"), &["roles", bad]);
    }
}

/// A bare `command` program is looked up on `PATH`, so the approval must
/// name it (ADR 0184): it needs `exec:<program>`, as a `run` action does.
#[test]
fn a_bare_command_program_needs_its_exec_capability() {
    refused(
        &with_header("[core]\ncommand = [\"python3\", \"core.py\"]"),
        &["command", "python3", "exec:python3"],
    );
    let ok = parse(&with_header(
        "[core]\ncommand = [\"python3\", \"core.py\"]\ncapabilities = [\"exec:python3\"]",
    ))
    .unwrap();
    assert_eq!(
        ok.core.code,
        Code::Command(vec!["python3".into(), "core.py".into()])
    );
    // A program in the package is named by the package's hash instead.
    parse(&with_header("[core]\ncommand = [\"./core.py\"]")).unwrap();
}

#[test]
fn timers_take_an_interval_or_a_cron_and_need_code() {
    let timer = |body: &str| {
        with_header(&format!(
            "[core]\nwasm = \"c.wasm\"\n[[core.timers]]\n{body}"
        ))
    };
    let p = parse(&timer("name = \"daily\"\ncron = \"0 9 * * 1-5\"")).unwrap();
    assert_eq!(
        p.core.timers[0].schedule,
        Schedule::Cron("0 9 * * 1-5".into())
    );
    for (every, d) in [
        ("1s", 1),
        ("90s", 90),
        ("5m", 300),
        ("2h", 7200),
        ("1d", 86_400),
    ] {
        let p = parse(&timer(&format!("name = \"t\"\nevery = {every:?}"))).unwrap();
        assert_eq!(
            p.core.timers[0].schedule,
            Schedule::Every(Duration::from_secs(d))
        );
    }
    refused(&timer("name = \"t\"\nevery = \"500ms\""), &["\"t\"", "1s"]);
    refused(&timer("name = \"t\"\nevery = \"soon\""), &["\"t\"", "soon"]);
    refused(&timer("name = \"t\""), &["\"t\"", "every", "cron"]);
    refused(
        &timer("name = \"t\"\nevery = \"1m\"\ncron = \"* * * * *\""),
        &["every", "cron"],
    );
    for bad in [
        "* * * *",
        "60 * * * *",
        "* 24 * * *",
        "* * 0 * *",
        "* * * 13 *",
        "* * * * 8",
        "*/0 * * * *",
        "a * * * *",
        "5-1 * * * *",
    ] {
        refused(
            &timer(&format!("name = \"t\"\ncron = {bad:?}")),
            &["\"t\"", "cron"],
        );
    }
    for ok in [
        "*/15 * * * *",
        "0,30 8-18 * * 1-5",
        "0 0 1 1 *",
        "0 0 * * 0",
        "0 0 * * 7",
        "1-59/2 * * * *",
    ] {
        let r = parse(&timer(&format!("name = \"t\"\ncron = {ok:?}")));
        assert!(r.is_ok(), "{ok}: {r:?}");
    }
    refused(
        &timer("name = \"Bad Name\"\nevery = \"1m\""),
        &["timer", "Bad Name"],
    );
    refused(
        &timer("name = \"t\"\nevery = \"1m\"\n[[core.timers]]\nname = \"t\"\nevery = \"2m\""),
        &["\"t\"", "repeated"],
    );
    refused(
        &with_header("[[core.timers]]\nname = \"t\"\nevery = \"1m\""),
        &["timer", "wasm", "command"],
    );
}

#[test]
fn events_name_a_known_kind_and_need_code() {
    let event = |body: &str| {
        with_header(&format!(
            "[core]\nwasm = \"c.wasm\"\n[[core.events]]\n{body}"
        ))
    };
    for (on, kind) in [
        ("agent.spawned", EventKind::AgentSpawned),
        ("agent.state", EventKind::AgentState),
        ("agent.exited", EventKind::AgentExited),
        ("agent.labels", EventKind::AgentLabels),
        ("agent.reported", EventKind::AgentReported),
        ("agent.message", EventKind::AgentMessage),
        ("spawn.pending", EventKind::SpawnPending),
        ("module.settings", EventKind::ModuleSettings),
    ] {
        let p = parse(&event(&format!("on = {on:?}"))).unwrap();
        assert_eq!(p.core.events[0].on, kind);
        assert!(p.core.events[0].selector.is_empty());
    }
    refused(&event("on = \"agent.output\""), &["agent.output"]);
    let p = parse(&event(
        "on = \"agent.state\"\nselector = \"project=infra, role=rev\"",
    ))
    .unwrap();
    assert_eq!(
        p.core.events[0].selector,
        Labels::from([
            ("project".into(), "infra".into()),
            ("role".into(), "rev".into())
        ])
    );
    for bad in ["project", "=x", "a=1,a=2"] {
        refused(
            &event(&format!("on = \"agent.state\"\nselector = {bad:?}")),
            &["selector"],
        );
    }
    refused(
        &with_header("[[core.events]]\non = \"agent.state\""),
        &["event", "wasm", "command"],
    );
}

#[test]
fn settings_are_params_keyed_by_name() {
    let p = parse(&with_header(
        "[core.settings]\nmode = { kind = \"choice\", choices = [\"a\", \"b\"] }\nlimit = { kind = \"int\", default = 5 }",
    ))
    .unwrap();
    let keys: Vec<_> = p.core.settings.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["mode", "limit"], "in the file's order");
    assert_eq!(p.core.settings[0].choices, ["a", "b"]);
    refused(
        &with_header("[core.settings]\nlimit = { kind = \"int\", default = \"five\" }"),
        &["setting", "\"limit\"", "int"],
    );
    refused(
        &with_header("[core.settings]\nlimit = { key = \"other\", kind = \"int\" }"),
        &["\"limit\"", "key"],
    );
    refused(
        &with_header("[core.settings]\nlimit = { kind = \"agent\" }"),
        &["\"limit\"", "agent"],
    );
}

#[test]
fn load_reads_module_toml_from_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    assert!(load(dir.path(), NODES).unwrap_err().contains(MANIFEST_FILE));
    std::fs::write(dir.path().join(MANIFEST_FILE), SPEC_EXAMPLE).unwrap();
    assert_eq!(load(dir.path(), NODES).unwrap().name, "k8s");
    std::fs::write(dir.path().join(MANIFEST_FILE), "schema = ").unwrap();
    assert!(load(dir.path(), NODES).unwrap_err().contains(MANIFEST_FILE));
}

#[test]
fn defaults_the_call_checks_would_refuse_are_refused() {
    let one = |param: &str| {
        action(&format!(
            "name = \"k8s.a\"\nrun = [\"gh\"]\nparams = [{param}]"
        ))
    };
    // An agent default would skip the call's scope check: none in schema 1.
    refused(
        &one(r#"{ key = "who", kind = "agent", default = "bob" }"#),
        &["\"who\"", "agent"],
    );
    refused(
        &one(r#"{ key = "who", kind = "agent", default = 2 }"#),
        &["\"who\"", "agent"],
    );
    refused(
        &one(r#"{ key = "l", kind = "labels", default = { "fleet.role" = "x" } }"#),
        &["\"l\"", "fleet.role", "reserved"],
    );
}

#[test]
fn a_placeholder_names_a_param_that_always_has_a_value() {
    let run = |param: &str| {
        action(&format!(
            "name = \"k8s.a\"\nrun = [\"gh\", \"{{x}}\"]\nparams = [{param}]"
        ))
    };
    refused(
        &run(r#"{ key = "x", kind = "string" }"#),
        &["k8s.a", "{x}", "required", "default"],
    );
    assert!(parse(&run(r#"{ key = "x", kind = "string", required = true }"#)).is_ok());
    assert!(parse(&run(r#"{ key = "x", kind = "string", default = "" }"#)).is_ok());
}

#[test]
fn paths_name_files_and_programs_are_not_empty() {
    for bad in [".", "./", "a/", "a//b.wasm", "a/./b.wasm"] {
        refused(&with_header(&format!("[core]\nwasm = {bad:?}")), &["wasm"]);
    }
    refused(&format!("roles = [\"./\"]\n{HEADER}"), &["roles"]);
    assert!(parse(&with_header("[core]\nwasm = \"./core.wasm\"")).is_ok());
    for bad in ["", ".", ".."] {
        refused(
            &with_header(&format!("[core]\ncommand = [{bad:?}]")),
            &["command"],
        );
    }
    assert!(
        parse(&with_header(
            "[core]\ncommand = [\"python3\", \"core.py\"]\ncapabilities = [\"exec:python3\"]"
        ))
        .is_ok()
    );
}

#[test]
fn cron_numbers_are_plain_digits() {
    let timer = |cron: &str| {
        with_header(&format!(
            "[core]\nwasm = \"c.wasm\"\n[[core.timers]]\nname = \"t\"\ncron = {cron:?}"
        ))
    };
    for bad in ["+5 * * * *", "*/+2 * * * *", "1-+3 * * * *"] {
        refused(&timer(bad), &["cron"]);
    }
}

#[test]
fn setting_keys_are_names() {
    for bad in ["\"\"", "\"a b\"", "\"A\""] {
        refused(
            &with_header(&format!("[core.settings]\n{bad} = {{ kind = \"string\" }}")),
            &["setting"],
        );
    }
}

#[test]
fn selector_pairs_have_keys_and_values() {
    let event = |sel: &str| {
        with_header(&format!(
            "[core]\nwasm = \"c.wasm\"\n[[core.events]]\non = \"agent.state\"\nselector = {sel:?}"
        ))
    };
    for bad in ["k=", "a b=c", "k=v,=x"] {
        refused(&event(bad), &["selector"]);
    }
    assert!(
        parse(&event("fleet.role=rev")).is_ok(),
        "fleet. keys are readable"
    );
}
