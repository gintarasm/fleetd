//! The [`Module`] trait and the [`Registry`] that lists and runs their
//! actions (ADR 0092).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use fleet_proto::action_result::Outcome;
use fleet_proto::{ActionCallers, ActionSpec, ParamKind, ParamSpec, RunAction};

use crate::checked::{CancelFlag, Checked};
use crate::error::ActionError;
use crate::events::{Delivery, Dispatcher, MakeHost, Subscriptions};
use crate::host::{BoxFuture, Caller, Host, HostResult, Labels, Storage};
use crate::manifest::Manifest;
use crate::params::{Params, validate};

mod faults;
mod live;
pub use faults::{Clock, FAULT_WINDOW, Faults, MAX_FAULTS, SystemClock};
pub use live::Live;

/// What an action returns when it does not fail: `done`, `spawned`, a
/// `view` or an overridable `refused`.
pub type ActionOutcome = Outcome;

/// One call of an action, as the module gets it: already validated.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionCall {
    /// The action's name without the module's (`new-agent` for
    /// `git-worktree.new-agent`).
    pub action: String,
    pub params: Params,
    /// The caller's working directory (the CLI sends the shell's).
    pub cwd: String,
}

/// What a terminal pane runs (ADR 0187): `argv` in `cwd`, never through
/// a shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneCommand {
    pub argv: Vec<String>,
    /// A plain absolute path.
    pub cwd: String,
    /// The action's title (its name when it has none), for the pane's tab.
    pub title: String,
}

/// Where a spawn starts, found on the node's host only when a spawn hook
/// asks (ADR 0144): a spawn no hook places never touches the filesystem.
pub trait SpawnPlace: Send + Sync {
    /// The folder the agent starts in, as a real path (symlinks resolved,
    /// when it exists).
    fn cwd(&self) -> String;
    /// The real path of the main checkout of `cwd`'s repository
    /// (`GitInfo.main_checkout`); empty when none.
    fn main_checkout(&self, cwd: &str) -> String;
}

/// Facts known up front (tests, a host that has them already).
struct Known {
    cwd: String,
    main_checkout: String,
}

impl SpawnPlace for Known {
    fn cwd(&self) -> String {
        self.cwd.clone()
    }
    fn main_checkout(&self, _cwd: &str) -> String {
        self.main_checkout.clone()
    }
}

/// A spawn as a module's spawn hook sees it (ADR 0144): the user's spawn
/// of a root agent, before it starts. Its place is found once, when first
/// asked.
pub struct SpawnContext {
    /// The labels it is spawned with: the request's, and its role's.
    pub labels: Labels,
    place: Box<dyn SpawnPlace>,
    cwd: OnceLock<String>,
    main_checkout: OnceLock<String>,
}

impl SpawnContext {
    pub fn new(labels: Labels, place: Box<dyn SpawnPlace>) -> Self {
        SpawnContext {
            labels,
            place,
            cwd: OnceLock::new(),
            main_checkout: OnceLock::new(),
        }
    }

    /// A spawn whose place is known.
    pub fn known(cwd: &str, main_checkout: &str, labels: Labels) -> Self {
        SpawnContext::new(
            labels,
            Box::new(Known {
                cwd: cwd.to_owned(),
                main_checkout: main_checkout.to_owned(),
            }),
        )
    }

    /// See [`SpawnPlace::cwd`].
    pub fn cwd(&self) -> &str {
        self.cwd.get_or_init(|| self.place.cwd())
    }

    /// See [`SpawnPlace::main_checkout`].
    pub fn main_checkout(&self) -> &str {
        self.main_checkout
            .get_or_init(|| self.place.main_checkout(self.cwd()))
    }
}

/// A module: native now, a WASM component behind the same trait in M5.
pub trait Module: Send + Sync {
    /// `[a-z0-9-]+`, the prefix of its actions' names (`git-worktree`).
    fn id(&self) -> &str;
    /// What it uses; the host holds it to this.
    fn manifest(&self) -> Result<Manifest, String>;
    /// Its actions; static (the registry reads them once).
    fn actions(&self) -> Vec<ActionSpec>;
    /// Its settings' schema (`[core.settings]`), which the host checks
    /// what [`Host::settings`] returns against; static. None by default.
    fn settings(&self) -> Vec<ParamSpec> {
        Vec::new()
    }
    /// Runs one validated call. `host` acts as the caller and is checked
    /// against the manifest.
    fn run<'a>(
        &'a self,
        host: &'a dyn Host,
        call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>>;

    /// Its terminal-pane actions (ADR 0187): listed apart from
    /// [`Module::actions`], opened with `OpenPane`, never run; static.
    /// None by default.
    fn panes(&self) -> Vec<ActionSpec> {
        Vec::new()
    }

    /// What pane action `call` (one of [`Module::panes`], validated)
    /// runs. The registry checks it against the manifest's `ui:pane` and
    /// `exec:` before anything starts.
    fn pane(&self, call: &ActionCall) -> Result<PaneCommand, ActionError> {
        Err(ActionError::invalid(format!(
            "no pane action {}",
            call.action
        )))
    }

    /// What it observes: events and timers (ADR 0185); static (the
    /// registry reads them once). None by default.
    fn subscriptions(&self) -> Subscriptions {
        Subscriptions::default()
    }

    /// Handles one event or timer tick (ADR 0185). Observe-only: it reacts
    /// through `host`, which acts as the user, is checked against the
    /// manifest, and reaches the event's node. It runs on the module's own
    /// event worker, one delivery at a time, and is dropped after
    /// [`crate::events::HANDLER_TIMEOUT`]. Nothing by default.
    fn handle<'a>(
        &'a self,
        host: &'a dyn Host,
        delivery: Delivery,
    ) -> BoxFuture<'a, Result<(), ActionError>> {
        let _ = (host, delivery);
        Box::pin(std::future::ready(Ok(())))
    }

    /// Labels to add to the user's spawn of a root agent (ADR 0144). The
    /// host calls it only for a module with `stamp:` capabilities, and
    /// keeps only the keys they name that the spawn has no value for.
    /// `storage` is the module's own, read-only (and only with
    /// `storage:own`). None by default.
    fn spawn_labels<'a>(
        &'a self,
        storage: &'a dyn Storage,
        spawn: &'a SpawnContext,
    ) -> BoxFuture<'a, HostResult<Labels>> {
        let _ = (storage, spawn);
        Box::pin(std::future::ready(Ok(Labels::new())))
    }
}

/// A module's storage as its spawn hook gets it: reads only, and only
/// with `storage:own`.
struct HookStorage<'a> {
    inner: &'a dyn Storage,
    allowed: bool,
}

impl HookStorage<'_> {
    fn refuse<'a, T: Send + 'a>(why: &str) -> BoxFuture<'a, HostResult<T>> {
        let e = ActionError::forbidden(why);
        Box::pin(std::future::ready(Err(e)))
    }

    fn read<'a, T: Send + 'a>(
        &self,
        f: impl FnOnce() -> BoxFuture<'a, HostResult<T>>,
    ) -> BoxFuture<'a, HostResult<T>> {
        if self.allowed {
            f()
        } else {
            Self::refuse("the module did not declare the capability `storage:own`")
        }
    }
}

impl Storage for HookStorage<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>> {
        self.read(|| self.inner.get(key))
    }
    fn put<'a>(&'a self, _key: &'a str, _value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        Self::refuse("a spawn hook only reads its storage")
    }
    fn delete<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        Self::refuse("a spawn hook only reads its storage")
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        self.read(|| self.inner.keys(prefix))
    }
}

/// What the daemon needs to build a module's host for one call.
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleInfo {
    /// Its storage's namespace.
    pub id: String,
    /// The label prefix it owns (its manifest's `labels:`), for spawns.
    pub owned_prefix: Option<String>,
    /// Its settings' schema ([`Module::settings`]).
    pub settings: Vec<ParamSpec>,
}

struct Entry {
    module: Arc<dyn Module>,
    manifest: Manifest,
    info: ModuleInfo,
    subs: Subscriptions,
}

/// The daemon's modules and their actions, checked once when built.
pub struct Registry {
    entries: Vec<Entry>,
    /// Every action, in the modules' order, with its entry's index.
    actions: Vec<(ActionSpec, usize)>,
    /// Every terminal-pane action (ADR 0187), likewise.
    panes: Vec<(ActionSpec, usize)>,
    /// The modules' faults, across builds (ADR 0196).
    faults: Arc<Faults>,
}

fn valid_id(id: &str) -> bool {
    crate::manifest::valid_name(id)
}

pub(crate) fn check_spec(spec: &ActionSpec) -> Result<(), String> {
    let mut keys = HashSet::new();
    for p in &spec.params {
        if p.key.is_empty() || !keys.insert(p.key.as_str()) {
            return Err(format!(
                "{}: empty or repeated param {:?}",
                spec.name, p.key
            ));
        }
        match p.kind() {
            ParamKind::Unspecified => {
                return Err(format!("{}: param {:?} has no kind", spec.name, p.key));
            }
            ParamKind::ParamChoice if p.choices.is_empty() => {
                return Err(format!("{}: choice {:?} has no choices", spec.name, p.key));
            }
            _ => {}
        }
    }
    if !spec.target_param.is_empty()
        && !spec
            .params
            .iter()
            .any(|p| p.key == spec.target_param && p.kind() == ParamKind::ParamAgent)
    {
        return Err(format!(
            "{}: target {:?} is not an agent param",
            spec.name, spec.target_param
        ));
    }
    Ok(())
}

/// Each stamped key (ADR 0144) is one module's, once, and inside no
/// module's owned label prefix.
fn check_stamps(entries: &[Entry]) -> Result<(), String> {
    let mut claimed: HashMap<&str, &str> = HashMap::new();
    for e in entries {
        for key in e.manifest.stamp_keys() {
            if let Some(other) = claimed.insert(key, &e.info.id) {
                return Err(format!(
                    "modules {other} and {} both stamp {key:?}",
                    e.info.id
                ));
            }
            if let Some(owner) = entries.iter().find(|o| {
                o.manifest
                    .owned_prefix()
                    .is_some_and(|p| key.starts_with(p))
            }) {
                return Err(format!(
                    "module {} stamps {key:?}, inside module {}'s label prefix",
                    e.info.id, owner.info.id
                ));
            }
        }
    }
    Ok(())
}

impl Registry {
    /// Checks every module (id, manifest, action names and schemas);
    /// `Err` names the first problem.
    pub fn new(modules: Vec<Arc<dyn Module>>) -> Result<Registry, String> {
        let mut entries = Vec::new();
        let mut actions = Vec::new();
        let mut panes = Vec::new();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for module in modules {
            let id = module.id().to_owned();
            if !valid_id(&id) || !ids.insert(id.clone()) {
                return Err(format!("bad or repeated module id {id:?}"));
            }
            let manifest = module.manifest().map_err(|e| format!("module {id}: {e}"))?;
            // `ui:pane` is checked when a pane opens (the loader already
            // refused a package without it), so a stale package keeps its
            // `run` actions.
            let module_panes = module.panes();
            let all = module
                .actions()
                .into_iter()
                .map(|spec| (spec, false))
                .chain(module_panes.into_iter().map(|spec| (spec, true)));
            for (spec, pane) in all {
                let short = spec
                    .name
                    .strip_prefix(&id)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .unwrap_or("");
                if short.is_empty() || !names.insert(spec.name.clone()) {
                    return Err(format!(
                        "module {id}: bad or repeated action name {:?}",
                        spec.name
                    ));
                }
                check_spec(&spec)?;
                let to = if pane { &mut panes } else { &mut actions };
                to.push((spec, entries.len()));
            }
            let info = ModuleInfo {
                id,
                owned_prefix: manifest.owned_prefix().map(str::to_owned),
                settings: module.settings(),
            };
            let subs = module.subscriptions();
            entries.push(Entry {
                module,
                manifest,
                info,
                subs,
            });
        }
        check_stamps(&entries)?;
        Ok(Registry {
            entries,
            actions,
            panes,
            faults: Arc::default(),
        })
    }

    /// Counts faults in `faults` (the daemon's, kept across builds)
    /// instead of in a tracker of this build's own.
    pub fn with_faults(mut self, faults: Arc<Faults>) -> Registry {
        self.faults = faults;
        self
    }

    /// The modules' faults (ADR 0196).
    pub fn faults(&self) -> &Arc<Faults> {
        &self.faults
    }

    /// The terminal-pane actions `caller` may open (ADR 0187): the
    /// user's only, whatever their `callers` say.
    pub fn list_panes(&self, caller: Caller) -> Vec<ActionSpec> {
        if caller != Caller::User {
            return Vec::new();
        }
        self.panes.iter().map(|(spec, _)| spec.clone()).collect()
    }

    /// Whether some module subscribes to an event or has a timer.
    pub fn subscribes(&self) -> bool {
        self.entries.iter().any(|e| !e.subs.is_empty())
    }

    /// Starts event delivery to the modules that subscribe (ADR 0185);
    /// `None`, starting no task, when none does. Must run inside a tokio
    /// runtime. Dropping the dispatcher stops it.
    pub fn dispatcher(&self, hosts: Arc<dyn MakeHost>) -> Option<Dispatcher> {
        if !self.subscribes() {
            return None;
        }
        let modules = self
            .entries
            .iter()
            .map(|e| crate::events::dispatch::Subscribed {
                module: Arc::clone(&e.module),
                manifest: e.manifest.clone(),
                info: e.info.clone(),
                subs: e.subs.clone(),
            })
            .collect();
        Dispatcher::start(modules, hosts)
    }

    /// The actions `caller` may call.
    pub fn list(&self, caller: Caller) -> Vec<ActionSpec> {
        self.actions
            .iter()
            .filter(|(spec, _)| {
                caller == Caller::User || spec.callers() == ActionCallers::UserAndAgents
            })
            .map(|(spec, _)| spec.clone())
            .collect()
    }

    /// Whether a spawn with `labels` would call a spawn hook: some module
    /// may stamp a key the spawn has no value for. A cheap check before
    /// the host reads the cwd's real path and git facts.
    pub fn stamps(&self, labels: &Labels) -> bool {
        self.entries
            .iter()
            .any(|e| e.manifest.stamp_keys().any(|k| !labels.contains_key(k)))
    }

    /// The labels the modules' spawn hooks add to `spawn` (ADR 0144),
    /// in the modules' order: only keys of their `stamp:` capabilities,
    /// never one the spawn (or an earlier module) already gives. A
    /// module without `stamp:` is not called. `storage_for` gives a
    /// module's storage; a hook's error is handed to `on_error` with the
    /// module's id, and that module adds nothing.
    pub async fn spawn_labels<S: Storage>(
        &self,
        spawn: &SpawnContext,
        storage_for: impl Fn(&ModuleInfo) -> S,
        mut on_error: impl FnMut(&str, ActionError),
    ) -> Labels {
        let mut out = Labels::new();
        for e in &self.entries {
            let wanted = |k: &str| !spawn.labels.contains_key(k) && !out.contains_key(k);
            if !e.manifest.stamp_keys().any(wanted) {
                continue;
            }
            let storage = storage_for(&e.info);
            let hook_storage = HookStorage {
                inner: &storage,
                allowed: e.manifest.allows_storage(),
            };
            match e.module.spawn_labels(&hook_storage, spawn).await {
                Ok(labels) => {
                    let keep: Vec<_> = labels
                        .into_iter()
                        .filter(|(k, v)| !v.is_empty() && e.manifest.allows_stamp(k) && wanted(k))
                        .collect();
                    out.extend(keep);
                }
                Err(err) => on_error(&e.info.id, err),
            }
        }
        out
    }

    /// Runs `req` on the host `make_host` builds for the action's module
    /// (acting as the caller): validated first, then held to the manifest
    /// and to `cancel`.
    pub async fn run<'h, H: Host + 'h>(
        &self,
        req: RunAction,
        cancel: CancelFlag,
        make_host: impl FnOnce(&ModuleInfo) -> H,
    ) -> Result<ActionOutcome, ActionError> {
        let Some((spec, at)) = self.actions.iter().find(|(s, _)| s.name == req.name) else {
            // Auto-disabled, and left out of this build: say why.
            let module = req.name.split('.').next().unwrap_or_default();
            if let Some(why) = self.faults.disabled(module) {
                return Err(ActionError::failed(why));
            }
            return Err(ActionError::invalid(format!("no action {:?}", req.name)));
        };
        let entry = &self.entries[*at];
        // Auto-disabled while this build still has it (ADR 0196).
        if let Some(why) = self.faults.disabled(&entry.info.id) {
            return Err(ActionError::failed(why));
        }
        let raw = make_host(&entry.info);
        let host = Checked::new(&raw, &entry.manifest, cancel);
        let params = validate(spec, &host, entry.info.owned_prefix.as_deref(), req.params).await?;
        let action = spec.name[entry.info.id.len() + 1..].to_owned();
        let call = ActionCall {
            action,
            params,
            cwd: req.cwd,
        };
        let result = entry.module.run(&host, call).await;
        if let Err(ActionError::Fault(error)) = &result {
            self.faults.record(&entry.info.id, error);
        }
        result
    }

    /// What pane action `req` runs (ADR 0187), for the user only: its
    /// params validated as [`Registry::run`]'s, then its argv held to the
    /// manifest's `ui:pane` and `exec:` capabilities. Nothing is started.
    pub async fn open_pane<'h, H: Host + 'h>(
        &self,
        req: RunAction,
        cancel: CancelFlag,
        make_host: impl FnOnce(&ModuleInfo) -> H,
    ) -> Result<PaneCommand, ActionError> {
        let Some((spec, at)) = self.panes.iter().find(|(s, _)| s.name == req.name) else {
            return Err(ActionError::invalid(format!(
                "no pane action {:?}",
                req.name
            )));
        };
        let entry = &self.entries[*at];
        let raw = make_host(&entry.info);
        if raw.caller() != Caller::User {
            return Err(ActionError::forbidden("only the user opens terminal panes"));
        }
        let host = Checked::new(&raw, &entry.manifest, cancel);
        let params = validate(spec, &host, entry.info.owned_prefix.as_deref(), req.params).await?;
        let call = ActionCall {
            action: spec.name[entry.info.id.len() + 1..].to_owned(),
            params,
            cwd: req.cwd,
        };
        let pane = entry.module.pane(&call)?;
        let program = pane.argv.first().map(String::as_str).unwrap_or_default();
        if !entry.manifest.allows_pane() {
            return Err(ActionError::forbidden(format!(
                "{}: module {} lacks the capability ui:pane",
                spec.name, entry.info.id
            )));
        }
        if program.is_empty() || !entry.manifest.allows_exec(program) {
            return Err(ActionError::forbidden(format!(
                "{}: module {} lacks the capability exec:{program}",
                spec.name, entry.info.id
            )));
        }
        Ok(pane)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeHost, agent};
    use crate::host::{Caller, ExecRequest};
    use crate::manifest::Capability;
    use fleet_proto::param_value::Value;
    use fleet_proto::{ActionDone, ParamValue};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Echoes what it got; `exec` tries to run `sh` (not in its manifest).
    struct Echo {
        id: &'static str,
        caps: &'static [&'static str],
        names: Vec<&'static str>,
        seen: Mutex<Vec<String>>,
    }

    fn echo() -> Echo {
        Echo {
            id: "echo",
            caps: &["exec:git", "labels:echo."],
            names: vec!["echo.say", "echo.exec", "echo.mine"],
            seen: Mutex::new(Vec::new()),
        }
    }

    impl Module for Echo {
        fn id(&self) -> &str {
            self.id
        }
        fn manifest(&self) -> Result<Manifest, String> {
            Manifest::parse(self.caps)
        }
        fn actions(&self) -> Vec<ActionSpec> {
            self.names
                .iter()
                .map(|n| ActionSpec {
                    name: n.to_string(),
                    callers: if n.ends_with("mine") {
                        ActionCallers::User
                    } else {
                        ActionCallers::UserAndAgents
                    } as i32,
                    params: vec![
                        ParamSpec {
                            key: "text".into(),
                            kind: ParamKind::ParamString as i32,
                            ..Default::default()
                        },
                        ParamSpec {
                            key: "agent".into(),
                            kind: ParamKind::ParamAgent as i32,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                })
                .collect()
        }
        fn run<'a>(
            &'a self,
            host: &'a dyn Host,
            call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            Box::pin(async move {
                self.seen.lock().unwrap().push(format!(
                    "{} {:?} {:?} {}",
                    call.action,
                    call.params.string("text"),
                    call.params.agent("agent"),
                    call.cwd
                ));
                if call.action == "exec" {
                    host.exec(ExecRequest {
                        argv: vec!["sh".into()],
                        ..Default::default()
                    })
                    .await?;
                }
                if call.action == "say" && call.params.string("text") == Some("git") {
                    host.exec(ExecRequest {
                        argv: vec!["git".into()],
                        ..Default::default()
                    })
                    .await?;
                }
                Ok(Outcome::Done(ActionDone {
                    message: "ok".into(),
                }))
            })
        }
    }

    fn run_req(name: &str, params: Vec<(&str, Value)>) -> RunAction {
        RunAction {
            name: name.into(),
            params: params
                .into_iter()
                .map(|(k, v)| (k.to_string(), ParamValue { value: Some(v) }))
                .collect::<HashMap<_, _>>(),
            cwd: "/here".into(),
        }
    }

    #[test]
    fn agents_list_only_actions_open_to_them() {
        let r = Registry::new(vec![Arc::new(echo())]).unwrap();
        let names = |c| -> Vec<String> { r.list(c).into_iter().map(|a| a.name).collect() };
        assert_eq!(names(Caller::User), ["echo.say", "echo.exec", "echo.mine"]);
        assert_eq!(names(Caller::Agent(4)), ["echo.say", "echo.exec"]);
    }

    #[test]
    fn a_bad_module_is_refused_at_build() {
        let bad = |w: Echo| Registry::new(vec![Arc::new(w)]).is_err();
        let mut w = echo();
        w.names = vec!["other.say"];
        assert!(bad(w), "an action outside the module's namespace");
        let mut w = echo();
        w.names = vec!["echo.say", "echo.say"];
        assert!(bad(w), "duplicate actions");
        let mut w = echo();
        w.names = vec!["echo."];
        assert!(bad(w), "an empty action name");
        let mut w = echo();
        w.caps = &["exec:"];
        assert!(bad(w), "a bad manifest");
        let mut w = echo();
        w.id = "Bad Id";
        w.names = vec!["Bad Id.x"];
        assert!(bad(w), "a bad id");
        assert!(
            Registry::new(vec![Arc::new(echo()), Arc::new(echo())]).is_err(),
            "duplicate modules"
        );
        assert!(
            Registry::new(Vec::new())
                .unwrap()
                .list(Caller::User)
                .is_empty()
        );
    }

    #[test]
    fn a_bad_param_spec_is_refused_at_build() {
        struct BadParams(Vec<ParamSpec>, &'static str);
        impl Module for BadParams {
            fn id(&self) -> &str {
                "bad"
            }
            fn manifest(&self) -> Result<Manifest, String> {
                Ok(Manifest::default())
            }
            fn actions(&self) -> Vec<ActionSpec> {
                vec![ActionSpec {
                    name: "bad.x".into(),
                    params: self.0.clone(),
                    target_param: self.1.into(),
                    ..Default::default()
                }]
            }
            fn run<'a>(
                &'a self,
                _: &'a dyn Host,
                _: ActionCall,
            ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
                unreachable!()
            }
        }
        let p = |key: &str, kind: ParamKind| ParamSpec {
            key: key.into(),
            kind: kind as i32,
            ..Default::default()
        };
        let bad = |ps: Vec<ParamSpec>| Registry::new(vec![Arc::new(BadParams(ps, ""))]).is_err();
        let bad_target =
            |ps: Vec<ParamSpec>, t| Registry::new(vec![Arc::new(BadParams(ps, t))]).is_err();
        assert!(
            bad_target(vec![p("a", ParamKind::ParamBool)], "a"),
            "a target is an agent param"
        );
        assert!(bad_target(vec![], "a"), "a target names a param");
        assert!(!bad_target(vec![p("a", ParamKind::ParamAgent)], "a"));
        assert!(bad(vec![p("a", ParamKind::Unspecified)]));
        assert!(bad(vec![
            p("a", ParamKind::ParamBool),
            p("a", ParamKind::ParamInt)
        ]));
        assert!(bad(vec![p("", ParamKind::ParamBool)]));
        assert!(
            bad(vec![p("c", ParamKind::ParamChoice)]),
            "a choice without choices"
        );
        assert!(!bad(vec![p("a", ParamKind::ParamBool)]));
    }

    #[tokio::test]
    async fn run_validates_then_calls_the_module_with_a_checked_host() {
        let w = Arc::new(echo());
        let r = Registry::new(vec![w.clone()]).unwrap();
        let fake = FakeHost::new(Caller::User).with_agents(vec![agent(7, "kid")]);
        let mut info = None;
        let out = r
            .run(
                run_req(
                    "echo.say",
                    vec![
                        ("text", Value::String("hi".into())),
                        ("agent", Value::String("kid".into())),
                    ],
                ),
                CancelFlag::default(),
                |wi| {
                    info = Some(wi.clone());
                    &fake
                },
            )
            .await
            .unwrap();
        assert_eq!(
            out,
            Outcome::Done(ActionDone {
                message: "ok".into()
            })
        );
        assert_eq!(
            info,
            Some(ModuleInfo {
                id: "echo".into(),
                owned_prefix: Some("echo.".into()),
                settings: Vec::new(),
            })
        );
        assert_eq!(
            w.seen.lock().unwrap().as_slice(),
            ["say Some(\"hi\") Some(7) /here"]
        );

        // The manifest holds: `sh` is not `exec:git`.
        let e = r
            .run(run_req("echo.exec", vec![]), CancelFlag::default(), |_| {
                &fake
            })
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        assert!(!fake.calls().iter().any(|c| c.starts_with("exec")));
    }

    #[tokio::test]
    async fn run_refuses_unknown_actions_and_bad_calls_before_the_module() {
        let w = Arc::new(echo());
        let r = Registry::new(vec![w.clone()]).unwrap();
        let user = FakeHost::new(Caller::User);
        let e = r
            .run(run_req("echo.nope", vec![]), CancelFlag::default(), |_| {
                &user
            })
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Invalid(_)), "{e}");
        let e = r
            .run(
                run_req("echo.say", vec![("text", Value::Bool(true))]),
                CancelFlag::default(),
                |_| &user,
            )
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Invalid(_)), "{e}");
        let agent_host = FakeHost::new(Caller::Agent(3));
        let e = r
            .run(run_req("echo.mine", vec![]), CancelFlag::default(), |_| {
                &agent_host
            })
            .await
            .unwrap_err();
        assert!(matches!(e, ActionError::Forbidden(_)), "{e}");
        assert!(w.seen.lock().unwrap().is_empty(), "the module never ran");
    }

    #[tokio::test]
    async fn a_cancelled_call_fails_at_its_next_host_call() {
        let r = Registry::new(vec![Arc::new(echo())]).unwrap();
        let fake = FakeHost::new(Caller::User);
        let cancel = CancelFlag::default();
        cancel.cancel();
        let e = r
            .run(
                run_req("echo.say", vec![("text", Value::String("git".into()))]),
                cancel,
                |_| &fake,
            )
            .await
            .unwrap_err();
        assert_eq!(e, ActionError::Cancelled);
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn a_modules_host_is_built_with_its_settings_schema() {
        let r = Registry::new(vec![Arc::new(echo()), Arc::new(Configured)]).unwrap();
        let fake = FakeHost::new(Caller::User);
        let mut got = Vec::new();
        for name in ["echo.say", "configured.go"] {
            let _ = r
                .run(run_req(name, vec![]), CancelFlag::default(), |m| {
                    got.push(m.settings.iter().map(|s| s.key.clone()).collect::<Vec<_>>());
                    &fake
                })
                .await;
        }
        assert_eq!(got, [vec![], vec!["limit".to_string()]]);
    }

    /// A module with one setting.
    struct Configured;

    impl Module for Configured {
        fn id(&self) -> &str {
            "configured"
        }
        fn manifest(&self) -> Result<Manifest, String> {
            Ok(Manifest::default())
        }
        fn actions(&self) -> Vec<ActionSpec> {
            vec![ActionSpec {
                name: "configured.go".into(),
                ..Default::default()
            }]
        }
        fn settings(&self) -> Vec<ParamSpec> {
            vec![ParamSpec {
                key: "limit".into(),
                kind: ParamKind::ParamInt as i32,
                ..Default::default()
            }]
        }
        fn run<'a>(
            &'a self,
            _host: &'a dyn Host,
            _call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            Box::pin(async { Err(ActionError::invalid("nothing")) })
        }
    }

    /// A spawn hook for tests: answers `labels`, after trying `storage`.
    struct Stamper {
        id: &'static str,
        manifest: Manifest,
        labels: &'static [(&'static str, &'static str)],
        fail: bool,
        /// The cwd and labels of each call.
        called: Mutex<Vec<(String, Labels)>>,
        storage: Mutex<Vec<String>>,
    }

    fn stamper(id: &'static str, caps: &'static [&'static str]) -> Stamper {
        stamper_of(id, Manifest::parse(caps).unwrap())
    }

    fn stamper_of(id: &'static str, manifest: Manifest) -> Stamper {
        Stamper {
            id,
            manifest,
            labels: &[("project", "p")],
            fail: false,
            called: Mutex::new(Vec::new()),
            storage: Mutex::new(Vec::new()),
        }
    }

    impl Module for Stamper {
        fn id(&self) -> &str {
            self.id
        }
        fn manifest(&self) -> Result<Manifest, String> {
            Ok(self.manifest.clone())
        }
        fn actions(&self) -> Vec<ActionSpec> {
            Vec::new()
        }
        fn run<'a>(
            &'a self,
            _host: &'a dyn Host,
            _call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            Box::pin(async { Err(ActionError::invalid("no actions")) })
        }
        fn spawn_labels<'a>(
            &'a self,
            storage: &'a dyn Storage,
            spawn: &'a SpawnContext,
        ) -> BoxFuture<'a, HostResult<Labels>> {
            Box::pin(async move {
                self.called
                    .lock()
                    .unwrap()
                    .push((spawn.cwd().to_owned(), spawn.labels.clone()));
                let got = storage.get("k").await;
                let put = storage.put("k", b"x".to_vec()).await;
                self.storage.lock().unwrap().push(format!(
                    "get {:?} put {:?}",
                    got.is_ok(),
                    put.is_ok()
                ));
                if self.fail {
                    return Err(ActionError::failed("broken"));
                }
                Ok(self
                    .labels
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect())
            })
        }
    }

    fn labels_of(kv: &[(&str, &str)]) -> Labels {
        kv.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn spawn_ctx(labels: &[(&str, &str)]) -> SpawnContext {
        SpawnContext::known("/dev/p", "/dev/p", labels_of(labels))
    }

    async fn stamped(r: &Registry, ctx: &SpawnContext) -> (Labels, Vec<String>) {
        let store = crate::fake::FakeStorage::default();
        let mut errors = Vec::new();
        let labels = r
            .spawn_labels(ctx, |_| &store, |id, e| errors.push(format!("{id}: {e}")))
            .await;
        assert!(store.0.lock().unwrap().is_empty(), "a hook never writes");
        (labels, errors)
    }

    #[tokio::test]
    async fn a_spawn_hook_adds_only_its_stamp_keys() {
        let mut w = stamper("s", &["storage:own", "stamp:project"]);
        w.labels = &[("project", "p"), ("kind", "shell"), ("fleet.parent", "1")];
        let w = Arc::new(w);
        let r = Registry::new(vec![w.clone()]).unwrap();
        let ctx = spawn_ctx(&[("name", "a")]);
        assert!(r.stamps(&ctx.labels));
        let (labels, errors) = stamped(&r, &ctx).await;
        assert_eq!(labels, labels_of(&[("project", "p")]));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            *w.called.lock().unwrap(),
            [("/dev/p".to_string(), labels_of(&[("name", "a")]))]
        );
        assert_eq!(*w.storage.lock().unwrap(), ["get true put false"]);
    }

    #[tokio::test]
    async fn a_module_without_stamp_project_cannot_add_it() {
        // Declares storage and a label prefix, but no `stamp:project`.
        let w = Arc::new(stamper("s", &["storage:own", "labels:sneaky."]));
        let r = Registry::new(vec![w.clone(), Arc::new(echo())]).unwrap();
        let ctx = spawn_ctx(&[]);
        assert!(!r.stamps(&ctx.labels));
        let (labels, _) = stamped(&r, &ctx).await;
        assert!(labels.is_empty(), "{labels:?}");
        assert!(w.called.lock().unwrap().is_empty(), "not even called");
    }

    #[test]
    fn two_modules_cannot_stamp_one_key() {
        let a = Arc::new(stamper("a", &["stamp:project"]));
        let b = Arc::new(stamper("b", &["stamp:project"]));
        let e = Registry::new(vec![a, b]).err().unwrap();
        assert!(e.contains("both stamp \"project\""), "{e}");
        let twice = Manifest::unchecked(vec![
            Capability::Stamp("project".into()),
            Capability::Stamp("project".into()),
        ]);
        assert!(Registry::new(vec![Arc::new(stamper_of("a", twice))]).is_err());
    }

    #[test]
    fn a_stamp_key_cannot_be_inside_a_label_prefix() {
        // Only `project` parses; built by hand as a later allow-listed key
        // might be.
        let inside = Manifest::unchecked(vec![Capability::Stamp("git.repo".into())]);
        let own = Manifest::unchecked(vec![
            Capability::Labels("git.".into()),
            Capability::Stamp("git.repo".into()),
        ]);
        let git = Arc::new(stamper("git", &["labels:git."]));
        let e = Registry::new(vec![git, Arc::new(stamper_of("s", inside))])
            .err()
            .unwrap();
        assert!(e.contains("inside module git's label prefix"), "{e}");
        assert!(Registry::new(vec![Arc::new(stamper_of("s", own))]).is_err());
    }

    #[tokio::test]
    async fn a_given_label_is_never_overwritten_and_the_hook_is_skipped() {
        let w = Arc::new(stamper("s", &["storage:own", "stamp:project"]));
        let r = Registry::new(vec![w.clone()]).unwrap();
        let ctx = spawn_ctx(&[("project", "mine")]);
        assert!(!r.stamps(&ctx.labels));
        let (labels, _) = stamped(&r, &ctx).await;
        assert!(labels.is_empty());
        assert!(w.called.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_hook_without_storage_own_cannot_read_and_its_error_adds_nothing() {
        let w = Arc::new(stamper("s", &["stamp:project"]));
        let r = Registry::new(vec![w.clone()]).unwrap();
        let (labels, errors) = stamped(&r, &spawn_ctx(&[])).await;
        assert_eq!(labels.len(), 1);
        assert!(errors.is_empty());
        assert_eq!(*w.storage.lock().unwrap(), ["get false put false"]);
        let mut broken = stamper("s", &["storage:own", "stamp:project"]);
        broken.fail = true;
        let r = Registry::new(vec![Arc::new(broken)]).unwrap();
        let (labels, errors) = stamped(&r, &spawn_ctx(&[])).await;
        assert!(labels.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("s: "), "{errors:?}");
    }

    /// `crash.boom` faults; `crash.fail` fails plainly; `crash.ok` works.
    struct Crash {
        id: &'static str,
        runs: std::sync::atomic::AtomicUsize,
    }

    impl Module for Crash {
        fn id(&self) -> &str {
            self.id
        }
        fn manifest(&self) -> Result<Manifest, String> {
            Ok(Manifest::default())
        }
        fn actions(&self) -> Vec<ActionSpec> {
            ["boom", "fail", "ok"]
                .iter()
                .map(|a| ActionSpec {
                    name: format!("{}.{a}", self.id),
                    ..Default::default()
                })
                .collect()
        }
        fn run<'a>(
            &'a self,
            _host: &'a dyn Host,
            call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let r = match call.action.as_str() {
                "boom" => Err(ActionError::fault(format!(
                    "{}.boom faulted: trap",
                    self.id
                ))),
                "fail" => Err(ActionError::failed("it broke")),
                _ => Ok(Outcome::Done(ActionDone {
                    message: "ok".into(),
                })),
            };
            Box::pin(std::future::ready(r))
        }
    }

    fn crash(id: &'static str) -> Arc<Crash> {
        Arc::new(Crash {
            id,
            runs: Default::default(),
        })
    }

    async fn run_as_user(r: &Registry, name: &str) -> Result<ActionOutcome, ActionError> {
        let fake = FakeHost::new(Caller::User);
        r.run(run_req(name, vec![]), CancelFlag::default(), |_| &fake)
            .await
    }

    #[tokio::test]
    async fn five_faults_in_a_window_disable_a_module_and_the_next_call_says_why() {
        let clock = faults::tests::TestClock::new();
        let faults = Arc::new(Faults::new(clock.clone()));
        let m = crash("pods");
        let r = Registry::new(vec![m.clone()])
            .unwrap()
            .with_faults(Arc::clone(&faults));
        // A plain failure is not a fault.
        for _ in 0..5 {
            assert!(matches!(
                run_as_user(&r, "pods.fail").await,
                Err(ActionError::Failed(_))
            ));
        }
        assert_eq!(faults.count("pods"), 0);
        for _ in 0..5 {
            let e = run_as_user(&r, "pods.boom").await.unwrap_err();
            assert!(matches!(e, ActionError::Fault(_)), "{e}");
            clock.advance(Duration::from_secs(30));
        }
        let runs = m.runs.load(std::sync::atomic::Ordering::SeqCst);
        let e = run_as_user(&r, "pods.ok").await.unwrap_err();
        let text = e.to_string();
        assert!(
            text.contains("module pods was disabled after 5 faults or timeouts"),
            "{text}"
        );
        assert!(
            text.contains("pods.boom faulted: trap"),
            "names the last: {text}"
        );
        assert_eq!(
            m.runs.load(std::sync::atomic::Ordering::SeqCst),
            runs,
            "the sixth call never reached the module"
        );
        // A build without it (the daemon turned it off) still says why.
        let without = Registry::new(Vec::new())
            .unwrap()
            .with_faults(Arc::clone(&faults));
        let e = run_as_user(&without, "pods.ok").await.unwrap_err();
        assert!(e.to_string().contains("was disabled after"), "{e}");
        // Enabled again: it runs.
        faults.clear("pods");
        assert!(run_as_user(&r, "pods.ok").await.is_ok());
        let e = run_as_user(&without, "pods.ok").await.unwrap_err();
        assert!(e.to_string().contains("no action"), "{e}");
    }

    #[tokio::test]
    async fn faults_spread_past_the_window_do_not_disable_a_module() {
        let clock = faults::tests::TestClock::new();
        let faults = Arc::new(Faults::new(clock.clone()));
        let r = Registry::new(vec![crash("pods")])
            .unwrap()
            .with_faults(Arc::clone(&faults));
        for _ in 0..20 {
            let _ = run_as_user(&r, "pods.boom").await;
            clock.advance(FAULT_WINDOW / 4);
        }
        assert!(faults.count("pods") < MAX_FAULTS);
        assert!(run_as_user(&r, "pods.ok").await.is_ok());
    }

    #[tokio::test]
    async fn a_built_in_that_faults_keeps_running() {
        let faults = Arc::new(Faults::new(faults::tests::TestClock::new()));
        let r = Registry::new(vec![crash("projects")])
            .unwrap()
            .with_faults(Arc::clone(&faults));
        for _ in 0..6 {
            let _ = run_as_user(&r, "projects.boom").await;
        }
        assert_eq!(faults.count("projects"), 6, "counted");
        assert!(run_as_user(&r, "projects.ok").await.is_ok());
    }
}
