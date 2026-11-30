//! A project's record, its storage (`project/<name>`, JSON) and the rules
//! for names and folders (projects spec §1, ADR 0140). Pure, except the
//! storage calls.

use serde::{Deserialize, Serialize};

use crate::error::ActionError;
use crate::host::{Host, HostResult, Storage};

/// Storage keys of projects: `project/<name>`.
pub const KEY_PREFIX: &str = "project/";
/// The name no project may take: the GUI's view of every agent.
pub const RESERVED: &str = "all";
pub const MAX_NAME: usize = 40;
pub const MAX_FOLDERS: usize = 20;
/// Most projects (so `projects.ls` stays far below a frame's size).
pub const MAX_PROJECTS: usize = 200;
/// Most bytes in a folder's path.
pub const MAX_PATH: usize = 1024;
/// Most former names kept; the oldest go first.
pub const MAX_ALIASES: usize = 20;

/// The real path of an existing folder on the daemon's host (symlinks
/// resolved, on macOS the name's case as on disk); `None` when it does not
/// exist (or cannot be read).
pub type Canon = dyn Fn(&str) -> Option<String> + Send + Sync;

/// What folders are resolved with: the daemon's home (for `~`) and its
/// filesystem's real paths.
pub struct Paths<'a> {
    pub home: &'a str,
    pub canon: &'a Canon,
}

/// A path as folders are compared: case-folded where the filesystem
/// usually ignores case (macOS), so `~/Dev` and `~/dev` are one folder.
pub fn fold(path: &str) -> String {
    if cfg!(target_os = "macos") {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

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

impl Project {
    /// Whether `name` is its name or a former one.
    pub fn answers_to(&self, name: &str) -> bool {
        self.name == name || self.aliases.iter().any(|a| a == name)
    }

    /// Keeps `old` as a former name: the newest [`MAX_ALIASES`] stay.
    pub fn add_alias(&mut self, old: String) {
        self.aliases.retain(|a| *a != old && *a != self.name);
        self.aliases.push(old);
        let extra = self.aliases.len().saturating_sub(MAX_ALIASES);
        self.aliases.drain(..extra);
    }
}

fn key(name: &str) -> String {
    format!("{KEY_PREFIX}{name}")
}

/// Every project, sorted by name. A record this build cannot read is
/// skipped.
pub async fn all(host: &dyn Host) -> HostResult<Vec<Project>> {
    all_in(host.storage()).await
}

/// [`all`], from the workflow's storage itself (its spawn hook has no
/// host).
pub async fn all_in(storage: &dyn Storage) -> HostResult<Vec<Project>> {
    let mut out = Vec::new();
    for k in storage.keys(KEY_PREFIX).await? {
        if let Some(bytes) = storage.get(&k).await?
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
/// trailing `/`; then, when it exists, its real path (symlinks resolved),
/// so it matches the physical folders agents run in. `..`, relative
/// paths, `~user`, over-long paths and `/` itself are refused.
pub fn normalise_folder(raw: &str, paths: &Paths<'_>) -> Result<String, ActionError> {
    let bad = |why: &str| ActionError::invalid(format!("folder {raw:?}: {why}"));
    if raw.len() > MAX_PATH {
        return Err(bad("too long"));
    }
    let expanded = if raw == "~" || raw.starts_with("~/") {
        if !paths.home.starts_with('/') {
            return Err(bad("the daemon has no home folder for ~"));
        }
        format!("{}{}", paths.home.trim_end_matches('/'), &raw[1..])
    } else if raw.starts_with('~') {
        return Err(bad("only ~ and ~/… are expanded"));
    } else {
        raw.to_owned()
    };
    let plain = lexical(&expanded).map_err(bad)?;
    let real = match (paths.canon)(&plain) {
        Some(r) => lexical(&r).map_err(bad)?,
        None => plain,
    };
    if real.len() > MAX_PATH {
        return Err(bad("too long"));
    }
    Ok(real)
}

/// `path` absolute and normalised by name, not `/`.
fn lexical(path: &str) -> Result<String, &'static str> {
    if !path.starts_with('/') {
        return Err("give an absolute path or ~/…");
    }
    let mut parts = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => return Err("no `..`"),
            c => parts.push(c),
        }
    }
    if parts.is_empty() {
        return Err("a project cannot be the whole disk");
    }
    Ok(format!("/{}", parts.join("/")))
}

/// Whether `path` is `dir` or inside it, component by component (both
/// normalised), compared [`fold`]ed.
pub fn inside(path: &str, dir: &str) -> bool {
    let (path, dir) = (fold(path), fold(dir));
    path == dir || path.strip_prefix(&dir).is_some_and(|r| r.starts_with('/'))
}

/// Normalised folders: 1–20, no repeats.
pub fn folders(raw: &[String], paths: &Paths<'_>) -> Result<Vec<String>, ActionError> {
    if raw.is_empty() || raw.len() > MAX_FOLDERS {
        return Err(ActionError::invalid(format!(
            "a project has 1–{MAX_FOLDERS} folders ({} given)",
            raw.len()
        )));
    }
    let mut out: Vec<String> = Vec::new();
    for r in raw {
        let f = normalise_folder(r, paths)?;
        if out.iter().any(|o| fold(o) == fold(&f)) {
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
            if o.answers_to(n) {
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
    paths: &Paths<'_>,
) -> Result<Option<String>, ActionError> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let f = normalise_folder(raw, paths)?;
    let Some(f) = folders.iter().find(|g| fold(g) == fold(&f)).cloned() else {
        return Err(ActionError::invalid(format!(
            "default_folder {f} is not one of the project's folders"
        )));
    };
    Ok(Some(f))
}
