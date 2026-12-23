//! How many connections a download opens: fewer after trouble, more again after quiet.

use std::time::{Duration, Instant};

/// Quiet time before one more connection is tried after the first trouble.
const FIRST_CALM: Duration = Duration::from_secs(30);
/// The calm asked for doubles with every trouble, up to this.
const LONGEST_CALM: Duration = Duration::from_secs(10 * 60);

/// Kept for the whole download, across its rounds.
#[derive(Debug, Clone)]
pub struct Tuner {
    current: u32,
    calm: Duration,
    /// When one more connection may be tried; `None` while there was no trouble.
    raise_at: Option<Instant>,
}

impl Tuner {
    pub fn new(connections: u32) -> Self {
        Self {
            current: connections.max(1),
            calm: FIRST_CALM,
            raise_at: None,
        }
    }

    /// The connections to use now, at most `limit` (the user's setting, which can change
    /// while the download runs).
    pub fn connections(&mut self, limit: u32, now: Instant) -> u32 {
        let limit = limit.max(1);
        match self.raise_at {
            // Never in trouble: the setting decides.
            None => self.current = limit,
            Some(at) if now >= at => {
                self.current = (self.current + 1).min(limit);
                self.raise_at = Some(now + self.calm);
            }
            Some(_) => {}
        }
        self.current.min(limit)
    }

    /// A connection failed: use half as many.
    pub fn trouble(&mut self, now: Instant) {
        self.hold_at(self.current / 2, now);
    }

    /// The server serves `alive` connections and refused one more.
    pub fn refused(&mut self, alive: u32, now: Instant) {
        self.hold_at(alive, now);
    }

    fn hold_at(&mut self, connections: u32, now: Instant) {
        self.current = connections.max(1);
        self.raise_at = Some(now + self.calm);
        self.calm = (self.calm * 2).min(LONGEST_CALM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trouble_halves_and_quiet_raises_one_at_a_time() {
        let start = Instant::now();
        let mut tuner = Tuner::new(8);
        assert_eq!(tuner.connections(8, start), 8);
        tuner.trouble(start);
        assert_eq!(tuner.connections(8, start), 4);
        assert_eq!(tuner.connections(8, start + Duration::from_secs(29)), 4);
        assert_eq!(tuner.connections(8, start + Duration::from_secs(30)), 5);
        assert_eq!(tuner.connections(8, start + Duration::from_secs(31)), 5);
        for _ in 0..5 {
            tuner.trouble(start);
        }
        assert_eq!(tuner.connections(8, start), 1);
    }

    #[test]
    fn a_changed_setting_applies_at_once() {
        let now = Instant::now();
        let mut tuner = Tuner::new(2);
        assert_eq!(tuner.connections(6, now), 6);
        assert_eq!(tuner.connections(1, now), 1);
        tuner.refused(3, now);
        assert_eq!(tuner.connections(8, now), 3);
        assert_eq!(tuner.connections(2, now), 2);
    }
}
