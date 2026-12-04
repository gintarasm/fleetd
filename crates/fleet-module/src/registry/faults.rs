//! [`Faults`]: each module's recent faults, and the modules auto-disabled
//! for them (ADR 0196). A fault is an [`ActionError::Fault`]: a trap, a
//! crashed or misbehaving process, the memory cap, or a call past its
//! deadline. [`MAX_FAULTS`] of them within [`FAULT_WINDOW`] disable an
//! installed module; a built-in's are counted but never disable it (it has
//! no package to fix).
//!
//! One `Faults` outlives the registry's builds (the daemon holds it), so a
//! reload does not forgive a module's faults; enabling it again does.
//!
//! [`ActionError::Fault`]: crate::ActionError::Fault

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::builtin;

/// Faults within [`FAULT_WINDOW`] that disable an installed module.
pub const MAX_FAULTS: usize = 5;
/// How long a fault counts.
pub const FAULT_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Where [`Faults`] reads the time: the monotonic clock, or a test's.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// [`Instant::now`].
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Default)]
struct State {
    /// When each fault within the window happened, oldest first.
    recent: VecDeque<Instant>,
    /// Why it was auto-disabled, while it is.
    disabled: Option<String>,
    /// Whether the daemon was told of `disabled` yet.
    announced: bool,
}

/// Every module's recent faults, by module id.
pub struct Faults {
    clock: Arc<dyn Clock>,
    modules: Mutex<HashMap<String, State>>,
}

impl Default for Faults {
    fn default() -> Self {
        Faults::new(Arc::new(SystemClock))
    }
}

impl Faults {
    pub fn new(clock: Arc<dyn Clock>) -> Faults {
        Faults {
            clock,
            modules: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, State>> {
        self.modules
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts a fault of module `id`, whose error read `error`. Returns
    /// why the module is now disabled when this fault disabled it.
    pub fn record(&self, id: &str, error: &str) -> Option<String> {
        let now = self.clock.now();
        let mut modules = self.lock();
        let state = modules.entry(id.to_owned()).or_default();
        forget_old(&mut state.recent, now);
        state.recent.push_back(now);
        if state.disabled.is_some()
            || state.recent.len() < MAX_FAULTS
            || builtin::package(id).is_some()
        {
            return None;
        }
        let why = format!(
            "module {id} was disabled after {MAX_FAULTS} faults or timeouts within {} \
             minutes (the last: {error}); `fleet module enable {id}` turns it back on",
            FAULT_WINDOW.as_secs() / 60
        );
        state.disabled = Some(why.clone());
        state.announced = false;
        Some(why)
    }

    /// The faults of module `id` within the window, as of now.
    pub fn count(&self, id: &str) -> usize {
        let now = self.clock.now();
        let mut modules = self.lock();
        modules.get_mut(id).map_or(0, |s| {
            forget_old(&mut s.recent, now);
            s.recent.len()
        })
    }

    /// Why module `id` is auto-disabled, if it is.
    pub fn disabled(&self, id: &str) -> Option<String> {
        self.lock().get(id).and_then(|s| s.disabled.clone())
    }

    /// Why module `id` is auto-disabled, the first time this is asked
    /// after it was: the one caller that turns it off and tells the user.
    pub fn announce(&self, id: &str) -> Option<String> {
        let mut modules = self.lock();
        let state = modules.get_mut(id)?;
        if state.announced {
            return None;
        }
        state.announced = true;
        state.disabled.clone()
    }

    /// Forgets module `id`'s faults and auto-disable (it was enabled,
    /// updated, added or removed).
    pub fn clear(&self, id: &str) {
        self.lock().remove(id);
    }
}

fn forget_old(recent: &mut VecDeque<Instant>, now: Instant) {
    while recent
        .front()
        .is_some_and(|&at| now.saturating_duration_since(at) >= FAULT_WINDOW)
    {
        recent.pop_front();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A clock a test moves by hand.
    pub(crate) struct TestClock(Mutex<Instant>);

    impl TestClock {
        pub(crate) fn new() -> Arc<TestClock> {
            Arc::new(TestClock(Mutex::new(Instant::now())))
        }
        pub(crate) fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }
    }

    #[test]
    fn five_faults_within_the_window_disable_a_module_once() {
        let clock = TestClock::new();
        let faults = Faults::new(clock.clone());
        for i in 0..4 {
            assert_eq!(faults.record("pods", "trap"), None, "fault {i}");
            clock.advance(Duration::from_secs(60));
        }
        assert_eq!(faults.disabled("pods"), None);
        let why = faults.record("pods", "pods.ls faulted: boom").unwrap();
        assert!(
            why.contains("module pods was disabled after 5 faults"),
            "{why}"
        );
        assert!(why.contains("pods.ls faulted: boom"), "{why}");
        assert!(why.contains("fleet module enable pods"), "{why}");
        assert_eq!(faults.disabled("pods"), Some(why.clone()));
        assert_eq!(faults.record("pods", "again"), None, "disabled once");
        assert_eq!(faults.announce("pods"), Some(why));
        assert_eq!(faults.announce("pods"), None, "announced once");
        assert_eq!(faults.disabled("other"), None);
    }

    #[test]
    fn faults_older_than_the_window_are_forgotten() {
        let clock = TestClock::new();
        let faults = Faults::new(clock.clone());
        for _ in 0..4 {
            faults.record("pods", "trap");
        }
        clock.advance(FAULT_WINDOW);
        assert_eq!(faults.count("pods"), 0, "all four aged out");
        for _ in 0..4 {
            assert_eq!(faults.record("pods", "trap"), None);
        }
        assert_eq!(faults.disabled("pods"), None, "only four in the window");
        clock.advance(FAULT_WINDOW - Duration::from_secs(1));
        assert!(
            faults.record("pods", "trap").is_some(),
            "five in the window"
        );
    }

    #[test]
    fn a_built_in_counts_faults_but_is_never_disabled() {
        let faults = Faults::new(TestClock::new());
        for _ in 0..10 {
            assert_eq!(faults.record("git-worktree", "trap"), None);
        }
        assert_eq!(faults.count("git-worktree"), 10);
        assert_eq!(faults.disabled("git-worktree"), None);
    }

    #[test]
    fn clear_forgets_faults_and_the_disable() {
        let faults = Faults::new(TestClock::new());
        for _ in 0..5 {
            faults.record("pods", "trap");
        }
        assert!(faults.disabled("pods").is_some());
        faults.clear("pods");
        assert_eq!(faults.disabled("pods"), None);
        assert_eq!(faults.count("pods"), 0);
        assert_eq!(faults.record("pods", "trap"), None);
    }
}
