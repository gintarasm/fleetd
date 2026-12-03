//! Installed modules over the wire (ADR 0182; modules spec §2): `ModuleList`,
//! `ModuleAdd`, `ModuleUpdate`, `ModuleRemove`, `ModuleEnable`,
//! `ModuleDisable` and `ModuleReload`. Only the user's connections get here
//! (`scope::refusal`). Packages are copied, cloned and hashed on the
//! blocking pool, one management request at a time; nothing here runs
//! unless one of these requests is made.
//!
//! The built-ins (git-worktree, projects; ADR 0180 §6) are listed first,
//! as built-in, from their compiled-in manifests. They have no record or
//! folder: they cannot be removed, enabled, disabled, updated or
//! reloaded, and no package may take a built-in's name.
//!
//! The record in the node's store is what the user approved; the folder in
//! `<state_dir>/modules/<name>/` must still hash to it to load.
//!
//! Every request that changes what is installed or enabled, and `reload`,
//! replaces the live registry once done (slice 4): calls in flight finish
//! on the old one, new calls get the new one. `add`, `update` and `enable`
//! build it at once, to refuse a module that does not fit it; `disable`
//! and `rm` leave the next use to build it.

use std::path::Path;
use std::sync::Arc;

use fleet_module::builtin;
use fleet_module::manifest::valid_name;
use fleet_module::package::install::{self, Source, Staged};
use fleet_module::package::{LOCAL_NODE, Package};
use fleet_node::node::Node;
use fleet_node::scope::Caller;
use fleet_node::store::ModuleRecord;
use fleet_proto::{
    Ack, InstalledModule, InstalledModules, ModuleAdd, ModulePlan, ModuleReload, ModuleRemove,
    ModuleUpdate, response,
};
use tokio::sync::Mutex;
use tracing::{info, warn};

use super::action::Actions;
use super::{Shared, error};

/// The nodes a `node` param's default may name (until M6, the controller).
const NODES: &[&str] = &[LOCAL_NODE];

/// One management request at a time: two adds of one module must not race
/// between the record check and the rename.
static MANAGING: Mutex<()> = Mutex::const_new(());

type Answer = Result<response::Kind, String>;

/// Runs `f` on the blocking pool while holding [`MANAGING`].
async fn managing(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    f: impl FnOnce(&Node, &Path, &Actions) -> Answer + Send + 'static,
) -> response::Kind {
    let _held = MANAGING.lock().await;
    let node = Arc::clone(node);
    let shared = Arc::clone(shared);
    let dir = install::modules_dir(&shared.state_dir);
    match tokio::task::spawn_blocking(move || f(&node, &dir, &shared.actions)).await {
        Ok(Ok(kind)) => kind,
        Ok(Err(message)) => error(message),
        Err(e) => error(format!("managing modules failed: {e}")),
    }
}

/// [`managing`] for a change of the installed modules: module events
/// follow it (ADR 0185).
async fn changing(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    f: impl FnOnce(&Node, &Path, &Actions) -> Answer + Send + 'static,
) -> response::Kind {
    let answer = managing(node, shared, f).await;
    super::events::refresh(shared, node).await;
    answer
}

fn unknown(name: &str) -> String {
    format!("unknown module {name:?} (fleet module ls lists the installed ones)")
}

/// Refuses `doing` ("removed", …) to built-in `name`.
fn not_builtin(name: &str, doing: &str) -> Result<(), String> {
    match builtin::package(name) {
        Some(_) => Err(format!(
            "module {name} is built in: it ships with fleetd and cannot be {doing}"
        )),
        None => Ok(()),
    }
}

/// `name`'s record, or "unknown module"; a name that is not a module name
/// never reaches the filesystem. A built-in's name is refused as one that
/// cannot be `doing`.
fn record(node: &Node, name: &str, doing: &str) -> Result<ModuleRecord, String> {
    not_builtin(name, doing)?;
    if !valid_name(name) {
        return Err(unknown(name));
    }
    node.module(name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| unknown(name))
}

/// `rec` as listed, after checking its folder against its hash.
fn installed(dir: &Path, rec: ModuleRecord) -> InstalledModule {
    let (description, problem) = match install::load_installed(dir, &rec.name, &rec.hash, NODES) {
        Ok(p) => (p.description, String::new()),
        Err(e) => (String::new(), e),
    };
    InstalledModule {
        name: rec.name,
        version: rec.version,
        description,
        source: rec.source,
        commit: rec.commit.unwrap_or_default(),
        hash: rec.hash,
        capabilities: rec.capabilities,
        enabled: rec.enabled,
        problem,
        installed_unix_ms: rec.installed_ms,
        updated_unix_ms: rec.updated_ms,
        builtin: false,
    }
}

/// A built-in as listed: always enabled, from its compiled-in manifest.
fn builtin_listed(p: &Package) -> InstalledModule {
    InstalledModule {
        name: p.name.clone(),
        version: p.version.clone(),
        description: p.description.clone(),
        source: builtin::SOURCE.into(),
        capabilities: install::capabilities(p),
        enabled: true,
        builtin: true,
        ..Default::default()
    }
}

fn plan(staged: &Staged, source: &str) -> ModulePlan {
    let caps = staged.capabilities();
    ModulePlan {
        name: staged.package.name.clone(),
        version: staged.package.version.clone(),
        description: staged.package.description.clone(),
        source: source.into(),
        commit: staged.commit.clone().unwrap_or_default(),
        hash: staged.hash.clone(),
        added: caps.clone(),
        capabilities: caps,
        removed: Vec::new(),
        done: false,
    }
}

fn new_record(staged: &Staged, source: &str, enabled: bool) -> ModuleRecord {
    ModuleRecord {
        name: staged.package.name.clone(),
        version: staged.package.version.clone(),
        source: source.into(),
        commit: staged.commit.clone(),
        hash: staged.hash.clone(),
        capabilities: staged.capabilities(),
        enabled,
        installed_ms: 0,
        updated_ms: 0,
    }
}

/// Swaps in a registry with module `name` (just enabled, added or
/// updated). If that build leaves it out (it clashes with another module),
/// it is disabled again and `Err` says why: an enabled module is one that
/// loads (ADR 0182 §6).
fn swap_in(node: &Node, actions: &Actions, name: &str) -> Result<(), String> {
    let loaded = actions.rebuild(node);
    let Some(problem) = loaded.problem(name) else {
        return Ok(());
    };
    let problem = problem.to_owned();
    node.set_module_enabled(name, false)
        .map_err(|e| e.to_string())?;
    actions.invalidate();
    Err(format!("{problem} (module {name} is left disabled)"))
}

pub(super) async fn list(node: &Arc<Node>, shared: &Arc<Shared>) -> response::Kind {
    managing(node, shared, |node, dir, actions| {
        let recs = node.modules().map_err(|e| e.to_string())?;
        let live = actions.current();
        let listed = |r: ModuleRecord| {
            let mut m = installed(dir, r);
            // Its files are fine, but the live registry left it out.
            if let Some(problem) = live.as_ref().and_then(|l| l.problem(&m.name))
                && m.problem.is_empty()
                && m.enabled
            {
                m.problem = problem.to_owned();
            }
            // Turned off for its faults (ADR 0196).
            // (Also while its record still says enabled: turning it off
            // failed, and its calls are refused all the same.)
            if let Some(why) = actions.faults.disabled(&m.name)
                && m.problem.is_empty()
            {
                m.problem = why;
            }
            m
        };
        let builtins = builtin::packages().into_iter().map(builtin_listed);
        Ok(response::Kind::InstalledModules(InstalledModules {
            modules: builtins.chain(recs.into_iter().map(listed)).collect(),
        }))
    })
    .await
}

pub(super) async fn add(node: &Arc<Node>, shared: &Arc<Shared>, r: ModuleAdd) -> response::Kind {
    changing(node, shared, move |node, dir, actions| {
        let source = Source::parse(&r.source)?;
        let staged = install::stage(&source, dir, NODES)?;
        let name = staged.package.name.clone();
        if node.module(&name).map_err(|e| e.to_string())?.is_some() {
            return Err(format!(
                "module {name} is already installed (fleet module update {name} reinstalls it)"
            ));
        }
        let mut plan = plan(&staged, &r.source);
        if r.approve_hash != staged.hash {
            return Ok(response::Kind::ModulePlan(Box::new(plan)));
        }
        let rec = new_record(&staged, &r.source, true);
        install::install(staged, dir)?;
        node.put_module(&rec).map_err(|e| e.to_string())?;
        actions.faults.clear(&name);
        info!(module = %name, hash = %rec.hash, source = %r.source, "module installed");
        swap_in(node, actions, &name)?;
        plan.done = true;
        Ok(response::Kind::ModulePlan(Box::new(plan)))
    })
    .await
}

pub(super) async fn update(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    r: ModuleUpdate,
) -> response::Kind {
    changing(node, shared, move |node, dir, actions| {
        let old = record(node, &r.name, "updated")?;
        let source = Source::parse(&old.source)?;
        let staged = install::stage(&source, dir, NODES)?;
        if staged.package.name != old.name {
            return Err(format!(
                "{} now holds module {:?}, not {}",
                old.source, staged.package.name, old.name
            ));
        }
        let diff = install::cap_diff(&old.capabilities, &staged.capabilities());
        let mut plan = plan(&staged, &old.source);
        plan.added = diff.added;
        plan.removed = diff.removed;
        if !plan.added.is_empty() && r.approve_hash != staged.hash {
            return Ok(response::Kind::ModulePlan(Box::new(plan)));
        }
        let rec = new_record(&staged, &old.source, old.enabled);
        install::install(staged, dir)?;
        node.put_module(&rec).map_err(|e| e.to_string())?;
        actions.faults.clear(&rec.name);
        info!(module = %rec.name, hash = %rec.hash, "module updated");
        if rec.enabled {
            swap_in(node, actions, &rec.name)?;
        }
        plan.done = true;
        Ok(response::Kind::ModulePlan(Box::new(plan)))
    })
    .await
}

pub(super) async fn remove(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    r: ModuleRemove,
) -> response::Kind {
    changing(node, shared, move |node, dir, actions| {
        let rec = record(node, &r.name, "removed")?;
        install::remove(dir, &rec.name)?;
        node.delete_module(&rec.name, r.purge)
            .map_err(|e| e.to_string())?;
        actions.faults.clear(&rec.name);
        actions.invalidate();
        info!(module = %rec.name, purge = r.purge, "module removed");
        Ok(response::Kind::Ack(Ack {}))
    })
    .await
}

pub(super) async fn set_enabled(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    name: String,
    enabled: bool,
) -> response::Kind {
    changing(node, shared, move |node, dir, actions| {
        let doing = if enabled { "enabled" } else { "disabled" };
        let rec = record(node, &name, doing)?;
        if enabled {
            install::load_installed(dir, &rec.name, &rec.hash, NODES)?;
        }
        node.set_module_enabled(&rec.name, enabled)
            .map_err(|e| e.to_string())?;
        if enabled {
            // Its faults are forgiven (ADR 0196).
            actions.faults.clear(&rec.name);
            swap_in(node, actions, &rec.name)?;
        } else {
            actions.invalidate();
        }
        Ok(response::Kind::Ack(Ack {}))
    })
    .await
}

pub(super) async fn reload(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    r: ModuleReload,
) -> response::Kind {
    changing(node, shared, move |node, dir, actions| {
        let recs = if r.name.is_empty() {
            let all = node.modules().map_err(|e| e.to_string())?;
            all.into_iter().filter(|m| m.enabled).collect()
        } else {
            vec![record(node, &r.name, "reloaded")?]
        };
        let loaded = actions.rebuild(node);
        let checked = |m: ModuleRecord| {
            let mut listed = installed(dir, m);
            if listed.enabled {
                // As the build swapped in saw it (a hash problem, or not
                // fitting the registry), not a second look at the folder.
                listed.problem = loaded.problem(&listed.name).unwrap_or("").to_owned();
            }
            listed
        };
        Ok(response::Kind::InstalledModules(InstalledModules {
            modules: recs.into_iter().map(checked).collect(),
        }))
    })
    .await
}

/// Turns module `name` off for its faults (ADR 0196): its record is
/// disabled, as `fleet module disable` would, and the user is told why in
/// their mailbox. Its calls are refused already (the registry asks
/// `Actions::faults`); `fleet module enable` turns it back on.
pub(super) async fn auto_disable(
    node: &Arc<Node>,
    shared: &Arc<Shared>,
    name: String,
    why: String,
) {
    warn!(module = %name, reason = %why, "module auto-disabled");
    let text = format!("[{name}] {why}");
    let answer = changing(node, shared, move |node, _dir, actions| {
        // Enabled again (or removed) meanwhile: leave it.
        if actions.faults.disabled(&name).is_none() {
            return Ok(response::Kind::Ack(Ack {}));
        }
        if node.module(&name).map_err(|e| e.to_string())?.is_some() {
            node.set_module_enabled(&name, false)
                .map_err(|e| e.to_string())?;
            actions.invalidate();
        }
        let note = fleet_proto::SendMessage {
            body: text,
            to_user: true,
            ..Default::default()
        };
        node.send_message(Caller::User, &note)
            .map_err(|e| e.to_string())?;
        Ok(response::Kind::Ack(Ack {}))
    })
    .await;
    if let response::Kind::Error(e) = answer {
        warn!(error = %e.message, "auto-disabling a module failed");
    }
}
