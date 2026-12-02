//! A [`Module`] built from a manifest alone (modules spec §4, ADR 0181
//! §7): its `run = [...]` actions exec their argv through the checked
//! host, with each `{param}` substituted inside its one argv element
//! (never a shell), and return the output.
//!
//! It is held to everything a native module is: the registry validates
//! the call (callers, params, scope) and the checked host holds `exec` to
//! the manifest's `exec:` capabilities.

use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::view::Kind as ViewKind;
use fleet_proto::{ActionDone, ActionSpec, TextView, View};

use super::caps::{Piece, pieces};
use super::manifest::{ActionRun, Package};
use crate::error::ActionError;
use crate::host::{BoxFuture, ExecOutput, ExecRequest, Host};
use crate::manifest::{Manifest, plain_absolute};
use crate::params::Params;
use crate::registry::{ActionCall, ActionOutcome, Module};

/// A package's manifest-only part as a [`Module`]. It lists only the
/// `run` actions: `pane` actions wait for terminal panes (slice 11), and
/// actions without either for the code hosts (slices 5, 6).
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

    /// The `run` argv and spec of action `short`.
    fn find(&self, short: &str) -> Option<(&ActionSpec, &[String])> {
        let name = format!("{}.{short}", self.package.name);
        self.package
            .core
            .actions
            .iter()
            .find(|a| a.spec.name == name)
            .and_then(|a| match &a.run {
                Some(ActionRun::Run(argv)) => Some((&a.spec, argv.as_slice())),
                _ => None,
            })
    }
}

/// `template` with every `{param}` replaced by its value in `params`,
/// inside the element it appears in: a value never splits or joins
/// elements. `Err` when a placeholder's param has no value of one
/// element (the loader and the call's validation make that impossible).
pub fn substitute(template: &[String], params: &Params) -> Result<Vec<String>, ActionError> {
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

/// The call's cwd when it is a plain absolute path (the CLI sends the
/// shell's), else the node user's home (the GUI sends none), else `/`.
fn cwd_of(call_cwd: &str) -> String {
    if plain_absolute(call_cwd) {
        return call_cwd.to_owned();
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| plain_absolute(h))
        .unwrap_or_else(|| "/".into())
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
        let detail = detail.trim();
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
        self.package
            .core
            .actions
            .iter()
            .filter(|a| matches!(a.run, Some(ActionRun::Run(_))))
            .map(|a| a.spec.clone())
            .collect()
    }

    fn run<'a>(
        &'a self,
        host: &'a dyn Host,
        call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
        Box::pin(async move {
            let Some((spec, template)) = self.find(&call.action) else {
                return Err(ActionError::invalid(format!(
                    "no action {}.{}",
                    self.package.name, call.action
                )));
            };
            let argv = substitute(template, &call.params)?;
            let program = argv.first().cloned().unwrap_or_default();
            let out = host
                .exec(ExecRequest {
                    argv,
                    cwd: cwd_of(&call.cwd),
                    // The node's default timeout and output cap, as for a
                    // native action's exec.
                    ..Default::default()
                })
                .await?;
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
}
