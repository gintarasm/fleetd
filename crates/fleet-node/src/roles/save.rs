//! `SaveRole` (the M4b spec §6): writes a user role from a [`RoleSpec`].
//! The file is built in 0130's field order and checked by the loader
//! before anything is written. The instructions go to `<name>.md` next to
//! it. Both files are staged as temp files in the same folder first, then
//! put in place, `.md` before `.toml`, so a half-done save never leaves a
//! role that points at a missing file:
//!
//! - **create** (`replace` off): each is hard-linked into place, which
//!   fails if the name exists, so two saves cannot both win, and an
//!   existing `<name>.md` (maybe another role's instructions) is never
//!   overwritten;
//! - **replace**: each is renamed over the old one, the old `.md` kept
//!   aside until the `.toml` is in place, and restored if that fails, so a
//!   failure never mixes the old role with the new instructions. A
//!   symlink in the way is refused.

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
    let toml_path = dir.join(format!("{name}.toml"));
    let md_path = dir.join(&md);
    let io_err = |e: io::Error| format!("writing role {name:?}: {e}");
    std::fs::create_dir_all(&dir).map_err(io_err)?;
    let exists = |p: &Path| std::fs::symlink_metadata(p).ok();
    if !replace && exists(&toml_path).is_some() {
        return Err(format!("role {name:?} exists"));
    }
    if replace {
        for p in [&toml_path, &md_path] {
            if exists(p).is_some_and(|m| m.file_type().is_symlink()) {
                return Err(format!(
                    "{} is a symlink; not replaced",
                    p.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
        }
    }
    let staged = Staged::new(
        &dir,
        &toml_path,
        text.as_bytes(),
        (!instructions.is_empty()).then_some((md_path.as_path(), instructions.as_bytes())),
    )
    .map_err(io_err)?;
    if replace {
        staged.replace().map_err(io_err)?;
    } else {
        staged.create(name)?;
    }
    drop(staged);
    Ok(toml_path)
}

/// The two files of a save, written to temp files in the role folder.
struct Staged<'a> {
    toml: (&'a Path, PathBuf),
    md: Option<(&'a Path, PathBuf)>,
    dir: &'a Path,
}

impl<'a> Staged<'a> {
    fn new(
        dir: &'a Path,
        toml: &'a Path,
        toml_bytes: &[u8],
        md: Option<(&'a Path, &[u8])>,
    ) -> io::Result<Staged<'a>> {
        let md = match md {
            Some((path, bytes)) => Some((path, stage(dir, path, bytes)?)),
            None => None,
        };
        let toml_tmp = match stage(dir, toml, toml_bytes) {
            Ok(t) => t,
            Err(e) => {
                if let Some((_, tmp)) = &md {
                    let _ = std::fs::remove_file(tmp);
                }
                return Err(e);
            }
        };
        Ok(Staged {
            toml: (toml, toml_tmp),
            md,
            dir,
        })
    }

    /// Links each file into place: refused, with nothing changed, when a
    /// name exists.
    fn create(&self, name: &str) -> Result<(), String> {
        let exists = |p: &Path, e: io::Error| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                if p == self.toml.0 {
                    format!("role {name:?} exists")
                } else {
                    format!(
                        "{} exists (another role's instructions?); not overwritten",
                        p.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
            } else {
                format!("writing role {name:?}: {e}")
            }
        };
        if let Some((path, tmp)) = &self.md {
            std::fs::hard_link(tmp, path).map_err(|e| exists(path, e))?;
        }
        if let Err(e) = std::fs::hard_link(&self.toml.1, self.toml.0) {
            // Take back the `.md` this save put there.
            if let Some((path, _)) = &self.md {
                let _ = std::fs::remove_file(path);
            }
            return Err(exists(self.toml.0, e));
        }
        Ok(())
    }

    /// Renames each file over the old one; the old `.md` comes back if the
    /// `.toml` cannot be put in place.
    fn replace(&self) -> io::Result<()> {
        let mut backup = None;
        if let Some((path, tmp)) = &self.md {
            if std::fs::symlink_metadata(path).is_ok() {
                let b = temp_name(self.dir, path, "old");
                std::fs::hard_link(path, &b)?;
                backup = Some(b);
            }
            if let Err(e) = std::fs::rename(tmp, path) {
                if let Some(b) = &backup {
                    let _ = std::fs::remove_file(b);
                }
                return Err(e);
            }
        }
        let result = std::fs::rename(&self.toml.1, self.toml.0);
        if result.is_err()
            && let Some((path, _)) = &self.md
        {
            match &backup {
                Some(b) => {
                    let _ = std::fs::rename(b, path);
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        if let Some(b) = &backup {
            let _ = std::fs::remove_file(b);
        }
        result
    }
}

impl Drop for Staged<'_> {
    /// The temp files go, whatever happened (a link left them behind; a
    /// rename already moved them).
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.toml.1);
        if let Some((_, tmp)) = &self.md {
            let _ = std::fs::remove_file(tmp);
        }
    }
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
    if !spec.models.is_empty() {
        line("models", array(&spec.models));
    }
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
    match RoleManages::try_from(spec.manages) {
        Ok(RoleManages::Fleet) => line("manages", quote("fleet")),
        Ok(RoleManages::Project) => line("manages", quote("project")),
        _ => {}
    }
    if spec.ends_on_done {
        line("ends_on_done", "true".into());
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

/// A temp name next to `path`, hidden (the loader skips dotfiles).
fn temp_name(dir: &Path, path: &Path, what: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    dir.join(format!(
        ".{file_name}.{what}-{}-{nanos}",
        std::process::id()
    ))
}

/// Writes `bytes` to a new temp file next to `path`, synced.
fn stage(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let tmp = temp_name(dir, path, "tmp");
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    match result {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}
