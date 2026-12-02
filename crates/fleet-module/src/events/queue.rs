//! A module's delivery queue (ADR 0185): bounded, coalescing per agent and
//! kind (and per timer), dropping the oldest when full. Pushing never
//! waits: the publisher is the daemon's event task, which must not be held
//! up by a slow module.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use tokio::sync::Notify;

use super::{Delivery, Event, EventData, EventKind, Status};

/// What a queued delivery coalesces with: the same agent and kind, or the
/// same timer.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Event(EventKind, Option<u64>),
    Timer(String),
}

fn key(d: &Delivery) -> Key {
    match d {
        Delivery::Event { event, .. } => Key::Event(event.kind(), event.agent),
        Delivery::Timer { name, .. } => Key::Timer(name.clone()),
    }
}

fn missed_mut(d: &mut Delivery) -> &mut u64 {
    match d {
        Delivery::Event { missed, .. } | Delivery::Timer { missed, .. } => missed,
    }
}

/// `agent.state` exited: the last state an agent has.
fn is_final(d: &Delivery) -> bool {
    matches!(
        d,
        Delivery::Event {
            event: Event {
                data: EventData::State(Status::Exited),
                ..
            },
            ..
        }
    )
}

struct State {
    items: VecDeque<(Key, Delivery)>,
    /// Deliveries dropped since the last pop that are not counted in a
    /// queued one.
    dropped: u64,
    closed: bool,
}

/// One module's queue.
pub struct Queue {
    capacity: usize,
    state: Mutex<State>,
    ready: Notify,
}

impl Queue {
    pub fn new(capacity: usize) -> Queue {
        Queue {
            capacity: capacity.max(1),
            state: Mutex::new(State {
                items: VecDeque::new(),
                dropped: 0,
                closed: false,
            }),
            ready: Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queues `event` (missed 0).
    pub fn push_event(&self, event: Event) {
        self.push(Delivery::Event { event, missed: 0 });
    }

    /// Queues a tick of timer `name`.
    pub fn push_timer(&self, name: &str) {
        self.push(Delivery::Timer {
            name: name.to_owned(),
            missed: 0,
        });
    }

    /// Queues `d`: it replaces a queued delivery with its key, in that
    /// one's place, counting it (and what it had missed) as missed, unless
    /// that one is the agent's exit, which stays (`d` is counted missed);
    /// else, when full, the oldest is dropped and counted.
    pub fn push(&self, mut d: Delivery) {
        let k = key(&d);
        let mut s = self.lock();
        if s.closed {
            return;
        }
        if let Some((_, old)) = s.items.iter_mut().find(|(have, _)| *have == k) {
            if is_final(old) {
                // Nothing replaces an agent's exit: a late state is missed.
                *missed_mut(old) += 1;
            } else {
                *missed_mut(&mut d) += 1 + old.missed();
                *old = d;
            }
        } else {
            if s.items.len() >= self.capacity
                && let Some((_, oldest)) = s.items.pop_front()
            {
                s.dropped += 1 + oldest.missed();
            }
            s.items.push_back((k, d));
        }
        drop(s);
        self.ready.notify_one();
    }

    /// The next delivery, with the drops since the last one added to its
    /// missed count; `None` if empty.
    pub fn try_pop(&self) -> Option<Delivery> {
        let mut s = self.lock();
        let (_, mut d) = s.items.pop_front()?;
        *missed_mut(&mut d) += std::mem::take(&mut s.dropped);
        Some(d)
    }

    /// [`Queue::try_pop`], waiting for one; `None` once closed.
    pub async fn pop(&self) -> Option<Delivery> {
        loop {
            let ready = self.ready.notified();
            if self.lock().closed {
                return None;
            }
            if let Some(d) = self.try_pop() {
                return Some(d);
            }
            ready.await;
        }
    }

    /// Drops what is queued and refuses more; [`Queue::pop`] ends.
    pub fn close(&self) {
        let mut s = self.lock();
        s.closed = true;
        s.items.clear();
        drop(s);
        self.ready.notify_waiters();
        self.ready.notify_one();
    }

    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
