//! The per-window registry of typed frame registrations (KUI v2, ADR-047
//! rule 2).
//!
//! `fire` runs every due registration once per produce attempt and reports
//! what fired, which is the slot's demand. Each pass takes a fixed number of
//! registry locks, however many registrations there are: the slab (to
//! snapshot the cells, then to sweep the dropped ones), the reused snapshot
//! and graveyard buffers, and the requested layout targets. It then takes one
//! lock per due registration (its body). It allocates nothing once the
//! buffers have grown (PERF-41). Closures run with no scheduler lock held
//! except their own body's, so a closure may register, pause, resume or drop
//! any registration, itself included. Dropped registrations are freed after
//! the pass, outside every lock (STATE-09).

use std::mem;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use kui_frame::{ActivityPolicy, Admission};
use parking_lot::Mutex;

use crate::frame::{Activity, ActivityState, FrameDemand, FrameInfo, Lane};
#[cfg(test)]
use crate::frame::{FrameKind, SlotIndex};
use crate::interaction::ElementId;

use super::registration::{FrameCallback, RegistrationCell};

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
        kind,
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

/// The registration slab plus the per-slot lane requests.
pub(crate) struct FrameRegistry {
    epoch: Instant,
    policy: ActivityPolicy,
    cells: Mutex<Vec<Arc<RegistrationCell>>>,
    /// Reused snapshot buffer for `fire`.
    scratch: Mutex<Vec<Arc<RegistrationCell>>>,
    /// Reused buffer that carries dropped cells out of the slab lock.
    graveyard: Mutex<Vec<Arc<RegistrationCell>>>,
    requested: AtomicU8,
    requested_layout: Mutex<Vec<ElementId>>,
    #[cfg(test)]
    body_locks: AtomicUsize,
}

impl FrameRegistry {
    pub(crate) fn new(epoch: Instant) -> Self {
        Self {
            epoch,
            policy: ActivityPolicy::o1(),
            cells: Mutex::new(Vec::new()),
            scratch: Mutex::new(Vec::new()),
            graveyard: Mutex::new(Vec::new()),
            requested: AtomicU8::new(0),
            requested_layout: Mutex::new(Vec::new()),
            #[cfg(test)]
            body_locks: AtomicUsize::new(0),
        }
    }

    pub(crate) fn register(
        &self,
        lane: Lane,
        activity: Activity,
        target: Option<ElementId>,
        callback: FrameCallback,
    ) -> Arc<RegistrationCell> {
        let cell = Arc::new(RegistrationCell::new(
            lane, activity, target, self.epoch, callback,
        ));
        self.cells.lock().push(Arc::clone(&cell));
        cell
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
        // Drain the bits and the layout targets under the targets lock, so a
        // concurrent `request_layout` lands wholly in this slot or the next.
        let requested = {
            let mut targets = self.requested_layout.lock();
            let requested = self.requested.swap(0, Ordering::AcqRel);
            out.layout_targets.append(&mut targets);
            requested
        };
        out.lanes = out.lanes.union(lanes_of(requested));

        let mut scratch = mem::take(&mut *self.scratch.lock());
        scratch.extend(self.cells.lock().iter().cloned());
        let mut active = 0;
        for cell in &scratch {
            if cell.is_active() {
                active += 1;
                self.fire_cell(cell, info, activity, out);
            }
        }
        scratch.clear();
        *self.scratch.lock() = scratch;
        self.sweep();
        active
    }

    fn fire_cell(
        &self,
        cell: &RegistrationCell,
        info: &FrameInfo,
        activity: &ActivityState,
        out: &mut FiredDemand,
    ) {
        // The policy's pause reads only the activity state, so it is decided
        // before the due check, with no lock. Entering the pause repaints an
        // Ambient target once so it draws its rest state (kui-frame
        // `Admission::Paused`); the closure does not run. Leaving the pause
        // resumes the registration at its own `next_at`.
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
            return;
        }
        cell.set_policy_paused(false);
        // A parked registration is due once the frame has started: a
        // deadline inside the slot, after V(k), fires in the frame that
        // starts at or after it (the deadline's own wake, a pointer event,
        // L(k)), not in the next slot's.
        if cell.next_at().is_some_and(|at| at > info.now) {
            return;
        }
        let mut body = cell.body.lock();
        #[cfg(test)]
        self.body_locks.fetch_add(1, Ordering::Relaxed);
        // The ambient rate cap needs the last firing. It counts slot starts,
        // not frame starts, so a capped pulse keeps its whole-slot cadence.
        if let Admission::At(at) =
            self.policy
                .admit(cell.activity, activity, body.last_fire, info.begin)
            && at > info.begin
        {
            cell.set_next_at(Some(at));
            return;
        }
        cell.begin_call();
        let flow = (body.callback)(info);
        body.last_fire = Some(info.begin);
        drop(body);
        cell.finish_call(flow);
        crate::metrics::metrics().inc_animator_tick();
        out.lanes.insert(cell.lane);
        if let Some(id) = cell.target {
            out.push_target(cell.lane, id);
        }
    }

    /// Free dropped registrations. Their closures drop here, after every
    /// scheduler lock is released (STATE-09).
    fn sweep(&self) {
        let mut graveyard = mem::take(&mut *self.graveyard.lock());
        self.cells.lock().retain(|cell| {
            if cell.is_dropped() {
                graveyard.push(Arc::clone(cell));
                false
            } else {
                true
            }
        });
        graveyard.clear();
        *self.graveyard.lock() = graveyard;
    }

    /// The earliest instant a registration or request needs a frame. It is
    /// `due_now` for registrations due every slot and for pending requests.
    /// Paused and policy-paused registrations never wake the host.
    pub(crate) fn next_wake(&self, due_now: Instant) -> Option<Instant> {
        let earliest = self.next_registration_wake(due_now);
        if self.has_requests() {
            Some(earliest.map_or(due_now, |at| at.min(due_now)))
        } else {
            earliest
        }
    }

    /// The earliest instant an active registration needs a frame: `due_now`
    /// for one due every slot, its deadline for a parked one. Lane requests
    /// are left out. Paused and policy-paused registrations never wake the
    /// host.
    pub(crate) fn next_registration_wake(&self, due_now: Instant) -> Option<Instant> {
        let cells = self.cells.lock();
        cells
            .iter()
            .filter(|cell| cell.is_active() && !cell.is_policy_paused())
            .map(|cell| cell.next_at().unwrap_or(due_now))
            .min()
    }

    /// Cells in the slab, dropped ones not yet swept included.
    #[cfg(test)]
    pub(crate) fn cell_count(&self) -> usize {
        self.cells.lock().len()
    }

    /// The registrations by what they do next, as seen from `due_now`.
    pub(crate) fn stats(&self, due_now: Instant) -> RegistrationStats {
        let mut stats = RegistrationStats::default();
        let cells = self.cells.lock();
        for cell in cells.iter() {
            if cell.is_dropped() {
                continue;
            }
            if !cell.is_active() || cell.is_policy_paused() {
                stats.paused += 1;
                continue;
            }
            if cell.next_at().is_some_and(|at| at > due_now) {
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::sync::{Weak, mpsc};
    use std::thread;

    use super::*;
    use crate::frame::{ControlFlow, FOREGROUND};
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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

    /// F-1: a parked registration is due once the frame has started
    /// (`FrameInfo::now`), not only once its slot has (`begin`). A frame 3 ms
    /// into its slot fires the registration due 3 ms in, and leaves the one
    /// due 4 ms in parked for a later frame.
    #[test]
    fn a_deadline_inside_the_slot_fires_once_the_frame_has_started() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0);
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
        assert_eq!(registry.next_registration_wake(begin), Some(at(4)));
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
        let registry = FrameRegistry::new(t0);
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
            ..info(t0 + PERIOD * 3)
        };
        registry.fire(&frame, &FOREGROUND, &mut out);
        assert_eq!(seen.load(Ordering::Relaxed), 1, "capped by slot 3's start");
        registry.fire(&info(t0 + PERIOD * 4), &FOREGROUND, &mut out);
        assert_eq!(seen.load(Ordering::Relaxed), 2, "slot 4 fires it");
    }

    /// STATE-04: a registration stopped by its own `Break` restarts with the
    /// same closure.
    #[test]
    fn break_pauses_and_resume_restarts_the_same_closure() {
        let t0 = Instant::now();
        let registry = FrameRegistry::new(t0);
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
        let registry = Arc::new(FrameRegistry::new(t0));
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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
        let registry = FrameRegistry::new(t0);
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
        let registry = Arc::new(FrameRegistry::new(t0));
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
        let registry = FrameRegistry::new(t0);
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
}
