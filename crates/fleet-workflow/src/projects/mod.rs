//! The built-in `projects` workflow (ADR 0140, projects spec §1): named
//! sets of folders, kept in the workflow's storage, listed as data
//! (`projects.ls` answers `Data`, ADR 0141) for clients to place agents in
//! projects (`fleet_client::projects::project_of`). The core never learns
//! what a project is: membership is the `project` label, else the folder.
//!
//! Folders are stored absolute on the daemon's host: `~` is expanded here,
//! with the daemon's home, so a client over ssh never expands it.

pub mod store;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fleet_proto::{ActionCallers, ActionData, ActionDone, ActionSpec, ParamKind, ParamSpec};

use crate::error::ActionError;
use crate::host::{BoxFuture, Host};
use crate::manifest::Manifest;
use crate::registry::{ActionCall, ActionOutcome, Workflow};
pub use store::Project;

pub const ID: &str = "projects";

/// The daemon host's home folder (for `~`), read each call.
pub type HomeSource = Arc<dyn Fn() -> String + Send + Sync>;
/// The daemon host's real path of an existing folder (`fs::canonicalize`).
pub type CanonSource = Arc<store::Canon>;

pub struct Projects {
    home: HomeSource,
    canon: CanonSource,
    /// Set while a `new`, `edit` or `delete` runs: they read every project,
    /// check, then write, so two at once could both pass the overlap check.
    busy: AtomicBool,
}

/// Holds [`Projects::busy`] until dropped.
struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Projects {
    pub fn new(home: HomeSource, canon: CanonSource) -> Self {
        Projects {
            home,
            canon,
            busy: AtomicBool::new(false),
        }
    }

    /// The real filesystem: `~` from `HOME`, real paths by
    /// `fs::canonicalize`.
    pub fn on_this_host() -> Self {
        Projects::new(
            Arc::new(|| std::env::var("HOME").unwrap_or_default()),
            Arc::new(|p| {
                std::fs::canonicalize(p)
                    .ok()
                    .filter(|r| r.is_dir())
                    .and_then(|r| r.to_str().map(str::to_owned))
            }),
        )
    }

    /// One change at a time (a second is refused, not queued: the user
    /// retries).
    fn lock(&self) -> Result<Busy<'_>, ActionError> {
        self.busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| ActionError::failed("another project change is running: try again"))?;
        Ok(Busy(&self.busy))
    }
}

fn param(key: &str, title: &str, kind: ParamKind, required: bool, help: &str) -> ParamSpec {
    ParamSpec {
        key: key.into(),
        title: title.into(),
        kind: kind as i32,
        required,
        help: help.into(),
        ..Default::default()
    }
}

fn action(
    name: &str,
    title: &str,
    description: &str,
    callers: ActionCallers,
    destructive: bool,
    params: Vec<ParamSpec>,
) -> ActionSpec {
    ActionSpec {
        name: format!("{ID}.{name}"),
        title: title.into(),
        description: description.into(),
        params,
        callers: callers as i32,
        destructive,
        target_param: String::new(),
    }
}

const NAME_HELP: &str = "1–40 characters of a-z, 0-9 and -";
// `folders` is the one list kind there is (`argv`): one folder per word.
const FOLDERS_HELP: &str = "1–20 folders (absolute or ~/…), usually repository roots";
const DEFAULT_HELP: &str = "Where a new agent starts: one of the folders (else the first)";

/// The workflow's actions (projects spec §1): clients call them by these
/// names and params.
pub fn specs() -> Vec<ActionSpec> {
    use ActionCallers::{User, UserAndAgents};
    use ParamKind::{ParamArgv, ParamString};
    vec![
        action(
            "ls",
            "List Projects",
            "The projects: names, folders, default folder, former names (as JSON)",
            UserAndAgents,
            false,
            vec![],
        ),
        action(
            "new",
            "New Project",
            "Makes a project from one or more folders",
            User,
            false,
            vec![
                param("name", "Name", ParamString, true, NAME_HELP),
                param("folders", "Folders", ParamArgv, true, FOLDERS_HELP),
                param(
                    "default_folder",
                    "Default Folder",
                    ParamString,
                    false,
                    DEFAULT_HELP,
                ),
            ],
        ),
        action(
            "edit",
            "Edit Project",
            "Changes a project's folders, default folder or name (the old name keeps working)",
            User,
            false,
            vec![
                param("name", "Name", ParamString, true, "The project to change"),
                param("folders", "Folders", ParamArgv, false, FOLDERS_HELP),
                param(
                    "default_folder",
                    "Default Folder",
                    ParamString,
                    false,
                    "One of the folders; empty for none",
                ),
                param("rename_to", "Rename To", ParamString, false, NAME_HELP),
            ],
        ),
        action(
            "delete",
            "Delete Project",
            "Forgets a project; its agents and files are not touched",
            User,
            true,
            vec![param(
                "name",
                "Name",
                ParamString,
                true,
                "The project to delete",
            )],
        ),
    ]
}

fn done(message: String) -> ActionOutcome {
    ActionOutcome::Done(ActionDone { message })
}

async fn ls(host: &dyn Host) -> Result<ActionOutcome, ActionError> {
    let projects = store::all(host).await?;
    let json = serde_json::to_string_pretty(&serde_json::json!({ "projects": projects }))
        .map_err(|e| ActionError::failed(e.to_string()))?;
    Ok(ActionOutcome::Data(ActionData { json }))
}

fn name_param(call: &ActionCall) -> Result<&str, ActionError> {
    call.params
        .string("name")
        .ok_or_else(|| ActionError::invalid("give `name`"))
}

/// The project named `name` (not an alias: callers name what `ls` shows).
fn find<'a>(all: &'a [Project], name: &str) -> Result<&'a Project, ActionError> {
    all.iter()
        .find(|p| p.name == name)
        .ok_or_else(|| ActionError::invalid(format!("no project {name:?}")))
}

impl Projects {
    async fn new_project(
        &self,
        host: &dyn Host,
        call: &ActionCall,
    ) -> Result<ActionOutcome, ActionError> {
        let home = (self.home)();
        let paths = store::Paths {
            home: &home,
            canon: &*self.canon,
        };
        let name = name_param(call)?;
        store::check_name("name", name)?;
        let _busy = self.lock()?;
        let all = store::all(host).await?;
        if all.iter().any(|p| p.name == name) {
            return Err(ActionError::invalid(format!(
                "project {name:?} exists: edit it instead"
            )));
        }
        if all.len() >= store::MAX_PROJECTS {
            return Err(ActionError::invalid(format!(
                "there are {} projects already, the most there may be",
                store::MAX_PROJECTS
            )));
        }
        let folders = store::folders(call.params.list("folders").unwrap_or_default(), &paths)?;
        let default_folder =
            store::default_folder(call.params.string("default_folder"), &folders, &paths)?;
        let p = Project {
            name: name.to_owned(),
            folders,
            default_folder,
            aliases: Vec::new(),
        };
        store::check_names_free(&p, &all)?;
        store::check_overlap(&p, &all)?;
        store::put(host, &p).await?;
        Ok(done(format!(
            "project {} made ({})",
            p.name,
            p.folders.join(", ")
        )))
    }

    async fn edit(&self, host: &dyn Host, call: &ActionCall) -> Result<ActionOutcome, ActionError> {
        let home = (self.home)();
        let paths = store::Paths {
            home: &home,
            canon: &*self.canon,
        };
        let name = name_param(call)?;
        let _busy = self.lock()?;
        let all = store::all(host).await?;
        let mut p = find(&all, name)?.clone();
        if let Some(raw) = call.params.list("folders") {
            p.folders = store::folders(raw, &paths)?;
        }
        if let Some(raw) = call.params.string("default_folder") {
            p.default_folder = store::default_folder(Some(raw), &p.folders, &paths)?;
        } else if let Some(d) = &p.default_folder
            && !p.folders.contains(d)
        {
            return Err(ActionError::invalid(format!(
                "default_folder {d} is no longer one of the folders: give a new default_folder (empty for none)"
            )));
        }
        let renamed = match call.params.string("rename_to") {
            Some(to) if to != p.name => {
                store::check_name("rename_to", to)?;
                let old = std::mem::replace(&mut p.name, to.to_owned());
                p.add_alias(old.clone());
                Some(old)
            }
            _ => None,
        };
        // Checked against the others (the old record is under the old name).
        let others: Vec<Project> = all.into_iter().filter(|o| o.name != name).collect();
        store::check_names_free(&p, &others)?;
        store::check_overlap(&p, &others)?;
        store::put(host, &p).await?;
        if let Some(old) = &renamed {
            store::delete(host, old).await?;
        }
        Ok(done(match renamed {
            Some(old) => format!("project {old} is now {} (the old name still works)", p.name),
            None => format!("project {} changed", p.name),
        }))
    }

    async fn delete(
        &self,
        host: &dyn Host,
        call: &ActionCall,
    ) -> Result<ActionOutcome, ActionError> {
        let name = name_param(call)?;
        let _busy = self.lock()?;
        if !store::delete(host, name).await? {
            return Err(ActionError::invalid(format!("no project {name:?}")));
        }
        Ok(done(format!(
            "project {name} deleted (its agents and files are untouched)"
        )))
    }
}

impl Workflow for Projects {
    fn id(&self) -> &str {
        ID
    }

    fn manifest(&self) -> Result<Manifest, String> {
        Manifest::parse(&["storage:own"])
    }

    fn actions(&self) -> Vec<ActionSpec> {
        specs()
    }

    fn run<'a>(
        &'a self,
        host: &'a dyn Host,
        call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
        Box::pin(async move {
            match call.action.as_str() {
                "ls" => ls(host).await,
                "new" => self.new_project(host, &call).await,
                "edit" => self.edit(host, &call).await,
                "delete" => self.delete(host, &call).await,
                other => Err(ActionError::invalid(format!("no action {ID}.{other}"))),
            }
        })
    }
}
