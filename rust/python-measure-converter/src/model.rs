use std::time::{Duration, Instant};

pub const PROTOCOL: &str = "dataviz.python_measure_converter.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 8;
pub const MAX_JSON_NODES: usize = 1_048_576;
pub const MAX_STRING_BYTES: usize = 1024 * 1024;
pub const MAX_FORMULA_CHARS: usize = 65_536;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const MAX_NESTING: usize = 900;
pub const WORK_BUDGET: u64 = 400_000_000;
const DEADLINE: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    Reject(&'static str),
    Oracle(&'static str, String),
}

pub type Res<T> = Result<T, Fail>;

pub fn reject<T>(reason: &'static str) -> Res<T> {
    Err(Fail::Reject(reason))
}

pub struct Work {
    remaining: u64,
    started: Instant,
    pub depth: usize,
}

impl Work {
    pub fn new() -> Self {
        Self {
            remaining: WORK_BUDGET,
            started: Instant::now(),
            depth: 0,
        }
    }

    pub fn tick(&mut self) -> Res<()> {
        if self.remaining == 0 {
            return reject("work_budget");
        }
        self.remaining -= 1;
        if self.remaining.is_multiple_of(65_536) && self.started.elapsed() > DEADLINE {
            self.remaining = 0;
            return reject("deadline");
        }
        Ok(())
    }

    pub fn enter(&mut self) -> Res<()> {
        if self.depth >= MAX_NESTING {
            return reject("nesting_budget");
        }
        self.depth += 1;
        Ok(())
    }

    pub fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

impl Default for Work {
    fn default() -> Self {
        Self::new()
    }
}
