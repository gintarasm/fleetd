//! [`Live`]: the registry as the daemon holds it (modules spec §2, "reload
//! is live"). A built value is shared as an `Arc` and swapped whole: a call
//! takes the current `Arc` when it starts and keeps it to the end, so calls
//! in flight finish on the old instance while new calls get the new one.
//! Nothing is built until first asked for.

use std::sync::{Arc, Mutex, MutexGuard};

/// A value built on first use and rebuilt, whole, on demand.
pub struct Live<T> {
    state: Mutex<State<T>>,
    /// Held while building, so concurrent first uses build once.
    building: Mutex<()>,
}

struct State<T> {
    /// Bumped by every [`Live::invalidate`]: a build that started before
    /// one is stale and is not stored.
    generation: u64,
    current: Option<Arc<T>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl<T> Default for Live<T> {
    fn default() -> Self {
        Live::new()
    }
}

impl<T> Live<T> {
    /// Empty: the first [`Live::get_or_build`] builds.
    pub const fn new() -> Self {
        Live {
            state: Mutex::new(State {
                generation: 0,
                current: None,
            }),
            building: Mutex::new(()),
        }
    }

    /// The current value, if one is built.
    pub fn current(&self) -> Option<Arc<T>> {
        lock(&self.state).current.clone()
    }

    /// The current value, or one built with `build` (outside the value's
    /// lock: readers of a built value never wait for a build). A build
    /// overtaken by an [`Live::invalidate`] is returned to its caller but
    /// not kept.
    pub fn get_or_build(&self, build: impl FnOnce() -> T) -> Arc<T> {
        if let Some(v) = self.current() {
            return v;
        }
        let _building = lock(&self.building);
        let generation = {
            let state = lock(&self.state);
            if let Some(v) = &state.current {
                return Arc::clone(v);
            }
            state.generation
        };
        let built = Arc::new(build());
        let mut state = lock(&self.state);
        if state.generation == generation {
            state.current = Some(Arc::clone(&built));
        }
        built
    }

    /// Drops the current value: the next [`Live::get_or_build`] builds.
    /// Holders of the old one keep it until they let go.
    pub fn invalidate(&self) {
        let mut state = lock(&self.state);
        state.generation += 1;
        state.current = None;
    }

    /// [`Live::invalidate`], if `old` is still the current value: of two
    /// callers that found the same value stale, only the first drops it.
    pub fn retire(&self, old: &Arc<T>) {
        let mut state = lock(&self.state);
        if state.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, old)) {
            state.generation += 1;
            state.current = None;
        }
    }

    /// Builds a new value now and swaps it in.
    pub fn rebuild(&self, build: impl FnOnce() -> T) -> Arc<T> {
        self.invalidate();
        self.get_or_build(build)
    }

    /// Replaces the value with `value` as built.
    pub fn set(&self, value: T) -> Arc<T> {
        let value = Arc::new(value);
        let mut state = lock(&self.state);
        state.generation += 1;
        state.current = Some(Arc::clone(&value));
        value
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn nothing_is_built_until_first_asked_for_and_then_once() {
        let live: Live<u32> = Live::new();
        let builds = AtomicUsize::new(0);
        let build = || {
            builds.fetch_add(1, Ordering::SeqCst);
            7
        };
        assert!(live.current().is_none());
        assert_eq!(builds.load(Ordering::SeqCst), 0);
        assert_eq!(*live.get_or_build(build), 7);
        assert_eq!(*live.get_or_build(build), 7);
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_holder_keeps_the_old_value_across_a_rebuild() {
        let live = Live::new();
        let old = live.get_or_build(|| "old");
        let new = live.rebuild(|| "new");
        assert_eq!((*old, *new), ("old", "new"));
        assert_eq!(*live.get_or_build(|| "unused"), "new");
        assert_eq!(*old, "old", "still the old one");
    }

    #[test]
    fn a_build_overtaken_by_an_invalidate_is_not_kept() {
        let live = Live::new();
        let got = live.get_or_build(|| {
            // A reload lands while this build reads the old state.
            live.invalidate();
            "stale"
        });
        assert_eq!(*got, "stale", "its caller still gets it");
        assert!(live.current().is_none());
        assert_eq!(*live.get_or_build(|| "fresh"), "fresh");
    }

    #[test]
    fn retiring_a_value_already_replaced_keeps_the_new_one() {
        let live = Live::new();
        let old = live.get_or_build(|| 1);
        live.retire(&old);
        assert!(live.current().is_none());
        let new = live.get_or_build(|| 2);
        live.retire(&old);
        assert!(live.current().is_some_and(|c| Arc::ptr_eq(&c, &new)));
    }

    #[test]
    fn concurrent_first_uses_build_once() {
        let live: Live<usize> = Live::new();
        let builds = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    live.get_or_build(|| {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        builds.fetch_add(1, Ordering::SeqCst)
                    })
                });
            }
        });
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }
}
