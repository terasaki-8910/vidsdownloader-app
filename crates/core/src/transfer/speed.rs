//! The speed shown while a download runs: the mean over the last few seconds.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub struct SpeedMeter {
    samples: VecDeque<(Instant, u64)>,
}

impl SpeedMeter {
    /// Adds the bytes received so far; the count only grows.
    pub fn add(&mut self, now: Instant, received: u64) {
        self.samples.push_back((now, received));
        // Keep one sample older than the window, so the mean always covers all of it.
        while self
            .samples
            .get(1)
            .is_some_and(|(at, _)| now.duration_since(*at) >= WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// Bytes per second, or `None` before two samples lie at least half a second apart.
    pub fn bytes_per_s(&self) -> Option<f64> {
        let (first_at, first) = self.samples.front()?;
        let (last_at, last) = self.samples.back()?;
        let seconds = last_at.duration_since(*first_at).as_secs_f64();
        (seconds >= 0.5).then(|| last.saturating_sub(*first) as f64 / seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mean_covers_the_last_five_seconds() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut meter = SpeedMeter::default();
        meter.add(at(0), 0);
        assert_eq!(meter.bytes_per_s(), None);
        for second in 1..=10 {
            meter.add(at(second), second * 100);
        }
        assert_eq!(meter.bytes_per_s(), Some(100.0));
        for second in 11..=15 {
            meter.add(at(second), 1000);
        }
        assert_eq!(meter.bytes_per_s(), Some(0.0));
    }
}
