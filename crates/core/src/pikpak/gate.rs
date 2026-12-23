//! How many PikPak files download at once. Waiting files get in by priority, then in the
//! queue's order; the limit can change at any time.
//!
//! A file that waits for its next try gives its place to another one. So that trouble which
//! hits every file does not leave all of them half done, no new file starts once
//! [`STARTED_PER_PLACE`] files per place have started and are not finished.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

/// Files that may be started and unfinished, for each place inside.
const STARTED_PER_PLACE: usize = 2;

/// A file's place in the waiting line: its priority, its number in the queue, and a number of
/// its own.
type Key = (Priority, u64, u64);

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
    /// Files that left for a while and come back.
    parked: usize,
    waiting: BTreeSet<Key>,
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

impl Pass {
    /// Leaves the place to others; the file still counts as started until the returned value
    /// is dropped.
    pub fn park(self) -> Parked {
        self.0.lock().parked += 1;
        Parked(Arc::clone(&self.0))
    }
}

/// A started file outside the gate.
#[derive(Debug)]
pub struct Parked(Arc<Gate>);

impl Drop for Parked {
    fn drop(&mut self) {
        self.0.lock().parked -= 1;
        self.0.changed.notify_waiters();
    }
}

impl State {
    fn admits(&self, key: Key) -> bool {
        self.inside < self.limit
            && self.waiting.first() == Some(&key)
            && (key.0 == Priority::Resume
                || self.inside + self.parked < self.limit * STARTED_PER_PLACE)
    }
}

/// Leaves the waiting line when its future is dropped.
struct Ticket<'a> {
    gate: &'a Gate,
    key: Key,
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
                parked: 0,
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

    /// `order` is the file's number in the queue. The files of a share arrive here at the same
    /// moment, so their arrival says nothing about their order.
    pub async fn enter(self: &Arc<Self>, priority: Priority, order: u64) -> Pass {
        let ticket = {
            let mut state = self.lock();
            let key = (priority, order, state.next);
            state.next += 1;
            state.waiting.insert(key);
            Ticket { gate: self, key }
        };
        loop {
            // Created before the check: `notify_waiters` reaches every `Notified` that exists.
            let changed = self.changed.notified();
            {
                let mut state = self.lock();
                if state.admits(ticket.key) {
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
        tokio::time::timeout(Duration::from_millis(20), gate.enter(Priority::New, 0))
            .await
            .ok()
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn the_line_moves_by_priority_then_by_the_queues_order() {
        let gate = Gate::new(1);
        let first = try_enter(&gate).await.unwrap();
        assert!(try_enter(&gate).await.is_none());
        let entered = Arc::new(Mutex::new(Vec::new()));
        for (name, priority, order) in [
            ("new 3", Priority::New, 3),
            ("new 1", Priority::New, 1),
            ("new 2", Priority::New, 2),
            ("resume", Priority::Resume, 4),
        ] {
            let (gate, entered) = (Arc::clone(&gate), Arc::clone(&entered));
            tokio::spawn(async move {
                let _pass = gate.enter(priority, order).await;
                entered.lock().unwrap().push(name);
                tokio::time::sleep(Duration::from_millis(5)).await;
            });
            settle().await;
        }
        assert!(entered.lock().unwrap().is_empty());
        drop(first);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            *entered.lock().unwrap(),
            ["resume", "new 1", "new 2", "new 3"]
        );
        assert!(try_enter(&gate).await.is_some());
    }

    #[tokio::test]
    async fn new_files_wait_while_enough_started_ones_are_unfinished() {
        let gate = Gate::new(1);
        let first = try_enter(&gate).await.unwrap().park();
        let second = try_enter(&gate).await.unwrap().park();
        assert!(try_enter(&gate).await.is_none());
        let back = tokio::time::timeout(Duration::from_secs(1), gate.enter(Priority::Resume, 0))
            .await
            .unwrap();
        drop(first);
        assert!(try_enter(&gate).await.is_none());
        drop(back);
        let third = try_enter(&gate).await.unwrap();
        drop(second);
        assert!(try_enter(&gate).await.is_none());
        drop(third);
        assert!(try_enter(&gate).await.is_some());
    }

    #[tokio::test]
    async fn a_given_up_wait_and_a_raised_limit_let_the_next_in() {
        let gate = Gate::new(1);
        let _first = try_enter(&gate).await.unwrap();
        let given_up = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.enter(Priority::Resume, 0).await }
        });
        settle().await;
        let next = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move { gate.enter(Priority::New, 0).await }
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
