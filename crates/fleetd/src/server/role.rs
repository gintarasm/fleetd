//! Roles over the wire (ADR 0131, 0132; the M4b spec §2, §6): `ListRoles`,
//! `ShowRole` by name and `SaveRole`. Role files are read on the blocking
//! pool when a request needs them, never in the background. Agents may
//! list and show roles; only the user saves them (`scope::refusal`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fleet_node::node::Node;
use fleet_node::roles::{self, Context, Listing, RealFs};
use fleet_proto::{Ack, ListRoles, RoleDetail, SaveRole, ShowRole, response, show_role};

use super::error;

/// The roles seen from `from_dir`: the daemon's own user roles, presets
/// and built-ins, and the project roles of `from_dir`'s checkout.
fn listing(node: &Node, state_dir: &Path, from_dir: &str) -> Listing {
    let dirs = program_dirs(node);
    let lookup = Some(Path::new(from_dir)).filter(|d| d.is_absolute());
    let ctx = Context {
        state_dir,
        lookup_dir: lookup,
        program_dirs: &dirs,
    };
    roles::list(&RealFs, &ctx)
}

/// Where built-in programs are looked for: the login shell's `PATH` and
/// `HOME` (what agents start with, ADR 0024), else the daemon's own.
fn program_dirs(node: &Node) -> Vec<PathBuf> {
    let login = node.login_env().wait();
    let get = |key: &str| -> Option<OsString> {
        login
            .as_ref()
            .and_then(|vars| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
            .or_else(|| std::env::var_os(key))
    };
    let path = get("PATH").unwrap_or_default();
    let home = get("HOME").map(PathBuf::from).unwrap_or_default();
    roles::program_dirs(&path, &home)
}

async fn on_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

pub(super) async fn list(node: &Arc<Node>, state_dir: &Path, r: ListRoles) -> response::Kind {
    let (node, state_dir) = (Arc::clone(node), state_dir.to_path_buf());
    match on_blocking(move || listing(&node, &state_dir, &r.from_dir)).await {
        Some(l) => response::Kind::RoleList(Box::new(l.to_proto())),
        None => error("listing roles failed".into()),
    }
}

pub(super) async fn show(node: &Arc<Node>, state_dir: &Path, r: ShowRole) -> response::Kind {
    let name = match r.target {
        Some(show_role::Target::Name(name)) => name,
        // Snapshots come with role spawns (workstream B); until then no
        // agent has a role. `scope::refusal` already kept the id in reach.
        Some(show_role::Target::AgentId(id)) => {
            return error(format!("agent {id} has no role"));
        }
        None => return error("ShowRole names no role".into()),
    };
    let (node, state_dir) = (Arc::clone(node), state_dir.to_path_buf());
    let found = on_blocking(move || {
        let l = listing(&node, &state_dir, &r.from_dir);
        l.resolve(&name).cloned().ok_or(name)
    })
    .await;
    match found {
        Some(Ok(role)) => response::Kind::RoleDetail(Box::new(RoleDetail {
            role: Some(role.to_proto()),
            instructions: role.instructions.clone().unwrap_or_default(),
            snapshot: None,
            changed_since: false,
        })),
        Some(Err(name)) => error(unknown_role(&name)),
        None => error("reading the role failed".into()),
    }
}

/// The error for a name no source has.
pub(crate) fn unknown_role(name: &str) -> String {
    format!("unknown role {name:?} (fleet role list shows the roles)")
}

pub(super) async fn save(state_dir: &Path, r: SaveRole) -> response::Kind {
    let state_dir = state_dir.to_path_buf();
    let Some(spec) = r.spec else {
        return error("SaveRole has no role".into());
    };
    let saved =
        on_blocking(move || roles::save_user_role(&state_dir, &spec, &r.instructions, r.replace))
            .await;
    match saved {
        Some(Ok(_)) => response::Kind::Ack(Ack {}),
        Some(Err(e)) => error(e),
        None => error("saving the role failed".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::RoleSpec;

    #[tokio::test]
    async fn list_show_and_save_against_a_state_dir_and_a_repo() {
        let state = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".git")).unwrap();
        std::fs::create_dir_all(repo.path().join(".fleet/roles")).unwrap();
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::write(
            repo.path().join(".fleet/roles/coder.toml"),
            "program = [\"claude\"]\ninstructions_text = \"fix {issue}\"\nvars = [\"issue\"]\n",
        )
        .unwrap();
        std::fs::write(
            repo.path().join(".fleet/roles/bad.toml"),
            "program = [\"claude\"]\nmanages = \"fleet\"\n",
        )
        .unwrap();
        let node_dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(node_dir.path()).unwrap());
        let from = repo.path().join("src").to_string_lossy().into_owned();

        // Saved as the user's.
        let spec = RoleSpec {
            name: "overseer".into(),
            program: vec!["claude".into()],
            spawnable_by: vec!["user".into()],
            manages: fleet_proto::RoleManages::Fleet as i32,
            ..Default::default()
        };
        let saved = save(
            state.path(),
            SaveRole {
                spec: Some(spec.clone()),
                instructions: "oversee".into(),
                replace: false,
            },
        )
        .await;
        assert!(matches!(saved, response::Kind::Ack(_)), "{saved:?}");
        let again = save(
            state.path(),
            SaveRole {
                spec: Some(spec),
                instructions: String::new(),
                replace: false,
            },
        )
        .await;
        assert!(
            matches!(&again, response::Kind::Error(e) if e.message == "role \"overseer\" exists"),
            "{again:?}"
        );

        let response::Kind::RoleList(l) = list(
            &node,
            state.path(),
            ListRoles {
                from_dir: from.clone(),
            },
        )
        .await
        else {
            panic!("not a role list");
        };
        let checkout = std::fs::canonicalize(repo.path()).unwrap();
        assert!(
            Path::new(&l.checkout) == repo.path() || Path::new(&l.checkout) == checkout,
            "{}",
            l.checkout
        );
        let get = |n: &str| {
            l.roles
                .iter()
                .find(|r| r.spec.as_ref().unwrap().name == n)
                .unwrap()
        };
        assert_eq!(get("overseer").error, "");
        assert_eq!(get("coder").error, "");
        assert_eq!(
            get("bad").error,
            "project roles cannot set manages = \"fleet\""
        );

        let show_name = |name: &str, from: &str| ShowRole {
            target: Some(show_role::Target::Name(name.into())),
            from_dir: from.into(),
        };
        let response::Kind::RoleDetail(d) =
            show(&node, state.path(), show_name("coder", &from)).await
        else {
            panic!("not a role detail");
        };
        assert_eq!(d.instructions, "fix {issue}");
        assert_eq!(d.role.unwrap().spec.unwrap().vars, ["issue"]);
        let response::Kind::RoleDetail(d) =
            show(&node, state.path(), show_name("overseer", "")).await
        else {
            panic!("not a role detail");
        };
        assert_eq!(d.instructions, "oversee");
        // A project role is not seen without the folder.
        let unknown = show(&node, state.path(), show_name("coder", "")).await;
        assert!(
            matches!(&unknown, response::Kind::Error(e)
                if e.message == "unknown role \"coder\" (fleet role list shows the roles)"),
            "{unknown:?}"
        );
    }
}
