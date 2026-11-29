//! `SaveRole` (the M4b spec §6): writes a user role from a [`RoleSpec`].
//! The file is built in 0130's field order and checked by the loader
//! before anything is written. The instructions go to `<name>.md` next to
//! it, written first, so a half-done save never leaves a role that points
//! at a missing file. Both are written atomically (a temp file renamed in
//! the same folder).

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use fleet_proto::{RoleManages, RoleSpec};
use toml::Value;

use super::{Source, check, user_dir};

/// Writes the user role `spec.name` under `state_dir`, with `instructions`
/// (none when empty). An existing role is refused unless `replace`. The
/// role file's path on success; the reason otherwise (nothing written).
pub fn save_user_role(
    state_dir: &Path,
    spec: &RoleSpec,
    instructions: &str,
    replace: bool,
) -> Result<PathBuf, String> {
    let name = spec.name.as_str();
    check::check_role_name(name)?;
    let md = format!("{name}.md");
    let text = role_toml(spec, (!instructions.is_empty()).then_some(md.as_str()));
    let read = |file: &str| {
        if file == md {
            Ok(instructions.as_bytes().to_vec())
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    };
    let parsed = check::parse_role(name, Source::User, &text, &read);
    if let Some(e) = parsed.error {
        return Err(e);
    }
    let dir = user_dir(state_dir);
    let path = dir.join(format!("{name}.toml"));
    if !replace && std::fs::symlink_metadata(&path).is_ok() {
        return Err(format!("role {name:?} exists"));
    }
    let io_err = |e: io::Error| format!("writing role {name:?}: {e}");
    std::fs::create_dir_all(&dir).map_err(io_err)?;
    if !instructions.is_empty() {
        write_atomic(&dir.join(&md), instructions.as_bytes()).map_err(io_err)?;
    }
    write_atomic(&path, text.as_bytes()).map_err(io_err)?;
    Ok(path)
}

/// The role file for `spec`, keys in 0130's order, defaults left out.
fn role_toml(spec: &RoleSpec, instructions: Option<&str>) -> String {
    let mut out = String::new();
    let mut line = |key: &str, value: String| {
        let _ = writeln!(out, "{key:<12} = {value}");
    };
    if !spec.description.is_empty() {
        line("description", quote(&spec.description));
    }
    line("program", array(&spec.program));
    if let Some(file) = instructions {
        line("instructions", quote(file));
    }
    if !spec.cwd.is_empty() {
        line("cwd", quote(&spec.cwd));
    }
    if spec.worktree {
        line("worktree", "true".into());
    }
    if !spec.labels.is_empty() {
        line("labels", inline_table(spec.labels.iter()));
    }
    if !spec.env.is_empty() {
        line("env", inline_table(spec.env.iter()));
    }
    if !spec.name_pattern.is_empty() {
        line("name", quote(&spec.name_pattern));
    }
    if !spec.vars.is_empty() {
        line("vars", array(&spec.vars));
    }
    let any = spec.spawnable_by.is_empty() || spec.spawnable_by == ["any"];
    if !any {
        line("spawnable_by", array(&spec.spawnable_by));
    }
    if spec.manages == RoleManages::Fleet as i32 {
        line("manages", quote("fleet"));
    }
    out
}

fn quote(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

fn array(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| quote(s)).collect();
    format!("[{}]", quoted.join(", "))
}

/// `{ k = "v", "a.b" = "w" }`, sorted, keys quoted unless bare.
fn inline_table<'a>(pairs: impl Iterator<Item = (&'a String, &'a String)>) -> String {
    let mut pairs: Vec<(&String, &String)> = pairs.collect();
    pairs.sort();
    let items: Vec<String> = pairs
        .into_iter()
        .map(|(k, v)| {
            let bare = !k.is_empty()
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            let key = if bare { k.clone() } else { quote(k) };
            format!("{key} = {}", quote(v))
        })
        .collect();
    format!("{{ {} }}", items.join(", "))
}

/// Writes `bytes` to a temp file next to `path` and renames it over.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let tmp = dir.join(format!(".{file_name}.tmp-{}-{nanos}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
