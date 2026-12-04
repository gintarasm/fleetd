//! Reading and checking one role (the M4b spec §1). Every failure is a
//! load error: the role is listed with it and cannot be spawned. The checks
//! fail closed: an unknown key, a type mismatch or an out-of-range value is
//! an error, never ignored, because a key a newer fleetd knows may restrict
//! the role.

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path};

use toml::{Table, Value};

use super::{
    MAX_DESCRIPTION_CHARS, MAX_ENV, MAX_ENV_VALUE_BYTES, MAX_INSTRUCTIONS_BYTES, MAX_MODEL_BYTES,
    MAX_MODELS, MAX_NAME_BYTES, MAX_VARS, Manages, NAME_VAR, Source, SpawnableBy, Spec,
};
use crate::node::{MAX_LABEL_KEY_BYTES, MAX_LABEL_VALUE_BYTES, MAX_LABELS, RESERVED_LABEL_PREFIX};

/// A role as read: what could be read of it, its instructions text, and
/// its first load error.
#[derive(Debug, Default)]
pub(super) struct Parsed {
    pub spec: Spec,
    pub instructions: Option<String>,
    pub error: Option<String>,
}

impl Parsed {
    fn fail(&mut self, e: String) {
        self.error.get_or_insert(e);
    }

    /// `r`'s value, or the default with its error recorded.
    fn take<T: Default>(&mut self, r: Result<T, String>) -> T {
        r.unwrap_or_else(|e| {
            self.fail(e);
            T::default()
        })
    }
}

/// The keys of a role file (0130 §1), in its order.
const KEYS: [&str; 14] = [
    "description",
    "program",
    "models",
    "instructions",
    "instructions_text",
    "cwd",
    "worktree",
    "labels",
    "env",
    "name",
    "vars",
    "spawnable_by",
    "manages",
    "ends_on_done",
];

/// The keys of a `[[gui.presets]]` entry (0084).
const PRESET_KEYS: [&str; 3] = ["name", "command", "labels"];

/// Checks a role name: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`, not `user` or
/// `any` (they mean something in `spawnable_by`).
pub fn check_role_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !first_ok || !rest_ok || name.len() > MAX_NAME_BYTES {
        return Err(format!(
            "role name {name:?} must be 1 to {MAX_NAME_BYTES} letters, digits, '.', '_' or '-', \
             starting with a letter or digit"
        ));
    }
    if name == "user" || name == "any" {
        return Err(format!(
            "role name {name:?} is reserved (spawnable_by uses it)"
        ));
    }
    Ok(())
}

/// Checks a var name: `[a-z_][a-z0-9_]{0,31}`, not `n`.
fn check_var_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !first_ok || !rest_ok || name.len() > 32 {
        return Err(format!(
            "var name {name:?} must match [a-z_][a-z0-9_]{{0,31}}"
        ));
    }
    if name == NAME_VAR {
        return Err(format!(
            "var name {NAME_VAR:?} is reserved ({{{NAME_VAR}}} numbers the agent's name)"
        ));
    }
    Ok(())
}

/// Reads a role file's text. `read_instructions` reads a path relative
/// to the role file's folder (already checked to stay inside it), at most
/// [`MAX_INSTRUCTIONS_BYTES`] + 1 bytes.
pub(super) fn parse_role(
    name: &str,
    source: Source,
    text: &str,
    read_instructions: &dyn Fn(&str) -> io::Result<Vec<u8>>,
) -> Parsed {
    let mut p = Parsed::default();
    p.spec.title = name.to_owned();
    if let Err(e) = check_role_name(name) {
        p.fail(e);
    }
    let table = match text.parse::<Table>() {
        Ok(t) => t,
        Err(e) => {
            p.fail(toml_error(text, &e));
            return p;
        }
    };
    if let Some(k) = table.keys().find(|k| !KEYS.contains(&k.as_str())) {
        p.fail(format!("unknown key {k:?}"));
    }
    if let Some(v) = table.get("description") {
        let d = p.take(string("description", v));
        if d.chars().count() > MAX_DESCRIPTION_CHARS {
            p.fail(format!(
                "description is over {MAX_DESCRIPTION_CHARS} characters"
            ));
        }
        p.spec.description = d;
    }
    match table.get("program") {
        Some(v) => p.spec.program = p.take(program("program", v)),
        None => p.fail("program is missing".into()),
    }
    if let Some(v) = table.get("models") {
        let models = p.take(models(v, &p.spec.program));
        p.spec.models = models;
    }
    match (table.get("instructions"), table.get("instructions_text")) {
        (Some(_), Some(_)) => {
            p.spec.has_instructions = true;
            p.fail("set instructions or instructions_text, not both".into());
        }
        (Some(v), None) => {
            p.spec.has_instructions = true;
            let file = p.take(string("instructions", v));
            p.spec.instructions_file = Some(file.clone());
            let read = instructions_path(&file).and_then(|()| {
                let bytes = read_instructions(&file)
                    .map_err(|e| format!("instructions file {file:?}: {}", io_text(&e)))?;
                instructions_text(bytes).map_err(|e| format!("instructions file {file:?}: {e}"))
            });
            p.instructions = p.take(read.map(Some));
        }
        (None, Some(v)) => {
            p.spec.has_instructions = true;
            let text = p.take(string("instructions_text", v));
            if text.len() > MAX_INSTRUCTIONS_BYTES {
                p.fail(format!(
                    "instructions_text is over {} KiB",
                    MAX_INSTRUCTIONS_BYTES / 1024
                ));
            } else {
                p.instructions = Some(text);
            }
        }
        (None, None) => {}
    }
    if let Some(v) = table.get("cwd") {
        let cwd = p.take(string("cwd", v));
        p.take(check_cwd(&cwd, source));
        p.spec.cwd = Some(cwd);
    }
    if let Some(v) = table.get("worktree") {
        p.spec.worktree = p.take(
            v.as_bool()
                .ok_or_else(|| "worktree must be true or false".into()),
        );
    }
    if let Some(v) = table.get("ends_on_done") {
        p.spec.ends_on_done = p.take(
            v.as_bool()
                .ok_or_else(|| "ends_on_done must be true or false".into()),
        );
    }
    if let Some(v) = table.get("labels") {
        let labels = p.take(string_table("labels", v));
        p.take(check_labels(&labels));
        p.spec.labels = labels;
    }
    if let Some(v) = table.get("env") {
        let env = p.take(string_table("env", v));
        p.take(check_env(&env));
        p.spec.env = env;
    }
    if let Some(v) = table.get("vars") {
        let vars = p.take(string_array("vars", v));
        p.take(check_vars(&vars));
        p.spec.vars = vars;
    }
    if let Some(v) = table.get("name") {
        let pattern = p.take(string("name", v));
        p.take(check_name_pattern(&pattern, &p.spec.vars));
        p.spec.name_pattern = Some(pattern);
    }
    if let Some(v) = table.get("spawnable_by") {
        p.spec.spawnable_by = p.take(spawnable_by(v));
    }
    if let Some(v) = table.get("manages") {
        p.spec.manages = p.take(match v.as_str() {
            Some("descendants") => Ok(Manages::Descendants),
            Some("project") => Ok(Manages::Project),
            Some("fleet") => Ok(Manages::Fleet),
            _ => Err("manages must be \"descendants\", \"project\" or \"fleet\"".into()),
        });
    }
    if p.spec.manages == Manages::Project {
        // ADR 0142, as "fleet": only the user's side grants it (a module's
        // role too, ADR 0186), and never to a role anyone may start.
        if source == Source::Project {
            p.fail("project roles cannot set manages = \"project\"".into());
        } else if p.spec.spawnable_by == SpawnableBy::Any {
            p.fail(
                "manages = \"project\" needs a user role whose spawnable_by is not \"any\"".into(),
            );
        }
    }
    if p.spec.manages == Manages::Fleet {
        // 0130 §4: only the user can start an agent that manages the fleet.
        // Nor a module's (ADR 0186, the user's answer).
        if matches!(source, Source::Project | Source::Module) {
            p.fail(format!(
                "{} roles cannot set manages = \"fleet\"",
                source.as_str()
            ));
        } else if p.spec.spawnable_by != SpawnableBy::Only(vec!["user".into()]) {
            p.fail("manages = \"fleet\" needs a user role with spawnable_by = [\"user\"]".into());
        }
    }
    // A role that failed to load manages nothing, whatever it says, even
    // in what the listing shows of it.
    if p.error.is_some() {
        p.spec.manages = Manages::Descendants;
    }
    p
}

/// Reads a `[[gui.presets]]` entry (0084: `name`, `command`, `labels`) as a
/// role. Its name is the slug of its `name`, which stays as the title.
/// `None` for the name when it has none that slugs.
pub(super) fn parse_preset(v: &Value) -> (Option<String>, Parsed) {
    let mut p = Parsed::default();
    let Some(table) = v.as_table() else {
        p.fail("a preset must be a table".into());
        return (None, p);
    };
    if let Some(k) = table.keys().find(|k| !PRESET_KEYS.contains(&k.as_str())) {
        p.fail(format!("unknown key {k:?}"));
    }
    let title = match table.get("name") {
        Some(v) => p.take(string("name", v)).trim().to_owned(),
        None => {
            p.fail("name is missing".into());
            String::new()
        }
    };
    let name = slug(&title);
    match &name {
        Some(n) => p.take(check_role_name(n)),
        None if p.error.is_none() => {
            p.fail(format!("preset name {title:?} has no letters or digits"))
        }
        None => {}
    }
    p.spec.title = title;
    match table.get("command") {
        Some(v) => p.spec.program = p.take(program("command", v)),
        None => p.fail("command is missing".into()),
    }
    if let Some(v) = table.get("labels") {
        let labels = p.take(string_table("labels", v));
        p.take(check_labels(&labels));
        p.spec.labels = labels;
    }
    (name, p)
}

/// A preset's role name: lowercase ASCII letters and digits, with every
/// run of other characters as one `-`, trimmed (`Claude (continue)` →
/// `claude-continue`). `None` when nothing is left.
pub fn slug(title: &str) -> Option<String> {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    (!out.is_empty()).then(|| out.to_owned())
}

/// A TOML syntax error on one line: its message and line number.
fn toml_error(text: &str, e: &toml::de::Error) -> String {
    let msg = e.message().trim();
    match e.span() {
        Some(span) => {
            let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
            format!("invalid TOML at line {line}: {msg}")
        }
        None => format!("invalid TOML: {msg}"),
    }
}

/// An io error without the "(os error N)" noise.
fn io_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "not found".into(),
        _ => {
            let s = e.to_string();
            match s.find(" (os error") {
                Some(i) => s[..i].to_owned(),
                None => s,
            }
        }
    }
}

/// The instructions text from a file's bytes: UTF-8, within the cap.
pub(super) fn instructions_text(bytes: Vec<u8>) -> Result<String, String> {
    if bytes.len() > MAX_INSTRUCTIONS_BYTES {
        return Err(format!(
            "instructions are over {} KiB",
            MAX_INSTRUCTIONS_BYTES / 1024
        ));
    }
    String::from_utf8(bytes).map_err(|_| "instructions are not UTF-8".into())
}

/// `instructions` names a file in the role file's folder or below it: a
/// relative path with no `..`.
fn instructions_path(file: &str) -> Result<(), String> {
    let path = Path::new(file);
    let inside = !file.is_empty()
        && !file.contains('\0')
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        && path.components().any(|c| matches!(c, Component::Normal(_)));
    if inside {
        Ok(())
    } else {
        Err(format!(
            "instructions {file:?} must be a relative path in the role's folder (no absolute \
             path, no ..)"
        ))
    }
}

fn check_cwd(cwd: &str, source: Source) -> Result<(), String> {
    if cwd.is_empty() {
        return Err("cwd must not be empty".into());
    }
    if cwd.contains('\0') {
        return Err("cwd must not contain NUL".into());
    }
    let absolute = cwd.starts_with('/') || cwd == "~" || cwd.starts_with("~/");
    match source {
        _ if absolute => Ok(()),
        // Relative to the checkout root (`cwd = "crates/fleet-gui"`).
        Source::Project if !cwd.starts_with('~') => Ok(()),
        Source::Project => Err(format!(
            "cwd {cwd:?} must be absolute, ~/…, or relative to the checkout"
        )),
        _ => Err(format!("cwd {cwd:?} must be absolute or start with ~/")),
    }
}

/// 0025's label limits, without `fleet.*` (the core's) or `name` (the
/// name pattern sets it).
fn check_labels(labels: &BTreeMap<String, String>) -> Result<(), String> {
    if labels.len() > MAX_LABELS {
        return Err(format!("at most {MAX_LABELS} labels"));
    }
    for (k, v) in labels {
        if k.is_empty() || k.len() > MAX_LABEL_KEY_BYTES {
            return Err(format!(
                "label key {k:?} must be 1 to {MAX_LABEL_KEY_BYTES} bytes"
            ));
        }
        if k.starts_with(RESERVED_LABEL_PREFIX) {
            return Err(format!(
                "label key {k:?} is reserved (prefix {RESERVED_LABEL_PREFIX:?})"
            ));
        }
        if k == "name" {
            return Err("label \"name\" is not allowed: set the name pattern (name = …)".into());
        }
        if v.len() > MAX_LABEL_VALUE_BYTES {
            return Err(format!(
                "label {k:?}: value longer than {MAX_LABEL_VALUE_BYTES} bytes"
            ));
        }
    }
    Ok(())
}

/// Keys `[A-Za-z_][A-Za-z0-9_]*`, none of fleetd's own `FLEET_*`.
fn check_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    if env.len() > MAX_ENV {
        return Err(format!("at most {MAX_ENV} env entries"));
    }
    for (k, v) in env {
        let mut chars = k.chars();
        let ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !ok {
            return Err(format!("env key {k:?} must match [A-Za-z_][A-Za-z0-9_]*"));
        }
        if k.starts_with("FLEET_") {
            return Err(format!("env key {k:?} is reserved (FLEET_* is fleetd's)"));
        }
        if v.len() > MAX_ENV_VALUE_BYTES {
            return Err(format!(
                "env {k:?}: value over {} KiB",
                MAX_ENV_VALUE_BYTES / 1024
            ));
        }
        if v.contains('\0') {
            return Err(format!("env {k:?}: value contains NUL"));
        }
    }
    Ok(())
}

fn check_vars(vars: &[String]) -> Result<(), String> {
    if vars.len() > MAX_VARS {
        return Err(format!("at most {MAX_VARS} vars"));
    }
    for (i, v) in vars.iter().enumerate() {
        check_var_name(v)?;
        if vars[..i].contains(v) {
            return Err(format!("var {v:?} is listed twice"));
        }
    }
    Ok(())
}

/// The pattern passes 0052's name check with every placeholder filled.
fn check_name_pattern(pattern: &str, vars: &[String]) -> Result<(), String> {
    let stand_in: BTreeMap<String, String> = vars
        .iter()
        .map(|v| (v.clone(), "x".to_owned()))
        .chain([(NAME_VAR.to_owned(), "1".to_owned())])
        .collect();
    let filled = super::substitute(pattern, &stand_in);
    fleet_client::names::check_name(&filled)
        .map(drop)
        .map_err(|e| format!("name {pattern:?}: {e}"))
}

/// `models` (ADR 0170): a non-empty list of distinct model names, for a
/// program whose model flag fleetd knows.
fn models(v: &Value, program: &[String]) -> Result<Vec<String>, String> {
    let msg = || "models must be a non-empty array of model names".to_owned();
    let list = string_array("models", v).map_err(|_| msg())?;
    if list.is_empty() {
        return Err(msg());
    }
    if list.len() > MAX_MODELS {
        return Err(format!("at most {MAX_MODELS} models"));
    }
    for (i, m) in list.iter().enumerate() {
        check_model_name(m)?;
        if list[..i].contains(m) {
            return Err(format!("models: {m:?} is listed twice"));
        }
    }
    if let Some(p) = program.first()
        && super::model_flag(p).is_none()
    {
        return Err(format!(
            "models needs a program whose model flag fleetd knows (claude, codex, omp), not {}",
            super::spawn::base_name(p)
        ));
    }
    if let Some(flag) = sets_model(program) {
        return Err(format!(
            "program already sets a model ({flag}); with models, fleetd passes it"
        ));
    }
    Ok(list)
}

/// A model name: 1 to [`MAX_MODEL_BYTES`] of `A-Z a-z 0-9 . _ : / @ + -`,
/// not starting with `-`. ASCII only, so no bidi or zero-width character
/// can make an approval card or a listing show another name, and it is
/// never read as an option.
fn check_model_name(m: &str) -> Result<(), String> {
    let ok = !m.is_empty()
        && m.len() <= MAX_MODEL_BYTES
        && !m.starts_with('-')
        && m.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '@' | '+' | '-')
        });
    if ok {
        Ok(())
    } else {
        Err(format!(
            "model {m:?} must be 1 to {MAX_MODEL_BYTES} of A-Z a-z 0-9 . _ : / @ + -, not \
             starting with '-'"
        ))
    }
}

/// The spelling of `program`'s arguments that already set its model, if
/// any: `--model`, `--model=…`, and for codex `-m`, `-m…`.
fn sets_model(program: &[String]) -> Option<&'static str> {
    let flags: &[&'static str] = match super::spawn::base_name(program.first()?) {
        "claude" | "omp" => &["--model"],
        "codex" => &["-m", "--model"],
        _ => return None,
    };
    program[1..].iter().find_map(|a| {
        flags.iter().copied().find(|f| {
            a == f
                || (f.starts_with("--") && a.starts_with(&format!("{f}=")))
                || (!f.starts_with("--") && a.starts_with(f) && !a.starts_with("--"))
        })
    })
}

fn spawnable_by(v: &Value) -> Result<SpawnableBy, String> {
    const MSG: &str = "spawnable_by must be \"any\" or a non-empty list of \"user\" and role names";
    if v.as_str() == Some("any") {
        return Ok(SpawnableBy::Any);
    }
    let list = v.as_array().ok_or(MSG)?;
    if list.is_empty() {
        return Err(MSG.into());
    }
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let s = item.as_str().ok_or(MSG)?;
        if s != "user" {
            check_role_name(s).map_err(|_| format!("spawnable_by: {s:?} is not a role name"))?;
        }
        if out.iter().any(|o| o == s) {
            return Err(format!("spawnable_by: {s:?} is listed twice"));
        }
        out.push(s.to_owned());
    }
    Ok(SpawnableBy::Only(out))
}

fn string(key: &str, v: &Value) -> Result<String, String> {
    v.as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} must be a string"))
}

fn string_array(key: &str, v: &Value) -> Result<Vec<String>, String> {
    let msg = || format!("{key} must be an array of strings");
    v.as_array()
        .ok_or_else(msg)?
        .iter()
        .map(|i| i.as_str().map(str::to_owned).ok_or_else(msg))
        .collect()
}

/// A program and its arguments: a non-empty array of non-empty strings.
fn program(key: &str, v: &Value) -> Result<Vec<String>, String> {
    let msg = || format!("{key} must be a non-empty array of non-empty strings");
    let words = string_array(key, v).map_err(|_| msg())?;
    if words.is_empty() || words.iter().any(|w| w.is_empty() || w.contains('\0')) {
        return Err(msg());
    }
    Ok(words)
}

fn string_table(key: &str, v: &Value) -> Result<BTreeMap<String, String>, String> {
    let msg = || format!("{key} must be a table of strings");
    v.as_table()
        .ok_or_else(msg)?
        .iter()
        .map(|(k, v)| Ok((k.clone(), v.as_str().ok_or_else(msg)?.to_owned())))
        .collect()
}
