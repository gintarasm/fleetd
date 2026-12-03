//! The [`Dispatcher`]: one queue and one worker task per subscribed
//! module, and one task per timer (ADR 0185).

use std::sync::Arc;
use std::time::SystemTime;

use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use super::queue::Queue;
use super::{
    Cron, Delivery, Event, EventData, EventKind, HANDLER_TIMEOUT, QUEUE_CAPACITY, Schedule,
    Subscriptions, selects,
};
use crate::checked::{CancelFlag, Checked};
use crate::error::ActionError;
use crate::host::Host;
use crate::manifest::Manifest;
use crate::params::LOCAL_NODE;
use crate::registry::{Module, ModuleInfo};

/// What the dispatcher needs from the daemon.
pub trait MakeHost: Send + Sync + 'static {
    /// The host a handler of `module` gets, on `node` (the event's; the
    /// local node for a timer). It is checked against the module's
    /// manifest on top. `None` (the daemon is going away): the delivery is
    /// dropped.
    fn host(&self, module: &ModuleInfo, node: &str) -> Option<Box<dyn Host>>;
    /// A handler failed or timed out (slice 7 counts these as faults).
    fn failed(&self, module: &str, error: ActionError) {
        let _ = (module, error);
    }
}

struct Subscriber {
    id: String,
    subs: Subscriptions,
    queue: Arc<Queue>,
}

/// The running event delivery of one registry build. Dropping it stops
/// every task it started (a handler running is dropped too).
pub struct Dispatcher {
    subscribers: Vec<Subscriber>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Dispatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One module, as its worker holds it.
pub(crate) struct Subscribed {
    pub(crate) module: Arc<dyn Module>,
    pub(crate) manifest: Manifest,
    pub(crate) info: ModuleInfo,
    pub(crate) subs: Subscriptions,
}

impl Dispatcher {
    /// Starts a worker for each of `modules` that subscribes to something,
    /// and its timers; `None`, starting nothing, when none does. Must run
    /// inside a tokio runtime.
    pub(crate) fn start(modules: Vec<Subscribed>, hosts: Arc<dyn MakeHost>) -> Option<Dispatcher> {
        let modules: Vec<_> = modules.into_iter().filter(|m| !m.subs.is_empty()).collect();
        if modules.is_empty() {
            return None;
        }
        let mut subscribers = Vec::new();
        let mut tasks = Vec::new();
        for m in modules {
            let queue = Arc::new(Queue::new(QUEUE_CAPACITY));
            for timer in &m.subs.timers {
                tasks.push(tokio::spawn(tick(
                    Arc::clone(&queue),
                    timer.name.clone(),
                    timer.schedule.clone(),
                )));
            }
            subscribers.push(Subscriber {
                id: m.info.id.clone(),
                subs: m.subs.clone(),
                queue: Arc::clone(&queue),
            });
            tasks.push(tokio::spawn(work(m, queue, Arc::clone(&hosts))));
        }
        Some(Dispatcher { subscribers, tasks })
    }

    /// Stops delivery now: queued deliveries are dropped, nothing more is
    /// queued, and every task is aborted (a handler running is dropped at
    /// its next await). Dropping the dispatcher does this too.
    pub fn stop(&self) {
        for s in &self.subscribers {
            s.queue.close();
        }
        for t in &self.tasks {
            t.abort();
        }
    }

    /// Whether some module subscribes to `kind`.
    pub fn wants(&self, kind: EventKind) -> bool {
        self.subscribers
            .iter()
            .any(|s| s.subs.events.iter().any(|e| e.on == kind))
    }

    /// Whether some subscription to `kind` has a selector, so the event
    /// needs the agent's labels.
    pub fn needs_labels(&self, kind: EventKind) -> bool {
        self.subscribers.iter().any(|s| {
            s.subs
                .events
                .iter()
                .any(|e| e.on == kind && !e.selector.is_empty())
        })
    }

    /// Queues `event` for every module subscribed to its kind whose
    /// selector its labels match. Never waits.
    pub fn publish(&self, event: &Event) {
        let kind = event.kind();
        for s in &self.subscribers {
            if let EventData::ModuleSettings { module } = &event.data
                && *module != s.id
            {
                continue;
            }
            let matched = s.subs.events.iter().any(|e| {
                e.on == kind
                    && (e.selector.is_empty()
                        || (event.agent.is_some() && selects(&e.selector, &event.labels)))
            });
            if matched {
                s.queue.push_event(event.clone());
            }
        }
    }

    /// The modules with a worker, in the registry's order.
    pub fn modules(&self) -> impl Iterator<Item = &str> {
        self.subscribers.iter().map(|s| s.id.as_str())
    }
}

/// A module's worker: one delivery at a time, each with its own host and
/// at most [`HANDLER_TIMEOUT`].
async fn work(m: Subscribed, queue: Arc<Queue>, hosts: Arc<dyn MakeHost>) {
    while let Some(d) = queue.pop().await {
        let node = match &d {
            Delivery::Event { event, .. } => event.node.clone(),
            Delivery::Timer { .. } => LOCAL_NODE.to_owned(),
        };
        let Some(raw) = hosts.host(&m.info, &node) else {
            continue;
        };
        let cancel = CancelFlag::default();
        let host = Checked::new(&*raw, &m.manifest, cancel.clone());
        let result = tokio::time::timeout(HANDLER_TIMEOUT, m.module.handle(&host, d)).await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => hosts.failed(&m.info.id, e),
            Err(_) => {
                cancel.cancel();
                hosts.failed(
                    &m.info.id,
                    ActionError::failed(format!(
                        "event handler timed out after {}s",
                        HANDLER_TIMEOUT.as_secs()
                    )),
                );
            }
        }
    }
}

/// A timer: queues a tick of `name` on its schedule.
async fn tick(queue: Arc<Queue>, name: String, schedule: Schedule) {
    match schedule {
        Schedule::Every(every) => {
            let mut interval = tokio::time::interval_at(Instant::now() + every, every);
            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                queue.push_timer(&name);
            }
        }
        Schedule::Cron(text) => {
            // The manifest checked it (ADR 0181).
            let Ok(cron) = Cron::parse(&text) else {
                return;
            };
            loop {
                let Some(at) = cron.next_time(SystemTime::now()) else {
                    return;
                };
                // The wall clock may run apart from the monotonic one:
                // sleep until it has reached the minute.
                while let Ok(left) = at.duration_since(SystemTime::now())
                    && !left.is_zero()
                {
                    tokio::time::sleep(left).await;
                }
                queue.push_timer(&name);
            }
        }
    }
}
