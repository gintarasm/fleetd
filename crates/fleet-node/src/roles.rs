//! Roles (ADR 0130, 0131, 0132, 0186; the M4b spec §1): reusable agent
//! templates, read on demand from five sources and resolved by name.
//!
//! | Source | Where |
//! |---|---|
//! | user | `<state_dir>/roles/*.toml` |
//! | preset | `[[gui.presets]]` in `<state_dir>/config.toml` (0084) |
//! | module | the `roles` of each enabled module's `module.toml` ([`modules`]) |
//! | built-in | the program defaults found in [`program_dirs`] |
//! | project | `<checkout>/.fleet/roles/*.toml`, `<checkout>` the nearest folder at or above the lookup dir with a `.git` entry |
//!
//! On a name clash user > preset > module > built-in > project, so a
//! repository can only add names. A role that fails a check is listed with its load error
//! and cannot be spawned; a shadowed one is listed as shadowed. Nothing
//! here runs in the background: everything is a pure function over a
//! [`RoleFs`], which the daemon calls on a blocking thread when a request
//! needs it.

mod build;
mod check;
mod fs;
mod modules;
mod save;
mod spawn;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fleet_proto::{RoleInfo, RoleList, RoleManages, RoleSnapshot, RoleSource, RoleSpec};
use toml::Table;

pub use build::{
    Ask, Built, Rebuilt, RoleStamp, build, changed_since, fallback_stamp, narrow_to_descendants,
    rebuild, spawnable_from_list,
};
pub use check::{check_role_name, slug};
pub use fs::{FakeFs, RealFs, RoleFs};
pub use modules::{ModuleFiles, ModuleRoles, installed_modules};
pub use save::save_user_role;
pub use spawn::{
    Caller, Instructions, build_argv, check_given_vars, expand_name, instructions_style, may_spawn,
    model_flag, substitute,
};

/// A role name is at most this many bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// A role file larger than this is reported and skipped.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// A roles folder with more entries than this is reported and skipped.
pub const MAX_DIR_ENTRIES: usize = 500;
/// Instructions (a file or inline) are at most this many bytes: one argv
/// entry, well under `ARG_MAX`.
pub const MAX_INSTRUCTIONS_BYTES: usize = 64 * 1024;
/// `description` is at most this many characters.
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// At most this many `vars`.
pub const MAX_VARS: usize = 16;
/// At most this many `models` (ADR 0170)...
pub const MAX_MODELS: usize = 16;
/// ...of at most this many bytes each.
pub const MAX_MODEL_BYTES: usize = 128;
/// A var's value at spawn is at most this many bytes.
pub const MAX_VAR_VALUE_BYTES: usize = 1024;
/// At most this many `env` entries...
pub const MAX_ENV: usize = 64;
/// ...with values of at most this many bytes.
pub const MAX_ENV_VALUE_BYTES: usize = 4 * 1024;
/// A role spawn's built argv is at most this many bytes (well under
/// `ARG_MAX` and the approval card's frame), after var substitution.
pub const MAX_ARGV_BYTES: usize = 256 * 1024;
/// `config.toml` is read up to this size.
const MAX_CONFIG_BYTES: usize = 1024 * 1024;
/// Most folders walked up from the lookup dir to find a checkout.
const MAX_DEPTH: usize = 64;
/// `{n}` in a name pattern: the number that makes the name unique. Never a
/// declared var.
pub const NAME_VAR: &str = "n";

/// Where a role comes from. The order is the listing's (the proto's
/// numbering); [`Source::rank`] is the precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    User,
    Project,
    Builtin,
    Preset,
    Module,
}

impl Source {
    /// Precedence on a name clash: lower wins.
    fn rank(self) -> u8 {
        match self {
            Source::User => 0,
            Source::Preset => 1,
            Source::Module => 2,
            Source::Builtin => 3,
            Source::Project => 4,
        }
    }

    /// The user's side: everything but a repository's files (the M4b
    /// spec's open question 4; a module's too, since only the user
    /// installs one).
    pub fn is_user_side(self) -> bool {
        self != Source::Project
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Source::User => "user",
            Source::Project => "project",
            Source::Builtin => "built-in",
            Source::Preset => "preset",
            Source::Module => "module",
        }
    }

    pub fn to_proto(self) -> RoleSource {
        match self {
            Source::User => RoleSource::RoleUser,
            Source::Project => RoleSource::RoleProject,
            Source::Builtin => RoleSource::RoleBuiltin,
            Source::Preset => RoleSource::RolePreset,
            Source::Module => RoleSource::RoleModule,
        }
    }

    pub fn from_proto(s: RoleSource) -> Option<Source> {
        match s {
            RoleSource::Unspecified => None,
            RoleSource::RoleUser => Some(Source::User),
            RoleSource::RoleProject => Some(Source::Project),
            RoleSource::RoleBuiltin => Some(Source::Builtin),
            RoleSource::RolePreset => Some(Source::Preset),
            RoleSource::RoleModule => Some(Source::Module),
        }
    }
}

/// What an agent of the role may manage (0130 §4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Manages {
    /// The M3 scope.
    #[default]
    Descendants,
    /// Every agent on the daemon: user roles with `spawnable_by = ["user"]`
    /// only.
    Fleet,
    /// Every agent with the agent's own `project` label value (ADR 0142):
    /// user roles whose `spawnable_by` is not "any".
    Project,
}

impl Manages {
    /// How far it reaches, to compare: a restart must never widen it.
    pub fn breadth(self) -> u8 {
        match self {
            Manages::Descendants => 0,
            Manages::Project => 1,
            Manages::Fleet => 2,
        }
    }

    /// Its `manages = "…"` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Manages::Descendants => "descendants",
            Manages::Project => "project",
            Manages::Fleet => "fleet",
        }
    }

    pub fn to_proto(self) -> RoleManages {
        match self {
            Manages::Descendants => RoleManages::Descendants,
            Manages::Project => RoleManages::Project,
            Manages::Fleet => RoleManages::Fleet,
        }
    }

    pub fn from_proto(m: RoleManages) -> Manages {
        match m {
            RoleManages::Descendants => Manages::Descendants,
            RoleManages::Project => Manages::Project,
            RoleManages::Fleet => Manages::Fleet,
        }
    }
}

/// Who may spawn the role (0130 §4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SpawnableBy {
    #[default]
    Any,
    /// `"user"` and role names.
    Only(Vec<String>),
}

impl SpawnableBy {
    /// As the proto has it: `["any"]` for any.
    pub fn to_list(&self) -> Vec<String> {
        match self {
            SpawnableBy::Any => vec!["any".into()],
            SpawnableBy::Only(l) => l.clone(),
        }
    }
}

/// A role as written: nothing substituted, `~` not expanded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    /// The display name: a preset's or built-in's; the name for files.
    pub title: String,
    pub description: String,
    pub program: Vec<String>,
    /// `instructions`, as written.
    pub instructions_file: Option<String>,
    /// `instructions` or `instructions_text` is set.
    pub has_instructions: bool,
    pub cwd: Option<String>,
    pub worktree: bool,
    pub labels: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    /// `name`: the agent-name pattern.
    pub name_pattern: Option<String>,
    pub vars: Vec<String>,
    pub spawnable_by: SpawnableBy,
    pub manages: Manages,
    /// `models` (ADR 0170): the models the role may run, the first the
    /// default. Empty: the role takes no model.
    pub models: Vec<String>,
    /// `ends_on_done` (ADR 0175): fleetd stops the agent once it reports
    /// done or error.
    pub ends_on_done: bool,
}

/// Whether an agent's role snapshot sets `ends_on_done` (ADR 0175): its
/// agent is stopped once it reports done or error. A snapshot stored before
/// the key existed reads as false.
pub fn ends_on_done(snapshot: &RoleSnapshot) -> bool {
    snapshot
        .role
        .as_ref()
        .and_then(|r| r.spec.as_ref())
        .is_some_and(|s| s.ends_on_done)
}

/// One role from one source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    pub source: Source,
    /// For [`Source::Module`]: the module that ships it.
    pub module: Option<String>,
    /// The role file; `None` for built-ins and presets.
    pub path: Option<PathBuf>,
    /// Partial when `error` is set.
    pub spec: Spec,
    /// The instructions text (from the file or inline), unsubstituted.
    pub instructions: Option<String>,
    /// The load error: not spawnable.
    pub error: Option<String>,
    /// A higher source has the same name: not spawnable.
    pub shadowed_by: Option<Source>,
}

impl Role {
    /// Neither broken nor shadowed.
    pub fn is_usable(&self) -> bool {
        self.error.is_none() && self.shadowed_by.is_none()
    }

    /// The folder the role's file is in: where its `instructions` file is.
    pub fn dir(&self) -> Option<&Path> {
        self.path.as_deref().and_then(Path::parent)
    }

    pub fn to_proto(&self) -> RoleInfo {
        let s = &self.spec;
        RoleInfo {
            spec: Some(RoleSpec {
                name: self.name.clone(),
                title: s.title.clone(),
                description: s.description.clone(),
                program: s.program.clone(),
                instructions_file: s.instructions_file.clone().unwrap_or_default(),
                has_instructions: s.has_instructions,
                cwd: s.cwd.clone().unwrap_or_default(),
                worktree: s.worktree,
                labels: s.labels.clone().into_iter().collect(),
                env: s.env.clone().into_iter().collect(),
                name_pattern: s.name_pattern.clone().unwrap_or_default(),
                vars: s.vars.clone(),
                spawnable_by: s.spawnable_by.to_list(),
                manages: s.manages.to_proto() as i32,
                models: s.models.clone(),
                ends_on_done: s.ends_on_done,
            }),
            source: self.source.to_proto() as i32,
            path: self
                .path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            error: self.error.clone().unwrap_or_default(),
            shadowed_by: self
                .shadowed_by
                .map_or(RoleSource::Unspecified, Source::to_proto) as i32,
            module: self.module.clone().unwrap_or_default(),
        }
    }
}

/// Where roles are read from.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    /// The daemon's state folder: `roles/` and `config.toml`.
    pub state_dir: &'a Path,
    /// Where project roles are looked up from: the spawn's explicit cwd,
    /// else the client's folder. `None` (or a relative path): no project
    /// roles.
    pub lookup_dir: Option<&'a Path>,
    /// Where built-in programs are looked for ([`program_dirs`]).
    pub program_dirs: &'a [PathBuf],
    /// The enabled modules, by name ([`installed_modules`]), or why the
    /// installed ones are unknown.
    pub modules: Result<&'a [ModuleRoles], &'a str>,
}

/// Every role from every source.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// By source (user, project, built-in, preset, module), then name.
    pub roles: Vec<Role>,
    /// The checkout project roles were read from.
    pub checkout: Option<PathBuf>,
    /// `[gui] presets` is set (the built-ins are off).
    pub presets_in_use: bool,
    /// Problems not tied to one role.
    pub errors: Vec<String>,
}

impl Listing {
    /// The role `name` resolves to: the one not shadowed (it may have a
    /// load error).
    pub fn resolve(&self, name: &str) -> Option<&Role> {
        self.roles
            .iter()
            .find(|r| r.name == name && r.shadowed_by.is_none())
    }

    pub fn to_proto(&self) -> RoleList {
        RoleList {
            roles: self.roles.iter().map(Role::to_proto).collect(),
            checkout: self
                .checkout
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            presets_in_use: self.presets_in_use,
            errors: self.errors.clone(),
        }
    }
}

/// The built-in roles' candidates (0084's preset defaults): name, title
/// and command; offered when the program is found.
const BUILTINS: [(&str, &str, &[&str]); 4] = [
    ("claude", "Claude", &["claude"]),
    (
        "claude-continue",
        "Claude (continue)",
        &["claude", "--continue"],
    ),
    ("codex", "Codex", &["codex"]),
    ("omp", "omp", &["omp"]),
];

/// Where built-in programs are looked for: `path_var`'s folders, then the
/// folders agents are usually installed in (0084).
pub fn program_dirs(path_var: &std::ffi::OsStr, home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(path_var)
        .filter(|d| d.is_absolute())
        .collect();
    for extra in [
        home.join(".local/bin"),
        home.join(".claude/local"),
        home.join(".bun/bin"),
        home.join(".cargo/bin"),
        home.join(".npm-global/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ] {
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    dirs
}

/// The checkout holding `dir`: the nearest folder at or above it with a
/// `.git` entry (a folder, or a linked worktree's file).
pub fn find_checkout(fs: &dyn RoleFs, dir: &Path) -> Option<PathBuf> {
    if !dir.is_absolute() {
        return None;
    }
    dir.ancestors()
        .take(MAX_DEPTH)
        .find(|d| fs.exists(&d.join(".git")))
        .map(Path::to_path_buf)
}

/// The user's roles folder.
pub fn user_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("roles")
}

/// A checkout's project roles folder.
pub fn project_dir(checkout: &Path) -> PathBuf {
    checkout.join(".fleet").join("roles")
}

/// Every role from every source, checked, with shadowing marked.
pub fn list(fs: &dyn RoleFs, ctx: &Context) -> Listing {
    let mut out = Listing::default();
    let user = user_dir(ctx.state_dir);
    let user_ok = read_dir_roles(fs, &user, &user, Source::User, &mut out);
    let presets = read_presets(fs, ctx.state_dir, &mut out);
    if !out.presets_in_use {
        read_builtins(fs, ctx.program_dirs, &mut out);
    }
    out.roles.extend(presets);
    let modules_ok = modules::read(ctx.modules, &mut out);
    if let Some(checkout) = ctx.lookup_dir.and_then(|d| find_checkout(fs, d)) {
        if user_ok && modules_ok {
            // Confined to the checkout: `.fleet/roles` may not link out.
            read_dir_roles(
                fs,
                &project_dir(&checkout),
                &checkout,
                Source::Project,
                &mut out,
            );
        } else {
            // Fail closed: with the user's or a module's roles unknown, a
            // project role could take one of their names.
            let what = if user_ok {
                "a module's roles"
            } else {
                "the user roles folder"
            };
            out.errors
                .push(format!("project roles not read: {what} could not be read"));
        }
        out.checkout = Some(checkout);
    }
    mark_shadowed(&mut out.roles);
    out.roles
        .sort_by(|a, b| (a.source, &a.name).cmp(&(b.source, &b.name)));
    out
}

/// The role `name` resolves to from `ctx`, if any (it may have a load
/// error).
pub fn resolve(fs: &dyn RoleFs, ctx: &Context, name: &str) -> Option<Role> {
    list(fs, ctx).resolve(name).cloned()
}

/// Marks every role whose name a higher source (or an earlier entry of the
/// same source, for presets) already has.
fn mark_shadowed(roles: &mut [Role]) {
    let mut winner: BTreeMap<String, (u8, usize)> = BTreeMap::new();
    for (i, r) in roles.iter().enumerate() {
        let rank = r.source.rank();
        winner
            .entry(r.name.clone())
            .and_modify(|w| {
                if rank < w.0 {
                    *w = (rank, i);
                }
            })
            .or_insert((rank, i));
    }
    let sources: Vec<Source> = roles.iter().map(|r| r.source).collect();
    for (i, r) in roles.iter_mut().enumerate() {
        let (_, w) = winner[&r.name];
        if w != i {
            r.shadowed_by = Some(sources[w]);
        }
    }
}

/// The `*.toml` roles of `dir` (a missing folder has none).
///
/// Every file read must be inside `confine`. `false` when the folder is
/// there but could not be read (or has too many entries): its roles are
/// unknown.
fn read_dir_roles(
    fs: &dyn RoleFs,
    dir: &Path,
    confine: &Path,
    source: Source,
    out: &mut Listing,
) -> bool {
    let names = match fs.list(dir, MAX_DIR_ENTRIES) {
        Ok(n) => n,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            out.errors.push(format!("{}: {e}", dir.display()));
            return false;
        }
    };
    if names.len() > MAX_DIR_ENTRIES {
        out.errors.push(format!(
            "{}: more than {MAX_DIR_ENTRIES} entries; its roles are skipped",
            dir.display()
        ));
        return false;
    }
    let mut stems: Vec<&str> = names
        .iter()
        .filter(|n| !n.starts_with('.'))
        .filter_map(|n| n.strip_suffix(".toml"))
        .collect();
    stems.sort_unstable();
    for stem in stems {
        out.roles.push(load_file(fs, dir, confine, stem, source));
    }
    true
}

/// One role file.
fn load_file(fs: &dyn RoleFs, dir: &Path, confine: &Path, name: &str, source: Source) -> Role {
    let path = dir.join(format!("{name}.toml"));
    let mut role = Role {
        name: name.to_owned(),
        source,
        module: None,
        path: Some(path.clone()),
        spec: Spec {
            title: name.to_owned(),
            ..Spec::default()
        },
        instructions: None,
        error: None,
        shadowed_by: None,
    };
    let text = match fs.read(&path, MAX_FILE_BYTES as u64, Some(confine)) {
        Ok(b) if b.len() > MAX_FILE_BYTES => {
            role.error = Some(format!("role file is over {} KiB", MAX_FILE_BYTES / 1024));
            return role;
        }
        Ok(b) => match String::from_utf8(b) {
            Ok(t) => t,
            Err(_) => {
                role.error = Some("role file is not UTF-8".into());
                return role;
            }
        },
        Err(e) => {
            role.error = Some(format!("cannot read the role file: {e}"));
            return role;
        }
    };
    // Instructions stay in the role file's folder, links or not.
    let read = |file: &str| fs.read(&dir.join(file), MAX_INSTRUCTIONS_BYTES as u64, Some(dir));
    let parsed = check::parse_role(name, source, &text, &read);
    role.spec = parsed.spec;
    role.instructions = parsed.instructions;
    role.error = parsed.error;
    role
}

/// The built-ins whose program is found.
fn read_builtins(fs: &dyn RoleFs, dirs: &[PathBuf], out: &mut Listing) {
    for (name, title, command) in BUILTINS {
        if dirs.iter().any(|d| fs.is_file(&d.join(command[0]))) {
            out.roles.push(Role {
                name: name.to_owned(),
                source: Source::Builtin,
                module: None,
                path: None,
                spec: Spec {
                    title: title.to_owned(),
                    program: command.iter().map(|w| (*w).to_owned()).collect(),
                    ..Spec::default()
                },
                instructions: None,
                error: None,
                shadowed_by: None,
            });
        }
    }
}

/// `[[gui.presets]]` as roles. Sets `presets_in_use` when the key is
/// there, even when it is broken: the user meant to replace the built-ins.
fn read_presets(fs: &dyn RoleFs, state_dir: &Path, out: &mut Listing) -> Vec<Role> {
    let path = state_dir.join("config.toml");
    // The user's own file: a dotfiles symlink is fine.
    let text = match fs.read(&path, MAX_CONFIG_BYTES as u64, None) {
        Ok(b) if b.len() > MAX_CONFIG_BYTES => {
            out.errors.push(format!(
                "config.toml is over {} KiB; presets not read",
                MAX_CONFIG_BYTES / 1024
            ));
            return Vec::new();
        }
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            out.errors
                .push(format!("cannot read config.toml: {e}; presets not read"));
            return Vec::new();
        }
    };
    let table = match text.parse::<Table>() {
        Ok(t) => t,
        Err(e) => {
            out.errors.push(format!(
                "config.toml: {}; presets not read",
                e.message().trim()
            ));
            return Vec::new();
        }
    };
    let Some(presets) = table.get("gui").and_then(|g| g.get("presets")) else {
        return Vec::new();
    };
    out.presets_in_use = true;
    let Some(items) = presets.as_array() else {
        out.errors
            .push("config.toml: gui.presets must be an array of tables".into());
        return Vec::new();
    };
    let mut roles: Vec<Role> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let (name, parsed) = check::parse_preset(item);
        let name = name.unwrap_or_else(|| format!("preset-{}", i + 1));
        let mut error = parsed.error;
        if error.is_none() && roles.iter().any(|r| r.name == name) {
            error = Some(format!("another preset is also named {name:?}"));
        }
        roles.push(Role {
            name,
            source: Source::Preset,
            module: None,
            path: None,
            spec: parsed.spec,
            instructions: None,
            error,
            shadowed_by: None,
        });
    }
    roles
}
