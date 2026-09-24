//! App-scoped registry of live feature sessions, keyed by feature kind + scope.
//!
//! Place an `Arc<FeatureRegistry>` in the kui `Environment` at app root; widgets and
//! shell components read it via `BuildContext::get::<Arc<FeatureRegistry>>()`.

use std::any::{Any, TypeId};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use rustc_hash::FxHashMap;

use crate::feature::Feature;
use crate::participant::Participant;
use crate::scope::ScopeKey;
use crate::session::{EffectSink, FeatureSession};

/// Type-erased registry slot — a `Weak<FeatureSession<F>>` whose liveness can be
/// checked without naming `F`.
trait SessionSlot: Send + Sync {
    fn is_live(&self) -> bool;
    fn as_any(&self) -> &dyn Any;
}

impl<F: Feature> SessionSlot for Weak<FeatureSession<F>> {
    fn is_live(&self) -> bool {
        self.strong_count() > 0
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Resolve-or-create registry for feature sessions.
///
/// Holds `Weak` references, so a session ends when its last participant drops.
#[derive(Default)]
pub struct FeatureRegistry {
    // Value is a boxed `Weak<FeatureSession<F>>` for the F matching the key's TypeId.
    inner: Mutex<FxHashMap<(TypeId, ScopeKey), Box<dyn SessionSlot>>>,
}

impl FeatureRegistry {
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Join feature `F` at `scope` as `role`; `on_effect` runs for each effect routed to `role`.
    ///
    /// Returns an RAII `Participant` (drop it to leave). All callers for the same
    /// `(F, scope)` share one session.
    #[must_use]
    pub fn join<F, H>(&self, scope: ScopeKey, role: F::Role, on_effect: H) -> Participant<F>
    where
        F: Feature,
        H: Fn(&F::Effect) + Send + Sync + 'static,
    {
        let key = (TypeId::of::<F>(), scope);
        let session: Arc<FeatureSession<F>> = {
            let mut map = self.inner.lock();
            map.retain(|_, slot| slot.is_live()); // drop sessions whose last participant has gone
            let existing = map
                .get(&key)
                .and_then(|slot| slot.as_any().downcast_ref::<Weak<FeatureSession<F>>>())
                .and_then(Weak::upgrade);
            match existing {
                Some(s) => s,
                None => {
                    let s = Arc::new(FeatureSession::<F>::new(scope));
                    map.insert(key, Box::new(Arc::downgrade(&s)));
                    s
                }
            }
        };
        let sink: EffectSink<F> = Arc::new(on_effect);
        Participant::join(session, role, sink)
    }

    /// Drop the registry's session index.
    ///
    /// Live sessions end when their last participant drops (e.g. as the UI tears
    /// down on logout); this clears the lookup table so a fresh start re-creates them.
    pub fn stop_all(&self) {
        self.inner.lock().clear();
    }

    /// Number of currently-indexed (possibly already-dead) session keys.
    #[cfg(test)]
    pub(crate) fn indexed_len(&self) -> usize {
        self.inner.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Switch, SwitchEvent, SwitchRole, SwitchState};

    fn noop(_e: &crate::test_support::SwitchEffect) {}

    #[test]
    fn same_key_resolves_same_session() {
        let reg = FeatureRegistry::new();
        let scope = ScopeKey::from_raw(7);
        let controller = reg.join::<Switch, _>(scope, SwitchRole::Controller, noop);
        let observer = reg.join::<Switch, _>(scope, SwitchRole::Observer, noop);
        controller.send(SwitchEvent::TurnOn);
        assert_eq!(
            observer.state().peek(),
            SwitchState::On,
            "both joined the same session"
        );
    }

    #[test]
    fn different_scope_is_isolated() {
        let reg = FeatureRegistry::new();
        let a = reg.join::<Switch, _>(ScopeKey::from_raw(1), SwitchRole::Controller, noop);
        let b = reg.join::<Switch, _>(ScopeKey::from_raw(2), SwitchRole::Controller, noop);
        a.send(SwitchEvent::TurnOn);
        assert_eq!(a.state().peek(), SwitchState::On);
        assert_eq!(
            b.state().peek(),
            SwitchState::Off,
            "scope 2 is a separate session"
        );
    }

    #[test]
    fn session_dies_when_last_participant_drops() {
        let reg = FeatureRegistry::new();
        let scope = ScopeKey::from_raw(1);
        let p = reg.join::<Switch, _>(scope, SwitchRole::Controller, noop);
        p.send(SwitchEvent::TurnOn);
        assert_eq!(p.state().peek(), SwitchState::On);
        drop(p);
        let p2 = reg.join::<Switch, _>(scope, SwitchRole::Controller, noop);
        assert_eq!(
            p2.state().peek(),
            SwitchState::Off,
            "stale weak replaced by a fresh session"
        );
    }

    #[test]
    fn stop_all_clears_the_index() {
        let reg = FeatureRegistry::new();
        let _p = reg.join::<Switch, _>(ScopeKey::from_raw(1), SwitchRole::Controller, noop);
        assert_eq!(reg.indexed_len(), 1);
        reg.stop_all();
        assert_eq!(reg.indexed_len(), 0);
    }

    #[test]
    fn join_prunes_dead_sessions() {
        let reg = FeatureRegistry::new();
        let p1 = reg.join::<Switch, _>(ScopeKey::from_raw(1), SwitchRole::Controller, noop);
        drop(p1); // scope-1 session dies; its weak entry is now stale
        assert_eq!(
            reg.indexed_len(),
            1,
            "stale entry remains until the next join"
        );
        let _p2 = reg.join::<Switch, _>(ScopeKey::from_raw(2), SwitchRole::Controller, noop);
        assert_eq!(
            reg.indexed_len(),
            1,
            "joining a new scope pruned the dead scope-1 entry"
        );
    }
}
