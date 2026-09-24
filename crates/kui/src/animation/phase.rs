//! SwiftUI-style `phaseAnimator`: cycle through a discrete sequence of
//! phases, advancing on a per-phase trigger and animating each transition
//! with a per-phase animation.
//!
//! ```ignore
//! let phase = ctx.use_phase_animator(["a", "b", "c"]);
//! let view = my_content
//!     .opacity(phase.value(&state_ref, |p| match p {
//!         "a" => 0.0,
//!         "b" => 1.0,
//!         _   => 0.5,
//!     }));
//! ```

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::state::{Signal, StateRef};

use super::AnimationSpec;

/// State stored for a [`PhaseAnimator`].
pub struct PhaseAnimatorState<P: Send + Sync + 'static> {
    phases: Arc<[P]>,
    current_index: AtomicUsize,
}

impl<P: Send + Sync + 'static> std::fmt::Debug for PhaseAnimatorState<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhaseAnimatorState")
            .field("len", &self.phases.len())
            .field("current_index", &self.current_index())
            .finish()
    }
}

impl<P: Send + Sync + 'static> PhaseAnimatorState<P> {
    /// Build a new state with `phases` (length must be >= 1).
    pub fn new(phases: impl IntoIterator<Item = P>) -> Self {
        let collected: Arc<[P]> = phases.into_iter().collect();
        assert!(
            !collected.is_empty(),
            "PhaseAnimator requires at least one phase"
        );
        Self {
            phases: collected,
            current_index: AtomicUsize::new(0),
        }
    }

    /// Number of phases.
    #[inline]
    pub fn len(&self) -> usize {
        self.phases.len()
    }

    /// Whether there are no phases (always `false` since constructor
    /// requires non-empty).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.phases.is_empty()
    }

    /// Read the current index.
    #[inline]
    pub fn current_index(&self) -> usize {
        self.current_index.load(Ordering::Relaxed) % self.phases.len()
    }

    /// Read the current phase by clone.
    pub fn current(&self) -> P
    where
        P: Clone,
    {
        self.phases[self.current_index()].clone()
    }

    /// Advance to the next phase, wrapping around.
    pub fn advance(&self) -> usize {
        let next = (self.current_index.load(Ordering::Relaxed) + 1) % self.phases.len();
        self.current_index.store(next, Ordering::Relaxed);
        next
    }

    /// Jump to an explicit index (modulo phase count).
    pub fn jump_to(&self, index: usize) {
        self.current_index
            .store(index % self.phases.len(), Ordering::Relaxed);
    }
}

/// Cloneable handle to a phase animator stored in element-local state.
pub struct PhaseAnimator<P: Send + Sync + 'static> {
    signal: Signal<Arc<PhaseAnimatorState<P>>>,
    _marker: PhantomData<P>,
}

impl<P: Send + Sync + 'static> Clone for PhaseAnimator<P> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            signal: self.signal.clone(),
            _marker: PhantomData,
        }
    }
}

impl<P: Send + Sync + 'static> std::fmt::Debug for PhaseAnimator<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhaseAnimator")
            .field("signal", &self.signal)
            .finish()
    }
}

impl<P: Send + Sync + 'static> PhaseAnimator<P> {
    /// Build a phase animator handle from the underlying signal.
    pub fn from_signal(signal: Signal<Arc<PhaseAnimatorState<P>>>) -> Self {
        Self {
            signal,
            _marker: PhantomData,
        }
    }

    /// Read the current phase.
    pub fn current(&self, state_ref: &StateRef) -> P
    where
        P: Clone,
    {
        let state = state_ref.get(&self.signal);
        state.current()
    }

    /// Read the current index.
    pub fn current_index(&self, state_ref: &StateRef) -> usize {
        let state = state_ref.get(&self.signal);
        state.current_index()
    }

    /// Advance to the next phase. Returns the new index.
    pub fn advance(&self, state_ref: &StateRef) -> usize {
        let state = state_ref.get(&self.signal);
        state.advance()
    }

    /// Jump to a specific phase index.
    pub fn jump_to(&self, index: usize, state_ref: &StateRef) {
        let state = state_ref.get(&self.signal);
        state.jump_to(index);
    }

    /// Map the current phase to a value via `f`. Combine with
    /// [`with_animation`](super::with_animation) at the call site of
    /// [`advance`](Self::advance) to apply per-transition animation.
    pub fn map<R>(&self, state_ref: &StateRef, f: impl FnOnce(&P) -> R) -> R
    where
        P: Clone,
    {
        let state = state_ref.get(&self.signal);
        let phase = state.current();
        f(&phase)
    }
}

/// Helper to call [`with_animation`](super::with_animation) and then
/// advance a phase animator in a single step. Use this when wiring a
/// phase animator to a button or a timer:
///
/// ```ignore
/// advance_with(animation, &phase, &state_ref);
/// ```
pub fn advance_with<P>(
    animation: AnimationSpec,
    animator: &PhaseAnimator<P>,
    state_ref: &StateRef,
) -> usize
where
    P: Send + Sync + 'static,
{
    super::with_animation(animation, || animator.advance(state_ref))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::StateStorage;
    use crate::state::{OwnerInvalidation, StateSlot};
    use crate::test_redraw::test_redraw_harness;
    use parking_lot::RwLock;

    fn make_state_ref() -> (StateRef, Arc<RwLock<StateStorage>>) {
        let h = test_redraw_harness();
        (h.state_ref, h.storage)
    }

    #[test]
    fn phase_animator_cycles_in_order_and_wraps() {
        let (state_ref, storage) = make_state_ref();
        let id = crate::interaction::ElementId::new();
        let (signal, _) = crate::state::get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || Arc::new(PhaseAnimatorState::new(["a", "b", "c"])),
        );
        let animator = PhaseAnimator::from_signal(signal);

        assert_eq!(animator.current(&state_ref), "a");
        assert_eq!(animator.advance(&state_ref), 1);
        assert_eq!(animator.current(&state_ref), "b");
        animator.advance(&state_ref);
        animator.advance(&state_ref);
        assert_eq!(animator.current(&state_ref), "a");
    }

    #[test]
    fn phase_animator_jump_to_wraps_modulo() {
        let (state_ref, storage) = make_state_ref();
        let id = crate::interaction::ElementId::new();
        let (signal, _) = crate::state::get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || Arc::new(PhaseAnimatorState::new([0_u32, 1, 2])),
        );
        let animator = PhaseAnimator::from_signal(signal);

        animator.jump_to(7, &state_ref);
        assert_eq!(animator.current_index(&state_ref), 1);
    }

    #[test]
    fn phase_animator_map_runs_callback_with_current_phase() {
        let (state_ref, storage) = make_state_ref();
        let id = crate::interaction::ElementId::new();
        let (signal, _) = crate::state::get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || Arc::new(PhaseAnimatorState::new(["off", "on"])),
        );
        let animator = PhaseAnimator::from_signal(signal);

        let opacity = animator.map(&state_ref, |phase| match *phase {
            "off" => 0.0_f32,
            _ => 1.0_f32,
        });
        assert_eq!(opacity, 0.0);
        animator.advance(&state_ref);
        let opacity = animator.map(&state_ref, |phase| match *phase {
            "off" => 0.0_f32,
            _ => 1.0_f32,
        });
        assert_eq!(opacity, 1.0);
    }

    #[test]
    #[should_panic(expected = "PhaseAnimator requires at least one phase")]
    fn empty_phase_list_panics() {
        let _ = PhaseAnimatorState::<&'static str>::new([]);
    }
}
