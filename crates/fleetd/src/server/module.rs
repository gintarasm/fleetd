//! Installed modules over the wire (ADR 0182; modules spec §2): `ModuleList`,
//! `ModuleAdd`, `ModuleUpdate`, `ModuleRemove`, `ModuleEnable`,
//! `ModuleDisable` and `ModuleReload`. Only the user's connections get here
//! (`scope::refusal`). Packages are copied, cloned and hashed on the
//! blocking pool, one management request at a time; nothing here runs
//! unless one of these requests is made.
//!
//! The record in the node's store is what the user approved; the folder in
//! `<state_dir>/modules/<name>/` must still hash to it to load.

use std::path::Path;
use std::sync::Arc;

use fleet_module::manifest::valid_name;
use fleet_module::package::LOCAL_NODE;
use fleet_module::package::install::{self, Source, Staged};
use fleet_node::node::Node;
use fleet_node::store::ModuleRecord;
use fleet_proto::{
    Ack, InstalledModule, InstalledModules, ModuleAdd, ModulePlan, ModuleReload, ModuleRemove,
    ModuleUpdate, response,
};
use tokio::sync::Mutex;
use tracing::info;

use super::error;

/// The nodes a `node` param's default may name (until M6, the controller).
const NODES: &[&str] = &[LOCAL_NODE];

/// One management request at a time: two adds of one module must not race
/// between the record check and the rename.
static MANAGING: Mutex<()> = Mutex::const_new(());

type Answer = Result<response::Kind, String>;

/// Runs `f` on the blocking pool while holding [`MANAGING`].
async fn managing(
    node: &Arc<Node>,
    state_dir: &Path,
    f: impl FnOnce(&Node, &Path) -> Answer + Send + 'static,
) -> response::Kind {
    let _held = MANAGING.lock().await;
    let node = Arc::clone(node);
    let dir = install::modules_dir(state_dir);
    match tokio::task::spawn_blocking(move || f(&node, &dir)).await {
        Ok(Ok(kind)) => kind,
        Ok(Err(message)) => error(message),
        Err(e) => error(format!("managing modules failed: {e}")),
    }
}

fn unknown(name: &str) -> String {
    format!("unknown module {name:?} (fleet module ls lists the installed ones)")
}

/// `name`'s record, or "unknown module"; a name that is not a module name
/// never reaches the filesystem.
fn record(node: &Node, name: &str) -> Result<ModuleRecord, String> {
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

pub(super) async fn list(node: &Arc<Node>, state_dir: &Path) -> response::Kind {
    managing(node, state_dir, |node, dir| {
        let recs = node.modules().map_err(|e| e.to_string())?;
        Ok(response::Kind::InstalledModules(InstalledModules {
            modules: recs.into_iter().map(|r| installed(dir, r)).collect(),
        }))
    })
    .await
}

pub(super) async fn add(node: &Arc<Node>, state_dir: &Path, r: ModuleAdd) -> response::Kind {
    managing(node, state_dir, move |node, dir| {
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
        info!(module = %name, hash = %rec.hash, source = %r.source, "module installed");
        plan.done = true;
        Ok(response::Kind::ModulePlan(Box::new(plan)))
    })
    .await
}

pub(super) async fn update(node: &Arc<Node>, state_dir: &Path, r: ModuleUpdate) -> response::Kind {
    managing(node, state_dir, move |node, dir| {
        let old = record(node, &r.name)?;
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
        info!(module = %rec.name, hash = %rec.hash, "module updated");
        plan.done = true;
        Ok(response::Kind::ModulePlan(Box::new(plan)))
    })
    .await
}

pub(super) async fn remove(node: &Arc<Node>, state_dir: &Path, r: ModuleRemove) -> response::Kind {
    managing(node, state_dir, move |node, dir| {
        let rec = record(node, &r.name)?;
        install::remove(dir, &rec.name)?;
        node.delete_module(&rec.name, r.purge)
            .map_err(|e| e.to_string())?;
        info!(module = %rec.name, purge = r.purge, "module removed");
        Ok(response::Kind::Ack(Ack {}))
    })
    .await
}

pub(super) async fn set_enabled(
    node: &Arc<Node>,
    state_dir: &Path,
    name: String,
    enabled: bool,
) -> response::Kind {
    managing(node, state_dir, move |node, dir| {
        let rec = record(node, &name)?;
        if enabled {
            install::load_installed(dir, &rec.name, &rec.hash, NODES)?;
        }
        node.set_module_enabled(&rec.name, enabled)
            .map_err(|e| e.to_string())?;
        Ok(response::Kind::Ack(Ack {}))
    })
    .await
}

pub(super) async fn reload(node: &Arc<Node>, state_dir: &Path, r: ModuleReload) -> response::Kind {
    managing(node, state_dir, move |node, dir| {
        let recs = if r.name.is_empty() {
            let all = node.modules().map_err(|e| e.to_string())?;
            all.into_iter().filter(|m| m.enabled).collect()
        } else {
            vec![record(node, &r.name)?]
        };
        Ok(response::Kind::InstalledModules(InstalledModules {
            modules: recs.into_iter().map(|m| installed(dir, m)).collect(),
        }))
    })
    .await
}
