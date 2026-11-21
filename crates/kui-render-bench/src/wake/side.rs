//! One busy thread beside the paced frame thread, at a chosen class.
//!
//! It spins on integer work from before the warm-up to the run's last
//! frame and reads the core it runs on when it starts and after about every
//! 20 µs of that work, so the report can say which cores each thread used
//! (one reading at least, since `finish` joins it). Work on any thread
//! has been measured keeping the clock up, so the busy thread may make
//! the frame thread faster, not slower: the arm reports either. Dropped
//! without `finish` (a panic in the run), it is told to stop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use super::cpu::{self, Qos};

/// Integer steps between two core readings (about 20 µs on a performance
/// core *(estimate)*).
const STEPS: u64 = 40_000;

/// What the busy thread did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideReport {
    /// The class asked for and the kernel's class read back on the thread.
    pub class: &'static str,
    pub class_seen: &'static str,
    /// Core readings per core number.
    pub cores: Vec<u64>,
}

/// The busy thread, running until [`Self::finish`] or a drop.
pub struct SideWork {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<SideReport>>,
}

impl SideWork {
    /// Start the busy thread at `class`; `cores` sizes its histogram.
    pub fn start(class: Qos, cores: usize) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("kui-render-bench side work".to_owned())
            .spawn(move || {
                let set = class.set_self();
                let mut report = SideReport {
                    class: class.as_str(),
                    class_seen: if set.is_ok() {
                        cpu::kernel_qos_name()
                    } else {
                        "not set"
                    },
                    cores: vec![0; cores.max(1)],
                };
                let mut acc = 0_u64;
                loop {
                    if let Some(core) = cpu::core() {
                        let at = (core as usize).min(report.cores.len() - 1);
                        report.cores[at] += 1;
                    }
                    if flag.load(Ordering::Relaxed) {
                        break report;
                    }
                    for i in 0..STEPS {
                        acc = std::hint::black_box(acc.wrapping_mul(31).wrapping_add(i));
                    }
                }
            })
            .map_err(|e| format!("spawn the side-work thread: {e}"))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    /// Stop the thread and take what it saw.
    pub fn finish(mut self) -> SideReport {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for SideWork {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the busy thread at utility class for 50 ms: its report. It runs
    /// at its class, and counts at least the one reading `finish` takes.
    #[cfg(target_os = "macos")]
    fn busy_for_50_ms() -> SideReport {
        let side = SideWork::start(Qos::Utility, 64).expect("spawn");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let report = side.finish();
        assert_eq!((report.class, report.class_seen), ("utility", "utility"));
        assert!(report.cores.iter().sum::<u64>() > 0, "{report:?}");
        report
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_busy_thread_runs_at_its_class_and_counts_its_cores() {
        busy_for_50_ms();
    }

    /// The busy thread takes more than 10 readings in 50 ms. A rate on a
    /// utility-class thread, which other builds on the machine starve, so
    /// the floor skips it. Run it in a quiet window: `cargo test --locked
    /// -p kui-render-bench --lib -- --ignored --exact
    /// wake::side::tests::the_busy_thread_reads_its_cores_at_its_rate`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn the_busy_thread_reads_its_cores_at_its_rate() {
        let report = busy_for_50_ms();
        assert!(report.cores.iter().sum::<u64>() > 10, "{report:?}");
    }
}
