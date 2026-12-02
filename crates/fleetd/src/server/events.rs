//! Module events and timers in the daemon (ADR 0185): the dispatcher of
//! the live registry's build, and the task that feeds it from the node.
//!
//! Nothing runs while no loaded module subscribes: no task, no broadcast
//! receiver. Otherwise one forwarding task reads the node's broadcasts
//! (exits, reports, mailbox notices, spawn approvals, starts and label
//! changes), which are never sent from a PTY, input or render path, and
//! publishes each as an event; publishing only queues, so a slow module
//! never holds this task up. The dispatcher follows the registry: a new
//! build (a `fleet module` change, a `config.toml` save seen at the next
//! use) stops the old one and starts its own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use fleet_module::events::{Dispatcher, Event, EventData, MakeHost, Status};
use fleet_module::package::LOCAL_NODE;
use fleet_module::{ActionError, Host, Labels, ModuleInfo, Params};
use fleet_node::approval::ApprovalEvent;
use fleet_node::mailbox::Notice;
use fleet_node::node::{AgentChange, Node};
use fleet_proto::ReportedState;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};

use super::Shared;
use super::action::{Actions, Loaded, event_host};

/// The running delivery of one build.
struct Running {
    /// The build it serves (held: its handlers' hosts read its settings).
    build: Arc<Loaded>,
    /// Each module's settings in that build, to tell a later build's
    /// modules theirs changed.
    settings: HashMap<String, Result<Params, String>>,
    /// Feeds `dispatcher`; aborted when this is dropped.
    forwarder: Option<JoinHandle<()>>,
    _dispatcher: Option<Arc<Dispatcher>>,
    /// Dropped with this: a handler's spawn waiting for approval is
    /// withdrawn, as when an action's connection closes.
    _closed: watch::Sender<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(f) = &self.forwarder {
            f.abort();
        }
        // Now, not when the aborted forwarder lets its `Arc` go.
        if let Some(d) = &self._dispatcher {
            d.stop();
        }
    }
}

/// The daemon's event delivery: at most one [`Running`].
#[derive(Default)]
pub(super) struct Events {
    running: Mutex<Option<Running>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Events {
    /// Whether a dispatcher runs (for tests).
    #[cfg(test)]
    pub(super) fn running(&self) -> bool {
        lock(&self.running)
            .as_ref()
            .is_some_and(|r| r._dispatcher.is_some())
    }

    /// Stops delivery (no enabled module is left).
    fn stop(&self) {
        let old = lock(&self.running).take();
        if old.is_some_and(|r| r._dispatcher.is_some()) {
            info!("module events stopped");
        }
    }

    /// Makes delivery follow `loaded`: unchanged if it already does; else
    /// the old dispatcher stops and, if a module of `loaded` subscribes, a
    /// new one starts (inside a tokio runtime only).
    /// A `loaded` that is no longer the current build (a caller that
    /// finished building after a `fleet module` change swapped in another)
    /// is ignored.
    pub(super) fn follow(&self, shared: &Arc<Shared>, node: &Arc<Node>, loaded: &Arc<Loaded>) {
        let mut running = lock(&self.running);
        if let Some(r) = running.as_ref()
            && Arc::ptr_eq(&r.build, loaded)
        {
            return;
        }
        if !shared
            .actions
            .current()
            .is_some_and(|c| Arc::ptr_eq(&c, loaded))
        {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let previous = running.take();
        let (closed, closed_rx) = watch::channel(());
        let hosts = Arc::new(DaemonHosts {
            node: Arc::clone(node),
            shared: Arc::downgrade(shared),
            loaded: Arc::clone(loaded),
            closed: closed_rx,
        });
        let _enter = rt.enter();
        let dispatcher = match &loaded.registry {
            Ok(r) => r.dispatcher(hosts).map(Arc::new),
            Err(_) => None,
        };
        let settings = loaded.settings_map().clone();
        if let Some(d) = &dispatcher {
            info!(modules = ?d.modules().collect::<Vec<_>>(), "module events started");
            // Settings that changed since the previous build.
            if let Some(prev) = &previous {
                for (module, now) in &settings {
                    if prev.settings.get(module).is_some_and(|was| was != now) {
                        d.publish(&Event {
                            node: LOCAL_NODE.into(),
                            agent: None,
                            labels: Labels::new(),
                            data: EventData::ModuleSettings {
                                module: module.clone(),
                            },
                        });
                    }
                }
            }
        } else if previous.as_ref().is_some_and(|r| r._dispatcher.is_some()) {
            info!("module events stopped");
        }
        drop(previous);
        let forwarder = dispatcher
            .as_ref()
            .map(|d| tokio::spawn(forward(Arc::clone(node), Arc::clone(d))));
        *running = Some(Running {
            build: Arc::clone(loaded),
            settings,
            forwarder,
            _dispatcher: dispatcher,
            _closed: closed,
        });
    }
}

/// Brings delivery up to date with the enabled modules: with none, it
/// stops (and nothing is built); else it follows the current build, built
/// now if needed. Run at startup and after each `fleet module` change.
pub(super) async fn refresh(shared: &Arc<Shared>, node: &Arc<Node>) {
    let n = Arc::clone(node);
    let enabled = tokio::task::spawn_blocking(move || {
        n.modules()
            .map(|recs| recs.iter().any(|r| r.enabled))
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    if !enabled {
        shared.events.stop();
        return;
    }
    let loaded = Actions::loaded_async(shared, node).await;
    shared.events.follow(shared, node, &loaded);
}

/// Hosts for handlers: the node, acting as the user (ADR 0185).
struct DaemonHosts {
    node: Arc<Node>,
    /// Weak: `Shared` holds the dispatcher that holds this.
    shared: Weak<Shared>,
    loaded: Arc<Loaded>,
    closed: watch::Receiver<()>,
}

impl MakeHost for DaemonHosts {
    fn host(&self, module: &ModuleInfo, node: &str) -> Option<Box<dyn Host>> {
        // Until M6, every event is the controller's own node.
        debug_assert_eq!(node, LOCAL_NODE);
        // `None` only while the daemon is going away.
        let shared = self.shared.upgrade()?;
        Some(Box::new(event_host(
            &self.node,
            &shared,
            &self.loaded,
            module,
            self.closed.clone(),
        )))
    }

    fn failed(&self, module: &str, error: ActionError) {
        warn!(module, error = %error, "module event handler failed");
    }
}

fn status(s: i32) -> Option<Status> {
    match ReportedState::try_from(s).ok()? {
        ReportedState::ReportedWorking => Some(Status::Working),
        ReportedState::ReportedWaiting => Some(Status::Waiting),
        ReportedState::ReportedDone => Some(Status::Done),
        ReportedState::ReportedError => Some(Status::Error),
        ReportedState::Unspecified => None,
    }
}

/// A broadcast's next item; `None` once closed. A lag is logged and
/// skipped (those events are lost, like a full queue's).
async fn next<T: Clone>(rx: &mut broadcast::Receiver<T>, what: &str) -> Option<T> {
    loop {
        match rx.recv().await {
            Ok(v) => return Some(v),
            Err(RecvError::Lagged(n)) => {
                warn!(source = what, missed = n, "module events fell behind");
            }
            Err(RecvError::Closed) => return None,
        }
    }
}

/// Reads the node's broadcasts and publishes them as events.
async fn forward(node: Arc<Node>, d: Arc<Dispatcher>) {
    // Each agent's labels as last seen, so an event about an agent that
    // was forgotten (or replaced by a restart) since still carries them.
    // Fed by starts and label changes; an agent's entry goes with its exit.
    let mut labels: HashMap<u64, Labels> = HashMap::new();
    let mut exits = node.exit_events();
    let mut reports = node.report_events();
    let mut notices = node.notices();
    let mut changes = node.change_events();
    let mut approvals = node.approvals().events();
    loop {
        let (agent, data): (u64, Vec<EventData>) = tokio::select! {
            // In the order things happen to an agent: started, labelled,
            // reported, exited (a report and the exit it causes, ADR 0175,
            // are both ready at once).
            biased;
            c = next(&mut changes, "agents") => {
                match c {
                    None => return,
                    Some(AgentChange::Spawned(a)) => (a, vec![EventData::Spawned]),
                    Some(AgentChange::Labels(a)) => {
                        labels.remove(&a);
                        (a, vec![EventData::Labels])
                    }
                }
            }
            r = next(&mut reports, "reports") => {
                let Some(r) = r else { return };
                let Some((s, message)) = r
                    .reported
                    .and_then(|rep| Some((status(rep.state)?, rep.message)))
                else {
                    continue;
                };
                (r.agent_id, vec![
                    EventData::Reported { state: s, message },
                    EventData::State(s),
                ])
            }
            e = next(&mut exits, "exits") => {
                let Some(e) = e else { return };
                (e.agent_id, vec![
                    EventData::Exited { code: e.exit_code },
                    EventData::State(Status::Exited),
                ])
            }
            n = next(&mut notices, "mailboxes") => {
                match n {
                    None => return,
                    Some(Notice::Message { recipient: Some(agent) }) => {
                        (agent, vec![EventData::Message])
                    }
                    Some(_) => continue,
                }
            }
            p = next(&mut approvals, "approvals") => {
                match p {
                    None => return,
                    Some(ApprovalEvent::Pending(p)) => {
                        (p.parent, vec![EventData::SpawnPending { request: p.id }])
                    }
                    Some(ApprovalEvent::Decided(_)) => continue,
                }
            }
        };
        let exited = data.iter().any(|e| matches!(e, EventData::Exited { .. }));
        let data: Vec<_> = data.into_iter().filter(|e| d.wants(e.kind())).collect();
        if !data.is_empty() {
            let have = match labels.get(&agent) {
                Some(l) => l.clone(),
                None => {
                    let l = labels_of(&node, agent).await;
                    labels.insert(agent, l.clone());
                    l
                }
            };
            for data in data {
                d.publish(&Event {
                    node: LOCAL_NODE.into(),
                    agent: Some(agent),
                    labels: have.clone(),
                    data,
                });
            }
        }
        if exited {
            labels.remove(&agent);
        }
    }
}

async fn labels_of(node: &Arc<Node>, agent: u64) -> Labels {
    let node = Arc::clone(node);
    match tokio::task::spawn_blocking(move || node.labels_of(agent)).await {
        Ok(Ok(Some(labels))) => labels.into_iter().collect(),
        _ => Labels::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use fleet_module::events::{Delivery, EventKind, EventSub, Subscriptions};
    use fleet_module::{ActionCall, ActionOutcome, BoxFuture, ExecRequest, Manifest, Module};
    use fleet_node::node::{ConnId, StreamItem};
    use fleet_proto::{ActionSpec, SendMessage, SpawnAgent};
    use tokio::sync::mpsc;

    use super::*;
    use crate::server::tests::test_server_conn_in;

    /// Records what it gets; `hang` handlers never finish.
    struct Watch {
        subs: Subscriptions,
        hang: bool,
        exec: bool,
        seen: mpsc::UnboundedSender<Delivery>,
    }

    impl Module for Watch {
        fn id(&self) -> &str {
            "watch"
        }
        fn manifest(&self) -> Result<Manifest, String> {
            Manifest::parse(&["exec:true"])
        }
        fn actions(&self) -> Vec<ActionSpec> {
            Vec::new()
        }
        fn run<'a>(
            &'a self,
            _host: &'a dyn Host,
            _call: ActionCall,
        ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
            Box::pin(async { Err(ActionError::failed("none")) })
        }
        fn subscriptions(&self) -> Subscriptions {
            self.subs.clone()
        }
        fn settings(&self) -> Vec<fleet_proto::ParamSpec> {
            vec![fleet_proto::ParamSpec {
                key: "context".into(),
                kind: fleet_proto::ParamKind::ParamString as i32,
                ..Default::default()
            }]
        }
        fn handle<'a>(
            &'a self,
            host: &'a dyn Host,
            d: Delivery,
        ) -> BoxFuture<'a, Result<(), ActionError>> {
            Box::pin(async move {
                if self.hang {
                    std::future::pending::<()>().await;
                }
                if self.exec {
                    // A host call as the user reaches the node.
                    let out = host
                        .exec(ExecRequest {
                            argv: vec!["true".into()],
                            cwd: "/".into(),
                            ..Default::default()
                        })
                        .await?;
                    assert_eq!(out.exit_code, Some(0));
                }
                let _ = self.seen.send(d);
                Ok(())
            })
        }
    }

    fn subs(on: &[&str], selector: &[(&str, &str)]) -> Subscriptions {
        Subscriptions {
            events: on
                .iter()
                .map(|on| EventSub {
                    on: EventKind::parse(on).unwrap(),
                    selector: selector
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                })
                .collect(),
            timers: Vec::new(),
        }
    }

    struct Fx {
        _dir: tempfile::TempDir,
        node: Arc<Node>,
        shared: Arc<Shared>,
        _server: super::super::Server,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            self.node.shutdown();
        }
    }

    fn fx(modules: Vec<Arc<dyn Module>>) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let node = Arc::new(Node::open(dir.path()).unwrap());
        let (server, _conn, _rx) = test_server_conn_in(Arc::clone(&node), dir.path());
        server.shared.actions.preset(modules);
        Fx {
            _dir: dir,
            node,
            shared: Arc::clone(&server.shared),
            _server: server,
        }
    }

    fn watch(
        on: &[&str],
        selector: &[(&str, &str)],
        hang: bool,
    ) -> (Arc<Watch>, mpsc::UnboundedReceiver<Delivery>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let w = Watch {
            subs: subs(on, selector),
            hang,
            exec: !hang,
            seen: tx,
        };
        (Arc::new(w), rx)
    }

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

    async fn next(rx: &mut mpsc::UnboundedReceiver<Delivery>) -> Event {
        let d = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("an event within 10s")
            .unwrap();
        match d {
            Delivery::Event { event, .. } => event,
            other => panic!("{other:?}"),
        }
    }

    /// Runs `f` on the blocking pool (the node blocks).
    async fn on_node<T: Send + 'static>(
        node: &Arc<Node>,
        f: impl FnOnce(&Node) -> T + Send + 'static,
    ) -> T {
        let node = Arc::clone(node);
        tokio::task::spawn_blocking(move || f(&node)).await.unwrap()
    }

    #[tokio::test]
    async fn nothing_runs_while_no_module_subscribes() {
        let (quiet, _rx) = watch(&[], &[], false);
        let f = fx(vec![quiet]);
        Actions::loaded_async(&f.shared, &f.node).await;
        assert!(!f.shared.events.running());
        // With no module installed, a refresh builds nothing.
        let g = fx(Vec::new());
        refresh(&g.shared, &g.node).await;
        assert_eq!(g.shared.actions.builds(), 0);
        assert!(!g.shared.events.running());
    }

    #[tokio::test]
    async fn the_nodes_agent_events_reach_a_subscribed_module_through_its_selector() {
        let (w, mut rx) = watch(
            &[
                "agent.spawned",
                "agent.labels",
                "agent.reported",
                "agent.state",
                "agent.message",
                "agent.exited",
            ],
            &[("project", "infra")],
            false,
        );
        let f = fx(vec![w]);
        Actions::loaded_async(&f.shared, &f.node).await;
        assert!(f.shared.events.running());

        let other = on_node(&f.node, |n| {
            n.spawn(sleeper(&[("project", "web")])).unwrap().id
        })
        .await;
        let a = on_node(&f.node, |n| {
            n.spawn(sleeper(&[("project", "infra")])).unwrap().id
        })
        .await;
        let e = next(&mut rx).await;
        assert_eq!(
            (e.agent, &e.data),
            (Some(a), &EventData::Spawned),
            "not {other}'s"
        );
        assert_eq!(e.node, LOCAL_NODE);
        assert_eq!(e.labels.get("project").map(String::as_str), Some("infra"));

        on_node(&f.node, move |n| {
            n.set_labels(a, [("x".to_string(), "1".to_string())].into(), &[])
                .unwrap()
        })
        .await;
        let e = next(&mut rx).await;
        assert_eq!(e.data, EventData::Labels);
        assert_eq!(e.labels.get("x").map(String::as_str), Some("1"));

        on_node(&f.node, move |n| {
            n.report(a, ReportedState::ReportedWaiting, "hi").unwrap()
        })
        .await;
        let got = [next(&mut rx).await.data, next(&mut rx).await.data];
        assert!(got.contains(&EventData::Reported {
            state: Status::Waiting,
            message: "hi".into()
        }));
        assert!(got.contains(&EventData::State(Status::Waiting)));

        on_node(&f.node, move |n| {
            n.send_message(
                fleet_node::scope::Caller::User,
                &SendMessage {
                    body: "yo".into(),
                    agent_ids: vec![a],
                    ..Default::default()
                },
            )
            .unwrap()
        })
        .await;
        assert_eq!(next(&mut rx).await.data, EventData::Message);

        on_node(&f.node, move |n| n.kill(a).unwrap()).await;
        let mut got = Vec::new();
        while got.len() < 2 {
            let e = next(&mut rx).await;
            if matches!(
                e.data,
                EventData::Exited { .. } | EventData::State(Status::Exited)
            ) {
                got.push(e.data);
            }
        }
        assert!(got.contains(&EventData::State(Status::Exited)));
    }

    #[tokio::test]
    async fn a_hung_handler_holds_up_no_agent_output() {
        let (w, _rx) = watch(&["agent.spawned", "agent.state", "agent.exited"], &[], true);
        let f = fx(vec![w]);
        Actions::loaded_async(&f.shared, &f.node).await;
        assert!(f.shared.events.running());
        for _ in 0..3 {
            on_node(&f.node, |n| n.spawn(sleeper(&[])).unwrap()).await;
        }
        let talker = SpawnAgent {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "sleep 0.3; echo hello-pty; exec sleep 600".into(),
            ],
            ..Default::default()
        };
        let id = on_node(&f.node, move |n| n.spawn(talker).unwrap().id).await;
        let (_, mut sub) = on_node(&f.node, move |n| n.attach(id, ConnId(7)).unwrap()).await;
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !String::from_utf8_lossy(&seen).contains("hello-pty") {
                match sub.recv().await {
                    Some(StreamItem::Output(b)) => seen.extend_from_slice(&b),
                    Some(_) => {}
                    None => panic!("stream ended"),
                }
            }
        })
        .await
        .expect("the agent's output arrives while the handler hangs");
    }

    #[tokio::test]
    async fn a_new_build_replaces_the_dispatcher_and_tells_changed_settings() {
        let (w, mut rx) = watch(&["module.settings"], &[], false);
        let f = fx(vec![w]);
        let config = f.shared.state_dir.join("config.toml");
        std::fs::write(&config, "[modules.watch]\ncontext = \"a\"\n").unwrap();
        let first = Actions::loaded_async(&f.shared, &f.node).await;
        let ptr = |e: &Events| lock(&e.running).as_ref().map(|r| Arc::as_ptr(&r.build));
        assert_eq!(ptr(&f.shared.events), Some(Arc::as_ptr(&first)));

        // The same settings: no event.
        let n = Arc::clone(&f.node);
        let s = Arc::clone(&f.shared);
        let same = tokio::task::spawn_blocking(move || s.actions.rebuild(&n))
            .await
            .unwrap();
        f.shared.events.follow(&f.shared, &f.node, &same);
        assert_eq!(ptr(&f.shared.events), Some(Arc::as_ptr(&same)));

        // A save is seen at the next use, which starts a new dispatcher
        // and tells the module.
        std::fs::write(&config, "[modules.watch]\ncontext = \"bb\"\n").unwrap();
        let second = Actions::loaded_async(&f.shared, &f.node).await;
        assert!(!Arc::ptr_eq(&same, &second));
        assert_eq!(ptr(&f.shared.events), Some(Arc::as_ptr(&second)));
        let e = next(&mut rx).await;
        assert_eq!(
            e.data,
            EventData::ModuleSettings {
                module: "watch".into()
            }
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.try_recv().is_err(), "once");
    }

    #[tokio::test]
    async fn a_build_that_is_no_longer_current_is_not_followed() {
        let (w, _rx) = watch(&["agent.spawned"], &[], false);
        let f = fx(vec![w]);
        let old = Actions::loaded_async(&f.shared, &f.node).await;
        let (n, s) = (Arc::clone(&f.node), Arc::clone(&f.shared));
        let new = tokio::task::spawn_blocking(move || s.actions.rebuild(&n))
            .await
            .unwrap();
        f.shared.events.follow(&f.shared, &f.node, &new);
        // A caller that built `old` before the swap follows it late.
        f.shared.events.follow(&f.shared, &f.node, &old);
        let following = lock(&f.shared.events.running)
            .as_ref()
            .map(|r| Arc::clone(&r.build))
            .unwrap();
        assert!(Arc::ptr_eq(&following, &new));
    }
}
