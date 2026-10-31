//! B1's feed: per-trade prints through a 64-slot channel and 500-bar
//! snapshot replacements, at three swept loads (`workloads.md` §5 B1).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Duration;

use kui::DirtyRegistry;
use kui::interaction::ElementId;
use parking_lot::Mutex;

use super::{ChartData, Stamps, Targets};
use crate::chart::model::{Candle, ChartModelReplica, synthetic_candle};
use crate::feed::due;
use crate::weights::ReplicaWeights;
use crate::workload::{WorkloadCounters, bump};

/// Slots in each chart's print channel.
pub const PRINT_CHANNEL_SLOTS: usize = 64;
/// Bars in one snapshot replacement.
pub const SNAPSHOT_BARS: usize = 500;

/// One point of B1's feed sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Load {
    /// Prints per second per chart.
    pub prints_per_s: u32,
    /// Snapshot replacements per second per chart.
    pub snapshot_hz: u32,
}

impl Load {
    /// 20 prints/s and one snapshot a second.
    pub const LOW: Self = Self {
        prints_per_s: 20,
        snapshot_hz: 1,
    };
    /// 200 prints/s and 4 snapshots a second.
    pub const MID: Self = Self {
        prints_per_s: 200,
        snapshot_hz: 4,
    };
    /// 2,000 prints/s and 10 snapshots a second.
    pub const HIGH: Self = Self {
        prints_per_s: 2_000,
        snapshot_hz: 10,
    };
    /// The sweep, in order.
    pub const SWEEP: [Self; 3] = [Self::LOW, Self::MID, Self::HIGH];
    /// No publishes.
    const IDLE: Self = Self {
        prints_per_s: 0,
        snapshot_hz: 0,
    };
}

struct Phase {
    load: Load,
    prints: u64,
    snapshots: u64,
}

struct PendingSnapshot {
    seq: u64,
    applied: u64,
    bars: Vec<Candle>,
}

/// One chart's live model and its publishers.
pub struct DenseFeed {
    model: Mutex<ChartModelReplica>,
    sender: SyncSender<u64>,
    inbox: Mutex<Receiver<u64>>,
    pending: Mutex<PendingSnapshot>,
    phase: Mutex<Phase>,
    prints_issued: AtomicU64,
    snapshots_issued: AtomicU64,
    publication: AtomicU64,
    targets: Targets,
    stamps: Stamps,
    counters: Arc<WorkloadCounters>,
}

impl DenseFeed {
    /// A feed over a ChartModel-sized model, idle until `begin_phase`.
    pub fn new(weights: &ReplicaWeights, counters: Arc<WorkloadCounters>) -> Arc<Self> {
        let (sender, inbox) = sync_channel(PRINT_CHANNEL_SLOTS);
        Arc::new(Self {
            model: Mutex::new(ChartModelReplica::synthetic(weights)),
            sender,
            inbox: Mutex::new(inbox),
            pending: Mutex::new(PendingSnapshot {
                seq: 0,
                applied: 0,
                bars: Vec::with_capacity(SNAPSHOT_BARS),
            }),
            phase: Mutex::new(Phase {
                load: Load::IDLE,
                prints: 0,
                snapshots: 0,
            }),
            prints_issued: AtomicU64::new(0),
            snapshots_issued: AtomicU64::new(0),
            publication: AtomicU64::new(0),
            targets: Targets::default(),
            stamps: Stamps::default(),
            counters,
        })
    }

    /// Start a phase at `load`; `advance` counts from here.
    pub fn begin_phase(&self, load: Load) {
        *self.phase.lock() = Phase {
            load,
            prints: 0,
            snapshots: 0,
        };
    }

    /// Publish every print and snapshot due `phase_elapsed` into the phase.
    pub fn advance(&self, phase_elapsed: Duration) {
        let (load, prints_done, snapshots_done) = {
            let phase = self.phase.lock();
            (phase.load, phase.prints, phase.snapshots)
        };
        let prints_due = due(phase_elapsed, load.prints_per_s);
        for _ in prints_done..prints_due {
            self.publish_print();
        }
        let snapshots_due = due(phase_elapsed, load.snapshot_hz);
        for _ in snapshots_done..snapshots_due {
            self.publish_snapshot();
        }
        let mut phase = self.phase.lock();
        phase.prints = phase.prints.max(prints_due);
        phase.snapshots = phase.snapshots.max(snapshots_due);
    }

    /// One trade: a slot in the channel, or a drop while the UI has not drained it.
    pub fn publish_print(&self) {
        let seq = self.prints_issued.fetch_add(1, Ordering::AcqRel) + 1;
        match self.sender.try_send(seq) {
            Ok(()) => bump(&self.counters.prints_published, 1),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                bump(&self.counters.prints_dropped, 1);
            }
        }
        self.publish();
    }

    /// A 500-bar snapshot; a newer one replaces one not yet applied.
    pub fn publish_snapshot(&self) {
        let seq = self.snapshots_issued.fetch_add(1, Ordering::AcqRel) + 1;
        {
            let mut pending = self.pending.lock();
            pending.seq = seq;
            pending.bars.clear();
            pending
                .bars
                .extend((0..SNAPSHOT_BARS).map(|index| snapshot_candle(seq, index)));
        }
        bump(&self.counters.snapshots_published, 1);
        self.publish();
    }

    /// Prints issued, delivered or dropped.
    pub fn prints_issued(&self) -> u64 {
        self.prints_issued.load(Ordering::Acquire)
    }

    /// Snapshots issued.
    pub fn snapshots_issued(&self) -> u64 {
        self.snapshots_issued.load(Ordering::Acquire)
    }

    /// `kui_frame::timings::stamp_ns` of every publish.
    pub fn publish_stamps(&self) -> Vec<u64> {
        self.stamps.to_vec()
    }

    fn publish(&self) {
        self.stamps.push_now();
        self.targets.notify();
    }

    /// Apply the queued prints and the newest snapshot; how many updates applied.
    fn drain_into(&self, model: &mut ChartModelReplica) -> u64 {
        let mut applied = 0;
        {
            let inbox = self.inbox.lock();
            while let Ok(seq) = inbox.try_recv() {
                model.apply_tick(seq);
                applied += 1;
            }
        }
        let mut pending = self.pending.lock();
        if pending.seq > pending.applied {
            model.replace_tail(&pending.bars);
            pending.applied = pending.seq;
            applied += 1;
        }
        applied
    }
}

fn snapshot_candle(seq: u64, index: usize) -> Candle {
    let mut candle = synthetic_candle(index);
    let shift = (seq as f64).mul_add(0.3, index as f64 * 0.01).sin() * 0.2;
    candle.open += shift;
    candle.high += shift;
    candle.low += shift;
    candle.close += shift;
    candle
}

impl ChartData for DenseFeed {
    fn sample(&self) -> (ChartModelReplica, u64) {
        let mut model = self.model.lock();
        let applied = self.drain_into(&mut model);
        if applied > 0 {
            self.publication.fetch_add(1, Ordering::AcqRel);
            bump(&self.counters.publications, 1);
            bump(&self.counters.publications_coalesced, applied - 1);
        }
        (model.clone(), self.publication.load(Ordering::Acquire))
    }

    fn attach(&self, registry: Arc<DirtyRegistry>, id: ElementId) {
        self.targets.attach(registry, id);
    }

    fn detach(&self, id: ElementId) {
        self.targets.detach(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload::read;

    fn feed() -> (Arc<DenseFeed>, Arc<WorkloadCounters>) {
        let counters = Arc::new(WorkloadCounters::default());
        (
            DenseFeed::new(&ReplicaWeights::default(), Arc::clone(&counters)),
            counters,
        )
    }

    #[test]
    fn a_phase_publishes_its_prints_and_snapshots() {
        let (feed, counters) = feed();
        feed.begin_phase(Load::HIGH);
        feed.advance(Duration::from_secs(1));
        assert_eq!(feed.prints_issued(), 2_000);
        assert_eq!(read(&counters.prints_published), 64, "the channel holds 64");
        assert_eq!(read(&counters.prints_dropped), 1_936);
        assert_eq!(feed.snapshots_issued(), 10);
        assert_eq!(feed.publish_stamps().len(), 2_010);
    }

    #[test]
    fn a_drain_applies_every_queued_print_and_the_latest_snapshot() {
        let (feed, counters) = feed();
        feed.begin_phase(Load::LOW);
        feed.advance(Duration::from_secs(1));
        let (model, publication) = feed.sample();
        assert_eq!(model.tick_seq, 20);
        assert_eq!(publication, 1);
        assert_eq!(
            read(&counters.publications_coalesced),
            20,
            "20 prints and a snapshot in one sample"
        );
        let (_, again) = feed.sample();
        assert_eq!(again, 1, "nothing new: the same publication");
    }

    #[test]
    fn a_snapshot_replaces_the_newest_500_bars() {
        let (feed, _) = feed();
        let (before, _) = feed.sample();
        feed.publish_snapshot();
        let (after, _) = feed.sample();
        let len = before.candles.len();
        assert_eq!(after.candles.len(), len);
        let kept = len - SNAPSHOT_BARS - 1;
        assert_eq!(after.candles[kept], before.candles[kept]);
        assert_ne!(after.candles[len - 1].close, before.candles[len - 1].close);
        assert_eq!(
            after.candles[len - 1].time_s,
            before.candles[len - 1].time_s
        );
    }

    #[test]
    fn a_new_phase_restarts_its_counts() {
        let (feed, _) = feed();
        feed.begin_phase(Load::LOW);
        feed.advance(Duration::from_secs(1));
        feed.begin_phase(Load::MID);
        feed.advance(Duration::from_millis(500));
        assert_eq!(feed.prints_issued(), 20 + 100);
        assert_eq!(feed.snapshots_issued(), 1 + 2);
    }
}
