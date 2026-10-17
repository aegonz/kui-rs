//! The per-window registry of typed frame registrations (KUI v2, ADR-047
//! rule 2).
//!
//! `fire` runs every due registration once per produce attempt and reports
//! what fired, which is the slot's demand. It uses retained snapshot and
//! graveyard buffers and takes one body lock per due registration, allocating
//! nothing once the buffers have grown (PERF-41). Closures may register,
//! pause, resume or drop registrations, themselves included. Their captures
//! are owned by the registry, never by handles, and are destroyed without a
//! scheduler lock held (STATE-09).
//!
//! Cancellation requests host maintenance on its first clear-to-pending
//! edge (N = 1), through the window's coalesced `RECLAIM` wake. Idle and
//! occluded windows reclaim without rendering, starting the link, or adding
//! demand. A new cancellation pass scans the slab once to move every dead
//! entry into the graveyard; backlog-only passes need no scan. Each pass
//! destroys at most 256 captures outside every lock. Only
//! a remaining capture backlog or new cancellations request a continuation.
//! The 256-retained-capture bound is cooperative: it holds when producers
//! cancel at most 256 registrations between host passes. When a producer
//! outruns the host, retention is the unserviced cancellation backlog;
//! after that producer stops, continuation passes free it all. The K3
//! reclaim audit (round 0, reclaim lens minor 2) measured 624 to 776,036
//! retained captures under free-running producers and full drainage 10 to
//! 70 ms after they stopped. Empty oversized graveyard buffers use K1's
//! two checked two-second peak windows and 16x shrink hysteresis, with a
//! 256-entry floor; idle checks add no timer or periodic wake.
//!
//! The full frame defers these edges through callbacks, rebuild and unmount,
//! then performs one snapshot sweep. Thus even a frame's 4,096-registration
//! churn (the K1 stress batch) sends no maintenance wake; the idle threshold
//! need not be inflated to cover a frame's unmounts. A destructor may register
//! again, but newly created captures wait for another host pass rather than
//! recursively extending this one. A registration made in this registry's
//! non-frame host region sets CREATED. Finishing a non-frame maintenance pass
//! consumes CREATED and BUSY together, counting one generation only if CREATED
//! was set, even when the current snapshot needs more batches. A full frame
//! never observes CREATED set. Non-creating
//! passes preserve the count, never park, and wake for any pending work;
//! finite pre-existing ownership graphs therefore drain at any depth.
//! A creating pass reaching 16 generations parks only if work remains,
//! warning once per registry. A frame, external wake or cancellation resets
//! the count and suspension, preserving creation already observed in the
//! current pass; its finish then counts that pass as generation one.
//! The cap is a heuristic against single-threaded self-replication. A finite
//! chain whose destructors each create a paused or far-deadline registration
//! counts as creating and parks like a replicating chain after 16 creating
//! passes with work pending, until activity, a frame or teardown. A destructor
//! that registers from a thread it spawns, or through another window's binding,
//! is not counted: that is outside activity, which resets the count.
//! Binding drop and teardown also release captures. Firing order is
//! unspecified, deterministic for a given sequence of register/drop calls.

use std::mem;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use kui_frame::{ActivityPolicy, Admission};
use parking_lot::Mutex;

use crate::app::wake::{WakeReason, WakeSlot};
use crate::frame::{Activity, ActivityState, ControlFlow, FrameDemand, FrameInfo, Lane};
#[cfg(test)]
use crate::frame::{FrameKind, SlotIndex};
use crate::interaction::ElementId;

use super::registration::{Entry, FrameCallback, RegistrationControl};

#[cfg(test)]
mod k3f2_generation_tests;
#[cfg(test)]
mod k3f2_tests;

/// What fired in one slot: the frame's demand (ADR-047 rule 2).
///
/// `lanes` is the union of the fired registrations' lanes and the lane
/// requests drained this slot. The target lists name the nodes those
/// registrations and `request_layout` target, plus the targets of Ambient
/// registrations entering an activity pause, which repaint once to draw their
/// rest state. `SchedulerBinding::fire` marks the targets on the window's
/// `DirtyRegistry` before returning, and the window task takes `lanes` as the
/// frame's demand. Hand the value back with `SchedulerBinding::recycle` so the
/// next slot reuses its buffers.
#[derive(Debug, Clone)]
pub struct FiredDemand {
    /// Lanes that fired or were requested this slot.
    pub lanes: FrameDemand,
    /// Nodes to re-lay: attributed relayouts, never the whole tree.
    pub layout_targets: Vec<ElementId>,
    /// Nodes to repaint from their retained primitives.
    pub paint_targets: Vec<ElementId>,
    /// Nodes to rebuild.
    pub rebuild_targets: Vec<ElementId>,
}

impl Default for FiredDemand {
    fn default() -> Self {
        Self {
            lanes: FrameDemand::EMPTY,
            layout_targets: Vec::new(),
            paint_targets: Vec::new(),
            rebuild_targets: Vec::new(),
        }
    }
}

impl FiredDemand {
    /// Nothing fired and nothing was requested: a clean slot.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    /// Empty the demand, keeping the buffers' capacity.
    pub(crate) fn clear(&mut self) {
        self.lanes = FrameDemand::EMPTY;
        self.layout_targets.clear();
        self.paint_targets.clear();
        self.rebuild_targets.clear();
    }

    fn push_target(&mut self, lane: Lane, id: ElementId) {
        match lane {
            Lane::Paint => self.paint_targets.push(id),
            Lane::Layout => self.layout_targets.push(id),
            Lane::Rebuild => self.rebuild_targets.push(id),
        }
    }
}

/// A window's registrations by what they do next. Each registration counts
/// once, in `finite`, `endless`, `ambient`, `waiting` or `paused`; `layout`
/// also counts the firing ones on `Lane::Layout`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegistrationStats {
    /// Essential registrations that fire next slot and settle on their own:
    /// the work a test harness waits for.
    pub finite: usize,
    /// Registrations marked `endless` that fire next slot.
    pub endless: usize,
    /// Ambient registrations, not marked endless, that fire next slot.
    pub ambient: usize,
    /// Active registrations parked on a future deadline.
    pub waiting: usize,
    /// Registrations paused by `pause`, by their own `Break`, or by the
    /// activity policy.
    pub paused: usize,
    /// Firing registrations on `Lane::Layout`.
    pub layout: usize,
}

impl RegistrationStats {
    /// Registrations that fire on the next slot.
    #[inline]
    pub const fn firing(&self) -> usize {
        self.finite + self.endless + self.ambient
    }
}

/// A [`FrameInfo`] for the slot that begins at `begin` on a `period` grid, in
/// a frame that starts at `begin` and is presented one period later. Tests
/// build frames with it (`FrameInfo { now, ..frame_info_at(..) }` for one
/// that starts mid-slot); the window task's frames come from its
/// `kui_frame::FrameScheduler`.
#[cfg(test)]
pub(crate) fn frame_info_at(
    slot: u64,
    begin: Instant,
    period: Duration,
    kind: FrameKind,
) -> FrameInfo {
    FrameInfo {
        slot: SlotIndex(slot),
        begin,
        now: begin,
        target: begin + period,
        deadline: begin + period,
        period,
        native_period: period,
        kind,
    }
}

/// Maximum closures destroyed by one non-rendering maintenance pass. It
/// covers five 50-controller frame-benchmark populations in one idle pass.
/// Full frames sweep their complete snapshot independently of this budget.
pub(crate) const RECLAIM_BATCH: usize = 256;
const RECLAIM_DIRTY: u32 = 1;
const RECLAIM_BUSY: u32 = 2;
const RECLAIM_CLOSED: u32 = 4;
const RECLAIM_MORE: u32 = 8;
const RECLAIM_NEXT: u32 = 32;
const RECLAIM_CREATED: u32 = 64;
const RECLAIM_WARNED: u32 = 128;
const RECLAIM_PENDING: u32 = RECLAIM_DIRTY | RECLAIM_MORE | RECLAIM_NEXT;
const RECLAIM_SUSPENDED: u32 = 16;
const RECLAIM_GENERATION: u32 = 1 << 8;
const RECLAIM_GENERATIONS: u32 = 0xff << 8;
const RECLAIM_GENERATION_LIMIT: u32 = 16;

#[derive(Clone, Copy)]
struct HostRegion {
    signal: *const ReclaimSignal,
    full_frame: bool,
}

thread_local! {
    // Identity only: this pointer is never dereferenced. Each owner guard
    // restores the preceding region, including when a user destructor panics.
    static HOST_REGION: std::cell::Cell<HostRegion> = const { std::cell::Cell::new(HostRegion {
        signal: std::ptr::null(), full_frame: false,
    }) };
}

/// Handles share only this wake/control state, never registry ownership.
/// Combining pending and host ownership in one atomic closes the handoff
/// race: a cancellation either precedes release and is seen by the host,
/// or follows release and signals the clear-to-pending edge itself.
pub(crate) struct ReclaimSignal {
    state: AtomicU32,
    wake: Arc<WakeSlot>,
    #[cfg(test)]
    resume_writes: AtomicUsize,
}

impl ReclaimSignal {
    pub(crate) fn new(wake: Arc<WakeSlot>) -> Self {
        Self {
            state: AtomicU32::new(0),
            wake,
            #[cfg(test)]
            resume_writes: AtomicUsize::new(0),
        }
    }

    pub(crate) fn request(&self) {
        let from_host = self.is_host_thread();
        let previous = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                let next = state | RECLAIM_DIRTY;
                Some(if !from_host {
                    next & !(RECLAIM_SUSPENDED | RECLAIM_GENERATIONS)
                } else {
                    next
                })
            })
            .unwrap();
        let edge = previous & (RECLAIM_PENDING | RECLAIM_BUSY | RECLAIM_CLOSED) == 0;
        let restart =
            previous & (RECLAIM_BUSY | RECLAIM_CLOSED | RECLAIM_SUSPENDED) == RECLAIM_SUSPENDED;
        if edge || restart {
            self.wake.signal(WakeReason::RECLAIM);
        }
    }

    fn pending(&self) -> bool {
        self.state.load(Ordering::Acquire) & RECLAIM_PENDING != 0
    }

    fn is_host_thread(&self) -> bool {
        HOST_REGION.with(|region| std::ptr::eq(region.get().signal, self))
    }

    fn resume(&self) {
        if self.is_host_thread() {
            return;
        }
        // A stale clear read is harmless: the next external request or resume resets the count.
        if self.state.load(Ordering::Acquire) & (RECLAIM_SUSPENDED | RECLAIM_GENERATIONS) == 0 {
            return;
        }
        #[cfg(test)]
        self.resume_writes.fetch_add(1, Ordering::Relaxed);
        if let Ok(previous) =
            self.state
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                    Some(state & !(RECLAIM_SUSPENDED | RECLAIM_GENERATIONS))
                })
            && previous & (RECLAIM_SUSPENDED | RECLAIM_CLOSED | RECLAIM_BUSY) == RECLAIM_SUSPENDED
            && previous & RECLAIM_PENDING != 0
        {
            self.wake.signal(WakeReason::RECLAIM);
        }
    }

    fn finish(&self, full_frame: bool) {
        let previous = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                let mut next = state & !(RECLAIM_BUSY | RECLAIM_CREATED);
                // Count creating passes, not cancellations of pre-existing
                // registrations or the batches needed to drain a snapshot.
                if !full_frame && state & RECLAIM_CREATED != 0 {
                    let generations = (state & RECLAIM_GENERATIONS) / RECLAIM_GENERATION + 1;
                    next = (next & !RECLAIM_GENERATIONS)
                        | (generations.min(RECLAIM_GENERATION_LIMIT) * RECLAIM_GENERATION);
                    if generations >= RECLAIM_GENERATION_LIMIT && state & RECLAIM_PENDING != 0 {
                        next |= RECLAIM_SUSPENDED;
                    }
                }
                Some(next)
            })
            .unwrap();
        let capped = !full_frame
            && previous & RECLAIM_CREATED != 0
            && previous & RECLAIM_PENDING != 0
            && (previous & RECLAIM_GENERATIONS) / RECLAIM_GENERATION + 1
                >= RECLAIM_GENERATION_LIMIT;
        if capped {
            if self.claim_warning() {
                tracing::warn!("frame registry parked after 16 creating passes; awaiting activity");
            }
        } else if previous & RECLAIM_PENDING != 0
            && previous & (RECLAIM_CLOSED | RECLAIM_SUSPENDED) == 0
        {
            self.wake.signal(WakeReason::RECLAIM);
        }
    }

    fn claim_warning(&self) -> bool {
        self.state.fetch_or(RECLAIM_WARNED, Ordering::Relaxed) & RECLAIM_WARNED == 0
    }
}

/// One host-owned region, nestable by `fire` inside a full window frame.
/// Cancellation never wakes a region that will reclaim before it returns.
pub(crate) struct ReclaimGuard<'a> {
    registry: &'a FrameRegistry,
    owner: bool,
    full_frame: bool,
    previous_region: Option<HostRegion>,
    // The thread-local owner region must end on the thread where it began.
    _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for ReclaimGuard<'_> {
    fn drop(&mut self) {
        if self.owner {
            struct Finish<'a> {
                signal: &'a ReclaimSignal,
                full_frame: bool,
                previous_region: HostRegion,
            }
            impl Drop for Finish<'_> {
                fn drop(&mut self) {
                    HOST_REGION.with(|region| region.set(self.previous_region));
                    self.signal.finish(self.full_frame);
                }
            }
            let _finish = Finish {
                signal: &self.registry.reclaim_signal,
                full_frame: self.full_frame,
                previous_region: self.previous_region.expect("owner has a host region"),
            };
            if self.full_frame {
                if self.registry.reclaim_signal.pending() {
                    self.registry.sweep();
                }
            } else {
                self.registry.reclaim_batch();
            }
        }
    }
}

const LANES: [Lane; 3] = [Lane::Paint, Lane::Layout, Lane::Rebuild];

const fn lane_bit(lane: Lane) -> u8 {
    match lane {
        Lane::Paint => 1,
        Lane::Layout => 2,
        Lane::Rebuild => 4,
    }
}

/// The lanes whose request bits are set in `bits`.
fn lanes_of(bits: u8) -> FrameDemand {
    let mut lanes = FrameDemand::EMPTY;
    for lane in LANES {
        if bits & lane_bit(lane) != 0 {
            lanes.insert(lane);
        }
    }
    lanes
}

/// A dense slab whose insertion cursor moves at most four dead entries to
/// the graveyard per registration; host maintenance scans the whole slab.
#[derive(Default)]
struct CellSlab {
    entries: Vec<Arc<Entry>>,
    reclaim_cursor: usize,
    closed: bool,
}

/// Two retained buffers separate new cancellations from the snapshot being
/// destroyed. An idle pass drains `ready` in bounded batches; newly dead
/// captures accumulate in `pending` for the following generation. Full
/// frames detach both buffers, leaving warmed capacity for registration.
struct Graveyard {
    pending: Vec<Arc<Entry>>,
    ready: Vec<Arc<Entry>>,
    current_peak: usize,
    previous_peak: usize,
    window_start: Instant,
}

impl Graveyard {
    fn new(now: Instant) -> Self {
        Self {
            pending: Vec::new(),
            ready: Vec::new(),
            current_peak: 0,
            previous_peak: 0,
            window_start: now,
        }
    }

    fn record(&mut self, size: usize) {
        self.current_peak = self.current_peak.max(size);
    }

    fn shrink_idle_capacity(&mut self, now: Instant) {
        // Match K1 retained tables: two checked two-second windows and
        // 16x hysteresis retain a steady workload without shrink/regrow.
        if now.saturating_duration_since(self.window_start) >= std::time::Duration::from_secs(2) {
            self.previous_peak = self.current_peak;
            self.current_peak = 0;
            self.window_start = now;
        }
        let retained = self.current_peak.max(self.previous_peak).max(RECLAIM_BATCH);
        for buffer in [&mut self.pending, &mut self.ready] {
            if buffer.is_empty() && buffer.capacity() > retained.saturating_mul(16) {
                buffer.shrink_to(retained);
            }
        }
    }
}

/// The registration slab plus the per-slot lane requests.
pub(crate) struct FrameRegistry {
    epoch: Instant,
    reclaim_signal: Arc<ReclaimSignal>,
    policy: ActivityPolicy,
    cells: Mutex<CellSlab>,
    /// Reused snapshot buffer for `fire`.
    scratch: Mutex<Vec<Arc<Entry>>>,
    /// Reused buffer that carries dropped cells out of the slab lock.
    graveyard: Mutex<Graveyard>,
    requested: AtomicU8,
    requested_layout: Mutex<Vec<ElementId>>,
    #[cfg(test)]
    body_locks: AtomicUsize,
    #[cfg(test)]
    reclaim_visits: AtomicUsize,
    #[cfg(test)]
    sweep_detached: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    reclaim_scanned: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    sweep_locking: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FrameRegistry {
    pub(crate) fn new(epoch: Instant, wake: Arc<WakeSlot>) -> Self {
        Self {
            epoch,
            reclaim_signal: Arc::new(ReclaimSignal::new(wake)),
            policy: ActivityPolicy::o1(),
            cells: Mutex::new(CellSlab::default()),
            scratch: Mutex::new(Vec::new()),
            graveyard: Mutex::new(Graveyard::new(epoch)),
            requested: AtomicU8::new(0),
            requested_layout: Mutex::new(Vec::new()),
            #[cfg(test)]
            body_locks: AtomicUsize::new(0),
            #[cfg(test)]
            reclaim_visits: AtomicUsize::new(0),
            #[cfg(test)]
            sweep_detached: Mutex::new(None),
            #[cfg(test)]
            reclaim_scanned: Mutex::new(None),
            #[cfg(test)]
            sweep_locking: Mutex::new(None),
        }
    }

    pub(crate) fn register(
        &self,
        lane: Lane,
        activity: Activity,
        target: Option<ElementId>,
        callback: FrameCallback,
    ) -> Arc<RegistrationControl> {
        HOST_REGION.with(|region| {
            let region = region.get();
            if !region.full_frame && std::ptr::eq(region.signal, Arc::as_ptr(&self.reclaim_signal))
            {
                self.reclaim_signal
                    .state
                    .fetch_or(RECLAIM_CREATED, Ordering::AcqRel);
            }
        });
        let control = Arc::new(RegistrationControl::new(
            lane,
            activity,
            target,
            self.epoch,
            Arc::clone(&self.reclaim_signal),
        ));
        let entry = Arc::new(Entry::new(Arc::clone(&control), callback));
        let mut cells = self.cells.lock();
        if cells.closed {
            control.mark_dropped();
            self.graveyard.lock().pending.push(entry);
            return control;
        }
        // Inspect a fixed number per insertion, so churn cannot leave an
        // ever-growing dead slab even when no frames run. User closures move
        // to the graveyard; register's caller may hold arbitrary locks.
        for _ in 0..4 {
            if cells.entries.is_empty() {
                break;
            }
            cells.reclaim_cursor %= cells.entries.len();
            let index = cells.reclaim_cursor;
            if cells.entries[index].control.is_dropped() {
                self.graveyard
                    .lock()
                    .pending
                    .push(cells.entries.swap_remove(index));
            } else {
                cells.reclaim_cursor += 1;
            }
        }
        cells.entries.push(entry);
        control
    }

    /// Window-task teardown, serialized with `fire`. Detach every closure
    /// under the slab lock, then destroy them with no scheduler lock held.
    /// This breaks a callback's strong reference back to its own binding.
    pub(crate) fn clear(&self) {
        self.reclaim_signal
            .state
            .fetch_or(RECLAIM_CLOSED, Ordering::AcqRel);
        self.cells.lock().closed = true;
        // A user destructor can re-register indefinitely. Bound teardown
        // work; any residual captures stay deferred until registry drop.
        for _ in 0..16 {
            let entries = {
                let mut cells = self.cells.lock();
                cells.reclaim_cursor = 0;
                mem::take(&mut cells.entries)
            };
            let (graveyard, ready) = {
                let mut buffers = self.graveyard.lock();
                (
                    mem::take(&mut buffers.pending),
                    mem::take(&mut buffers.ready),
                )
            };
            if entries.is_empty() && graveyard.is_empty() && ready.is_empty() {
                return;
            }
            for entry in entries.iter().chain(&graveyard).chain(&ready) {
                entry.control.mark_dropped();
            }
            drop(entries);
            drop(graveyard);
            drop(ready);
            // User Drop may register another closure (including one owning
            // this binding). Drain that work too, with no caller lock held.
        }
        if !self.graveyard.lock().pending.is_empty() {
            tracing::warn!("frame registry teardown reached 16 destructor drain passes");
        }
    }

    /// Host maintenance, serialized with `fire` and teardown. It is neither
    /// a firing nor demand. New cancellations need one slab scan; each pass
    /// destroys at most 256 captures.
    pub(crate) fn reclaim(&self) {
        let state = self.reclaim_signal.state.load(Ordering::Acquire);
        if state & RECLAIM_PENDING != 0 && state & RECLAIM_SUSPENDED == 0 {
            drop(self.begin_reclaim(false));
        }
    }

    /// Resume a capped destructor chain on external activity. A destructor
    /// registering or requesting on the host thread cannot reset its own
    /// limit. Other threads restart it even when a pass is in progress.
    pub(crate) fn resume_reclaim(&self) {
        self.reclaim_signal.resume();
    }

    /// The current full frame will observe newly added registrations before
    /// parking; its same-thread insertions need no separate STATE wake.
    pub(crate) fn frame_covers_registration(&self) -> bool {
        HOST_REGION.with(|region| {
            let region = region.get();
            region.full_frame && std::ptr::eq(region.signal, Arc::as_ptr(&self.reclaim_signal))
        })
    }

    /// Idle checks borrow the host clock; this never schedules a timer.
    pub(crate) fn shrink_idle_capacity(&self, now: Instant) {
        self.graveyard.lock().shrink_idle_capacity(now);
    }

    /// Suppress cancellation wakes until the whole host frame (callbacks,
    /// rebuilds and unmounts) has returned. `fire` nests this for direct users.
    pub(crate) fn defer_reclaim(&self) -> ReclaimGuard<'_> {
        self.resume_reclaim();
        self.begin_reclaim(true)
    }

    fn begin_reclaim(&self, full_frame: bool) -> ReclaimGuard<'_> {
        let previous = self
            .reclaim_signal
            .state
            .fetch_or(RECLAIM_BUSY, Ordering::AcqRel);
        let owner = previous & RECLAIM_BUSY == 0;
        let previous_region = owner.then(|| {
            HOST_REGION.with(|region| {
                region.replace(HostRegion {
                    signal: Arc::as_ptr(&self.reclaim_signal),
                    full_frame,
                })
            })
        });
        ReclaimGuard {
            registry: self,
            owner,
            full_frame,
            previous_region,
            _not_send: std::marker::PhantomData,
        }
    }

    fn reclaim_batch(&self) {
        if !self.reclaim_signal.pending() {
            return;
        }
        // Clear before detaching, so cancellations during this pass retain
        // an edge for its successor. No destructor runs until both locks
        // have gone; destructor-created entries wait for another host pass.
        let pending = self
            .reclaim_signal
            .state
            .fetch_and(!RECLAIM_PENDING, Ordering::AcqRel);
        let mut detached: [Option<Arc<Entry>>; RECLAIM_BATCH] = std::array::from_fn(|_| None);
        let mut count = 0;
        let continuation;
        {
            let mut cells = self.cells.lock();
            let mut graveyard = self.graveyard.lock();
            if pending & RECLAIM_DIRTY != 0 {
                // Every dead cell leaves the slab in one scan. Cloning the
                // Arc before retain removes it ensures no user Drop runs
                // under either lock. Only capture destruction is bounded.
                cells.entries.retain(|entry| {
                    #[cfg(test)]
                    self.reclaim_visits.fetch_add(1, Ordering::Relaxed);
                    if entry.control.is_dropped() {
                        graveyard.pending.push(Arc::clone(entry));
                        false
                    } else {
                        true
                    }
                });
            }
            #[cfg(test)]
            {
                let hook = self.reclaim_scanned.lock().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            if pending & RECLAIM_MORE == 0 {
                debug_assert!(graveyard.ready.is_empty());
                let Graveyard { pending, ready, .. } = &mut *graveyard;
                mem::swap(pending, ready);
            }
            let size = graveyard.pending.len() + graveyard.ready.len();
            graveyard.record(size);
            while count < RECLAIM_BATCH {
                let Some(entry) = graveyard.ready.pop() else {
                    break;
                };
                detached[count] = Some(entry);
                count += 1;
            }
            continuation = if graveyard.ready.is_empty() {
                0
            } else {
                RECLAIM_MORE
            } | if graveyard.pending.is_empty() {
                0
            } else {
                RECLAIM_NEXT
            };
        }
        if continuation != 0 {
            self.reclaim_signal
                .state
                .fetch_or(continuation, Ordering::AcqRel);
        }
        drop(detached);
    }

    /// A lane request: content demand, which waits for L(k) of the next free
    /// slot. Returns whether it moved the lane from clear to pending: between
    /// two `fire`s, that request is the only one that must wake the host
    /// (L1).
    ///
    /// The edge is race-free because this `fetch_or` and `fire`'s drain are
    /// read-modify-writes of the one `requested` atomic, ordered one after
    /// the other: a request that finds its bit set comes before the next
    /// drain, which takes it, and a request after that drain finds the bit
    /// clear and reports the edge. No lock is involved; the targets lock
    /// only pairs a layout target with its bit.
    pub(crate) fn request(&self, lane: Lane) -> bool {
        let bit = lane_bit(lane);
        (self.requested.fetch_or(bit, Ordering::AcqRel) & bit) == 0
    }

    /// A targeted relayout request: Layout demand plus `id` as a layout target.
    /// Returns the Layout bit's clear-to-pending edge; the target is recorded
    /// either way.
    ///
    /// The target and the Layout bit are set under the targets lock, which
    /// `fire` holds while it drains both, so a slot never gets one without
    /// the other.
    pub(crate) fn request_layout(&self, id: ElementId) -> bool {
        let mut targets = self.requested_layout.lock();
        let edge = self.request(Lane::Layout);
        targets.push(id);
        edge
    }

    pub(crate) fn has_requests(&self) -> bool {
        self.requested.load(Ordering::Acquire) != 0
    }

    /// The lanes requested and not yet drained by a `fire`: one atomic load.
    pub(crate) fn requested_lanes(&self) -> FrameDemand {
        lanes_of(self.requested.load(Ordering::Acquire))
    }

    /// Fire every registration due by `info.now` under `activity`, and add
    /// what fired, plus the drained requests, to `out`. Returns how many
    /// registrations were active.
    pub(crate) fn fire(
        &self,
        info: &FrameInfo,
        activity: &ActivityState,
        out: &mut FiredDemand,
    ) -> usize {
        let _reclaim = self.defer_reclaim();
        // Drain the bits and the layout targets under the targets lock, so a
        // concurrent `request_layout` lands wholly in this slot or the next.
        let requested = {
            let mut targets = self.requested_layout.lock();
            let requested = self.requested.swap(0, Ordering::AcqRel);
            out.layout_targets.append(&mut targets);
            requested
        };
        out.lanes = out.lanes.union(lanes_of(requested));

        let interval = if activity.low_power {
            self.policy.low_power_ambient_interval
        } else {
            self.policy.ambient_interval
        };
        // Keep O1's quantisation slack (including rounded 120 Hz periods),
        // but admit by slot index, immune to link re-anchors. All Ambient
        // cells share this stride for the current fire.
        let cap = nanos(interval.saturating_sub(self.policy.admission_slack));
        let ambient_cap_slots = cap.div_ceil(nanos(info.period).max(1)).max(1);

        let mut scratch = mem::take(&mut *self.scratch.lock());
        scratch.extend(self.cells.lock().entries.iter().cloned());
        let mut active = 0;
        for entry in &scratch {
            active += usize::from(self.fire_cell(entry, info, activity, ambient_cap_slots, out));
        }
        scratch.clear();
        *self.scratch.lock() = scratch;
        active
    }

    fn fire_cell(
        &self,
        entry: &Entry,
        info: &FrameInfo,
        activity: &ActivityState,
        ambient_cap_slots: u64,
        out: &mut FiredDemand,
    ) -> bool {
        let cell = &entry.control;
        // One Acquire loads both state and generation. Adopt owner commands
        // before testing the deadline; parked cells need no body lock.
        let Some((generation, due)) = cell.begin_call(info.now) else {
            return false;
        };
        // Policy transitions must also reach parked Ambient registrations:
        // their targets repaint once to show the resting state.
        if self.policy.admit(cell.activity, activity, None, info.begin) == Admission::Paused {
            if !cell.is_policy_paused() {
                cell.set_policy_paused(true);
                if matches!(cell.activity, Activity::Ambient)
                    && let Some(id) = cell.target
                {
                    out.lanes.insert(cell.lane);
                    out.push_target(cell.lane, id);
                }
            }
            return true;
        }
        cell.set_policy_paused(false);
        if !due {
            return true;
        }
        let mut body = entry.body.lock();
        #[cfg(test)]
        self.body_locks.fetch_add(1, Ordering::Relaxed);
        let cap_slots = if matches!(cell.activity, Activity::Ambient) {
            ambient_cap_slots
        } else {
            0
        };
        if cap_slots != 0
            && let Some(last) = body.last_fire_slot
        {
            let elapsed = info.slot.0.saturating_sub(last.0);
            if elapsed < cap_slots {
                cell.finish_call(
                    ControlFlow::WaitUntil(slot_begin_after(info, cap_slots - elapsed)),
                    generation,
                );
                return true;
            }
        }
        let flow = (body.callback)(info);
        body.last_fire_slot = Some(info.slot);
        drop(body);
        // The same cap computed above supplies the next wake hint: no
        // second policy admission, and no mid-slot cap-only wake.
        let flow = if cap_slots != 0 {
            let admitted = slot_begin_after(info, cap_slots);
            match flow {
                ControlFlow::Continue => ControlFlow::WaitUntil(admitted),
                ControlFlow::WaitUntil(deadline) => ControlFlow::WaitUntil(deadline.max(admitted)),
                ControlFlow::Break => ControlFlow::Break,
            }
        } else {
            flow
        };
        cell.finish_call(flow, generation);
        crate::metrics::metrics().inc_animator_tick();
        out.lanes.insert(cell.lane);
        if let Some(id) = cell.target {
            out.push_target(cell.lane, id);
        }
        true
    }

    /// Free dropped registrations. Their closures drop here, after every
    /// scheduler lock is released (STATE-09).
    fn sweep(&self) {
        self.reclaim_signal
            .state
            .fetch_and(!RECLAIM_PENDING, Ordering::AcqRel);
        let mut graveyard = {
            // Pair slab removal with graveyard detachment. Otherwise a
            // concurrent insertion could move an already-cancelled entry
            // behind the detached buffer without creating a new dirty edge.
            #[cfg(test)]
            {
                let hook = self.sweep_locking.lock().take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            let mut cells = self.cells.lock();
            let mut buffers = self.graveyard.lock();
            let Graveyard { pending, ready, .. } = &mut *buffers;
            // Leave a warmed empty buffer for concurrent register calls.
            mem::swap(pending, ready);
            let mut detached = mem::take(ready);
            // A maintenance snapshot may still be partly drained. Move its
            // remainder too; no capture is destroyed under these locks.
            detached.append(pending);
            cells.entries.retain(|entry| {
                if entry.control.is_dropped() {
                    detached.push(Arc::clone(entry));
                    false
                } else {
                    true
                }
            });
            buffers.record(detached.len());
            detached
        };
        #[cfg(test)]
        {
            let hook = self.sweep_detached.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        graveyard.clear();
        self.graveyard.lock().ready = graveyard;
    }

    /// When registrations or requests next need a frame. Every-slot
    /// registrations need `due_now`; otherwise use the earliest parked
    /// deadline. Pending requests also need `due_now`. Paused and
    /// policy-paused registrations never wake the host.
    pub(crate) fn next_wake(&self, due_now: Instant) -> Option<Instant> {
        let earliest = self.next_registration_wake(due_now).map(|(at, _)| at);
        if self.has_requests() {
            Some(earliest.map_or(due_now, |at| at.min(due_now)))
        } else {
            earliest
        }
    }

    /// When any active registration is due every slot, returns `due_now`
    /// with `true` to keep the display link running, even if a parked
    /// deadline is overdue. Otherwise returns the earliest parked deadline
    /// with `false`. Lane requests are left out. Paused and policy-paused
    /// registrations never wake the host.
    pub(crate) fn next_registration_wake(&self, due_now: Instant) -> Option<(Instant, bool)> {
        let cells = self.cells.lock();
        let mut earliest = None;
        for entry in &cells.entries {
            let cell = &entry.control;
            if cell.is_policy_paused() {
                continue;
            }
            match cell.active_deadline() {
                Some(None) => return Some((due_now, true)),
                Some(Some(at)) => {
                    earliest = Some(earliest.map_or(at, |earlier: Instant| earlier.min(at)));
                }
                None => {}
            }
        }
        earliest.map(|at| (at, false))
    }

    /// Cells in the slab, dropped ones not yet swept included.
    #[cfg(test)]
    pub(crate) fn cell_count(&self) -> usize {
        self.cells.lock().entries.len()
    }

    /// The registrations by what they do next, as seen from `due_now`.
    pub(crate) fn stats(&self, due_now: Instant) -> RegistrationStats {
        let mut stats = RegistrationStats::default();
        let cells = self.cells.lock();
        for entry in &cells.entries {
            let cell = &entry.control;
            let Some(deadline) = cell.active_deadline() else {
                if !cell.is_dropped() {
                    stats.paused += 1;
                }
                continue;
            };
            if cell.is_policy_paused() {
                stats.paused += 1;
                continue;
            }
            if deadline.is_some_and(|at| at > due_now) {
                stats.waiting += 1;
                continue;
            }
            if matches!(cell.lane, Lane::Layout) {
                stats.layout += 1;
            }
            if cell.is_endless() {
                stats.endless += 1;
            } else if matches!(cell.activity, Activity::Ambient) {
                stats.ambient += 1;
            } else {
                stats.finite += 1;
            }
        }
        stats
    }
}

/// Saturating nanoseconds without software u128 division on the fire path.
fn nanos(duration: std::time::Duration) -> u64 {
    duration
        .as_secs()
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::from(duration.subsec_nanos()))
}

/// Wake hint for the admitted slot; admission itself uses `FrameInfo::slot`.
fn slot_begin_after(info: &FrameInfo, slots: u64) -> Instant {
    info.begin + std::time::Duration::from_nanos(nanos(info.period).saturating_mul(slots))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Weak, mpsc};
    use std::task::{Context, Wake, Waker};
    use std::thread;

    use super::*;
    use crate::frame::FOREGROUND;
    use crate::scheduler::FrameRegistration;

    const PERIOD: Duration = Duration::from_micros(8_333);

    fn info(begin: Instant) -> FrameInfo {
        frame_info_at(0, begin, PERIOD, FrameKind::Animation)
    }

    fn register(
        registry: &FrameRegistry,
        lane: Lane,
        activity: Activity,
        target: Option<ElementId>,
        f: impl FnMut(&FrameInfo) -> ControlFlow + Send + 'static,
    ) -> FrameRegistration {
        FrameRegistration::new(
            registry.register(lane, activity, target, Box::new(f)),
            Weak::new(),
        )
    }

    fn counter() -> (Arc<AtomicU32>, Arc<AtomicU32>) {
        let count = Arc::new(AtomicU32::new(0));
        (Arc::clone(&count), count)
    }

    #[test]
    fn fired_lanes_and_targets_come_from_due_registrations() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let (paint_id, layout_id) = (ElementId::new(), ElementId::new());
        let _paint = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            Some(paint_id),
            |_| ControlFlow::Continue,
        );
        let _layout = register(
            &registry,
            Lane::Layout,
            Activity::Essential,
            Some(layout_id),
            |_| ControlFlow::Continue,
        );
        let _rebuild = register(&registry, Lane::Rebuild, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        let mut out = FiredDemand::default();
        assert_eq!(registry.fire(&info(t0), &FOREGROUND, &mut out), 3);
        assert!(out.lanes.contains(Lane::Paint));
        assert!(out.lanes.contains(Lane::Layout));
        assert!(out.lanes.contains(Lane::Rebuild));
        assert_eq!(out.paint_targets, vec![paint_id]);
        assert_eq!(out.layout_targets, vec![layout_id]);
        assert!(
            out.rebuild_targets.is_empty(),
            "an untargeted firing marks no node"
        );
    }

    /// ADR-047 rule 2: a registration that does not fire is not demand.
    #[test]
    fn a_registration_that_does_not_fire_is_not_demand() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let paused = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        paused.pause();
        let parked = register(&registry, Lane::Layout, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        parked.resume_at(t0 + Duration::from_secs(1));
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn wait_until_parks_the_registration_until_its_deadline() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let (count, seen) = counter();
        let _parked = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |frame| {
                count.fetch_add(1, Ordering::Relaxed);
                ControlFlow::WaitUntil(frame.begin + Duration::from_millis(100))
            },
        );
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        out.clear();
        registry.fire(&info(t0 + Duration::from_millis(50)), &FOREGROUND, &mut out);
        assert!(out.is_empty(), "a parked registration is not due");
        registry.fire(
            &info(t0 + Duration::from_millis(100)),
            &FOREGROUND,
            &mut out,
        );
        assert_eq!(seen.load(Ordering::Relaxed), 2);
        assert!(out.lanes.contains(Lane::Paint));
    }

    #[test]
    fn every_slot_registration_keeps_the_link_despite_an_overdue_deadline() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let parked = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| ControlFlow::WaitUntil(t0),
        );
        parked.resume_at(t0);
        let every_slot = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        let due_now = t0 + PERIOD;
        assert_eq!(
            registry.next_registration_wake(due_now),
            Some((due_now, true)),
            "an overdue owner deadline cannot hide an every-slot registration"
        );
        registry.fire(&info(due_now), &FOREGROUND, &mut FiredDemand::default());
        assert_eq!(
            registry.next_registration_wake(due_now),
            Some((due_now, true)),
            "an overdue closure deadline cannot hide an every-slot registration"
        );
        every_slot.pause();
        assert_eq!(registry.next_registration_wake(due_now), Some((t0, false)));
    }

    /// F-1: a parked registration is due once the frame has started
    /// (`FrameInfo::now`), not only once its slot has (`begin`). A frame 3 ms
    /// into its slot fires the registration due 3 ms in, and leaves the one
    /// due 4 ms in parked for a later frame.
    #[test]
    fn a_deadline_inside_the_slot_fires_once_the_frame_has_started() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let begin = t0 + Duration::from_secs(1);
        let at = |ms: u64| begin + Duration::from_millis(ms);
        let (due_count, due_seen) = counter();
        let due = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                due_count.fetch_add(1, Ordering::Relaxed);
                ControlFlow::Break
            },
        );
        due.resume_at(at(3));
        let (later_count, later_seen) = counter();
        let later = register(
            &registry,
            Lane::Layout,
            Activity::Essential,
            None,
            move |_| {
                later_count.fetch_add(1, Ordering::Relaxed);
                ControlFlow::Break
            },
        );
        later.resume_at(at(4));
        let mut out = FiredDemand::default();
        let frame = FrameInfo {
            now: at(3),
            ..info(begin)
        };
        registry.fire(&frame, &FOREGROUND, &mut out);
        assert_eq!(
            due_seen.load(Ordering::Relaxed),
            1,
            "due at the frame start"
        );
        assert_eq!(later_seen.load(Ordering::Relaxed), 0, "due after it");
        assert!(out.lanes.contains(Lane::Paint));
        assert!(!out.lanes.contains(Lane::Layout));
        assert_eq!(registry.next_registration_wake(begin), Some((at(4), false)));
        // The same slot's later frame (the pointer, L(k)) fires it.
        out.clear();
        let frame = FrameInfo {
            now: at(4),
            ..info(begin)
        };
        registry.fire(&frame, &FOREGROUND, &mut out);
        assert_eq!(later_seen.load(Ordering::Relaxed), 1);
        assert!(out.lanes.contains(Lane::Layout));
    }

    /// The ambient rate cap stays on slot times (`begin`), not on the frame
    /// start, so a capped pulse keeps its 4-slot cadence at 120 Hz: a frame
    /// late in a slot that begins before the cap has run out does not fire
    /// it, and it records `begin` as its last firing.
    #[test]
    fn the_ambient_rate_cap_counts_slot_starts() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let (count, seen) = counter();
        let _pulse = register(&registry, Lane::Paint, Activity::Ambient, None, move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            ControlFlow::Continue
        });
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        // Slot 3 begins 25 ms in; its frame starts 8 ms later, past the cap
        // (33.3 ms less the 1 ms admission slack), but its slot does not.
        let frame = FrameInfo {
            now: t0 + PERIOD * 3 + Duration::from_millis(8),
            ..frame_info_at(3, t0 + PERIOD * 3, PERIOD, FrameKind::Animation)
        };
        registry.fire(&frame, &FOREGROUND, &mut out);
        assert_eq!(seen.load(Ordering::Relaxed), 1, "capped by slot 3's start");
        registry.fire(
            &frame_info_at(4, t0 + PERIOD * 4, PERIOD, FrameKind::Animation),
            &FOREGROUND,
            &mut out,
        );
        assert_eq!(seen.load(Ordering::Relaxed), 2, "slot 4 fires it");
    }

    /// STATE-04: a registration stopped by its own `Break` restarts with the
    /// same closure.
    #[test]
    fn break_pauses_and_resume_restarts_the_same_closure() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let (count, seen) = counter();
        let registration = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                if count.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
                    ControlFlow::Break
                } else {
                    ControlFlow::Continue
                }
            },
        );
        let mut out = FiredDemand::default();
        for frame in 0..5_u32 {
            registry.fire(&info(t0 + PERIOD * frame), &FOREGROUND, &mut out);
        }
        assert_eq!(seen.load(Ordering::Relaxed), 3);
        assert!(!registration.is_active());
        registration.resume();
        registry.fire(&info(t0 + PERIOD * 5), &FOREGROUND, &mut out);
        assert_eq!(
            seen.load(Ordering::Relaxed),
            4,
            "the original closure ran again"
        );
    }

    struct Flag(Arc<AtomicBool>);

    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// STATE-09: dropping another registration, or itself, inside a firing
    /// completes. The dropped closure is freed at the end of the pass.
    #[test]
    fn drops_inside_a_firing_complete_and_free_after_the_pass() {
        let t0 = Instant::now();
        let registry = Arc::new(FrameRegistry::new(t0, WakeSlot::new()));
        let freed = Arc::new(AtomicBool::new(false));
        let flag = Flag(Arc::clone(&freed));
        let victim = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                let _keep = &flag;
                ControlFlow::Continue
            },
        );
        // A Mutex, not a bare Option: clippy's nursery `collection_is_never_read`
        // rejects an Option that is only ever `take`n.
        let victim = Mutex::new(Some(victim));
        let _killer = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                drop(victim.lock().take());
                ControlFlow::Break
            },
        );
        let own: Arc<Mutex<Option<FrameRegistration>>> = Arc::default();
        let own_in = Arc::clone(&own);
        let suicidal = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                own_in.lock().take();
                ControlFlow::Continue
            },
        );
        *own.lock() = Some(suicidal);

        let (tx, rx) = mpsc::channel();
        let worker_registry = Arc::clone(&registry);
        let worker = thread::spawn(move || {
            let mut out = FiredDemand::default();
            worker_registry.fire(&info(t0), &FOREGROUND, &mut out);
            tx.send(()).expect("receiver alive");
        });
        rx.recv_timeout(Duration::from_secs(2))
            .expect("a drop inside a firing must not deadlock");
        worker.join().expect("worker thread");
        assert!(
            freed.load(Ordering::SeqCst),
            "the dropped closure is freed after the pass"
        );
        assert!(own.lock().is_none());
        assert_eq!(registry.stats(t0).firing(), 0, "{:?}", registry.stats(t0));
    }

    /// PERF-41: one body lock per due registration per pass.
    #[test]
    fn each_due_registration_takes_one_body_lock_per_pass() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let _registrations: Vec<_> = (0..10)
            .map(|_| {
                register(&registry, Lane::Paint, Activity::Essential, None, |_| {
                    ControlFlow::Continue
                })
            })
            .collect();
        let before = registry.body_locks.load(Ordering::Relaxed);
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        assert_eq!(registry.body_locks.load(Ordering::Relaxed) - before, 10);
    }

    /// PERF-41: once its buffers have grown, `fire` allocates nothing.
    #[test]
    fn steady_state_fire_allocates_nothing() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let lanes = [Lane::Paint, Lane::Layout, Lane::Rebuild];
        let _registrations: Vec<_> = (0..9)
            .map(|index| {
                register(
                    &registry,
                    lanes[index % 3],
                    Activity::Essential,
                    Some(ElementId::new()),
                    |_| ControlFlow::Continue,
                )
            })
            .collect();
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        let before = crate::alloc_counter::thread_snapshot();
        for frame in 1..=16_u32 {
            out.clear();
            registry.fire(&info(t0 + PERIOD * frame), &FOREGROUND, &mut out);
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert_eq!(delta.allocs, 0, "{delta:?}");
    }

    /// V1-D17: Ambient registrations pause outside the key window and
    /// Essential ones keep firing.
    #[test]
    fn ambient_registrations_pause_outside_the_key_window() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let (ambient_count, ambient_seen) = counter();
        let (essential_count, essential_seen) = counter();
        let _ambient = register(&registry, Lane::Paint, Activity::Ambient, None, move |_| {
            ambient_count.fetch_add(1, Ordering::Relaxed);
            ControlFlow::Continue
        });
        let essential = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                essential_count.fetch_add(1, Ordering::Relaxed);
                ControlFlow::Continue
            },
        );
        let background = ActivityState {
            key: false,
            ..FOREGROUND
        };
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &background, &mut out);
        assert_eq!(ambient_seen.load(Ordering::Relaxed), 0);
        assert_eq!(essential_seen.load(Ordering::Relaxed), 1);
        assert_eq!(registry.stats(t0).paused, 1);
        drop(essential);
        out.clear();
        registry.fire(&info(t0 + PERIOD), &background, &mut out);
        assert_eq!(
            registry.next_wake(t0 + PERIOD),
            None,
            "a paused ambient never wakes the host"
        );
    }

    /// kui-frame `Admission::Paused`: entering the pause repaints an Ambient
    /// target once, so it draws its rest state, and then stays quiet. The
    /// closure never runs while the registration rests.
    #[test]
    fn a_pausing_ambient_target_repaints_once_for_its_rest_state() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let id = ElementId::new();
        let (count, seen) = counter();
        let caret = register(
            &registry,
            Lane::Paint,
            Activity::Ambient,
            Some(id),
            move |_| {
                count.fetch_add(1, Ordering::Relaxed);
                ControlFlow::Continue
            },
        );
        let background = ActivityState {
            key: false,
            ..FOREGROUND
        };
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &background, &mut out);
        assert_eq!(
            out.paint_targets,
            vec![id],
            "entering the pause repaints the rest state"
        );
        assert!(caret.is_resting());
        out.clear();
        registry.fire(&info(t0 + PERIOD), &background, &mut out);
        assert!(out.is_empty(), "a resting registration is not demand");
        assert_eq!(seen.load(Ordering::Relaxed), 0, "the closure never ran");
        out.clear();
        registry.fire(&info(t0 + PERIOD * 2), &FOREGROUND, &mut out);
        assert!(!caret.is_resting());
        assert_eq!(
            out.paint_targets,
            vec![id],
            "back in the key window, it fires"
        );
    }

    /// V1-D17 / O1: a Continue ambient registration runs at about 30 fps. If
    /// this fails because kui-frame's `ActivityPolicy::o1()` does not cap
    /// Ambient, stop and report: the cap belongs to kui-frame.
    #[test]
    fn a_continuing_ambient_registration_is_capped_near_30_fps() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let (count, seen) = counter();
        let _pulse = register(&registry, Lane::Paint, Activity::Ambient, None, move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            ControlFlow::Continue
        });
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        registry.fire(&info(t0 + PERIOD), &FOREGROUND, &mut out);
        assert_eq!(
            seen.load(Ordering::Relaxed),
            1,
            "the second 120 Hz slot is capped"
        );
        let wake = registry
            .next_wake(t0 + PERIOD)
            .expect("the capped pulse wakes later");
        assert!(
            wake >= t0 + Duration::from_millis(30),
            "{:?}",
            wake.duration_since(t0)
        );
    }

    #[test]
    fn requests_fold_into_lanes_and_layout_targets() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let id = ElementId::new();
        registry.request(Lane::Rebuild);
        registry.request_layout(id);
        assert!(registry.has_requests());
        assert_eq!(registry.next_wake(t0), Some(t0));
        assert_eq!(
            registry.next_registration_wake(t0),
            None,
            "requests are not registrations"
        );
        let mut out = FiredDemand::default();
        registry.fire(&info(t0), &FOREGROUND, &mut out);
        assert!(out.lanes.contains(Lane::Rebuild));
        assert!(out.lanes.contains(Lane::Layout));
        assert_eq!(out.layout_targets, vec![id]);
        assert!(!registry.has_requests());
    }

    /// A `request_layout` racing `fire` lands wholly in one slot: no slot has
    /// a layout target without the Layout lane, or the lane without a target.
    #[test]
    fn a_racing_request_layout_lands_wholly_in_one_slot() {
        const REQUESTS: usize = 2_000;
        let t0 = Instant::now();
        let registry = Arc::new(FrameRegistry::new(t0, WakeSlot::new()));
        let requester = Arc::clone(&registry);
        let worker = thread::spawn(move || {
            for _ in 0..REQUESTS {
                requester.request_layout(ElementId::new());
            }
        });
        let mut out = FiredDemand::default();
        let mut drained = 0;
        loop {
            let done = worker.is_finished();
            out.clear();
            registry.fire(&info(t0), &FOREGROUND, &mut out);
            assert_eq!(
                out.lanes.contains(Lane::Layout),
                !out.layout_targets.is_empty(),
                "{out:?}"
            );
            drained += out.layout_targets.len();
            if done {
                break;
            }
        }
        worker.join().expect("requester thread");
        assert_eq!(drained, REQUESTS);
    }

    #[test]
    fn stats_classify_every_registration_once() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let _finite = register(&registry, Lane::Layout, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        let _endless = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        })
        .endless();
        let _ambient = register(&registry, Lane::Paint, Activity::Ambient, None, |_| {
            ControlFlow::Continue
        });
        let waiting = register(&registry, Lane::Rebuild, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        waiting.resume_at(t0 + Duration::from_millis(700));
        let paused = register(&registry, Lane::Layout, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        paused.pause();
        assert_eq!(
            registry.stats(t0),
            RegistrationStats {
                finite: 1,
                endless: 1,
                ambient: 1,
                waiting: 1,
                paused: 1,
                layout: 1,
            }
        );
        assert_eq!(registry.stats(t0).firing(), 3);
        assert_eq!(registry.next_wake(t0), Some(t0));
    }

    #[test]
    fn k1_3_registration_churn_defers_capture_drops_to_the_host() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let dropped = Arc::new(AtomicUsize::new(0));
        struct CountDrop(Arc<AtomicUsize>);
        impl Drop for CountDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        for _ in 0..4096 {
            let flag = CountDrop(Arc::clone(&dropped));
            drop(register(
                &registry,
                Lane::Paint,
                Activity::Essential,
                None,
                move |_| {
                    let _keep = &flag;
                    ControlFlow::Continue
                },
            ));
            assert!(
                registry.cell_count() <= 2,
                "dead slab entries accumulate without fires"
            );
            assert_eq!(
                dropped.load(Ordering::SeqCst),
                0,
                "register must never drop closures"
            );
        }
        for _ in 0..4096 / RECLAIM_BATCH {
            registry.reclaim();
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 4096);
        assert_eq!(registry.cell_count(), 0);
    }

    #[test]
    fn k1_4_ambient_deadlines_cost_one_wake_per_capped_firing() {
        for (period, stride) in [
            (Duration::from_nanos(8_333_333), 4),
            (Duration::from_nanos(16_666_667), 2),
        ] {
            let t0 = Instant::now();
            let registry = FrameRegistry::new(t0, WakeSlot::new());
            let _pulse = register(&registry, Lane::Paint, Activity::Ambient, None, |_| {
                ControlFlow::Continue
            });
            let mut out = FiredDemand::default();
            let mut wakes = 0;
            let mut clean = 0;
            let end = t0 + period * 120;
            let mut at = t0;
            while at < end {
                let slot = (at.duration_since(t0).as_nanos() / period.as_nanos()) as u32;
                out.clear();
                let frame = FrameInfo {
                    now: at,
                    ..frame_info_at(
                        u64::from(slot),
                        t0 + period * slot,
                        period,
                        FrameKind::Animation,
                    )
                };
                registry.fire(&frame, &FOREGROUND, &mut out);
                wakes += 1;
                clean += usize::from(out.is_empty());
                // A due-every-slot registration wakes at the next free slot.
                at = registry
                    .next_registration_wake(t0 + period * (slot + 1))
                    .unwrap()
                    .0
                    .max(t0 + period * (slot + 1));
                assert!(wakes <= 120, "a deadline failed to advance");
            }
            assert_eq!(
                clean, 0,
                "a capped pulse must never wake for a clean produce"
            );
            assert_eq!(wakes, 120 / stride);
        }
    }

    #[test]
    fn k1_1_drop_racing_sweep_destroys_captures_on_the_fire_thread() {
        use std::sync::Barrier;
        const ROUNDS: usize = 2048;
        struct ThreadDrop(mpsc::Sender<thread::ThreadId>);
        impl Drop for ThreadDrop {
            fn drop(&mut self) {
                self.0.send(thread::current().id()).unwrap();
            }
        }
        let t0 = Instant::now();
        let registry = Arc::new(FrameRegistry::new(t0, WakeSlot::new()));
        let (send, receive) = mpsc::channel();
        let handles: Vec<_> = (0..ROUNDS)
            .map(|_| {
                let flag = ThreadDrop(send.clone());
                let handle = register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_| {
                        let _keep = &flag;
                        ControlFlow::Continue
                    },
                );
                handle.pause();
                handle
            })
            .collect();
        let barrier = Arc::new(Barrier::new(2));
        let firing = Arc::clone(&registry);
        let fire_barrier = Arc::clone(&barrier);
        let worker = thread::spawn(move || {
            let mut out = FiredDemand::default();
            for _ in 0..ROUNDS {
                fire_barrier.wait();
                firing.fire(&info(t0), &FOREGROUND, &mut out);
                fire_barrier.wait();
            }
            firing.fire(&info(t0), &FOREGROUND, &mut out);
            thread::current().id()
        });
        for handle in handles {
            barrier.wait();
            drop(handle);
            barrier.wait();
        }
        let fire_thread = worker.join().unwrap();
        for _ in 0..ROUNDS {
            assert_eq!(
                receive.recv_timeout(Duration::from_secs(2)).unwrap(),
                fire_thread
            );
        }
        assert_eq!(registry.cell_count(), 0);
    }

    #[test]
    fn k1_3_churn_reclaims_past_a_live_prefix() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        let live: Vec<_> = (0..128)
            .map(|_| {
                register(&registry, Lane::Paint, Activity::Essential, None, |_| {
                    ControlFlow::Continue
                })
            })
            .collect();
        for _ in 0..8192 {
            drop(register(
                &registry,
                Lane::Paint,
                Activity::Essential,
                None,
                |_| ControlFlow::Continue,
            ));
            assert!(registry.cell_count() <= live.len() * 2 + 4);
        }
    }
    #[test]
    fn fix_m2_register_after_shutdown_is_dropped_and_deferred() {
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let t0 = Instant::now();
        let dropped = Arc::new(AtomicBool::new(false));
        let registry = FrameRegistry::new(t0, WakeSlot::new());
        registry.clear();
        let flag = Flag(Arc::clone(&dropped));
        let control = registry.register(
            Lane::Paint,
            Activity::Essential,
            None,
            Box::new(move |_| {
                let _keep = &flag;
                panic!("closed registry must never fire");
            }),
        );
        assert!(control.is_dropped());
        assert_eq!(registry.cell_count(), 0);
        assert!(!dropped.load(Ordering::Acquire));
        drop(registry);
        assert!(dropped.load(Ordering::Acquire));
    }

    #[test]
    fn fix_m3_clear_caps_reentrant_destructor_passes() {
        struct Reenter {
            registry: std::sync::Weak<FrameRegistry>,
            count: Arc<AtomicUsize>,
        }
        impl Drop for Reenter {
            fn drop(&mut self) {
                if self.count.fetch_add(1, Ordering::Relaxed) < 32
                    && let Some(registry) = self.registry.upgrade()
                {
                    let again = Self {
                        registry: self.registry.clone(),
                        count: Arc::clone(&self.count),
                    };
                    drop(register(
                        &registry,
                        Lane::Paint,
                        Activity::Essential,
                        None,
                        move |_| {
                            let _keep = &again;
                            ControlFlow::Break
                        },
                    ));
                }
            }
        }
        let registry = Arc::new(FrameRegistry::new(Instant::now(), WakeSlot::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let first = Reenter {
            registry: Arc::downgrade(&registry),
            count: Arc::clone(&count),
        };
        drop(register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                let _keep = &first;
                ControlFlow::Break
            },
        ));
        registry.clear();
        assert_eq!(count.load(Ordering::Relaxed), 16);
        drop(registry);
        assert_eq!(count.load(Ordering::Relaxed), 17);
    }

    #[test]
    fn fix_m4_sweep_retains_warmed_buffer_when_drop_stages_more_entries() {
        struct Reenter(std::sync::Weak<FrameRegistry>);
        impl Drop for Reenter {
            fn drop(&mut self) {
                if let Some(registry) = self.0.upgrade() {
                    for _ in 0..3 {
                        drop(register(
                            &registry,
                            Lane::Paint,
                            Activity::Essential,
                            None,
                            |_| ControlFlow::Break,
                        ));
                    }
                }
            }
        }
        let registry = Arc::new(FrameRegistry::new(Instant::now(), WakeSlot::new()));
        registry.graveyard.lock().pending.reserve(128);
        let capacity = registry.graveyard.lock().pending.capacity();
        let capture = Reenter(Arc::downgrade(&registry));
        drop(register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                let _keep = &capture;
                ControlFlow::Break
            },
        ));
        registry.sweep();
        let buffers = registry.graveyard.lock();
        assert!(buffers.pending.capacity() + buffers.ready.capacity() >= capacity);
    }

    #[test]
    fn fix_b2_cap_admits_slot_index_after_link_reanchors() {
        for (period, stride) in [
            (Duration::from_nanos(8_333_333), 4_u32),
            (Duration::from_nanos(16_666_667), 2),
            (Duration::from_nanos(6_944_444), 5),
        ] {
            let t0 = Instant::now();
            let registry = FrameRegistry::new(t0, WakeSlot::new());
            let _pulse = register(&registry, Lane::Paint, Activity::Ambient, None, |_| {
                ControlFlow::Continue
            });
            let mut out = FiredDemand::default();
            registry.fire(
                &frame_info_at(0, t0, period, FrameKind::Animation),
                &FOREGROUND,
                &mut out,
            );
            out.clear();
            // Re-anchoring moves this slot's start without changing its
            // identity. The wake still arrives at the old hint, after the
            // real begin. An instant-based cap would reject this slot.
            let now = t0 + period * stride;
            let begin = now - Duration::from_millis(4);
            registry.fire(
                &FrameInfo {
                    now,
                    ..frame_info_at(u64::from(stride), begin, period, FrameKind::Animation)
                },
                &FOREGROUND,
                &mut out,
            );
            assert!(
                !out.is_empty(),
                "admitted slot must not cost a clean produce"
            );
        }
    }
    #[test]
    fn k3_reclaim_is_bounded_even_when_destructors_register_again() {
        struct Reenter {
            registry: Weak<FrameRegistry>,
            count: Arc<AtomicUsize>,
        }
        impl Drop for Reenter {
            fn drop(&mut self) {
                if self.count.fetch_add(1, Ordering::SeqCst) < 511 {
                    let Some(registry) = self.registry.upgrade() else {
                        return;
                    };
                    let capture = Self {
                        registry: self.registry.clone(),
                        count: Arc::clone(&self.count),
                    };
                    drop(register(
                        &registry,
                        Lane::Paint,
                        Activity::Essential,
                        None,
                        move |_| {
                            std::hint::black_box(&capture);
                            ControlFlow::Continue
                        },
                    ));
                }
            }
        }
        let wake = WakeSlot::new();
        let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
        let count = Arc::new(AtomicUsize::new(0));
        let capture = Reenter {
            registry: Arc::downgrade(&registry),
            count: Arc::clone(&count),
        };
        drop(register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            },
        ));
        for pass in 1..=16 {
            assert_eq!(wake.take(), WakeReason::RECLAIM);
            registry.reclaim();
            assert_eq!(count.load(Ordering::SeqCst), pass);
        }
        assert!(wake.take().is_empty(), "destructor generations must park");
        registry.reclaim();
        assert_eq!(count.load(Ordering::SeqCst), 16);
        registry.resume_reclaim();
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        assert_eq!(count.load(Ordering::SeqCst), 17);
        drop(registry.defer_reclaim());
        assert_eq!(
            count.load(Ordering::SeqCst),
            18,
            "frame restarts reclamation"
        );
        registry.clear();
    }

    #[test]
    fn k3_reclaim_bounds_capture_destruction_and_visits_the_slab_once() {
        let wake = WakeSlot::new();
        let registry = FrameRegistry::new(Instant::now(), Arc::clone(&wake));
        let dropped = Arc::new(AtomicUsize::new(0));
        let first = counted(&registry, &dropped);
        let handles: Vec<_> = (0..100_000)
            .map(|_| {
                let handle = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
                    ControlFlow::Continue
                });
                handle.pause();
                handle
            })
            .collect();
        drop(first);
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(registry.cell_count(), 100_000);
        assert_eq!(registry.reclaim_visits.load(Ordering::Relaxed), 100_001);
        assert!(
            wake.take().is_empty(),
            "one host pass frees the cancellation"
        );
        drop(handles);
    }

    #[test]
    fn k3f1_a_panicking_destructor_releases_host_ownership() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct PanicDrop;
        impl Drop for PanicDrop {
            fn drop(&mut self) {
                panic!("user destructor");
            }
        }
        for full_frame in [false, true] {
            let wake = WakeSlot::new();
            let registry = FrameRegistry::new(Instant::now(), Arc::clone(&wake));
            let capture = PanicDrop;
            drop(register(
                &registry,
                Lane::Paint,
                Activity::Essential,
                None,
                move |_| {
                    std::hint::black_box(&capture);
                    ControlFlow::Continue
                },
            ));
            wake.take();
            let result = catch_unwind(AssertUnwindSafe(|| {
                if full_frame {
                    drop(registry.defer_reclaim());
                } else {
                    registry.reclaim();
                }
            }));
            assert!(result.is_err());
            let dropped = Arc::new(AtomicUsize::new(0));
            drop(counted(&registry, &dropped));
            assert_eq!(wake.take(), WakeReason::RECLAIM, "full_frame={full_frame}");
            registry.reclaim();
            assert_eq!(dropped.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn k3_reclaim_drops_on_host_thread_outside_every_registry_lock() {
        struct Probe {
            registry: Weak<FrameRegistry>,
            send: mpsc::Sender<thread::ThreadId>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                let Some(registry) = self.registry.upgrade() else {
                    return;
                };
                assert!(registry.cells.try_lock().is_some());
                assert!(registry.scratch.try_lock().is_some());
                assert!(registry.graveyard.try_lock().is_some());
                assert!(registry.requested_layout.try_lock().is_some());
                self.send.send(thread::current().id()).unwrap();
            }
        }
        let wake = WakeSlot::new();
        let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
        let (send, receive) = mpsc::channel();
        let capture = Probe {
            registry: Arc::downgrade(&registry),
            send,
        };
        let handle = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            },
        );
        {
            let _cells = registry.cells.lock();
            let _scratch = registry.scratch.lock();
            let _graveyard = registry.graveyard.lock();
            let _targets = registry.requested_layout.lock();
            drop(handle); // Lock-free even with every scheduler lock held.
            assert!(receive.try_recv().is_err());
        }
        let host_registry = Arc::clone(&registry);
        let host = thread::spawn(move || {
            assert_eq!(wake.take(), WakeReason::RECLAIM);
            host_registry.reclaim();
            thread::current().id()
        });
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(2)).unwrap(),
            host.join().unwrap()
        );
    }

    #[test]
    fn k3_cancellation_racing_host_passes_never_strands_captures() {
        struct CountDrop(Arc<AtomicUsize>);
        impl Drop for CountDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let wake = WakeSlot::new();
        let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
        let dropped = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..10_000)
            .map(|_| {
                let capture = CountDrop(Arc::clone(&dropped));
                register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_| {
                        std::hint::black_box(&capture);
                        ControlFlow::Continue
                    },
                )
            })
            .collect();
        let worker = thread::spawn(move || {
            for handle in handles {
                drop(handle);
            }
        });
        while !worker.is_finished() {
            if !wake.take().is_empty() {
                registry.reclaim();
            }
            thread::yield_now();
        }
        worker.join().unwrap();
        for _ in 0..10_001 {
            if wake.take().is_empty() {
                break;
            }
            registry.reclaim();
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 10_000);
        assert_eq!(registry.cell_count(), 0);
    }
    #[test]
    fn k3_new_cancellations_after_a_pass_are_reclaimed_by_the_next_pass() {
        let wake = WakeSlot::new();
        let registry = FrameRegistry::new(Instant::now(), Arc::clone(&wake));
        let mut handles: Vec<_> = (0..RECLAIM_BATCH * 3)
            .map(|_| {
                Some(register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    |_| ControlFlow::Continue,
                ))
            })
            .collect();
        drop(handles[RECLAIM_BATCH * 3 - 1].take());
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        // New cancellations remain eligible after the previous snapshot.
        drop(handles[0].take());
        drop(handles[RECLAIM_BATCH - 1].take());
        for _ in 0..8 {
            if wake.take().is_empty() {
                break;
            }
            registry.reclaim();
        }
        assert_eq!(registry.cell_count(), RECLAIM_BATCH * 3 - 3);
        assert!(wake.take().is_empty());
    }
    #[test]
    fn k3_sweep_cannot_detach_the_graveyard_ahead_of_a_racing_insertion() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        drop(counted(&registry, &dropped));
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        let mut cells = registry.cells.lock();
        let (locking_tx, locking_rx) = mpsc::channel();
        *registry.sweep_locking.lock() = Some(Box::new(move || {
            locking_tx.send(()).unwrap();
        }));
        let host_registry = Arc::clone(&registry);
        let host = thread::spawn(move || drop(host_registry.defer_reclaim()));
        locking_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // register holds the slab and moves dead captures to the graveyard.
        // The host is about to acquire the slab lock. This orders the valid
        // path, but a mutant detaching the graveyard first is race-dependent.
        registry
            .graveyard
            .lock()
            .pending
            .push(cells.entries.swap_remove(0));
        drop(cells);
        host.join().unwrap();
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert!(wake.take().is_empty());
    }

    #[test]
    fn k3f1_cancellation_after_the_reclaim_snapshot_keeps_its_edge() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let early = counted(&registry, &dropped);
        let late = counted(&registry, &dropped);
        drop(early);
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        *registry.reclaim_scanned.lock() = Some(Box::new(move || {
            drop(late);
        }));
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        assert!(wake.take().is_empty());
    }

    struct CountDrop(Arc<AtomicUsize>);
    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn registry() -> (Arc<WakeSlot>, Arc<FrameRegistry>) {
        let wake = WakeSlot::new();
        let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
        (wake, registry)
    }

    fn counted(registry: &FrameRegistry, dropped: &Arc<AtomicUsize>) -> FrameRegistration {
        let capture = CountDrop(Arc::clone(dropped));
        register(
            registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            },
        )
    }

    /// Pump the host's wake handling until no reclaim wake is pending.
    fn pump(wake: &WakeSlot, registry: &FrameRegistry) -> usize {
        let mut passes = 0;
        while !wake.take().is_empty() {
            registry.reclaim();
            passes += 1;
            assert!(passes < 10_000, "the reclaim wake never settles");
        }
        passes
    }

    #[test]
    fn k3_kill_a_cancellation_behind_a_pending_pass_sends_no_second_wake() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let first = counted(&registry, &dropped);
        let second = counted(&registry, &dropped);
        drop(first);
        assert_eq!(
            wake.take(),
            WakeReason::RECLAIM,
            "the clear-to-pending edge"
        );
        // The host has taken its wake bits but not reclaimed yet.
        drop(second);
        assert!(
            wake.take().is_empty(),
            "the pending pass already covers this cancellation"
        );
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        assert!(wake.take().is_empty());
    }

    #[test]
    fn k3_kill_a_pass_destroys_at_most_one_batch_of_a_graveyard_backlog() {
        const CHURN: usize = 1_000;
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        for _ in 0..CHURN {
            drop(counted(&registry, &dropped));
        }
        assert!(registry.graveyard.lock().pending.len() > RECLAIM_BATCH * 3);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        let mut passes = 0;
        let mut destroyed_per_pass = Vec::new();
        while !wake.take().is_empty() {
            let before = dropped.load(Ordering::SeqCst);
            registry.reclaim();
            passes += 1;
            let destroyed = dropped.load(Ordering::SeqCst) - before;
            destroyed_per_pass.push(destroyed);
            assert!(
                destroyed == (CHURN - before).min(RECLAIM_BATCH),
                "pass {passes} destroyed {destroyed} captures"
            );
            assert!(passes <= CHURN);
        }
        assert_eq!(destroyed_per_pass, [256, 256, 256, 232]);
        assert_eq!(dropped.load(Ordering::SeqCst), CHURN);
        assert_eq!(passes, CHURN.div_ceil(RECLAIM_BATCH));
        assert_eq!(registry.cell_count(), 0);
    }

    #[test]
    fn k3_kill_graveyard_captures_drop_on_the_host_thread_outside_every_registry_lock() {
        struct Probe {
            registry: Weak<FrameRegistry>,
            send: mpsc::Sender<(thread::ThreadId, [bool; 4])>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                let Some(registry) = self.registry.upgrade() else {
                    return;
                };
                let free = [
                    registry.cells.try_lock().is_some(),
                    registry.scratch.try_lock().is_some(),
                    registry.graveyard.try_lock().is_some(),
                    registry.requested_layout.try_lock().is_some(),
                ];
                self.send.send((thread::current().id(), free)).unwrap();
            }
        }
        let (wake, registry) = registry();
        let (send, receive) = mpsc::channel();
        let capture = Probe {
            registry: Arc::downgrade(&registry),
            send,
        };
        drop(register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            },
        ));
        // The next insertion moves the dead cell from the slab to the graveyard.
        let live = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        live.pause();
        assert_eq!(registry.graveyard.lock().pending.len(), 1);
        assert_eq!(registry.cell_count(), 1);
        assert!(
            receive.try_recv().is_err(),
            "register must not drop captures"
        );
        let host_registry = Arc::clone(&registry);
        let host = thread::spawn(move || {
            assert_eq!(wake.take(), WakeReason::RECLAIM);
            host_registry.reclaim();
            thread::current().id()
        });
        let host = host.join().unwrap();
        let (thread, free) = receive.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(thread, host);
        assert_eq!(
            free, [true; 4],
            "locks free in the destructor: [slab, scratch, graveyard, layout targets]"
        );
        drop(live);
    }

    #[test]
    fn k3_kill_a_handle_marks_its_cell_dead_before_it_requests_the_pass() {
        struct Host {
            wake: Arc<WakeSlot>,
            registry: Weak<FrameRegistry>,
        }
        impl Wake for Host {
            fn wake(self: Arc<Self>) {
                if let Some(registry) = self.registry.upgrade()
                    && !self.wake.take().is_empty()
                {
                    registry.reclaim();
                }
            }
        }
        let (wake, registry) = registry();
        let freed = Arc::new(AtomicBool::new(false));
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let capture = Flag(Arc::clone(&freed));
        let handle = register(
            &registry,
            Lane::Paint,
            Activity::Essential,
            None,
            move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            },
        );
        let waker = Waker::from(Arc::new(Host {
            wake: Arc::clone(&wake),
            registry: Arc::downgrade(&registry),
        }));
        let mut cx = Context::from_waker(&waker);
        let mut parked = std::pin::pin!(wake.wait());
        assert!(parked.as_mut().poll(&mut cx).is_pending(), "the host parks");
        drop(handle);
        // Whatever the interleaving, the capture is freed once the host has
        // handled its last wake.
        pump(&wake, &registry);
        assert!(
            freed.load(Ordering::SeqCst),
            "a pass between request and mark_dropped stranded the capture"
        );
        assert_eq!(registry.cell_count(), 0);
    }

    #[test]
    fn k3_kill_a_cancellation_after_the_sweeps_snapshot_keeps_its_edge() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let early = counted(&registry, &dropped);
        let late = counted(&registry, &dropped);
        drop(early);
        wake.take();
        let late = Mutex::new(Some(late));
        let late = Arc::new(late);
        let hooked = Arc::clone(&late);
        // The hook runs after the snapshot was detached, before it is destroyed.
        *registry.sweep_detached.lock() = Some(Box::new(move || {
            drop(hooked.lock().take());
        }));
        drop(registry.defer_reclaim());
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "the snapshot held one");
        assert_eq!(
            wake.take(),
            WakeReason::RECLAIM,
            "the late cancellation lost its edge"
        );
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 2);
        assert_eq!(registry.cell_count(), 0);
        assert!(wake.take().is_empty());
    }

    #[test]
    fn k3_kill_a_closed_registry_sends_no_reclaim_wake() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let outlives = counted(&registry, &dropped);
        registry.clear();
        assert_eq!(
            dropped.load(Ordering::SeqCst),
            1,
            "teardown frees the capture"
        );
        assert!(wake.take().is_empty());
        drop(outlives);
        assert!(wake.take().is_empty(), "no host remains to reclaim");
        drop(counted(&registry, &dropped));
        assert!(wake.take().is_empty(), "a late registration is deferred");
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn k3_kill_a_reclaim_pass_requests_no_lane() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        drop(counted(&registry, &dropped));
        let reasons = wake.take();
        assert_eq!(reasons, WakeReason::RECLAIM);
        assert!(reasons.lanes().is_empty());
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert!(
            registry.requested_lanes().is_empty(),
            "reclaim is not demand"
        );
        assert_eq!(registry.next_wake(Instant::now()), None);
        assert!(wake.take().is_empty());
    }

    #[test]
    fn k3f1_oversized_graveyards_expire_after_a_checked_quiet_window() {
        for full_frame in [false, true] {
            let wake = WakeSlot::new();
            let epoch = Instant::now();
            let registry = FrameRegistry::new(epoch, Arc::clone(&wake));
            let dropped = Arc::new(AtomicUsize::new(0));
            for _ in 0..10_000 {
                drop(counted(&registry, &dropped));
            }
            if full_frame {
                drop(registry.defer_reclaim());
            } else {
                pump(&wake, &registry);
            }
            assert_eq!(dropped.load(Ordering::SeqCst), 10_000);
            let capacity = {
                let buffers = registry.graveyard.lock();
                buffers.pending.capacity() + buffers.ready.capacity()
            };
            assert!(capacity >= 10_000);
            registry.shrink_idle_capacity(epoch + Duration::from_secs(10));
            {
                let buffers = registry.graveyard.lock();
                assert_eq!(
                    buffers.pending.capacity() + buffers.ready.capacity(),
                    capacity,
                    "a gap alone must not forget the burst"
                );
            }
            registry.shrink_idle_capacity(epoch + Duration::from_secs(12));
            assert!(registry.graveyard.lock().pending.capacity() <= RECLAIM_BATCH);
            assert!(registry.graveyard.lock().ready.capacity() <= RECLAIM_BATCH);
        }
    }

    #[test]
    fn k3f1_steady_graveyard_load_keeps_its_warmed_capacity() {
        let wake = WakeSlot::new();
        let epoch = Instant::now();
        let registry = FrameRegistry::new(epoch, Arc::clone(&wake));
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut capacity = 0;
        for second in 0..10 {
            for _ in 0..5_000 {
                drop(counted(&registry, &dropped));
            }
            pump(&wake, &registry);
            registry.shrink_idle_capacity(epoch + Duration::from_secs(second));
            let actual = {
                let buffers = registry.graveyard.lock();
                buffers.pending.capacity() + buffers.ready.capacity()
            };
            if second <= 1 {
                capacity = actual;
            }
            assert_eq!(actual, capacity, "both warmed buffers keep steady capacity");
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 50_000);
    }
    #[test]
    fn k3f1_external_cancellations_during_passes_never_hit_the_generation_cap() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut handles: Vec<_> = (0..33).map(|_| counted(&registry, &dropped)).collect();
        drop(handles.pop());
        for pass in 1..=32 {
            assert_eq!(wake.take(), WakeReason::RECLAIM, "pass {pass}");
            let handle = handles.pop().unwrap();
            *registry.reclaim_scanned.lock() = Some(Box::new(move || {
                thread::spawn(move || drop(handle)).join().unwrap();
            }));
            registry.reclaim();
            assert_eq!(dropped.load(Ordering::SeqCst), pass);
        }
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 33);
        assert!(wake.take().is_empty());
    }
    #[test]
    fn k3f1_a_backlog_survives_an_insertion_between_batches() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..600).map(|_| counted(&registry, &dropped)).collect();
        drop(handles);
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), RECLAIM_BATCH);
        assert_eq!(
            registry.cell_count(),
            0,
            "the entire slab snapshot was moved"
        );
        let live = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
            ControlFlow::Continue
        });
        live.pause();
        assert_eq!(pump(&wake, &registry), 2);
        assert_eq!(dropped.load(Ordering::SeqCst), 600);
        assert_eq!(
            registry.reclaim_visits.load(Ordering::Relaxed),
            600,
            "backlog-only continuations do not revisit the slab"
        );
        assert_eq!(registry.cell_count(), 1);
    }
    #[test]
    fn k3f1_parallel_destructor_chains_park_after_sixteen_generations() {
        const CHAINS: usize = 600;
        struct Reenter {
            registry: Weak<FrameRegistry>,
            dropped: Arc<AtomicUsize>,
            active: Arc<AtomicBool>,
        }
        impl Drop for Reenter {
            fn drop(&mut self) {
                self.dropped.fetch_add(1, Ordering::SeqCst);
                if !self.active.load(Ordering::Acquire) {
                    return;
                }
                let Some(registry) = self.registry.upgrade() else {
                    return;
                };
                let capture = Self {
                    registry: self.registry.clone(),
                    dropped: Arc::clone(&self.dropped),
                    active: Arc::clone(&self.active),
                };
                drop(register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_| {
                        std::hint::black_box(&capture);
                        ControlFlow::Continue
                    },
                ));
            }
        }
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicBool::new(true));
        let handles: Vec<_> = (0..CHAINS)
            .map(|_| {
                let capture = Reenter {
                    registry: Arc::downgrade(&registry),
                    dropped: Arc::clone(&dropped),
                    active: Arc::clone(&active),
                };
                register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_| {
                        std::hint::black_box(&capture);
                        ControlFlow::Continue
                    },
                )
            })
            .collect();
        drop(handles);
        // Each creating pass counts, including a partial snapshot batch.
        let expected_passes = 16;
        let mut passes = 0;
        for _ in 0..=expected_passes {
            if wake.take().is_empty() {
                break;
            }
            registry.reclaim();
            passes += 1;
        }
        active.store(false, Ordering::Release);
        let generations_dropped = dropped.load(Ordering::SeqCst);
        registry.clear();
        assert_eq!(
            passes, expected_passes,
            "each creating maintenance pass spends one generation"
        );
        assert_eq!(generations_dropped, 5 * CHAINS + RECLAIM_BATCH);
        assert!(wake.take().is_empty(), "the host parks after the cap");
    }

    #[test]
    fn k3f1_frame_and_teardown_drain_both_graveyard_generations() {
        for full_frame in [false, true] {
            let (wake, registry) = registry();
            let dropped = Arc::new(AtomicUsize::new(0));
            let handles: Vec<_> = (0..600).map(|_| counted(&registry, &dropped)).collect();
            drop(handles);
            wake.take();
            registry.reclaim();
            assert_eq!(dropped.load(Ordering::SeqCst), RECLAIM_BATCH);
            drop(counted(&registry, &dropped));
            let live = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
            live.pause();
            {
                let buffers = registry.graveyard.lock();
                assert_eq!(buffers.pending.len(), 1);
                assert_eq!(buffers.ready.len(), 600 - RECLAIM_BATCH);
            }
            if full_frame {
                drop(registry.defer_reclaim());
            } else {
                registry.clear();
            }
            assert_eq!(dropped.load(Ordering::SeqCst), 601);
            let buffers = registry.graveyard.lock();
            assert!(buffers.pending.is_empty());
            assert!(buffers.ready.is_empty());
        }
    }
    #[test]
    fn k3f1_a_finite_pending_queue_survives_ready_only_batches() {
        let (wake, registry) = registry();
        let dropped = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..600).map(|_| counted(&registry, &dropped)).collect();
        drop(handles);
        assert_eq!(wake.take(), WakeReason::RECLAIM);
        registry.reclaim();
        assert_eq!(dropped.load(Ordering::SeqCst), 256);
        for _ in 0..700 {
            drop(counted(&registry, &dropped));
        }
        for total in [512, 600, 856, 1112, 1300] {
            assert_eq!(wake.take(), WakeReason::RECLAIM, "before {total}");
            registry.reclaim();
            assert_eq!(dropped.load(Ordering::SeqCst), total);
        }
        assert!(wake.take().is_empty());
        assert_eq!(registry.cell_count(), 0);
        assert_eq!(
            registry.reclaim_visits.load(Ordering::Relaxed),
            601,
            "only fresh cancellation edges scan the slab"
        );
    }
}
