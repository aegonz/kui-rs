//! CPU counters read without root: instructions retired and cycles.
//!
//! Two scopes, read together:
//! - the process, through `proc_pid_rusage(getpid(), RUSAGE_INFO_V4, ..)`
//!   (`ri_instructions`, `ri_cycles`; public API, `<libproc.h>`). It counts
//!   every thread of the process, so work a change moves to another thread
//!   still shows, and so does any helper thread's noise.
//! - the calling thread, through the `thread_selfcounts` system call
//!   (`SYS_thread_selfcounts`, `<sys/syscall.h>`; kind 1 returns the
//!   thread's instructions and cycles). It sees only the thread that runs
//!   the frame loop.
//!
//! The process scope adds another thread's counts only when that thread is
//! switched out, not as it runs. A thread that sleeps every 50 µs showed in
//! every 0.5 ms read. A thread that spins without blocking showed in steps
//! of about 216 M instructions (measured 2026-11-19 on macOS 27.2, at load
//! 10-15; on an idle machine the steps may be further apart). So a short
//! interval counts the other threads that were switched out inside it, not
//! the work they did inside it. The calling thread's own counts are always
//! current.
//!
//! Both read the same per-thread hardware counters the kernel keeps, so they
//! do not depend on how busy the machine is, except through kernel-mode
//! instructions, which they include: a page fault, a system call, an
//! interrupt or a context switch taken on the thread adds a few thousand.
//! Cycles do depend on it (frequency, cache and memory contention); they are
//! reported, never compared.

use std::ffi::{c_int, c_void};

/// `RUSAGE_INFO_V4` (`<sys/resource.h>`): the first flavor with
/// `ri_instructions`.
const RUSAGE_INFO_V4: c_int = 4;

/// `SYS_thread_selfcounts` (`<sys/syscall.h>`).
const SYS_THREAD_SELFCOUNTS: c_int = 186;

/// `thread_selfcounts` kind 1: `[instructions, cycles]` of the calling thread.
const THREAD_SELFCOUNTS_CPI: c_int = 1;

/// `struct rusage_info_v4`: a 16-byte UUID, then 35 `uint64_t` fields.
#[repr(C)]
struct RusageInfoV4 {
    uuid: [u8; 16],
    fields: [u64; 35],
}

/// Index of `ri_instructions` in [`RusageInfoV4::fields`] (byte offset 248,
/// checked against the SDK header with `offsetof`); `ri_cycles` follows.
const RI_INSTRUCTIONS: usize = 29;
const RI_CYCLES: usize = 30;

unsafe extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
    fn getpid() -> c_int;
    fn syscall(number: c_int, ...) -> c_int;
}

/// One reading of both scopes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuReading {
    pub process_instructions: u64,
    pub process_cycles: u64,
    pub thread_instructions: u64,
    pub thread_cycles: u64,
}

impl CpuReading {
    /// Read both scopes at the start of an interval: the process first and
    /// the thread last, so the process call's cost falls outside the thread
    /// interval.
    ///
    /// # Panics
    ///
    /// If either call fails: a counter that cannot be read must stop the
    /// run, never read as zero.
    pub fn start() -> Self {
        let (process_instructions, process_cycles) = process_counts();
        let (thread_instructions, thread_cycles) = thread_counts();
        Self {
            process_instructions,
            process_cycles,
            thread_instructions,
            thread_cycles,
        }
    }

    /// Read both scopes at the end of an interval: the thread first, then
    /// the process. The process interval holds one `proc_pid_rusage` call
    /// and one thread read, the same for every interval; the thread
    /// interval holds neither call's own work.
    ///
    /// # Panics
    ///
    /// As [`Self::start`].
    pub fn end() -> Self {
        let (thread_instructions, thread_cycles) = thread_counts();
        let (process_instructions, process_cycles) = process_counts();
        Self {
            process_instructions,
            process_cycles,
            thread_instructions,
            thread_cycles,
        }
    }

    /// The counts from `earlier` to `self`.
    #[must_use]
    pub fn since(self, earlier: Self) -> Self {
        Self {
            process_instructions: self
                .process_instructions
                .saturating_sub(earlier.process_instructions),
            process_cycles: self.process_cycles.saturating_sub(earlier.process_cycles),
            thread_instructions: self
                .thread_instructions
                .saturating_sub(earlier.thread_instructions),
            thread_cycles: self.thread_cycles.saturating_sub(earlier.thread_cycles),
        }
    }

    /// Add `other` into `self`.
    pub fn add(&mut self, other: Self) {
        self.process_instructions += other.process_instructions;
        self.process_cycles += other.process_cycles;
        self.thread_instructions += other.thread_instructions;
        self.thread_cycles += other.thread_cycles;
    }
}

fn process_counts() -> (u64, u64) {
    let mut info = RusageInfoV4 {
        uuid: [0; 16],
        fields: [0; 35],
    };
    // SAFETY: `info` is a writable `rusage_info_v4`, the size the V4 flavor
    // writes; the pid is this process's own.
    let status =
        unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, (&raw mut info).cast::<c_void>()) };
    assert_eq!(status, 0, "proc_pid_rusage(RUSAGE_INFO_V4) failed");
    let _ = info.uuid;
    (info.fields[RI_INSTRUCTIONS], info.fields[RI_CYCLES])
}

fn thread_counts() -> (u64, u64) {
    let mut counts = [0_u64; 2];
    // SAFETY: kind 1 writes two `uint64_t` into the 16-byte buffer passed.
    let status = unsafe {
        syscall(
            SYS_THREAD_SELFCOUNTS,
            THREAD_SELFCOUNTS_CPI,
            counts.as_mut_ptr().cast::<c_void>(),
            std::mem::size_of_val(&counts),
        )
    };
    assert_eq!(status, 0, "thread_selfcounts failed");
    counts.into()
}

#[cfg(test)]
mod tests {
    use std::hint::black_box;

    use super::*;

    /// About 4 instructions per turn of the loop below.
    fn spin(turns: u64) -> u64 {
        let mut acc = 0_u64;
        for i in 0..turns {
            acc = black_box(acc.wrapping_add(i.wrapping_mul(7)));
        }
        acc
    }

    fn instructions_for(turns: u64) -> CpuReading {
        let before = CpuReading::start();
        black_box(spin(turns));
        CpuReading::end().since(before)
    }

    #[test]
    fn the_layout_matches_the_sdk_header() {
        assert_eq!(std::mem::size_of::<RusageInfoV4>(), 296);
        assert_eq!(16 + RI_INSTRUCTIONS * 8, 248);
    }

    #[test]
    fn both_scopes_count_the_work_done_between_two_readings() {
        let small = instructions_for(1_000_000);
        let large = instructions_for(10_000_000);
        assert!(small.thread_instructions >= 1_000_000, "{small:?}");
        assert!(small.process_instructions >= small.thread_instructions);
        // Ten times the work reads close to ten times the instructions.
        let ratio = large.thread_instructions as f64 / small.thread_instructions as f64;
        assert!(
            (9.0..11.0).contains(&ratio),
            "ratio {ratio}: {small:?} {large:?}"
        );
        assert!(large.thread_cycles > 0 && large.process_cycles > 0);
    }

    /// How far the lowest of several readings of the same work may drift
    /// between two conditions. The counts include kernel-mode instructions (a
    /// preemption or an interrupt taken on the thread adds some), and tests
    /// run in parallel here, on a loaded host.
    const REPEAT_TOLERANCE: f64 = 0.01;

    /// How close to the lowest reading a clean run of the same work lands.
    /// Noise only adds instructions, so the lowest reading is the true count
    /// and a run that took no preemption sits within this band of it.
    const CLEAN_RUN_BAND: f64 = 0.01;

    /// Fixed work repeats: after one warm-up run (first-touch page faults),
    /// most of seven runs land within a percent of the lowest.
    /// Kernel-mode noise (preemptions, interrupts) can only add to a run,
    /// never subtract, so the spread between the highest and lowest runs is
    /// not a property of the counter; the cluster at the bottom is.
    #[test]
    fn most_runs_of_fixed_work_land_on_the_lowest_count() {
        black_box(instructions_for(5_000_000));
        let runs: Vec<u64> = (0..7)
            .map(|_| instructions_for(5_000_000).thread_instructions)
            .collect();
        let min = *runs.iter().min().unwrap();
        let clean = runs
            .iter()
            .filter(|&&run| (run - min) as f64 / (min as f64) < CLEAN_RUN_BAND)
            .count();
        assert!(
            clean >= 4,
            "only {clean} of 7 runs within {CLEAN_RUN_BAND} of the lowest; \
             thread instructions for fixed work: {runs:?}"
        );
    }

    /// While another thread spins, the measured thread's lowest count over
    /// seven readings matches its lowest count alone, and the process scope
    /// does count the other thread's work. Noise only adds, so the lowest of
    /// several readings is compared, never a single reading. A reading
    /// counts as beside the worker only if two of the worker's rounds ended
    /// inside it, so a whole round of its work ran inside it: on a starved
    /// run the worker may not run at all through a reading, and one round's
    /// end alone can come with none of its work (switched out after its
    /// spin, back only to count the round), so such a reading would compare
    /// alone with alone and hide a leaking scope.
    ///
    /// The worker sleeps briefly between short spins and counts its rounds.
    /// The process scope adds a thread's counts only when it is switched out
    /// (module docs), so a reading holds a whole round of the worker's work
    /// only if two of its rounds ended inside the reading; three hold two
    /// rounds, about 1.6 million instructions. Readings go on until one holds
    /// three, however long the worker takes to start or a stop of the binary
    /// lasts: a loaded machine can keep it off the CPU through the first
    /// seven (seen once in the gate train, 2026-11-19).
    #[test]
    fn the_thread_scope_leaves_out_another_threads_work() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

        /// The readings each scope takes at least: beside the worker, ones
        /// that hold at least two of its round ends, so a whole round.
        const READINGS: usize = 7;
        /// The readings a run takes at most beside the worker, waiting for
        /// seven that hold two of its round ends and one that holds three:
        /// a count, not a time.
        const MOST_READINGS: usize = 2_000;

        /// [`instructions_for`], and how many rounds `rounds` counted inside
        /// the reading.
        fn reading_with(rounds: &AtomicU64) -> (CpuReading, u64) {
            let before = CpuReading::start();
            let from = rounds.load(Ordering::SeqCst);
            black_box(spin(5_000_000));
            let to = rounds.load(Ordering::SeqCst);
            (CpuReading::end().since(before), to - from)
        }

        let stop = Arc::new(AtomicBool::new(false));
        let rounds = Arc::new(AtomicU64::new(0));
        let worker = {
            let (stop, rounds) = (Arc::clone(&stop), Arc::clone(&rounds));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    black_box(spin(200_000));
                    std::thread::sleep(std::time::Duration::from_micros(20));
                    rounds.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let mut beside = Vec::new();
        let mut with_worker = None;
        let mut taken = 0;
        while beside.len() < READINGS || with_worker.is_none() {
            assert!(
                taken < MOST_READINGS,
                "of {MOST_READINGS} readings, {} held two of the worker's round ends and \
                 {} three ({} rounds in all)",
                beside.len(),
                usize::from(with_worker.is_some()),
                rounds.load(Ordering::SeqCst)
            );
            taken += 1;
            let (reading, worker_rounds) = reading_with(&rounds);
            if worker_rounds >= 3 && with_worker.is_none() {
                with_worker = Some(reading);
            }
            if worker_rounds >= 2 {
                beside.push(reading);
            }
        }
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
        let alone: Vec<u64> = (0..READINGS)
            .map(|_| reading_with(&rounds).0.thread_instructions)
            .collect();
        let lowest_beside = beside.iter().map(|r| r.thread_instructions).min().unwrap();
        let lowest_alone = *alone.iter().min().unwrap();
        let drift = lowest_beside.abs_diff(lowest_alone) as f64 / lowest_alone as f64;
        assert!(
            drift < REPEAT_TOLERANCE,
            "lowest {lowest_beside} beside the worker against {lowest_alone} alone; \
             beside: {beside:?}; alone: {alone:?}"
        );
        // The process scope saw the worker's rounds in that reading.
        let with_worker = with_worker.expect("the loop ends on one");
        let other = with_worker.process_instructions - with_worker.thread_instructions;
        assert!(
            other >= 1_000_000,
            "the process scope missed the worker's rounds: {with_worker:?}"
        );
    }

    #[test]
    fn since_and_add_combine_intervals() {
        let a = CpuReading {
            process_instructions: 10,
            process_cycles: 20,
            thread_instructions: 5,
            thread_cycles: 8,
        };
        let b = CpuReading {
            process_instructions: 25,
            process_cycles: 50,
            thread_instructions: 9,
            thread_cycles: 18,
        };
        let mut sum = b.since(a);
        assert_eq!(
            sum,
            CpuReading {
                process_instructions: 15,
                process_cycles: 30,
                thread_instructions: 4,
                thread_cycles: 10,
            }
        );
        sum.add(sum);
        assert_eq!(sum.thread_instructions, 8);
    }
}
