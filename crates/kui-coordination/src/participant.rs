//! RAII participant handles.
//!
//! `Participant::join` is driven by the registry (`FeatureRegistry::join`).

use std::sync::{Arc, Weak};

use kui::state::Observable;

use crate::feature::Feature;
use crate::scope::ScopeKey;
use crate::session::FeatureSession;

/// Deregisters one logical participant when the last clone of its `Participant` drops.
///
/// Held as `Arc<Membership>` so cloning a `Participant` for a retained reactive
/// scope does NOT deregister — only the final drop does.
pub(crate) struct Membership<F: Feature> {
    session: Weak<FeatureSession<F>>,
    pid: u64,
}

impl<F: Feature> Drop for Membership<F> {
    fn drop(&mut self) {
        if let Some(session) = self.session.upgrade() {
            session.remove_participant(self.pid);
        }
    }
}

/// A participant's handle into a feature instance.
///
/// Cheap to `Clone` (Arc-backed) and `Send + Sync + 'static`, so it can be
/// retained by reactive state. Drop the last clone to leave the feature.
pub struct Participant<F: Feature> {
    // Field drop-order is intentional: `session` is declared before `membership`
    // so that when this is the last handle, the `session` Arc drops first and (if
    // sole owner) tears down the `FeatureSession`; `Membership::drop` then no-ops
    // because its `Weak::upgrade()` returns `None`. Reordering these would make
    // `Membership::drop` run a meaningless revert against a session mid-destruction.
    session: Arc<FeatureSession<F>>,
    membership: Arc<Membership<F>>,
    role: F::Role,
}

impl<F: Feature> Clone for Participant<F> {
    fn clone(&self) -> Self {
        Self {
            session: self.session.clone(),
            membership: self.membership.clone(),
            role: self.role,
        }
    }
}

impl<F: Feature> Participant<F> {
    /// Register `on_effect` for `role` on `session` and return an RAII handle.
    pub(crate) fn join(
        session: Arc<FeatureSession<F>>,
        role: F::Role,
        on_effect: crate::session::EffectSink<F>,
    ) -> Self {
        let pid = session.add_participant(role, on_effect);
        let membership = Arc::new(Membership {
            session: Arc::downgrade(&session),
            pid,
        });
        Self {
            session,
            membership,
            role,
        }
    }

    /// Inject an event into the feature's state machine (run-to-completion).
    #[inline]
    pub fn send(&self, event: F::Event) {
        self.session.send(event);
    }

    /// The FSM state observable (read it from a reactive scope to track transitions).
    #[inline]
    #[must_use]
    pub fn state(&self) -> &Observable<F::State> {
        &self.session.state
    }

    /// The shared-state surface (publish on the hot path; read via `peek` or
    /// `ReactiveContext::read`, depending on whether tracking is required).
    #[inline]
    #[must_use]
    pub fn shared(&self) -> &F::Shared {
        self.session.shared()
    }

    /// This participant's role.
    #[inline]
    #[must_use]
    pub fn role(&self) -> F::Role {
        self.role
    }

    /// This feature instance's scope.
    #[inline]
    #[must_use]
    pub fn scope(&self) -> ScopeKey {
        self.session.scope
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::session::FeatureSession;
    use crate::test_support::{Switch, SwitchEvent, SwitchRole, SwitchState};

    fn noop() -> crate::session::EffectSink<Switch> {
        Arc::new(|_e| {})
    }

    #[test]
    fn cloning_participant_does_not_deregister() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        let p = Participant::join(s.clone(), SwitchRole::Controller, noop());
        let clone = p.clone();
        drop(clone); // transient clone drop must NOT remove the Controller
        p.send(SwitchEvent::TurnOn);
        assert_eq!(p.state().peek(), SwitchState::On);
    }

    #[test]
    fn last_drop_deregisters_and_reverts() {
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(1)));
        let controller = Participant::join(s.clone(), SwitchRole::Controller, noop());
        controller.send(SwitchEvent::TurnOn);
        assert_eq!(s.state_now(), SwitchState::On);
        drop(controller); // last clone -> deregister Controller -> revert
        assert_eq!(s.state_now(), SwitchState::Off);
    }

    #[test]
    fn participant_is_clone_send_sync() {
        fn assert_bounds<T: Clone + Send + Sync + 'static>() {}
        assert_bounds::<Participant<Switch>>();
    }

    #[test]
    fn sole_owner_drop_does_not_panic() {
        // Case (b): the Participant is the ONLY strong holder of the session.
        // On drop, `session` (Arc) drops first and destroys the FeatureSession,
        // so Membership::drop's `upgrade()` returns None and the revert is
        // correctly skipped — this must not panic.
        let s = Arc::new(FeatureSession::<Switch>::new(ScopeKey::from_raw(2)));
        let controller = Participant::join(s, SwitchRole::Controller, noop()); // `s` moved in, not cloned
        controller.send(SwitchEvent::TurnOn);
        drop(controller); // sole owner -> session destroyed first -> upgrade() == None -> no panic
    }
}
