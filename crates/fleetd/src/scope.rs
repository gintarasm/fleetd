//! Who a connection is, and what an agent's requests may touch (ADR 0072,
//! spec §1). The server asks this module at the handshake and for each
//! request from an agent; the user's requests never get here.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use fleet_node::node::Node;
use fleet_node::scope::{Caller, FORBIDDEN_PREFIX, Quotas, Reach};
use fleet_proto::{Event, Frame, SpawnRefused, event, request};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc};
use tracing::warn;

/// The session id of the process at the other end of `stream`: its pid's
/// `getsid`. `None` if the kernel does not say, or the process is gone.
pub(crate) fn peer_session(stream: &UnixStream) -> Option<u32> {
    let pid = stream.peer_cred().ok()?.pid()?;
    if pid <= 0 {
        return None;
    }
    // SAFETY: getsid has no memory-safety preconditions.
    let sid = unsafe { libc::getsid(pid) };
    u32::try_from(sid).ok().filter(|&s| s > 0)
}

/// The caller of a connection from its peer's session and its `Hello`
/// token, with an agent's reach (ADR 0134, fixed for its life; the user's
/// is unused); `Err` refuses the handshake with the reason.
pub(crate) async fn identify(
    node: &Arc<Node>,
    session: Option<u32>,
    token: String,
) -> Result<(Caller, Reach), String> {
    let node = Arc::clone(node);
    tokio::task::spawn_blocking(move || {
        let token = (!token.is_empty()).then_some(token);
        let caller = node.resolve_caller(session, token.as_deref())?;
        let reach = match caller {
            Caller::User => Reach::Descendants,
            Caller::Agent(a) => node
                .reach(a)
                .map_err(|e| format!("reading the agent's role failed: {e}"))?,
        };
        Ok((caller, reach))
    })
    .await
    .unwrap_or_else(|e| Err(format!("identifying the caller failed: {e}")))
}

/// The quotas in `<state_dir>/config.toml` (`[node]`), defaults when the
/// file is missing; a line it cannot use is logged and skipped.
pub(crate) fn read_quotas(state_dir: &Path) -> Quotas {
    let path = state_dir.join("config.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Quotas::default(),
        Err(e) => {
            warn!(path = ?path, error = %e, "reading the config failed; default quotas");
            return Quotas::default();
        }
    };
    let (quotas, warnings) = Quotas::from_config(&text);
    for w in warnings {
        warn!("{w}");
    }
    quotas
}

fn forbidden(what: &str) -> String {
    format!("{FORBIDDEN_PREFIX} {what}")
}

/// What a connection may see and touch: everything for the user; for agent
/// `a`, what it reaches (ADR 0134, 0142): its descendants (`D(a)`, spec
/// §1), with `manages = "fleet"` every agent but itself and the user's root
/// shells, or with `manages = "project"` those of them in its project.
/// Shared by the request loop and the event forwarders.
///
/// Answers are cached per agent id, both ways. An agent's `fleet.parent`
/// never changes (nobody may set `fleet.*`, and a restart keeps the
/// labels), so whether an id is in `D(a)` never changes either. Whether an
/// agent is a root shell can: the user's `SetLabels` may add or drop
/// `kind=shell`; and so can any agent's `project`, `a`'s own included. So a
/// `Fleet` or `Project` view also keeps the node's labels epoch of its last
/// read and re-reads the tree when the epoch has moved; a `Project` view
/// re-reads its reach too (the user may move or unlabel `a`). A miss (an
/// agent spawned since) re-reads the tree, and "no" is cached only for
/// agents the tree has, so an id asked about before it was spawned is not
/// refused for good.
#[derive(Clone)]
pub(crate) struct Scope(Option<Arc<View>>);

pub(crate) struct View {
    node: Arc<Node>,
    agent: u64,
    /// The reach of the last read: the handshake's, or for a `Project`
    /// view the node's at the last tree read.
    reach: Mutex<Reach>,
    /// The handshake gave `Project`, or the agent is a root whose role
    /// manages its project ([`Node::reach_follows_labels`]): re-read the
    /// reach with the tree.
    follows_labels: bool,
    known: Mutex<HashMap<u64, bool>>,
    /// [`Node::labels_epoch`] before the last tree read (`Fleet` and
    /// `Project` only).
    epoch: AtomicU64,
}

/// One read of the tree for a view.
struct Read {
    /// What the agent reaches.
    mine: HashSet<u64>,
    /// Every agent the tree has.
    members: HashSet<u64>,
    /// The labels epoch read before the tree.
    epoch: u64,
    /// The reach the read used.
    reach: Reach,
}

impl View {
    fn reach_now(&self) -> Reach {
        self.reach.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Scope {
    /// The user's: everything.
    #[cfg(test)]
    pub(crate) fn user() -> Scope {
        Scope(None)
    }

    /// `caller`'s, with the reach its handshake read ([`identify`]). A
    /// root agent whose role manages its project follows labels even when
    /// it had no project at the handshake, so the user's label widens it.
    pub(crate) fn new(node: &Arc<Node>, caller: Caller, reach: Reach) -> Scope {
        Scope(match caller {
            Caller::User => None,
            Caller::Agent(agent) => Some(Arc::new(View {
                node: Arc::clone(node),
                agent,
                follows_labels: matches!(reach, Reach::Project(_))
                    || node.reach_follows_labels(agent).unwrap_or_else(|e| {
                        warn!(agent, error = %e, "reading the agent's role failed");
                        false
                    }),
                reach: Mutex::new(reach),
                known: Mutex::new(HashMap::new()),
                epoch: AtomicU64::new(u64::MAX),
            })),
        })
    }

    /// The agent's reach as last read; `None` for the user's.
    pub(crate) fn reach(&self) -> Option<Reach> {
        self.0.as_ref().map(|v| v.reach_now())
    }

    /// What the agent reaches, read from the tree now (and, for a view
    /// that follows labels, its reach first, after the epoch).
    fn read(view: &View) -> std::io::Result<Read> {
        let epoch = view.node.labels_epoch();
        let reach = if view.follows_labels {
            view.node.reach(view.agent)?
        } else {
            view.reach_now()
        };
        let tree = view.node.tree()?;
        let read = Read {
            mine: tree.reachable(view.agent, &reach),
            members: tree.members().clone(),
            epoch,
            reach,
        };
        Ok(read)
    }

    /// The cached answer, unless a `Fleet` or `Project` view's labels
    /// epoch has moved since (a root shell, or a project, may have been
    /// relabelled).
    fn cached(view: &View, id: u64) -> Option<bool> {
        if (view.follows_labels || view.reach_now() != Reach::Descendants)
            && view.epoch.load(Ordering::SeqCst) != view.node.labels_epoch()
        {
            return None;
        }
        Self::cached_raw(view, id)
    }

    fn cached_raw(view: &View, id: u64) -> Option<bool> {
        view.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .copied()
    }

    /// Records a fresh read of the tree: what `a` reaches is in, the rest
    /// of the tree's agents are out, and an id the tree does not have (not
    /// spawned yet, or forgotten) keeps what it had. Answers for `asked`. A
    /// failed read leaves the cache alone and answers no.
    fn learn(view: &View, read: std::io::Result<Read>, asked: Option<u64>) -> bool {
        let read = match read {
            Ok(read) => read,
            Err(e) => {
                warn!(agent = view.agent, error = %e, "reading the agent tree failed");
                return false;
            }
        };
        let mut known = view.known.lock().unwrap_or_else(|e| e.into_inner());
        if view.follows_labels {
            // A new reach makes every cached answer stale, unknown ids'
            // included.
            let mut reach = view.reach.lock().unwrap_or_else(|e| e.into_inner());
            if *reach != read.reach {
                known.clear();
                *reach = read.reach;
            }
        }
        for &id in &read.members {
            known.insert(id, read.mine.contains(&id));
        }
        view.epoch.store(read.epoch, Ordering::SeqCst);
        match asked {
            Some(id) => known.get(&id).copied().unwrap_or(false),
            None => true,
        }
    }

    /// Reads what `a` reaches into the cache (at the handshake, so removals of
    /// agents already in the subtree are recognised).
    pub(crate) async fn warm(&self) {
        if let Some(view) = &self.0 {
            let v = Arc::clone(view);
            let mine = tokio::task::spawn_blocking(move || Self::read(&v))
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e)));
            Self::learn(view, mine, None);
        }
    }

    /// Whether the connection may see agent `id`.
    pub(crate) async fn sees(&self, id: u64) -> bool {
        let Some(view) = &self.0 else {
            return true;
        };
        if let Some(known) = Self::cached(view, id) {
            return known;
        }
        let v = Arc::clone(view);
        let mine = tokio::task::spawn_blocking(move || Self::read(&v))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        Self::learn(view, mine, Some(id))
    }

    /// [`Scope::sees`] without awaiting, for a caller holding a lock: a
    /// miss reads the store on this thread (once per new agent id).
    pub(crate) fn sees_now(&self, id: u64) -> bool {
        let Some(view) = &self.0 else {
            return true;
        };
        if let Some(known) = Self::cached(view, id) {
            return known;
        }
        let mine = Self::read(view);
        Self::learn(view, mine, Some(id))
    }

    /// The cached answer only (yes for the user): for a forgotten agent,
    /// whose row can no longer be read.
    pub(crate) fn sees_now_cached(&self, id: u64) -> bool {
        match &self.0 {
            None => true,
            Some(view) => Self::cached_raw(view, id).unwrap_or(false),
        }
    }

    /// Whether the connection hears of spawns waiting for approval: the
    /// user's only, since only the user approves (ADR 0079).
    pub(crate) fn sees_spawn_approvals(&self) -> bool {
        self.0.is_none()
    }

    /// Whether a refused spawn of `parent`'s is the connection's business:
    /// its own, or one of an agent's it reaches.
    async fn sees_refusal(&self, parent: u64) -> bool {
        match &self.0 {
            Some(view) if view.agent == parent => true,
            _ => self.sees(parent).await,
        }
    }
}

/// What agent `a` (the scope's) may not do with `kind`: the refusal's
/// message, or `None` when the request may go on (spec §1's table).
pub(crate) async fn refusal(scope: &Scope, a: u64, kind: &Option<request::Kind>) -> Option<String> {
    use request::Kind;
    let targets: Vec<u64> = match kind.as_ref()? {
        // Becomes a's child; the node narrows labels and applies quotas.
        Kind::Spawn(_) => return None,
        // Filtered to what a reaches by the node.
        Kind::List(_) => return None,
        // Only drops this connection's own subscription.
        Kind::Detach(_) => return None,
        // Self only by construction: it names no agent, the node takes the
        // caller's.
        Kind::Report(_) => return None,
        // Leases are open to any caller (ADR 0034, 0077): any name, no
        // descendants check. The node answers a release by a non-holder.
        Kind::AcquireLease(_) | Kind::ReleaseLease(_) | Kind::ListLeases(_) => return None,
        // Every agent, `manages = "fleet"` included (ADR 0134).
        Kind::SetLabels(_) => return Some(forbidden("agents cannot change labels")),
        Kind::ReadLogs(_) | Kind::StopLogs(_) => {
            return Some(forbidden("agents cannot read fleetd's log"));
        }
        Kind::RestartDaemon(_) => return Some(forbidden("agents cannot restart fleetd")),
        // Only the user's words close a question (ADR 0078).
        Kind::Answer(_) => return Some(forbidden("only the user answers questions")),
        // Only the user approves spawns (ADR 0079).
        Kind::ListPendingSpawns(_) | Kind::DecideSpawn(_) => {
            return Some(forbidden("only the user approves spawns"));
        }
        // Reads every mailbox's senders and recipients: the GUI's (ADR 0089).
        Kind::ListMessageEdges(_) => return Some(forbidden("agents cannot read every mailbox")),
        // Reads every agent's output: the user's search (ADR 0098).
        Kind::SearchOutput(_) => {
            return Some(forbidden("agents cannot search every agent's output"));
        }
        // The node primitives are for the user and for modules (ADR 0091,
        // 0025): an agent already has a shell.
        Kind::Exec(_) | Kind::ReadFile(_) | Kind::ListDir(_) => {
            return Some(forbidden("agents cannot use the node's exec, read or list"));
        }
        Kind::Attach(r) => vec![r.agent_id],
        Kind::Input(r) => vec![r.agent_id],
        Kind::Resize(r) => vec![r.agent_id],
        Kind::Kill(r) => vec![r.agent_id],
        Kind::ReadHistory(r) => vec![r.agent_id],
        Kind::Restart(r) => vec![r.agent_id],
        // With `exited_only`, the node keeps to what a reaches.
        Kind::Forget(r) => r.ids.clone(),
        // The node checks the recipients (what a reaches, a's parent, the
        // user) and keeps a broadcast to them (ADR 0076, 0134).
        Kind::SendMessage(_) => return None,
        // The caller's own mailbox.
        Kind::ReadInbox(_) => return None,
        // Modules (ADR 0092): the host checks the action's callers, its
        // params' scope (`agent` params in a's reach) and runs it as a.
        Kind::ListActions(_) | Kind::RunAction(_) => return None,
        // Named agents must be in a's reach; none means all of it.
        Kind::Wait(r) => r.agent_ids.clone(),
        // Roles (M4b): any caller may read them; the project's from any
        // folder it names (an agent has a shell that can read it anyway).
        Kind::ListRoles(_) => return None,
        // By name: as `ListRoles`. By agent: that agent's snapshot, so the
        // agent must be in reach, or be the caller itself (reading only, ADR 0136).
        Kind::ShowRole(r) => match r.target {
            Some(fleet_proto::show_role::Target::AgentId(id)) if id != a => vec![id],
            _ => return None,
        },
        // Agents are not meant to edit roles (0130 §1; ADR 0131).
        Kind::SaveRole(_) => return Some(forbidden("agents cannot write roles")),
        // The handler checks the role's `spawnable_by` against the caller
        // and then spawns as `Spawn` does (narrowing, quotas, approval).
        Kind::SpawnRole(_) => return None,
        // Only the user manages modules (ADR 0180 §4, 0182): installing
        // one trusts its code, and listing one shows its pins.
        Kind::ModuleList(_)
        | Kind::ModuleAdd(_)
        | Kind::ModuleUpdate(_)
        | Kind::ModuleRemove(_)
        | Kind::ModuleEnable(_)
        | Kind::ModuleDisable(_)
        | Kind::ModuleReload(_) => return Some(forbidden("only the user manages modules")),
        // Terminal panes are the user's UI (ADR 0187), not agents'.
        Kind::OpenPane(_) | Kind::PaneInput(_) | Kind::PaneResize(_) | Kind::ClosePane(_) => {
            return Some(forbidden("only the user opens terminal panes"));
        }
    };
    for id in targets {
        if !scope.sees(id).await {
            return Some(forbidden(&match scope.reach() {
                Some(Reach::Fleet | Reach::Project(_)) => {
                    format!("agent {id} is not in agent {a}'s reach")
                }
                _ => format!("agent {id} is not a descendant of agent {a}"),
            }));
        }
    }
    None
}

/// Forwards status reports of agents in its scope to the connection as
/// `AgentReported` events (a report is screen-adjacent text: it must not
/// bypass the descendants-only rule, ADR 0072).
pub(crate) async fn forward_reported(
    mut reported: broadcast::Receiver<fleet_proto::AgentReported>,
    outbox: mpsc::Sender<Frame>,
    scope: Scope,
) {
    loop {
        match reported.recv().await {
            Ok(ev) => {
                if !scope.sees(ev.agent_id).await {
                    continue;
                }
                let frame = Frame::Event(Event {
                    kind: Some(event::Kind::Reported(Box::new(ev))),
                });
                if outbox.send(frame).await.is_err() {
                    return;
                }
            }
            // The next list (or report) carries the latest; a miss only
            // delays a dot.
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Forwards refused spawns (in its scope) to the connection as `SpawnRefused` events.
pub(crate) async fn forward_refused(
    mut refused: broadcast::Receiver<SpawnRefused>,
    outbox: mpsc::Sender<Frame>,
    scope: Scope,
) {
    loop {
        match refused.recv().await {
            Ok(ev) => {
                if !scope.sees_refusal(ev.parent).await {
                    continue;
                }
                let frame = Frame::Event(Event {
                    kind: Some(event::Kind::SpawnRefused(ev)),
                });
                if outbox.send(frame).await.is_err() {
                    return;
                }
            }
            // A refusal is a few seconds' notice; missing some is fine.
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use fleet_proto::{
        AnswerQuestion, Attach, DecideSpawn, Exec, ForgetAgents, KillAgent, ListDir,
        ListMessageEdges, ListPendingSpawns, ModuleAdd, ModuleDisable, ModuleEnable, ModuleList,
        ModuleReload, ModuleRemove, ModuleUpdate, ReadFile, ReadHistory, ReadLogs, Resize,
        RestartAgent, RestartDaemon, SearchOutput, SendInput, SetLabels, SpawnAgent, StopLogs,
        Wait,
    };
    use request::Kind;

    fn sleeper(labels: &[(&str, &str)]) -> SpawnAgent {
        SpawnAgent {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 600".into()],
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            ..Default::default()
        }
    }

    /// The requests that name agent `id`.
    fn targeting(id: u64) -> Vec<Kind> {
        vec![
            Kind::Attach(Attach {
                agent_id: id,
                ..Default::default()
            }),
            Kind::Input(SendInput {
                agent_id: id,
                ..Default::default()
            }),
            Kind::Resize(Resize {
                agent_id: id,
                ..Default::default()
            }),
            Kind::Kill(KillAgent { agent_id: id }),
            Kind::ReadHistory(ReadHistory {
                agent_id: id,
                ..Default::default()
            }),
            Kind::Restart(RestartAgent {
                agent_id: id,
                ..Default::default()
            }),
            Kind::Forget(Box::new(ForgetAgents {
                ids: vec![id],
                ..Default::default()
            })),
            Kind::Wait(Box::new(Wait {
                agent_ids: vec![id],
                ..Default::default()
            })),
        ]
    }

    /// The requests no agent may make, whatever it reaches.
    fn user_only(id: u64) -> Vec<Kind> {
        vec![
            Kind::SetLabels(SetLabels {
                agent_id: id,
                ..Default::default()
            }),
            Kind::ReadLogs(ReadLogs::default()),
            Kind::StopLogs(StopLogs::default()),
            Kind::RestartDaemon(RestartDaemon::default()),
            Kind::Answer(AnswerQuestion {
                agent_id: id,
                ..Default::default()
            }),
            Kind::ListPendingSpawns(ListPendingSpawns::default()),
            Kind::DecideSpawn(DecideSpawn::default()),
            Kind::ListMessageEdges(ListMessageEdges::default()),
            Kind::SearchOutput(SearchOutput::default()),
            Kind::Exec(Exec::default().into()),
            Kind::ReadFile(ReadFile::default()),
            Kind::ListDir(ListDir::default()),
            Kind::ModuleList(ModuleList::default()),
            Kind::ModuleAdd(ModuleAdd::default()),
            Kind::ModuleUpdate(ModuleUpdate::default()),
            Kind::ModuleRemove(ModuleRemove::default()),
            Kind::ModuleEnable(ModuleEnable::default()),
            Kind::ModuleDisable(ModuleDisable::default()),
            Kind::ModuleReload(ModuleReload::default()),
            Kind::OpenPane(Default::default()),
            Kind::PaneInput(Default::default()),
            Kind::PaneResize(Default::default()),
            Kind::ClosePane(Default::default()),
        ]
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        node: Arc<Node>,
        /// The overseer (`Fleet`), a root the user started.
        o: u64,
        /// Another root of the user's, and its child.
        other: u64,
        kid: u64,
        /// The user's root shell.
        shell: u64,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.node.shutdown();
        }
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let o = node.spawn(sleeper(&[])).unwrap().id;
        node.set_reach_for_test(o, Reach::Fleet);
        let other = node.spawn(sleeper(&[])).unwrap().id;
        let kid = node
            .spawn_by(Caller::Agent(other), sleeper(&[]))
            .unwrap()
            .id;
        let shell = node.spawn(sleeper(&[("kind", "shell")])).unwrap().id;
        Fixture {
            _dir: dir,
            node,
            o,
            other,
            kid,
            shell,
        }
    }

    async fn scope_of(f: &Fixture, a: u64) -> Scope {
        let scope = Scope::new(&f.node, Caller::Agent(a), f.node.reach(a).unwrap());
        scope.warm().await;
        scope
    }

    /// Spawns user role `lead` (`manages = "project"`, written into the
    /// node's state folder) as the user, with `labels`.
    pub(crate) fn spawn_project_lead(node: &Node, labels: &[(&str, &str)]) -> u64 {
        use fleet_node::roles::{self, Ask, Context, RealFs};
        let dir = node.state_dir().join("roles");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lead.toml"),
            "program = [\"/bin/sh\", \"-c\", \"exec sleep 600\"]\n\
             spawnable_by = [\"user\"]\nmanages = \"project\"\n",
        )
        .unwrap();
        let ctx = Context {
            state_dir: node.state_dir(),
            lookup_dir: None,
            program_dirs: &[],
            modules: Ok(&[]),
        };
        let role = roles::resolve(&RealFs, &ctx, "lead").expect("the role resolves");
        let ask = Ask {
            from_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let b = roles::build(&role, &ask, Path::new("/home"), &[], 1).unwrap();
        let mut req = SpawnAgent {
            program: b.program,
            args: b.args,
            env: b.env.into_iter().collect(),
            labels: b.labels.into_iter().collect(),
            ..Default::default()
        };
        for (k, v) in labels {
            req.labels.insert((*k).into(), (*v).into());
        }
        node.spawn_role_by(Caller::User, req, &b.stamp).unwrap().id
    }

    /// A project overseer `o` (`project=a`), `same` (`a`), `other` (`b`)
    /// and the user's root shell in `a`.
    struct Project {
        _dir: tempfile::TempDir,
        node: Arc<Node>,
        o: u64,
        same: u64,
        other: u64,
        shell: u64,
    }

    impl Drop for Project {
        fn drop(&mut self) {
            self.node.shutdown();
        }
    }

    fn project() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let o = spawn_project_lead(&node, &[("project", "a")]);
        let same = node.spawn(sleeper(&[("project", "a")])).unwrap().id;
        let other = node.spawn(sleeper(&[("project", "b")])).unwrap().id;
        let shell = node
            .spawn(sleeper(&[("kind", "shell"), ("project", "a")]))
            .unwrap()
            .id;
        Project {
            _dir: dir,
            node,
            o,
            same,
            other,
            shell,
        }
    }

    fn set_project(node: &Node, id: u64, v: &str) {
        node.set_labels(id, [("project".to_string(), v.to_string())].into(), &[])
            .unwrap();
    }

    #[tokio::test]
    async fn a_project_agent_acts_on_its_project_only() {
        let f = project();
        let scope = Scope::new(&f.node, Caller::Agent(f.o), f.node.reach(f.o).unwrap());
        scope.warm().await;
        assert_eq!(scope.reach(), Some(Reach::Project("a".into())));
        assert!(scope.sees(f.same).await);
        for kind in targeting(f.same) {
            assert_eq!(
                refusal(&scope, f.o, &Some(kind.clone())).await,
                None,
                "{kind:?}"
            );
        }
        for id in [f.other, f.shell, f.o] {
            assert!(!scope.sees(id).await, "{id}");
            assert!(!scope.sees_now(id), "{id}");
            for kind in targeting(id) {
                let e = refusal(&scope, f.o, &Some(kind.clone())).await;
                assert_eq!(
                    e.as_deref(),
                    Some(
                        format!(
                            "{FORBIDDEN_PREFIX} agent {id} is not in agent {}'s reach",
                            f.o
                        )
                        .as_str()
                    ),
                    "{kind:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_project_agent_still_cannot_make_the_users_requests() {
        let f = project();
        let scope = Scope::new(&f.node, Caller::Agent(f.o), f.node.reach(f.o).unwrap());
        assert!(!scope.sees_spawn_approvals());
        for kind in user_only(f.same) {
            let e = refusal(&scope, f.o, &Some(kind.clone())).await;
            let e = e.unwrap_or_else(|| panic!("{kind:?} was let through"));
            assert!(e.starts_with(FORBIDDEN_PREFIX), "{kind:?}: {e}");
        }
    }

    #[tokio::test]
    async fn a_relabel_re_reads_the_project_reach() {
        let f = project();
        let scope = Scope::new(&f.node, Caller::Agent(f.o), f.node.reach(f.o).unwrap());
        scope.warm().await;
        assert!(scope.sees(f.same).await && !scope.sees(f.other).await);
        // The user moves agents between projects: the cached answers go.
        set_project(&f.node, f.same, "b");
        set_project(&f.node, f.other, "a");
        assert!(!scope.sees(f.same).await, "moved out");
        assert!(scope.sees_now(f.other), "moved in");
        // A root shell moved into the project stays out.
        set_project(&f.node, f.shell, "a");
        assert!(!scope.sees(f.shell).await);
        // The user moves the overseer itself.
        set_project(&f.node, f.o, "b");
        assert!(scope.sees(f.same).await && !scope.sees(f.other).await);
        assert_eq!(scope.reach(), Some(Reach::Project("b".into())));
        // And takes its project away: descendants only.
        f.node
            .set_labels(f.o, fleet_node::store::Labels::new(), &["project".into()])
            .unwrap();
        assert!(!scope.sees(f.same).await);
        assert_eq!(scope.reach(), Some(Reach::Descendants));
        // Given one back, it reaches that project again.
        set_project(&f.node, f.o, "a");
        assert!(scope.sees(f.other).await);
    }

    #[tokio::test]
    async fn a_project_views_forwarded_reports_follow_a_relabel() {
        let f = project();
        let scope = Scope::new(&f.node, Caller::Agent(f.o), f.node.reach(f.o).unwrap());
        scope.warm().await;
        let (tx, rx) = broadcast::channel(8);
        let (out, mut frames) = mpsc::channel(8);
        let task = tokio::spawn(forward_reported(rx, out, scope));
        let report = |agent_id| fleet_proto::AgentReported {
            agent_id,
            reported: None,
        };
        let next = |frames: &mut mpsc::Receiver<Frame>| match frames.try_recv() {
            Ok(Frame::Event(Event {
                kind: Some(event::Kind::Reported(r)),
            })) => Some(r.agent_id),
            _ => None,
        };
        tx.send(report(f.same)).unwrap();
        tx.send(report(f.other)).unwrap();
        tx.send(report(f.same)).unwrap();
        let mut got = Vec::new();
        while got.len() < 2 {
            match tokio::time::timeout(std::time::Duration::from_secs(10), frames.recv()).await {
                Ok(Some(Frame::Event(Event {
                    kind: Some(event::Kind::Reported(r)),
                }))) => got.push(r.agent_id),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(got, [f.same, f.same], "not the other project's");
        // The user moves `same` out and `other` in.
        set_project(&f.node, f.same, "b");
        set_project(&f.node, f.other, "a");
        tx.send(report(f.same)).unwrap();
        tx.send(report(f.other)).unwrap();
        match tokio::time::timeout(std::time::Duration::from_secs(10), frames.recv()).await {
            Ok(Some(Frame::Event(Event {
                kind: Some(event::Kind::Reported(r)),
            }))) => assert_eq!(r.agent_id, f.other),
            other => panic!("{other:?}"),
        }
        assert_eq!(next(&mut frames), None);
        task.abort();
    }

    #[tokio::test]
    async fn a_project_lead_without_a_project_widens_when_the_user_labels_it() {
        let f = project();
        let bare = spawn_project_lead(&f.node, &[]);
        let scope = Scope::new(&f.node, Caller::Agent(bare), f.node.reach(bare).unwrap());
        scope.warm().await;
        assert_eq!(scope.reach(), Some(Reach::Descendants));
        assert!(!scope.sees(f.same).await);
        set_project(&f.node, bare, "a");
        assert!(scope.sees(f.same).await);
        assert_eq!(scope.reach(), Some(Reach::Project("a".into())));
        assert!(!scope.sees(f.o).await, "never another overseer");
    }

    #[tokio::test]
    async fn a_fleet_agent_acts_on_agents_outside_its_subtree() {
        let f = fixture();
        let scope = scope_of(&f, f.o).await;
        assert_eq!(scope.reach(), Some(Reach::Fleet));
        for id in [f.other, f.kid] {
            assert!(scope.sees(id).await, "{id}");
            for kind in targeting(id) {
                assert_eq!(
                    refusal(&scope, f.o, &Some(kind.clone())).await,
                    None,
                    "{kind:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_fleet_agent_is_refused_on_itself_and_the_users_root_shells() {
        let f = fixture();
        let scope = scope_of(&f, f.o).await;
        for id in [f.o, f.shell] {
            assert!(!scope.sees(id).await, "{id}");
            assert!(!scope.sees_now(id), "{id}");
            for kind in targeting(id) {
                let e = refusal(&scope, f.o, &Some(kind.clone())).await;
                let e = e.unwrap_or_else(|| panic!("{kind:?} on {id} was let through"));
                assert_eq!(
                    e,
                    format!(
                        "{FORBIDDEN_PREFIX} agent {id} is not in agent {}'s reach",
                        f.o
                    ),
                    "{kind:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_fleet_agent_still_cannot_make_the_users_requests() {
        let f = fixture();
        let scope = scope_of(&f, f.o).await;
        assert!(!scope.sees_spawn_approvals());
        // On an agent it reaches, too: SetLabels stays refused (ADR 0134).
        for kind in user_only(f.other) {
            let e = refusal(&scope, f.o, &Some(kind.clone())).await;
            let e = e.unwrap_or_else(|| panic!("{kind:?} was let through"));
            assert!(e.starts_with(FORBIDDEN_PREFIX), "{kind:?}: {e}");
        }
    }

    #[tokio::test]
    async fn no_agent_sets_or_removes_fleet_role() {
        let f = fixture();
        for a in [f.o, f.other] {
            let scope = scope_of(&f, a).await;
            for kind in [
                Kind::SetLabels(SetLabels {
                    agent_id: f.kid,
                    set: [("fleet.role".to_string(), "overseer".to_string())].into(),
                    ..Default::default()
                }),
                Kind::SetLabels(SetLabels {
                    agent_id: f.kid,
                    remove: vec!["fleet.role".into()],
                    ..Default::default()
                }),
            ] {
                let e = refusal(&scope, a, &Some(kind)).await;
                assert_eq!(
                    e.as_deref(),
                    Some(format!("{FORBIDDEN_PREFIX} agents cannot change labels").as_str())
                );
            }
        }
    }

    #[tokio::test]
    async fn an_agent_reads_its_own_role_and_no_one_elses_out_of_reach() {
        let f = fixture();
        let show = |id| {
            Some(Kind::ShowRole(Box::new(fleet_proto::ShowRole {
                target: Some(fleet_proto::show_role::Target::AgentId(id)),
                from_dir: String::new(),
            })))
        };
        // Either reach: itself (ADR 0136).
        for a in [f.o, f.other, f.kid] {
            let scope = scope_of(&f, a).await;
            assert_eq!(refusal(&scope, a, &show(a)).await, None, "{a}");
        }
        // Anyone else still has to be in reach.
        let scope = scope_of(&f, f.kid).await;
        for id in [f.o, f.other, f.shell] {
            let e = refusal(&scope, f.kid, &show(id)).await;
            assert!(e.is_some_and(|e| e.starts_with(FORBIDDEN_PREFIX)), "{id}");
        }
        let fleet = scope_of(&f, f.o).await;
        assert!(refusal(&fleet, f.o, &show(f.shell)).await.is_some());
    }

    #[tokio::test]
    async fn a_descendants_agent_keeps_the_m3_scope_and_wording() {
        let f = fixture();
        let scope = scope_of(&f, f.other).await;
        assert_eq!(scope.reach(), Some(Reach::Descendants));
        assert!(scope.sees(f.kid).await);
        for id in [f.o, f.shell, f.other] {
            assert!(!scope.sees(id).await, "{id}");
            let e = refusal(&scope, f.other, &Some(targeting(id).remove(3))).await;
            assert_eq!(
                e.as_deref(),
                Some(
                    format!(
                        "{FORBIDDEN_PREFIX} agent {id} is not a descendant of agent {}",
                        f.other
                    )
                    .as_str()
                )
            );
        }
    }

    #[tokio::test]
    async fn the_fleet_caches_answers_stay_stable_across_spawns() {
        let f = fixture();
        let scope = scope_of(&f, f.o).await;
        // Warmed: the agents there at the handshake are known.
        assert!(scope.sees_now_cached(f.other));
        assert!(scope.sees_now_cached(f.kid));
        // Spawned since: a miss re-reads the tree.
        let late = f.node.spawn(sleeper(&[])).unwrap().id;
        let late_shell = f.node.spawn(sleeper(&[("kind", "shell")])).unwrap().id;
        let late_kid = f
            .node
            .spawn_by(Caller::Agent(f.o), sleeper(&[]))
            .unwrap()
            .id;
        assert!(scope.sees(late).await);
        assert!(!scope.sees(late_shell).await);
        assert!(scope.sees_now(late_kid));
        // Asked again, after more spawns: the same answers.
        f.node.spawn(sleeper(&[])).unwrap();
        for _ in 0..2 {
            assert!(scope.sees(f.other).await);
            assert!(scope.sees(late).await);
            assert!(!scope.sees(late_shell).await);
            assert!(!scope.sees(f.shell).await);
            assert!(!scope.sees(f.o).await);
        }
        // A forgotten agent keeps its cached answer.
        f.node.kill(late).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while f.node.exit_code(late).is_none() {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        f.node
            .forget(&[late], false, &Default::default(), None)
            .unwrap();
        assert!(scope.sees_now_cached(late));
    }

    #[tokio::test]
    async fn a_relabelled_root_shell_changes_the_fleet_answer_at_once() {
        let f = fixture();
        let scope = scope_of(&f, f.o).await;
        assert!(scope.sees(f.other).await);
        assert!(!scope.sees(f.shell).await);
        // The user makes `other` a root shell and `shell` an agent.
        let shell: Vec<String> = vec!["kind".into()];
        f.node
            .set_labels(f.other, [("kind".into(), "shell".into())].into(), &[])
            .unwrap();
        f.node
            .set_labels(f.shell, Default::default(), &shell)
            .unwrap();
        assert!(!scope.sees(f.other).await, "now a root shell");
        assert!(!scope.sees_now(f.other));
        assert!(scope.sees(f.shell).await, "no longer one");
        let e = refusal(&scope, f.o, &Some(targeting(f.other).remove(3))).await;
        assert!(e.is_some_and(|e| e.contains("reach")));
        // Still the same answers on the next ask (cached again).
        assert!(!scope.sees(f.other).await);
        assert!(scope.sees(f.shell).await);
    }

    #[tokio::test]
    async fn an_id_asked_about_before_its_spawn_is_not_refused_for_good() {
        let f = fixture();
        for a in [f.o, f.other] {
            let scope = scope_of(&f, a).await;
            let next = f.node.list().unwrap().iter().map(|x| x.id).max().unwrap() + 1;
            for id in next..next + 3 {
                assert!(!scope.sees(id).await, "{id} does not exist yet");
                assert!(!scope.sees_now(id));
            }
            let kid = f.node.spawn_by(Caller::Agent(a), sleeper(&[])).unwrap().id;
            assert!((next..next + 3).contains(&kid), "{kid}");
            assert!(scope.sees(kid).await, "agent {a}: its new child {kid}");
            assert_eq!(
                refusal(&scope, a, &Some(targeting(kid).remove(3))).await,
                None
            );
        }
    }

    #[tokio::test]
    async fn a_fleet_agent_hears_of_refused_spawns_and_reports_of_any_agent() {
        let f = fixture();
        let scope = scope_of(&f, f.o).await;
        assert!(scope.sees_refusal(f.other).await);
        assert!(scope.sees_refusal(f.o).await, "its own");
        assert!(!scope.sees_refusal(f.shell).await);
        let plain = scope_of(&f, f.kid).await;
        assert!(!plain.sees_refusal(f.other).await);
    }
}
