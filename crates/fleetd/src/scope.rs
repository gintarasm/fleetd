//! Who a connection is, and what an agent's requests may touch (ADR 0072,
//! spec §1). The server asks this module at the handshake and for each
//! request from an agent; the user's requests never get here.

use std::collections::{HashMap, HashSet};
use std::path::Path;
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
/// `a`, what it reaches (ADR 0134): its descendants (`D(a)`, spec §1), or
/// with `manages = "fleet"` every agent but itself and the user's root
/// shells. Shared by the request loop and the event forwarders.
///
/// Answers are cached per agent id for the connection's life, both ways:
/// an agent's `fleet.parent` never changes (agents cannot relabel, and a
/// restart keeps the labels), so whether an id is in `D(a)` never changes
/// either; nor does whether it is a root shell (fixed at spawn), and the
/// reach is fixed for `a`'s life. A miss (an agent spawned since) re-reads
/// the tree.
#[derive(Clone)]
pub(crate) struct Scope(Option<Arc<View>>);

pub(crate) struct View {
    node: Arc<Node>,
    agent: u64,
    reach: Reach,
    known: Mutex<HashMap<u64, bool>>,
}

impl Scope {
    /// The user's: everything.
    #[cfg(test)]
    pub(crate) fn user() -> Scope {
        Scope(None)
    }

    /// `caller`'s, with the reach its handshake read ([`identify`]).
    pub(crate) fn new(node: &Arc<Node>, caller: Caller, reach: Reach) -> Scope {
        Scope(match caller {
            Caller::User => None,
            Caller::Agent(agent) => Some(Arc::new(View {
                node: Arc::clone(node),
                agent,
                reach,
                known: Mutex::new(HashMap::new()),
            })),
        })
    }

    /// The agent's reach; `None` for the user's.
    pub(crate) fn reach(&self) -> Option<Reach> {
        self.0.as_ref().map(|v| v.reach)
    }

    /// What the agent reaches, read from the tree now.
    fn read(view: &View) -> std::io::Result<HashSet<u64>> {
        view.node
            .tree()
            .map(|t| t.reachable(view.agent, view.reach))
    }

    fn cached(view: &View, id: u64) -> Option<bool> {
        view.known
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .copied()
    }

    /// Records a fresh read of the tree: what `a` reaches is in, `asked`
    /// (if not in it) is out. A failed read leaves the cache alone and answers no.
    fn learn(view: &View, mine: std::io::Result<HashSet<u64>>, asked: Option<u64>) -> bool {
        let mine = match mine {
            Ok(mine) => mine,
            Err(e) => {
                warn!(agent = view.agent, error = %e, "reading the agent tree failed");
                return false;
            }
        };
        let mut known = view.known.lock().unwrap_or_else(|e| e.into_inner());
        for &id in &mine {
            known.insert(id, true);
        }
        match asked {
            Some(id) => *known.entry(id).or_insert(false),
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
            Some(view) => Self::cached(view, id).unwrap_or(false),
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
        // The node primitives are for the user and for workflows (ADR 0091,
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
        // Workflows (ADR 0092): the host checks the action's callers, its
        // params' scope (`agent` params in a's reach) and runs it as a.
        Kind::ListActions(_) | Kind::RunAction(_) => return None,
        // Named agents must be in a's reach; none means all of it.
        Kind::Wait(r) => r.agent_ids.clone(),
    };
    for id in targets {
        if !scope.sees(id).await {
            return Some(forbidden(&match scope.reach() {
                Some(Reach::Fleet) => format!("agent {id} is not in agent {a}'s reach"),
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
mod tests {
    use super::*;
    use fleet_proto::{
        AnswerQuestion, Attach, DecideSpawn, Exec, ForgetAgents, KillAgent, ListDir,
        ListMessageEdges, ListPendingSpawns, ReadFile, ReadHistory, ReadLogs, Resize, RestartAgent,
        RestartDaemon, SearchOutput, SendInput, SetLabels, SpawnAgent, StopLogs, Wait,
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
