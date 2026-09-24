//! The 2x-cores loaded-host runner (AT-14, MR-16).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

/// Spinner threads that keep the host busy until dropped.
///
/// Stands in for a concurrent `cargo build` with twice as many busy threads
/// as logical cores; the owner may run a real build instead (frame-budget §5.2).
pub struct LoadedHost {
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl LoadedHost {
    /// Start `threads` busy threads at default QoS.
    pub fn start(threads: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let workers = (0..threads)
            .map(|index| {
                let stop = Arc::clone(&stop);
                std::thread::Builder::new()
                    .name(format!("canary-load-{index}"))
                    .spawn(move || {
                        let mut state = u64::from(index) | 1;
                        while !stop.load(Ordering::Relaxed) {
                            for _ in 0..4_096 {
                                state ^= state << 13;
                                state ^= state >> 7;
                                state ^= state << 17;
                            }
                            std::hint::black_box(state);
                        }
                    })
                    .expect("spawning a load thread")
            })
            .collect();
        Self { stop, workers }
    }

    /// Busy threads.
    pub fn threads(&self) -> u32 {
        u32::try_from(self.workers.len()).unwrap_or(u32::MAX)
    }
}

impl Drop for LoadedHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Twice the logical cores.
pub fn default_threads() -> u32 {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    u32::try_from(cores * 2).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loaded_host_runs_its_spinners_and_stops_on_drop() {
        let load = LoadedHost::start(2);
        assert_eq!(load.threads(), 2);
        std::thread::sleep(std::time::Duration::from_millis(20));
        drop(load);
    }

    #[test]
    fn the_default_is_twice_the_logical_cores() {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        assert_eq!(
            default_threads(),
            u32::try_from(cores * 2).unwrap_or(u32::MAX)
        );
    }
}
