//! Roles over the wire (ADR 0131, 0132, 0133; the M4b spec §2, §3, §6):
//! `ListRoles`, `ShowRole`, `SaveRole` and `SpawnRole`. Role files are read
//! on the blocking pool when a request needs them, never in the
//! background. Agents may list, show and spawn roles (`spawnable_by`
//! permitting); only the user saves them (`scope::refusal`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use fleet_client::names;
use fleet_node::lease::now_ms;
use fleet_node::node::Node;
use fleet_node::roles::{self, Ask, Context, Listing, RealFs, RoleStamp};
use fleet_node::scope::Caller;
use fleet_proto::{
    Ack, AgentInfo, ListRoles, Request, RoleDetail, SaveRole, ShowRole, SpawnAgent, SpawnRole,
    SpawnedAttached, request, response, show_role,
};
use tracing::info;

use super::{Connection, action, blocking, error, lock, restarting, stamp};
use crate::approval;

/// The roles seen from `from_dir`: the daemon's own user roles, presets,
/// enabled modules' roles and built-ins, and the project roles of
/// `from_dir`'s checkout.
fn listing(node: &Node, state_dir: &Path, from_dir: &str) -> Listing {
    let dirs = node.role_program_dirs();
    let lookup = Some(Path::new(from_dir)).filter(|d| d.is_absolute());
    let modules = node.module_roles();
    let ctx = Context {
        state_dir,
        lookup_dir: lookup,
        program_dirs: &dirs,
        modules: modules.as_deref().map_err(String::as_str),
    };
    roles::list(&RealFs, &ctx)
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
        // `scope::refusal` already kept the id in the caller's reach.
        Some(show_role::Target::AgentId(id)) => return show_agent(node, state_dir, id).await,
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

/// `ShowRole { agent_id }`: the snapshot agent `id` was spawned with, and
/// whether its role, resolved now from the agent's cwd (as a restart
/// would), differs from it.
async fn show_agent(node: &Arc<Node>, state_dir: &Path, id: u64) -> response::Kind {
    let (node, state_dir) = (Arc::clone(node), state_dir.to_path_buf());
    let shown = on_blocking(move || -> Result<RoleDetail, String> {
        let snapshot = node
            .role_snapshot(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("agent {id} has no role"))?;
        let cwd = node
            .list()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|a| a.id == id)
            .map(|a| a.cwd)
            .unwrap_or_default();
        let name = RoleStamp::from_snapshot(snapshot.clone()).map(|s| s.role);
        let current = name.and_then(|n| listing(&node, &state_dir, &cwd).resolve(&n).cloned());
        Ok(RoleDetail {
            changed_since: roles::changed_since(current.as_ref(), &snapshot),
            role: current.as_ref().map(roles::Role::to_proto),
            instructions: current.and_then(|r| r.instructions).unwrap_or_default(),
            snapshot: Some(snapshot),
        })
    })
    .await;
    match shown {
        Some(Ok(d)) => response::Kind::RoleDetail(Box::new(d)),
        Some(Err(e)) => error(e),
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

/// A role spawn, resolved and built (the M4b spec §3, steps 1 to 6).
pub(super) struct Prepared {
    pub(super) spawn: SpawnAgent,
    pub(super) stamp: RoleStamp,
    /// Into a new worktree (the role's `worktree`, or the request's).
    pub(super) worktree: bool,
    /// For a worktree spawn: the cwd's folder under its checkout, which
    /// the agent starts in inside the new worktree too.
    pub(super) subdir: std::path::PathBuf,
}

/// Resolves `r.role` from its lookup dir (the explicit cwd, else the
/// client's folder), checks `spawnable_by` against `caller`, and builds
/// the spawn: vars, cwd, name, argv, env and labels.
fn prepare(
    node: &Node,
    state_dir: &Path,
    caller: Caller,
    r: &SpawnRole,
) -> Result<Prepared, String> {
    let lookup = if r.cwd.is_empty() {
        &r.from_dir
    } else {
        &r.cwd
    };
    let listing = listing(node, state_dir, lookup);
    let role = listing
        .resolve(&r.role)
        .ok_or_else(|| unknown_role(&r.role))?;
    if let Some(e) = &role.error {
        return Err(format!("role {}: {e}", role.name));
    }
    node.may_spawn_role(caller, &role.name, role.source, &role.spec.spawnable_by)
        .map_err(|e| e.to_string())?;
    let agents = node.list().map_err(|e| e.to_string())?;
    let live: Vec<&str> = names::live_names(&agents);
    let ask = Ask {
        vars: r.vars.clone().into_iter().collect::<BTreeMap<_, _>>(),
        cwd: r.cwd.clone(),
        from_dir: r.from_dir.clone(),
        name: r.name.clone(),
        labels: r.labels.clone().into_iter().collect(),
        prompt: r.prompt.clone(),
        model: r.model.clone(),
    };
    let b = roles::build(role, &ask, &node.role_home(), &live, now_ms())?;
    let subdir = checkout_subdir(&b.cwd);
    Ok(Prepared {
        spawn: SpawnAgent {
            program: b.program,
            args: b.args,
            cwd: b.cwd,
            env: b.env.into_iter().collect(),
            cols: r.cols,
            rows: r.rows,
            attach: r.attach,
            labels: b.labels.into_iter().collect(),
            priority: r.priority,
        },
        stamp: b.stamp,
        worktree: b.worktree || r.new_worktree,
        subdir,
    })
}

/// Whether two builds of a role spawn start the same thing: all but the
/// name, whose `{n}` may have moved on while the spawn waited.
/// `cwd` relative to the checkout it is in (empty at its root, or
/// outside one).
fn checkout_subdir(cwd: &str) -> std::path::PathBuf {
    let cwd = Path::new(cwd);
    roles::find_checkout(&RealFs, cwd)
        .and_then(|root| cwd.strip_prefix(root).ok().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// What a role spawn is built as, for comparing after approval.
fn expected(p: &Prepared) -> approval::ExpectedRole {
    approval::ExpectedRole {
        spawn: p.spawn.clone(),
        source: p.stamp.source,
        manages: p.stamp.manages,
        worktree: p.worktree,
    }
}

fn same_spawn(a: &SpawnAgent, b: &SpawnAgent) -> bool {
    let without_name = |s: &SpawnAgent| {
        let mut l = s.labels.clone();
        l.remove("name");
        l
    };
    a.program == b.program
        && a.args == b.args
        && a.cwd == b.cwd
        && a.env == b.env
        && without_name(a) == without_name(b)
}

impl Connection {
    /// `SpawnRole` (the M4b spec §3): resolved and built on the blocking
    /// pool; an agent's spawn waits for approval as a `Spawn` does, and is
    /// resolved again once approved; a worktree role runs through
    /// git-worktree (which asks for approval itself).
    pub(super) async fn spawn_role(&mut self, id: u64, r: SpawnRole) -> bool {
        let approved = self.approved.remove(&id);
        let expected = self.role_expected.remove(&id);
        let caller = self.caller;
        let state_dir = self.shared.state_dir.clone();
        let req = r.clone();
        let shared = Arc::clone(&self.shared);
        let prepared = blocking(&self.node, move |n| {
            let mut p = prepare(n, &state_dir, caller, &req);
            // The user's: stamped before it starts (ADR 0144). A worktree
            // spawn is stamped by the module's host, in its new worktree.
            if let Ok(p) = &mut p
                && !p.worktree
            {
                stamp::stamp(&shared, n, caller, &mut p.spawn);
            }
            Ok(p)
        })
        .await;
        let p = match prepared {
            Ok(Ok(p)) => p,
            Ok(Err(message)) => return self.respond(id, error(message)).await,
            Err(e) => return self.respond(id, error(e.to_string())).await,
        };
        // Before anything else: a role that changed while its spawn waited
        // is refused, never asked about again (or sent to a worktree).
        if let Some(expected) = expected {
            let now = self::expected(&p);
            if !same_spawn(&expected.spawn, &now.spawn)
                || (expected.source, expected.manages, expected.worktree)
                    != (now.source, now.manages, now.worktree)
            {
                let message = "the role changed while waiting for approval".to_string();
                return self.respond(id, error(message)).await;
            }
        }
        if p.worktree {
            self.spawn_role_in_worktree(id, &r, p);
            return true;
        }
        if let (Caller::Agent(_), Some(timeout)) = (caller, self.node.spawn_approval())
            && !approved
        {
            return Box::pin(self.ask_role_approval(id, r, p, timeout)).await;
        }
        let Some(_admitted) = self.shared.admit() else {
            return self.respond(id, restarting()).await;
        };
        info!(conn = self.id.0, role = ?p.stamp.role, "role spawn");
        if p.spawn.attach {
            return self.spawn_role_attached(id, p).await;
        }
        let Prepared { spawn, stamp, .. } = p;
        let kind = match blocking(&self.node, move |n| n.spawn_role_by(caller, spawn, &stamp)).await
        {
            Ok(info) => response::Kind::Spawned(Box::new(info)),
            Err(e) => error(e.to_string()),
        };
        self.respond(id, kind).await
    }

    /// Asks the user to approve an agent's role spawn: the card names the
    /// role. Once approved, the request comes back with what it was built
    /// as, to be compared with a fresh build.
    async fn ask_role_approval(
        &mut self,
        id: u64,
        r: SpawnRole,
        p: Prepared,
        timeout_secs: u32,
    ) -> bool {
        let caller = self.caller;
        let asked_as = expected(&p);
        let (spawn, stamp) = (p.spawn.clone(), p.stamp);
        let pending = blocking(&self.node, move |n| {
            n.precheck_role_spawn(caller, &spawn, &stamp)
        })
        .await;
        let pending = match pending {
            Ok(pending) => pending,
            Err(e) => return self.respond(id, error(e.to_string())).await,
        };
        let asked = approval::Approved {
            req: Request {
                id,
                kind: Some(request::Kind::SpawnRole(Box::new(r))),
            },
            expected: Some(Box::new(asked_as)),
        };
        let started = approval::ask_pending(
            &self.node,
            caller,
            asked,
            pending,
            timeout_secs,
            self.outbox.clone(),
            self.approved_tx.clone(),
        );
        match started {
            Ok(task) => {
                self.approvals.retain(|t| !t.is_finished());
                self.approvals.push(task);
                true
            }
            Err(message) => self.respond(id, error(message)).await,
        }
    }

    /// A role spawn attached: as [`Connection::spawn_attached`].
    async fn spawn_role_attached(&mut self, id: u64, p: Prepared) -> bool {
        let attached = Arc::clone(&self.attached);
        let conn = self.id;
        let caller = self.caller;
        let Prepared { spawn, stamp, .. } = p;
        let spawned = blocking(&self.node, move |n| {
            let mut started = None;
            let r = n.spawn_role_attached_by(caller, spawn, &stamp, conn, |agent_id| {
                started = Some(agent_id);
                lock(&attached).insert(agent_id);
            });
            Ok((r, started))
        })
        .await;
        let (info, ok, sub) = match spawned {
            Ok((Ok(spawned), _)) => spawned,
            Ok((Err(e), started)) => {
                if let Some(agent_id) = started {
                    lock(&self.attached).remove(&agent_id);
                }
                return self.respond(id, error(e.to_string())).await;
            }
            Err(e) => return self.respond(id, error(e.to_string())).await,
        };
        let agent_id = info.id;
        let reply = response::Kind::SpawnedAttached(Box::new(SpawnedAttached {
            agent: Some(info),
            attached: Some(ok),
        }));
        if !self.respond(id, reply).await {
            return false;
        }
        self.forward(agent_id, sub);
        true
    }

    /// Runs a worktree role's spawn through `git-worktree.new-agent` on a
    /// task of its own, as `RunAction` does: `slug` is the agent's name,
    /// `repo` the resolved cwd. It answers `spawned`, or for an attached
    /// spawn hands the agent back to the loop to attach it.
    fn spawn_role_in_worktree(&mut self, id: u64, r: &SpawnRole, p: Prepared) {
        let start = action::Start {
            node: Arc::clone(&self.node),
            shared: Arc::clone(&self.shared),
            caller: self.caller,
            outbox: self.outbox.clone(),
            conn: self.id.0,
        };
        let role = action::RoleSpawn {
            stamp: p.stamp,
            env: p.spawn.env.clone(),
            subdir: p.subdir.clone(),
        };
        let attach = p.spawn.attach.then(|| self.spawned_tx.clone());
        let run = action::new_agent_request(&p.spawn, &r.worktree_base, &r.worktree_branch);
        action::start_role(start, &self.actions, id, run, role, attach);
    }

    /// Attaches to an agent a worktree role spawn started and answers its
    /// request with `SpawnedAttached`.
    pub(super) async fn attach_spawned(&mut self, id: u64, agent: AgentInfo) -> bool {
        let agent_id = agent.id;
        lock(&self.attached).insert(agent_id);
        let conn = self.id;
        match blocking(&self.node, move |n| n.attach(agent_id, conn)).await {
            Ok((ok, sub)) => {
                let reply = response::Kind::SpawnedAttached(Box::new(SpawnedAttached {
                    agent: Some(agent),
                    attached: Some(ok),
                }));
                if !self.respond(id, reply).await {
                    return false;
                }
                self.forward(agent_id, sub);
                true
            }
            Err(e) => {
                lock(&self.attached).remove(&agent_id);
                // Spawned all the same (it may have exited already): the
                // client attaches itself if it still wants to.
                info!(agent = agent_id, error = %e, "attaching a worktree role agent failed");
                let reply = response::Kind::Spawned(Box::new(agent));
                self.respond(id, reply).await
            }
        }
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

    // ---- SpawnRole (ADR 0133) ----

    use std::time::Duration;

    use fleet_node::roles::Source;
    use fleet_node::scope::Quotas;
    use fleet_proto::{PendingSpawn, RestartAgent};
    use tokio::sync::mpsc;

    use crate::server::tests::{next_response, test_server_conn_in};
    use crate::server::{Connection, Server};

    const SLEEP: &str = r#"program = ["/bin/sh", "-c", "exec sleep 600"]"#;

    struct Fx {
        state: tempfile::TempDir,
        node: Arc<Node>,
        conn: Connection,
        rx: mpsc::Receiver<fleet_proto::Frame>,
        _server: Server,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            self.node.shutdown();
        }
    }

    fn fx(quotas: Quotas) -> Fx {
        let state = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(state.path()).unwrap().with_quotas(quotas));
        let (server, conn, rx) = test_server_conn_in(Arc::clone(&node), state.path());
        Fx {
            state,
            node,
            conn,
            rx,
            _server: server,
        }
    }

    impl Fx {
        fn role(&self, name: &str, body: &str) {
            let dir = self.state.path().join("roles");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{name}.toml")), body).unwrap();
        }

        fn from(&self) -> String {
            self.state.path().to_string_lossy().into_owned()
        }

        async fn call(&mut self, id: u64, kind: request::Kind) -> response::Kind {
            assert!(
                self.conn
                    .handle(Request {
                        id,
                        kind: Some(kind)
                    })
                    .await
            );
            let r = next_response(&mut self.rx).await;
            assert_eq!(r.id, id);
            r.kind.unwrap()
        }

        fn spawn_role(&self, role: &str, vars: &[(&str, &str)]) -> SpawnRole {
            SpawnRole {
                role: role.into(),
                vars: vars
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                from_dir: self.from(),
                ..Default::default()
            }
        }

        /// Spawns user role `name` as the user, directly on the node.
        fn user_spawned(&self, name: &str) -> u64 {
            let r = self.spawn_role(name, &[]);
            let p = prepare(&self.node, self.state.path(), Caller::User, &r).unwrap();
            self.node
                .spawn_role_by(Caller::User, p.spawn, &p.stamp)
                .unwrap()
                .id
        }
    }

    fn spawned(kind: response::Kind) -> AgentInfo {
        match kind {
            response::Kind::Spawned(a) => *a,
            other => panic!("{other:?}"),
        }
    }

    fn error_text(kind: response::Kind) -> String {
        match kind {
            response::Kind::Error(e) => e.message,
            other => panic!("{other:?}"),
        }
    }

    fn show_agent_req(id: u64) -> request::Kind {
        request::Kind::ShowRole(Box::new(ShowRole {
            target: Some(show_role::Target::AgentId(id)),
            from_dir: String::new(),
        }))
    }

    #[tokio::test]
    async fn the_user_spawns_a_role_with_vars_and_its_snapshot_shows() {
        let mut f = fx(Quotas::default());
        f.role(
            "coder",
            &format!(
                "{SLEEP}\ninstructions_text = \"fix #{{issue}}\"\nvars = [\"issue\"]\n\
                 name = \"coder-{{issue}}-{{n}}\"\nlabels = {{ project = \"fleetd\" }}\n\
                 env = {{ STAGE = \"one\" }}\n"
            ),
        );
        let mut r = f.spawn_role("coder", &[("issue", "12")]);
        r.prompt = "start".into();
        r.labels = [("extra".to_string(), "x".to_string())].into();
        let a = spawned(f.call(1, request::Kind::SpawnRole(Box::new(r))).await);
        assert_eq!(
            a.labels.get("fleet.role").map(String::as_str),
            Some("coder")
        );
        assert_eq!(a.labels.get("name").map(String::as_str), Some("coder-12-1"));
        assert_eq!(a.labels.get("project").map(String::as_str), Some("fleetd"));
        assert_eq!(a.labels.get("extra").map(String::as_str), Some("x"));
        assert_eq!(a.program, "/bin/sh");
        assert_eq!(a.args, ["-c", "exec sleep 600", "fix #12\n\nstart"]);
        assert_eq!(a.cwd, f.from());
        // The next one numbers on.
        let b = spawned(
            f.call(
                2,
                request::Kind::SpawnRole(Box::new(f.spawn_role("coder", &[("issue", "12")]))),
            )
            .await,
        );
        assert_eq!(b.labels.get("name").map(String::as_str), Some("coder-12-2"));

        let response::Kind::RoleDetail(d) = f.call(3, show_agent_req(a.id)).await else {
            panic!("not a detail");
        };
        let snap = d.snapshot.unwrap();
        assert_eq!(snap.instructions, "fix #12");
        assert_eq!(snap.prompt, "start");
        assert_eq!(snap.vars.get("issue").map(String::as_str), Some("12"));
        assert_eq!(
            snap.extra_labels.get("extra").map(String::as_str),
            Some("x")
        );
        assert!(!d.changed_since);
        f.role("coder", &format!("{SLEEP}\nvars = [\"issue\"]\n"));
        let response::Kind::RoleDetail(d) = f.call(4, show_agent_req(a.id)).await else {
            panic!("not a detail");
        };
        assert!(d.changed_since);
        // A plain agent has no role.
        let plain = f
            .node
            .spawn(SpawnAgent {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exec sleep 600".into()],
                ..Default::default()
            })
            .unwrap()
            .id;
        let e = error_text(f.call(5, show_agent_req(plain)).await);
        assert_eq!(e, format!("agent {plain} has no role"));
    }

    #[tokio::test]
    async fn a_preset_spawns_as_a_role_too() {
        let mut f = fx(Quotas::default());
        std::fs::write(
            f.state.path().join("config.toml"),
            "[[gui.presets]]\nname = \"Sleepy (long)\"\ncommand = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\n",
        )
        .unwrap();
        let a = spawned(
            f.call(
                1,
                request::Kind::SpawnRole(Box::new(f.spawn_role("sleepy-long", &[]))),
            )
            .await,
        );
        assert_eq!(
            a.labels.get("fleet.role").map(String::as_str),
            Some("sleepy-long")
        );
        assert_eq!(
            f.node.role_of(a.id).unwrap(),
            Some(("sleepy-long".into(), Source::Preset))
        );
    }

    #[tokio::test]
    async fn unknown_roles_and_bad_vars_are_refused() {
        let mut f = fx(Quotas::default());
        f.role("coder", &format!("{SLEEP}\nvars = [\"issue\"]\n"));
        f.role("bad", "program = 3\n");
        let e = error_text(
            f.call(
                1,
                request::Kind::SpawnRole(Box::new(f.spawn_role("nope", &[]))),
            )
            .await,
        );
        assert_eq!(e, "unknown role \"nope\" (fleet role list shows the roles)");
        let e = error_text(
            f.call(
                2,
                request::Kind::SpawnRole(Box::new(f.spawn_role("coder", &[]))),
            )
            .await,
        );
        assert_eq!(e, "role coder needs --var issue=…");
        let e = error_text(
            f.call(
                3,
                request::Kind::SpawnRole(Box::new(f.spawn_role("bad", &[]))),
            )
            .await,
        );
        assert!(e.starts_with("role bad: "), "{e}");
        let mut r = f.spawn_role("coder", &[("issue", "1")]);
        r.labels = [("fleet.role".to_string(), "x".to_string())].into();
        let e = error_text(f.call(4, request::Kind::SpawnRole(Box::new(r))).await);
        assert!(e.contains("reserved"), "{e}");
        assert!(f.node.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn spawnable_by_is_checked_against_the_calling_agents_role() {
        let mut f = fx(Quotas::default());
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role(
            "coder",
            &format!("{SLEEP}\nspawnable_by = [\"user\", \"overseer\"]\n"),
        );
        let o = f.user_spawned("overseer");
        assert_eq!(f.node.reach(o).unwrap(), fleet_node::scope::Reach::Fleet);
        assert_eq!(
            f.node.role_of(o).unwrap(),
            Some(("overseer".into(), Source::User))
        );
        f.conn.caller = Caller::Agent(o);
        let kid = spawned(
            f.call(
                1,
                request::Kind::SpawnRole(Box::new(f.spawn_role("coder", &[]))),
            )
            .await,
        );
        assert_eq!(
            kid.labels.get("fleet.parent").map(String::as_str),
            Some(o.to_string().as_str())
        );
        // Not another overseer.
        let e = error_text(
            f.call(
                2,
                request::Kind::SpawnRole(Box::new(f.spawn_role("overseer", &[]))),
            )
            .await,
        );
        assert_eq!(e, "forbidden: role overseer is spawnable only by the user");
        // A coder (a role, not overseer) may not spawn a coder either.
        f.conn.caller = Caller::Agent(kid.id);
        let e = error_text(
            f.call(
                3,
                request::Kind::SpawnRole(Box::new(f.spawn_role("coder", &[]))),
            )
            .await,
        );
        assert!(
            e.starts_with("forbidden: role coder is spawnable only by"),
            "{e}"
        );
    }

    async fn wait_pending(node: &Node) -> PendingSpawn {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(p) = node.approvals().list().pop() {
                return p;
            }
            assert!(std::time::Instant::now() < deadline, "nothing pending");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn an_agents_role_spawn_waits_for_approval_and_is_resolved_again() {
        let quotas = Quotas {
            spawn_approval: true,
            ..Default::default()
        };
        let mut f = fx(quotas);
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role("coder", SLEEP);
        let o = f.user_spawned("overseer");
        f.conn.caller = Caller::Agent(o);
        let (approved_tx, mut approved_rx) = mpsc::unbounded_channel();
        f.conn.approved_tx = approved_tx;
        // 1: as asked; 2: the command changed; 3: only `worktree` changed
        // (it must be refused, not sent on to ask again in the module).
        for (id, edit) in [
            (1, None),
            (2, Some(r#"program = ["/bin/sh", "-c", "exec sleep 601"]"#)),
            (
                3,
                Some("program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\nworktree = true\n"),
            ),
        ] {
            f.role("coder", SLEEP);
            let r = f.spawn_role("coder", &[]);
            assert!(
                f.conn
                    .handle(Request {
                        id,
                        kind: Some(request::Kind::SpawnRole(Box::new(r))),
                    })
                    .await
            );
            let pending = wait_pending(&f.node).await;
            assert_eq!(pending.role, "coder");
            assert_eq!(
                pending.labels.get("fleet.role").map(String::as_str),
                Some("coder")
            );
            assert_eq!(pending.program, "/bin/sh");
            if let Some(body) = edit {
                f.role("coder", body);
            }
            f.node.approvals().decide(pending.id, true).unwrap();
            let approval::Approved { req, expected } = approved_rx.recv().await.unwrap();
            assert!(expected.is_some());
            f.conn.approved.insert(req.id);
            f.conn.role_expected.insert(req.id, expected.unwrap());
            assert!(f.conn.handle(req).await);
            let r = next_response(&mut f.rx).await;
            assert_eq!(r.id, id);
            let kind = r.kind.unwrap();
            if edit.is_some() {
                assert_eq!(
                    error_text(kind),
                    "the role changed while waiting for approval"
                );
                assert!(f.node.approvals().list().is_empty());
            } else {
                assert_eq!(
                    spawned(kind).labels.get("fleet.role").map(String::as_str),
                    Some("coder")
                );
            }
        }
    }

    #[tokio::test]
    async fn an_attached_role_spawn_answers_spawned_attached() {
        let mut f = fx(Quotas::default());
        f.role("coder", SLEEP);
        let mut r = f.spawn_role("coder", &[]);
        r.attach = true;
        match f.call(1, request::Kind::SpawnRole(Box::new(r))).await {
            response::Kind::SpawnedAttached(s) => {
                let a = s.agent.unwrap();
                assert_eq!(
                    a.labels.get("fleet.role").map(String::as_str),
                    Some("coder")
                );
                assert!(s.attached.is_some());
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_restart_reply_carries_the_snapshot_note() {
        let mut f = fx(Quotas::default());
        f.role("coder", SLEEP);
        let a = f.user_spawned("coder");
        f.node.kill(a).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while f.node.exit_code(a).is_none() {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        std::fs::remove_file(f.state.path().join("roles/coder.toml")).unwrap();
        let req = request::Kind::Restart(RestartAgent {
            agent_id: a,
            ..Default::default()
        });
        match f.call(1, req).await {
            response::Kind::Restarted(r) => assert_eq!(
                r.note,
                "role \"coder\" not found; restarted from its snapshot"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// A `claude` that sleeps: fleetd passes it `--model` (ADR 0170).
    fn fake_claude(f: &Fx) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = f.state.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("claude");
        std::fs::write(&path, "#!/bin/sh\nexec sleep 600\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    async fn wait_exited(node: &Node, id: u64) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while node.exit_code(id).is_none() {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_role_spawn_runs_the_asked_model_and_a_restart_keeps_it() {
        let mut f = fx(Quotas::default());
        let claude = fake_claude(&f);
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"opus\", \"sonnet\"]\n"),
        );
        f.role("plain", &format!("program = [{claude:?}]\n"));
        // The default: the first.
        let a = spawned(
            f.call(
                1,
                request::Kind::SpawnRole(Box::new(f.spawn_role("coder", &[]))),
            )
            .await,
        );
        assert_eq!(a.args, ["--model", "opus"]);
        let mut r = f.spawn_role("coder", &[]);
        r.model = "sonnet".into();
        let b = spawned(f.call(2, request::Kind::SpawnRole(Box::new(r))).await);
        assert_eq!(b.args, ["--model", "sonnet"]);
        let response::Kind::RoleDetail(d) = f.call(3, show_agent_req(b.id)).await else {
            panic!("not a detail");
        };
        assert_eq!(d.snapshot.unwrap().model, "sonnet");
        // Refused: a model the role does not list, or any for a role
        // without models.
        let mut r = f.spawn_role("coder", &[]);
        r.model = "haiku".into();
        let e = error_text(f.call(4, request::Kind::SpawnRole(Box::new(r))).await);
        assert_eq!(
            e,
            "role coder has no model \"haiku\" (its models: opus, sonnet)"
        );
        let mut r = f.spawn_role("plain", &[]);
        r.model = "opus".into();
        let e = error_text(f.call(5, request::Kind::SpawnRole(Box::new(r))).await);
        assert_eq!(e, "role plain takes no model (it lists no models)");
        // The default moves; a restart keeps the agent's model.
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"haiku\", \"sonnet\"]\n"),
        );
        f.node.kill(b.id).unwrap();
        wait_exited(&f.node, b.id).await;
        let req = request::Kind::Restart(RestartAgent {
            agent_id: b.id,
            ..Default::default()
        });
        let c = match f.call(6, req).await {
            response::Kind::Restarted(r) => {
                assert_eq!(r.note, "");
                r.agent.unwrap()
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(c.args, ["--model", "sonnet"]);
        // The role drops it: its current default, with a note.
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"haiku\"]\n"),
        );
        f.node.kill(c.id).unwrap();
        wait_exited(&f.node, c.id).await;
        let req = request::Kind::Restart(RestartAgent {
            agent_id: c.id,
            ..Default::default()
        });
        match f.call(7, req).await {
            response::Kind::Restarted(r) => {
                assert_eq!(
                    r.note,
                    "sonnet is no longer in role \"coder\"'s models; restarted on haiku"
                );
                let d = r.agent.unwrap();
                assert_eq!(d.args, ["--model", "haiku"]);
                let response::Kind::RoleDetail(detail) = f.call(8, show_agent_req(d.id)).await
                else {
                    panic!("not a detail");
                };
                assert_eq!(detail.snapshot.unwrap().model, "haiku");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn the_approval_card_shows_the_model() {
        let quotas = Quotas {
            spawn_approval: true,
            ..Default::default()
        };
        let mut f = fx(quotas);
        let claude = fake_claude(&f);
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"opus\", \"sonnet\"]\n"),
        );
        let o = f.user_spawned("overseer");
        f.conn.caller = Caller::Agent(o);
        let mut r = f.spawn_role("coder", &[]);
        r.model = "sonnet".into();
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(request::Kind::SpawnRole(Box::new(r))),
                })
                .await
        );
        let pending = wait_pending(&f.node).await;
        assert_eq!(pending.role, "coder");
        assert_eq!(pending.model, "sonnet");
        assert_eq!(pending.args, ["--model", "sonnet"]);
    }

    #[tokio::test]
    async fn a_new_default_model_while_waiting_for_approval_is_refused() {
        let quotas = Quotas {
            spawn_approval: true,
            ..Default::default()
        };
        let mut f = fx(quotas);
        let claude = fake_claude(&f);
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"opus\", \"sonnet\"]\n"),
        );
        let o = f.user_spawned("overseer");
        f.conn.caller = Caller::Agent(o);
        let (approved_tx, mut approved_rx) = mpsc::unbounded_channel();
        f.conn.approved_tx = approved_tx;
        // No model asked: the card shows the default...
        let r = f.spawn_role("coder", &[]);
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(request::Kind::SpawnRole(Box::new(r))),
                })
                .await
        );
        let pending = wait_pending(&f.node).await;
        assert_eq!(pending.model, "opus");
        // ...which changes before the user approves.
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"sonnet\", \"opus\"]\n"),
        );
        f.node.approvals().decide(pending.id, true).unwrap();
        let approval::Approved { req, expected } = approved_rx.recv().await.unwrap();
        f.conn.approved.insert(req.id);
        f.conn.role_expected.insert(req.id, expected.unwrap());
        assert!(f.conn.handle(req).await);
        let r = next_response(&mut f.rx).await;
        assert_eq!(
            error_text(r.kind.unwrap()),
            "the role changed while waiting for approval"
        );
    }

    #[tokio::test]
    async fn a_worktree_role_spawns_approval_card_shows_the_model() {
        let quotas = Quotas {
            spawn_approval: true,
            ..Default::default()
        };
        let mut f = fx(quotas);
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let main = worktree_fx(&f, &tmp);
        let claude = fake_claude(&f);
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role(
            "coder",
            &format!("program = [{claude:?}]\nmodels = [\"opus\", \"sonnet\"]\nworktree = true\n"),
        );
        let o = f.user_spawned("overseer");
        f.conn.caller = Caller::Agent(o);
        let mut r = f.spawn_role("coder", &[]);
        r.cwd = main;
        r.name = "modelled".into();
        r.model = "sonnet".into();
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(request::Kind::SpawnRole(Box::new(r))),
                })
                .await
        );
        // Asked inside the module's host (server/action.rs).
        let pending = wait_pending(&f.node).await;
        assert_eq!(pending.role, "coder");
        assert_eq!(pending.model, "sonnet");
        assert_eq!(pending.args, ["--model", "sonnet"]);
        f.node.approvals().decide(pending.id, false).unwrap();
        let r = next_response(&mut f.rx).await;
        assert_eq!(r.id, 1);
    }

    fn git(cwd: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with one commit, and the git-worktree module putting
    /// worktrees under `<tmp>/wt`.
    fn worktree_fx(f: &Fx, tmp: &Path) -> String {
        git(tmp, &["init", "-q", "-b", "main", "repo"]);
        let main = tmp.join("repo");
        std::fs::write(main.join("a.txt"), "a\n").unwrap();
        git(&main, &["add", "-A"]);
        git(&main, &["commit", "-qm", "init"]);
        std::fs::write(
            f.state.path().join("config.toml"),
            format!(
                "[modules.git-worktree]\nroot = \"{}/wt\"\nfetch_base = false\n",
                tmp.display()
            ),
        )
        .unwrap();
        main.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_worktree_role_spawns_through_git_worktree() {
        let mut f = fx(Quotas::default());
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let main = worktree_fx(&f, &tmp);
        f.role(
            "coder",
            &format!(
                "{SLEEP}\nworktree = true\nname = \"coder-{{n}}\"\nenv = {{ STAGE = \"wt\" }}\n"
            ),
        );
        let mut r = f.spawn_role("coder", &[]);
        r.cwd = main.clone();
        let a = spawned(f.call(1, request::Kind::SpawnRole(Box::new(r))).await);
        let wt = format!("{}/wt/coder-1", tmp.display());
        assert_eq!(a.cwd, wt);
        assert_eq!(a.labels.get("git.worktree"), Some(&wt));
        assert_eq!(
            a.labels.get("fleet.role").map(String::as_str),
            Some("coder")
        );
        assert_eq!(a.labels.get("name").map(String::as_str), Some("coder-1"));
        assert!(f.node.role_snapshot(a.id).unwrap().is_some());
        // Asked for one (the role does not say so), attached: the action
        // hands the agent back to the loop, which attaches it.
        f.role("plain", SLEEP);
        let mut r = f.spawn_role("plain", &[]);
        r.cwd = main;
        r.new_worktree = true;
        r.name = "pw".into();
        r.attach = true;
        let (back_tx, mut back_rx) = mpsc::unbounded_channel();
        f.conn.spawned_tx = back_tx;
        assert!(
            f.conn
                .handle(Request {
                    id: 2,
                    kind: Some(request::Kind::SpawnRole(Box::new(r))),
                })
                .await
        );
        let (id, agent) = back_rx.recv().await.unwrap();
        assert_eq!(id, 2);
        assert!(f.conn.attach_spawned(id, *agent).await);
        let r = next_response(&mut f.rx).await;
        assert_eq!(r.id, 2);
        match r.kind.unwrap() {
            response::Kind::SpawnedAttached(s) => {
                let a = s.agent.unwrap();
                assert_eq!(a.cwd, format!("{}/wt/pw", tmp.display()));
                assert_eq!(
                    a.labels.get("fleet.role").map(String::as_str),
                    Some("plain")
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_refused_worktree_role_spawn_takes_the_worktree_back() {
        let quotas = Quotas {
            spawn_approval: true,
            ..Default::default()
        };
        let mut f = fx(quotas);
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let main = worktree_fx(&f, &tmp);
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role("coder", &format!("{SLEEP}\nworktree = true\n"));
        let o = f.user_spawned("overseer");
        f.conn.caller = Caller::Agent(o);
        let mut r = f.spawn_role("coder", &[]);
        r.cwd = main;
        r.name = "denied".into();
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(request::Kind::SpawnRole(Box::new(r))),
                })
                .await
        );
        // Approval is asked once, inside the module's host, naming the
        // role; the worktree exists while it waits.
        let pending = wait_pending(&f.node).await;
        assert_eq!(pending.role, "coder");
        let wt = tmp.join("wt/denied");
        assert!(wt.is_dir());
        f.node.approvals().decide(pending.id, false).unwrap();
        let r = next_response(&mut f.rx).await;
        assert_eq!(r.id, 1);
        let e = error_text(r.kind.unwrap());
        assert!(e.starts_with("forbidden: spawn not approved"), "{e}");
        assert!(!wt.exists());
    }

    #[tokio::test]
    async fn a_worktree_project_role_starts_in_its_folder_inside_the_worktree() {
        let mut f = fx(Quotas::default());
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let main = worktree_fx(&f, &tmp);
        let main_p = Path::new(&main);
        std::fs::create_dir_all(main_p.join("crates/x")).unwrap();
        std::fs::write(main_p.join("crates/x/f.txt"), "f\n").unwrap();
        git(main_p, &["add", "-A"]);
        git(main_p, &["commit", "-qm", "x"]);
        std::fs::create_dir_all(main_p.join(".fleet/roles")).unwrap();
        std::fs::write(
            main_p.join(".fleet/roles/sub.toml"),
            format!("{SLEEP}\nworktree = true\ncwd = \"crates/x\"\n"),
        )
        .unwrap();
        let mut r = f.spawn_role("sub", &[]);
        r.from_dir = main.clone();
        r.name = "subby".into();
        let a = spawned(f.call(1, request::Kind::SpawnRole(Box::new(r))).await);
        assert_eq!(a.cwd, format!("{}/wt/subby/crates/x", tmp.display()));
        assert_eq!(
            a.labels.get("git.worktree"),
            Some(&format!("{}/wt/subby", tmp.display()))
        );
    }

    #[tokio::test]
    async fn a_worktree_role_agent_restarts_in_its_worktree_with_its_role() {
        let mut f = fx(Quotas::default());
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let main = worktree_fx(&f, &tmp);
        f.role("coder", &format!("{SLEEP}\nworktree = true\n"));
        let mut r = f.spawn_role("coder", &[]);
        r.cwd = main;
        r.name = "again".into();
        let a = spawned(f.call(1, request::Kind::SpawnRole(Box::new(r))).await);
        f.node.kill(a.id).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while f.node.exit_code(a.id).is_none() {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let req = request::Kind::Restart(RestartAgent {
            agent_id: a.id,
            ..Default::default()
        });
        let response::Kind::Restarted(r) = f.call(2, req).await else {
            panic!("not restarted");
        };
        assert_eq!(r.note, "");
        let b = r.agent.unwrap();
        assert_eq!(b.cwd, a.cwd);
        assert_eq!(b.labels.get("git.worktree"), a.labels.get("git.worktree"));
        assert_eq!(
            b.labels.get("fleet.role").map(String::as_str),
            Some("coder")
        );
        assert!(f.node.role_snapshot(b.id).unwrap().is_some());
    }

    // ---- ends_on_done (ADR 0175) ----

    use fleet_proto::{MessageKind, ReportedState};

    /// Spawns role `name` as a child of agent `parent`.
    fn child_spawned(f: &Fx, parent: u64, name: &str) -> u64 {
        let r = f.spawn_role(name, &[]);
        let caller = Caller::Agent(parent);
        let p = prepare(&f.node, f.state.path(), caller, &r).unwrap();
        f.node.spawn_role_by(caller, p.spawn, &p.stamp).unwrap().id
    }

    /// `caller`'s unread messages up to an exit report, which is posted
    /// just after the exit code shows (then marked read).
    async fn unread_to_exit(f: &Fx, caller: Caller) -> Vec<fleet_proto::Message> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut got = Vec::new();
        loop {
            got.extend(f.node.inbox(caller, None, 0).unwrap().0);
            if got.iter().any(|m| m.kind() == MessageKind::Exit) {
                return got;
            }
            assert!(std::time::Instant::now() < deadline, "no exit: {got:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn still_running(node: &Node, id: u64) {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(node.exit_code(id), None, "agent {id} was stopped");
    }

    #[tokio::test]
    async fn a_done_report_ends_an_ends_on_done_agent_and_the_parent_reads_it() {
        let f = fx(Quotas::default());
        f.role("lead", SLEEP);
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let lead = f.user_spawned("lead");
        let w = child_spawned(&f, lead, "watcher");
        // working and waiting never end it.
        f.node
            .report(w, ReportedState::ReportedWorking, "watching")
            .unwrap();
        f.node
            .report(w, ReportedState::ReportedWaiting, "CI is slow")
            .unwrap();
        still_running(&f.node, w).await;
        f.node
            .report(w, ReportedState::ReportedDone, "PR #12 merged")
            .unwrap();
        wait_exited(&f.node, w).await;
        let got = unread_to_exit(&f, Caller::Agent(lead)).await;
        let kinds: Vec<_> = got.iter().map(|m| (m.kind(), m.body.as_str())).collect();
        assert_eq!(kinds.len(), 4, "{kinds:?}");
        assert_eq!(kinds[2], (MessageKind::Status, "PR #12 merged"));
        assert_eq!(got[2].status, "done");
        // The exit says it ended on done, not that it crashed.
        assert_eq!(got[3].kind(), MessageKind::Exit);
        assert!(
            got[3]
                .body
                .starts_with("ended on done (stopped by fleetd; exited with code "),
            "{}",
            got[3].body
        );
        // Its history stays: the agent is exited, not removed.
        assert!(f.node.role_snapshot(w).unwrap().is_some());
    }

    #[tokio::test]
    async fn an_error_report_ends_it_too() {
        let f = fx(Quotas::default());
        f.role("lead", SLEEP);
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let lead = f.user_spawned("lead");
        let w = child_spawned(&f, lead, "watcher");
        f.node
            .report(w, ReportedState::ReportedError, "no PR")
            .unwrap();
        wait_exited(&f.node, w).await;
        let got = unread_to_exit(&f, Caller::Agent(lead)).await;
        assert_eq!(got[0].status, "error");
        assert!(
            got[1]
                .body
                .starts_with("ended on error (stopped by fleetd;"),
            "{}",
            got[1].body
        );
    }

    #[tokio::test]
    async fn without_the_key_a_done_report_leaves_the_agent_running() {
        let f = fx(Quotas::default());
        f.role("lead", SLEEP);
        f.role("plain", SLEEP);
        f.role("off", &format!("{SLEEP}\nends_on_done = false\n"));
        let lead = f.user_spawned("lead");
        for role in ["plain", "off"] {
            let a = child_spawned(&f, lead, role);
            f.node.report(a, ReportedState::ReportedDone, "").unwrap();
            still_running(&f.node, a).await;
            // An exit after a done report, without the key, is a plain exit.
            f.node.kill(a).unwrap();
            wait_exited(&f.node, a).await;
            let got = unread_to_exit(&f, Caller::Agent(lead)).await;
            let exit = got.last().unwrap();
            assert_eq!(exit.kind(), MessageKind::Exit);
            assert!(exit.body.starts_with("exited with code "), "{}", exit.body);
        }
        // A plain agent (no role, no snapshot) is not ended either.
        let a = f
            .node
            .spawn(SpawnAgent {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exec sleep 600".into()],
                ..Default::default()
            })
            .unwrap()
            .id;
        f.node.report(a, ReportedState::ReportedDone, "").unwrap();
        still_running(&f.node, a).await;
    }

    #[tokio::test]
    async fn an_old_snapshot_without_the_key_reads_as_false() {
        use prost::Message as _;
        // A snapshot written before the key existed: its spec has no field 16.
        let old = fleet_proto::RoleSnapshot {
            role: Some(fleet_proto::RoleInfo {
                spec: Some(RoleSpec {
                    name: "watcher".into(),
                    program: vec!["/bin/sh".into()],
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let bytes = old.encode_to_vec();
        let back = fleet_proto::RoleSnapshot::decode(bytes.as_slice()).unwrap();
        assert!(!back.role.unwrap().spec.unwrap().ends_on_done);
    }

    #[tokio::test]
    async fn a_restart_keeps_the_key_and_show_and_the_card_carry_it() {
        let mut f = fx(Quotas::default());
        f.role("lead", SLEEP);
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let lead = f.user_spawned("lead");
        let w = child_spawned(&f, lead, "watcher");
        let response::Kind::RoleDetail(d) = f.call(1, show_agent_req(w)).await else {
            panic!("not a detail");
        };
        let spec = d.snapshot.unwrap().role.unwrap().spec.unwrap();
        assert!(spec.ends_on_done);
        f.node.report(w, ReportedState::ReportedDone, "").unwrap();
        wait_exited(&f.node, w).await;
        let req = request::Kind::Restart(RestartAgent {
            agent_id: w,
            ..Default::default()
        });
        let r = match f.call(2, req).await {
            response::Kind::Restarted(r) => r.agent.unwrap(),
            other => panic!("{other:?}"),
        };
        let snap = f.node.role_snapshot(r.id).unwrap().unwrap();
        assert!(snap.role.unwrap().spec.unwrap().ends_on_done);
        // The restarted agent ends on done as well.
        f.node
            .report(r.id, ReportedState::ReportedDone, "")
            .unwrap();
        wait_exited(&f.node, r.id).await;
    }

    #[tokio::test]
    async fn the_approval_card_says_it_ends_on_done() {
        let quotas = Quotas {
            spawn_approval: true,
            ..Default::default()
        };
        let mut f = fx(quotas);
        f.role(
            "overseer",
            &format!("{SLEEP}\nspawnable_by = [\"user\"]\nmanages = \"fleet\"\n"),
        );
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let o = f.user_spawned("overseer");
        f.conn.caller = Caller::Agent(o);
        let r = f.spawn_role("watcher", &[]);
        assert!(
            f.conn
                .handle(Request {
                    id: 1,
                    kind: Some(request::Kind::SpawnRole(Box::new(r))),
                })
                .await
        );
        let pending = wait_pending(&f.node).await;
        assert_eq!(pending.role, "watcher");
        assert!(pending.ends_on_done);
    }

    fn exits(got: &[fleet_proto::Message]) -> Vec<String> {
        got.iter()
            .filter(|m| m.kind() == MessageKind::Exit)
            .map(|m| m.body.clone())
            .collect()
    }

    #[tokio::test]
    async fn a_report_before_the_agent_is_live_stops_it_once_it_is() {
        let f = fx(Quotas::default());
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let r = f.spawn_role("watcher", &[]);
        let p = prepare(&f.node, f.state.path(), Caller::User, &r).unwrap();
        let node = Arc::clone(&f.node);
        let mut early = None;
        // Runs once the agent's row is stored, before it is registered live:
        // the report is stored and must not fail.
        let (a, _ok, _sub) = f
            .node
            .spawn_role_attached_by(
                Caller::User,
                p.spawn,
                &p.stamp,
                fleet_node::node::ConnId(1),
                |id| early = Some(node.report(id, ReportedState::ReportedDone, "early")),
            )
            .unwrap();
        early.expect("before_start ran").unwrap();
        wait_exited(&f.node, a.id).await;
        let got = unread_to_exit(&f, Caller::User).await;
        assert_eq!(got[0].status, "done");
        assert_eq!(
            exits(&got),
            ["ended on done (stopped by fleetd; exited with code 1)"]
        );
    }

    #[tokio::test]
    async fn a_second_report_after_done_never_fails_on_the_stop() {
        let f = fx(Quotas::default());
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        for second in [ReportedState::ReportedDone, ReportedState::ReportedError] {
            let w = f.user_spawned("watcher");
            f.node
                .report(w, ReportedState::ReportedDone, "one")
                .unwrap();
            // Racing the stop: stored, or refused only because it has
            // exited; never a failed stop.
            if let Err(e) = f.node.report(w, second, "two") {
                assert_eq!(e.to_string(), format!("agent {w} is not running"));
            }
            wait_exited(&f.node, w).await;
            let got = unread_to_exit(&f, Caller::User).await;
            let ex = exits(&got);
            assert_eq!(ex.len(), 1, "{ex:?}");
            assert!(
                ex[0].starts_with("ended on done (stopped by fleetd;")
                    || ex[0].starts_with("ended on error (stopped by fleetd;"),
                "{ex:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_old_stored_snapshot_row_does_not_end_and_a_later_kill_is_a_plain_exit() {
        use prost::Message as _;
        let f = fx(Quotas::default());
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let w = f.user_spawned("watcher");
        // Rewrite the stored row as a daemon before the key wrote it: no
        // field 16 in the snapshot's spec.
        let mut snap = f.node.role_snapshot(w).unwrap().unwrap();
        snap.role
            .as_mut()
            .unwrap()
            .spec
            .as_mut()
            .unwrap()
            .ends_on_done = false;
        let bytes = snap.encode_to_vec();
        let db = rusqlite::Connection::open(f.state.path().join("state.db")).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        let n = db
            .execute(
                "UPDATE agent_roles SET snapshot = ?1 WHERE agent_id = ?2",
                (&bytes, w as i64),
            )
            .unwrap();
        assert_eq!(n, 1);
        drop(db);
        f.node.report(w, ReportedState::ReportedDone, "").unwrap();
        still_running(&f.node, w).await;
        // fleetd did not stop it, so its exit does not say so.
        f.node.kill(w).unwrap();
        wait_exited(&f.node, w).await;
        assert_eq!(
            exits(&unread_to_exit(&f, Caller::User).await),
            ["exited with code 1"]
        );
    }

    #[tokio::test]
    async fn a_restart_from_the_snapshot_keeps_the_key_and_a_current_role_without_it_wins() {
        let mut f = fx(Quotas::default());
        f.role("watcher", &format!("{SLEEP}\nends_on_done = true\n"));
        let w = f.user_spawned("watcher");
        f.node.report(w, ReportedState::ReportedDone, "").unwrap();
        wait_exited(&f.node, w).await;
        // The role is gone: restarted from its snapshot, key and all.
        std::fs::remove_file(f.state.path().join("roles/watcher.toml")).unwrap();
        let restart = |id| {
            request::Kind::Restart(RestartAgent {
                agent_id: id,
                ..Default::default()
            })
        };
        let b = match f.call(1, restart(w)).await {
            response::Kind::Restarted(r) => {
                assert_eq!(
                    r.note,
                    "role \"watcher\" not found; restarted from its snapshot"
                );
                r.agent.unwrap().id
            }
            other => panic!("{other:?}"),
        };
        let snap = f.node.role_snapshot(b).unwrap().unwrap();
        assert!(snap.role.unwrap().spec.unwrap().ends_on_done);
        f.node.report(b, ReportedState::ReportedDone, "").unwrap();
        wait_exited(&f.node, b).await;
        // The role is back without the key: the current definition wins.
        f.role("watcher", SLEEP);
        let c = match f.call(2, restart(b)).await {
            response::Kind::Restarted(r) => r.agent.unwrap().id,
            other => panic!("{other:?}"),
        };
        let snap = f.node.role_snapshot(c).unwrap().unwrap();
        assert!(!snap.role.unwrap().spec.unwrap().ends_on_done);
        f.node.report(c, ReportedState::ReportedDone, "").unwrap();
        still_running(&f.node, c).await;
    }
}
