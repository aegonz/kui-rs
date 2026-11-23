//! The readings around a workload's measured frames, from `kui-counters`:
//! the process's and the frame thread's instructions and cycles, the
//! process's allocations, and wall time.

use std::time::Instant;

use kui_counters::alloc::{self, Counts};
use kui_counters::cpu::CpuReading;

use super::compare::WorkloadRun;

/// Counters at one instant.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    cpu: CpuReading,
    alloc: Counts,
    at: Instant,
}

impl Mark {
    /// Open an interval: wall time, allocations, then the counters, the
    /// frame thread's last, so the marks' own work stays outside it.
    ///
    /// # Panics
    ///
    /// When process-wide allocation counting is off
    /// ([`super::measure_workloads`] turns it on), or a CPU counter cannot
    /// be read: a reading that cannot count must stop the run, never read
    /// as zero.
    pub fn start() -> Self {
        let at = Instant::now();
        let alloc = process_allocs();
        let cpu = CpuReading::start();
        Self { cpu, alloc, at }
    }

    /// Close an interval in the reverse order.
    ///
    /// # Panics
    ///
    /// As [`Self::start`].
    pub fn end() -> Self {
        let cpu = CpuReading::end();
        let alloc = process_allocs();
        let at = Instant::now();
        Self { cpu, alloc, at }
    }
}

fn process_allocs() -> Counts {
    alloc::process().expect("process-wide allocation counting is off (count_process)")
}

/// Totals over measured intervals.
#[derive(Debug, Default)]
pub struct Tally {
    frames: u64,
    published: u64,
    cpu: CpuReading,
    allocs: u64,
    alloc_bytes: u64,
    wall_ns: u64,
    /// The whole measured span's counts (zero unless [`Self::span`] set them).
    span: CpuReading,
}

impl Tally {
    /// Add the interval from `before` to `after`: `frames` scripted frames,
    /// of which the loop published `published`.
    pub fn add(&mut self, before: Mark, after: Mark, frames: u64, published: u64) {
        self.frames += frames;
        self.published += published;
        self.cpu.add(after.cpu.since(before.cpu));
        let alloc = after.alloc.since(before.alloc);
        self.allocs += alloc.allocs;
        self.alloc_bytes += alloc.alloc_bytes;
        self.wall_ns += after.at.duration_since(before.at).as_nanos() as u64;
    }

    /// Record the whole measured span, `before` read before its first frame
    /// and `after` once its last has completed: every frame and every wait
    /// between them, on every thread (F-192 Part C).
    pub fn span(&mut self, before: CpuReading, after: CpuReading) {
        self.span = after.since(before);
    }

    /// The workload's run.
    pub fn into_run(self, workload: String, advisory: bool) -> WorkloadRun {
        WorkloadRun {
            advisory,
            workload,
            frames: self.frames,
            published: self.published,
            process_instructions: self.cpu.process_instructions,
            thread_instructions: self.cpu.thread_instructions,
            process_cycles: self.cpu.process_cycles,
            thread_cycles: self.cpu.thread_cycles,
            allocs: self.allocs,
            alloc_bytes: self.alloc_bytes,
            wall_ns: self.wall_ns,
            span_process_instructions: self.span.process_instructions,
            span_thread_instructions: self.span.thread_instructions,
        }
    }
}
