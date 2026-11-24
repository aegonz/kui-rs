//! A covered window keeps ingesting its feed, on screen (F-273's window
//! proof).
//!
//! `cargo run -p kui-app --release --features metrics --example covered_feed`
//!
//! It drives itself and needs no one at the screen: it opens a window that
//! draws a feed, minimizes it after 3 s, keeps it minimized (covered) for
//! 60 s while the feed runs, restores it, then closes it and exits. The
//! whole run takes about 70 s.
//!
//! The feed is P2's, as `tests/covered.rs` replays it headless: trades at
//! 20 a second across two charts, bursts of 400 a second for 1 s every
//! 10 s from 10 s and a spike of 2,000 a second for 100 ms at 35 s, into
//! one inbox of 128 whose merge folds a trade into the waiting trade of its
//! bar; and a snapshot of each chart at 4 Hz into a latest map. Before the
//! minimize, 3 s of the steady rate run with the window visible.
//!
//! Each second while covered it prints the window loop's wakes, its ingest
//! steps and the frames it built; then the wakes once the feed stops, and
//! the frames on restore. It judges them against bars registered before its
//! first run:
//! - **Covered wakes: about 8 a second or fewer.** A covered window ingests
//!   on its 4 Hz timer (4 wakes a second) and wakes once after each ingest
//!   at the feed's next data, which arms the timer (4 more). An inbox that
//!   fills to half is ingested at once instead, so the burst seconds wake
//!   more. The bar: the median of the 60 covered seconds at most 8; no
//!   second from the second on that holds no burst, no spike and no timer
//!   period after either above 9 (the timer's steps are at least 250 ms
//!   apart, so 4 a second at most; the one more allows for the sampler's
//!   own lateness, which can stretch a sampled second a little past 1 s);
//!   and no other second from the second on above 40, a loose ceiling that
//!   a wake per push (hundreds a second in a burst) breaks. The cover's
//!   own second is printed and not judged.
//! - **Restore: one frame.** Exactly one frame is presented in the 3 s
//!   after the restore, and it paints every trade and the last
//!   snapshot of each chart that the feed sent. Builds that present
//!   nothing (the focus the restore gives the window asks for one) are
//!   printed and not judged.
//!
//! The run counts only when the window built a frame in the lead-in's last
//! second (it was visible), reported the cover (its first ingest step)
//! within 10 s of the minimize, built no frame while covered, and the feed
//! never found the inbox full and kept its schedule within 50 ms. KUI does
//! not opt out of App Nap, and neither does this proof: a minimized app may
//! be napped, which would show as a late feed.
//!
//! Exit status: 0 when both bars pass, 1 when one fails, 2 when the run
//! does not count or the window did not open.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    proof::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("covered_feed: macOS only");
    std::process::ExitCode::from(2)
}

#[cfg(target_os = "macos")]
mod proof {
    use std::collections::VecDeque;
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use block2_06::RcBlock;
    use kui_app::{CoreWindow, WindowCounts, WindowOptions, run};
    use kui_core::cells::Local;
    use kui_core::inbox::{Inbox, InboxTx, Merge, TryPushError};
    use kui_core::latest_map::{LatestMap, LatestMapTx};
    use kui_core::phase::{Body, PaintCx, Rd, StateId, lane};
    use kui_frame::COVERED_INGEST_PERIOD;
    use kui_records::{
        DeltaFlags, FrameDelta, Layer, Paint, PropId, QuadRec, RowIndex, RowKind, RowLocal,
        SegmentHeader, SegmentId,
    };
    use kui_types::{Color, Size};
    use objc2_06::MainThreadMarker;
    use objc2_app_kit_03::{NSApplication, NSWindow};
    use objc2_foundation_03::NSOperationQueue;

    /// The window's title, by which the proof finds its own window.
    const TITLE: &str = "kui: covered feed (drives itself)";

    const S: Duration = Duration::from_secs(1);
    const MS: Duration = Duration::from_millis(1);

    /// The visible lead-in before the minimize.
    const LEAD_IN: Duration = Duration::from_secs(3);
    /// How long the window stays covered, from its cover.
    const COVERED: Duration = Duration::from_mins(1);
    /// How long the window has to report the cover.
    const COVER_TIMEOUT: Duration = Duration::from_secs(10);
    /// After the feed stops and before the restore.
    const QUIET: Duration = Duration::from_secs(2);
    /// The frames on restore are counted over this.
    const RESTORED: Duration = Duration::from_secs(3);

    /// P2's inbox capacity.
    const CAPACITY: usize = 128;

    /// The bars: the median covered second's wakes, a quiet second's, and
    /// a busy second's (a burst, the spike or the timer period after).
    const MEDIAN_WAKES: u64 = 8;
    const QUIET_SECOND_WAKES: u64 = 9;
    const BUSY_SECOND_WAKES: u64 = 40;
    /// The most the covered feed may run behind its schedule.
    const MAX_LATE: Duration = Duration::from_millis(50);

    /// Bars drawn per chart.
    const DRAWN: usize = 32;

    /// One trade, or the trades of one bar merged at the inbox's tail.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Trade {
        chart: u8,
        /// The bar: the second of the run it was sent in.
        bar: u32,
        /// The last trade's price, in cents.
        close: u32,
        volume: u64,
        trades: u64,
    }

    /// The merge, as a type of its own (F-295): a trade folds into the
    /// waiting trade of its chart's bar (latest price wins, volumes and
    /// counts add); any other is refused. The compiler inlines it into the
    /// push.
    #[derive(Clone, Copy)]
    struct SameBar;

    impl Merge<Trade> for SameBar {
        const FOLDS: bool = true;

        fn fold(self, tail: &mut Trade, new: &mut Trade) -> bool {
            if tail.chart != new.chart || tail.bar != new.bar {
                return false;
            }
            tail.close = new.close;
            tail.volume += new.volume;
            tail.trades += new.trades;
            true
        }
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Bar {
        volume: u64,
        trades: u64,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Snapshot {
        seq: u32,
        price: u32,
    }

    /// Both charts: their bars and their latest snapshots.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    struct Charts {
        bars: [Vec<Bar>; 2],
        snapshots: [Snapshot; 2],
    }

    impl Charts {
        fn trade(&mut self, trade: &Trade) {
            let bars = &mut self.bars[usize::from(trade.chart)];
            let at = trade.bar as usize;
            if bars.len() <= at {
                bars.resize(at + 1, Bar::default());
            }
            let bar = &mut bars[at];
            bar.volume += trade.volume;
            bar.trades += trade.trades;
        }

        /// The trades applied, over every bar of both charts.
        fn trades(&self) -> u64 {
            self.bars.iter().flatten().map(|bar| bar.trades).sum()
        }
    }

    kui_core::state! {
        struct Feed {
            charts: Local<Charts>,
        }
    }

    /// What the window last painted, read by the driver.
    #[derive(Debug, Default)]
    struct Shown {
        paints: AtomicU64,
        /// The trades the last paint showed.
        trades: AtomicU64,
        /// The last paint's snapshot seqs, chart 0's in the high half.
        seqs: AtomicU64,
    }

    const fn seqs(snapshots: &[Snapshot; 2]) -> u64 {
        ((snapshots[0].seq as u64) << 32) | snapshots[1].seq as u64
    }

    /// The root body: both charts' last bars, chart 0 above chart 1, each
    /// bar as high as its volume.
    struct View {
        scale: f32,
        st: Option<StateId<Feed>>,
        quads: Vec<QuadRec>,
        shown: Arc<Shown>,
    }

    const BAR_COLORS: [Color; 2] = [Color::rgb(90, 200, 120), Color::rgb(230, 150, 70)];

    impl View {
        fn segment(delta: &mut FrameDelta, index: u32, quads: &[QuadRec]) {
            let mut segment = delta.begin_segment(SegmentHeader {
                id: SegmentId::new(index, 0).expect("a small segment"),
                layer: Layer::Base,
                root_row: RowIndex::ZERO,
                order_key: u64::from(index),
                clip_group: 0,
            });
            segment.push(quads);
            segment.finish();
        }
    }

    impl Body for View {
        /// A full frame writes the root row; every paint rewrites the
        /// bars and the snapshot lines, and tells the driver what it
        /// shows.
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let Some(st) = self.st else {
                return;
            };
            let charts = rd.local(&rd.state(st).charts);
            let full = cx.full();
            let delta = cx.delta();
            if full {
                delta.flags.insert(DeltaFlags::FULL);
                let row = RowLocal::new(None, RowKind::Affine).with_affine([
                    [self.scale, 0.0],
                    [0.0, self.scale],
                    [0.0, 0.0],
                ]);
                delta.write_row(PropId::new(0, 0).expect("row 0"), row);
            }
            self.quads.clear();
            for (chart, bars) in charts.bars.iter().enumerate() {
                let base = 260.0 + 260.0 * chart as f32;
                let color = Paint::Literal(BAR_COLORS[chart]);
                let first = bars.len().saturating_sub(DRAWN);
                for (slot, bar) in bars[first..].iter().enumerate() {
                    let height = (bar.volume as f32 / 40.0).min(200.0);
                    let left = 20.0 + 18.0 * slot as f32;
                    self.quads.push(QuadRec::new(
                        [left, base - height, left + 14.0, base],
                        color,
                        RowIndex::ZERO,
                    ));
                }
                // The latest snapshot: a line whose length follows its
                // price.
                let price = charts.snapshots[chart].price % 560;
                let top = base - 230.0;
                self.quads.push(QuadRec::new(
                    [20.0, top, 40.0 + price as f32, top + 4.0],
                    color,
                    RowIndex::ZERO,
                ));
            }
            View::segment(delta, 0, &self.quads);
            self.shown.trades.store(charts.trades(), Ordering::Relaxed);
            self.shown
                .seqs
                .store(seqs(&charts.snapshots), Ordering::Relaxed);
            // Release: a reader that sees this paint sees what it showed.
            self.shown.paints.fetch_add(1, Ordering::Release);
        }
    }

    /// xorshift64*: the feed's own generator, seeded.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        /// Uniform in [0, 1).
        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1_u64 << 53) as f64
        }

        /// An exponential draw of mean `mean`, at least 1 ns.
        fn exp(&mut self, mean: Duration) -> Duration {
            let draw = -(1.0 - self.unit()).ln() * mean.as_nanos() as f64;
            Duration::from_nanos(draw as u64 + 1)
        }
    }

    /// What the feed sends at a moment of its schedule.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        Trade,
        Snapshot(u8),
    }

    /// P2's trade rate at `t` from the cover, and where that rate ends: 20
    /// a second, 400 in [10k, 10k + 1) s for k ≥ 1, 2,000 in
    /// [35, 35.1) s.
    fn p2_rate(t: Duration) -> (f64, Duration) {
        let spike = (35 * S, 35 * S + 100 * MS);
        if (spike.0..spike.1).contains(&t) {
            return (2_000.0, spike.1);
        }
        let into = Duration::from_nanos((t.as_nanos() % (10 * S).as_nanos()) as u64);
        let (rate, mut to) = if t >= 10 * S && into < S {
            (400.0, t - into + S)
        } else {
            (20.0, t - into + 10 * S)
        };
        if t < spike.0 {
            to = to.min(spike.0);
        }
        (rate, to)
    }

    /// The steady rate alone (the lead-in).
    fn steady_rate(t: Duration) -> (f64, Duration) {
        (20.0, t + 10 * S)
    }

    /// Poisson trades over `length` at `rate` (piecewise constant: each
    /// piece restarts the draw at its boundary), and both charts'
    /// snapshots at 4 Hz, the second chart's half a period after the
    /// first's.
    fn schedule(
        length: Duration,
        rate: fn(Duration) -> (f64, Duration),
        rng: &mut Rng,
    ) -> Vec<(Duration, Event)> {
        let mut out = Vec::new();
        let mut t = Duration::ZERO;
        while t < length {
            let (per_second, to) = rate(t);
            let next = t + rng.exp(Duration::from_secs_f64(1.0 / per_second));
            if next >= to {
                t = to;
                continue;
            }
            t = next;
            if t < length {
                out.push((t, Event::Trade));
            }
        }
        let period = COVERED_INGEST_PERIOD;
        let mut at = Duration::ZERO;
        while at < length {
            out.push((at, Event::Snapshot(0)));
            out.push((at + period / 2, Event::Snapshot(1)));
            at += period;
        }
        out.retain(|(at, _)| *at < length);
        out.sort_by_key(|(at, _)| *at);
        out
    }

    /// Whether covered second `second` (from the cover) holds no burst, no
    /// spike and no timer period after either.
    fn quiet_second(second: u32) -> bool {
        let from = S * second;
        let to = from + S;
        let mut busy = vec![(35 * S, 35 * S + 100 * MS)];
        busy.extend((1..6).map(|k| (10 * S * k, 10 * S * k + S)));
        busy.iter()
            .all(|&(start, end)| to <= start || from >= end + COVERED_INGEST_PERIOD)
    }

    /// The median of `values` (the upper one of an even count).
    fn median(values: &[u64]) -> u64 {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted.get(sorted.len() / 2).copied().unwrap_or(0)
    }

    /// Run `work` on the proof's window (the app's window titled
    /// [`TITLE`]; AppKit may hold others), on the main thread, soon.
    fn on_main(work: fn(&NSWindow)) {
        let block = RcBlock::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            for window in NSApplication::sharedApplication(mtm).windows().iter() {
                if window.title().to_string() == TITLE {
                    work(&window);
                }
            }
        });
        // SAFETY: the block holds only a fn pointer, which is `Send`.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
    }

    /// The counts at one moment.
    #[derive(Clone, Copy, Debug, Default)]
    struct Reading {
        wakes: u64,
        ingests: u64,
        builds: u64,
        frames: u64,
    }

    impl Reading {
        fn of(counts: &WindowCounts) -> Self {
            Self {
                wakes: counts.wakes(),
                ingests: counts.ingests(),
                builds: counts.builds(),
                frames: counts.frames(),
            }
        }

        fn since(self, earlier: Self) -> Self {
            Self {
                wakes: self.wakes - earlier.wakes,
                ingests: self.ingests - earlier.ingests,
                builds: self.builds - earlier.builds,
                frames: self.frames - earlier.frames,
            }
        }
    }

    /// The exit statuses.
    const PASS: u8 = 0;
    const FAIL: u8 = 1;
    const INVALID: u8 = 2;

    /// What the covered seconds and the restore read.
    #[derive(Debug, Default)]
    struct Outcome {
        /// Each covered second's wakes.
        wakes: Vec<u64>,
        /// Frames built from the cover to the restore.
        built: u64,
        /// The 3 s after the restore.
        restored: Reading,
        /// Paints in those 3 s, and what the last one showed.
        painted: u64,
        trades: u64,
        seqs: u64,
    }

    /// The feed's producer and the run's judge, on a thread of its own.
    struct Driver {
        counts: Arc<WindowCounts>,
        shown: Arc<Shown>,
        /// Where the exit status goes, before the window closes.
        status: Arc<AtomicU8>,
        trades: InboxTx<Trade, SameBar>,
        snapshots: LatestMapTx<u8, Snapshot>,
        rng: Rng,
        price: [u32; 2],
        seq: u32,
        /// The run's start: a trade's bar is its second from it.
        start: Instant,
        /// Trades the inbox refused (full), waiting to be pushed again.
        backlog: VecDeque<Trade>,
        refused: u64,
        /// What the feed sent: its trades and the last snapshots.
        sent: u64,
        last: [Snapshot; 2],
        /// The most a send or a second's sample ran behind its schedule.
        late: Duration,
    }

    impl Driver {
        /// Send one event of the schedule.
        fn send(&mut self, event: Event) {
            match event {
                Event::Trade => {
                    let chart = (self.rng.next() % 2) as u8;
                    let cents = &mut self.price[usize::from(chart)];
                    *cents = (*cents + (self.rng.next() % 21) as u32)
                        .saturating_sub(10)
                        .max(1);
                    let trade = Trade {
                        chart,
                        bar: self.start.elapsed().as_secs() as u32,
                        close: *cents,
                        volume: 1 + self.rng.next() % 100,
                        trades: 1,
                    };
                    self.sent += 1;
                    self.backlog.push_back(trade);
                }
                Event::Snapshot(chart) => {
                    self.seq += 1;
                    let snapshot = Snapshot {
                        seq: self.seq,
                        price: self.price[usize::from(chart)],
                    };
                    self.last[usize::from(chart)] = snapshot;
                    self.snapshots
                        .set(chart, snapshot)
                        .expect("the window is open");
                }
            }
            self.flush();
        }

        /// Push what waits, in order, until the inbox refuses one.
        fn flush(&mut self) {
            while let Some(&trade) = self.backlog.front() {
                match self.trades.try_push(trade) {
                    Ok(()) => drop(self.backlog.pop_front()),
                    Err(TryPushError::Full(_)) => {
                        self.refused += 1;
                        return;
                    }
                    Err(TryPushError::Closed(_)) => panic!("the window closed"),
                }
            }
        }

        /// Send `schedule` from `from`, calling `second` at each whole
        /// second of it, up to `length`.
        fn play(
            &mut self,
            from: Instant,
            length: Duration,
            schedule: &[(Duration, Event)],
            mut second: impl FnMut(&mut Self, u32),
        ) {
            let mut next = 1_u32;
            for &(at, event) in schedule {
                while S * next <= at {
                    self.sleep_until(from + S * next);
                    second(self, next - 1);
                    next += 1;
                }
                self.sleep_until(from + at);
                // A wake that came past a second's end samples that second
                // before the send, so the send counts in its own second.
                while S * next <= length && Instant::now() >= from + S * next {
                    second(self, next - 1);
                    next += 1;
                }
                self.send(event);
            }
            while S * next <= length {
                self.sleep_until(from + S * next);
                self.flush();
                second(self, next - 1);
                next += 1;
            }
        }

        /// Sleep until `at`, noting how late the wake came. macOS may
        /// stretch a timed sleep by up to half its length (timer
        /// coalescing), so it sleeps half of what is left until 2 ms are.
        fn sleep_until(&mut self, at: Instant) {
            while let Some(left) = at.checked_duration_since(Instant::now()) {
                if left > 2 * MS {
                    thread::sleep(left / 2);
                } else {
                    thread::sleep(left);
                    break;
                }
            }
            self.late = self.late.max(Instant::now().saturating_duration_since(at));
        }

        /// The run; its exit status is stored before the window closes.
        fn run(mut self) -> ! {
            println!(
                "covered_feed: bars registered before the run: covered wakes, the median \
                 second at most {MEDIAN_WAKES}, no quiet second from the second on above \
                 {QUIET_SECOND_WAKES} and no busy one above {BUSY_SECOND_WAKES}; restore, \
                 exactly 1 frame presented in {}s, painting everything sent",
                RESTORED.as_secs()
            );
            let lead_in = schedule(LEAD_IN, steady_rate, &mut self.rng);
            // The builds one second before the lead-in ends: a window that
            // builds none in its last second is not visible, and its
            // minimize would cover nothing.
            let mut last_second = 0;
            self.play(self.start, LEAD_IN, &lead_in, |driver, second| {
                if second + 2 == LEAD_IN.as_secs() as u32 {
                    last_second = Reading::of(&driver.counts).builds;
                }
            });
            let Some(covered) = self.cover(last_second) else {
                on_main(|window| window.deminiaturize(None));
                thread::sleep(S);
                self.close(INVALID);
            };
            let mut outcome = self.covered(covered);
            self.restore(&mut outcome);
            let status = self.judge(&outcome);
            self.close(status)
        }

        /// Minimize the window and wait for its cover: its first ingest
        /// step. The cover's instant, or `None` when the window was not
        /// visible (`builds` a second before is its builds now) or past
        /// the timeout.
        fn cover(&mut self, builds: u64) -> Option<Instant> {
            let before = Reading::of(&self.counts);
            println!(
                "lead-in: {} frames built in {}s, {} in the last; minimizing",
                before.builds,
                LEAD_IN.as_secs(),
                before.builds - builds
            );
            if before.builds == builds {
                println!("INVALID: the window built no frame in the lead-in's last second");
                return None;
            }
            let minimized = Instant::now();
            on_main(|window| window.miniaturize(None));
            while Reading::of(&self.counts).ingests == before.ingests {
                if minimized.elapsed() > COVER_TIMEOUT {
                    println!(
                        "INVALID: the window reported no cover within {}s of the minimize",
                        COVER_TIMEOUT.as_secs()
                    );
                    return None;
                }
                self.flush();
                thread::sleep(MS);
            }
            let covered = Instant::now();
            println!(
                "covered {:.0} ms after the minimize",
                (covered - minimized).as_secs_f64() * 1e3
            );
            Some(covered)
        }

        /// P2's feed for 60 s from the cover, a line a second, then 2 s
        /// with the feed stopped.
        fn covered(&mut self, covered: Instant) -> Outcome {
            let script = schedule(COVERED, p2_rate, &mut self.rng);
            self.late = Duration::ZERO;
            let mut outcome = Outcome::default();
            let mut last = Reading::of(&self.counts);
            self.play(covered, COVERED, &script, |driver, second| {
                let now = Reading::of(&driver.counts);
                let step = now.since(last);
                last = now;
                outcome.built += step.builds;
                outcome.wakes.push(step.wakes);
                let note = if second == 0 {
                    " (the cover: not judged alone)"
                } else if quiet_second(second) {
                    ""
                } else {
                    " (a burst or the spike: a busy second)"
                };
                println!(
                    "covered {second:2}s: {:3} wakes, {:2} ingests, {} built{note}",
                    step.wakes, step.ingests, step.builds
                );
            });
            println!(
                "the feed ran at most {:.1} ms behind its schedule",
                self.late.as_secs_f64() * 1e3
            );
            let stopped = Reading::of(&self.counts);
            thread::sleep(QUIET);
            let tail = Reading::of(&self.counts).since(stopped);
            println!(
                "feed stopped: {} wakes and {} ingests in the next {}s",
                tail.wakes,
                tail.ingests,
                QUIET.as_secs()
            );
            outcome.built += tail.builds;
            outcome
        }

        /// Restore the window and read its frames for 3 s.
        fn restore(&self, outcome: &mut Outcome) {
            let restoring = Reading::of(&self.counts);
            let paints = self.shown.paints.load(Ordering::Relaxed);
            on_main(|window| window.deminiaturize(None));
            thread::sleep(RESTORED);
            outcome.restored = Reading::of(&self.counts).since(restoring);
            outcome.painted = self.shown.paints.load(Ordering::Acquire) - paints;
            outcome.trades = self.shown.trades.load(Ordering::Relaxed);
            outcome.seqs = self.shown.seqs.load(Ordering::Relaxed);
            println!(
                "restored: {} built, {} presented, {} painted; the paint shows {} of {} trades, \
                 snapshots {:#x} (sent {:#x})",
                outcome.restored.builds,
                outcome.restored.frames,
                outcome.painted,
                outcome.trades,
                self.sent,
                outcome.seqs,
                seqs(&self.last)
            );
        }

        /// The bars, and whether the run counts.
        fn judge(&self, outcome: &Outcome) -> u8 {
            let mut valid = true;
            if outcome.built > 0 {
                println!("INVALID: {} frames built while covered", outcome.built);
                valid = false;
            }
            if self.late > MAX_LATE {
                println!(
                    "INVALID: the feed ran {:.1} ms behind its schedule (at most {} ms)",
                    self.late.as_secs_f64() * 1e3,
                    MAX_LATE.as_millis()
                );
                valid = false;
            }
            if self.refused > 0 {
                println!(
                    "INVALID: the feed found the inbox full {} times",
                    self.refused
                );
                valid = false;
            }
            let middle = median(&outcome.wakes);
            let quiet_max = outcome
                .wakes
                .iter()
                .zip(0_u32..)
                .skip(1)
                .filter(|&(_, second)| quiet_second(second))
                .map(|(&count, _)| count)
                .max()
                .unwrap_or(0);
            let busy_max = outcome
                .wakes
                .iter()
                .zip(0_u32..)
                .skip(1)
                .filter(|&(_, second)| !quiet_second(second))
                .map(|(&count, _)| count)
                .max()
                .unwrap_or(0);
            let wakes_pass = middle <= MEDIAN_WAKES
                && quiet_max <= QUIET_SECOND_WAKES
                && busy_max <= BUSY_SECOND_WAKES;
            println!(
                "bar covered wakes: median {middle}/s (at most {MEDIAN_WAKES}), quiet seconds' \
                 max {quiet_max}/s (at most {QUIET_SECOND_WAKES}), busy seconds' max \
                 {busy_max}/s (at most {BUSY_SECOND_WAKES}): {}",
                verdict(wakes_pass)
            );
            let everything = outcome.trades == self.sent && outcome.seqs == seqs(&self.last);
            let restore_pass = outcome.restored.frames == 1 && outcome.painted == 1 && everything;
            println!(
                "bar restore: {} presented ({} built), {} painted, shows everything sent {}: {}",
                outcome.restored.frames,
                outcome.restored.builds,
                outcome.painted,
                everything,
                verdict(restore_pass)
            );
            if !valid {
                println!("result: the run does not count");
                INVALID
            } else if wakes_pass && restore_pass {
                println!("result: PASS");
                PASS
            } else {
                println!("result: FAIL");
                FAIL
            }
        }

        /// Store `status`, then close the window: `run` returns, and the
        /// process exits with it. A window still open 15 s later (its close
        /// never reached the runner) exits the process from here.
        fn close(&self, status: u8) -> ! {
            self.status.store(status, Ordering::Relaxed);
            on_main(|window| window.performClose(None));
            thread::sleep(15 * S);
            eprintln!("covered_feed: the window did not close; exiting");
            std::process::exit(i32::from(status));
        }
    }

    const fn verdict(pass: bool) -> &'static str {
        if pass { "PASS" } else { "FAIL" }
    }

    pub fn main() -> ExitCode {
        let shown = Arc::new(Shown::default());
        let status = Arc::new(AtomicU8::new(INVALID));
        let options = WindowOptions {
            title: TITLE.to_owned(),
            size: Size::new(620.0, 540.0),
            background: Color::rgb(24, 24, 28),
            ..WindowOptions::default()
        };
        let view_shown = Arc::clone(&shown);
        let driver_status = Arc::clone(&status);
        let opened = run(
            options,
            move |viewport| View {
                scale: viewport.scale,
                st: None,
                quads: Vec::with_capacity(2 * (DRAWN + 1)),
                shown: view_shown,
            },
            move |window: &mut CoreWindow| {
                let (inbox, trades) = Inbox::new(window.changes(), CAPACITY, SameBar);
                let (map, snapshots) = LatestMap::new(window.changes(), 2, Snapshot::default());
                let root = window.root();
                let counts = window.counts();
                let mut lease = window.lease();
                let st = lease.insert_state(|cx| Feed {
                    charts: cx.local(Charts::default()),
                });
                lease.own_inbox(inbox, st, |feed: &mut Feed, marks, trade: &mut Trade| {
                    feed.charts.edit(marks, |charts| charts.trade(trade));
                });
                lease.own_latest_map(map, st, |feed: &mut Feed, marks, chart: u8, snapshot| {
                    feed.charts.edit(marks, |charts| {
                        charts.snapshots[usize::from(chart)] = snapshot;
                    });
                });
                lease.body_mut::<View>(root).expect("the view").st = Some(st);
                let driver = Driver {
                    counts,
                    shown,
                    status: driver_status,
                    trades,
                    snapshots,
                    rng: Rng(0x00A2_FEED | 1),
                    price: [10_000, 25_000],
                    seq: 0,
                    start: Instant::now(),
                    backlog: VecDeque::new(),
                    refused: 0,
                    sent: 0,
                    last: [Snapshot::default(); 2],
                    late: Duration::ZERO,
                };
                thread::Builder::new()
                    .name("covered-feed".to_owned())
                    .spawn(move || driver.run())
                    .expect("the driver thread");
            },
        );
        if let Err(error) = opened {
            eprintln!("covered_feed: {error}");
            return ExitCode::from(INVALID);
        }
        ExitCode::from(status.load(Ordering::Relaxed))
    }
}
