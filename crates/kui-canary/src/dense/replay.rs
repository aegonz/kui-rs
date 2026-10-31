//! B3's replay: a synthetic tape, one publication cell every chart of the
//! group samples, playback from 1x to 1024x with skip-quiet, and
//! acquisition bursts (`workloads.md` §5 B3).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kui::DirtyRegistry;
use kui::interaction::ElementId;
use parking_lot::Mutex;

use super::deck::Deck;
use super::{ChartData, RESIDENT_BARS, Stamps, Targets};
use crate::chart::model::{Candle, ChartModelReplica};
use crate::scene::LiveStimulus;
use crate::weights::ReplicaWeights;
use crate::workload::{WorkloadCounters, bump};

/// Nanoseconds per second.
pub const NS_PER_S: u64 = 1_000_000_000;
/// Seconds in one period of the tape.
pub const TAPE_PERIOD_S: u64 = 1_800;
/// The tape's segments: (start s, end s, prints per second).
pub const SEGMENTS: [(u64, u64, u64); 5] = [
    (0, 600, 200),
    (600, 680, 2_000),
    (680, 780, 0),
    (780, 1_700, 200),
    (1_700, 1_800, 0),
];
/// Prints in one period (computed from `SEGMENTS`).
pub const PRINTS_PER_PERIOD: u64 = 464_000;
/// The replay range: 62.5 tape periods.
pub const RANGE_NS: u64 = 112_500 * NS_PER_S;
/// One skip-quiet rung (estimate).
pub const QUIET_RUNG: Duration = Duration::from_millis(250);
/// Rungs a quiet stretch climbs, at most (`WL:216`).
pub const QUIET_RUNGS: u32 = 8;
/// Skip-quiet phases start this far before a quiet stretch.
pub const QUIET_LEAD_NS: u64 = 250_000_000;

const PERIOD_NS: u64 = TAPE_PERIOD_S * NS_PER_S;

/// Prints on the tape before `ns`.
pub fn prints_before(ns: u64) -> u64 {
    let into = u128::from(ns % PERIOD_NS);
    let partial: u128 = SEGMENTS
        .iter()
        .map(|&(start, end, rate)| {
            let start = u128::from(start * NS_PER_S);
            let end = u128::from(end * NS_PER_S);
            (into.clamp(start, end) - start) * u128::from(rate)
        })
        .sum();
    (ns / PERIOD_NS) * PRINTS_PER_PERIOD
        + u64::try_from(partial / u128::from(NS_PER_S)).unwrap_or(u64::MAX)
}

fn segment_at(ns: u64) -> (u64, u64, u64) {
    let into = ns % PERIOD_NS;
    SEGMENTS
        .iter()
        .copied()
        .find(|&(start, end, _)| (start * NS_PER_S..end * NS_PER_S).contains(&into))
        .unwrap_or(SEGMENTS[0])
}

/// Prints per second at `ns`.
pub fn rate_at(ns: u64) -> u64 {
    segment_at(ns).2
}

/// The end of the quiet stretch `ns` is in, if it is in one.
pub fn quiet_end(ns: u64) -> Option<u64> {
    let (_, end, rate) = segment_at(ns);
    (rate == 0).then(|| ns - ns % PERIOD_NS + end * NS_PER_S)
}

/// The start of the first quiet stretch at or after `ns` (`ns` itself if quiet).
pub fn next_quiet_start(ns: u64) -> u64 {
    if quiet_end(ns).is_some() {
        return ns;
    }
    let base = ns - ns % PERIOD_NS;
    SEGMENTS
        .iter()
        .filter(|&&(_, _, rate)| rate == 0)
        .map(|&(start, _, _)| base + start * NS_PER_S)
        .find(|&start| start >= ns)
        .unwrap_or(base + PERIOD_NS + SEGMENTS[2].0 * NS_PER_S)
}

/// A chart's bar size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timeframe {
    /// Bars of this many seconds.
    Seconds(u64),
    /// Bars of this many prints.
    Ticks(u64),
}

impl Timeframe {
    /// The bar `ns` falls in.
    pub fn bar_at(self, ns: u64) -> u64 {
        match self {
            Self::Seconds(seconds) => ns / (seconds.max(1) * NS_PER_S),
            Self::Ticks(prints) => prints_before(ns) / prints.max(1),
        }
    }

    /// Bars closed between `from_ns` and `to_ns`; none backwards.
    pub fn bars_between(self, from_ns: u64, to_ns: u64) -> u64 {
        self.bar_at(to_ns).saturating_sub(self.bar_at(from_ns))
    }

    /// The model time step of a new bar (tick bars step 1 s).
    pub const fn bar_seconds(self) -> i64 {
        match self {
            Self::Seconds(seconds) => seconds as i64,
            Self::Ticks(_) => 1,
        }
    }
}

/// B3's group: 1 s, 1 min, 5 min and 100-tick bars.
pub const GROUP: [Timeframe; 4] = [
    Timeframe::Seconds(1),
    Timeframe::Seconds(60),
    Timeframe::Seconds(300),
    Timeframe::Ticks(100),
];

/// What a group publishes: one sequence for every reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Publication {
    /// Increases with every publication.
    pub seq: u64,
    /// The playhead.
    pub cursor_ns: u64,
    /// Increases with every seek.
    pub seek: u64,
}

/// One replay group's publication cell.
#[derive(Default)]
pub struct ReplayGroup {
    latest: Mutex<Publication>,
    targets: Targets,
    stamps: Stamps,
}

impl ReplayGroup {
    /// An empty group at the range's start.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The newest publication.
    pub fn latest(&self) -> Publication {
        *self.latest.lock()
    }

    /// Playback moved the playhead to `cursor_ns`.
    pub fn play_to(&self, cursor_ns: u64) {
        self.publish(|latest| latest.cursor_ns = cursor_ns);
    }

    /// A seek to `cursor_ns`.
    pub fn seek_to(&self, cursor_ns: u64) {
        self.publish(|latest| {
            latest.cursor_ns = cursor_ns;
            latest.seek += 1;
        });
    }

    /// Data arrived without moving the playhead (a burst or a result).
    pub fn publish_data(&self) {
        self.publish(|_| {});
    }

    /// Mark `id` for paint on every publication.
    pub fn attach(&self, registry: Arc<DirtyRegistry>, id: ElementId) {
        self.targets.attach(registry, id);
    }

    /// Stop marking `id`.
    pub fn detach(&self, id: ElementId) {
        self.targets.detach(id);
    }

    /// `kui_frame::timings::stamp_ns` of every publication.
    pub fn stamps(&self) -> Vec<u64> {
        self.stamps.to_vec()
    }

    fn publish(&self, change: impl FnOnce(&mut Publication)) {
        {
            let mut latest = self.latest.lock();
            latest.seq += 1;
            change(&mut latest);
        }
        self.stamps.push_now();
        self.targets.notify();
    }
}

struct SourceState {
    model: ChartModelReplica,
    applied: Publication,
    window: Vec<Candle>,
}

/// One chart's view of a group: its timeframe's model, rolled forward by
/// playback and rewritten from its deck by a seek.
pub struct ReplaySource {
    group: Arc<ReplayGroup>,
    timeframe: Timeframe,
    deck: Option<Arc<Deck>>,
    state: Mutex<SourceState>,
    counters: Arc<WorkloadCounters>,
}

impl ReplaySource {
    /// A source on `group` at `timeframe`, seeking through `deck` if it has one.
    pub fn new(
        group: Arc<ReplayGroup>,
        timeframe: Timeframe,
        deck: Option<Arc<Deck>>,
        weights: &ReplicaWeights,
        counters: Arc<WorkloadCounters>,
    ) -> Arc<Self> {
        let model = ChartModelReplica::synthetic(weights);
        let window = model.visible(RESIDENT_BARS).to_vec();
        Arc::new(Self {
            group,
            timeframe,
            deck,
            state: Mutex::new(SourceState {
                model,
                applied: Publication::default(),
                window,
            }),
            counters,
        })
    }

    /// The bar size.
    pub const fn timeframe(&self) -> Timeframe {
        self.timeframe
    }

    /// Apply `latest` and everything published before it in one step.
    ///
    /// Only playback counts as new bars. A source without a deck walks its
    /// model on through a seek's jump as well, but those bars are the jump's,
    /// so a step that applies a seek counts none.
    fn apply(&self, state: &mut SourceState, latest: Publication) {
        let seeking = latest.seek != state.applied.seek;
        if let (true, Some(deck)) = (seeking, &self.deck) {
            deck.window(Deck::bar_of(latest.cursor_ns), &mut state.window);
            state.model.rewrite_window(&state.window);
        } else {
            let bars = self
                .timeframe
                .bars_between(state.applied.cursor_ns, latest.cursor_ns);
            state.model.append_bars(
                usize::try_from(bars).unwrap_or(usize::MAX),
                self.timeframe.bar_seconds(),
            );
            if !seeking {
                bump(&self.counters.new_bars, bars);
            }
        }
        bump(&self.counters.publications, 1);
        bump(
            &self.counters.publications_coalesced,
            latest.seq - state.applied.seq - 1,
        );
        state.applied = latest;
    }
}

impl ChartData for ReplaySource {
    fn sample(&self) -> (ChartModelReplica, u64) {
        let latest = self.group.latest();
        let mut state = self.state.lock();
        if latest.seq > state.applied.seq {
            self.apply(&mut state, latest);
        }
        (state.model.clone(), state.applied.seq)
    }

    fn attach(&self, registry: Arc<DirtyRegistry>, id: ElementId) {
        self.group.attach(registry, id);
    }

    fn detach(&self, id: ElementId) {
        self.group.detach(id);
    }
}

/// Where a scrub track sends its drag.
pub trait SeekSink: Send + Sync {
    /// The thumb is at `cursor_ns` mid-drag.
    fn preview(&self, cursor_ns: u64);
    /// The thumb was released at `cursor_ns`.
    fn commit(&self, cursor_ns: u64);
}

/// Playback state of a rig.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    /// The playhead holds.
    Paused,
    /// This many tape seconds per second.
    Speed(u64),
    /// 1x while prints flow; in a quiet stretch one ×2 rung every
    /// [`QUIET_RUNG`] up to [`QUIET_RUNGS`], stopping at the stretch's end.
    SkipQuiet,
}

struct RigState {
    playback: Playback,
    cursor_ns: u64,
    quiet_for: Duration,
}

/// Moves a group's playhead.
///
/// A playback step and a seek each publish under the rig's lock, so one from
/// a stimulus thread and one from the UI thread publish in the order they
/// moved the playhead: the group never ends on a playhead the rig has left.
/// The lock order is rig → group.
pub struct ReplayRig {
    group: Arc<ReplayGroup>,
    state: Mutex<RigState>,
}

impl ReplayRig {
    /// A paused rig at the range's start.
    pub fn new(group: Arc<ReplayGroup>) -> Arc<Self> {
        Arc::new(Self {
            group,
            state: Mutex::new(RigState {
                playback: Playback::Paused,
                cursor_ns: 0,
                quiet_for: Duration::ZERO,
            }),
        })
    }

    /// The group it moves.
    pub const fn group(&self) -> &Arc<ReplayGroup> {
        &self.group
    }

    /// Switch playback; a skip-quiet climb restarts.
    pub fn set(&self, playback: Playback) {
        let mut state = self.state.lock();
        state.playback = playback;
        state.quiet_for = Duration::ZERO;
    }

    /// The playback state.
    pub fn playback(&self) -> Playback {
        self.state.lock().playback
    }

    /// The playhead.
    pub fn cursor_ns(&self) -> u64 {
        self.state.lock().cursor_ns
    }

    /// Move the playhead to `cursor_ns` and publish it as a seek.
    pub fn jump_to(&self, cursor_ns: u64) {
        let cursor_ns = cursor_ns.min(RANGE_NS);
        let mut state = self.state.lock();
        state.cursor_ns = cursor_ns;
        state.quiet_for = Duration::ZERO;
        self.group.seek_to(cursor_ns);
    }

    /// Play `elapsed` of time; publish if the playhead moved.
    pub fn advance(&self, elapsed: Duration) {
        let step = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let mut state = self.state.lock();
        let next = match state.playback {
            Playback::Paused => state.cursor_ns,
            Playback::Speed(speed) => state.cursor_ns.saturating_add(step.saturating_mul(speed)),
            Playback::SkipQuiet => {
                if let Some(end) = quiet_end(state.cursor_ns) {
                    let rung = (state.quiet_for.as_nanos() / QUIET_RUNG.as_nanos())
                        .min(u128::from(QUIET_RUNGS));
                    state.quiet_for += elapsed;
                    let rung = u32::try_from(rung).unwrap_or(QUIET_RUNGS);
                    state.cursor_ns.saturating_add(step << rung).min(end)
                } else {
                    state.quiet_for = Duration::ZERO;
                    state.cursor_ns.saturating_add(step)
                }
            }
        }
        .min(RANGE_NS);
        if next == state.cursor_ns {
            return;
        }
        state.cursor_ns = next;
        self.group.play_to(next);
    }
}

impl SeekSink for ReplayRig {
    fn preview(&self, cursor_ns: u64) {
        self.set(Playback::Paused);
        self.jump_to(cursor_ns);
    }

    fn commit(&self, cursor_ns: u64) {
        self.jump_to(cursor_ns);
        self.set(Playback::Speed(1));
    }
}

/// Acquisition publications in each 100 ms window of a second (`WL:451`).
pub const BURST_WINDOWS: [u64; 10] = [42, 42, 42, 42, 42, 42, 27, 0, 0, 0];
/// Publications per second (computed).
pub const BURSTS_PER_S: u64 = 279;

/// The whole seconds of `elapsed`, and the 100 ms window it is in.
fn burst_window(elapsed: Duration) -> (u64, usize) {
    let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let window = usize::try_from((ms % 1_000) / 100).unwrap_or(BURST_WINDOWS.len() - 1);
    (ms / 1_000, window)
}

/// Publications due by `elapsed`; each window's burst is due at its start.
pub fn bursts_due(elapsed: Duration) -> u64 {
    let (seconds, window) = burst_window(elapsed);
    seconds * BURSTS_PER_S + BURST_WINDOWS[..=window].iter().sum::<u64>()
}

/// Publishes the bursts into a group.
///
/// A step publishes what its own 100 ms window has not sent yet. A step
/// that comes late skips the bursts of the windows it missed rather than
/// sending them with its own, so no window carries more than its burst
/// (`WL:451`); `issued` then falls behind `bursts_due` by what was skipped.
pub struct PublicationBursts {
    group: Arc<ReplayGroup>,
    issued: AtomicU64,
    /// `bursts_due` at the latest step: what was published or skipped.
    passed: AtomicU64,
}

impl PublicationBursts {
    /// Bursts into `group`, none issued yet.
    pub fn new(group: Arc<ReplayGroup>) -> Arc<Self> {
        Arc::new(Self {
            group,
            issued: AtomicU64::new(0),
            passed: AtomicU64::new(0),
        })
    }

    /// Publications issued so far.
    pub fn issued(&self) -> u64 {
        self.issued.load(Ordering::Acquire)
    }
}

impl LiveStimulus for PublicationBursts {
    fn period(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn step(&self, elapsed: Duration) {
        let due = bursts_due(elapsed);
        let from = self.passed.fetch_max(due, Ordering::AcqRel);
        if from >= due {
            return;
        }
        let window_start = due - BURST_WINDOWS[burst_window(elapsed).1];
        let first = from.max(window_start);
        if first > from {
            tracing::warn!(
                skipped = first - from,
                "a late burst step skipped the windows it missed"
            );
        }
        for _ in first..due {
            self.group.publish_data();
        }
        self.issued.fetch_add(due - first, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Instant;

    use super::*;
    use crate::dense::deck::Acquisition;
    use crate::workload::read;

    const S: u64 = NS_PER_S;
    /// How long a spawned call may take to reach the lock a race test watches.
    const REACHED: Duration = Duration::from_secs(10);
    /// How long a call blocked on the group's cell must keep holding the lock
    /// it publishes under: far longer than a call that frees it at once holds it.
    const HELD: Duration = Duration::from_millis(500);

    #[test]
    fn the_tape_has_its_segments_and_its_period_count() {
        assert_eq!(prints_before(600 * S), 120_000);
        assert_eq!(prints_before(680 * S), 280_000);
        assert_eq!(prints_before(780 * S), 280_000, "quiet");
        assert_eq!(prints_before(TAPE_PERIOD_S * S), PRINTS_PER_PERIOD);
        assert_eq!(
            prints_before((TAPE_PERIOD_S + 1) * S),
            PRINTS_PER_PERIOD + 200
        );
        let sum: u64 = SEGMENTS
            .iter()
            .map(|&(start, end, rate)| (end - start) * rate)
            .sum();
        assert_eq!(sum, PRINTS_PER_PERIOD);
        assert_eq!(rate_at(650 * S), 2_000);
        assert_eq!(quiet_end(700 * S), Some(780 * S));
        assert_eq!(quiet_end(1_750 * S), Some(1_800 * S));
        assert_eq!(quiet_end(100 * S), None);
        assert_eq!(next_quiet_start(1_105 * S), 1_700 * S);
        assert_eq!(next_quiet_start(1_750 * S), 1_750 * S, "already quiet");
        assert_eq!(next_quiet_start(1_801 * S), (1_800 + 680) * S);
    }

    #[test]
    fn timeframes_count_the_bars_they_close() {
        assert_eq!(Timeframe::Seconds(60).bars_between(0, 125 * S), 2);
        assert_eq!(Timeframe::Ticks(100).bars_between(0, S), 2);
        assert_eq!(Timeframe::Ticks(100).bars_between(600 * S, 601 * S), 20);
        assert_eq!(
            Timeframe::Seconds(1).bars_between(9 * S, 3 * S),
            0,
            "never backwards"
        );
    }

    #[test]
    fn a_source_rolls_forward_and_counts_what_it_coalesced() {
        let counters = Arc::new(WorkloadCounters::default());
        let group = ReplayGroup::new();
        let source = ReplaySource::new(
            Arc::clone(&group),
            Timeframe::Seconds(1),
            None,
            &ReplicaWeights::default(),
            Arc::clone(&counters),
        );
        let (before, first) = source.sample();
        assert_eq!(first, 0);
        group.play_to(3 * S);
        group.publish_data();
        let (after, publication) = source.sample();
        assert_eq!(publication, 2);
        assert_eq!(after.candles.len(), before.candles.len());
        let last = before.candles[before.candles.len() - 1];
        assert_eq!(
            after.candles[after.candles.len() - 1].time_s,
            last.time_s + 3
        );
        assert_eq!(read(&counters.new_bars), 3);
        assert_eq!(read(&counters.publications), 1);
        assert_eq!(read(&counters.publications_coalesced), 1);
    }

    #[test]
    fn a_seek_rewrites_the_newest_bars_from_the_deck() {
        let counters = Arc::new(WorkloadCounters::default());
        let group = ReplayGroup::new();
        let deck = Deck::new(1);
        let source = ReplaySource::new(
            Arc::clone(&group),
            Timeframe::Seconds(60),
            Some(Arc::clone(&deck)),
            &ReplicaWeights::default(),
            counters,
        );
        group.seek_to(RANGE_NS / 4);
        let (model, _) = source.sample();
        let last = Deck::bar_of(RANGE_NS / 4);
        assert_eq!(last, 25_000, "tiles 21-25 are warm");
        assert_eq!(model.candles[model.candles.len() - 1], deck.bar(last));
        assert_eq!(
            model.candles[model.candles.len() - RESIDENT_BARS],
            deck.bar(last + 1 - RESIDENT_BARS)
        );
    }

    #[test]
    fn a_seek_without_a_deck_walks_the_model_on_but_plays_no_bars() {
        let counters = Arc::new(WorkloadCounters::default());
        let group = ReplayGroup::new();
        let source = ReplaySource::new(
            Arc::clone(&group),
            Timeframe::Seconds(1),
            None,
            &ReplicaWeights::default(),
            Arc::clone(&counters),
        );
        let (before, _) = source.sample();
        let last = before.candles[before.candles.len() - 1];
        group.seek_to(600 * S);
        let (sought, _) = source.sample();
        assert_eq!(
            sought.candles[sought.candles.len() - 1].time_s,
            last.time_s + 600,
            "the model walked on to the playhead"
        );
        assert_eq!(read(&counters.new_bars), 0, "a jump is not playback");
        group.play_to(603 * S);
        source.sample();
        assert_eq!(read(&counters.new_bars), 3);
    }

    #[test]
    fn only_a_seek_rewrites_from_the_deck() {
        let counters = Arc::new(WorkloadCounters::default());
        let group = ReplayGroup::new();
        let deck = Deck::new(0);
        let source = ReplaySource::new(
            Arc::clone(&group),
            Timeframe::Seconds(1),
            Some(Arc::clone(&deck)),
            &ReplicaWeights::default(),
            Arc::clone(&counters),
        );
        group.seek_to(RANGE_NS / 4);
        let (sought, _) = source.sample();
        let landed = deck.bar(Deck::bar_of(RANGE_NS / 4));
        assert_eq!(sought.candles[sought.candles.len() - 1], landed);
        group.play_to(RANGE_NS / 4 + 3 * S);
        let (played, _) = source.sample();
        let len = played.candles.len();
        assert_eq!(
            (played.candles[len - 3].open, played.candles[len - 1].time_s),
            (landed.close, landed.time_s + 3),
            "playback walks three bars on from the seek's newest bar"
        );
        assert_eq!(read(&counters.new_bars), 3);
        group.publish_data();
        let (unmoved, _) = source.sample();
        assert!(
            unmoved == played,
            "data without a seek or a move leaves the model"
        );
    }

    #[test]
    fn skip_quiet_climbs_eight_rungs_and_stops_at_the_stretch_end() {
        let rig = ReplayRig::new(ReplayGroup::new());
        rig.jump_to(1_700 * S - QUIET_LEAD_NS);
        rig.set(Playback::SkipQuiet);
        rig.advance(QUIET_RUNG);
        assert_eq!(rig.cursor_ns(), 1_700 * S, "1x into the quiet stretch");
        for _ in 0..QUIET_RUNGS {
            rig.advance(QUIET_RUNG);
        }
        assert_eq!(
            rig.cursor_ns(),
            1_763_750_000_000,
            "0.25 s x (1 + 2 + ... + 128)"
        );
        rig.advance(QUIET_RUNG);
        assert_eq!(
            rig.cursor_ns(),
            1_800 * S,
            "the ninth step stops at the end"
        );
        rig.advance(QUIET_RUNG);
        assert_eq!(rig.cursor_ns(), 1_800 * S + QUIET_LEAD_NS, "1x again");
    }

    #[test]
    fn the_next_quiet_stretch_climbs_from_1x_again() {
        let rig = ReplayRig::new(ReplayGroup::new());
        rig.jump_to(680 * S);
        rig.set(Playback::SkipQuiet);
        for _ in 0..=QUIET_RUNGS {
            rig.advance(QUIET_RUNG);
        }
        assert_eq!(rig.cursor_ns(), 780 * S, "the first stretch's end");
        rig.advance(Duration::from_secs(920));
        assert_eq!(rig.cursor_ns(), 1_700 * S, "1x through the prints");
        rig.advance(QUIET_RUNG);
        assert_eq!(
            rig.cursor_ns(),
            1_700_250_000_000,
            "1x into the next stretch"
        );
    }

    #[test]
    fn playback_publishes_and_a_pause_does_not() {
        let group = ReplayGroup::new();
        let rig = ReplayRig::new(Arc::clone(&group));
        rig.advance(Duration::from_secs(1));
        assert_eq!(group.latest().seq, 0, "paused");
        rig.set(Playback::Speed(16));
        rig.advance(Duration::from_millis(500));
        assert_eq!(group.latest().cursor_ns, 8 * S);
        assert_eq!(group.latest().seq, 1);
        rig.preview(2 * S);
        assert_eq!(rig.playback(), Playback::Paused);
        assert_eq!(group.latest().seek, 1);
        rig.commit(3 * S);
        assert_eq!(rig.playback(), Playback::Speed(1));
        assert_eq!(group.latest().cursor_ns, 3 * S);
    }

    /// Runs `rig_call` on another thread while the group's cell is held, so it
    /// cannot publish yet; true if the rig's lock was free meanwhile with its
    /// playhead already moved.
    ///
    /// It waits on the rig's lock rather than on a time, so a host that starts
    /// the call late cannot pass it untested: once the call has the lock, it
    /// either keeps it while blocked on the cell or frees it with the playhead
    /// moved.
    fn frees_the_rig_before_publishing(rig_call: fn(&ReplayRig)) -> bool {
        let group = ReplayGroup::new();
        let rig = ReplayRig::new(Arc::clone(&group));
        rig.set(Playback::Speed(1));
        let cell = group.latest.lock();
        let caller = {
            let rig = Arc::clone(&rig);
            std::thread::spawn(move || rig_call(&rig))
        };
        let moved = |state: &RigState| state.cursor_ns != 0;
        let deadline = Instant::now() + REACHED;
        let freed = loop {
            if rig.state.is_locked() {
                break rig
                    .state
                    .try_lock_for(HELD)
                    .is_some_and(|state| moved(&state));
            }
            if rig.state.try_lock().is_some_and(|state| moved(&state)) {
                break true;
            }
            assert!(
                Instant::now() < deadline,
                "the call never took the rig's lock"
            );
            std::thread::yield_now();
        };
        drop(cell);
        caller.join().expect("the rig call");
        assert_eq!(group.latest().cursor_ns, rig.cursor_ns());
        freed
    }

    #[test]
    fn a_rig_publishes_its_playhead_before_another_thread_can_move_it() {
        // A rig that frees its lock with its moved playhead unpublished lets a
        // seek from another thread in, and the late publish then overwrites
        // that seek's playhead in the group.
        assert!(
            !frees_the_rig_before_publishing(|rig| rig.advance(Duration::from_secs(1))),
            "a playback step"
        );
        assert!(
            !frees_the_rig_before_publishing(|rig| rig.jump_to(5 * S)),
            "a seek"
        );
    }

    #[test]
    fn a_preview_during_a_landing_is_not_undone_by_its_resume() {
        // The group's cell is held, so a poll on the clock's thread blocks in
        // its first landing. A poll that lands and resumes outside the
        // acquisition's lock lets a preview from the UI thread in meanwhile:
        // play then resumes after that preview, mid-drag, and FetchBars warms
        // the tiles around the preview's playhead instead of the commit's.
        let group = ReplayGroup::new();
        let rig = ReplayRig::new(Arc::clone(&group));
        let deck = Deck::new(0);
        let acquisition = Acquisition::new(
            Arc::clone(&rig),
            vec![Arc::clone(&deck)],
            Arc::new(WorkloadCounters::default()),
        );
        acquisition.commit(RANGE_NS / 2);
        acquisition.set_now(Duration::from_secs(1));
        let cell = group.latest.lock();
        let poll = {
            let acquisition = Arc::clone(&acquisition);
            std::thread::spawn(move || acquisition.poll())
        };
        // Wait on the acquisition rather than on a time, so a host that starts
        // the poll late cannot pass this untested. `in_flight` takes the
        // acquisition's lock: asked from another thread, it answers 4 until
        // the poll takes its results, and then it waits while the poll holds
        // the lock through its blocked landing, or answers 0 at once if the
        // poll freed the lock to land outside it.
        let deadline = Instant::now() + REACHED;
        let (probe, held) = loop {
            let (sender, answer) = std::sync::mpsc::channel();
            let probe = {
                let acquisition = Arc::clone(&acquisition);
                std::thread::spawn(move || {
                    let _ = sender.send(acquisition.in_flight());
                })
            };
            match answer.recv_timeout(HELD) {
                Ok(4) => probe.join().expect("the probe"),
                Ok(_) => break (probe, false),
                Err(RecvTimeoutError::Timeout) => break (probe, true),
                Err(RecvTimeoutError::Disconnected) => panic!("the probe failed"),
            }
            assert!(Instant::now() < deadline, "the poll never took its results");
            std::thread::yield_now();
        };
        assert!(
            held,
            "a poll blocked in its first landing holds the acquisition's lock"
        );
        let preview = {
            let acquisition = Arc::clone(&acquisition);
            std::thread::spawn(move || acquisition.preview(RANGE_NS / 5))
        };
        drop(cell);
        poll.join().expect("the poll");
        probe.join().expect("the probe");
        preview.join().expect("the preview");
        assert_eq!(rig.playback(), Playback::Paused, "no resume mid-drag");
        assert!(!deck.is_warm(20), "the preview's cold tile stays cold");
        assert_eq!(group.latest().cursor_ns, RANGE_NS / 5);
    }

    #[test]
    fn bursts_cap_at_42_per_window_and_279_a_second() {
        assert!(BURST_WINDOWS.iter().all(|&size| size <= 42));
        assert_eq!(BURST_WINDOWS.iter().sum::<u64>(), BURSTS_PER_S);
        assert_eq!(bursts_due(Duration::ZERO), 42);
        assert_eq!(bursts_due(Duration::from_millis(99)), 42);
        assert_eq!(bursts_due(Duration::from_millis(100)), 84);
        assert_eq!(bursts_due(Duration::from_millis(650)), 279);
        assert_eq!(bursts_due(Duration::from_millis(999)), 279);
        assert_eq!(bursts_due(Duration::from_secs(1)), 279 + 42);
        let group = ReplayGroup::new();
        let bursts = PublicationBursts::new(Arc::clone(&group));
        bursts.step(Duration::ZERO);
        bursts.step(Duration::from_millis(150));
        assert_eq!(group.latest().seq, 84);
        assert_eq!(bursts.issued(), 84);
    }

    #[test]
    fn a_late_step_publishes_only_its_own_windows_burst() {
        let group = ReplayGroup::new();
        let bursts = PublicationBursts::new(Arc::clone(&group));
        bursts.step(Duration::ZERO);
        // No step in windows 1 and 2: their bursts are not sent with 3's.
        bursts.step(Duration::from_millis(350));
        assert_eq!(group.latest().seq, 84, "42 in window 3, as in every window");
        bursts.step(Duration::from_millis(399));
        assert_eq!(group.latest().seq, 84, "window 3's burst went out once");
        bursts.step(Duration::from_millis(400));
        assert_eq!(group.latest().seq, 126);
        // A late step into a quiet window publishes nothing.
        bursts.step(Duration::from_millis(750));
        bursts.step(Duration::from_secs(1));
        assert_eq!(group.latest().seq, 168);
        assert_eq!(bursts.issued(), 168);
    }
}
