//! How many PikPak files download at once. Waiting files get in by priority, then in the order
//! they came; the limit can change at any time.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

/// Who goes first when a place becomes free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// A file that is partly here goes on before a new one starts.
    Resume,
    New,
}

#[derive(Debug)]
pub struct Gate {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Debug)]
struct State {
    limit: usize,
    inside: usize,
    waiting: BTreeSet<(Priority, u64)>,
    next: u64,
}

/// A place inside the gate, given back when dropped.
#[derive(Debug)]
pub struct Pass(Arc<Gate>);

impl Drop for Pass {
    fn drop(&mut self) {
        self.0.lock().inside -= 1;
        self.0.changed.notify_waiters();
    }
}

/// Leaves the waiting line when its future is dropped.
struct Ticket<'a> {
    gate: &'a Gate,
    key: (Priority, u64),
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.gate.lock().waiting.remove(&self.key);
        // The next in line may be able to go now.
        self.gate.changed.notify_waiters();
    }
}

impl Gate {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                limit: limit.max(1),
                inside: 0,
                waiting: BTreeSet::new(),
                next: 0,
            }),
            changed: Notify::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the limit. Files already inside stay, also when there are now too many.
    pub fn set_limit(&self, limit: usize) {
        self.lock().limit = limit.max(1);
        self.changed.notify_waiters();
    }

    pub async fn enter(self: &Arc<Self>, priority: Priority) -> Pass {
        let ticket = {
            let mut state = self.lock();
            let key = (priority, state.next);
            state.next += 1;
            state.waiting.insert(key);
            Ticket { gate: self, key }
        };
        loop {
            // Created before the check: `notify_waiters` reaches every `Notified` that exists.
            let changed = self.changed.notified();
            {
                let mut state = self.lock();
                if state.inside < state.limit && state.waiting.first() == Some(&ticket.key) {
                    state.inside += 1;
                    break;
                }
            }
            changed.await;
        }
        drop(ticket);
        Pass(Arc::clone(self))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Enters if nothing is in the way right now.
    async fn try_enter(gate: &Arc<Gate>) -> Option<Pass> {
        tokio::time::timeout(Duration::from_millis(20), gate.enter(Priority::New))
            .await
            .ok()
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn the_line_moves_by_priority_then_by_order() {
        let gate = Gate::new(1);
        let first = try_enter(&gate).await.unwrap();
        assert!(try_enter(&gate).await.is_none());
        let entered = Arc::new(Mutex::new(Vec::new()));
        for (name, priority) in [
            ("new 1", Priority::New),
            ("new 2", Priority::New),
            ("resume", Priority::Resume),
        ] {
            let (gate, entered) = (Arc::clone(&gate), Arc::clone(&entered));
            tokio::spawn(async move {
                let _pass = gate.enter(priority).await;
                entered.lock().unwrap().push(name);
                tokio::time::sleep(Duration::from_millis(5)).await;
            });
            settle().await;
        }
        assert!(entered.lock().unwrap().is_empty());
        drop(first);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(*entered.lock().unwrap(), ["resume", "new 1", "new 2"]);
        assert!(try_enter(&gate).await.is_some());
    }

    #[tokio::test]
    async fn a_given_up_wait_and_a_raised_limit_let_the_next_in() {
        let gate = Gate::new(1);
        let _first = try_enter(&gate).await.unwrap();
        let given_up = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.enter(Priority::Resume).await }
        });
        settle().await;
        let next = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.enter(Priority::New).await }
        });
        settle().await;
        given_up.abort();
        settle().await;
        assert!(!next.is_finished());
        gate.set_limit(2);
        let pass = tokio::time::timeout(Duration::from_secs(1), next)
            .await
            .unwrap()
            .unwrap();
        assert!(try_enter(&gate).await.is_none());
        drop(pass);
        assert!(try_enter(&gate).await.is_some());
    }
}
