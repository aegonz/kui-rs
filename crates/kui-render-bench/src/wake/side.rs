//! E7: one busy thread beside the paced frame thread, at a chosen class.
//!
//! It spins on integer work from before the warm-up to the run's last
//! frame and reads the core it runs on when it starts and after about every
//! 20 µs of that work, so the report can say which cores each thread used
//! (none, if the scheduler never ran it). F-56 found that work on
//! any thread kept the clock up, so the busy thread may make the frame
//! thread faster, not slower: the arm reports either.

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

/// The busy thread, running until [`Self::finish`].
pub struct SideWork {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<SideReport>,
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
        Ok(Self { stop, thread })
    }

    /// Stop the thread and take what it saw.
    pub fn finish(self) -> SideReport {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn the_busy_thread_runs_at_its_class_and_counts_its_cores() {
        let side = SideWork::start(Qos::Utility, 64).expect("spawn");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let report = side.finish();
        assert_eq!((report.class, report.class_seen), ("utility", "utility"));
        assert!(report.cores.iter().sum::<u64>() > 10, "{report:?}");
    }
}
