//! The pure parts of spawning a role (the M4b spec §1, §3, §5): variables,
//! the name pattern, `spawnable_by`, and the argv with the instructions
//! passed the way each program takes them.

use std::collections::BTreeMap;

use super::{MAX_ARGV_BYTES, MAX_VAR_VALUE_BYTES, NAME_VAR, Source, SpawnableBy};

/// Replaces `{v}` for every `v` in `vars`, in one pass: any other `{…}`
/// (a Rust snippet's `{}` or `{x}`) stays literal, and a value is never
/// substituted again.
pub fn substitute(text: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}').map(|close| (&after[..close], close)) {
            Some((key, close)) if vars.contains_key(key) => {
                out.push_str(&vars[key]);
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The vars given at spawn against the role's `declared` ones: every one
/// given, none unknown, values at most 1 KiB with no control characters
/// but newline and tab.
pub fn check_given_vars(
    role: &str,
    declared: &[String],
    given: &BTreeMap<String, String>,
) -> Result<(), String> {
    if let Some(k) = given.keys().find(|k| !declared.contains(k)) {
        return Err(if declared.is_empty() {
            format!("role {role} has no vars (given {k})")
        } else {
            format!(
                "role {role} has no var {k} (its vars: {})",
                declared.join(", ")
            )
        });
    }
    let missing: Vec<&str> = declared
        .iter()
        .filter(|d| !given.contains_key(*d))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        let flags: Vec<String> = missing.iter().map(|m| format!("--var {m}=…")).collect();
        return Err(format!("role {role} needs {}", flags.join(" ")));
    }
    for (k, v) in given {
        if v.len() > MAX_VAR_VALUE_BYTES {
            return Err(format!(
                "var {k}: value over {} KiB",
                MAX_VAR_VALUE_BYTES / 1024
            ));
        }
        if v.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err(format!("var {k}: value has a control character"));
        }
    }
    Ok(())
}

/// The agent's name from `pattern`: the vars substituted, and each `{n}`
/// of the pattern itself (never one inside a var's value) the smallest
/// number from 1 that `taken` says is free. Without `{n}` the name is as
/// substituted.
pub fn expand_name(
    pattern: &str,
    vars: &BTreeMap<String, String>,
    taken: impl Fn(&str) -> bool,
) -> String {
    let placeholder = format!("{{{NAME_VAR}}}");
    // Substituted piece by piece, so a value's `{n}` stays literal.
    let pieces: Vec<String> = pattern
        .split(placeholder.as_str())
        .map(|p| substitute(p, vars))
        .collect();
    if pieces.len() == 1 {
        return pieces.into_iter().next().unwrap_or_default();
    }
    (1u64..)
        .map(|n| pieces.join(&n.to_string()))
        .find(|name| !taken(name))
        .expect("a free number")
}

/// Who is spawning (or restarting) a role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller<'a> {
    User,
    /// An agent, with the role from its snapshot (name and source), if it
    /// has one.
    Agent(Option<(&'a str, Source)>),
}

/// Whether `caller` may spawn the role `name` (from `source`) with its
/// `spawnable_by` (0130 §4, the M4b spec §5). A name in a user-side role's
/// list matches only an agent whose own role is user-side, so a
/// repository's role of that name cannot stand in for the user's.
pub fn may_spawn(
    name: &str,
    source: Source,
    spawnable_by: &SpawnableBy,
    caller: Caller,
) -> Result<(), String> {
    let SpawnableBy::Only(list) = spawnable_by else {
        return Ok(());
    };
    let allowed = match caller {
        Caller::User => list.iter().any(|s| s == "user"),
        Caller::Agent(None) => false,
        Caller::Agent(Some((role, from))) => {
            (!source.is_user_side() || from.is_user_side())
                && list.iter().any(|s| s != "user" && s == role)
        }
    };
    if allowed {
        return Ok(());
    }
    let who: Vec<String> = list
        .iter()
        .map(|s| {
            if s == "user" {
                "the user".to_owned()
            } else {
                format!("{s} agents")
            }
        })
        .collect();
    Err(format!(
        "role {name} is spawnable only by {}",
        who.join(" and ")
    ))
}

/// The file name of a program path.
pub(super) fn base_name(program: &str) -> &str {
    program
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
}

/// How a program takes instructions (0130 §3's built-in table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instructions {
    /// `--append-system-prompt <text>`: claude, omp.
    AppendSystemPrompt,
    /// `-c developer_instructions=<TOML string>`: codex.
    CodexDeveloper,
    /// Any other program: the instructions are the first prompt.
    FirstPrompt,
}

/// The style for a program, by the base name of `program`.
pub fn instructions_style(program: &str) -> Instructions {
    match base_name(program) {
        "claude" | "omp" => Instructions::AppendSystemPrompt,
        "codex" => Instructions::CodexDeveloper,
        _ => Instructions::FirstPrompt,
    }
}

/// The flag a program takes its model with (ADR 0170's built-in table), by
/// the base name of `program`: claude `--model`, codex `-m`, omp `--model`
/// (checked in omp 19.4.0's source). `None`: fleetd does not know it.
pub fn model_flag(program: &str) -> Option<&'static str> {
    match base_name(program) {
        "claude" | "omp" => Some("--model"),
        "codex" => Some("-m"),
        _ => None,
    }
}

/// The argv of a role spawn: `program`, the model flag (ADR 0170), the
/// instruction arguments, then the task prompt as the last argument. For a
/// program not in the table the instructions are the first prompt, with
/// the task prompt after a blank line, as one argument. Blank instructions
/// or prompt add nothing. A prompt starting with `-` goes after `--`
/// (refused for a program not in the table), and the whole argv is at most
/// [`MAX_ARGV_BYTES`].
pub fn build_argv(
    program: &[String],
    model: Option<&str>,
    instructions: Option<&str>,
    prompt: &str,
) -> Result<Vec<String>, String> {
    let mut argv = program.to_vec();
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        let program = argv.first().map_or("", String::as_str);
        let flag = model_flag(program).ok_or_else(|| {
            format!(
                "fleetd does not know how {} takes a model",
                base_name(program)
            )
        })?;
        argv.push(flag.into());
        argv.push(model.to_owned());
    }
    let instructions = instructions.filter(|i| !i.trim().is_empty());
    let prompt = prompt.trim();
    let style = argv
        .first()
        .map_or(Instructions::FirstPrompt, |p| instructions_style(p));
    let positional = match (instructions, style) {
        (Some(text), Instructions::AppendSystemPrompt) => {
            argv.push("--append-system-prompt".into());
            // omp (19.3.0) reads a one-line value that names an existing
            // file as that file's text; a value with a newline is always
            // the text itself (ADR 0133).
            let omp = argv.first().is_some_and(|p| base_name(p) == "omp");
            if omp && !text.contains('\n') {
                argv.push(format!("{text}\n"));
            } else {
                argv.push(text.to_owned());
            }
            prompt.to_owned()
        }
        (Some(text), Instructions::CodexDeveloper) => {
            argv.push("-c".into());
            // Always a quoted TOML string, so codex never takes its
            // "not TOML: the raw string" fallback.
            argv.push(format!(
                "developer_instructions={}",
                toml::Value::String(text.to_owned())
            ));
            prompt.to_owned()
        }
        (Some(text), Instructions::FirstPrompt) if prompt.is_empty() => text.to_owned(),
        (Some(text), Instructions::FirstPrompt) => format!("{text}\n\n{prompt}"),
        (None, _) => prompt.to_owned(),
    };
    if !positional.is_empty() && positional.starts_with('-') {
        // A prompt read as an option (`--dangerously-skip-permissions`)
        // must never happen. claude, codex and omp take `--` before a
        // positional (checked with 2.1.332, 0.172.0, 19.3.0); another
        // program might not.
        if style == Instructions::FirstPrompt {
            return Err(format!(
                "the prompt starts with \"-\", which {} could read as an option",
                argv.first().map_or("the program", |p| base_name(p))
            ));
        }
        argv.push("--".into());
    }
    if !positional.is_empty() {
        argv.push(positional);
    }
    let bytes: usize = argv.iter().map(|a| a.len() + 1).sum();
    if bytes > MAX_ARGV_BYTES {
        return Err(format!(
            "the command is {} KiB once built (at most {} KiB)",
            bytes.div_ceil(1024),
            MAX_ARGV_BYTES / 1024
        ));
    }
    Ok(argv)
}
