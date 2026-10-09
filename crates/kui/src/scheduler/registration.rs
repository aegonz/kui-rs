//! RAII frame registrations: the handle half of the frame registry.
//!
//! [`SchedulerBinding::on_frame`] and
//! [`MountContext::on_frame`](crate::lifecycle::MountContext::on_frame)
//! return a [`FrameRegistration`]. Handle operations take no scheduler lock;
//! resume and the first out-of-frame cancellation may also signal the
//! `WakeSlot`, whose task notification can take its own internal waiter lock.
//! A handle can be paused, resumed, formatted or dropped from inside any
//! `on_frame` closure, its own included,
//! and from inside any guard the caller holds (STATE-09). Dropping a handle
//! marks its control dead. The closure is owned only by the registry and is
//! freed on the window task by event-driven maintenance (even while idle or
//! occluded), at the end of its current frame, or at binding drop/teardown.
//! The first cancellation outside a frame requests one coalesced maintenance
//! wake; frame-time cancellations ride that frame's final sweep. Captured
//! values always drop outside scheduler locks.
//!
//! A closure that returns [`ControlFlow::Break`] pauses its registration and
//! keeps the closure, so [`FrameRegistration::resume`] restarts the same
//! closure (STATE-04).
//!
//! One logical owner serializes `pause`, `resume` and `resume_at` commands
//! for a registration (controllers use their existing state lock). Commands
//! may race `fire`. Concurrent owners are memory-safe and do not lose wakes:
//! state follows the last command's read-modify-write, but its deadline may
//! come from a concurrent command. `Sync` does not provide owner ordering.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::frame::{Activity, ControlFlow, FrameInfo, Lane, SlotIndex};
use crate::interaction::ElementId;

use super::SchedulerBinding;
use super::frame_registry::ReclaimSignal;

/// Boxed `on_frame` closure.
pub(crate) type FrameCallback = Box<dyn FnMut(&FrameInfo) -> ControlFlow + Send>;

const ACTIVE: u64 = 0;
const PAUSED: u64 = 1;
const DROPPED: u64 = 2;
const STATE_MASK: u64 = 3;
const GENERATION_STEP: u64 = 4;

/// `next_at` encoding: 0 means "due every slot"; `n > 0` means the instant
/// `epoch + (n - 1)` nanoseconds.
const DUE_EVERY_SLOT: u64 = 0;

/// Lock-free owner control. Handles never own the closure, even after the
/// registry has swept the entry or the binding has dropped (STATE-09).
pub(crate) struct RegistrationControl {
    pub(crate) lane: Lane,
    pub(crate) activity: Activity,
    pub(crate) target: Option<ElementId>,
    epoch: Instant,
    reclaim: Arc<ReclaimSignal>,
    /// Low two bits: state; upper 62 bits: owner-command generation.
    control: AtomicU64,
    endless: AtomicBool,
    policy_paused: AtomicBool,
    /// Written only by the window task that fires registrations. Atomics
    /// permit lock-free diagnostic reads from handles on other threads.
    next_at: AtomicU64,
    seen_gen: AtomicU64,
    /// Owner deadline, published by the release part of `control`'s RMW.
    resume_at: AtomicU64,
}

/// Registry-only ownership of user code. Slab and fire snapshots hold these;
/// handles hold only `control`, so user Drop cannot run on a handle's thread.
pub(crate) struct Entry {
    pub(crate) control: Arc<RegistrationControl>,
    pub(crate) body: Mutex<CellBody>,
}

impl Entry {
    pub(crate) fn new(control: Arc<RegistrationControl>, callback: FrameCallback) -> Self {
        Self {
            control,
            body: Mutex::new(CellBody {
                callback,
                last_fire_slot: None,
            }),
        }
    }
}

/// The closure and its last firing: the one per-registration lock `fire`
/// takes each pass (PERF-41).
pub(crate) struct CellBody {
    pub(crate) callback: FrameCallback,
    pub(crate) last_fire_slot: Option<SlotIndex>,
}

impl RegistrationControl {
    pub(crate) fn new(
        lane: Lane,
        activity: Activity,
        target: Option<ElementId>,
        epoch: Instant,
        reclaim: Arc<ReclaimSignal>,
    ) -> Self {
        Self {
            lane,
            activity,
            target,
            epoch,
            reclaim,
            control: AtomicU64::new(ACTIVE),
            endless: AtomicBool::new(false),
            policy_paused: AtomicBool::new(false),
            next_at: AtomicU64::new(DUE_EVERY_SLOT),
            seen_gen: AtomicU64::new(0),
            resume_at: AtomicU64::new(DUE_EVERY_SLOT),
        }
    }

    fn encode(&self, at: Option<Instant>) -> u64 {
        at.map_or(DUE_EVERY_SLOT, |at| {
            let nanos = at.saturating_duration_since(self.epoch).as_nanos();
            u64::try_from(nanos).map_or(u64::MAX, |nanos| nanos.saturating_add(1))
        })
    }

    fn decode(&self, raw: u64) -> Option<Instant> {
        (raw != DUE_EVERY_SLOT).then(|| self.epoch + Duration::from_nanos(raw - 1))
    }

    /// Effective deadline; a command not yet adopted by the window task
    /// takes precedence over the previous call's deadline. `None` means
    /// every slot. Handle Debug may read this concurrently as a diagnostic
    /// snapshot; scheduling uses `active_deadline` to capture activity too.
    pub(crate) fn next_at(&self) -> Option<Instant> {
        self.deadline_for(self.control.load(Ordering::Acquire))
    }

    /// Activity and effective deadline from one control-word snapshot.
    /// `None` is inactive; `Some(None)` is due every slot; `Some(Some(at))`
    /// is parked. A pending owner command supplies the effective deadline.
    #[allow(clippy::option_option)] // Inactive, every-slot, and parked are three distinct states.
    pub(crate) fn active_deadline(&self) -> Option<Option<Instant>> {
        let word = self.control.load(Ordering::Acquire);
        (word & STATE_MASK == ACTIVE).then(|| self.deadline_for(word))
    }

    fn deadline_for(&self, word: u64) -> Option<Instant> {
        let generation = word & !STATE_MASK;
        let raw = if generation != self.seen_gen.load(Ordering::Relaxed) {
            self.resume_at.load(Ordering::Relaxed)
        } else {
            self.next_at.load(Ordering::Relaxed)
        };
        self.decode(raw)
    }

    /// Window-task-only deadline update. Owners publish through `resume_at`.
    pub(crate) fn set_next_at(&self, at: Option<Instant>) {
        self.next_at.store(self.encode(at), Ordering::Relaxed);
    }

    pub(crate) fn is_active(&self) -> bool {
        self.control.load(Ordering::Acquire) & STATE_MASK == ACTIVE
    }

    pub(crate) fn is_dropped(&self) -> bool {
        self.control.load(Ordering::Acquire) & STATE_MASK == DROPPED
    }

    pub(crate) fn is_endless(&self) -> bool {
        self.endless.load(Ordering::Acquire)
    }

    pub(crate) fn is_policy_paused(&self) -> bool {
        self.policy_paused.load(Ordering::Acquire)
    }

    pub(crate) fn set_policy_paused(&self, paused: bool) {
        self.policy_paused.store(paused, Ordering::Release);
    }

    /// Owner request: become active, due at `at` (`None`: the next slot).
    /// Publish the deadline before the generation bump; only the window
    /// task writes `next_at`, so a finishing call cannot erase the command.
    /// A dropped control stays dropped.
    fn request_resume(&self, at: Option<Instant>) {
        let raw = self.encode(at);
        self.resume_at.store(raw, Ordering::Relaxed);
        self.owner_command(ACTIVE);
    }

    fn request_pause(&self) {
        self.owner_command(PAUSED);
    }

    /// Each owner command linearizes at one atomic read-modify-write.
    fn owner_command(&self, state: u64) {
        let _ = self
            .control
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |word| {
                (word & STATE_MASK != DROPPED)
                    .then_some((word.wrapping_add(GENERATION_STEP) & !STATE_MASK) | state)
            });
    }

    pub(crate) fn mark_dropped(&self) {
        let _ = self
            .control
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |word| {
                Some((word & !STATE_MASK) | DROPPED)
            });
    }

    fn set_endless(&self, endless: bool) {
        self.endless.store(endless, Ordering::Release);
    }

    /// Window-task-only command adoption and due check. The single control
    /// load captures activity and generation together. `None` is inactive;
    /// an active registration returns its generation and whether it is due.
    /// The caller may still need to update policy state for a parked cell.
    pub(crate) fn begin_call(&self, now: Instant) -> Option<(u64, bool)> {
        let word = self.control.load(Ordering::Acquire);
        if word & STATE_MASK != ACTIVE {
            return None;
        }
        let generation = word & !STATE_MASK;
        let raw = if generation != self.seen_gen.load(Ordering::Relaxed) {
            let raw = self.resume_at.load(Ordering::Relaxed);
            self.next_at.store(raw, Ordering::Relaxed);
            self.seen_gen.store(generation, Ordering::Relaxed);
            raw
        } else {
            self.next_at.load(Ordering::Relaxed)
        };
        Some((generation, self.decode(raw).is_none_or(|at| at <= now)))
    }

    /// Window-task-only flow application. Break has exactly one CAS.
    /// Deadline flows write only fire-owned state: an owner command during
    /// the call remains pending and wins at the next begin or wake query.
    pub(crate) fn finish_call(&self, flow: ControlFlow, generation: u64) {
        match flow {
            ControlFlow::Break => {
                let _ = self.control.compare_exchange(
                    generation | ACTIVE,
                    generation | PAUSED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            ControlFlow::Continue => self.set_next_at(None),
            ControlFlow::WaitUntil(at) => self.set_next_at(Some(at)),
        }
    }
}

/// A typed frame registration: its closure runs on frames while this handle
/// lives.
///
/// [`SchedulerBinding::on_frame`] and
/// [`MountContext::on_frame`](crate::lifecycle::MountContext::on_frame) create
/// it. Both require a [`Lane`] and an [`Activity`] (ADR-047 rule 2).
#[must_use = "dropping a FrameRegistration unregisters it"]
pub struct FrameRegistration {
    cell: Arc<RegistrationControl>,
    binding: Weak<SchedulerBinding>,
}

impl FrameRegistration {
    pub(crate) fn new(cell: Arc<RegistrationControl>, binding: Weak<SchedulerBinding>) -> Self {
        Self { cell, binding }
    }

    /// Stop firing until `resume`. The closure is kept.
    ///
    /// Serialize `pause`, `resume` and `resume_at` through one logical owner.
    /// Concurrent owners are memory-safe and do not lose wakes: state follows
    /// the last command's RMW, but its deadline may come from a concurrent
    /// command. Commands may race the frame callback.
    pub fn pause(&self) {
        self.cell.request_pause();
    }

    /// Fire again from the next slot, with the same closure (STATE-04).
    ///
    /// Serialize `pause`, `resume` and `resume_at` through one logical owner.
    /// Concurrent owners are memory-safe and do not lose wakes: state follows
    /// the last command's RMW, but its deadline may come from a concurrent
    /// command. Commands may race the frame callback.
    pub fn resume(&self) {
        self.cell.request_resume(None);
        self.wake();
    }

    /// Fire again in the first frame that starts at or after `at`
    /// ([`FrameInfo::now`]), which can be mid-slot.
    ///
    /// Serialize `pause`, `resume` and `resume_at` through one logical owner.
    /// Concurrent owners are memory-safe and do not lose wakes: state follows
    /// the last command's RMW, but its deadline may come from a concurrent
    /// command. Commands may race the frame callback.
    pub fn resume_at(&self, at: Instant) {
        self.cell.request_resume(Some(at));
        self.wake();
    }

    /// Whether the registration fires: it is neither paused nor stopped by
    /// its own `Break`.
    pub fn is_active(&self) -> bool {
        self.cell.is_active()
    }

    /// Whether the window's activity policy holds this registration: an
    /// Ambient one outside the key window, or any one while the window is
    /// occluded. A resting registration's widget draws its rest state, such
    /// as the caret drawn solid (kui-frame `Admission::Paused`).
    pub fn is_resting(&self) -> bool {
        self.cell.is_policy_paused()
    }

    /// Mark a registration that never settles on its own: a spinner, a pulse,
    /// the caret or an autoscroll. Test harnesses do not wait for it
    /// ([`RegistrationStats::endless`](super::RegistrationStats::endless)).
    pub fn endless(self) -> Self {
        self.cell.set_endless(true);
        self
    }

    /// Set or clear the endless mark in place: one atomic store, no lock. An
    /// `AnimationController` keeps one registration for its lifetime, and
    /// each run marks it from its own continuity.
    pub(crate) fn set_endless(&self, endless: bool) {
        self.cell.set_endless(endless);
    }

    fn wake(&self) {
        if let Some(binding) = self.binding.upgrade() {
            binding.wake();
        }
    }
}

impl Drop for FrameRegistration {
    fn drop(&mut self) {
        self.cell.mark_dropped();
        self.cell.reclaim.request();
    }
}

impl fmt::Debug for FrameRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameRegistration")
            .field("lane", &self.cell.lane)
            .field("activity", &self.cell.activity)
            .field("target", &self.cell.target)
            .field("active", &self.cell.is_active())
            .field("endless", &self.cell.is_endless())
            .field("next_at", &self.cell.next_at())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn cell(epoch: Instant) -> Arc<RegistrationControl> {
        Arc::new(RegistrationControl::new(
            Lane::Paint,
            Activity::Essential,
            None,
            epoch,
            Arc::new(ReclaimSignal::new(crate::app::wake::WakeSlot::new())),
        ))
    }

    #[test]
    fn a_new_registration_is_active_and_due_every_slot() {
        let registration = FrameRegistration::new(cell(Instant::now()), Weak::new());
        assert!(registration.is_active());
        assert!(!registration.is_resting());
        assert_eq!(registration.cell.next_at(), None);
    }

    #[test]
    fn active_deadline_reports_activity_and_pending_owner_deadlines() {
        let epoch = Instant::now();
        let cell = cell(epoch);
        assert_eq!(cell.active_deadline(), Some(None));
        let (generation, _) = cell.begin_call(epoch).expect("active");
        let closure_at = epoch + Duration::from_secs(1);
        cell.finish_call(ControlFlow::WaitUntil(closure_at), generation);
        assert_eq!(cell.active_deadline(), Some(Some(closure_at)));

        cell.request_pause();
        assert_eq!(cell.active_deadline(), None);
        let owner_at = epoch + Duration::from_millis(10);
        cell.request_resume(Some(owner_at));
        assert_eq!(cell.active_deadline(), Some(Some(owner_at)));
        cell.finish_call(ControlFlow::WaitUntil(closure_at), generation);
        assert_eq!(cell.active_deadline(), Some(Some(owner_at)));
        cell.request_resume(None);
        assert_eq!(cell.active_deadline(), Some(None));
        cell.mark_dropped();
        assert_eq!(cell.active_deadline(), None);
    }

    #[test]
    fn pause_resume_and_resume_at_keep_the_same_cell() {
        let epoch = Instant::now();
        let registration = FrameRegistration::new(cell(epoch), Weak::new());
        registration.pause();
        assert!(!registration.is_active());
        registration.resume();
        assert!(registration.is_active());
        let at = epoch + Duration::from_millis(500);
        registration.pause();
        registration.resume_at(at);
        assert!(registration.is_active());
        assert_eq!(registration.cell.next_at(), Some(at));
    }

    #[test]
    fn endless_marks_the_cell() {
        let registration = FrameRegistration::new(cell(Instant::now()), Weak::new()).endless();
        assert!(registration.cell.is_endless());
    }

    #[test]
    fn set_endless_follows_the_last_call() {
        let registration = FrameRegistration::new(cell(Instant::now()), Weak::new());
        registration.set_endless(true);
        assert!(registration.cell.is_endless());
        registration.set_endless(false);
        assert!(!registration.cell.is_endless());
    }

    #[test]
    fn a_dropped_cell_cannot_be_resumed() {
        let shared = cell(Instant::now());
        drop(FrameRegistration::new(Arc::clone(&shared), Weak::new()));
        assert!(shared.is_dropped());
        shared.request_resume(None);
        assert!(shared.is_dropped());
    }

    #[test]
    fn break_pauses_wait_until_parks_continue_clears() {
        let epoch = Instant::now();
        let registration = FrameRegistration::new(cell(epoch), Weak::new());
        let at = epoch + Duration::from_millis(100);
        let (generation, due) = registration.cell.begin_call(epoch).expect("active");
        assert!(due);
        registration
            .cell
            .finish_call(ControlFlow::WaitUntil(at), generation);
        assert_eq!(registration.cell.next_at(), Some(at));
        assert!(!registration.cell.begin_call(epoch).expect("active").1);
        let (generation, due) = registration.cell.begin_call(at).expect("active");
        assert!(due);
        registration
            .cell
            .finish_call(ControlFlow::Continue, generation);
        assert_eq!(registration.cell.next_at(), None);
        let (generation, due) = registration.cell.begin_call(at).expect("active");
        assert!(due);
        registration
            .cell
            .finish_call(ControlFlow::Break, generation);
        assert!(!registration.is_active());
    }

    /// An owner that resumes its registration from inside the closure wins
    /// over the closure's own `Break`.
    #[test]
    fn a_resume_during_the_call_wins_over_break() {
        let epoch = Instant::now();
        let registration = FrameRegistration::new(cell(epoch), Weak::new());
        let at = epoch + Duration::from_millis(250);
        let generation = registration
            .cell
            .begin_call(epoch)
            .expect("active registration")
            .0;
        registration.resume_at(at);
        registration
            .cell
            .finish_call(ControlFlow::Break, generation);
        assert!(registration.is_active());
        assert_eq!(registration.cell.next_at(), Some(at));
    }

    /// The owner's last call wins: a pause after a resume in the same call
    /// stands, whatever the closure returns.
    #[test]
    fn a_pause_after_a_resume_during_the_call_stands() {
        let epoch = Instant::now();
        let registration = FrameRegistration::new(cell(epoch), Weak::new());
        let generation = registration
            .cell
            .begin_call(epoch)
            .expect("active registration")
            .0;
        registration.resume_at(epoch + Duration::from_millis(250));
        registration.pause();
        registration
            .cell
            .finish_call(ControlFlow::Continue, generation);
        assert!(!registration.is_active(), "the later pause is not lost");
    }

    /// The handle's final Arc cannot run captured user Drop: the registry
    /// entry remains the sole owner of callback captures after handle Drop.
    #[test]
    fn handle_drop_leaves_callback_destruction_to_the_registry_owner() {
        struct CaptureDrop(Arc<Mutex<Option<thread::ThreadId>>>);
        impl Drop for CaptureDrop {
            fn drop(&mut self) {
                *self.0.lock() = Some(thread::current().id());
            }
        }
        let dropped_on = Arc::new(Mutex::new(None));
        let capture = CaptureDrop(Arc::clone(&dropped_on));
        let shared = cell(Instant::now());
        let registration = FrameRegistration::new(Arc::clone(&shared), Weak::new());
        let entry = Entry::new(
            Arc::clone(&shared),
            Box::new(move |_| {
                let _keep_capture_alive = &capture;
                ControlFlow::Continue
            }),
        );
        let worker = thread::spawn(move || {
            let text = format!("{registration:?}");
            drop(registration);
            text
        });
        let text = worker.join().expect("owner thread");
        assert!(text.contains("FrameRegistration"), "{text}");
        assert!(text.contains("active: true"), "{text}");
        assert!(shared.is_dropped());
        assert_eq!(*dropped_on.lock(), None, "handle Drop kept captures alive");
        drop(entry);
        assert_eq!(*dropped_on.lock(), Some(thread::current().id()));
    }

    #[test]
    fn owner_deadline_during_wait_until_is_adopted_by_the_next_begin() {
        let epoch = Instant::now();
        let cell = cell(epoch);
        let (generation, due) = cell.begin_call(epoch).expect("active");
        assert!(due);
        let owner_at = epoch + Duration::from_millis(10);
        let far = epoch + Duration::from_secs(1);
        cell.request_resume(Some(owner_at));
        cell.finish_call(ControlFlow::WaitUntil(far), generation);
        assert_eq!(cell.decode(cell.next_at.load(Ordering::Relaxed)), Some(far));
        assert_eq!(cell.next_at(), Some(owner_at), "wake uses pending command");
        let (new_generation, due) = cell.begin_call(owner_at).expect("active");
        assert_ne!(generation, new_generation);
        assert!(due, "adopt before comparing against the closure's deadline");
        assert_eq!(
            cell.decode(cell.next_at.load(Ordering::Relaxed)),
            Some(owner_at)
        );
    }

    #[test]
    fn owner_pause_during_continue_remains_paused() {
        let epoch = Instant::now();
        let cell = cell(epoch);
        let (generation, _) = cell.begin_call(epoch).expect("active");
        cell.request_pause();
        cell.finish_call(ControlFlow::Continue, generation);
        assert_eq!(cell.begin_call(epoch), None);
        assert!(!cell.is_active());
    }

    #[test]
    fn pending_owner_command_is_adopted_before_the_due_check() {
        let epoch = Instant::now();
        let cell = cell(epoch);
        cell.set_next_at(Some(epoch + Duration::from_secs(1)));
        cell.request_resume(None);
        assert!(cell.begin_call(epoch).expect("active").1);
        assert_eq!(cell.next_at(), None);

        let owner_at = epoch + Duration::from_millis(10);
        cell.request_resume(Some(owner_at));
        assert!(!cell.begin_call(epoch).expect("active").1);
        assert_eq!(
            cell.decode(cell.next_at.load(Ordering::Relaxed)),
            Some(owner_at)
        );
        let (generation, due) = cell.begin_call(owner_at).expect("active");
        assert!(due);
        let closure_at = epoch + Duration::from_millis(20);
        cell.finish_call(ControlFlow::WaitUntil(closure_at), generation);
        assert_eq!(
            cell.next_at(),
            Some(closure_at),
            "adopted command is consumed"
        );
    }

    #[test]
    fn k1_1_owner_commands_during_a_call_take_precedence() {
        let epoch = Instant::now();
        let cell = cell(epoch);
        let generation = cell.begin_call(epoch).expect("active registration").0;
        cell.request_resume(None);
        cell.request_pause();
        cell.finish_call(ControlFlow::Break, generation);
        assert!(!cell.is_active());
        cell.request_resume(None);
        let generation = cell.begin_call(epoch).expect("active registration").0;
        cell.request_resume(None);
        cell.finish_call(ControlFlow::Break, generation);
        assert!(cell.is_active());
        let generation = cell.begin_call(epoch).expect("active registration").0;
        cell.request_resume(Some(epoch + Duration::from_millis(10)));
        let newest = epoch + Duration::from_millis(20);
        cell.request_resume(Some(newest));
        cell.finish_call(
            ControlFlow::WaitUntil(epoch + Duration::from_secs(1)),
            generation,
        );
        assert_eq!(cell.next_at(), Some(newest));
    }

    #[test]
    fn k1_1_the_last_owner_command_wins_against_a_finishing_call() {
        use std::sync::atomic::AtomicUsize;

        const ROUNDS: usize = 1_000_000;
        fn wait(counter: &AtomicUsize, round: usize) {
            let mut spins = 0;
            while counter.load(Ordering::Acquire) != round {
                if spins < 1024 {
                    std::hint::spin_loop();
                    spins += 1;
                } else {
                    thread::yield_now();
                }
            }
        }
        fn jitter(rng: &mut u64) {
            *rng ^= *rng << 13;
            *rng ^= *rng >> 7;
            *rng ^= *rng << 17;
            for _ in 0..(*rng & 31) {
                std::hint::spin_loop();
            }
        }

        let epoch = Instant::now();
        let cell = cell(epoch);
        let start = AtomicUsize::new(0);
        let begun = AtomicUsize::new(0);
        let go = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let mismatches = thread::scope(|scope| {
            scope.spawn(|| {
                let mut rng = 0x9E37_79B9_7F4A_7C15;
                for round in 1..=ROUNDS {
                    wait(&go, round);
                    jitter(&mut rng);
                    cell.request_resume(Some(epoch + Duration::from_nanos(round as u64)));
                    done.fetch_add(1, Ordering::AcqRel);
                }
            });
            scope.spawn(|| {
                let mut rng = 0xD1B5_4A32_D192_ED03;
                for round in 1..=ROUNDS {
                    wait(&start, round);
                    let (generation, due) = cell
                        .begin_call(epoch + Duration::from_secs(2))
                        .expect("active registration");
                    assert!(due);
                    begun.store(round, Ordering::Release);
                    wait(&go, round);
                    jitter(&mut rng);
                    cell.finish_call(
                        ControlFlow::WaitUntil(epoch + Duration::from_secs(1)),
                        generation,
                    );
                    done.fetch_add(1, Ordering::AcqRel);
                }
            });
            let mut mismatches = 0;
            for round in 1..=ROUNDS {
                start.store(round, Ordering::Release);
                wait(&begun, round);
                go.store(round, Ordering::Release);
                wait(&done, 2 * round);
                let newest = epoch + Duration::from_nanos(round as u64);
                mismatches += usize::from(cell.next_at() != Some(newest));
            }
            mismatches
        });
        assert_eq!(
            mismatches, 0,
            "the closure overwrote the owner's last command in {ROUNDS} spin-aligned rounds"
        );
    }

    #[test]
    fn k1_1_each_owner_command_invalidates_the_call_generation() {
        let epoch = Instant::now();
        let cell = cell(epoch);
        let first = cell.begin_call(epoch).expect("active registration").0;
        cell.request_resume(None);
        let resumed = cell.begin_call(epoch).expect("active registration").0;
        assert_ne!(first, resumed, "resume must invalidate an in-flight Break");
        cell.request_pause();
        let paused = cell.control.load(Ordering::Acquire) & !STATE_MASK;
        assert_eq!(cell.begin_call(epoch), None);
        assert_ne!(resumed, paused, "pause must invalidate an in-flight Break");
        cell.request_resume(Some(epoch + Duration::from_millis(20)));
        assert_ne!(
            paused,
            cell.begin_call(epoch).expect("active registration").0,
            "resume_at is also an owner command"
        );
    }
}
