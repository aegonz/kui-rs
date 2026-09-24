//! The coordination runtime: one `FeatureSession` per live feature instance.
//!
//! The crate-internal API here is driven by the registry
//! (`FeatureRegistry`/`Participant`).

use std::collections::VecDeque;
use std::sync::Arc;

use kui::state::Observable;
use parking_lot::Mutex;
use smallvec::SmallVec;

use crate::feature::{Cx, Feature, SharedState};
use crate::scope::ScopeKey;

/// Max events processed per turn before a suspected feedback loop is halted.
pub(crate) const CASCADE_BUDGET: i32 = 32;

/// Max effects buffered for a role with no participant (audit J8b).
///
/// Effects routed to an absent role are held for a late joiner. Without a
/// cap, a producer emitting to a role that never joins grows the buffer
/// unboundedly; at the cap the OLDEST effect is dropped (with a warning)
/// so a late joiner sees the newest history.
pub(crate) const PENDING_EFFECTS_CAP: usize = 64;

/// A type-erased effect handler for one participant.
///
/// # Warning
///
/// A sink closure must NOT capture an `Arc<FeatureSession<F>>`: that forms a
/// reference cycle (`FeatureSession` → `Inner` → `participants` → `sink` →
/// `Arc<FeatureSession>`) which the session can never free, leaking it. Capture
/// a [`Weak`](std::sync::Weak) instead and `upgrade()` it when the sink fires.
pub(crate) type EffectSink<F> = Arc<dyn Fn(&<F as Feature>::Effect) + Send + Sync>;

pub(crate) struct ParticipantEntry<F: Feature> {
    pub(crate) pid: u64,
    pub(crate) role: F::Role,
    pub(crate) sink: EffectSink<F>,
}

struct Inner<F: Feature> {
    queue: VecDeque<F::Event>,
    draining: bool,
    participants: SmallVec<[ParticipantEntry<F>; 4]>,
    pending_effects: SmallVec<[(F::Role, F::Effect); 4]>,
    next_pid: u64,
}

/// One live feature instance: the FSM state, the shared surface, and participants.
pub struct FeatureSession<F: Feature> {
    pub(crate) scope: ScopeKey,
    pub(crate) state: Observable<F::State>,
    pub(crate) shared: F::Shared,
    inner: Mutex<Inner<F>>,
}

/// Resets `draining` on drop so a panicking `reduce`/sink can't freeze the session.
///
/// `drain()` flips `draining = true` (in `send`) before doing any work; if
/// `F::reduce` or a participant sink panics, the stack unwinds without running
/// the normal `draining = false` resets (parking_lot does not poison), which
/// would leave the session permanently stuck enqueuing without ever draining.
///
/// The guard is a PANIC-ONLY net (audit J8a): both normal exits (queue
/// empty, cascade budget exceeded) clear `draining` inside the same
/// critical section that decided to exit, then disarm the guard. If the
/// flag were cleared only here, a `send` racing the gap between the
/// exit decision (lock released) and this drop (second lock) would
/// observe `draining == true`, return, and strand its event in the
/// queue until an unrelated future send.
///
/// `Drop` re-locks the inner mutex, so the guard must only run while no inner
/// lock is held. That holds here: all inner-lock scopes in `drain()` are short
/// and dropped before any `return`/unwind reaches the guard.
struct DrainGuard<'a, F: Feature> {
    inner: &'a Mutex<Inner<F>>,
    /// `false` once a normal exit already cleared `draining` in its own
    /// critical section.
    armed: bool,
}

impl<F: Feature> Drop for DrainGuard<'_, F> {
    fn drop(&mut self) {
        if self.armed {
            self.inner.lock().draining = false;
        }
    }
}

impl<F: Feature> FeatureSession<F> {
    pub(crate) fn new(scope: ScopeKey) -> Self {
        Self {
            scope,
            state: Observable::new(F::initial(scope)),
            shared: F::Shared::new(),
            inner: Mutex::new(Inner {
                queue: VecDeque::new(),
                draining: false,
                participants: SmallVec::new(),
                pending_effects: SmallVec::new(),
                next_pid: 0,
            }),
        }
    }

    /// Read the current state without subscribing.
    ///
    /// Test-only convenience: production callers read the `state` field
    /// (`Observable`) directly via `Participant::state`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn state_now(&self) -> F::State {
        self.state.peek()
    }

    /// The shared-state surface.
    ///
    /// High-frequency producers publish into its observables directly (the hot
    /// path); this never touches `reduce` or the event queue.
    #[inline]
    pub fn shared(&self) -> &F::Shared {
        &self.shared
    }

    /// Enqueue an event; run the drain loop unless one is already in progress.
    pub(crate) fn send(&self, event: F::Event) {
        {
            let mut g = self.inner.lock();
            g.queue.push_back(event);
            if g.draining {
                return;
            }
            g.draining = true;
        }
        self.drain();
    }

    fn drain(&self) {
        // Panic-only net: resets `draining` if `reduce`/a sink unwinds.
        // Normal exits clear the flag in their own critical sections
        // below and disarm this guard (audit J8a).
        let mut reset = DrainGuard {
            inner: &self.inner,
            armed: true,
        };
        let mut budget = CASCADE_BUDGET;
        loop {
            let popped = {
                let mut g = self.inner.lock();
                let popped = g.queue.pop_front();
                if popped.is_none() {
                    // Clear `draining` in the SAME critical section that
                    // observed the empty queue: a racing send now either
                    // lands its event before this check (we pop it) or
                    // observes `draining == false` and drains itself.
                    g.draining = false;
                    reset.armed = false;
                }
                popped
            };
            let Some(event) = popped else {
                return;
            };

            if budget <= 0 {
                let dropped = {
                    let mut g = self.inner.lock();
                    // +1 counts the event already popped this iteration (the one that tripped the budget).
                    let dropped = g.queue.len() + 1;
                    g.queue.clear();
                    // Same-critical-section clear as the empty exit: the
                    // queue is empty once we release this lock, so the
                    // drain must already be over for racing senders.
                    g.draining = false;
                    reset.armed = false;
                    dropped
                };
                tracing::error!(
                    feature = std::any::type_name::<F>(),
                    dropped,
                    "coordination cascade budget exceeded — suspected feedback loop; turn halted"
                );
                return;
            }
            budget -= 1;

            let present: SmallVec<[F::Role; 4]> = {
                let g = self.inner.lock();
                g.participants.iter().map(|p| p.role).collect()
            };
            let state = self.state.peek();
            let cx = Cx {
                scope: self.scope,
                present: &present,
                shared: &self.shared,
            };
            let outcome = F::reduce(&state, &event, &cx);

            if let Some(next) = outcome.next {
                if F::required_roles(&next).iter().all(|r| present.contains(r)) {
                    self.state.set(next);
                } else {
                    tracing::debug!(
                        feature = std::any::type_name::<F>(),
                        "transition rejected: required role(s) absent"
                    );
                }
            }

            for (role, effect) in outcome.effects {
                self.route_effect(role, effect);
            }
        }
    }

    /// Deliver `effect` to every participant holding `role`; buffer it if none.
    fn route_effect(&self, role: F::Role, effect: F::Effect) {
        let sinks: SmallVec<[EffectSink<F>; 4]> = {
            let g = self.inner.lock();
            g.participants
                .iter()
                .filter(|p| p.role == role)
                .map(|p| p.sink.clone())
                .collect()
        };
        if sinks.is_empty() {
            let dropped_oldest = {
                let mut g = self.inner.lock();
                let overflow = g.pending_effects.len() >= PENDING_EFFECTS_CAP;
                if overflow {
                    // Drop-oldest: a late joiner wants the newest history.
                    g.pending_effects.remove(0);
                }
                g.pending_effects.push((role, effect));
                overflow
            };
            if dropped_oldest {
                tracing::warn!(
                    feature = std::any::type_name::<F>(),
                    cap = PENDING_EFFECTS_CAP,
                    "absent-role effect buffer full — dropped the oldest effect"
                );
            }
            return;
        }
        for sink in &sinks {
            sink(&effect);
        }
    }

    pub(crate) fn add_participant(&self, role: F::Role, sink: EffectSink<F>) -> u64 {
        let pid = {
            let mut g = self.inner.lock();
            let pid = g.next_pid;
            g.next_pid += 1;
            g.participants.push(ParticipantEntry {
                pid,
                role,
                sink: sink.clone(),
            });
            pid
        };
        let mut flushed: SmallVec<[F::Effect; 4]> = SmallVec::new();
        {
            let mut g = self.inner.lock();
            let taken = std::mem::take(&mut g.pending_effects);
            for (r, e) in taken {
                if r == role {
                    flushed.push(e);
                } else {
                    g.pending_effects.push((r, e));
                }
            }
        }
        for e in &flushed {
            sink(e);
        }
        pid
    }

    pub(crate) fn remove_participant(&self, pid: u64) {
        let removed = {
            let mut g = self.inner.lock();
            g.participants
                .iter()
                .position(|p| p.pid == pid)
                .map(|i| g.participants.remove(i))
        };
        if removed.is_none() {
            return;
        }
        let present: SmallVec<[F::Role; 4]> = {
            let g = self.inner.lock();
            g.participants.iter().map(|p| p.role).collect()
        };
        let state = self.state.peek();
        if !F::required_roles(&state)
            .iter()
            .all(|r| present.contains(r))
        {
            self.state.set(F::initial(self.scope));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::test_support::{
        Looper, LooperRole, Switch, SwitchEffect, SwitchEvent, SwitchRole, SwitchState,
    };

    fn noop_sink<F: Feature>() -> EffectSink<F> {
        Arc::new(|_e: &F::Effect| {})
    }

    #[test]
    fn transition_updates_state_when_required_roles_present() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        assert_eq!(s.state_now(), SwitchState::Off);
        s.send(SwitchEvent::TurnOn);
        assert_eq!(s.state_now(), SwitchState::On);
    }

    #[test]
    fn transition_rejected_when_required_role_absent() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.send(SwitchEvent::TurnOn);
        assert_eq!(
            s.state_now(),
            SwitchState::Off,
            "guard blocked the transition"
        );
    }

    #[test]
    fn illegal_event_is_a_noop() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        s.send(SwitchEvent::TurnOff);
        assert_eq!(s.state_now(), SwitchState::Off);
    }

    #[test]
    fn effects_route_to_role_sink() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        let seen = Arc::new(AtomicU32::new(0));
        let seen2 = seen.clone();
        s.add_participant(
            SwitchRole::Observer,
            Arc::new(move |e: &SwitchEffect| {
                if *e == SwitchEffect::Notify(true) {
                    seen2.fetch_add(1, Ordering::SeqCst);
                }
            }),
        );
        s.send(SwitchEvent::TurnOn);
        assert_eq!(
            seen.load(Ordering::SeqCst),
            1,
            "Observer sink received Notify(true)"
        );
    }

    #[test]
    fn run_to_completion_processes_reentrant_sends_after_current_event() {
        let s = Arc::new(FeatureSession::<Looper>::new(ScopeKey::from_raw(1)));
        let s_for_sink = Arc::downgrade(&s);
        s.add_participant(
            LooperRole::Echo,
            Arc::new(move |_e| {
                if let Some(sess) = s_for_sink.upgrade() {
                    sess.send(crate::test_support::LooperEvent);
                }
            }),
        );
        s.send(crate::test_support::LooperEvent);
        assert_eq!(s.state_now().ticks, CASCADE_BUDGET as u32);
    }

    #[test]
    fn losing_required_role_reverts_to_initial() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        let pid = s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        s.send(SwitchEvent::TurnOn);
        assert_eq!(s.state_now(), SwitchState::On);
        s.remove_participant(pid);
        assert_eq!(
            s.state_now(),
            SwitchState::Off,
            "reverted to initial after required role left"
        );
    }

    #[test]
    fn effect_buffered_for_absent_role_then_flushed_on_join() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        s.send(SwitchEvent::TurnOn);
        let seen: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
        let seen2 = seen.clone();
        s.add_participant(
            SwitchRole::Observer,
            Arc::new(move |_e: &SwitchEffect| {
                seen2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(
            seen.load(Ordering::SeqCst),
            1,
            "buffered effect flushed to the late Observer"
        );
    }

    #[test]
    fn panicking_sink_does_not_freeze_session() {
        use std::sync::atomic::AtomicBool;

        let s = Arc::new(FeatureSession::<Looper>::new(ScopeKey::from_raw(1)));
        let panicked = Arc::new(AtomicBool::new(false));
        let p2 = panicked.clone();
        // Sink panics on its FIRST invocation only. (`panic!` here is the
        // behavior under test, not a failed precondition, so keep it explicit
        // rather than the `assert!` clippy::manual_assert would prefer.)
        #[allow(clippy::manual_assert)]
        s.add_participant(
            LooperRole::Echo,
            Arc::new(move |_e| {
                if !p2.swap(true, Ordering::SeqCst) {
                    panic!("boom once");
                }
            }),
        );
        // First send: reduce sets ticks=1, then the sink panics; the unwind must
        // still reset `draining` (via the RAII guard). Catch the panic.
        let s2 = s.clone();
        let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            s2.send(crate::test_support::LooperEvent);
        }));
        assert!(first.is_err(), "the sink panicked on first call");
        // If `draining` were left stuck, this second send would enqueue and never
        // drain (ticks would stay 1). With the guard, it drains -> ticks == 2.
        s.send(crate::test_support::LooperEvent);
        assert_eq!(
            s.state_now().ticks,
            2,
            "session not frozen after a sink panic"
        );
    }

    #[test]
    fn shared_publish_notifies_subscribers_directly() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        let seen = Arc::new(AtomicU32::new(0));
        let seen2 = seen.clone();
        let _sub = s.shared().flips.subscribe_changes(move |v: &u32| {
            seen2.store(*v, Ordering::SeqCst);
        });
        s.shared().flips.set(5); // direct data-plane write, no event/reduce
        assert_eq!(seen.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn shared_publish_is_distinct_gated() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        let count = Arc::new(AtomicU32::new(0));
        let count2 = count.clone();
        let _sub = s.shared().flips.subscribe_changes(move |_v: &u32| {
            count2.fetch_add(1, Ordering::SeqCst);
        });
        s.shared().flips.set(1);
        s.shared().flips.set(1); // same value -> no notification (Observable::set is distinct-gated)
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "distinct: re-setting same value did not notify"
        );
    }

    #[test]
    fn shared_publish_is_direct_passthrough() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        for v in 0..1000u32 {
            s.shared().flips.set(v);
        }
        assert_eq!(s.shared().flips.peek(), 999);
    }

    #[test]
    fn effect_fans_out_to_all_participants_of_a_role() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        let a = Arc::new(AtomicU32::new(0));
        let b = Arc::new(AtomicU32::new(0));
        let a2 = a.clone();
        let b2 = b.clone();
        s.add_participant(
            SwitchRole::Observer,
            Arc::new(move |_e: &SwitchEffect| {
                a2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        s.add_participant(
            SwitchRole::Observer,
            Arc::new(move |_e: &SwitchEffect| {
                b2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        s.send(SwitchEvent::TurnOn); // one Notify(true) routed to role Observer
        assert_eq!(
            a.load(Ordering::SeqCst),
            1,
            "first Observer received the effect"
        );
        assert_eq!(
            b.load(Ordering::SeqCst),
            1,
            "second Observer received the effect"
        );
    }

    #[test]
    fn multiple_buffered_effects_flush_to_late_role() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        s.send(SwitchEvent::TurnOn); // Notify(true) buffered (no Observer yet)
        s.send(SwitchEvent::TurnOff); // Notify(false) buffered
        let count = Arc::new(AtomicU32::new(0));
        let c2 = count.clone();
        s.add_participant(
            SwitchRole::Observer,
            Arc::new(move |_e: &SwitchEffect| {
                c2.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            2,
            "both buffered effects flushed to the late Observer"
        );
    }

    /// Audit J8a: a `send` racing the drain teardown window must never
    /// strand its event.
    ///
    /// The old teardown released the inner lock after observing the
    /// queue empty and only cleared `draining` later, in
    /// `DrainGuard::drop` (a second lock acquisition). A send landing
    /// between the two observed `draining == true`, returned, and its
    /// event sat in the queue until an unrelated future send. Looped
    /// (B2 pattern) because the window is a few instructions wide and
    /// reachable only via OS preemption between the two lock scopes.
    #[test]
    fn send_racing_drain_teardown_is_never_stranded() {
        use std::sync::Barrier;

        // 2 threads x 16 sends = CASCADE_BUDGET: a single drain turn can
        // process every event without tripping the cascade halt (which
        // legitimately clears the queue and would fail this assertion
        // for the wrong reason).
        const SENDS_PER_THREAD: u32 = 16;

        for _ in 0..300 {
            let s = Arc::new(FeatureSession::<Looper>::new(ScopeKey::from_raw(1)));
            s.add_participant(LooperRole::Echo, noop_sink::<Looper>());
            let barrier = Arc::new(Barrier::new(2));
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    let s = s.clone();
                    let b = barrier.clone();
                    std::thread::spawn(move || {
                        b.wait();
                        for _ in 0..SENDS_PER_THREAD {
                            s.send(crate::test_support::LooperEvent);
                        }
                    })
                })
                .collect();
            for t in threads {
                t.join().unwrap();
            }
            // Run-to-completion contract: by the time every `send` has
            // returned, every event has been reduced - a send either
            // drained itself or was picked up by the active drainer
            // before that drainer exited.
            assert_eq!(
                s.state_now().ticks,
                2 * SENDS_PER_THREAD,
                "a send racing the drain teardown stranded its event"
            );
        }
    }

    /// Audit J8a (white-box): after any `send` returns, the session is
    /// never left "draining" with an empty queue (flag stuck) or
    /// not-draining with a non-empty queue (event stranded).
    #[test]
    fn drain_teardown_leaves_no_stranded_flag_state() {
        let s = Arc::new(FeatureSession::<Looper>::new(ScopeKey::from_raw(1)));
        s.add_participant(LooperRole::Echo, noop_sink::<Looper>());
        s.send(crate::test_support::LooperEvent);
        let g = s.inner.lock();
        assert!(!g.draining, "no drain in progress after send returned");
        assert!(g.queue.is_empty(), "queue fully drained");
    }

    /// Audit J8b: effects buffered for an absent role must be bounded.
    /// 10k effects to a never-joining role hold at most the cap
    /// (drop-oldest), and a late joiner receives only the newest
    /// buffered effects.
    #[test]
    fn absent_role_effect_buffer_is_bounded_drop_oldest() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        s.add_participant(SwitchRole::Controller, noop_sink::<Switch>());
        // 10_000 toggles: every TurnOn/TurnOff emits a Notify effect for
        // the absent Observer.
        for _ in 0..5_000 {
            s.send(SwitchEvent::TurnOn);
            s.send(SwitchEvent::TurnOff);
        }
        assert!(
            s.inner.lock().pending_effects.len() <= PENDING_EFFECTS_CAP,
            "absent-role buffer exceeded its cap"
        );

        let received: Arc<Mutex<Vec<SwitchEffect>>> = Arc::new(Mutex::new(Vec::new()));
        let r2 = received.clone();
        s.add_participant(
            SwitchRole::Observer,
            Arc::new(move |e: &SwitchEffect| {
                r2.lock().push(e.clone());
            }),
        );
        let received = received.lock();
        assert!(
            received.len() <= PENDING_EFFECTS_CAP,
            "late joiner must see at most CAP effects, saw {}",
            received.len()
        );
        assert_eq!(
            received.last(),
            Some(&SwitchEffect::Notify(false)),
            "drop-oldest keeps the NEWEST effects (last toggle was TurnOff)"
        );
    }

    #[test]
    fn cx_has_role_reports_presence() {
        let shared = <Switch as Feature>::Shared::new();
        let present = [SwitchRole::Controller];
        let cx: Cx<Switch> = Cx {
            scope: ScopeKey::from_raw(1),
            present: &present,
            shared: &shared,
        };
        assert!(cx.has_role(SwitchRole::Controller));
        assert!(!cx.has_role(SwitchRole::Observer));
    }
}
