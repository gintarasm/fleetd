//! The New agent sheet: the daemon's roles as buttons (ADR 0135; a role is
//! selected, its vars get a field each, its models a button each (ADR 0177),
//! and Spawn sends `SpawnRole`; "Edit as command" leaves the role for a
//! plain spawn of its command), a directory (typed, picked from the recent ones, or chosen with
//! the native folder picker for a local daemon), a command, prefilled
//! from `[gui] default_command` and offered from the recent ones, an
//! optional first prompt (the command's last argument), a name
//! (generated from the command and prompt until edited, ADR 0052) and
//! optional labels. When the daemon has `git-worktree.new-agent` and the
//! folder is in a git checkout, a "New worktree" checkbox (remembered per
//! target, ADR 0094) adds Slug, Branch and Base, and the spawn goes
//! through that action instead. With a daemon from before roles, the
//! buttons are the GUI's own presets (ADR 0084), which fill the command.

use std::sync::Arc;

use fleet_client::names::NAME_LABEL;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};

use super::controls::{
    ButtonKind, Tooltip, button, check_box, error_text, field_label, list_row, list_well,
    move_focus, return_is_not_a_click, sheet_card, sheet_title, tab_stop,
};
use super::text_field::TextField;
use super::theme::{Typography, current as theme};
use crate::core::roles::{
    Prefill, Role, RolePrefill, RoleSelection, RoleSheetFields, Roles, SaveDraft, append_prompt,
    name_source, sheet_request,
};
use crate::core::session::AgentRow;
use crate::core::style::{space, text};
use crate::core::target::Target;
use crate::core::worktree::{NewWorktree, in_git_checkout, slug_error, slug_from_name};

use crate::core::spawn::{NameDraft, check_dir, expand_home, parse_label_list};
pub use crate::core::spawn::{SpawnRequest, dir_hint, parse_command};

pub enum SheetEvent {
    /// Spawn `req`; `command` is the Command field as typed (without the
    /// prompt), for the recent commands.
    Spawn {
        req: SpawnRequest,
        command: String,
    },
    /// Spawn `req` in a new worktree of its folder's repository
    /// (`git-worktree.new-agent`, ADR 0094).
    SpawnInWorktree {
        req: SpawnRequest,
        command: String,
        worktree: NewWorktree,
    },
    /// Spawn the selected role (ADR 0135).
    SpawnRole(fleet_proto::SpawnRole),
    /// The folder changed (and was still for a moment): list the roles
    /// again from it (its project roles).
    FolderChanged(String),
    /// Save as role… with the sheet's fields.
    SaveAsRole(Box<SaveDraft>),
    /// "N roles have errors · Settings".
    ShowRoleSettings,
    Cancel,
}

/// The folder is still this long before its project roles are listed.
const FOLDER_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

/// The first task box's height in rows.
const PROMPT_ROWS: usize = 3;

/// Where the keyboard goes when a role is selected.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Caret {
    /// Its first var field (or the prompt without vars).
    Var,
    Prompt,
    /// Where it is (a newer list reselected the role).
    Stay,
}

/// The Directory field's placeholder without a role's folder.
const DIR_PLACEHOLDER: &str = "Directory on the fleetd host";

/// The selected role's fields: one per var, and the Name field (blank
/// leaves the name to the role's pattern or the daemon).
pub(crate) struct RoleFields {
    pub(crate) selection: RoleSelection,
    /// The latest list from the sheet's folder does not have it (a
    /// partly typed path, another checkout): the fields stay, Spawn waits,
    /// and a later list that has it takes it back.
    pub(crate) unavailable: bool,
    pub(crate) vars: Vec<Entity<TextField>>,
    pub(crate) name: Entity<TextField>,
    _observers: Vec<Subscription>,
}

/// The "New worktree" fields.
pub(crate) struct WorktreeFields {
    /// The checkbox.
    pub(crate) on: bool,
    pub(crate) slug: Entity<TextField>,
    pub(crate) branch: Entity<TextField>,
    pub(crate) base: Entity<TextField>,
    /// The slug follows the name until edited.
    slug_edited: bool,
    /// The folder is in a git checkout (or, remote, not known not to be).
    pub(crate) in_checkout: bool,
    /// Local folders are checked for a checkout; remote ones are not.
    local: bool,
    _observers: [Subscription; 2],
}

/// The sheet's directory list: the recent directories for the target,
/// then the other directories of its agents, newest agent first.
pub fn dir_choices(recent: &[String], agents: &[AgentRow]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in recent {
        if !d.is_empty() && !out.contains(d) {
            out.push(d.clone());
        }
    }
    let mut rows: Vec<&AgentRow> = agents.iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.info.created_unix_ms));
    for r in rows {
        if !r.info.cwd.is_empty() && !out.contains(&r.info.cwd) {
            out.push(r.info.cwd.clone());
        }
    }
    out
}

pub struct NewAgentSheet {
    pub(crate) dir: Entity<TextField>,
    pub(crate) command: Entity<TextField>,
    /// The first prompt: appended as the command's last argument.
    pub(crate) prompt: Entity<TextField>,
    pub(crate) name: Entity<TextField>,
    pub(crate) labels: Entity<TextField>,
    /// The Name field's generated text, until the user edits it.
    pub(crate) draft: NameDraft,
    pub(crate) dirs: Vec<String>,
    /// The recent commands, most recent first.
    pub(crate) commands: Vec<String>,
    /// The roles the buttons offer: the list from `asked_dir`.
    pub(crate) roles: Arc<Roles>,
    /// [`ListedRoles::seq`] of `roles` (0: none yet).
    roles_seq: u64,
    /// [`AppState::roles_seq`](super::app_state::AppState) when the sheet
    /// opened: a list above it is fresh, not the cache's.
    opened_seq: u64,
    /// The selected role, if any: Spawn sends `SpawnRole`.
    pub(crate) role: Option<RoleFields>,
    /// A role to select once the roles are listed (palette, chooser,
    /// Duplicate).
    pending_role: Option<RolePrefill>,
    /// A note above the buttons (a role that no longer resolves).
    pub(crate) note: Option<String>,
    /// The Directory field's text as opened: a role's own folder replaces
    /// it while untouched (unless it was given, `dir_explicit`), and
    /// project roles are looked up from it while the field is blank.
    default_dir: String,
    /// The folder was given (Duplicate, the split chooser), not a default:
    /// a selected role's own folder does not replace it.
    dir_explicit: bool,
    /// The folder whose role list the sheet shows (asked for when the
    /// field was last still).
    asked_dir: String,
    /// Asks for the roles of a changed folder once it is still.
    folder_task: Option<gpui::Task<()>>,
    folder_pending: String,
    home: std::path::PathBuf,
    /// Whose folders the Directory field names.
    target: Target,
    /// The native folder picker is offered (local daemon only).
    pub(crate) can_choose: bool,
    /// [`dir_hint`] for the target.
    pub(crate) hint: Option<String>,
    pub(crate) error: Option<String>,
    /// "New worktree", when the daemon offers it.
    pub(crate) worktree: Option<WorktreeFields>,
    _observers: [Subscription; 4],
}

/// What a [`NewAgentSheet`] offers and starts with.
pub struct SheetSetup {
    /// `[gui] default_command`, unless `prefill` names a command.
    pub default_command: Vec<String>,
    /// The directory list; the first is the Directory field's text unless
    /// `prefill` names one.
    pub dirs: Vec<String>,
    pub recent_commands: Vec<String>,
    /// [`AppState::roles_seq`](super::app_state::AppState) now: lists
    /// above it are fresh. The workspace pushes the folder's lists.
    pub roles_seq: u64,
    pub prefill: Prefill,
    /// "New worktree" is offered (the daemon has the action), checked
    /// when `Some(true)` (remembered for the target).
    pub worktree: Option<bool>,
}

impl EventEmitter<SheetEvent> for NewAgentSheet {}

impl NewAgentSheet {
    /// `taken`: the live agents' names, which the generated name avoids.
    pub fn new(
        setup: SheetSetup,
        target: &Target,
        taken: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let SheetSetup {
            default_command,
            dirs,
            recent_commands,
            roles_seq,
            prefill,
            worktree,
        } = setup;
        let dir_explicit = prefill.dir.is_some();
        let first = prefill
            .dir
            .clone()
            .or_else(|| prefill.lookup_dir.clone())
            .unwrap_or_else(|| dirs.first().cloned().unwrap_or_default());
        let command = prefill
            .command
            .clone()
            .unwrap_or_else(|| shell_words::join(&default_command));
        let draft = NameDraft::new(&command, &first, taken);
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let generated = draft.generated().to_owned();
        let generated_name = generated.clone();
        let first_dir = first.clone();
        let default_dir = first.clone();
        let dir = cx.new(|cx| TextField::new(first, DIR_PLACEHOLDER, cx).tab_stop());
        let command = cx.new(|cx| TextField::new(command, "Command", cx).tab_stop());
        let prompt = cx.new(|cx| {
            TextField::multiline(
                String::new(),
                "Optional: the agent's first task, as its last argument",
                PROMPT_ROWS,
                cx,
            )
            .tab_stop()
        });
        let name = cx.new(|cx| TextField::new(generated, "Name", cx).tab_stop());
        let labels = cx.new(|cx| {
            TextField::new(prefill.labels.clone(), "key=value, key=value", cx).tab_stop()
        });
        // A field notifies on every edit (and caret blink): each observer
        // only acts on a text that changed.
        let observers = [
            cx.observe(&command, |this, _, cx| this.inputs_changed(cx)),
            cx.observe(&dir, |this, dir, cx| {
                this.inputs_changed(cx);
                let text = dir.read(cx).text().trim().to_owned();
                let text = if text.is_empty() {
                    this.default_dir.clone()
                } else {
                    text
                };
                this.folder_changed(text, cx);
            }),
            cx.observe(&prompt, |this, _, cx| this.inputs_changed(cx)),
            cx.observe(&name, |this, name, cx| {
                this.draft.field_changed(name.read(cx).text());
            }),
        ];
        let local = *target == Target::Local;
        let worktree = worktree.map(|on| {
            let slug = cx.new(|cx| {
                TextField::new(
                    slug_from_name(&generated_name),
                    "Folder name of the worktree",
                    cx,
                )
                .tab_stop()
            });
            let branch = cx.new(|cx| TextField::new(String::new(), "fleet/<slug>", cx).tab_stop());
            let base =
                cx.new(|cx| TextField::new(String::new(), "The default branch", cx).tab_stop());
            let observers = [
                cx.observe(&slug, |this, slug, cx| {
                    let name = slug_from_name(this.name.read(cx).text());
                    if let Some(w) = &mut this.worktree
                        && slug.read(cx).text() != name
                    {
                        w.slug_edited = true;
                    }
                }),
                cx.observe(&name, |this, name, cx| {
                    let text = slug_from_name(name.read(cx).text());
                    if let Some(w) = &this.worktree
                        && !w.slug_edited
                        && w.slug.read(cx).text() != text
                    {
                        let slug = w.slug.clone();
                        slug.update(cx, |f, cx| f.set_text(text, cx));
                    }
                }),
            ];
            WorktreeFields {
                on,
                slug,
                branch,
                base,
                slug_edited: false,
                in_checkout: !local
                    || in_git_checkout(std::path::Path::new(&expand_home(&first_dir, &home))),
                local,
                _observers: observers,
            }
        });
        NewAgentSheet {
            worktree,
            dir,
            command,
            prompt,
            name,
            labels,
            draft,
            dirs,
            commands: recent_commands,
            roles: Arc::new(Roles::default()),
            roles_seq: 0,
            opened_seq: roles_seq,
            role: None,
            pending_role: prefill.role,
            note: None,
            asked_dir: default_dir.clone(),
            default_dir,
            dir_explicit,
            folder_task: None,
            folder_pending: String::new(),
            home,
            target: target.clone(),
            can_choose: *target == Target::Local,
            hint: dir_hint(target),
            error: None,
            _observers: observers,
        }
    }

    /// The command, prompt or directory changed: the Name field follows,
    /// until the user edits it.
    fn inputs_changed(&mut self, cx: &mut Context<Self>) {
        let command = name_source(self.command.read(cx).text(), self.prompt.read(cx).text());
        let cwd = self.dir.read(cx).text().trim().to_owned();
        if let Some(w) = &mut self.worktree
            && w.local
        {
            let expanded = expand_home(&cwd, &self.home);
            let in_checkout = in_git_checkout(std::path::Path::new(&expanded));
            if in_checkout != w.in_checkout {
                w.in_checkout = in_checkout;
                cx.notify();
            }
        }
        if let Some(name) = self.draft.inputs_changed(&command, &cwd) {
            self.name.update(cx, |f, cx| f.set_text(name, cx));
        }
    }

    /// The selected role says `worktree = true`: "New worktree" is checked
    /// and cannot be unchecked.
    pub fn worktree_locked(&self) -> bool {
        self.selected_role().is_some_and(|r| r.spec.worktree)
    }

    /// The worktree fields include Slug: not for a role, whose worktree
    /// fleetd names after the agent.
    pub fn shows_slug(&self) -> bool {
        self.role.is_none()
    }

    /// "New worktree" is shown and checked: the spawn makes a worktree.
    pub fn in_worktree(&self) -> bool {
        self.worktree
            .as_ref()
            .is_some_and(|w| w.on && w.in_checkout)
    }

    /// Checks or unchecks "New worktree".
    pub fn toggle_worktree(&mut self, cx: &mut Context<Self>) {
        if self.worktree_locked() {
            return;
        }
        if let Some(w) = &mut self.worktree {
            w.on = !w.on;
            cx.notify();
        }
    }

    /// Focus goes to the first var field of the selected role, else the
    /// prompt (a role selected), else the command field.
    pub fn focus(&self, window: &mut Window, cx: &App) {
        match &self.role {
            Some(r) => match r.vars.first() {
                Some(v) => window.focus(v.read(cx).focus_handle()),
                None => window.focus(self.prompt.read(cx).focus_handle()),
            },
            None => window.focus(self.command.read(cx).focus_handle()),
        }
    }

    /// The selected role, if any.
    pub fn selected_role(&self) -> Option<&Role> {
        self.role.as_ref().map(|r| &r.selection.role)
    }

    /// The folder whose role list the sheet shows: the workspace pushes
    /// that folder's lists ([`NewAgentSheet::set_roles`]).
    pub fn roles_dir(&self) -> &str {
        &self.asked_dir
    }

    /// A list of roles from [`NewAgentSheet::roles_dir`] (`seq`: its
    /// [`ListedRoles::seq`]). A selected role takes its new definition;
    /// one the list lacks stays selected but unavailable until a list has
    /// it again. A role waiting to be selected is decided by the first
    /// fresh list (newer than the sheet): selected if it has the role,
    /// else the command prefill stays, with a note.
    pub fn set_roles(
        &mut self,
        roles: Arc<Roles>,
        seq: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if seq == self.roles_seq && Arc::ptr_eq(&roles, &self.roles) {
            return;
        }
        let fresh = seq > self.opened_seq;
        self.roles = roles;
        self.roles_seq = seq;
        if let Some(sel) = self.selected_role().map(|r| r.name().to_owned()) {
            match self.roles.get(&sel).cloned() {
                // The same vars: the new definition, the fields as they are.
                Some(role)
                    if self
                        .selected_role()
                        .is_some_and(|r| r.vars() == role.vars()) =>
                {
                    if let Some(r) = &mut self.role {
                        r.selection.role = role;
                        r.unavailable = false;
                    }
                    self.note = self.role.as_ref().and_then(|r| r.selection.model_note());
                }
                // Other vars: new fields, the values of the same names kept.
                Some(role) => {
                    let keep = self.typed(&role, cx);
                    self.select(role, &keep, Caret::Stay, window, cx);
                }
                None => {
                    if let Some(r) = &mut self.role {
                        r.unavailable = true;
                    }
                    self.note = Some(format!("role {sel:?} is not listed from this folder"));
                }
            }
        }
        // A waiting role (Duplicate, the palette, the chooser) is decided by
        // a list asked for after the sheet opened, never by the cache.
        let found = self
            .pending_role
            .as_ref()
            .filter(|_| fresh)
            .map(|p| self.roles.get(&p.name).cloned());
        match found {
            Some(Some(role)) => {
                let p = self.pending_role.take().unwrap_or_default();
                if role.local {
                    self.apply_command(&role, window, cx);
                } else {
                    // The chooser and the palette: its first var; a
                    // Duplicate (vars filled in): the prompt.
                    let caret = if p.focus_var {
                        Caret::Var
                    } else {
                        Caret::Prompt
                    };
                    self.select(role, &p, caret, window, cx);
                }
            }
            Some(None) => {
                let p = self.pending_role.take().unwrap_or_default();
                self.note = Some(Prefill::note(&p.name));
            }
            None => {}
        }
        cx.notify();
    }

    /// A role button's click: the role is selected (a preset of an old
    /// daemon fills the command instead).
    pub fn click_role(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(role) = self.roles.usable().get(index).map(|r| (*r).clone()) else {
            return;
        };
        if role.local {
            self.apply_command(&role, window, cx);
            return;
        }
        // What was typed stays: the prompt, the extra labels, and the
        // values of vars of the same name.
        let keep = self.typed(&role, cx);
        self.select(role, &keep, Caret::Var, window, cx);
    }

    /// What is typed now, as a prefill for `role`: the prompt, the extra
    /// labels, the selected role's var values and, for that same role, its
    /// model.
    fn typed(&self, role: &Role, cx: &App) -> RolePrefill {
        RolePrefill {
            name: role.name().to_owned(),
            prompt: self.prompt.read(cx).text().to_owned(),
            labels: self.labels.read(cx).text().to_owned(),
            model: self
                .role
                .as_ref()
                .filter(|r| r.selection.role.name() == role.name())
                .map(|r| r.selection.asked_model.clone())
                .unwrap_or_default(),
            vars: self
                .role
                .as_ref()
                .map(|r| r.selection.vars())
                .unwrap_or_default(),
            focus_var: false,
        }
    }

    /// Selects `role` with `p`'s vars, prompt and labels; `caret` says
    /// where the keyboard goes.
    fn select(
        &mut self,
        role: Role,
        p: &RolePrefill,
        caret: Caret,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut selection = RoleSelection::new(role, &p.vars);
        selection.asked_model = p.model.clone();
        self.note = selection.model_note();
        let vars: Vec<Entity<TextField>> = selection
            .role
            .vars()
            .iter()
            .zip(&selection.values)
            .map(|(name, value)| {
                let (name, value) = (name.clone(), value.clone());
                cx.new(|cx| TextField::new(value, &name, cx).tab_stop())
            })
            .collect();
        let pattern = if selection.role.spec.name_pattern.is_empty() {
            "Generated by fleetd".to_owned()
        } else {
            selection.role.spec.name_pattern.clone()
        };
        let name = cx.new(|cx| TextField::new(String::new(), &pattern, cx).tab_stop());
        let observers = vars
            .iter()
            .enumerate()
            .map(|(i, f)| {
                cx.observe(f, move |this, f, cx| {
                    let text = f.read(cx).text().to_owned();
                    if let Some(r) = &mut this.role
                        && r.selection.values.get(i) != Some(&text)
                    {
                        r.selection.values[i] = text;
                        cx.notify();
                    }
                })
            })
            .collect();
        // The role's own folder replaces only a default one: not a folder
        // that was given (Duplicate, the split chooser) or typed.
        let role_dir = selection.role.spec.cwd.clone();
        let dir_text = self.dir.read(cx).text().to_owned();
        if !role_dir.is_empty() && !self.dir_explicit && dir_text == self.default_dir {
            self.dir.update(cx, |f, cx| f.set_text(String::new(), cx));
        }
        let placeholder = if role_dir.is_empty() {
            DIR_PLACEHOLDER.to_owned()
        } else {
            crate::core::sidebar::tilde(&role_dir, &self.home)
        };
        self.dir
            .update(cx, |f, cx| f.set_placeholder(&placeholder, cx));
        let prompt = p.prompt.clone();
        self.prompt.update(cx, |f, cx| f.set_text(prompt, cx));
        let labels = p.labels.clone();
        self.labels.update(cx, |f, cx| f.set_text(labels, cx));
        self.role = Some(RoleFields {
            selection,
            unavailable: false,
            vars,
            name,
            _observers: observers,
        });
        self.error = None;
        match caret {
            Caret::Var => self.focus(window, cx),
            Caret::Prompt => window.focus(self.prompt.read(cx).focus_handle()),
            Caret::Stay => {}
        }
        cx.notify();
    }

    /// A model button's click.
    fn pick_model(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(r) = &mut self.role else {
            return;
        };
        let Some(model) = r.selection.role.spec.models.get(index) else {
            return;
        };
        r.selection.asked_model = model.clone();
        // An unavailable role keeps its note: that is why Spawn waits.
        if !r.unavailable {
            self.note = None;
        }
        cx.notify();
    }

    /// "Edit as command", and a preset of an old daemon: the role's command
    /// and labels fill the fields, the role is left, and Spawn is a plain
    /// spawn (no `fleet.role`).
    pub fn apply_command(&mut self, role: &Role, window: &mut Window, cx: &mut Context<Self>) {
        let fill = Prefill::command_of(role);
        self.leave_role(cx);
        if let Some(command) = fill.command {
            self.command.update(cx, |f, cx| f.set_text(command, cx));
        }
        self.labels.update(cx, |f, cx| f.set_text(fill.labels, cx));
        window.focus(self.prompt.read(cx).focus_handle());
        cx.notify();
    }

    /// "Edit as command" on the selected role.
    pub fn edit_as_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(role) = self.selected_role().cloned() {
            self.apply_command(&role, window, cx);
        }
    }

    /// The role goes; the folder field shows its own placeholder again.
    fn leave_role(&mut self, cx: &mut Context<Self>) {
        if self.role.take().is_some() {
            if self.dir.read(cx).text().is_empty() {
                let dir = self.default_dir.clone();
                self.dir.update(cx, |f, cx| f.set_text(dir, cx));
            }
            self.dir
                .update(cx, |f, cx| f.set_placeholder(DIR_PLACEHOLDER, cx));
        }
    }

    /// Spawn is enabled: no role, or a role listed from this folder with
    /// every var filled in.
    pub fn can_spawn(&self) -> bool {
        self.role
            .as_ref()
            .is_none_or(|r| !r.unavailable && r.selection.complete())
    }

    /// The folder changed: once it is still, ask for its roles (project
    /// roles are the folder's checkout's).
    fn folder_changed(&mut self, dir: String, cx: &mut Context<Self>) {
        if dir == self.asked_dir {
            self.folder_task = None;
            return;
        }
        // The field also notifies for its caret: only a new text restarts
        // the wait.
        if self.folder_task.is_some() && dir == self.folder_pending {
            return;
        }
        self.folder_pending = dir.clone();
        self.folder_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FOLDER_DEBOUNCE).await;
            let _ = this.update(cx, |s, cx| {
                s.folder_task = None;
                s.asked_dir = dir.clone();
                cx.emit(SheetEvent::FolderChanged(dir));
            });
        }));
    }

    /// Where project roles are looked up: the Directory field, else the
    /// folder the sheet opened with.
    pub fn lookup_dir(&self, cx: &App) -> String {
        let dir = self.dir.read(cx).text().trim().to_owned();
        if dir.is_empty() {
            self.default_dir.clone()
        } else {
            dir
        }
    }

    /// Save as role… from the sheet: its command (or the role's), prompt,
    /// folder and labels.
    fn save_as_role(&mut self, cx: &mut Context<Self>) {
        let command = match self.selected_role() {
            Some(r) => r.command_line(),
            None => self.command.read(cx).text().to_owned(),
        };
        let name = match &self.role {
            Some(r) => r.name.read(cx).text().to_owned(),
            None => self.name.read(cx).text().to_owned(),
        };
        let draft = SaveDraft::from_sheet(
            &command,
            self.prompt.read(cx).text(),
            &self.lookup_dir(cx),
            self.labels.read(cx).text(),
            &name,
        );
        cx.emit(SheetEvent::SaveAsRole(Box::new(draft)));
    }

    /// The selected role's `SpawnRole`.
    fn role_request(&self, r: &RoleFields, cx: &App) -> Result<fleet_proto::SpawnRole, String> {
        let labels = parse_label_list(self.labels.read(cx).text())?;
        let name = r.name.read(cx).text().trim().to_owned();
        if !name.is_empty() {
            fleet_client::names::check_name(&name)?;
        }
        let worktree = match &self.worktree {
            Some(w) if self.in_worktree() || r.selection.role.spec.worktree => Some((
                w.branch.read(cx).text().trim().to_owned(),
                w.base.read(cx).text().trim().to_owned(),
            )),
            _ => None,
        };
        if r.unavailable {
            return Err(format!(
                "role {:?} is not listed from this folder",
                r.selection.role.name()
            ));
        }
        // Blank: the role's own folder.
        let mut dir = self.dir.read(cx).text().trim().to_owned();
        if !dir.is_empty() {
            dir = check_dir(&dir, &self.target, &self.home)?;
        }
        // The folder the role was listed from.
        let lookup = self.asked_dir.clone();
        sheet_request(
            &r.selection,
            RoleSheetFields {
                dir: &dir,
                lookup_dir: &lookup,
                name: &name,
                labels,
                prompt: self.prompt.read(cx).text(),
                worktree,
            },
        )
    }

    /// Validates the fields and asks for the spawn.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.role {
            match self.role_request(r, cx) {
                Ok(req) => {
                    self.error = None;
                    cx.emit(SheetEvent::SpawnRole(req));
                }
                Err(e) => {
                    self.error = Some(e);
                    cx.notify();
                }
            }
            return;
        }
        let cwd = match check_dir(self.dir.read(cx).text(), &self.target, &self.home) {
            Ok(cwd) => cwd,
            Err(e) => {
                self.set_error(e, cx);
                return;
            }
        };
        let command = self.command.read(cx).text().to_owned();
        let request = || -> Result<SpawnRequest, String> {
            let (program, mut args) = parse_command(&command)?;
            append_prompt(&mut args, self.prompt.read(cx).text());
            let mut labels = parse_label_list(self.labels.read(cx).text())?;
            let name = self.draft.name(self.name.read(cx).text())?;
            labels.insert(NAME_LABEL.to_owned(), name);
            Ok(SpawnRequest {
                program,
                args,
                cwd: cwd.clone(),
                labels,
            })
        };
        let worktree = match &self.worktree {
            Some(w) if self.in_worktree() => {
                let wt = NewWorktree {
                    slug: w.slug.read(cx).text().trim().to_owned(),
                    branch: w.branch.read(cx).text().trim().to_owned(),
                    base: w.base.read(cx).text().trim().to_owned(),
                };
                if let Some(e) = slug_error(&wt.slug) {
                    self.error = Some(format!("slug: {e}"));
                    cx.notify();
                    return;
                }
                Some(wt)
            }
            _ => None,
        };
        match request() {
            Ok(req) => {
                self.error = None;
                match worktree {
                    Some(worktree) => cx.emit(SheetEvent::SpawnInWorktree {
                        req,
                        command,
                        worktree,
                    }),
                    None => cx.emit(SheetEvent::Spawn { req, command }),
                }
            }
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    /// Shows why the spawn did not start.
    pub fn set_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.error = Some(error);
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(SheetEvent::Cancel);
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        let dir = self.dir.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = dir.update(cx, |f, cx| {
                    f.set_text(path.to_string_lossy().into_owned(), cx);
                });
            }
        })
        .detach();
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if move_focus(ev, window) {
            cx.stop_propagation();
            return;
        }
        match ev.keystroke.key.as_str() {
            "enter" => {
                self.submit(cx);
                cx.stop_propagation();
            }
            "escape" => {
                self.cancel(cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }
}

impl NewAgentSheet {
    /// The "New worktree" checkbox and, while checked, its fields.
    fn render_worktree(
        &self,
        theme: &super::theme::Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let w = self.worktree.as_ref().filter(|w| w.in_checkout)?;
        let locked = self.worktree_locked();
        let on = w.on || locked;
        let role = !self.shows_slug();
        let checkbox = tab_stop(div().id("new-worktree"), theme)
            .debug_selector(|| "new-worktree".to_owned())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::SM))
            .cursor_pointer()
            .type_style(text::CALLOUT)
            .child(check_box(on, theme))
            .child(if locked {
                "New worktree (the role's)"
            } else {
                "New worktree"
            })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_worktree(cx)));
        let field = |label: &'static str, f: &Entity<TextField>| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .gap(px(space::SM - space::XXS))
                .child(field_label(label, theme))
                .child(f.clone())
        };
        let mut col = div().flex().flex_col().gap(px(space::SM)).child(checkbox);
        if on {
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(space::SM))
                    .children((!role).then(|| {
                        field("Slug", &w.slug).debug_selector(|| "worktree-slug".to_owned())
                    }))
                    .child(field("Branch", &w.branch))
                    .child(field("Base", &w.base)),
            );
        }
        Some(col.into_any_element())
    }
}

impl Render for NewAgentSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let mut dir_row = div()
            .flex()
            .flex_row()
            .gap(px(space::SM))
            .child(div().flex_1().child(self.dir.clone()));
        if self.can_choose {
            dir_row = dir_row.child(
                tab_stop(
                    button("choose", "Choose…", &theme, ButtonKind::Secondary, true),
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.choose(cx))),
            );
        }
        let recent = (!self.dirs.is_empty()).then(|| {
            list_well("recent-dirs", 140.0, &theme).children(self.dirs.iter().enumerate().map(
                |(i, d)| {
                    let path = d.clone();
                    list_row(("dir", i), d.clone(), &theme, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            let path = path.clone();
                            this.dir.update(cx, |f, cx| f.set_text(path, cx));
                        },
                    ))
                },
            ))
        });
        // Borrowed, not cloned, each frame (the list is an `Arc`).
        let roles = Arc::clone(&self.roles);
        let buttons = roles.usable();
        let selected = self.selected_role().map(|r| r.name());
        let role_buttons = (!buttons.is_empty()).then(|| {
            div()
                .debug_selector(|| "roles".to_owned())
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(space::XS))
                .children(buttons.iter().enumerate().map(|(i, r)| {
                    let kind = if selected == Some(r.name()) {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    };
                    let tip_roles = Arc::clone(&roles);
                    tab_stop(
                        button(("role", i), r.title().to_owned(), &theme, kind, true),
                        &theme,
                    )
                    .debug_selector(move || format!("role-{i}"))
                    // Made on hover only.
                    .tooltip(move |_, cx| {
                        let text: SharedString = tip_roles
                            .usable()
                            .get(i)
                            .map(|r| r.tooltip())
                            .unwrap_or_default()
                            .into();
                        cx.new(|_| Tooltip {
                            text,
                            shortcut: None,
                            theme,
                        })
                        .into()
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.click_role(i, window, cx);
                    }))
                }))
        });
        let notes = div()
            .flex()
            .flex_col()
            .gap(px(space::XXS))
            .children(self.note.clone().map(|n| {
                div()
                    .debug_selector(|| "sheet-note".to_owned())
                    .type_style(text::SUBHEADLINE)
                    .text_color(theme.secondary)
                    .child(SharedString::from(n))
            }))
            .children(self.roles.note.clone().map(|n| {
                div()
                    .debug_selector(|| "roles-note".to_owned())
                    .type_style(text::SUBHEADLINE)
                    .text_color(theme.secondary)
                    .child(SharedString::from(n))
            }))
            .children(self.roles.errors_note().map(|n| {
                div()
                    .id("role-errors")
                    .debug_selector(|| "role-errors".to_owned())
                    .cursor_pointer()
                    .type_style(text::SUBHEADLINE)
                    .text_color(theme.danger)
                    .child(SharedString::from(n))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SheetEvent::ShowRoleSettings)))
            }));
        let recent_commands = (!self.commands.is_empty()).then(|| {
            list_well("recent-commands", 96.0, &theme).children(
                self.commands.iter().enumerate().map(|(i, c)| {
                    let line = c.clone();
                    list_row(("command", i), c.clone(), &theme, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            let line = line.clone();
                            this.command.update(cx, |f, cx| f.set_text(line, cx));
                        },
                    ))
                }),
            )
        });
        let field = |label: &'static str, el: gpui::AnyElement| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .gap(px(space::SM - space::XXS))
                .child(field_label(label, &theme))
                .child(el)
        };
        // A selected role: its command read-only, "Edit as command", and a
        // field per var; else the Command field.
        let command_part = match &self.role {
            Some(r) => {
                let summary = r.selection.role.summary(&self.home);
                let fleet = r.selection.role.manages_fleet();
                let vars = r
                    .selection
                    .role
                    .vars()
                    .iter()
                    .zip(&r.vars)
                    .map(|(name, f)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::SM - space::XXS))
                            .child(
                                div()
                                    .type_style(text::SUBHEADLINE)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.secondary)
                                    .child(SharedString::from(name.clone())),
                            )
                            .child(f.clone())
                    });
                let models = &r.selection.role.spec.models;
                let picker = (!models.is_empty()).then(|| {
                    let selected = r.selection.model();
                    div()
                        .debug_selector(|| "models".to_owned())
                        .flex()
                        .flex_col()
                        .gap(px(space::SM - space::XXS))
                        .child(field_label("Model", &theme))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(space::XS))
                                .children(models.iter().enumerate().map(|(i, m)| {
                                    let kind = if m == selected {
                                        ButtonKind::Primary
                                    } else {
                                        ButtonKind::Secondary
                                    };
                                    let label = if i == 0 {
                                        format!("{m} (default)")
                                    } else {
                                        m.clone()
                                    };
                                    tab_stop(
                                        button(("model", i), label, &theme, kind, true),
                                        &theme,
                                    )
                                    .debug_selector(move || format!("model-{i}"))
                                    .max_w_full()
                                    .overflow_hidden()
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.pick_model(i, cx)),
                                    )
                                })),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::SM - space::XXS))
                            .child(field_label("Role", &theme))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::SM))
                                    .child(
                                        div()
                                            .debug_selector(|| "role-summary".to_owned())
                                            .flex_1()
                                            .type_style(text::CALLOUT)
                                            .text_color(theme.secondary)
                                            .child(SharedString::from(if fleet {
                                                format!("{summary} · manages the fleet")
                                            } else {
                                                summary
                                            })),
                                    )
                                    .child(
                                        tab_stop(
                                            button(
                                                "edit-as-command",
                                                "Edit as command",
                                                &theme,
                                                ButtonKind::Secondary,
                                                true,
                                            ),
                                            &theme,
                                        )
                                        .debug_selector(|| "edit-as-command".to_owned())
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.edit_as_command(window, cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .children(vars)
                    .children(picker)
                    .into_any_element()
            }
            None => div()
                .flex()
                .flex_col()
                .gap(px(space::SM - space::XXS))
                .child(field_label("Command", &theme))
                .child(self.command.clone())
                .children(recent_commands)
                .into_any_element(),
        };
        let name_field = match &self.role {
            Some(r) => r.name.clone().into_any_element(),
            None => self.name.clone().into_any_element(),
        };
        let can_spawn = self.can_spawn();
        return_is_not_a_click(sheet_card("new-agent-sheet", 520.0, &theme))
            .debug_selector(|| "new-agent-sheet".to_owned())
            .on_key_down(cx.listener(Self::key_down))
            // Clicks and the wheel stop here, never reaching the panes.
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(sheet_title("New agent"))
            .children(role_buttons)
            .child(notes)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::SM - space::XXS))
                    .child(field_label("Directory", &theme))
                    .child(dir_row)
                    .children(self.hint.clone().map(|h| {
                        div()
                            .debug_selector(|| "dir-hint".to_owned())
                            .type_style(text::SUBHEADLINE)
                            .text_color(theme.tertiary)
                            .child(SharedString::from(h))
                    }))
                    .children(recent),
            )
            .child(command_part)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::SM - space::XXS))
                    .child(field_label("Prompt", &theme))
                    .child(self.prompt.clone())
                    .child(
                        div()
                            .type_style(text::SUBHEADLINE)
                            .text_color(theme.tertiary)
                            .child("⌘↩ spawns"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(space::SM))
                    .child(field("Name", name_field))
                    .child(field("Labels", self.labels.clone().into_any_element())),
            )
            .children(self.render_worktree(&theme, cx))
            .children(self.error.clone().map(|e| error_text(e, &theme)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(space::SM))
                    .pt(px(space::XS))
                    .child(
                        tab_stop(
                            button(
                                "save-as-role",
                                "Save as Role…",
                                &theme,
                                ButtonKind::Secondary,
                                true,
                            ),
                            &theme,
                        )
                        .debug_selector(|| "sheet-save-as-role".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| this.save_as_role(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        tab_stop(
                            button("cancel", "Cancel", &theme, ButtonKind::Secondary, true),
                            &theme,
                        )
                        .debug_selector(|| "new-agent-cancel".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        tab_stop(
                            button("spawn", "Spawn", &theme, ButtonKind::Primary, can_spawn),
                            &theme,
                        )
                        .debug_selector(|| "new-agent-spawn".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.can_spawn() {
                                this.submit(cx);
                            }
                        })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{dir_choices, dir_hint};
    use crate::core::session::AgentRow;
    use crate::core::target::Target;
    use fleet_proto::AgentInfo;

    fn row(cwd: &str, created: i64) -> AgentRow {
        AgentRow {
            info: AgentInfo {
                cwd: cwd.into(),
                created_unix_ms: created,
                ..Default::default()
            },
            last_line: String::new(),
            last_output_unix_ms: None,
        }
    }

    #[test]
    fn remote_directories_carry_a_hint() {
        assert_eq!(dir_hint(&Target::Local), None);
        let remote = Target::Ssh {
            dest: "me@box".into(),
        };
        assert_eq!(
            dir_hint(&remote).as_deref(),
            Some("paths on box; ~ is not expanded")
        );
    }

    #[test]
    fn dirs_are_recent_then_agent_cwds_newest_first_distinct() {
        let recent = vec!["/a".to_owned(), "/b".to_owned()];
        let agents = [row("/old", 1), row("/b", 5), row("/new", 9), row("/new", 3)];
        assert_eq!(dir_choices(&recent, &agents), ["/a", "/b", "/new", "/old"]);
    }
}
