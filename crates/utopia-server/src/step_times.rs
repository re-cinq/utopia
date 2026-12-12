//! How long each step of a task took, summed per step, for one log line at the task's end.
//!
//! A pushed item's `extract_statements` takes 3.7 s on average on the internal cluster, and the statements it sends to the
//! database account for about 0.9 s of that (`pg_stat_statements`, 2026-12-09 to 2026-12-12). The steps' own times say
//! where the rest goes.

use std::fmt;
use std::time::{Duration, Instant};

/// The steps of a task in the order they first ran, each with the time it took in all.
#[derive(Debug)]
pub(crate) struct StepTimes {
    started: Instant,
    last: Instant,
    steps: Vec<(&'static str, Duration)>,
}

impl StepTimes {
    pub(crate) fn start() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last: now,
            steps: Vec::new(),
        }
    }

    /// Adds the time since the last step ended to `step`.
    pub(crate) fn lap(&mut self, step: &'static str) {
        self.lap_at(step, Instant::now());
    }

    fn lap_at(&mut self, step: &'static str, now: Instant) {
        self.add(step, now.saturating_duration_since(self.last));
        self.last = now;
    }

    fn add(&mut self, step: &'static str, took: Duration) {
        match self.steps.iter_mut().find(|(name, _)| *name == step) {
            Some((_, total)) => *total += took,
            None => self.steps.push((step, took)),
        }
    }

    /// Milliseconds since the task started.
    pub(crate) fn total_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }
}

/// `step=ms` pairs in the order the steps first ran, for example `setup=12 carry_over=230`.
impl fmt::Display for StepTimes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, (step, took)) in self.steps.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{step}={}", took.as_millis())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_that_runs_again_adds_to_its_first_place() {
        let mut times = StepTimes::start();
        times.add("setup", Duration::from_millis(12));
        times.add("carry_over", Duration::from_millis(200));
        times.add("apply", Duration::from_millis(5));
        times.add("carry_over", Duration::from_millis(30));
        assert_eq!(times.to_string(), "setup=12 carry_over=230 apply=5");
    }

    #[test]
    fn a_lap_counts_the_time_since_the_last_one() {
        let mut times = StepTimes::start();
        let begun = times.last;
        times.lap_at("first", begun + Duration::from_millis(40));
        times.lap_at("second", begun + Duration::from_millis(45));
        times.lap_at("first", begun + Duration::from_millis(60));
        assert_eq!(times.to_string(), "first=55 second=5");
    }
}
