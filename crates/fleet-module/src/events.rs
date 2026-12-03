//! Events and timers (ADR 0185, modules spec §4): what a module's core
//! part observes, and how it gets it.
//!
//! Events are observe-only. The daemon [`Dispatcher::publish`]es each one
//! (never from a PTY, input or render path); every module subscribed to
//! its kind, whose selector the agent's labels match, gets it on its own
//! bounded [`queue`], which coalesces per agent and drops the oldest on
//! overflow. One worker task per module runs its handler,
//! [`crate::Module::handle`], one delivery at a time with a
//! [`HANDLER_TIMEOUT`], so a slow module delays only itself. Timers
//! (`every`, `cron`) feed the same queue. Nothing runs, and no task
//! exists, while no module subscribes.

use std::time::Duration;

pub use crate::package::{EventKind, EventSub, Schedule, Timer};

mod cron;
pub(crate) mod dispatch;
pub mod queue;

pub use cron::{Civil, Cron};
pub use dispatch::{Dispatcher, MakeHost};

use crate::host::Labels;

/// How long one delivery's handler may run; it is then dropped (its host
/// calls in flight are cancelled) and the next delivery runs.
pub const HANDLER_TIMEOUT: Duration = Duration::from_secs(5);

/// Deliveries a module's queue holds before it drops the oldest.
pub const QUEUE_CAPACITY: usize = 64;

/// What a module subscribes to (its manifest's `[[core.events]]` and
/// `[[core.timers]]`); static, like its actions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subscriptions {
    pub events: Vec<EventSub>,
    pub timers: Vec<Timer>,
}

impl Subscriptions {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.timers.is_empty()
    }
}

/// An agent's state, as `agent.state` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Working,
    Waiting,
    Done,
    Error,
    Exited,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Working => "working",
            Status::Waiting => "waiting",
            Status::Done => "done",
            Status::Error => "error",
            Status::Exited => "exited",
        }
    }
}

/// What happened (the event's kind is its variant).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventData {
    /// The agent started.
    Spawned,
    /// The agent reported a state, or exited.
    State(Status),
    /// The agent's process ended.
    Exited { code: i32 },
    /// The agent's labels changed; [`Event::labels`] are the new ones.
    Labels,
    /// The agent reported (`fleet report`).
    Reported { state: Status, message: String },
    /// A message reached the agent's mailbox.
    Message,
    /// The agent asked to spawn a child that waits for the user's approval
    /// (the pending request's id).
    SpawnPending { request: u64 },
    /// This module's settings changed (delivered to that module only).
    ModuleSettings { module: String },
}

impl EventData {
    pub fn kind(&self) -> EventKind {
        match self {
            EventData::Spawned => EventKind::AgentSpawned,
            EventData::State(_) => EventKind::AgentState,
            EventData::Exited { .. } => EventKind::AgentExited,
            EventData::Labels => EventKind::AgentLabels,
            EventData::Reported { .. } => EventKind::AgentReported,
            EventData::Message => EventKind::AgentMessage,
            EventData::SpawnPending { .. } => EventKind::SpawnPending,
            EventData::ModuleSettings { .. } => EventKind::ModuleSettings,
        }
    }
}

/// One event, as a handler gets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// The node the agent is on; the handler's host calls go to it.
    pub node: String,
    /// The agent it is about; `None` for `module.settings`.
    pub agent: Option<u64>,
    /// The agent's labels when it happened (what selectors match).
    pub labels: Labels,
    pub data: EventData,
}

impl Event {
    pub fn kind(&self) -> EventKind {
        self.data.kind()
    }
}

/// Whether `labels` has every pair of `selector` (an empty selector
/// matches every agent, and the events of none).
pub fn selects(selector: &Labels, labels: &Labels) -> bool {
    selector
        .iter()
        .all(|(k, v)| labels.get(k).is_some_and(|have| have == v))
}

/// What one handler call gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// An event it subscribed to; `missed` counts the deliveries it will
    /// not get: older events about the same agent and kind that this one
    /// replaced, and any the full queue dropped since the last delivery.
    Event { event: Event, missed: u64 },
    /// One of its timers fired; `missed` counts ticks folded into this
    /// one (and drops, as above).
    Timer { name: String, missed: u64 },
}

impl Delivery {
    pub fn missed(&self) -> u64 {
        match self {
            Delivery::Event { missed, .. } | Delivery::Timer { missed, .. } => *missed,
        }
    }
}

#[cfg(test)]
mod tests;
