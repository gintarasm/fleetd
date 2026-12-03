//! A [`Module`] built from a manifest alone (modules spec §4, ADR 0181
//! §7): its `run = [...]` actions exec their argv through the checked
//! host, with each `{param}` substituted inside its one argv element
//! (never a shell), and return the output.
//!
//! It is held to everything a native module is: the registry validates
//! the call (callers, params, scope) and the checked host holds `exec` to
//! the manifest's `exec:` capabilities.
//!
//! Its `pane = [...]` actions are [`Module::panes`] (ADR 0187): the
//! registry validates them the same way, then fleetd runs the substituted
//! argv in a terminal pane.

use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::view::Kind as ViewKind;
use fleet_proto::{ActionDone, ActionSpec, ParamKind, ParamSpec, TextView, View};

use super::caps::{Piece, pieces};
use super::manifest::{ActionRun, Package};
use crate::error::ActionError;
use crate::events::Subscriptions;
use crate::host::{BoxFuture, ExecOutput, ExecRequest, Host};
use crate::manifest::{Manifest, plain_absolute};
use crate::params::Params;
use crate::registry::{ActionCall, ActionOutcome, Module, PaneCommand};

/// A package's manifest-only part as a [`Module`]. It lists the `run`
/// actions as actions and the `pane` actions as panes; actions with
/// neither wait for the code hosts (slices 5, 6).
pub struct ManifestModule {
    package: Package,
}

impl ManifestModule {
    pub fn new(package: Package) -> ManifestModule {
        ManifestModule { package }
    }

    pub fn package(&self) -> &Package {
        &self.package
    }

    /// The spec and argv of action `short`: its `run` one, or with `pane`
    /// its `pane` one.
    fn find(&self, short: &str, pane: bool) -> Option<(&ActionSpec, &[String])> {
        let name = format!("{}.{short}", self.package.name);
        self.package
            .core
            .actions
            .iter()
            .find(|a| a.spec.name == name)
            .and_then(|a| match (&a.run, pane) {
                (Some(ActionRun::Run(argv)), false) | (Some(ActionRun::Pane(argv)), true) => {
                    Some((&a.spec, argv.as_slice()))
                }
                _ => None,
            })
    }

    /// The specs of its actions that `run` (or with `pane`, open a pane).
    fn specs(&self, pane: bool) -> Vec<ActionSpec> {
        self.package
            .core
            .actions
            .iter()
            .filter(|a| match &a.run {
                Some(ActionRun::Run(_)) => !pane,
                Some(ActionRun::Pane(_)) => pane,
                None => false,
            })
            .map(|a| a.spec.clone())
            .collect()
    }
}

/// The most of a failed run's stderr (or stdout) an error carries: its
/// end, where tools put the reason.
const MAX_DETAIL: usize = 4 * 1024;

/// `template` (an argv of `spec`'s) with every `{param}` replaced by its
/// value in `params`, inside the element it appears in: a value never
/// splits or joins elements. Bools are `true`/`false`, ints decimal, and
/// durations in the manifest's own syntax (`30s`, `1500ms`), not bare
/// milliseconds. `Err` when a placeholder's param has no value of one
/// element (the loader and the call's validation make that impossible).
///
/// Values are not checked further (ADR 0181 §7): one starting with `-`
/// in a positional slot reaches the program as an option, so a manifest
/// puts `--` before positional placeholders (`["kubectl", "logs", "--",
/// "{pod}"]`) or writes options as `--flag={x}`.
pub fn substitute(
    spec: &ActionSpec,
    template: &[String],
    params: &Params,
) -> Result<Vec<String>, ActionError> {
    let is_duration = |key: &str| {
        spec.params
            .iter()
            .any(|p| p.key == key && p.kind() == ParamKind::ParamDuration)
    };
    template
        .iter()
        .map(|element| {
            let mut out = String::new();
            for piece in pieces(element).map_err(ActionError::invalid)? {
                match piece {
                    Piece::Text(t) => out.push_str(&t),
                    Piece::Param(key) => match params.get(key) {
                        Some(Value::String(s)) => out.push_str(s),
                        Some(Value::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
                        Some(Value::Int(i)) if is_duration(key) => out.push_str(&duration(*i)),
                        Some(Value::Int(i)) => out.push_str(&i.to_string()),
                        Some(_) => {
                            return Err(ActionError::invalid(format!(
                                "{{{key}}} is not one argv element"
                            )));
                        }
                        None => {
                            return Err(ActionError::invalid(format!("{{{key}}} has no value")));
                        }
                    },
                }
            }
            Ok(out)
        })
        .collect()
}

/// `ms` in the largest unit that divides it exactly (`d`, `h`, `m`, `s`,
/// `ms`), the syntax a manifest writes durations in.
fn duration(ms: i64) -> String {
    const UNITS: [(i64, &str); 4] = [
        (86_400_000, "d"),
        (3_600_000, "h"),
        (60_000, "m"),
        (1_000, "s"),
    ];
    UNITS
        .iter()
        .find(|(n, _)| ms != 0 && ms % n == 0)
        .map(|(n, unit)| format!("{}{unit}", ms / n))
        .unwrap_or_else(|| format!("{ms}ms"))
}

/// The call's cwd when it is a plain absolute path (the CLI sends the
/// shell's), else the node user's home (the GUI sends none), else `/`.
fn cwd_of(call_cwd: &str, home: Option<String>) -> String {
    if plain_absolute(call_cwd) {
        return call_cwd.to_owned();
    }
    home.filter(|h| plain_absolute(h))
        .unwrap_or_else(|| "/".into())
}

/// `s`'s last [`MAX_DETAIL`] bytes (on a char boundary), marked when cut.
fn tail(s: &str) -> String {
    if s.len() <= MAX_DETAIL {
        return s.to_owned();
    }
    let mut start = s.len() - MAX_DETAIL;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("… {}", &s[start..])
}

/// The text of a stream, noting a truncation.
fn text(bytes: &[u8], truncated: bool) -> String {
    let mut s = String::from_utf8_lossy(bytes).into_owned();
    if truncated {
        if !s.ends_with('\n') && !s.is_empty() {
            s.push('\n');
        }
        s.push_str("… (output truncated)");
    }
    s
}

/// A finished run as the action's outcome: its stdout as a text view, or
/// `done` when it printed nothing; a failure carries stderr (or stdout).
fn outcome(
    spec: &ActionSpec,
    program: &str,
    out: ExecOutput,
) -> Result<ActionOutcome, ActionError> {
    let title = if spec.title.is_empty() {
        spec.name.clone()
    } else {
        spec.title.clone()
    };
    if out.timed_out {
        return Err(ActionError::failed(format!(
            "{}: {program} timed out",
            spec.name
        )));
    }
    if out.exit_code != Some(0) {
        let how = match out.exit_code {
            Some(code) => format!("exited with {code}"),
            None => "was killed by a signal".into(),
        };
        let detail = if out.stderr.iter().any(|b| !b.is_ascii_whitespace()) {
            text(&out.stderr, out.stderr_truncated)
        } else {
            text(&out.stdout, out.stdout_truncated)
        };
        let detail = tail(detail.trim());
        let sep = if detail.is_empty() { "" } else { ": " };
        return Err(ActionError::failed(format!(
            "{}: {program} {how}{sep}{detail}",
            spec.name
        )));
    }
    if out.stdout.iter().all(u8::is_ascii_whitespace) && !out.stdout_truncated {
        return Ok(Outcome::Done(ActionDone {
            message: format!("{title}: done"),
        }));
    }
    Ok(Outcome::View(View {
        kind: Some(ViewKind::Text(TextView {
            title,
            text: text(&out.stdout, out.stdout_truncated),
        })),
    }))
}

impl Module for ManifestModule {
    fn id(&self) -> &str {
        &self.package.name
    }

    fn manifest(&self) -> Result<Manifest, String> {
        Ok(self.package.core.manifest.clone())
    }

    fn actions(&self) -> Vec<ActionSpec> {
        self.specs(false)
    }

    fn panes(&self) -> Vec<ActionSpec> {
        self.specs(true)
    }

    fn pane(&self, call: &ActionCall) -> Result<PaneCommand, ActionError> {
        let Some((spec, template)) = self.find(&call.action, true) else {
            return Err(ActionError::invalid(format!(
                "no pane action {}.{}",
                self.package.name, call.action
            )));
        };
        let title = if spec.title.is_empty() {
            spec.name.clone()
        } else {
            spec.title.clone()
        };
        Ok(PaneCommand {
            argv: substitute(spec, template, &call.params)?,
            cwd: cwd_of(&call.cwd, std::env::var("HOME").ok()),
            title,
        })
    }

    fn settings(&self) -> Vec<ParamSpec> {
        self.package.core.settings.clone()
    }

    /// None: a manifest-only package has no events or timers (ADR 0181:
    /// they need code), and nothing here runs a package's code yet, so a
    /// package never gets an event worker.
    // TODO(slice 9, ADR 0185): the WASM core's `Module` (#311's
    // `WasmModule`) returns `package.core.events` and `timers` here and
    // forwards `Module::handle` to a guest export; #311's world `core`
    // exports only `run`, so a `handle` export is still to add there.
    fn subscriptions(&self) -> Subscriptions {
        Subscriptions::default()
    }

    fn run<'a>(
        &'a self,
        host: &'a dyn Host,
        call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
        Box::pin(async move {
            let Some((spec, template)) = self.find(&call.action, false) else {
                return Err(ActionError::invalid(format!(
                    "no action {}.{}",
                    self.package.name, call.action
                )));
            };
            let argv = substitute(spec, template, &call.params)?;
            let program = argv.first().cloned().unwrap_or_default();
            let cwd = cwd_of(&call.cwd, std::env::var("HOME").ok());
            let out = host
                .exec(ExecRequest {
                    argv,
                    cwd: cwd.clone(),
                    // The node's default timeout and output cap, as for a
                    // native action's exec.
                    ..Default::default()
                })
                .await
                .map_err(|e| match e {
                    // A refusal or a cancel reads as itself.
                    ActionError::Forbidden(_) | ActionError::Cancelled => e,
                    // A missing program or cwd: name the action and both.
                    ActionError::Invalid(m) | ActionError::Failed(m) | ActionError::Fault(m) => {
                        ActionError::failed(format!(
                            "{}: could not run {program} in {cwd}: {m}",
                            spec.name
                        ))
                    }
                })?;
            outcome(spec, &program, out)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use fleet_proto::{ParamValue, RunAction};

    use super::*;
    use crate::checked::CancelFlag;
    use crate::fake::FakeHost;
    use crate::host::Caller;
    use crate::package::{Core, LOCAL_NODE, PackageAction};
    use crate::registry::Registry;

    const GH: &str = r#"
schema = 1
name = "gh"
version = "0.1.0"
api = "fleet:module@1"

[core]
capabilities = ["exec:gh", "exec:kubectl", "ui:pane"]

[[core.actions]]
name = "gh.logs"
title = "Pod logs"
run = ["kubectl", "logs", "{pod}", "--tail={lines}", "{{raw}}", "--follow={follow}"]
params = [
  { key = "pod", kind = "string", required = true },
  { key = "lines", kind = "int", default = 100 },
  { key = "follow", kind = "bool", default = false },
]

[[core.actions]]
name = "gh.prs"
callers = ["user", "agents"]
run = ["gh", "pr", "list"]

[[core.actions]]
name = "gh.shell"
pane = ["kubectl", "exec", "-it", "{pod}", "--", "sh"]
params = [{ key = "pod", kind = "string", required = true }]
"#;

    fn module() -> Arc<ManifestModule> {
        Arc::new(ManifestModule::new(
            super::super::parse(GH, &[LOCAL_NODE]).unwrap(),
        ))
    }

    fn req(name: &str, params: &[(&str, Value)], cwd: &str) -> RunAction {
        RunAction {
            name: name.into(),
            params: params
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string(),
                        ParamValue {
                            value: Some(v.clone()),
                        },
                    )
                })
                .collect::<HashMap<_, _>>(),
            cwd: cwd.into(),
        }
    }

    async fn run(
        m: Arc<ManifestModule>,
        host: &FakeHost,
        req: RunAction,
    ) -> Result<ActionOutcome, ActionError> {
        let r = Registry::new(vec![m]).unwrap();
        r.run(req, CancelFlag::default(), |_| host).await
    }

    fn pod(v: &str) -> (&'static str, Value) {
        ("pod", Value::String(v.into()))
    }

    #[tokio::test]
    async fn a_value_with_spaces_or_semicolons_stays_one_argv_element() {
        let host = FakeHost::new(Caller::User);
        for nasty in ["a b", "x; rm -rf /", "$(id) `id` | cat", "{lines}", ""] {
            run(module(), &host, req("gh.logs", &[pod(nasty)], "/repo"))
                .await
                .unwrap();
            let execs = host.execs.lock().unwrap();
            let last = execs.last().unwrap();
            assert_eq!(
                last.argv,
                [
                    "kubectl",
                    "logs",
                    nasty,
                    "--tail=100",
                    "{raw}",
                    "--follow=false"
                ],
            );
        }
        run(
            module(),
            &host,
            req(
                "gh.logs",
                &[
                    pod("p"),
                    ("lines", Value::Int(5)),
                    ("follow", Value::Bool(true)),
                ],
                "/repo",
            ),
        )
        .await
        .unwrap();
        let execs = host.execs.lock().unwrap();
        assert_eq!(
            execs.last().unwrap().argv,
            ["kubectl", "logs", "p", "--tail=5", "{raw}", "--follow=true"]
        );
    }

    #[tokio::test]
    async fn a_missing_required_param_is_refused_before_exec() {
        let host = FakeHost::new(Caller::User);
        let e = run(module(), &host, req("gh.logs", &[], "/repo"))
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Invalid(_)), "{e}");
        assert!(e.to_string().contains("\"pod\""), "{e}");
        assert!(host.calls().is_empty(), "nothing ran");
    }

    #[tokio::test]
    async fn the_exec_capability_is_checked_when_it_runs() {
        // The loader refuses this; built by hand as a stale or edited
        // package might be.
        let mut package = super::super::parse(GH, &[LOCAL_NODE]).unwrap();
        package.core.manifest = Manifest::parse(&["exec:gh"]).unwrap();
        let host = FakeHost::new(Caller::User);
        let m = Arc::new(ManifestModule::new(package.clone()));
        let e = run(m, &host, req("gh.logs", &[pod("p")], "/repo"))
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        assert!(e.to_string().contains("exec:kubectl"), "{e}");
        assert!(host.calls().is_empty(), "nothing ran");
        // `exec:*` runs anything.
        package.core.manifest = Manifest::parse(&["exec:*"]).unwrap();
        let m = Arc::new(ManifestModule::new(package));
        run(m, &host, req("gh.logs", &[pod("p")], "/repo"))
            .await
            .unwrap();
        assert_eq!(
            host.calls(),
            ["exec kubectl logs p --tail=100 {raw} --follow=false"]
        );
    }

    #[tokio::test]
    async fn callers_apply_as_for_native_actions() {
        let r = Registry::new(vec![module()]).unwrap();
        let names = |c| -> Vec<String> { r.list(c).into_iter().map(|a| a.name).collect() };
        assert_eq!(names(Caller::User), ["gh.logs", "gh.prs"]);
        assert_eq!(names(Caller::Agent(3)), ["gh.prs"]);
        let agent = FakeHost::new(Caller::Agent(3));
        let e = r
            .run(
                req("gh.logs", &[pod("p")], "/r"),
                CancelFlag::default(),
                |_| &agent,
            )
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        assert!(agent.calls().is_empty());
        r.run(req("gh.prs", &[], "/r"), CancelFlag::default(), |_| &agent)
            .await
            .unwrap();
        assert_eq!(agent.calls(), ["exec gh pr list"]);
    }

    #[tokio::test]
    async fn it_runs_in_the_callers_cwd_with_the_nodes_timeout() {
        let host = FakeHost::new(Caller::User);
        run(module(), &host, req("gh.prs", &[], "/repo/sub"))
            .await
            .unwrap();
        run(module(), &host, req("gh.prs", &[], "")).await.unwrap();
        run(module(), &host, req("gh.prs", &[], "rel/../x"))
            .await
            .unwrap();
        let execs = host.execs.lock().unwrap();
        assert_eq!(execs[0].cwd, "/repo/sub");
        assert_eq!(execs[0].timeout_ms, 0, "the node's default, as native");
        assert_eq!(execs[0].max_output, 0);
        assert!(!execs[0].clear_env && execs[0].env.is_empty());
        for e in &execs[1..] {
            assert!(plain_absolute(&e.cwd), "{:?}", e.cwd);
        }
    }

    async fn answer(out: ExecOutput) -> Result<ActionOutcome, ActionError> {
        let mut host = FakeHost::new(Caller::User);
        host.exec_output = Some(out);
        run(module(), &host, req("gh.logs", &[pod("p")], "/repo")).await
    }

    fn ok(stdout: &str) -> ExecOutput {
        ExecOutput {
            exit_code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn output_is_a_text_view_or_done() {
        assert_eq!(
            answer(ok("line 1\nline 2\n")).await.unwrap(),
            Outcome::View(View {
                kind: Some(ViewKind::Text(TextView {
                    title: "Pod logs".into(),
                    text: "line 1\nline 2\n".into(),
                })),
            })
        );
        assert_eq!(
            answer(ok(" \n")).await.unwrap(),
            Outcome::Done(ActionDone {
                message: "Pod logs: done".into()
            })
        );
        let mut cut = ok("a");
        cut.stdout_truncated = true;
        let Outcome::View(v) = answer(cut).await.unwrap() else {
            panic!()
        };
        let Some(ViewKind::Text(t)) = v.kind else {
            panic!()
        };
        assert_eq!(t.text, "a\n… (output truncated)");
    }

    #[tokio::test]
    async fn a_failure_is_an_error_naming_the_action() {
        let e = answer(ExecOutput {
            exit_code: Some(2),
            stdout: b"partial".to_vec(),
            stderr: b"error: no pod p\n".to_vec(),
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert_eq!(
            e,
            ActionError::failed("gh.logs: kubectl exited with 2: error: no pod p")
        );
        let e = answer(ExecOutput {
            exit_code: Some(1),
            stdout: b"why\n".to_vec(),
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert_eq!(
            e,
            ActionError::failed("gh.logs: kubectl exited with 1: why")
        );
        let e = answer(ExecOutput {
            exit_code: None,
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert_eq!(
            e,
            ActionError::failed("gh.logs: kubectl was killed by a signal")
        );
        let e = answer(ExecOutput {
            timed_out: true,
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert_eq!(e, ActionError::failed("gh.logs: kubectl timed out"));
    }

    #[test]
    fn durations_are_substituted_in_the_manifests_syntax() {
        assert_eq!(duration(30_000), "30s");
        assert_eq!(duration(1_500), "1500ms");
        assert_eq!(duration(300_000), "5m");
        assert_eq!(duration(7_200_000), "2h");
        assert_eq!(duration(86_400_000), "1d");
        assert_eq!(duration(0), "0ms");
    }

    #[tokio::test]
    async fn a_duration_param_is_not_bare_milliseconds() {
        let text = r#"
schema = 1
name = "w"
version = "1"
api = "fleet:module@1"
[core]
capabilities = ["exec:sleep"]
[[core.actions]]
name = "w.wait"
run = ["sleep", "{t}", "{n}"]
params = [
  { key = "t", kind = "duration", default = "30s" },
  { key = "n", kind = "int", default = 30000 },
]
"#;
        let m = Arc::new(ManifestModule::new(
            super::super::parse(text, &[LOCAL_NODE]).unwrap(),
        ));
        let host = FakeHost::new(Caller::User);
        run(m, &host, req("w.wait", &[], "/")).await.unwrap();
        assert_eq!(host.calls(), ["exec sleep 30s 30000"]);
    }

    #[test]
    fn a_bad_cwd_falls_back_to_home_then_root() {
        let home = || Some("/Users/u".to_string());
        assert_eq!(cwd_of("/repo", home()), "/repo");
        assert_eq!(cwd_of("", home()), "/Users/u");
        assert_eq!(cwd_of("rel", home()), "/Users/u");
        assert_eq!(cwd_of("/a/../b", home()), "/Users/u");
        assert_eq!(cwd_of("", Some("relative".into())), "/");
        assert_eq!(cwd_of("", None), "/");
    }

    #[tokio::test]
    async fn a_run_that_cannot_start_names_the_action_program_and_cwd() {
        let mut host = FakeHost::new(Caller::User);
        host.exec_error = Some(ActionError::failed(
            "No such file or directory (os error 2)",
        ));
        let e = run(module(), &host, req("gh.prs", &[], "/gone"))
            .await
            .unwrap_err();
        assert_eq!(
            e,
            ActionError::failed(
                "gh.prs: could not run gh in /gone: No such file or directory (os error 2)"
            )
        );
        host.exec_error = Some(ActionError::Cancelled);
        let e = run(module(), &host, req("gh.prs", &[], "/r"))
            .await
            .unwrap_err();
        assert_eq!(e, ActionError::Cancelled);
    }

    #[tokio::test]
    async fn a_long_failure_keeps_only_its_end() {
        let mut stderr = "x".repeat(10_000);
        stderr.push_str("é the reason");
        let e = answer(ExecOutput {
            exit_code: Some(1),
            stderr: stderr.into_bytes(),
            ..Default::default()
        })
        .await
        .unwrap_err();
        let ActionError::Failed(m) = e else { panic!() };
        assert!(m.ends_with("é the reason"), "{m}");
        assert!(m.contains(": … x"), "{m}");
        assert!(m.len() < MAX_DETAIL + 100, "{}", m.len());
    }

    #[tokio::test]
    async fn pane_and_code_actions_are_not_listed_or_run() {
        let m = module();
        assert!(!m.actions().iter().any(|a| a.name == "gh.shell"));
        let host = FakeHost::new(Caller::User);
        let e = run(m, &host, req("gh.shell", &[pod("p")], "/r"))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("no action"), "{e}");
        // An action the code would handle (a hand-built package).
        let mut package = super::super::parse(GH, &[LOCAL_NODE]).unwrap();
        package.core = Core {
            actions: vec![PackageAction {
                spec: ActionSpec {
                    name: "gh.code".into(),
                    ..Default::default()
                },
                run: None,
            }],
            ..package.core
        };
        assert!(ManifestModule::new(package).actions().is_empty());
        assert!(host.calls().is_empty());
    }

    async fn open(host: &FakeHost, req: RunAction) -> Result<PaneCommand, ActionError> {
        let r = Registry::new(vec![module()]).unwrap();
        r.open_pane(req, CancelFlag::default(), |_| host).await
    }

    #[tokio::test]
    async fn pane_actions_are_listed_as_panes_and_open_without_running_anything() {
        let r = Registry::new(vec![module()]).unwrap();
        let panes: Vec<_> = r
            .list_panes(Caller::User)
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(panes, ["gh.shell"]);
        assert!(r.list_panes(Caller::Agent(1)).is_empty());
        assert!(!r.list(Caller::User).iter().any(|a| a.name == "gh.shell"));
        let host = FakeHost::new(Caller::User);
        let got = open(&host, req("gh.shell", &[pod("a b; sh")], "/repo"))
            .await
            .unwrap();
        assert_eq!(
            got,
            PaneCommand {
                argv: vec![
                    "kubectl".into(),
                    "exec".into(),
                    "-it".into(),
                    "a b; sh".into(),
                    "--".into(),
                    "sh".into()
                ],
                cwd: "/repo".into(),
                title: "gh.shell".into(),
            }
        );
        assert!(host.calls().is_empty(), "opening runs nothing");
    }

    #[tokio::test]
    async fn a_pane_is_refused_to_agents_unknown_names_run_actions_and_bad_params() {
        let agent = FakeHost::new(Caller::Agent(7));
        let e = open(&agent, req("gh.shell", &[pod("p")], "/r"))
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        let user = FakeHost::new(Caller::User);
        for name in ["gh.prs", "gh.nope"] {
            let e = open(&user, req(name, &[], "/r")).await.unwrap_err();
            assert!(e.to_string().contains("no pane action"), "{e}");
        }
        let e = open(&user, req("gh.shell", &[], "/r")).await.unwrap_err();
        assert!(matches!(e, ActionError::Invalid(_)), "{e}");
        assert!(e.to_string().contains("pod"), "{e}");
    }

    #[tokio::test]
    async fn a_pane_action_without_ui_pane_is_refused_at_load() {
        let text = GH.replace(r#""ui:pane""#, r#""exec:sh""#);
        let e = super::super::parse(&text, &[LOCAL_NODE]).unwrap_err();
        assert!(e.contains("ui:pane"), "{e}");
        // A package built past the loader keeps its run actions, but its
        // panes are refused when opened.
        let mut package = super::super::parse(GH, &[LOCAL_NODE]).unwrap();
        package.core.manifest = Manifest::parse(&["exec:kubectl"]).unwrap();
        let r = Registry::new(vec![Arc::new(ManifestModule::new(package))]).unwrap();
        let host = FakeHost::new(Caller::User);
        let e = r
            .open_pane(
                req("gh.shell", &[pod("p")], "/r"),
                CancelFlag::default(),
                |_| &host,
            )
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        assert!(e.to_string().contains("ui:pane"), "{e}");
    }

    #[tokio::test]
    async fn a_pane_program_outside_exec_is_refused_when_opened() {
        let mut package = super::super::parse(GH, &[LOCAL_NODE]).unwrap();
        package.core.manifest = Manifest::parse(&["exec:gh", "ui:pane"]).unwrap();
        let r = Registry::new(vec![Arc::new(ManifestModule::new(package))]).unwrap();
        let host = FakeHost::new(Caller::User);
        let e = r
            .open_pane(
                req("gh.shell", &[pod("p")], "/r"),
                CancelFlag::default(),
                |_| &host,
            )
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        assert!(e.to_string().contains("exec:kubectl"), "{e}");
    }
}
