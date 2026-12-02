//! Events and timers with native test modules (ADR 0185).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use fleet_proto::ActionSpec;
use tokio::sync::mpsc;

use super::queue::Queue;
use super::*;
use crate::error::ActionError;
use crate::fake::FakeHost;
use crate::host::{BoxFuture, Caller, ExecRequest, Host};
use crate::manifest::Manifest;
use crate::registry::{ActionCall, ActionOutcome, Module, ModuleInfo, Registry};

/// What a test module's handler does.
#[derive(Clone, Copy)]
enum Act {
    /// Sends the delivery to the test.
    Record,
    /// Never finishes.
    Hang,
    /// Hangs on its first delivery only.
    HangOnce,
    /// Runs `git` through the host, then records.
    ExecGit,
}

struct Watcher {
    id: &'static str,
    caps: &'static [&'static str],
    subs: Subscriptions,
    act: Act,
    seen: mpsc::UnboundedSender<(String, Delivery)>,
    calls: Mutex<u32>,
    exec: Mutex<Vec<Result<(), ActionError>>>,
}

impl Module for Watcher {
    fn id(&self) -> &str {
        self.id
    }
    fn manifest(&self) -> Result<Manifest, String> {
        Manifest::parse(self.caps)
    }
    fn actions(&self) -> Vec<ActionSpec> {
        Vec::new()
    }
    fn run<'a>(
        &'a self,
        _host: &'a dyn Host,
        _call: ActionCall,
    ) -> BoxFuture<'a, Result<ActionOutcome, ActionError>> {
        Box::pin(async { Err(ActionError::failed("no actions")) })
    }
    fn subscriptions(&self) -> Subscriptions {
        self.subs.clone()
    }
    fn handle<'a>(
        &'a self,
        host: &'a dyn Host,
        delivery: Delivery,
    ) -> BoxFuture<'a, Result<(), ActionError>> {
        Box::pin(async move {
            let first = {
                let mut n = self.calls.lock().unwrap();
                *n += 1;
                *n == 1
            };
            match self.act {
                Act::Hang => std::future::pending().await,
                Act::HangOnce if first => std::future::pending().await,
                Act::ExecGit => {
                    let r = host
                        .exec(ExecRequest {
                            argv: vec!["git".into()],
                            cwd: "/".into(),
                            ..Default::default()
                        })
                        .await
                        .map(|_| ());
                    self.exec.lock().unwrap().push(r);
                }
                _ => {}
            }
            let _ = self.seen.send((self.id.to_owned(), delivery));
            Ok(())
        })
    }
}

type Seen = mpsc::UnboundedReceiver<(String, Delivery)>;

fn watcher(
    id: &'static str,
    events: &[(&str, &[(&str, &str)])],
    timers: &[(&str, Schedule)],
    act: Act,
) -> (Arc<Watcher>, Seen) {
    let (tx, rx) = mpsc::unbounded_channel();
    let subs = Subscriptions {
        events: events
            .iter()
            .map(|(on, sel)| EventSub {
                on: EventKind::parse(on).unwrap(),
                selector: sel
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            })
            .collect(),
        timers: timers
            .iter()
            .map(|(name, schedule)| Timer {
                name: name.to_string(),
                schedule: schedule.clone(),
            })
            .collect(),
    };
    let w = Watcher {
        id,
        caps: &[],
        subs,
        act,
        seen: tx,
        calls: Mutex::new(0),
        exec: Mutex::new(Vec::new()),
    };
    (Arc::new(w), rx)
}

/// Hands out fake hosts and records failures and the nodes asked for.
#[derive(Default)]
struct Hosts {
    failed: Mutex<Vec<(String, String)>>,
    nodes: Mutex<Vec<String>>,
}

impl MakeHost for Hosts {
    fn host(&self, _module: &ModuleInfo, node: &str) -> Option<Box<dyn Host>> {
        self.nodes.lock().unwrap().push(node.to_owned());
        Some(Box::new(FakeHost::new(Caller::User)))
    }
    fn failed(&self, module: &str, error: ActionError) {
        self.failed
            .lock()
            .unwrap()
            .push((module.to_owned(), error.to_string()));
    }
}

fn start(modules: Vec<Arc<dyn Module>>) -> (Dispatcher, Arc<Hosts>) {
    let hosts = Arc::new(Hosts::default());
    let registry = Registry::new(modules).unwrap();
    let d = registry
        .dispatcher(Arc::clone(&hosts) as Arc<dyn MakeHost>)
        .expect("a module subscribes");
    (d, hosts)
}

fn event(agent: u64, labels: &[(&str, &str)], data: EventData) -> Event {
    Event {
        node: "local".into(),
        agent: Some(agent),
        labels: labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        data,
    }
}

fn state(agent: u64, labels: &[(&str, &str)], s: Status) -> Event {
    event(agent, labels, EventData::State(s))
}

async fn next(seen: &mut Seen) -> (String, Delivery) {
    tokio::time::timeout(Duration::from_secs(1), seen.recv())
        .await
        .expect("a delivery within a second")
        .expect("the module is still there")
}

/// Lets every ready task run.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_selector_filters_by_the_agents_labels() {
    let (infra, mut seen) = watcher(
        "infra",
        &[("agent.state", &[("project", "infra")])],
        &[],
        Act::Record,
    );
    let (d, _) = start(vec![infra]);
    d.publish(&state(1, &[("project", "web")], Status::Working));
    d.publish(&state(
        2,
        &[("project", "infra"), ("name", "x")],
        Status::Done,
    ));
    d.publish(&event(3, &[("project", "infra")], EventData::Spawned));
    let (_, got) = next(&mut seen).await;
    assert_eq!(
        got,
        Delivery::Event {
            event: state(2, &[("project", "infra"), ("name", "x")], Status::Done),
            missed: 0
        }
    );
    settle().await;
    assert!(seen.try_recv().is_err(), "nothing else matched");
}

#[tokio::test(start_paused = true)]
async fn an_empty_selector_takes_every_agent_and_settings_go_to_their_module_only() {
    let (a, mut seen_a) = watcher(
        "a",
        &[("agent.exited", &[]), ("module.settings", &[])],
        &[],
        Act::Record,
    );
    let (b, mut seen_b) = watcher("b", &[("module.settings", &[])], &[], Act::Record);
    let (d, _) = start(vec![a, b]);
    assert!(d.wants(EventKind::AgentExited));
    assert!(!d.wants(EventKind::AgentLabels));
    assert!(!d.needs_labels(EventKind::AgentExited));
    d.publish(&event(7, &[], EventData::Exited { code: 3 }));
    let (_, got) = next(&mut seen_a).await;
    assert!(matches!(got, Delivery::Event { event, .. } if event.agent == Some(7)));
    d.publish(&Event {
        node: "local".into(),
        agent: None,
        labels: Default::default(),
        data: EventData::ModuleSettings { module: "b".into() },
    });
    let (who, _) = next(&mut seen_b).await;
    assert_eq!(who, "b");
    settle().await;
    assert!(seen_a.try_recv().is_err(), "a's settings did not change");
}

#[tokio::test(start_paused = true)]
async fn a_slow_handler_does_not_delay_another_modules_events() {
    let (slow, _seen_slow) = watcher("slow", &[("agent.state", &[])], &[], Act::Hang);
    let (fast, mut seen_fast) = watcher("fast", &[("agent.state", &[])], &[], Act::Record);
    let (d, _) = start(vec![slow, fast]);
    for i in 0..3 {
        // Synchronous: the publisher never waits for a module.
        d.publish(&state(i, &[], Status::Working));
    }
    for i in 0..3 {
        let (_, got) = next(&mut seen_fast).await;
        assert!(matches!(got, Delivery::Event { event, .. } if event.agent == Some(i)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_handler_is_dropped_after_its_timeout_and_the_next_one_runs() {
    let (m, mut seen) = watcher("m", &[("agent.state", &[])], &[], Act::HangOnce);
    let (d, hosts) = start(vec![m]);
    d.publish(&state(1, &[], Status::Working));
    settle().await;
    d.publish(&state(2, &[], Status::Working));
    tokio::time::advance(HANDLER_TIMEOUT + Duration::from_millis(1)).await;
    let (_, got) = next(&mut seen).await;
    assert!(matches!(got, Delivery::Event { event, .. } if event.agent == Some(2)));
    let failed = hosts.failed.lock().unwrap().clone();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, "m");
    assert!(failed[0].1.contains("timed out"), "{failed:?}");
}

#[tokio::test(start_paused = true)]
async fn a_handlers_host_is_checked_and_reaches_the_events_node() {
    let (m, mut seen) = watcher("m", &[("agent.labels", &[])], &[], Act::ExecGit);
    let (d, hosts) = start(vec![Arc::clone(&m) as Arc<dyn Module>]);
    let mut e = event(1, &[], EventData::Labels);
    e.node = "far".into();
    d.publish(&e);
    next(&mut seen).await;
    let exec = m.exec.lock().unwrap().clone();
    assert!(
        matches!(&exec[..], [Err(ActionError::Forbidden(why))] if why.contains("exec:git")),
        "{exec:?}"
    );
    assert_eq!(*hosts.nodes.lock().unwrap(), ["far"]);
}

#[test]
fn the_queue_coalesces_per_agent_and_kind_and_counts_what_it_folded() {
    let q = Queue::new(8);
    q.push_event(state(1, &[], Status::Working));
    q.push_event(state(2, &[], Status::Working));
    q.push_event(state(1, &[], Status::Waiting));
    q.push_event(event(1, &[], EventData::Exited { code: 0 }));
    q.push_event(state(1, &[], Status::Done));
    assert_eq!(q.len(), 3, "agent 1's states folded into one");
    assert_eq!(
        q.try_pop(),
        Some(Delivery::Event {
            event: state(1, &[], Status::Done),
            missed: 2
        }),
        "the latest, in the first one's place"
    );
    assert_eq!(
        q.try_pop(),
        Some(Delivery::Event {
            event: state(2, &[], Status::Working),
            missed: 0
        })
    );
    assert!(matches!(
        q.try_pop(),
        Some(Delivery::Event { event, missed: 0 }) if event.kind() == EventKind::AgentExited
    ));
    assert_eq!(q.try_pop(), None);
}

#[test]
fn a_late_state_does_not_replace_an_exit() {
    let q = Queue::new(8);
    q.push_event(state(1, &[], Status::Exited));
    q.push_event(state(1, &[], Status::Done));
    assert_eq!(
        q.try_pop(),
        Some(Delivery::Event {
            event: state(1, &[], Status::Exited),
            missed: 1
        })
    );
    assert_eq!(q.try_pop(), None);
}

#[test]
fn a_full_queue_drops_the_oldest_and_the_next_delivery_says_how_many() {
    let q = Queue::new(2);
    q.push_event(state(1, &[], Status::Working));
    q.push_event(state(1, &[], Status::Waiting)); // folds: missed 1
    q.push_event(state(2, &[], Status::Working));
    q.push_event(state(3, &[], Status::Working)); // drops agent 1's (1 + 1 missed)
    q.push_event(state(4, &[], Status::Working)); // drops agent 2's
    assert_eq!(q.len(), 2);
    assert_eq!(
        q.try_pop(),
        Some(Delivery::Event {
            event: state(3, &[], Status::Working),
            missed: 3
        })
    );
    assert_eq!(q.try_pop().map(|d| d.missed()), Some(0), "counted once");
}

#[tokio::test(start_paused = true)]
async fn an_overflowing_module_gets_the_latest_per_agent_and_the_missed_count() {
    let (m, mut seen) = watcher("m", &[("agent.state", &[])], &[], Act::HangOnce);
    let (d, _) = start(vec![m]);
    d.publish(&state(99, &[], Status::Working)); // the one it hangs on
    settle().await;
    for agent in 0..(QUEUE_CAPACITY as u64 + 10) {
        for s in [Status::Working, Status::Waiting, Status::Done] {
            d.publish(&state(agent, &[], s));
        }
    }
    tokio::time::advance(HANDLER_TIMEOUT + Duration::from_millis(1)).await;
    let (_, first) = next(&mut seen).await;
    // 74 agents × 3 states into 64 slots: each agent's two older states
    // fold into its latest; agents 0–9 are dropped (3 each).
    assert_eq!(
        first,
        Delivery::Event {
            event: state(10, &[], Status::Done),
            missed: 30 + 2
        }
    );
    settle().await;
    let mut rest = 1;
    while let Ok((_, d)) = seen.try_recv() {
        assert_eq!(d.missed(), 2, "each folded two");
        rest += 1;
    }
    assert_eq!(rest, QUEUE_CAPACITY);
}

#[tokio::test(start_paused = true)]
async fn an_every_timer_fires_on_the_paused_clock() {
    let (m, mut seen) = watcher(
        "m",
        &[],
        &[("refresh", Schedule::Every(Duration::from_secs(15)))],
        Act::Record,
    );
    let (_d, hosts) = start(vec![m]);
    settle().await;
    tokio::time::advance(Duration::from_secs(14)).await;
    settle().await;
    assert!(seen.try_recv().is_err(), "not before 15s");
    tokio::time::advance(Duration::from_secs(1)).await;
    let (_, got) = next(&mut seen).await;
    assert_eq!(
        got,
        Delivery::Timer {
            name: "refresh".into(),
            missed: 0
        }
    );
    tokio::time::advance(Duration::from_secs(15)).await;
    assert!(matches!(next(&mut seen).await.1, Delivery::Timer { .. }));
    assert_eq!(hosts.nodes.lock().unwrap()[0], "local");
}

#[tokio::test(start_paused = true)]
async fn timer_ticks_a_busy_module_misses_fold_into_one() {
    let (m, mut seen) = watcher(
        "m",
        &[],
        &[("refresh", Schedule::Every(Duration::from_secs(1)))],
        Act::HangOnce,
    );
    let (_d, _) = start(vec![m]);
    // The first tick (at 1s) hangs for 5s; ticks 2–6 fold into one.
    for _ in 0..6 {
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
    }
    tokio::time::advance(Duration::from_millis(1)).await;
    let (_, got) = next(&mut seen).await;
    assert!(
        matches!(got, Delivery::Timer { missed, .. } if missed >= 3),
        "{got:?}"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn no_task_runs_while_no_module_subscribes() {
    let tasks = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };
    let before = tasks();
    let (quiet, _seen) = watcher("quiet", &[], &[], Act::Record);
    let registry = Registry::new(vec![quiet as Arc<dyn Module>]).unwrap();
    assert!(!registry.subscribes());
    assert!(
        registry
            .dispatcher(Arc::new(Hosts::default()) as Arc<dyn MakeHost>)
            .is_none()
    );
    assert_eq!(tasks(), before);

    let (m, _seen) = watcher(
        "m",
        &[("agent.state", &[])],
        &[("t", Schedule::Every(Duration::from_secs(60)))],
        Act::Record,
    );
    let (d, _) = start(vec![m]);
    assert_eq!(tasks(), before + 2, "a worker and a timer");
    drop(d);
    settle().await;
    assert_eq!(tasks(), before, "dropping the dispatcher stops them");
}
