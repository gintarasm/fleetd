//! A module's call slots (ADR 0183 §10, ADR 0196): at most
//! [`Limits::max_calls`](crate::Limits::max_calls) calls of one module run
//! at once; another waits for a slot, for at most its call timeout, and
//! its own deadline starts once it has one (ADR 0196 §3, amending 0183
//! §10): a call that times out ran its full time.

use std::time::{Duration, Instant};

use fleet_module::ActionError;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::wasm::show_duration;

pub(crate) struct Slots {
    max: usize,
    free: Semaphore,
}

impl Slots {
    pub(crate) fn new(max: usize) -> Slots {
        let max = max.max(1);
        Slots {
            max,
            free: Semaphore::new(max),
        }
    }

    /// A slot for call `name`, waiting until `deadline` (`timeout` from
    /// now), when the call fails without having run: not a fault of the
    /// module's code.
    pub(crate) async fn take(
        &self,
        name: &str,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<SemaphorePermit<'_>, ActionError> {
        match tokio::time::timeout_at(deadline.into(), self.free.acquire()).await {
            Ok(Ok(permit)) => Ok(permit),
            // Never closed.
            Ok(Err(_)) => Err(ActionError::failed(format!("{name}: no call slots"))),
            Err(_) => Err(ActionError::failed(format!(
                "{name} timed out after {} waiting for a call slot: the module runs at \
                 most {} calls at once",
                show_duration(timeout),
                self.max
            ))),
        }
    }

    /// How many calls hold a slot.
    pub(crate) fn busy(&self) -> usize {
        self.max - self.free.available_permits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_fifth_call_waits_for_a_slot() {
        let slots = Slots::new(4);
        let far = Instant::now() + Duration::from_secs(60);
        let t = Duration::from_secs(60);
        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(slots.take("m.a", far, t).await.unwrap());
        }
        assert_eq!(slots.busy(), 4);
        let fifth = slots.take("m.a", far, t);
        tokio::pin!(fifth);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut fifth)
                .await
                .is_err(),
            "the fifth call waits"
        );
        held.pop();
        let got = tokio::time::timeout(Duration::from_secs(5), fifth).await;
        assert!(matches!(got, Ok(Ok(_))), "it runs once one ends");
    }

    #[tokio::test]
    async fn a_wait_past_the_deadline_fails_naming_the_limit() {
        let slots = Slots::new(1);
        let t = Duration::from_millis(30);
        let _held = slots.take("m.a", Instant::now() + t, t).await.unwrap();
        let e = slots.take("m.b", Instant::now() + t, t).await.unwrap_err();
        assert!(matches!(e, ActionError::Failed(_)), "not a fault: {e:?}");
        let text = e.to_string();
        assert!(text.contains("m.b timed out after 30ms"), "{text}");
        assert!(text.contains("at most 1 calls at once"), "{text}");
    }
}
