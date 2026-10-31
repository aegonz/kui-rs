//! B4's decks: 100,000 bars per chart in 1,000-bar tiles, some of them cold
//! until FetchBars warms them (`workloads.md` §5 B4).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;

use super::replay::{Playback, RANGE_NS, ReplayRig, SeekSink};
use crate::chart::model::{Candle, synthetic_candle};
use crate::scene::FRAME_DT;
use crate::workload::{WorkloadCounters, bump};

/// Bars in one chart's deck.
pub const DECK_BARS: usize = 100_000;
/// Bars per tile.
pub const TILE_BARS: usize = 1_000;
/// Every this-many-th tile starts cold (estimate).
pub const COLD_EVERY: usize = 10;
/// Tiles on each side of the playhead FetchBars warms.
pub const WARM_RADIUS: usize = 2;

/// A cold placeholder's high and low distance from its price.
const PLACEHOLDER_MARGIN: f64 = 0.4;

/// One chart's deck.
pub struct Deck {
    bars: Vec<Candle>,
    warm: Vec<AtomicBool>,
}

impl Deck {
    /// A deck whose prices are shifted by `seed`, every tenth tile cold.
    pub fn new(seed: usize) -> Arc<Self> {
        let shift = seed as f64 * 0.7;
        let bars = (0..DECK_BARS)
            .map(|index| {
                let mut bar = synthetic_candle(index);
                bar.open += shift;
                bar.high += shift;
                bar.low += shift;
                bar.close += shift;
                bar
            })
            .collect();
        let warm = (0..DECK_BARS / TILE_BARS)
            .map(|tile| AtomicBool::new(!tile.is_multiple_of(COLD_EVERY)))
            .collect();
        Arc::new(Self { bars, warm })
    }

    /// The deck bar under playhead `cursor_ns`.
    pub fn bar_of(cursor_ns: u64) -> usize {
        let scaled = u128::from(cursor_ns.min(RANGE_NS)) * DECK_BARS as u128 / u128::from(RANGE_NS);
        usize::try_from(scaled)
            .unwrap_or(DECK_BARS)
            .min(DECK_BARS - 1)
    }

    /// Bar `index`, warm or not.
    pub fn bar(&self, index: usize) -> Candle {
        self.bars[index.min(DECK_BARS - 1)]
    }

    /// Whether `tile` is loaded.
    pub fn is_warm(&self, tile: usize) -> bool {
        self.warm
            .get(tile)
            .is_some_and(|warm| warm.load(Ordering::Acquire))
    }

    /// Tiles not loaded yet.
    pub fn cold_tiles(&self) -> usize {
        self.warm
            .iter()
            .filter(|warm| !warm.load(Ordering::Acquire))
            .count()
    }

    /// FetchBars landed: the tiles within [`WARM_RADIUS`] of bar `bar` load.
    pub fn warm_around(&self, bar: usize) {
        let tile = bar / TILE_BARS;
        let last = (tile + WARM_RADIUS).min(self.warm.len() - 1);
        for warm in &self.warm[tile.saturating_sub(WARM_RADIUS)..=last] {
            warm.store(true, Ordering::Release);
        }
    }

    /// Fill `out` with the bars ending at bar `last`: warm tiles copy the
    /// deck, cold tiles repeat the last warm close before them (the first
    /// bar's open when the window starts cold) as a flat placeholder.
    ///
    /// A placeholder opens and closes at that price, with its high and low
    /// 0.4 from it as every other bar's are at least, so a window of
    /// placeholders still has a price range and the dense chart's candles
    /// and outputs stay inside its price pane.
    ///
    /// Where every shown bar is a placeholder, that range is the 0.8 they
    /// span plus the chart's 2% pad on each side, so each wick crosses
    /// about 96% of the price pane: a run of placeholders paints as a block
    /// of full-height wicks around a one-point flat body.
    pub fn window(&self, last: usize, out: &mut [Candle]) {
        let end = (last + 1).clamp(out.len(), DECK_BARS);
        let start = end - out.len();
        let mut flat = self.bars[start].open;
        for (slot, index) in out.iter_mut().zip(start..end) {
            if self.is_warm(index / TILE_BARS) {
                *slot = self.bars[index];
                flat = slot.close;
            } else {
                *slot = Candle {
                    time_s: self.bars[index].time_s,
                    open: flat,
                    high: flat + PLACEHOLDER_MARGIN,
                    low: flat - PLACEHOLDER_MARGIN,
                    close: flat,
                    volume: 0.0,
                };
            }
        }
    }
}

/// The acquisition RPCs a commit starts (`WL:245-248`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rpc {
    /// `EnsureData`.
    EnsureData,
    /// `FetchTrades`.
    FetchTrades,
    /// `FetchTradeDensity`.
    FetchTradeDensity,
    /// `FetchBars`: the bars every chart rewrites from.
    FetchBars,
}

impl Rpc {
    /// Every RPC, in `WL:245-248`'s order.
    pub const ALL: [Self; 4] = [
        Self::EnsureData,
        Self::FetchTrades,
        Self::FetchTradeDensity,
        Self::FetchBars,
    ];

    /// The logged p50, or with `p95` the logged p95 (computed from the logs).
    pub const fn latency(self, p95: bool) -> Duration {
        let ms = match (self, p95) {
            (Self::EnsureData, false) => 39,
            (Self::EnsureData, true) => 127,
            (Self::FetchTrades, false) => 54,
            (Self::FetchTrades, true) => 247,
            (Self::FetchTradeDensity, false) => 107,
            (Self::FetchTradeDensity, true) => 493,
            (Self::FetchBars, false) => 31,
            (Self::FetchBars, true) => 91,
        };
        Duration::from_millis(ms)
    }
}

/// The T1 frame whose tick lands a result of `latency` committed in frame
/// `commit_frame`'s `drive_input`, which runs before that frame's tick and
/// so sees the time of tick `commit_frame - 1`.
pub fn landing_frame(commit_frame: u64, latency: Duration) -> u64 {
    let ticks = latency.as_nanos().div_ceil(FRAME_DT.as_nanos());
    commit_frame
        .saturating_sub(1)
        .saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX))
}

struct AcquisitionState {
    now: Duration,
    pending: Vec<(Duration, Rpc)>,
    commits: u64,
    awaiting: bool,
}

/// B4's acquisition: the RPCs a commit starts, and their landings.
///
/// A commit seeks and starts the four RPCs (odd-numbered commits at p50,
/// even-numbered ones at p95); play resumes at 1x when the last result
/// lands. A preview abandons results still in flight.
///
/// A commit, a preview and a poll each run whole under the acquisition's
/// lock, so a preview from the UI thread never falls between a poll on the
/// clock's thread taking its results and landing them: play never resumes
/// after a preview, and FetchBars never warms the tiles around a preview's
/// playhead. The lock order is acquisition → rig → group.
pub struct Acquisition {
    rig: Arc<ReplayRig>,
    decks: Vec<Arc<Deck>>,
    counters: Arc<WorkloadCounters>,
    state: Mutex<AcquisitionState>,
}

impl Acquisition {
    /// An idle acquisition over `rig` and the charts' `decks`.
    pub fn new(
        rig: Arc<ReplayRig>,
        decks: Vec<Arc<Deck>>,
        counters: Arc<WorkloadCounters>,
    ) -> Arc<Self> {
        Arc::new(Self {
            rig,
            decks,
            counters,
            state: Mutex::new(AcquisitionState {
                now: Duration::ZERO,
                pending: Vec::with_capacity(Rpc::ALL.len()),
                commits: 0,
                awaiting: false,
            }),
        })
    }

    /// Set the clock: virtual time in T1, the run's elapsed time in T3.
    pub fn set_now(&self, now: Duration) {
        self.state.lock().now = now;
    }

    /// Results not landed yet.
    pub fn in_flight(&self) -> usize {
        self.state.lock().pending.len()
    }

    /// Land every result due by now; how many landed.
    pub fn poll(&self) -> usize {
        let mut state = self.state.lock();
        let now = state.now;
        let mut landed = 0;
        state.pending.retain(|&(due, rpc)| {
            let lands = due <= now;
            if lands {
                self.land(rpc);
                landed += 1;
            }
            !lands
        });
        if state.awaiting && state.pending.is_empty() {
            state.awaiting = false;
            self.rig.set(Playback::Speed(1));
        }
        landed
    }

    fn land(&self, rpc: Rpc) {
        let cursor = self.rig.cursor_ns();
        if rpc == Rpc::FetchBars {
            let bar = Deck::bar_of(cursor);
            for deck in &self.decks {
                deck.warm_around(bar);
            }
            self.rig.group().seek_to(cursor);
        } else {
            self.rig.group().publish_data();
        }
        bump(&self.counters.landings, 1);
    }
}

impl SeekSink for Acquisition {
    fn preview(&self, cursor_ns: u64) {
        let mut state = self.state.lock();
        state.pending.clear();
        state.awaiting = false;
        self.rig.preview(cursor_ns);
    }

    fn commit(&self, cursor_ns: u64) {
        let mut state = self.state.lock();
        self.rig.jump_to(cursor_ns);
        let p95 = !state.commits.is_multiple_of(2);
        state.commits += 1;
        let now = state.now;
        state.pending.clear();
        state
            .pending
            .extend(Rpc::ALL.iter().map(|&rpc| (now + rpc.latency(p95), rpc)));
        state.awaiting = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dense::replay::ReplayGroup;
    use crate::workload::read;

    #[test]
    fn a_window_copies_warm_tiles_and_flattens_cold_ones() {
        let deck = Deck::new(0);
        let mut window = vec![deck.bar(0); 4_000];
        deck.window(5_999, &mut window);
        assert_eq!(window[0], deck.bar(2_000));
        assert_eq!(window[3_999], deck.bar(5_999));
        deck.window(13_999, &mut window);
        assert!(!deck.is_warm(10), "every tenth tile starts cold");
        let flat = window[0].close;
        assert_eq!(
            (window[0].open, window[0].high, window[0].low),
            (flat, flat + 0.4, flat - 0.4),
            "a cold tile is a flat placeholder with its high and low 0.4 away"
        );
        assert_eq!(window[1_000], deck.bar(11_000));
        deck.warm_around(10_500);
        deck.window(13_999, &mut window);
        assert_eq!(window[0], deck.bar(10_000));
        assert_eq!(deck.cold_tiles(), DECK_BARS / TILE_BARS / COLD_EVERY - 1);
    }

    #[test]
    fn a_cold_tile_holds_the_close_before_it_until_a_landing_two_tiles_away() {
        let deck = Deck::new(0);
        let mut window = vec![deck.bar(0); 4_000];
        deck.window(10_999, &mut window);
        let held = deck.bar(9_999).close;
        assert!(
            window[3_000..].iter().all(|bar| bar.open == held
                && bar.close == held
                && bar.high == held + 0.4
                && bar.low == held - 0.4
                && bar.volume == 0.0),
            "tile 10 holds tile 9's last close"
        );
        deck.warm_around(17_999);
        assert!(
            !deck.is_warm(20),
            "tile 17 warms two tiles above it, not three"
        );
        deck.warm_around(18_000);
        assert!(deck.is_warm(20), "tile 18 reaches tile 20");
        deck.warm_around(12_999);
        assert!(deck.is_warm(10), "tile 12 reaches tile 10");
        deck.warm_around(33_000);
        assert!(
            !deck.is_warm(30),
            "tile 33 warms two tiles below it, not three"
        );
        deck.warm_around(DECK_BARS - 1);
        assert_eq!(deck.cold_tiles(), DECK_BARS / TILE_BARS / COLD_EVERY - 2);
    }

    #[test]
    fn the_range_maps_onto_the_deck() {
        assert_eq!(Deck::bar_of(0), 0);
        assert_eq!(Deck::bar_of(RANGE_NS / 2), DECK_BARS / 2);
        assert_eq!(Deck::bar_of(RANGE_NS), DECK_BARS - 1);
        assert_eq!(Deck::bar_of(u64::MAX), DECK_BARS - 1);
    }

    #[test]
    fn results_land_on_the_frames_the_logged_latencies_give() {
        let p50 = Rpc::ALL.map(|rpc| landing_frame(60, rpc.latency(false)));
        assert_eq!(p50, [62, 63, 66, 61]);
        let p95 = Rpc::ALL.map(|rpc| landing_frame(180, rpc.latency(true)));
        assert_eq!(p95, [187, 194, 209, 185]);
        assert_eq!(landing_frame(60, Duration::MAX), u64::MAX, "saturates");
    }

    #[test]
    fn a_commit_lands_four_results_then_resumes_play() {
        let group = ReplayGroup::new();
        let rig = ReplayRig::new(Arc::clone(&group));
        let decks = vec![Deck::new(0)];
        let counters = Arc::new(WorkloadCounters::default());
        let acquisition = Acquisition::new(Arc::clone(&rig), decks.clone(), Arc::clone(&counters));
        acquisition.preview(RANGE_NS / 2);
        assert_eq!(rig.playback(), Playback::Paused);
        acquisition.set_now(Duration::from_secs(1));
        acquisition.commit(RANGE_NS / 2);
        assert_eq!(acquisition.in_flight(), 4);
        acquisition.set_now(Duration::from_millis(1_040));
        assert_eq!(
            acquisition.poll(),
            2,
            "FetchBars at 31 ms, EnsureData at 39 ms"
        );
        assert!(
            decks[0].is_warm(50),
            "FetchBars warmed the playhead's cold tile"
        );
        assert_eq!(rig.playback(), Playback::Paused);
        acquisition.set_now(Duration::from_millis(1_107));
        assert_eq!(acquisition.poll(), 2);
        assert_eq!(rig.playback(), Playback::Speed(1));
        assert_eq!(read(&counters.landings), 4);
        acquisition.set_now(Duration::from_secs(5));
        acquisition.commit(RANGE_NS / 4);
        acquisition.set_now(Duration::from_millis(5_400));
        assert_eq!(acquisition.poll(), 3, "the second commit takes p95");
        assert_eq!(acquisition.in_flight(), 1, "FetchTradeDensity, at 493 ms");
    }

    #[test]
    fn a_preview_abandons_the_results_in_flight() {
        let rig = ReplayRig::new(ReplayGroup::new());
        let acquisition = Acquisition::new(
            Arc::clone(&rig),
            Vec::new(),
            Arc::new(WorkloadCounters::default()),
        );
        acquisition.commit(RANGE_NS / 2);
        acquisition.preview(RANGE_NS / 3);
        acquisition.set_now(Duration::from_secs(1));
        assert_eq!(acquisition.poll(), 0);
        assert_eq!(rig.playback(), Playback::Paused, "no resume mid-drag");
    }
}
