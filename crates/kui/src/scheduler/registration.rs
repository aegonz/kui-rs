//! RAII frame registrations: the handle half of the frame registry.
//!
//! [`SchedulerBinding::on_frame`] and
//! [`MountContext::on_frame`](crate::lifecycle::MountContext::on_frame)
//! return a [`FrameRegistration`]. Every handle operation is a few atomic
//! stores and never takes a lock. A handle can therefore be paused, resumed,
//! formatted or dropped from inside any `on_frame` closure, its own included,
//! and from inside any guard the caller holds (STATE-09). Dropping a handle
//! marks its cell dead. The registry frees the closure at the end of the next
//! `fire`, once every scheduler lock is released. No `fire` follows a
//! window's teardown, so a closure must not own its window's binding: the
//! binding would own itself through the registry and leak.
//!
//! A closure that returns [`ControlFlow::Break`] pauses its registration and
//! keeps the closure, so [`FrameRegistration::resume`] restarts the same
//! closure (STATE-04).

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::frame::{Activity, ControlFlow, FrameInfo, Lane};
use crate::interaction::ElementId;

use super::SchedulerBinding;

/// Boxed `on_frame` closure.
pub(crate) type FrameCallback = Box<dyn FnMut(&FrameInfo) -> ControlFlow + Send>;

const ACTIVE: u8 = 0;
const PAUSED: u8 = 1;
const DROPPED: u8 = 2;

/// `next_at` encoding: 0 means "due every slot"; `n > 0` means the instant
/// `epoch + (n - 1)` nanoseconds.
const DUE_EVERY_SLOT: u64 = 0;

/// Registry-side state of one registration, shared by the handle and the
/// registry. Only [`CellBody`] sits behind a lock, and only `fire` takes it.
pub(crate) struct RegistrationCell {
    pub(crate) lane: Lane,
    pub(crate) activity: Activity,
    pub(crate) target: Option<ElementId>,
    epoch: Instant,
    state: AtomicU8,
    endless: AtomicBool,
    policy_paused: AtomicBool,
    next_at: AtomicU64,
    resumed: AtomicBool,
    resume_at: AtomicU64,
    pub(crate) body: Mutex<CellBody>,
}

/// The closure and its last firing: the one per-registration lock `fire`
/// takes each pass (PERF-41).
pub(crate) struct CellBody {
    pub(crate) callback: FrameCallback,
    pub(crate) last_fire: Option<Instant>,
}

impl RegistrationCell {
    pub(crate) fn new(
        lane: Lane,
        activity: Activity,
        target: Option<ElementId>,
        epoch: Instant,
        callback: FrameCallback,
    ) -> Self {
        Self {
            lane,
            activity,
            target,
            epoch,
            state: AtomicU8::new(ACTIVE),
            endless: AtomicBool::new(false),
            policy_paused: AtomicBool::new(false),
            next_at: AtomicU64::new(DUE_EVERY_SLOT),
            resumed: AtomicBool::new(false),
            resume_at: AtomicU64::new(DUE_EVERY_SLOT),
            body: Mutex::new(CellBody {
                callback,
                last_fire: None,
            }),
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

    /// When the registration may fire next; `None` means every slot.
    pub(crate) fn next_at(&self) -> Option<Instant> {
        self.decode(self.next_at.load(Ordering::Acquire))
    }

    pub(crate) fn set_next_at(&self, at: Option<Instant>) {
        self.next_at.store(self.encode(at), Ordering::Release);
    }

    pub(crate) fn is_active(&self) -> bool {
        self.state.load(Ordering::Acquire) == ACTIVE
    }

    pub(crate) fn is_dropped(&self) -> bool {
        self.state.load(Ordering::Acquire) == DROPPED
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
    /// A dropped cell stays dropped.
    fn request_resume(&self, at: Option<Instant>) {
        let raw = self.encode(at);
        self.resume_at.store(raw, Ordering::Release);
        self.next_at.store(raw, Ordering::Release);
        self.resumed.store(true, Ordering::Release);
        let _ = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state != DROPPED).then_some(ACTIVE)
            });
    }

    /// Owner request: stop firing. It withdraws a resume made earlier in the
    /// same call, so the owner's last call wins. `resumed` is cleared before
    /// the state changes: a `finish_call` that runs in between then sees no
    /// resume to restore.
    fn request_pause(&self) {
        self.resumed.store(false, Ordering::Release);
        self.pause();
    }

    fn pause(&self) {
        let _ = self
            .state
            .compare_exchange(ACTIVE, PAUSED, Ordering::AcqRel, Ordering::Acquire);
    }

    fn mark_dropped(&self) {
        self.state.store(DROPPED, Ordering::Release);
    }

    fn set_endless(&self, endless: bool) {
        self.endless.store(endless, Ordering::Release);
    }

    /// `fire`: open the call window in which an owner's resume wins.
    pub(crate) fn begin_call(&self) {
        self.resumed.store(false, Ordering::Release);
    }

    /// `fire`: apply the closure's flow. If the owner's last call during the
    /// call was a resume, the owner's request stands instead.
    pub(crate) fn finish_call(&self, flow: ControlFlow) {
        match flow {
            ControlFlow::Continue => self.set_next_at(None),
            ControlFlow::WaitUntil(at) => self.set_next_at(Some(at)),
            // Not `request_pause`: the closure's own Break must not withdraw
            // an owner's resume.
            ControlFlow::Break => self.pause(),
        }
        if self.resumed.swap(false, Ordering::AcqRel) {
            self.next_at
                .store(self.resume_at.load(Ordering::Acquire), Ordering::Release);
            let _ =
                self.state
                    .compare_exchange(PAUSED, ACTIVE, Ordering::AcqRel, Ordering::Acquire);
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
    cell: Arc<RegistrationCell>,
    binding: Weak<SchedulerBinding>,
}

impl FrameRegistration {
    pub(crate) fn new(cell: Arc<RegistrationCell>, binding: Weak<SchedulerBinding>) -> Self {
        Self { cell, binding }
    }

    /// Stop firing until `resume`. The closure is kept.
    pub fn pause(&self) {
        self.cell.request_pause();
    }

    /// Fire again from the next slot, with the same closure (STATE-04).
    pub fn resume(&self) {
        self.cell.request_resume(None);
        self.wake();
    }

    /// Fire again in the first frame that starts at or after `at`
    /// ([`FrameInfo::now`]), which can be mid-slot.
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
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    fn cell(epoch: Instant) -> Arc<RegistrationCell> {
        Arc::new(RegistrationCell::new(
            Lane::Paint,
            Activity::Essential,
            None,
            epoch,
            Box::new(|_| ControlFlow::Continue),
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
        registration.cell.begin_call();
        registration.cell.finish_call(ControlFlow::WaitUntil(at));
        assert_eq!(registration.cell.next_at(), Some(at));
        registration.cell.begin_call();
        registration.cell.finish_call(ControlFlow::Continue);
        assert_eq!(registration.cell.next_at(), None);
        registration.cell.begin_call();
        registration.cell.finish_call(ControlFlow::Break);
        assert!(!registration.is_active());
    }

    /// An owner that resumes its registration from inside the closure wins
    /// over the closure's own `Break`.
    #[test]
    fn a_resume_during_the_call_wins_over_break() {
        let epoch = Instant::now();
        let registration = FrameRegistration::new(cell(epoch), Weak::new());
        let at = epoch + Duration::from_millis(250);
        registration.cell.begin_call();
        registration.resume_at(at);
        registration.cell.finish_call(ControlFlow::Break);
        assert!(registration.is_active());
        assert_eq!(registration.cell.next_at(), Some(at));
    }

    /// The owner's last call wins: a pause after a resume in the same call
    /// stands, whatever the closure returns.
    #[test]
    fn a_pause_after_a_resume_during_the_call_stands() {
        let epoch = Instant::now();
        let registration = FrameRegistration::new(cell(epoch), Weak::new());
        registration.cell.begin_call();
        registration.resume_at(epoch + Duration::from_millis(250));
        registration.pause();
        registration.cell.finish_call(ControlFlow::Continue);
        assert!(!registration.is_active(), "the later pause is not lost");
    }

    /// STATE-09: Debug and Drop take no lock, so both complete while the
    /// registration's body is locked, as it is during its own firing.
    #[test]
    fn debug_and_drop_complete_while_the_body_is_locked() {
        let shared = cell(Instant::now());
        let registration = FrameRegistration::new(Arc::clone(&shared), Weak::new());
        let _body = shared.body.lock();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let text = format!("{registration:?}");
            drop(registration);
            tx.send(text).expect("receiver alive");
        });
        let text = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Debug and Drop must not wait on the body lock");
        worker.join().expect("worker thread");
        assert!(text.contains("FrameRegistration"), "{text}");
        assert!(text.contains("active: true"), "{text}");
        assert!(shared.is_dropped());
    }
}
