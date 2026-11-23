//! A planted regression in the render workloads, for the gate's own
//! validation (F-192 validation 3; docs/perf/v2-ab-check.md, "The floor").
//!
//! It is compiled in only with the `ab-plant` feature, so no gate build
//! carries it (the gate builds without features; without it every type here
//! is empty and every call compiles to nothing), and it acts only while
//! `KUI_AB_PLANT` names one:
//! - `frame:P`: P percent more frame-thread instructions, every frame, inside
//!   the frame's measured interval ([`Plant::frame`]);
//! - `helper:P`: P percent of the frame thread's instructions per frame done
//!   on a helper thread that the frame waits for, right after the frame's
//!   measured interval and inside the span ([`Plant::helper`]): work
//!   on the frame's critical path that only the span's off-thread count sees.
//!   The hand-off (a mutex and a condition variable, no allocation per frame)
//!   costs the frame thread kernel instructions outside its measured
//!   interval, and the helper its own: about 16 000 a round trip (measured
//!   2026-11-23), several times a 1 % plant on a 200 000-instruction row. So
//!   the helper is handed the work every few frames, the fewest that keep the
//!   hand-off at no more than half the plant (a divisor of the measured
//!   frames, so every frame's share is handed off), and its own cost, measured
//!   when the plant is made, is taken off the spin: the helper adds P percent
//!   in all, as the note on stderr says.
//!
//! The share is of the workload's own frame-thread instructions per frame:
//! the median over its warm-up frames (their first frames cost more).

/// The frame-thread instructions of each warm-up frame (empty without the
/// feature).
#[derive(Default)]
pub struct Warmup {
    #[cfg(feature = "ab-plant")]
    frames: Vec<u64>,
}

/// One warm-up frame's opening reading (empty without the feature).
pub struct Mark {
    #[cfg(feature = "ab-plant")]
    cpu: kui_counters::cpu::CpuReading,
}

/// The planted work, or none. A helper thread is stopped and joined by
/// [`Plant::finish`], or when it drops.
pub struct Plant {
    #[cfg(feature = "ab-plant")]
    work: real::Work,
}

#[cfg(not(feature = "ab-plant"))]
impl Warmup {
    #[inline]
    pub const fn start(&self) -> Mark {
        Mark {}
    }

    #[inline]
    pub const fn add(&mut self, _: Mark) {}

    #[inline]
    pub const fn plant(self, _frames: u64) -> Plant {
        Plant {}
    }
}

#[cfg(not(feature = "ab-plant"))]
impl Plant {
    #[inline]
    pub const fn frame(&self) {}

    #[inline]
    pub const fn helper(&self) {}

    #[inline]
    pub const fn finish(self) {}
}

#[cfg(feature = "ab-plant")]
impl Warmup {
    pub fn start(&self) -> Mark {
        Mark {
            cpu: kui_counters::cpu::CpuReading::start(),
        }
    }

    pub fn add(&mut self, mark: Mark) {
        self.frames.push(
            kui_counters::cpu::CpuReading::end()
                .since(mark.cpu)
                .thread_instructions,
        );
    }

    /// The plant `KUI_AB_PLANT` names, sized to these frames, for a run of
    /// `frames` measured frames.
    ///
    /// # Panics
    ///
    /// On a value it cannot read: a plant that silently does nothing would
    /// read as a gate that misses it.
    pub fn plant(mut self, frames: u64) -> Plant {
        self.frames.sort_unstable();
        let per_frame = self.frames.get(self.frames.len() / 2).copied().unwrap_or(0) as f64;
        Plant {
            work: real::Work::from_env(
                std::env::var("KUI_AB_PLANT").ok().as_deref(),
                per_frame,
                frames,
            ),
        }
    }
}

#[cfg(feature = "ab-plant")]
impl Plant {
    /// Inside the frame's measured interval: `frame:P`'s spin.
    pub fn frame(&self) {
        self.work.frame();
    }

    /// After the frame's measured interval, inside the span: `helper:P`'s
    /// hand-off, waited for.
    pub fn helper(&self) {
        self.work.helper();
    }

    /// Stop and join a helper thread (outside the span).
    pub fn finish(self) {
        drop(self.work);
    }
}

#[cfg(any(feature = "ab-plant", test))]
mod parse {
    /// What `KUI_AB_PLANT` asks for: `frame:P` (true) or `helper:P` (false),
    /// P a finite positive percent; `None` for any other value.
    pub fn plant(value: &str) -> Option<(bool, f64)> {
        let (kind, pct) = value.split_once(':')?;
        let pct = pct
            .parse::<f64>()
            .ok()
            .filter(|p| p.is_finite() && *p > 0.0)?;
        match kind {
            "frame" => Some((true, pct)),
            "helper" => Some((false, pct)),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::plant;

        #[test]
        fn a_plant_reads_only_a_kind_and_a_finite_positive_percent() {
            assert_eq!(plant("frame:1"), Some((true, 1.0)));
            assert_eq!(plant("helper:2.5"), Some((false, 2.5)));
            for bad in [
                "",
                "frame",
                "frame:",
                "frame:0",
                "frame:-1",
                "helper:inf",
                "helper:NaN",
                "frame:1%",
                "both:1",
                "frame 1",
            ] {
                assert_eq!(plant(bad), None, "{bad}");
            }
        }
    }
}

#[cfg(feature = "ab-plant")]
mod real {
    use std::cell::Cell;
    use std::hint::black_box;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard};
    use std::thread::JoinHandle;

    use kui_counters::cpu::CpuReading;

    pub enum Work {
        None,
        Frame(u64),
        Helper(Helper),
    }

    /// The helper's mailbox: the spin asked for, whether it is done, and
    /// whether the helper is to stop.
    #[derive(Default)]
    struct Slot {
        job: Option<u64>,
        done: bool,
        stop: bool,
    }

    #[derive(Default)]
    struct Shared {
        slot: Mutex<Slot>,
        changed: Condvar,
    }

    pub struct Helper {
        shared: Arc<Shared>,
        thread: Option<JoinHandle<()>>,
        /// The spin handed off every `period` frames.
        iterations: u64,
        period: u64,
        /// Frames seen so far.
        frame: Cell<u64>,
    }

    #[inline(never)]
    fn spin(iterations: u64) -> u64 {
        let mut x = 0_u64;
        for i in 0..iterations {
            x = black_box(x.wrapping_mul(31).wrapping_add(i));
        }
        x
    }

    /// Instructions one spin iteration retires on this thread.
    fn per_iteration() -> f64 {
        const N: u64 = 1_000_000;
        let before = CpuReading::start();
        black_box(spin(N));
        CpuReading::end().since(before).thread_instructions as f64 / N as f64
    }

    fn lock(shared: &Shared) -> MutexGuard<'_, Slot> {
        shared.slot.lock().expect("the plant's mailbox")
    }

    fn serve(shared: &Shared) {
        let mut slot = lock(shared);
        loop {
            while slot.job.is_none() && !slot.stop {
                slot = shared.changed.wait(slot).expect("the plant's mailbox");
            }
            if slot.stop {
                return;
            }
            let n = slot.job.take().unwrap_or(0);
            drop(slot);
            black_box(spin(n));
            slot = lock(shared);
            slot.done = true;
            shared.changed.notify_all();
        }
    }

    impl Helper {
        fn start() -> Self {
            let shared = Arc::new(Shared::default());
            let theirs = Arc::clone(&shared);
            let thread = std::thread::Builder::new()
                .name("kui-ab-plant".to_owned())
                .spawn(move || serve(&theirs))
                .expect("the plant's helper thread");
            Self {
                shared,
                thread: Some(thread),
                iterations: 0,
                period: 1,
                frame: Cell::new(0),
            }
        }

        /// Hand `n` iterations to the helper and wait until it has spun them.
        fn round_trip(&self, n: u64) {
            let mut slot = lock(&self.shared);
            slot.job = Some(n);
            slot.done = false;
            self.shared.changed.notify_all();
            while !slot.done {
                slot = self.shared.changed.wait(slot).expect("the plant's mailbox");
            }
        }

        /// What one empty hand-off adds off the frame thread, in
        /// instructions: the least over four batches of sixteen (another
        /// thread's work inside a batch only raises it).
        fn hand_off(&self) -> f64 {
            const N: u64 = 16;
            (0..4)
                .map(|_| {
                    let before = CpuReading::start();
                    for _ in 0..N {
                        self.round_trip(0);
                    }
                    let spent = CpuReading::end().since(before);
                    spent
                        .process_instructions
                        .saturating_sub(spent.thread_instructions) as f64
                        / N as f64
                })
                .fold(f64::INFINITY, f64::min)
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            lock(&self.shared).stop = true;
            self.shared.changed.notify_all();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    impl Work {
        pub fn from_env(value: Option<&str>, per_frame: f64, frames: u64) -> Self {
            let Some(value) = value else {
                return Self::None;
            };
            let Some((frame, pct)) = super::parse::plant(value) else {
                panic!(
                    "KUI_AB_PLANT={value}: expected frame:P or helper:P, P a finite positive \
                     percent"
                );
            };
            let target = per_frame * pct / 100.0;
            let each = per_iteration();
            if frame {
                let iterations = (target / each).round() as u64;
                eprintln!(
                    "kui-ab plant: {value}: {target:.0} instructions per frame on the frame \
                     thread ({iterations} iterations)"
                );
                return Self::Frame(iterations);
            }
            let mut helper = Helper::start();
            let cost = helper.hand_off();
            // The fewest frames per hand-off that keep it at no more than half
            // the plant, among the divisors of the run's frames.
            let frames = frames.max(1);
            let need = (2.0 * cost / target.max(1.0)).ceil() as u64;
            helper.period = (1..=frames)
                .find(|d| frames.is_multiple_of(*d) && *d >= need)
                .unwrap_or(frames);
            let owed = helper.period as f64 * target;
            helper.iterations = ((owed - cost).max(0.0) / each).round() as u64;
            eprintln!(
                "kui-ab plant: {value}: {target:.0} instructions per frame off the frame thread: \
                 a hand-off every {} frames (its own cost {cost:.0}), the spin {} iterations{}",
                helper.period,
                helper.iterations,
                if cost > owed {
                    " (the hand-off alone is more than asked)"
                } else {
                    ""
                }
            );
            Self::Helper(helper)
        }

        pub fn frame(&self) {
            if let Self::Frame(n) = self {
                black_box(spin(*n));
            }
        }

        pub fn helper(&self) {
            if let Self::Helper(helper) = self {
                let frame = helper.frame.get() + 1;
                helper.frame.set(frame);
                if frame.is_multiple_of(helper.period) {
                    helper.round_trip(helper.iterations);
                }
            }
        }
    }
}
