//! B1's feed: per-trade prints through a 64-slot channel and 500-bar
//! snapshot replacements, at three swept loads (`workloads.md` §5 B1).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};

use kui::DirtyRegistry;
use kui::interaction::ElementId;
use parking_lot::Mutex;

use super::{ChartData, RESIDENT_BARS, Stamps, Targets};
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
    /// The last print issued before this snapshot: prints up to it apply
    /// before the snapshot, later ones after it.
    after_print: u64,
    bars: Vec<Candle>,
}

/// The one backfill request a feed holds, and the page that answered it.
#[derive(Default)]
struct Backfill {
    requested_at: Option<Instant>,
    page: Option<Vec<Candle>>,
}

/// One chart's live model and its publishers.
///
/// The lock order is model → pending → inbox, and model → backfill once
/// `pending` is released. Publishers take only `pending`, `backfill` or the
/// channel, so no publish waits on a paint's clone. `requested` and
/// `page_ready` mirror `backfill`'s two fields and change only under its
/// lock, so a sample or a check with nothing waiting reads them instead of
/// taking it.
pub struct DenseFeed {
    model: Mutex<ChartModelReplica>,
    sender: SyncSender<u64>,
    inbox: Mutex<Receiver<u64>>,
    pending: Mutex<PendingSnapshot>,
    phase: Mutex<Phase>,
    prints_issued: AtomicU64,
    snapshots_issued: AtomicU64,
    publication: AtomicU64,
    backfill: Mutex<Backfill>,
    requested: AtomicBool,
    page_ready: AtomicBool,
    resident: AtomicUsize,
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
                after_print: 0,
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
            backfill: Mutex::new(Backfill::default()),
            requested: AtomicBool::new(false),
            page_ready: AtomicBool::new(false),
            resident: AtomicUsize::new(RESIDENT_BARS),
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
            pending.after_print = self.prints_issued.load(Ordering::Acquire);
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

    /// A backfill request is waiting for its page.
    pub fn backfill_pending(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    /// When the waiting request was made.
    pub fn backfill_requested_at(&self) -> Option<Instant> {
        self.backfill.lock().requested_at
    }

    /// Answer the waiting request with a 500-bar page; false if none waits.
    /// The first page to apply widens the resident range by its bars, and
    /// each later one rewrites those bars in place.
    pub fn land_backfill(&self) -> bool {
        {
            let mut backfill = self.backfill.lock();
            if backfill.requested_at.take().is_none() {
                return false;
            }
            backfill.page = Some(
                (0..SNAPSHOT_BARS)
                    .map(|index| snapshot_candle(0, index))
                    .collect(),
            );
            self.requested.store(false, Ordering::Release);
            self.page_ready.store(true, Ordering::Release);
        }
        bump(&self.counters.landings, 1);
        self.publish();
        true
    }

    /// Hold this feed's backfill lock until the guard drops.
    #[cfg(test)]
    pub(crate) fn hold_backfill(&self) -> impl Sized + '_ {
        self.backfill.lock()
    }

    fn publish(&self) {
        self.stamps.push_now();
        self.targets.notify();
    }

    /// Apply the queued prints and the newest snapshot in publish order;
    /// how many updates applied.
    fn drain_into(&self, model: &mut ChartModelReplica) -> u64 {
        let mut applied = 0;
        let mut pending = self.pending.lock();
        let mut snapshot = pending.seq > pending.applied;
        {
            let inbox = self.inbox.lock();
            while let Ok(seq) = inbox.try_recv() {
                if snapshot && seq > pending.after_print {
                    Self::apply_snapshot(&mut pending, model);
                    snapshot = false;
                    applied += 1;
                }
                model.apply_tick(seq);
                applied += 1;
            }
        }
        if snapshot {
            Self::apply_snapshot(&mut pending, model);
            applied += 1;
        }
        drop(pending);
        if !self.page_ready.load(Ordering::Acquire) {
            return applied;
        }
        // Taken into a local so `backfill` is free again before the prepend.
        let page = {
            let mut backfill = self.backfill.lock();
            self.page_ready.store(false, Ordering::Release);
            backfill.page.take()
        };
        if let Some(page) = page {
            let resident = self.resident.load(Ordering::Acquire);
            let oldest = model.candles.len().saturating_sub(resident);
            if resident > RESIDENT_BARS {
                // A page already sits in front of the resident bars: a later
                // one takes its prices and keeps its times, so a looped pan
                // to the oldest bar lands a page every cycle while the model
                // keeps one page over its ChartModel weight.
                for (slot, bar) in model.candles[oldest..].iter_mut().zip(&page) {
                    *slot = Candle {
                        time_s: slot.time_s,
                        ..*bar
                    };
                }
            } else {
                model.prepend(oldest, &page);
                self.resident.fetch_add(page.len(), Ordering::AcqRel);
            }
            applied += 1;
        }
        applied
    }

    fn apply_snapshot(pending: &mut PendingSnapshot, model: &mut ChartModelReplica) {
        model.replace_tail(&pending.bars);
        pending.applied = pending.seq;
    }
}

/// Bar `index` of snapshot `seq`'s page: synthetic bar `index` shifted
/// whole by up to ±0.2, so its high and low keep their distance from its
/// close.
pub(super) fn snapshot_candle(seq: u64, index: usize) -> Candle {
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

    fn resident(&self) -> usize {
        self.resident.load(Ordering::Acquire)
    }

    fn request_backfill(&self) {
        let mut backfill = self.backfill.lock();
        if backfill.requested_at.is_none() && backfill.page.is_none() {
            backfill.requested_at = Some(Instant::now());
            self.requested.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart::model::BAR_SECONDS;
    use crate::dense::RESIDENT_BARS;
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
    fn prints_and_snapshots_apply_in_publish_order() {
        let (feed, counters) = feed();
        feed.publish_print();
        feed.publish_snapshot();
        feed.publish_print();
        feed.publish_snapshot();
        feed.publish_print();
        let (model, _) = feed.sample();
        let page = |seq| -> Vec<Candle> {
            (0..SNAPSHOT_BARS)
                .map(|index| snapshot_candle(seq, index))
                .collect()
        };
        let mut expected = ChartModelReplica::synthetic(&ReplicaWeights::default());
        expected.apply_tick(1);
        expected.apply_tick(2);
        expected.replace_tail(&page(2));
        expected.apply_tick(3);
        let len = model.candles.len();
        assert_eq!(
            (model.tick_seq, model.last_price),
            (expected.tick_seq, expected.last_price),
            "the last print applied after the snapshot it followed"
        );
        assert_eq!(
            model.candles[len - 1],
            expected.candles[len - 1],
            "the forming bar"
        );
        assert_eq!(
            model.candles[len - SNAPSHOT_BARS],
            expected.candles[len - SNAPSHOT_BARS],
            "the second snapshot replaced the first before either applied"
        );
        assert!(model == expected, "the model the publish order describes");
        assert_eq!(read(&counters.publications_coalesced), 3);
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

    #[test]
    fn a_backfill_lands_once_per_request_and_widens_the_resident_range() {
        let (feed, counters) = feed();
        assert!(!feed.land_backfill(), "nothing was requested");
        feed.request_backfill();
        feed.request_backfill();
        assert!(feed.backfill_pending());
        assert!(feed.backfill_requested_at().is_some());
        let (before, _) = feed.sample();
        assert!(feed.land_backfill());
        // A request while the landed page has not applied yet is the same
        // request.
        feed.request_backfill();
        assert!(!feed.land_backfill(), "one page per request");
        assert!(!feed.backfill_pending());
        let (after, publication) = feed.sample();
        assert_eq!(publication, 1);
        assert_eq!(after.candles.len(), before.candles.len() + SNAPSHOT_BARS);
        assert_eq!(feed.resident(), RESIDENT_BARS + SNAPSHOT_BARS);
        assert_eq!(read(&counters.landings), 1);
        let oldest = before.candles.len() - RESIDENT_BARS;
        assert_eq!(
            after.candles[oldest + SNAPSHOT_BARS],
            before.candles[oldest]
        );
        assert_eq!(
            after.candles[oldest + SNAPSHOT_BARS - 1].time_s,
            before.candles[oldest].time_s - BAR_SECONDS
        );
    }

    #[test]
    fn later_backfills_refresh_the_landed_page_without_growing_the_model() {
        let (feed, counters) = feed();
        let (before, _) = feed.sample();
        let mut first = None;
        for round in 1..=10 {
            feed.request_backfill();
            assert!(feed.land_backfill(), "round {round}'s request lands");
            let (model, publication) = feed.sample();
            assert_eq!(publication, round, "each landing applies as an update");
            first.get_or_insert(model);
        }
        let (after, _) = feed.sample();
        assert_eq!(after.candles.len(), before.candles.len() + SNAPSHOT_BARS);
        assert_eq!(feed.resident(), RESIDENT_BARS + SNAPSHOT_BARS);
        assert_eq!(read(&counters.landings), 10);
        assert!(
            Some(&after) == first.as_ref(),
            "a refresh keeps the landed page's bars and times"
        );
    }

    #[test]
    fn without_a_page_waiting_no_sample_or_check_takes_the_backfill_lock() {
        let (feed, _) = feed();
        let backfill = feed.backfill.lock();
        let (sender, answer) = std::sync::mpsc::channel();
        let reader = {
            let feed = Arc::clone(&feed);
            std::thread::spawn(move || {
                let pending = feed.backfill_pending();
                feed.sample();
                let _ = sender.send(pending);
            })
        };
        let answered = answer.recv_timeout(Duration::from_secs(5));
        drop(backfill);
        reader.join().expect("the reader");
        assert_eq!(
            answered,
            Ok(false),
            "the check and the sample ran while the backfill lock was held"
        );
    }

    #[test]
    fn once_the_landed_page_applies_no_sample_takes_the_backfill_lock() {
        let (feed, _) = feed();
        feed.request_backfill();
        assert!(feed.land_backfill());
        let (_, landed) = feed.sample();
        assert_eq!(landed, 1, "the sample applied the page");
        let backfill = feed.backfill.lock();
        let (sender, answer) = std::sync::mpsc::channel();
        let reader = {
            let feed = Arc::clone(&feed);
            std::thread::spawn(move || {
                let _ = sender.send(feed.sample().1);
            })
        };
        let answered = answer.recv_timeout(Duration::from_secs(5));
        drop(backfill);
        reader.join().expect("the reader");
        assert_eq!(
            answered,
            Ok(1),
            "the sample ran while the backfill lock was held"
        );
    }
}
