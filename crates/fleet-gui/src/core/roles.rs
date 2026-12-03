//! Roles in the GUI (ADR 0130, 0131, 0135; the M4b spec §7): the list
//! model built from the daemon's `RoleList` (grouping, the usable filter,
//! titles, var fields), the New agent sheet's prefill, the `SpawnRole`
//! requests the sheet and the split chooser send, and Save as role's field
//! model. gpui-free.
//!
//! The daemon resolves roles. The GUI's own presets (ADR 0084:
//! `[[gui.presets]]`, else the agents found on `PATH`) are only the
//! fallback for a daemon from before roles, which answers `ListRoles` with
//! "empty request" ([`Roles::fallback`]); those start as plain spawns.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use fleet_client::names::{ANIMALS, NAME_LABEL, default_name, task_word};
use fleet_proto::{
    AgentInfo, RoleInfo, RoleList, RoleManages, RoleSnapshot, RoleSource, RoleSpec, SaveRole,
    SpawnRole,
};
use serde::Deserialize;

use super::labels::read_only;
use super::sidebar::tilde;
use super::spawn::SpawnRequest;
use super::target::Target;

/// How many roles the split chooser lists (keys 4 to 9).
pub const CHOOSER_ROLES: usize = 6;

/// The label fleetd sets to the role an agent was spawned with.
pub const ROLE_LABEL: &str = "fleet.role";

/// A role as the GUI shows it: one `RoleInfo` from the daemon, or one of
/// the GUI's own presets (an old daemon).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Role {
    pub spec: RoleSpec,
    pub source: RoleSource,
    /// For a module's role: the module (ADR 0186).
    pub module: String,
    /// The role file; empty for built-ins and presets.
    pub path: String,
    /// A load error: listed, never offered.
    pub error: Option<String>,
    /// A role of a higher source has the same name.
    pub shadowed_by: Option<RoleSource>,
    /// One of the GUI's own presets (the daemon is too old for roles): it
    /// starts as a plain spawn of its command.
    pub local: bool,
}

/// The source name as Settings and the sheet's hover say it.
pub fn source_name(source: RoleSource) -> &'static str {
    match source {
        RoleSource::RoleUser => "user",
        RoleSource::RoleProject => "project",
        RoleSource::RoleBuiltin => "built-in",
        RoleSource::RolePreset => "preset",
        RoleSource::RoleModule => "module",
        RoleSource::Unspecified => "unknown",
    }
}

impl Role {
    pub fn from_info(info: RoleInfo) -> Role {
        let source = info.source();
        let shadowed_by = match info.shadowed_by() {
            RoleSource::Unspecified => None,
            s => Some(s),
        };
        Role {
            spec: info.spec.unwrap_or_default(),
            source,
            module: info.module,
            path: info.path,
            error: (!info.error.is_empty()).then_some(info.error),
            shadowed_by,
            local: false,
        }
    }

    /// One of the GUI's presets, as a role (the old-daemon fallback).
    pub fn from_preset(p: &Preset) -> Role {
        let name = slug(&p.name).unwrap_or_else(|| p.name.clone());
        Role {
            spec: RoleSpec {
                name,
                title: p.name.clone(),
                program: p.command.clone(),
                labels: p
                    .labels
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                spawnable_by: vec!["any".to_owned()],
                ..Default::default()
            },
            source: RoleSource::RolePreset,
            local: true,
            ..Default::default()
        }
    }

    /// The name: what `SpawnRole.role` and `fleet.role` carry.
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    /// The display name: a preset's or built-in's title, else the name.
    pub fn title(&self) -> &str {
        if self.spec.title.is_empty() {
            &self.spec.name
        } else {
            &self.spec.title
        }
    }

    /// It can be started: it loaded, nothing shadows it, and it has a
    /// program.
    pub fn usable(&self) -> bool {
        self.error.is_none()
            && self.shadowed_by.is_none()
            && self
                .spec
                .program
                .first()
                .is_some_and(|w| !w.trim().is_empty())
    }

    pub fn vars(&self) -> &[String] {
        &self.spec.vars
    }

    /// Its title in the split chooser: `Coder…` when it has vars (the
    /// sheet asks for them), else the title.
    pub fn chooser_title(&self) -> String {
        if self.spec.vars.is_empty() {
            self.title().to_owned()
        } else {
            format!("{}…", self.title())
        }
    }

    /// The program and its arguments, shell-quoted.
    pub fn command_line(&self) -> String {
        shell_words::join(&self.spec.program)
    }

    /// The sheet's read-only line for a selected role: `claude ·
    /// instructions · ~/src`.
    pub fn summary(&self, home: &Path) -> String {
        let mut parts = vec![self.command_line()];
        if self.spec.has_instructions {
            parts.push("instructions".to_owned());
        }
        if !self.spec.cwd.is_empty() {
            parts.push(tilde(&self.spec.cwd, home));
        }
        if self.spec.worktree {
            parts.push("new worktree".to_owned());
        }
        parts.join(" · ")
    }

    /// The hover text of its button: the description and the source.
    pub fn tooltip(&self) -> String {
        let source = match source_name(self.source) {
            s if self.module.is_empty() => s.to_owned(),
            s => format!("{s} {}", self.module),
        };
        if self.spec.description.is_empty() {
            format!("{source} role")
        } else {
            format!("{} ({source} role)", self.spec.description)
        }
    }

    /// `manages = "fleet"`: an overseer.
    pub fn manages_fleet(&self) -> bool {
        self.spec.manages() == RoleManages::Fleet
    }

    /// `spawnable_by` as Settings shows it: `any`, or the names.
    pub fn spawnable_text(&self) -> String {
        if self.spec.spawnable_by.is_empty() {
            "any".to_owned()
        } else {
            self.spec.spawnable_by.join(", ")
        }
    }

    /// Its labels as the sheet's Labels field shows them.
    pub fn labels_text(&self) -> String {
        labels_text(self.spec.labels.iter())
    }
}

/// A Settings › Roles group, in the order they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    User,
    Project,
    Builtin,
    Preset,
    Module,
}

impl Group {
    pub fn of(source: RoleSource) -> Group {
        match source {
            RoleSource::RoleUser | RoleSource::Unspecified => Group::User,
            RoleSource::RoleProject => Group::Project,
            RoleSource::RoleBuiltin => Group::Builtin,
            RoleSource::RolePreset => Group::Preset,
            RoleSource::RoleModule => Group::Module,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Group::User => "User",
            Group::Project => "Project",
            Group::Builtin => "Built-in",
            Group::Preset => "Presets",
            Group::Module => "Modules",
        }
    }
}

/// Settings' note under the Presets group.
pub const PRESETS_NOTE: &str = "[[gui.presets]] is read as roles; move them to ~/.fleet/roles/";

/// The roles of one target, as last listed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roles {
    /// By source, then name (the daemon's order).
    pub roles: Vec<Role>,
    /// The checkout project roles were read from; empty when none.
    pub checkout: String,
    /// `[gui] presets` is set in the daemon's config.toml.
    pub presets_in_use: bool,
    /// Problems not tied to one role.
    pub errors: Vec<String>,
    /// The daemon is too old for roles: these are the GUI's presets.
    pub fallback: bool,
    /// Why these are not the daemon's roles (the list failed), shown in
    /// the sheet and Settings.
    pub note: Option<String>,
}

impl Roles {
    pub fn from_list(list: RoleList) -> Roles {
        Roles {
            roles: list.roles.into_iter().map(Role::from_info).collect(),
            checkout: list.checkout,
            presets_in_use: list.presets_in_use,
            errors: list.errors,
            fallback: false,
            note: None,
        }
    }

    /// An old daemon: the GUI's own presets (already [`usable`]-filtered),
    /// started as plain spawns.
    pub fn fallback(presets: &[Preset]) -> Roles {
        Roles {
            roles: presets.iter().map(Role::from_preset).collect(),
            fallback: true,
            ..Roles::default()
        }
    }

    /// `ListRoles` failed (not an old daemon): the GUI's own presets, as
    /// for an old daemon, with a note saying why.
    pub fn unlisted(presets: &[Preset], error: &str) -> Roles {
        Roles {
            note: Some(format!(
                "cannot list the roles ({error}); showing the GUI's presets"
            )),
            ..Roles::fallback(presets)
        }
    }

    /// The roles that can be started, in the listing's order: the sheet's
    /// buttons, the chooser's rows and the palette's entries.
    pub fn usable(&self) -> Vec<&Role> {
        self.roles.iter().filter(|r| r.usable()).collect()
    }

    /// The usable role named `name`.
    pub fn get(&self, name: &str) -> Option<&Role> {
        self.roles.iter().find(|r| r.usable() && r.name() == name)
    }

    /// Every role (errors and shadowed ones too) by [`Group`], the empty
    /// groups left out.
    pub fn groups(&self) -> Vec<(Group, Vec<&Role>)> {
        let mut out: Vec<(Group, Vec<&Role>)> = Vec::new();
        for r in &self.roles {
            let g = Group::of(r.source);
            match out.iter_mut().find(|(have, _)| *have == g) {
                Some((_, rows)) => rows.push(r),
                None => out.push((g, vec![r])),
            }
        }
        out.sort_by_key(|(g, _)| *g);
        out
    }

    /// How many roles failed to load.
    pub fn error_count(&self) -> usize {
        self.roles.iter().filter(|r| r.error.is_some()).count()
    }

    /// The sheet's note when some roles failed to load.
    pub fn errors_note(&self) -> Option<String> {
        match self.error_count() {
            0 => None,
            1 => Some("1 role has errors · Settings".to_owned()),
            n => Some(format!("{n} roles have errors · Settings")),
        }
    }
}

/// A role to select when the New agent sheet opens: from the palette, the
/// split chooser (a role with vars), or Duplicate of a role's agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RolePrefill {
    pub name: String,
    pub vars: BTreeMap<String, String>,
    pub prompt: String,
    /// The model asked for (a Duplicate: the snapshot's); empty: the
    /// role's default.
    pub model: String,
    /// Extra labels, on top of the role's.
    pub labels: String,
    /// The caret goes to the first var field (the split chooser).
    pub focus_var: bool,
}

/// What the role part of the New agent sheet holds: the selected role, one
/// value per var in the role's order, and the model asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoleSelection {
    pub role: Role,
    pub values: Vec<String>,
    /// The model picked (or a Duplicate's); empty: none, the default. It is
    /// kept while a newer definition does not list it, see
    /// [`RoleSelection::model`].
    pub asked_model: String,
}

impl RoleSelection {
    pub fn new(role: Role, given: &BTreeMap<String, String>) -> RoleSelection {
        let values = role
            .vars()
            .iter()
            .map(|v| given.get(v).cloned().unwrap_or_default())
            .collect();
        RoleSelection {
            role,
            values,
            asked_model: String::new(),
        }
    }

    /// The model the spawn asks for (ADR 0177): the asked one if the role
    /// lists it, else the role's first; empty for a role without models.
    pub fn model(&self) -> &str {
        let models = &self.role.spec.models;
        models
            .iter()
            .find(|m| **m == self.asked_model)
            .or_else(|| models.first())
            .map_or("", String::as_str)
    }

    /// The sheet's note when the asked model is not the role's any more.
    pub fn model_note(&self) -> Option<String> {
        let asked = &self.asked_model;
        if asked.is_empty() || self.role.spec.models.contains(asked) {
            return None;
        }
        let role = self.role.name();
        Some(match self.model() {
            "" => format!("role {role:?} no longer offers model {asked} (it lists no models)"),
            now => format!("{asked} is no longer in role {role:?}'s models; {now} is selected"),
        })
    }

    /// Every var has a value: Spawn is enabled.
    pub fn complete(&self) -> bool {
        self.values.iter().all(|v| !v.trim().is_empty())
    }

    /// The first var without a value.
    pub fn missing(&self) -> Option<&str> {
        self.role
            .vars()
            .iter()
            .zip(&self.values)
            .find(|(_, v)| v.trim().is_empty())
            .map(|(k, _)| k.as_str())
    }

    pub fn vars(&self) -> BTreeMap<String, String> {
        self.role
            .vars()
            .iter()
            .cloned()
            .zip(self.values.iter().map(|v| v.trim().to_owned()))
            .collect()
    }
}

/// The New agent sheet's fields for a role spawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoleSheetFields<'a> {
    /// The Directory field: an explicit cwd when not blank.
    pub dir: &'a str,
    /// Where project roles were looked up when the field is blank (the
    /// recent folder).
    pub lookup_dir: &'a str,
    /// The Name field: blank leaves it to the role's pattern, else a name
    /// the daemon generates.
    pub name: &'a str,
    pub labels: HashMap<String, String>,
    pub prompt: &'a str,
    /// "New worktree" and its Branch and Base.
    pub worktree: Option<(String, String)>,
}

/// The sheet's `SpawnRole` (its size is the pane's, set when sent).
pub fn sheet_request(sel: &RoleSelection, f: RoleSheetFields<'_>) -> Result<SpawnRole, String> {
    if let Some(var) = sel.missing() {
        return Err(format!("fill in {var}"));
    }
    let dir = f.dir.trim();
    let mut labels = f.labels;
    labels.retain(|k, _| !read_only(k));
    let (new_worktree, worktree_branch, worktree_base) = match f.worktree {
        Some((branch, base)) => (true, branch, base),
        None => (false, String::new(), String::new()),
    };
    Ok(SpawnRole {
        role: sel.role.name().to_owned(),
        vars: sel.vars().into_iter().collect(),
        cwd: dir.to_owned(),
        from_dir: if dir.is_empty() {
            f.lookup_dir.trim().to_owned()
        } else {
            dir.to_owned()
        },
        name: f.name.trim().to_owned(),
        labels,
        prompt: f.prompt.trim().to_owned(),
        model: sel.model().to_owned(),
        attach: true,
        new_worktree,
        worktree_base,
        worktree_branch,
        ..Default::default()
    })
}

/// What a split chooser row for a role does.
#[derive(Clone, Debug, PartialEq)]
pub enum ChooserStart {
    /// No vars: started at once in the chooser's folder.
    Spawn(SpawnRole),
    /// One of the GUI's presets (an old daemon): a plain spawn.
    Plain(SpawnRequest),
    /// It has vars: the New agent sheet with it selected, the caret in its
    /// first var field.
    Sheet(RolePrefill),
}

/// The split chooser's choice of `role` in `dir` (user's answer 3).
pub fn chooser_start(role: &Role, dir: &str, taken: &[&str]) -> Option<ChooserStart> {
    if role.local {
        let p = Preset {
            name: role.title().to_owned(),
            command: role.spec.program.clone(),
            labels: role
                .spec
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        return preset_request(&p, dir.to_owned(), taken).map(ChooserStart::Plain);
    }
    if !role.vars().is_empty() {
        return Some(ChooserStart::Sheet(RolePrefill {
            name: role.name().to_owned(),
            focus_var: true,
            ..Default::default()
        }));
    }
    Some(ChooserStart::Spawn(SpawnRole {
        role: role.name().to_owned(),
        cwd: dir.to_owned(),
        from_dir: dir.to_owned(),
        attach: true,
        ..Default::default()
    }))
}

/// The role an agent was spawned with (its `fleet.role`).
pub fn role_of(info: &AgentInfo) -> Option<&str> {
    info.labels
        .get(ROLE_LABEL)
        .map(String::as_str)
        .filter(|r| !r.is_empty())
}

/// Checks a role name as the daemon does: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`,
/// not `user` or `any`.
pub fn check_role_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !first_ok || !rest_ok || name.len() > 64 {
        return Err(
            "a role name is 1 to 64 letters, digits, '.', '_' or '-', starting with a letter or digit"
                .to_owned(),
        );
    }
    if name == "user" || name == "any" {
        return Err(format!("{name:?} is reserved"));
    }
    Ok(())
}

/// A preset's role name, as the daemon makes it: lowercase letters and
/// digits, other runs as one `-` (`Claude (continue)` → `claude-continue`).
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

/// Save as role's suggested name for an agent: its name with the animal
/// suffix dropped (`build-otter` → `build`), else its task word, made a
/// role name.
pub fn role_name_for(info: &AgentInfo) -> String {
    let base = match info.labels.get(NAME_LABEL).filter(|n| !n.is_empty()) {
        Some(name) => match name.rsplit_once('-') {
            Some((word, animal)) if !word.is_empty() && ANIMALS.contains(&animal) => {
                word.to_owned()
            }
            _ => name.clone(),
        },
        None => task_word(&info.program, &info.args, &info.cwd),
    };
    let mut out = String::new();
    for c in base.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_end_matches('-')
        .chars()
        .take(64)
        .collect();
    match out.as_str() {
        "" => "role".to_owned(),
        "user" | "any" => format!("{out}-role"),
        _ => out,
    }
}

/// Save as role…'s fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SaveDraft {
    pub name: String,
    pub description: String,
    /// The program and its arguments, shell-quoted.
    pub command: String,
    /// The role's instructions (multi-line).
    pub instructions: String,
    /// The folder "Use this folder" sets as the role's `cwd`.
    pub folder: String,
    pub use_folder: bool,
    /// `k=v, k=v`, without `name` and `fleet.*`.
    pub labels: String,
    /// The role's models, comma-separated, the default first. The sheet
    /// shows the field when [`SaveDraft::has_models`].
    pub models: String,
    /// A copy of a role's snapshot: the fields the sheet does not show
    /// (env, worktree, spawnable_by, manages) are kept from it.
    pub base: Option<RoleSpec>,
}

impl SaveDraft {
    /// A running agent: its command, folder and labels. A first prompt
    /// sits somewhere in its argv; which argument it was is not guessed,
    /// so the instructions start empty. An agent with a role is
    /// prefilled from its snapshot instead ([`SaveDraft::from_snapshot`]).
    pub fn from_agent(info: &AgentInfo) -> SaveDraft {
        let mut words = vec![info.program.clone()];
        words.extend(info.args.iter().cloned());
        SaveDraft {
            name: role_name_for(info),
            command: shell_words::join(&words),
            folder: info.cwd.clone(),
            labels: labels_text(info.labels.iter()),
            ..Default::default()
        }
    }

    /// An agent with a role: the definition it was spawned with, under
    /// `<role>-copy`. Its instructions are the text as passed (vars
    /// substituted), so the copy declares no vars and no name pattern.
    ///
    /// A user role's `cwd` must be absolute or `~/…`: a project role's
    /// checkout-relative `cwd` is made absolute from its file's checkout
    /// (`<checkout>/.fleet/roles/x.toml`). When that cannot be told, the
    /// folder is the agent's (`agent_cwd`), left unticked.
    pub fn from_snapshot(snap: &RoleSnapshot, agent_cwd: &str) -> SaveDraft {
        let info = snap.role.clone().unwrap_or_default();
        let spec = info.spec.clone().unwrap_or_default();
        let mut labels: BTreeMap<String, String> = spec
            .labels
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        labels.extend(
            snap.extra_labels
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        );
        let usable = |d: &str| d.starts_with('/') || d == "~" || d.starts_with("~/");
        let folder = if !snap.explicit_cwd.is_empty() {
            Some(snap.explicit_cwd.clone())
        } else if spec.cwd.is_empty() || usable(&spec.cwd) {
            Some(spec.cwd.clone())
        } else {
            // Relative: to the checkout of the role's file.
            Path::new(&info.path)
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .filter(|c| c.is_absolute() && info.source() == RoleSource::RoleProject)
                .map(|c| c.join(&spec.cwd).to_string_lossy().into_owned())
        };
        let (folder, use_folder) = match folder {
            Some(f) if f.is_empty() => (agent_cwd.to_owned(), false),
            Some(f) if usable(&f) => (f, true),
            _ => (agent_cwd.to_owned(), false),
        };
        let name: String = format!("{}-copy", spec.name).chars().take(64).collect();
        SaveDraft {
            name,
            description: spec.description.clone(),
            command: shell_words::join(&spec.program),
            instructions: snap.instructions.clone(),
            use_folder,
            folder,
            labels: labels_text(labels.iter()),
            models: spec.models.join(", "),
            base: Some(spec),
        }
    }

    /// The New agent sheet's fields: its command, prompt (as the
    /// instructions), folder and labels.
    pub fn from_sheet(
        command: &str,
        prompt: &str,
        dir: &str,
        labels: &str,
        name: &str,
    ) -> SaveDraft {
        let fallback = || {
            let words = shell_words::split(command).unwrap_or_default();
            let (program, args) = words.split_first().map_or(("", &[][..]), |(p, a)| (p, a));
            task_word(program, args, dir)
        };
        let base = if name.trim().is_empty() {
            fallback()
        } else {
            name.trim().to_owned()
        };
        let info = AgentInfo {
            labels: HashMap::from([(NAME_LABEL.to_owned(), base)]),
            ..Default::default()
        };
        SaveDraft {
            name: role_name_for(&info),
            command: command.trim().to_owned(),
            instructions: prompt.trim().to_owned(),
            folder: dir.trim().to_owned(),
            labels: labels.trim().to_owned(),
            ..Default::default()
        }
    }

    /// The base role lists models: they are copied, so the user sees them
    /// and can clear them (a program without a model flag takes none).
    pub fn has_models(&self) -> bool {
        self.base.as_ref().is_some_and(|b| !b.models.is_empty())
    }

    /// The `SaveRole` request, checked as far as the GUI can (the daemon
    /// checks the rest before it writes).
    pub fn request(&self, replace: bool) -> Result<SaveRole, String> {
        let name = self.name.trim();
        check_role_name(name)?;
        let program = shell_words::split(&self.command)
            .map_err(|e| format!("cannot parse the command: {e}"))?;
        if program.is_empty() {
            return Err("enter a command".to_owned());
        }
        let labels = super::spawn::parse_label_list(&self.labels)?;
        let base = self.base.clone().unwrap_or_default();
        let spec = RoleSpec {
            name: name.to_owned(),
            title: String::new(),
            description: self.description.trim().to_owned(),
            program,
            instructions_file: String::new(),
            has_instructions: !self.instructions.trim().is_empty(),
            cwd: if self.use_folder {
                self.folder.trim().to_owned()
            } else {
                String::new()
            },
            labels: labels.into_iter().filter(|(k, _)| !read_only(k)).collect(),
            name_pattern: String::new(),
            vars: Vec::new(),
            models: self
                .models
                .split([',', ' '])
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .collect(),
            ..base
        };
        Ok(SaveRole {
            spec: Some(spec),
            instructions: self.instructions.trim_end().to_owned(),
            replace,
        })
    }
}

/// A `SaveRole` refused because the name is taken: the sheet asks
/// "Replace?".
pub fn is_exists_error(message: &str) -> bool {
    message.starts_with("role \"") && message.ends_with("\" exists")
}

/// A command preset of the GUI's own (`[[gui.presets]]`, ADR 0084): only
/// the fallback for a daemon from before roles.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Preset {
    pub name: String,
    /// Program and arguments, as `default_command`.
    pub command: Vec<String>,
    /// Labels set on the agent; never `name` (the spawn generates one).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl Preset {
    fn new(name: &str, command: &[&str]) -> Preset {
        Preset {
            name: name.to_owned(),
            command: command.iter().map(|w| (*w).to_owned()).collect(),
            labels: BTreeMap::new(),
        }
    }

    /// The command as the sheet's Command field shows it (shell quoting).
    pub fn command_line(&self) -> String {
        shell_words::join(&self.command)
    }

    /// The labels as the sheet's Labels field shows them.
    pub fn labels_text(&self) -> String {
        labels_text(self.labels.iter())
    }
}

/// The default presets' candidates: a name and a command whose program
/// must be found for it to be offered.
const CANDIDATES: [(&str, &[&str]); 4] = [
    ("Claude", &["claude"]),
    ("Claude (continue)", &["claude", "--continue"]),
    ("Codex", &["codex"]),
    ("omp", &["omp"]),
];

/// The default presets: each candidate whose program `found` says is
/// there, in order.
pub fn default_presets(found: impl Fn(&str) -> bool) -> Vec<Preset> {
    CANDIDATES
        .iter()
        .filter(|(_, command)| found(command[0]))
        .map(|(name, command)| Preset::new(name, command))
        .collect()
}

/// Where a program is looked for: `PATH`, then the folders agents are
/// usually installed in, which an app started from the Finder (with the
/// system's short `PATH`) would miss.
pub fn search_dirs(path_var: &OsStr, home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(path_var).collect();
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

/// The presets when the config sets none: locally the candidates found
/// in [`search_dirs`] (a few `stat`s; call it once, off the frame path);
/// on an ssh target, whose `PATH` the GUI cannot see, every candidate.
pub fn detect_presets(target: &Target, path_var: &OsStr, home: &Path) -> Vec<Preset> {
    match target {
        Target::Local => {
            let dirs = search_dirs(path_var, home);
            default_presets(|program| dirs.iter().any(|d| d.join(program).is_file()))
        }
        Target::Ssh { .. } => default_presets(|_| true),
    }
}

/// The presets that can be offered: a name and a command, the first of
/// each name, and no read-only label (`name`, `fleet.*`; the sheet's
/// Labels field refuses them too).
pub fn usable(presets: &[Preset]) -> Vec<Preset> {
    let mut out: Vec<Preset> = Vec::new();
    for p in presets {
        let name = p.name.trim();
        if name.is_empty()
            || p.command.first().is_none_or(|w| w.trim().is_empty())
            || out.iter().any(|o| o.name == name)
        {
            continue;
        }
        let mut p = p.clone();
        p.name = name.to_owned();
        p.labels.retain(|k, _| !read_only(k));
        out.push(p);
    }
    out
}

/// Labels as `k=v, k=v`, sorted, leaving out the name (it has its own
/// field) and the core's `fleet.*` keys.
pub fn labels_text<'a>(labels: impl Iterator<Item = (&'a String, &'a String)>) -> String {
    let mut pairs: Vec<String> = labels
        .filter(|(k, _)| !read_only(k))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    pairs.sort();
    pairs.join(", ")
}

/// The first prompt, appended as the command's last argument (as in
/// `claude "fix the build"`); blank adds nothing.
pub fn append_prompt(args: &mut Vec<String>, prompt: &str) {
    let prompt = prompt.trim();
    if !prompt.is_empty() {
        args.push(prompt.to_owned());
    }
}

/// The command line a generated name is drawn from: the command with
/// the prompt quoted after it, so the prompt's words name the agent.
pub fn name_source(command: &str, prompt: &str) -> String {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        command.to_owned()
    } else {
        format!("{command} {}", shell_words::quote(prompt))
    }
}

/// What the New agent sheet opens with, besides its defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefill {
    /// The Command field; `None`: the default command.
    pub command: Option<String>,
    /// The Directory field, given: a selected role's own folder does not
    /// replace it. `None`: [`Prefill::lookup_dir`], else the default
    /// folder.
    pub dir: Option<String>,
    /// The Directory field as a default (the palette's folder, Settings'
    /// default folder): roles are listed from it, and a selected role's
    /// own folder replaces it.
    pub lookup_dir: Option<String>,
    /// The Labels field.
    pub labels: String,
    /// A role to select once the roles are listed; if it no longer
    /// resolves, the fields above stay, with [`Prefill::note`].
    pub role: Option<RolePrefill>,
}

impl Prefill {
    /// "Edit as command" on a role (and a preset of an old daemon): its
    /// command and labels; the folder stays the default.
    pub fn command_of(role: &Role) -> Prefill {
        Prefill {
            command: Some(role.command_line()),
            labels: role.labels_text(),
            ..Prefill::default()
        }
    }

    /// A role selected (the palette, the split chooser).
    pub fn role(prefill: RolePrefill) -> Prefill {
        Prefill {
            role: Some(prefill),
            ..Prefill::default()
        }
    }

    /// Duplicate Agent: the agent's command, folder and labels. Not its
    /// name: the sheet generates one that no live agent has (ADR 0052),
    /// the agent itself included.
    pub fn duplicate(info: &AgentInfo) -> Prefill {
        let mut words = vec![info.program.clone()];
        words.extend(info.args.iter().cloned());
        Prefill {
            command: Some(shell_words::join(&words)),
            dir: (!info.cwd.is_empty()).then(|| info.cwd.clone()),
            labels: labels_text(info.labels.iter()),
            ..Prefill::default()
        }
    }

    /// Duplicate of an agent with a role: the role selected with the
    /// snapshot's vars, model, prompt and extra labels (its current definition
    /// is used at spawn), over the command prefill of
    /// [`Prefill::duplicate`] for when the role no longer resolves.
    pub fn duplicate_role(info: &AgentInfo, snap: &RoleSnapshot) -> Prefill {
        let name = snap
            .role
            .as_ref()
            .and_then(|r| r.spec.as_ref())
            .map(|s| s.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| role_of(info).map(str::to_owned))
            .unwrap_or_default();
        let mut p = Prefill::duplicate(info);
        if !snap.explicit_cwd.is_empty() {
            p.dir = Some(snap.explicit_cwd.clone());
        }
        p.role = Some(RolePrefill {
            name,
            vars: snap
                .vars
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            prompt: snap.prompt.clone(),
            model: snap.model.clone(),
            labels: labels_text(snap.extra_labels.iter()),
            focus_var: false,
        });
        p
    }

    /// The note when [`Prefill::role`] no longer resolves.
    pub fn note(role: &str) -> String {
        format!("role {role:?} is not available; its agent's command is filled in")
    }
}

/// A preset started straight away (the split chooser, an old daemon): its
/// command and labels in `cwd`, with a generated name unique among
/// `taken`.
pub fn preset_request(p: &Preset, cwd: String, taken: &[&str]) -> Option<SpawnRequest> {
    let (program, args) = p.command.split_first()?;
    let mut labels: HashMap<String, String> = p
        .labels
        .iter()
        .filter(|(k, _)| !read_only(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    labels.insert(
        NAME_LABEL.to_owned(),
        default_name(program, args, &cwd, taken),
    );
    Some(SpawnRequest {
        program: program.clone(),
        args: args.to_vec(),
        cwd,
        labels,
    })
}

#[cfg(test)]
mod tests;
