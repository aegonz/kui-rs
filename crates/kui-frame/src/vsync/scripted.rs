//! A deterministic link for T0: jittered timestamps, late callbacks,
//! skipped ticks, a mid-run period change and an underclocked cadence,
//! delivered against an injected clock.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{LinkSink, LinkTick, VsyncKind, VsyncSource, sanitize_period};
use crate::clock::Clock;

/// How a [`ScriptedLink`] misbehaves. Every "every n-th" field counts
/// vsyncs from 1; 0 disables it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkScript {
    /// V(0).
    pub first_vsync: Instant,
    /// The starting refresh period.
    pub period: Duration,
    /// How many vsyncs to script.
    pub vsyncs: u64,
    /// Each timestamp moves by up to ± this from the nominal vsync.
    pub timestamp_jitter: Duration,
    /// Each callback arrives up to this long after its timestamp.
    pub max_callback_delay: Duration,
    /// Every n-th callback arrives an extra `late_by` late.
    pub late_every: u64,
    /// The extra lateness of a late callback.
    pub late_by: Duration,
    /// Every n-th vsync delivers no callback at all.
    pub skip_every: u64,
    /// From vsync n on, the period is this.
    pub period_change: Option<(u64, Duration)>,
    /// The display's native period every tick reports; `None` means the
    /// script's own period (after a `period_change`, the new one). Set it
    /// to script an underclocked link: a cadence slower than the display.
    pub native_period: Option<Duration>,
    /// PRNG seed for jitter and delay.
    pub seed: u64,
}

impl LinkScript {
    /// A perfect link: no jitter, no delay, no skips.
    pub const fn steady(first_vsync: Instant, period: Duration, vsyncs: u64) -> Self {
        Self {
            first_vsync,
            period,
            vsyncs,
            timestamp_jitter: Duration::ZERO,
            max_callback_delay: Duration::ZERO,
            late_every: 0,
            late_by: Duration::ZERO,
            skip_every: 0,
            period_change: None,
            native_period: None,
            seed: 0,
        }
    }

    /// The T0 link: ±50 µs timestamp jitter, callbacks up to 1 ms late,
    /// every 13th callback 3 ms later still, and every 29th vsync skipped.
    pub const fn jittered(first_vsync: Instant, period: Duration, vsyncs: u64, seed: u64) -> Self {
        Self {
            first_vsync,
            period,
            vsyncs,
            timestamp_jitter: Duration::from_micros(50),
            max_callback_delay: Duration::from_millis(1),
            late_every: 13,
            late_by: Duration::from_millis(3),
            skip_every: 29,
            period_change: None,
            native_period: None,
            seed,
        }
    }

    /// This script with the period switching to `period` from vsync `at`.
    #[must_use]
    pub const fn with_period_change(mut self, at: u64, period: Duration) -> Self {
        self.period_change = Some((at, period));
        self
    }
}

#[derive(Clone, Copy, Debug)]
struct ScriptedTick {
    deliver_at: Instant,
    tick: LinkTick,
}

/// SplitMix64: small, deterministic, good enough for jitter.
struct SplitMix64(u64);

impl SplitMix64 {
    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: Duration) -> Duration {
        let bound_ns = u64::try_from(bound.as_nanos()).unwrap_or(u64::MAX);
        if bound_ns == 0 {
            Duration::ZERO
        } else {
            Duration::from_nanos(self.next() % (bound_ns + 1))
        }
    }
}

const fn every(n: u64, index: u64) -> bool {
    n > 0 && (index + 1).is_multiple_of(n)
}

fn schedule(script: &LinkScript) -> Vec<ScriptedTick> {
    let mut rng = SplitMix64(script.seed);
    let mut ticks = Vec::new();
    let mut nominal = script.first_vsync;
    let mut period = sanitize_period(script.period);
    let mut last_delivery = script.first_vsync;
    for index in 0..script.vsyncs {
        if let Some((at, new_period)) = script.period_change
            && index == at
        {
            period = sanitize_period(new_period);
        }
        let timestamp = nominal + rng.below(script.timestamp_jitter * 2) - script.timestamp_jitter;
        let mut delay = rng.below(script.max_callback_delay);
        if every(script.late_every, index) {
            delay += script.late_by;
        }
        let deliver_at = (timestamp.max(nominal) + delay).max(last_delivery);
        if !every(script.skip_every, index) {
            ticks.push(ScriptedTick {
                deliver_at,
                tick: LinkTick {
                    timestamp,
                    target: timestamp + period,
                    period,
                    native_period: script.native_period.map_or(period, sanitize_period),
                },
            });
            last_delivery = deliver_at;
        }
        nominal += period;
    }
    ticks
}

/// A pull-driven [`VsyncSource`] for tests: the test asks when the next
/// callback is due, moves its clock there, and calls
/// [`deliver_due`](Self::deliver_due), which hands every due tick to the
/// sink.
pub struct ScriptedLink {
    ticks: Vec<ScriptedTick>,
    cursor: usize,
    running: bool,
    delivered: u64,
    clock: Arc<dyn Clock>,
    sink: Arc<dyn LinkSink>,
}

impl ScriptedLink {
    /// A stopped link playing `script`.
    pub fn new(script: &LinkScript, clock: Arc<dyn Clock>, sink: Arc<dyn LinkSink>) -> Self {
        Self {
            ticks: schedule(script),
            cursor: 0,
            running: false,
            delivered: 0,
            clock,
            sink,
        }
    }

    /// When the next callback arrives, or `None` when stopped or exhausted.
    pub fn next_delivery(&self) -> Option<Instant> {
        if !self.running {
            return None;
        }
        self.ticks.get(self.cursor).map(|t| t.deliver_at)
    }

    /// Deliver every callback due at the clock's current reading. Returns
    /// how many were delivered.
    pub fn deliver_due(&mut self) -> usize {
        if !self.running {
            return 0;
        }
        let now = self.clock.now();
        let mut count = 0;
        while let Some(next) = self.ticks.get(self.cursor)
            && next.deliver_at <= now
        {
            self.sink.tick(next.tick);
            self.cursor += 1;
            count += 1;
        }
        self.delivered += count as u64;
        count
    }

    /// Callbacks delivered so far.
    pub const fn delivered(&self) -> u64 {
        self.delivered
    }

    /// The timestamp of the last scripted vsync, or `None` for an empty
    /// script.
    pub fn last_vsync(&self) -> Option<Instant> {
        self.ticks.last().map(|t| t.tick.timestamp)
    }
}

impl VsyncSource for ScriptedLink {
    fn start(&mut self) {
        if self.running {
            return;
        }
        self.running = true;
        let now = self.clock.now();
        while self
            .ticks
            .get(self.cursor)
            .is_some_and(|t| t.tick.timestamp < now)
        {
            self.cursor += 1;
        }
    }

    fn stop(&mut self) {
        self.running = false;
    }

    fn is_running(&self) -> bool {
        self.running
    }

    /// A scripted link has no display behind it, so it reports the
    /// timer-class kind.
    fn kind(&self) -> VsyncKind {
        VsyncKind::DeadlineGrid
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{LinkScript, ScriptedLink};
    use crate::clock::{Clock, ManualClock};
    use crate::vsync::{LinkSink, LinkTick, VsyncKind, VsyncSource};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<(Instant, LinkTick)>>);

    struct ClockedRecorder {
        clock: Arc<ManualClock>,
        seen: Recorder,
    }

    impl LinkSink for ClockedRecorder {
        fn tick(&self, tick: LinkTick) {
            self.seen.0.lock().unwrap().push((self.clock.now(), tick));
        }
    }

    const T: Duration = Duration::from_nanos(8_333_333);

    fn drain(link: &mut ScriptedLink, clock: &ManualClock) {
        while let Some(at) = link.next_delivery() {
            clock.set(at.max(clock.now()));
            link.deliver_due();
        }
    }

    fn run(script: &LinkScript) -> Vec<(Instant, LinkTick)> {
        let clock = Arc::new(ManualClock::new(script.first_vsync));
        let sink = Arc::new(ClockedRecorder {
            clock: clock.clone(),
            seen: Recorder::default(),
        });
        let mut link = ScriptedLink::new(script, clock.clone(), sink.clone());
        assert_eq!(link.kind(), VsyncKind::DeadlineGrid);
        link.start();
        drain(&mut link, &clock);
        sink.seen.0.lock().unwrap().clone()
    }

    #[test]
    fn a_steady_script_ticks_every_period_on_time() {
        let v0 = Instant::now();
        let seen = run(&LinkScript::steady(v0, T, 10));
        assert_eq!(seen.len(), 10);
        for (index, (delivered, tick)) in seen.iter().enumerate() {
            assert_eq!(tick.timestamp, v0 + T * index as u32);
            assert_eq!(*delivered, tick.timestamp);
            assert_eq!(tick.target, tick.timestamp + T);
        }
    }

    #[test]
    fn a_jittered_script_skips_delays_and_stays_ordered() {
        let v0 = Instant::now();
        let script = LinkScript::jittered(v0, T, 290, 7);
        let seen = run(&script);
        assert_eq!(seen.len(), 290 - 10, "every 29th vsync is skipped");
        let mut late = 0;
        for pair in seen.windows(2) {
            assert!(pair[1].0 >= pair[0].0, "deliveries out of order");
            assert!(pair[1].1.timestamp > pair[0].1.timestamp);
        }
        for (delivered, tick) in &seen {
            assert!(*delivered >= tick.timestamp, "delivered before its vsync");
            if *delivered - tick.timestamp >= Duration::from_millis(3) {
                late += 1;
            }
        }
        assert!(late >= 20, "only {late} late callbacks");
    }

    #[test]
    fn a_period_change_takes_effect_at_its_vsync() {
        let v0 = Instant::now();
        let sixty = Duration::from_nanos(16_666_667);
        let seen = run(&LinkScript::steady(v0, T, 20).with_period_change(10, sixty));
        assert!(seen[..10].iter().all(|(_, t)| t.period == T));
        assert!(seen[10..].iter().all(|(_, t)| t.period == sixty));
        assert_eq!(seen[11].1.timestamp - seen[10].1.timestamp, sixty);
    }

    /// An underclocked link: a 60 Hz cadence on a 120 Hz display. Without
    /// `native_period` the native period is the script's own.
    #[test]
    fn a_script_reports_its_native_period() {
        let v0 = Instant::now();
        let sixty = Duration::from_nanos(16_666_667);
        let underclocked = LinkScript {
            native_period: Some(T),
            ..LinkScript::steady(v0, sixty, 5)
        };
        let seen = run(&underclocked);
        assert!(
            seen.iter()
                .all(|(_, tick)| tick.period == sixty && tick.native_period == T)
        );
        let plain = run(&LinkScript::steady(v0, sixty, 5).with_period_change(3, T));
        assert!(seen.len() == 5 && plain.len() == 5);
        assert!(
            plain
                .iter()
                .all(|(_, tick)| tick.native_period == tick.period)
        );
    }

    #[test]
    fn a_stopped_link_delivers_nothing_and_restarts_at_the_next_vsync() {
        let v0 = Instant::now();
        let clock = Arc::new(ManualClock::new(v0));
        let sink = Arc::new(ClockedRecorder {
            clock: clock.clone(),
            seen: Recorder::default(),
        });
        let mut link =
            ScriptedLink::new(&LinkScript::steady(v0, T, 100), clock.clone(), sink.clone());
        assert_eq!(link.next_delivery(), None);
        clock.set(v0 + T * 10 + Duration::from_millis(1));
        assert_eq!(link.deliver_due(), 0);
        link.start();
        // The provided `next_deadline`/`poll` stay inert for a source that
        // ticks on its own, so the link thread never polls (or spins on) it.
        assert_eq!(link.next_deadline(), None, "a started link has no deadline");
        link.poll(v0 + T * 50);
        assert!(
            sink.seen.0.lock().unwrap().is_empty(),
            "the default poll delivers nothing"
        );
        assert_eq!(link.next_delivery(), Some(v0 + T * 11));
        clock.set(v0 + T * 11);
        assert_eq!(link.deliver_due(), 1);
        link.stop();
        assert!(!link.is_running());
        assert_eq!(link.delivered(), 1);
    }
}
