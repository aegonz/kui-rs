//! Shared test fixture for the per-window redraw plumbing.
//!
//! Most unit tests need a `RedrawSignal` and the matching scheduler so
//! they can construct a `BuildContext::with_state_support`, a
//! `MountContext`, or a `StateRef` without repeating the boilerplate of
//! building a clock + scheduler + signal at each call site. The
//! `TestRedrawHarness` returned by [`test_redraw_harness`] bundles all
//! of it together; tests pick whichever fields they need.
//!
//! Gated by `#[cfg(any(test, feature = "testing"))]`. Kui's own tests
//! see it automatically under `cfg(test)`; downstream test crates opt
//! in by enabling the `testing` feature on their `[dev-dependencies]`
//! entry (`kui = { ..., features = ["testing"] }`). The feature is
//! `dev-dependencies`-only — a production build that omits the feature
//! sees an empty module path. See plan A11.

use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::mpsc;

use crate::animation::SystemAnimationClock;
use crate::component::BuildContext;
use crate::environment::Environment;
use crate::reactive::DirtyRegistry;
use crate::scheduler::{RedrawSignal, SchedulerBinding};
use crate::state::{Binding, OwnerInvalidation, StateRef, StateSlot, StateStorage};

/// Bundle of per-window redraw state used across kui's unit tests.
///
/// The `_rx` end is held so consumers that want to observe redraw
/// notifications can take it via `harness.rx`. Tests that don't observe
/// redraws can ignore the field (it stays alive for the duration of the
/// test, keeping the channel open and the `try_send` on `notify` from
/// failing).
pub struct TestRedrawHarness {
    pub scheduler: Arc<SchedulerBinding>,
    pub signal: RedrawSignal,
    pub rx: mpsc::Receiver<()>,
    pub registry: Arc<DirtyRegistry>,
    pub storage: Arc<RwLock<StateStorage>>,
    pub state_ref: StateRef,
}

/// Build a fresh redraw harness for a test. Cheap (one
/// `Arc<SchedulerBinding>` + one channel) and self-contained.
pub fn test_redraw_harness() -> TestRedrawHarness {
    let (tx, rx) = mpsc::channel(16);
    let clock = Arc::new(SystemAnimationClock) as Arc<dyn crate::animation::AnimationClock>;
    let scheduler = SchedulerBinding::new(clock, tx);
    let signal = scheduler.redraw_signal();
    let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal.clone()));
    scheduler.attach_dirty_registry(&registry);
    let storage = Arc::new(RwLock::new(StateStorage::new(
        registry.clone(),
        signal.clone(),
    )));
    let state_ref = StateRef::new(storage.clone(), signal.clone());
    TestRedrawHarness {
        scheduler,
        signal,
        rx,
        registry,
        storage,
        state_ref,
    }
}

impl TestRedrawHarness {
    /// Borrow this harness as the state-support arguments for a
    /// [`BuildContext::with_state_support`]. Cuts the per-test setup
    /// to a single line so test fixtures can drop the bare
    /// `BuildContext::new(env)` calls that the production fail-fast
    /// branch now rejects.
    #[allow(dead_code)]
    pub fn build_context<'a>(&self, env: &'a Environment) -> BuildContext<'a> {
        BuildContext::with_state_support(
            env,
            self.registry.clone(),
            self.storage.clone(),
            self.signal.clone(),
        )
    }

    /// Create independent state for a downstream test without exposing
    /// [`StateStorage`]'s framework-private allocation protocol.
    ///
    /// The synthetic owner is intentionally unique and never reconciled: the
    /// returned binding owns the only public handle to this test state.
    pub fn binding<T>(&self, init: T) -> Binding<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        let owner = crate::interaction::ElementId::new();
        let (signal, _) = crate::state::get_or_init_state(
            &self.storage,
            owner,
            StateSlot::Positional(0),
            OwnerInvalidation::Never,
            || init,
        );
        Binding::new(signal, self.state_ref.clone())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn downstream_fixture_can_create_independent_bindings_without_storage_access() {
        let harness = super::test_redraw_harness();
        let first = harness.binding(1_u32);
        let second = harness.binding(2_u32);

        first.set(3);

        assert_eq!(first.get(), Some(3));
        assert_eq!(second.get(), Some(2));
        assert_ne!(first.key(), second.key());
    }
}
