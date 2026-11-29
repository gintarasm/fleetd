//! A project's record, its storage (`project/<name>`, JSON) and the rules
//! for names and folders (projects spec §1, ADR 0140). Pure, except the
//! storage calls.

use serde::{Deserialize, Serialize};

use crate::error::ActionError;
use crate::host::{Host, HostResult};

/// Storage keys of projects: `project/<name>`.
pub const KEY_PREFIX: &str = "project/";
/// The name no project may take: the GUI's view of every agent.
pub const RESERVED: &str = "all";
pub const MAX_NAME: usize = 40;
pub const MAX_FOLDERS: usize = 20;

/// One project. `fleet_client::projects::Project` has the same serde shape
/// (it is what `projects.ls` answers, ADR 0141).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    /// Absolute and normalised, on the daemon's host.
    pub folders: Vec<String>,
    /// Where a new agent starts; one of `folders` (else `folders[0]`).
    pub default_folder: Option<String>,
    /// Former names (`rename_to` keeps them, so agents labelled
    /// `project=<old>` still belong).
    #[serde(default)]
    pub aliases: Vec<String>,
}

fn key(name: &str) -> String {
    format!("{KEY_PREFIX}{name}")
}

/// Every project, sorted by name. A record this build cannot read is
/// skipped.
pub async fn all(host: &dyn Host) -> HostResult<Vec<Project>> {
    let mut out = Vec::new();
    for k in host.storage().keys(KEY_PREFIX).await? {
        if let Some(bytes) = host.storage().get(&k).await?
            && let Ok(p) = serde_json::from_slice::<Project>(&bytes)
        {
            out.push(p);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub async fn put(host: &dyn Host, p: &Project) -> HostResult<()> {
    let bytes = serde_json::to_vec(p).map_err(|e| ActionError::failed(e.to_string()))?;
    host.storage().put(&key(&p.name), bytes).await
}

pub async fn delete(host: &dyn Host, name: &str) -> HostResult<bool> {
    host.storage().delete(&key(name)).await
}

/// `[a-z0-9-]`, 1–40 characters, not `all`.
pub fn check_name(what: &str, name: &str) -> Result<(), ActionError> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(ActionError::invalid(format!(
            "{what} {name:?}: 1–{MAX_NAME} characters of a-z, 0-9 and -"
        )));
    }
    if name == RESERVED {
        return Err(ActionError::invalid(format!(
            "{what} {name:?} is reserved (the view of every agent)"
        )));
    }
    Ok(())
}

/// A folder as given (absolute, `~` or `~/…`) made absolute on this host
/// (`home` is the daemon's), normalised: no `.`, no empty components, no
/// trailing `/`. `..`, relative paths, `~user` and `/` itself are refused.
pub fn normalise_folder(raw: &str, home: &str) -> Result<String, ActionError> {
    let bad = |why: &str| ActionError::invalid(format!("folder {raw:?}: {why}"));
    let expanded = if raw == "~" || raw.starts_with("~/") {
        if !home.starts_with('/') {
            return Err(bad("the daemon has no home folder for ~"));
        }
        format!("{}{}", home.trim_end_matches('/'), &raw[1..])
    } else if raw.starts_with('~') {
        return Err(bad("only ~ and ~/… are expanded"));
    } else {
        raw.to_owned()
    };
    if !expanded.starts_with('/') {
        return Err(bad("give an absolute path or ~/…"));
    }
    let mut parts = Vec::new();
    for c in expanded.split('/') {
        match c {
            "" | "." => {}
            ".." => return Err(bad("no `..`")),
            c => parts.push(c),
        }
    }
    if parts.is_empty() {
        return Err(bad("a project cannot be the whole disk"));
    }
    Ok(format!("/{}", parts.join("/")))
}

/// Whether `path` is `dir` or inside it, component by component (both
/// normalised).
pub fn inside(path: &str, dir: &str) -> bool {
    path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// Normalised folders: 1–20, no repeats.
pub fn folders(raw: &[String], home: &str) -> Result<Vec<String>, ActionError> {
    if raw.is_empty() || raw.len() > MAX_FOLDERS {
        return Err(ActionError::invalid(format!(
            "a project has 1–{MAX_FOLDERS} folders ({} given)",
            raw.len()
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for r in raw {
        let f = normalise_folder(r, home)?;
        if out.contains(&f) {
            return Err(ActionError::invalid(format!("folder {f} is given twice")));
        }
        out.push(f);
    }
    Ok(out)
}

/// Refuses a folder of `p` equal to, inside, or holding a folder of
/// another project (`others`, which does not hold `p`), naming that
/// project.
pub fn check_overlap(p: &Project, others: &[Project]) -> Result<(), ActionError> {
    for o in others {
        for f in &p.folders {
            if let Some(g) = o.folders.iter().find(|g| inside(f, g) || inside(g, f)) {
                return Err(ActionError::invalid(format!(
                    "folder {f} overlaps project {:?}'s folder {g}",
                    o.name
                )));
            }
        }
    }
    Ok(())
}

/// Refuses a name (or alias) of `p` that another project (of `others`,
/// which does not hold `p`) already uses as its name or an alias.
pub fn check_names_free(p: &Project, others: &[Project]) -> Result<(), ActionError> {
    for o in others {
        for n in std::iter::once(&p.name).chain(&p.aliases) {
            if &o.name == n || o.aliases.contains(n) {
                return Err(ActionError::invalid(format!(
                    "project {:?} already uses the name {n:?}",
                    o.name
                )));
            }
        }
    }
    Ok(())
}

/// A `default_folder` param (empty: none), normalised; it must be one of
/// `folders`.
pub fn default_folder(
    raw: Option<&str>,
    folders: &[String],
    home: &str,
) -> Result<Option<String>, ActionError> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let f = normalise_folder(raw, home)?;
    if !folders.contains(&f) {
        return Err(ActionError::invalid(format!(
            "default_folder {f} is not one of the project's folders"
        )));
    }
    Ok(Some(f))
}
