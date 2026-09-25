//! Synthetic market-data feed that drives the replica chart.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui::DirtyRegistry;
use kui::component::DirtyKind;
use kui::interaction::ElementId;
use parking_lot::Mutex;

use crate::chart::model::ChartModelReplica;
use crate::scene::LiveStimulus;
use crate::weights::ReplicaWeights;

/// Publish rates of a feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedConfig {
    /// Live trades per second (each updates the forming bar).
    pub tick_hz: u32,
    /// Mock bar closes per second (each rolls the sections).
    pub mock_hz: u32,
    /// Whether the chart keeps client-app's live-forming settle wake running.
    pub forming_wake: bool,
}

impl FeedConfig {
    /// RS-01: 50 ticks/s plus the 4 Hz mock, with the settle wake.
    pub const LIVE: Self = Self {
        tick_hz: 50,
        mock_hz: 4,
        forming_wake: true,
    };

    /// No automatic publishes: the driver publishes by hand (T2 frame classes).
    pub const STILL: Self = Self {
        tick_hz: 0,
        mock_hz: 0,
        forming_wake: false,
    };

    /// RS-03's sparse feed (HOST-15): `hz` ticks/s, no mock, no settle wake.
    pub const fn sparse(hz: u32) -> Self {
        Self {
            tick_hz: hz,
            mock_hz: 0,
            forming_wake: false,
        }
    }
}

type Target = (Arc<DirtyRegistry>, ElementId);

const MAX_STAMPS: usize = 1 << 20;

/// A shared chart model plus the publisher that marks mounted charts dirty.
pub struct ChartFeed {
    config: FeedConfig,
    model: Mutex<ChartModelReplica>,
    targets: Mutex<Vec<Target>>,
    ticks: AtomicU64,
    mocks: AtomicU64,
    stamps: Mutex<Vec<u64>>,
}

impl ChartFeed {
    /// A feed over a model sized by `weights`.
    pub fn new(weights: &ReplicaWeights, config: FeedConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            model: Mutex::new(ChartModelReplica::synthetic(weights)),
            targets: Mutex::new(Vec::new()),
            ticks: AtomicU64::new(0),
            mocks: AtomicU64::new(0),
            stamps: Mutex::new(Vec::new()),
        })
    }

    /// The publish rates.
    pub const fn config(&self) -> FeedConfig {
        self.config
    }

    /// Mark `id` for paint on every publish (called at mount).
    pub fn attach(&self, registry: Arc<DirtyRegistry>, id: ElementId) {
        let mut targets = self.targets.lock();
        targets.retain(|(_, existing)| *existing != id);
        targets.push((registry, id));
    }

    /// Stop marking `id` (called at unmount).
    pub fn detach(&self, id: ElementId) {
        self.targets.lock().retain(|(_, existing)| *existing != id);
    }

    /// A clone of the model: the per-paint MR-21 cost.
    pub fn snapshot(&self) -> ChartModelReplica {
        self.model.lock().clone()
    }

    /// Publish one live tick.
    pub fn publish_tick(&self) {
        let seq = self.ticks.fetch_add(1, Ordering::AcqRel) + 1;
        self.model.lock().apply_tick(seq);
        self.notify();
    }

    /// Publish one mock bar close.
    pub fn publish_mock(&self) {
        let seq = self.mocks.fetch_add(1, Ordering::AcqRel) + 1;
        self.model.lock().apply_mock_upsert(seq);
        self.notify();
    }

    /// Move the replay scroll; publishes only when it changes.
    pub fn set_scroll_px(&self, scroll_px: u32) {
        let changed = {
            let mut model = self.model.lock();
            let changed = model.scroll_px != scroll_px;
            model.scroll_px = scroll_px;
            changed
        };
        if changed {
            self.notify();
        }
    }

    /// Publish every tick and mock due by `elapsed`.
    pub fn advance_to(&self, elapsed: Duration) {
        let due_ticks = due(elapsed, self.config.tick_hz);
        while self.ticks.load(Ordering::Acquire) < due_ticks {
            self.publish_tick();
        }
        let due_mocks = due(elapsed, self.config.mock_hz);
        while self.mocks.load(Ordering::Acquire) < due_mocks {
            self.publish_mock();
        }
    }

    /// Ticks published.
    pub fn tick_count(&self) -> u64 {
        self.ticks.load(Ordering::Acquire)
    }

    /// Mocks published.
    pub fn mock_count(&self) -> u64 {
        self.mocks.load(Ordering::Acquire)
    }

    /// `kui_frame::timings::stamp_ns` of every publish.
    pub fn publish_stamps(&self) -> Vec<u64> {
        self.stamps.lock().clone()
    }

    fn notify(&self) {
        {
            let mut stamps = self.stamps.lock();
            if stamps.len() < MAX_STAMPS {
                stamps.push(kui_frame::timings::stamp_ns(Instant::now()));
            }
        }
        let targets = self.targets.lock().clone();
        for (registry, id) in &targets {
            registry.mark_dirty_with_kind(*id, DirtyKind::Paint);
        }
    }
}

/// Events due by `elapsed` at `hz`.
pub fn due(elapsed: Duration, hz: u32) -> u64 {
    u64::try_from(elapsed.as_nanos() * u128::from(hz) / 1_000_000_000).unwrap_or(u64::MAX)
}

impl LiveStimulus for ChartFeed {
    fn period(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn step(&self, elapsed: Duration) {
        self.advance_to(elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(config: FeedConfig) -> Arc<ChartFeed> {
        ChartFeed::new(&ReplicaWeights::default(), config)
    }

    #[test]
    fn the_live_feed_publishes_50_ticks_and_4_mocks_per_second() {
        let live = feed(FeedConfig::LIVE);
        live.advance_to(Duration::from_secs(1));
        assert_eq!(live.tick_count(), 50);
        assert_eq!(live.mock_count(), 4);
        assert_eq!(live.publish_stamps().len(), 54);
    }

    #[test]
    fn the_sparse_feed_has_no_mock_and_no_settle_wake() {
        let sparse = feed(FeedConfig::sparse(30));
        sparse.advance_to(Duration::from_secs(1));
        assert_eq!(sparse.tick_count(), 30);
        assert_eq!(sparse.mock_count(), 0);
        assert!(!sparse.config().forming_wake);
    }

    #[test]
    fn a_still_feed_publishes_only_by_hand() {
        let still = feed(FeedConfig::STILL);
        still.advance_to(Duration::from_secs(5));
        assert_eq!(still.tick_count(), 0);
        let before = still.snapshot().last_price;
        still.publish_tick();
        assert_eq!(still.tick_count(), 1);
        assert_ne!(still.snapshot().last_price, before);
    }

    #[test]
    fn the_scroll_publishes_only_on_change() {
        let still = feed(FeedConfig::STILL);
        still.set_scroll_px(3);
        still.set_scroll_px(3);
        assert_eq!(still.publish_stamps().len(), 1);
        assert_eq!(still.snapshot().scroll_px, 3);
    }
}
