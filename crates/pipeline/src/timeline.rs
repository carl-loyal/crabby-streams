use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const MAX_STEPS: usize = 16;

#[derive(Debug)]
struct Steps {
    last: Instant,
    steps: Vec<(&'static str, Duration)>,
}

#[derive(Debug)]
pub struct Timeline {
    started: Instant,
    steps: Mutex<Steps>,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    pub fn new() -> Self {
        let started = Instant::now();
        Self {
            started,
            steps: Mutex::new(Steps {
                last: started,
                steps: Vec::with_capacity(MAX_STEPS),
            }),
        }
    }

    pub fn mark(&self, step: &'static str) -> Duration {
        let now = Instant::now();
        let mut steps = self.steps.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = now.duration_since(steps.last);
        steps.last = now;
        if steps.steps.len() < MAX_STEPS {
            steps.steps.push((step, taken));
        }
        taken
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn steps(&self) -> Vec<(&'static str, Duration)> {
        self.steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .steps
            .clone()
    }
}

impl fmt::Display for Timeline {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let steps = self.steps.lock().unwrap_or_else(PoisonError::into_inner);
        for (step, taken) in &steps.steps {
            write!(formatter, "{step} {} ms, ", taken.as_millis())?;
        }
        write!(
            formatter,
            "total {} ms",
            steps.last.duration_since(self.started).as_millis()
        )
    }
}
