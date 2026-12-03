//! `module.toml`, schema 1 (modules spec §3, ADR 0181): the raw TOML
//! shapes and their validated form, [`Package`].

use std::collections::HashSet;
use std::time::Duration;

use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionCallers, ActionSpec, ParamKind, ParamSpec, ParamValue, StringList, StringMap,
};
use serde::Deserialize;

use super::caps;
use super::{API, SCHEMA};
use crate::host::Labels;
use crate::manifest::{Manifest, plain_absolute, valid_name};
use crate::registry::check_spec;

/// A validated `module.toml`.
#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    /// `[a-z0-9-]+`: the prefix of its actions' names.
    pub name: String,
    pub version: String,
    pub description: String,
    pub core: Core,
    /// `[ui]`, kept as written: the UI part is M5.2's.
    pub ui: Option<toml::Table>,
    /// Role files, relative to the package folder.
    pub roles: Vec<String>,
}

impl Package {
    /// Its actions' specs, in the file's order.
    pub fn specs(&self) -> Vec<ActionSpec> {
        self.core.actions.iter().map(|a| a.spec.clone()).collect()
    }
}

/// The core part (`[core]`); empty when the file has none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Core {
    pub code: Code,
    /// Its declared capabilities, checked.
    pub manifest: Manifest,
    pub actions: Vec<PackageAction>,
    pub timers: Vec<Timer>,
    pub events: Vec<EventSub>,
    /// `[core.settings]`, in the file's order, as params keyed by name.
    pub settings: Vec<ParamSpec>,
}

/// What runs the core part's code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Code {
    /// Manifest only: `run` and `pane` actions, no handlers.
    #[default]
    None,
    /// A WASM component, relative to the package folder.
    Wasm(String),
    /// A subprocess's argv; `argv[0]` with a `/` is relative to the
    /// package folder, else looked up on `PATH`.
    Command(Vec<String>),
    /// Native Rust in fleetd: a built-in module's (ADR 0180 §6). Only
    /// [`parse_builtin`] gives it; no `module.toml` can.
    Native,
}

/// One `[[core.actions]]`.
#[derive(Clone, Debug, PartialEq)]
pub struct PackageAction {
    pub spec: ActionSpec,
    /// `None`: the core part's code runs it.
    pub run: Option<ActionRun>,
}

/// A manifest-only action: an argv whose elements may hold `{param}`
/// placeholders (each value stays inside its one element; no shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionRun {
    /// `run = [...]`: run it and wait (needs `exec:<argv[0]>`).
    Run(Vec<String>),
    /// `pane = [...]`: open a terminal pane running it (needs `ui:pane`
    /// and `exec:<argv[0]>`).
    Pane(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timer {
    pub name: String,
    pub schedule: Schedule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// `every = "15s"`: at least a second.
    Every(Duration),
    /// `cron = "0 9 * * 1-5"`: five numeric fields, checked.
    Cron(String),
}

/// The events a core part may observe (modules spec §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    AgentSpawned,
    AgentState,
    AgentExited,
    AgentLabels,
    AgentReported,
    AgentMessage,
    SpawnPending,
    ModuleSettings,
}

impl EventKind {
    pub const ALL: [EventKind; 8] = [
        EventKind::AgentSpawned,
        EventKind::AgentState,
        EventKind::AgentExited,
        EventKind::AgentLabels,
        EventKind::AgentReported,
        EventKind::AgentMessage,
        EventKind::SpawnPending,
        EventKind::ModuleSettings,
    ];

    pub fn name(self) -> &'static str {
        match self {
            EventKind::AgentSpawned => "agent.spawned",
            EventKind::AgentState => "agent.state",
            EventKind::AgentExited => "agent.exited",
            EventKind::AgentLabels => "agent.labels",
            EventKind::AgentReported => "agent.reported",
            EventKind::AgentMessage => "agent.message",
            EventKind::SpawnPending => "spawn.pending",
            EventKind::ModuleSettings => "module.settings",
        }
    }

    pub fn parse(s: &str) -> Option<EventKind> {
        EventKind::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// One `[[core.events]]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventSub {
    pub on: EventKind,
    /// Labels an agent must have (all of them); empty: every agent.
    pub selector: Labels,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    #[allow(dead_code)] // checked before deserializing
    schema: toml::Value,
    name: String,
    version: String,
    #[allow(dead_code)] // checked before deserializing
    api: toml::Value,
    #[serde(default)]
    description: String,
    core: Option<RawCore>,
    ui: Option<toml::Table>,
    #[serde(default)]
    roles: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCore {
    wasm: Option<String>,
    command: Option<Vec<String>>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    actions: Vec<RawAction>,
    #[serde(default)]
    timers: Vec<RawTimer>,
    #[serde(default)]
    events: Vec<RawEvent>,
    #[serde(default)]
    settings: toml::Table,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    callers: Option<Vec<String>>,
    #[serde(default)]
    destructive: bool,
    #[serde(default)]
    target: String,
    run: Option<Vec<String>>,
    pane: Option<Vec<String>>,
    #[serde(default)]
    params: Vec<RawParam>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawParam {
    /// Given for action params; a setting's key is its table key.
    key: Option<String>,
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    required: bool,
    default: Option<toml::Value>,
    #[serde(default)]
    choices: Vec<String>,
    #[serde(default)]
    help: String,
    #[serde(default)]
    placeholder: String,
    #[serde(default)]
    user_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTimer {
    name: String,
    every: Option<String>,
    cron: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEvent {
    on: String,
    #[serde(default)]
    selector: String,
}

/// Parses and validates `text` (see [`super::parse`]).
pub fn parse(text: &str, nodes: &[&str]) -> Result<Package, String> {
    parse_as(text, nodes, false)
}

/// A built-in module's manifest (ADR 0180 §6): the same schema and checks
/// as [`parse`], but its core part's code is [`Code::Native`] (so it takes
/// no `wasm` or `command`), and its version is this build's.
pub fn parse_builtin(text: &str) -> Result<Package, String> {
    let mut package = parse_as(text, &[super::LOCAL_NODE], true)?;
    package.version = env!("CARGO_PKG_VERSION").into();
    Ok(package)
}

fn parse_as(text: &str, nodes: &[&str], builtin: bool) -> Result<Package, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    check_header(&table)?;
    let raw: RawPackage = table.try_into().map_err(|e| e.to_string())?;
    if !valid_name(&raw.name) {
        return Err(format!(
            "name {:?} must be 1-64 of a-z, 0-9 and -",
            raw.name
        ));
    }
    if raw.version.trim().is_empty() {
        return Err("version is empty".into());
    }
    for role in &raw.roles {
        check_inside("roles", role)?;
    }
    let core = match raw.core {
        Some(c) => core(&raw.name, c, nodes, builtin)?,
        None => Core::default(),
    };
    Ok(Package {
        name: raw.name,
        version: raw.version,
        description: raw.description,
        core,
        ui: raw.ui,
        roles: raw.roles,
    })
}

/// `schema` and `api` first, so a newer file is refused for its version,
/// not for fields schema 1 does not know.
fn check_header(table: &toml::Table) -> Result<(), String> {
    match table.get("schema") {
        None => return Err(format!("schema is missing (supported: {SCHEMA})")),
        Some(toml::Value::Integer(n)) if *n == SCHEMA => {}
        Some(toml::Value::Integer(n)) => {
            return Err(format!("schema {n} is not supported (supported: {SCHEMA})"));
        }
        Some(v) => {
            return Err(format!(
                "schema must be an integer, not {v} (supported: {SCHEMA})"
            ));
        }
    }
    match table.get("api") {
        None => Err(format!("api is missing (supported: {API})")),
        Some(toml::Value::String(a)) if a == API => Ok(()),
        Some(v) => Err(format!("api {v} is not supported (supported: {API})")),
    }
}

/// `path` names a file inside the package folder: relative, no backslash,
/// and no empty, `.` or `..` component (a leading `./` is fine). Text
/// only: symlinks are install's to check (ADR 0181 §5).
fn check_inside(what: &str, path: &str) -> Result<(), String> {
    let rest = path.strip_prefix("./").unwrap_or(path);
    let inside = !path.contains('\\')
        && rest
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..");
    if inside {
        Ok(())
    } else {
        Err(format!(
            "{what}: {path:?} must be a relative path inside the package"
        ))
    }
}

fn core(module: &str, raw: RawCore, nodes: &[&str], builtin: bool) -> Result<Core, String> {
    let code = match (raw.wasm, raw.command) {
        (None, None) if builtin => Code::Native,
        _ if builtin => return Err("a built-in's code is native: no wasm or command".into()),
        (Some(_), Some(_)) => return Err("[core] takes wasm or command, not both".into()),
        (Some(w), None) => {
            check_inside("wasm", &w)?;
            Code::Wasm(w)
        }
        (None, Some(argv)) => {
            let Some(program) = argv.first() else {
                return Err("command is empty".into());
            };
            if program.contains('/') {
                check_inside("command", program)?;
            } else if matches!(program.as_str(), "" | "." | "..") {
                return Err(format!("command: {program:?} is not a program"));
            }
            Code::Command(argv)
        }
        (None, None) => Code::None,
    };
    let capabilities: Vec<&str> = raw.capabilities.iter().map(String::as_str).collect();
    let manifest = Manifest::parse(&capabilities)?;
    // A bare program comes from `PATH`, outside the hashed package, so the
    // approval names it as a capability (ADR 0184).
    if let Code::Command(argv) = &code
        && !argv[0].contains('/')
        && !manifest.allows_exec(&argv[0])
    {
        return Err(format!(
            "command: {:?} is looked up on PATH, so it needs the capability exec:{}",
            argv[0], argv[0]
        ));
    }

    let mut actions = Vec::new();
    let mut names = HashSet::new();
    for a in raw.actions {
        let action = action(module, a, &code, &manifest, nodes)?;
        if !names.insert(action.spec.name.clone()) {
            return Err(format!("action {:?} is repeated", action.spec.name));
        }
        actions.push(action);
    }

    let needs_code = |what: &str| {
        Err(format!(
            "{what} needs code: [core] has no wasm or command to handle it"
        ))
    };
    let mut timers = Vec::new();
    let mut timer_names = HashSet::new();
    for t in raw.timers {
        if code == Code::None {
            return needs_code(&format!("timer {:?}", t.name));
        }
        if !valid_name(&t.name) {
            return Err(format!("timer name {:?} must be a-z, 0-9 and -", t.name));
        }
        if !timer_names.insert(t.name.clone()) {
            return Err(format!("timer {:?} is repeated", t.name));
        }
        timers.push(timer(t)?);
    }
    let mut events = Vec::new();
    for e in raw.events {
        if code == Code::None {
            return needs_code(&format!("event {:?}", e.on));
        }
        events.push(event(e)?);
    }
    let mut settings = Vec::new();
    for (key, value) in raw.settings {
        let what = format!("setting {key:?}");
        let raw: RawParam = value.try_into().map_err(|e| format!("{what}: {e}"))?;
        if raw.key.is_some() {
            return Err(format!("{what}: its key is its name; drop `key`"));
        }
        if !valid_name(&key) {
            return Err(format!("{what}: a setting's name is a-z, 0-9 and -"));
        }
        let p = param(key, raw, nodes).map_err(|e| format!("setting {e}"))?;
        if p.kind() == ParamKind::ParamAgent {
            return Err(format!("{what}: a setting cannot be an agent"));
        }
        settings.push(p);
    }
    Ok(Core {
        code,
        manifest,
        actions,
        timers,
        events,
        settings,
    })
}

fn action(
    module: &str,
    raw: RawAction,
    code: &Code,
    manifest: &Manifest,
    nodes: &[&str],
) -> Result<PackageAction, String> {
    let name = raw.name;
    let short = name
        .strip_prefix(module)
        .and_then(|rest| rest.strip_prefix('.'));
    if !short.is_some_and(valid_name) {
        return Err(format!(
            "action name {name:?} must be {module}.<name>, the name a-z, 0-9 and -"
        ));
    }
    let callers = match raw.callers.as_deref() {
        None => ActionCallers::User,
        Some([u]) if u == "user" => ActionCallers::User,
        Some([u, a]) | Some([a, u]) if u == "user" && a == "agents" => ActionCallers::UserAndAgents,
        Some(other) => {
            return Err(format!(
                "{name}: callers {other:?} must be [\"user\"] or [\"user\", \"agents\"]"
            ));
        }
    };
    let mut params = Vec::new();
    for p in raw.params {
        let Some(key) = p.key.clone() else {
            return Err(format!("{name}: a param has no key"));
        };
        params.push(param(key, p, nodes).map_err(|e| format!("{name}: param {e}"))?);
    }
    let spec = ActionSpec {
        name: name.clone(),
        title: raw.title,
        description: raw.description,
        params,
        callers: callers as i32,
        destructive: raw.destructive,
        target_param: raw.target,
    };
    check_spec(&spec)?;
    let run = match (raw.run, raw.pane) {
        (Some(_), Some(_)) => return Err(format!("{name}: takes run or pane, not both")),
        (Some(argv), None) => Some(ActionRun::Run(argv)),
        (None, Some(argv)) => Some(ActionRun::Pane(argv)),
        (None, None) if *code == Code::None => {
            return Err(format!(
                "{name}: has no run or pane, and [core] has no wasm or command to run it"
            ));
        }
        (None, None) => None,
    };
    if let Some(run) = &run {
        caps::check_run(&spec, run, manifest)?;
    }
    Ok(PackageAction { spec, run })
}

fn kind(name: &str) -> Option<ParamKind> {
    Some(match name {
        "string" => ParamKind::ParamString,
        "text" => ParamKind::ParamText,
        "bool" => ParamKind::ParamBool,
        "int" => ParamKind::ParamInt,
        "duration" => ParamKind::ParamDuration,
        "choice" => ParamKind::ParamChoice,
        "path" => ParamKind::ParamPath,
        "agent" => ParamKind::ParamAgent,
        "argv" => ParamKind::ParamArgv,
        "labels" => ParamKind::ParamLabels,
        "node" => ParamKind::ParamNode,
        _ => return None,
    })
}

/// A param from its TOML; errors start with the key (`"pod": …`).
fn param(key: String, raw: RawParam, nodes: &[&str]) -> Result<ParamSpec, String> {
    let k = kind(&raw.kind).ok_or_else(|| format!("{key:?}: unknown kind {:?}", raw.kind))?;
    if k == ParamKind::ParamChoice && raw.choices.is_empty() {
        return Err(format!("{key:?}: a choice needs choices"));
    }
    let default = match raw.default {
        // A default skips the call's scope check, so an agent param has none.
        Some(_) if k == ParamKind::ParamAgent => {
            return Err(format!("{key:?}: an agent param takes no default"));
        }
        Some(v) => Some(toml_value(
            &format!("{key:?}"),
            "the default",
            k,
            v,
            &raw.choices,
            nodes,
        )?),
        None => None,
    };
    Ok(ParamSpec {
        key,
        title: raw.title,
        kind: k as i32,
        required: raw.required,
        default,
        choices: raw.choices,
        help: raw.help,
        placeholder: raw.placeholder,
        user_only: raw.user_only,
    })
}

/// A TOML value (a param's default, a setting) as a [`ParamValue`],
/// checked as a call's value would be. `Err` starts with `at` and calls
/// the value `what` ("the default"). An `agent` has no TOML value.
pub(crate) fn toml_value(
    at: &str,
    what: &str,
    kind: ParamKind,
    v: toml::Value,
    choices: &[String],
    nodes: &[&str],
) -> Result<ParamValue, String> {
    use toml::Value as T;
    let wrong = || format!("{at}: {what} is not a {} value", kind_name(kind));
    let value = match (kind, v) {
        (ParamKind::ParamString | ParamKind::ParamText, T::String(s)) => Value::String(s),
        (ParamKind::ParamChoice, T::String(s)) => {
            if !choices.contains(&s) {
                return Err(format!("{at}: {what} {s:?} is not one of its choices"));
            }
            Value::String(s)
        }
        (ParamKind::ParamPath, T::String(s)) => {
            if !plain_absolute(&s) {
                return Err(format!(
                    "{at}: {what} {s:?} is not an absolute path without `..`"
                ));
            }
            Value::String(s)
        }
        (ParamKind::ParamNode, T::String(s)) => {
            if !nodes.contains(&s.as_str()) {
                return Err(format!("{at}: no node {s:?} (known: {})", nodes.join(", ")));
            }
            Value::String(s)
        }
        (ParamKind::ParamBool, T::Boolean(b)) => Value::Bool(b),
        (ParamKind::ParamInt, T::Integer(i)) => Value::Int(i),
        (ParamKind::ParamDuration, T::Integer(ms)) if ms >= 0 => Value::Int(ms),
        (ParamKind::ParamDuration, T::String(s)) => {
            let d = parse_duration(&s).ok_or_else(wrong)?;
            Value::Int(i64::try_from(d.as_millis()).map_err(|_| wrong())?)
        }
        (ParamKind::ParamArgv, T::Array(items)) => {
            let items = items
                .into_iter()
                .map(|i| match i {
                    T::String(s) => Ok(s),
                    _ => Err(wrong()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if items.is_empty() {
                return Err(format!("{at}: {what} command line is empty"));
            }
            Value::List(StringList { items })
        }
        (ParamKind::ParamLabels, T::Table(t)) => {
            let entries = t
                .into_iter()
                .map(|(k, v)| match v {
                    _ if k.starts_with("fleet.") => Err(format!("{at}: label {k:?} is reserved")),
                    T::String(s) => Ok((k, s)),
                    _ => Err(wrong()),
                })
                .collect::<Result<_, _>>()?;
            Value::Map(StringMap { entries })
        }
        _ => return Err(wrong()),
    };
    Ok(ParamValue { value: Some(value) })
}

pub(super) fn kind_name(kind: ParamKind) -> &'static str {
    match kind {
        ParamKind::Unspecified => "unspecified",
        ParamKind::ParamString => "string",
        ParamKind::ParamText => "text",
        ParamKind::ParamBool => "bool",
        ParamKind::ParamInt => "int",
        ParamKind::ParamDuration => "duration",
        ParamKind::ParamChoice => "choice",
        ParamKind::ParamPath => "path",
        ParamKind::ParamAgent => "agent",
        ParamKind::ParamArgv => "argv",
        ParamKind::ParamLabels => "labels",
        ParamKind::ParamNode => "node",
    }
}

/// `250ms`, `30s`, `5m`, `2h`, `1d`.
fn parse_duration(s: &str) -> Option<Duration> {
    let i = s.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = s.split_at(i);
    let n: u64 = digits.parse().ok()?;
    let ms = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    n.checked_mul(ms).map(Duration::from_millis)
}

fn timer(raw: RawTimer) -> Result<Timer, String> {
    let what = format!("timer {:?}", raw.name);
    let schedule = match (raw.every, raw.cron) {
        (Some(_), Some(_)) => return Err(format!("{what}: takes every or cron, not both")),
        (None, None) => return Err(format!("{what}: needs every or cron")),
        (Some(every), None) => {
            let d = parse_duration(&every).ok_or_else(|| {
                format!("{what}: every {every:?} is not a duration (like 15s, 5m, 1h)")
            })?;
            if d < Duration::from_secs(1) {
                return Err(format!("{what}: every {every:?} is under 1s"));
            }
            Schedule::Every(d)
        }
        (None, Some(cron)) => {
            check_cron(&cron).map_err(|e| format!("{what}: cron {cron:?}: {e}"))?;
            Schedule::Cron(cron)
        }
    };
    Ok(Timer {
        name: raw.name,
        schedule,
    })
}

/// Five numeric fields (minute, hour, day of month, month, day of week),
/// each a comma list of `*`, `n` or `a-b`, optionally `/step`.
fn check_cron(cron: &str) -> Result<(), String> {
    const FIELDS: [(&str, u32, u32); 5] = [
        ("minute", 0, 59),
        ("hour", 0, 23),
        ("day of month", 1, 31),
        ("month", 1, 12),
        ("day of week", 0, 7),
    ];
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != FIELDS.len() {
        return Err(format!("has {} fields, not 5", fields.len()));
    }
    for (field, (what, lo, hi)) in fields.iter().zip(FIELDS) {
        let bad = || format!("bad {what} {field:?} ({lo}-{hi}, *, a-b, /step, lists)");
        let num = |s: &str| {
            digits(s)
                .ok_or_else(bad)?
                .parse::<u32>()
                .ok()
                .filter(|n| (lo..=hi).contains(n))
                .ok_or_else(bad)
        };
        for item in field.split(',') {
            let (range, step) = match item.split_once('/') {
                Some((r, s)) => (r, Some(s)),
                None => (item, None),
            };
            if let Some(step) = step
                && digits(step)
                    .and_then(|s| s.parse::<u32>().ok())
                    .is_none_or(|s| s == 0)
            {
                return Err(bad());
            }
            if range == "*" {
                continue;
            }
            match range.split_once('-') {
                Some((a, b)) if num(a)? <= num(b)? => {}
                Some(_) => return Err(bad()),
                None => {
                    num(range)?;
                }
            }
        }
    }
    Ok(())
}

/// `s` when it is all ASCII digits (`u32::from_str` takes a `+`).
fn digits(s: &str) -> Option<&str> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then_some(s)
}

fn event(raw: RawEvent) -> Result<EventSub, String> {
    let on = EventKind::parse(&raw.on).ok_or_else(|| {
        let known: Vec<_> = EventKind::ALL.iter().map(|k| k.name()).collect();
        format!(
            "event {:?} is unknown (known: {})",
            raw.on,
            known.join(", ")
        )
    })?;
    let mut selector = Labels::new();
    for item in raw
        .selector
        .split(',')
        .map(str::trim)
        .filter(|i| !i.is_empty())
    {
        let bad = || {
            format!(
                "event {}: selector {:?} must be k=v, …",
                raw.on, raw.selector
            )
        };
        let (k, v) = item.split_once('=').ok_or_else(bad)?;
        let (k, v) = (k.trim(), v.trim());
        if k.is_empty()
            || v.is_empty()
            || k.contains(char::is_whitespace)
            || selector.insert(k.into(), v.into()).is_some()
        {
            return Err(bad());
        }
    }
    Ok(EventSub { on, selector })
}
