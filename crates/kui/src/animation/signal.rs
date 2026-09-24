//! `AnimatedSignal` — a Compose-style `animateFloatAsState` / SwiftUI
//! `withAnimation` hook that lives in element-local state storage and
//! exposes a continuously-sampled value.
//!
//! ```ignore
//! impl View for FadingButton {
//!     fn build(&self, ctx: &mut BuildContext) -> Self::Element {
//!         let opacity = ctx.use_animated_state(1.0_f32);
//!         FadingButtonElement {
//!             opacity,
//!             // ...
//!         }
//!     }
//! }
//! ```
//!
//! Signals returned by
//! [`BuildContext::use_animated_state`](crate::component::context::BuildContext::use_animated_state)
//! are cloneable, can be captured
//! by reference or cloned into event-handler closures, and survive view rebuilds. The
//! underlying `AnimatedField` wires an [`AnimationController`], [`Tween<T>`],
//! and [`Animation<T>`] together. A value-change listener marks the host
//! element dirty so the reconciler picks up the new value on the next frame —
//! push-based, with no per-render polling.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::interaction::ElementId;
use crate::reactive::DirtyRegistry;
use crate::scheduler::SchedulerBinding;
use crate::state::{Signal, StateRef};

use super::{
    Animatable, AnimationChannel, AnimationSpec, Transaction,
    animated_field::{AnimatedField, AnimationInvalidation},
};

/// State stored in `StateStorage` for an [`AnimatedSignal`]. The struct
/// owns the internal `AnimatedField` and keeps the controller / dirty-mark
/// subscription alive for the lifetime of the slot.
///
/// The `T: Animatable + PartialEq` bound is enforced by the inner field type
/// `AnimatedField<T>`; downstream code can use `AnimatedSlot<T>` without
/// re-stating the bound because every constructor and method also adds
/// it.
pub struct AnimatedSlot<T>
where
    T: Animatable + PartialEq,
{
    field: Mutex<AnimatedField<T>>,
}

impl<T: Animatable + PartialEq> AnimatedSlot<T> {
    /// Build an unattached slot. The hook calls [`Self::attach`] right
    /// after creation with the binding + dirty registry + element id
    /// pulled from the surrounding `BuildContext`.
    pub fn new(initial: T) -> Self {
        Self {
            field: Mutex::new(AnimatedField::new(initial)),
        }
    }

    /// Attach the field's controller to `scheduler` and install a
    /// value-change listener that marks `element_id` dirty whenever the
    /// controller ticks the value forward. Idempotent — subsequent calls
    /// are silently dropped by the underlying field.
    pub fn attach(
        &self,
        scheduler: &Arc<SchedulerBinding>,
        registry: Arc<DirtyRegistry>,
        element_id: ElementId,
    ) {
        self.field.lock().attach_explicit(
            scheduler,
            Some((registry, element_id)),
            AnimationInvalidation::Layout,
        );
    }

    /// Whether the slot's field has been attached to a scheduler.
    pub fn is_subscribed(&self) -> bool {
        self.field.lock().is_attached()
    }
}

impl<T> fmt::Debug for AnimatedSlot<T>
where
    T: Animatable + PartialEq,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnimatedSlot")
            .field("subscribed", &self.is_subscribed())
            .finish_non_exhaustive()
    }
}

/// Cloneable handle to an element-local animated value.
pub struct AnimatedSignal<T>
where
    T: Animatable + PartialEq,
{
    signal: Signal<Arc<AnimatedSlot<T>>>,
    _marker: PhantomData<T>,
}

impl<T: Animatable + PartialEq> Clone for AnimatedSignal<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            signal: self.signal.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T: Animatable + PartialEq> fmt::Debug for AnimatedSignal<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnimatedSignal")
            .field("signal", &self.signal)
            .finish()
    }
}

impl<T> AnimatedSignal<T>
where
    T: Animatable + PartialEq + 'static,
{
    /// Build a handle from the underlying signal. Internal — use
    /// [`BuildContext::use_animated_state`](crate::component::context::BuildContext::use_animated_state).
    pub(crate) fn from_signal(signal: Signal<Arc<AnimatedSlot<T>>>) -> Self {
        Self {
            signal,
            _marker: PhantomData,
        }
    }

    /// Sample the current animated value. The controller's listener has
    /// already marked the host element dirty for any frame in which the
    /// value changed, so a plain read here is sufficient — no `now:
    /// Instant` parameter needed.
    pub fn value(&self, state_ref: &StateRef) -> T {
        let slot = state_ref.get(&self.signal);
        slot.field.lock().value()
    }

    /// Current target value (without sampling).
    pub fn target(&self, state_ref: &StateRef) -> T {
        let slot = state_ref.get(&self.signal);
        slot.field.lock().target().clone()
    }

    /// Whether the signal is currently animating toward its target.
    pub fn is_animating(&self, state_ref: &StateRef) -> bool {
        let slot = state_ref.get(&self.signal);
        slot.field.lock().is_animating()
    }

    /// Retarget using a transaction (typically `ctx.transaction()`).
    pub fn set(
        &self,
        target: T,
        transaction: &Transaction,
        channel: AnimationChannel,
        state_ref: &StateRef,
    ) -> bool {
        let slot = state_ref.get(&self.signal);
        let mut field = slot.field.lock();
        field.set_target(target, transaction.effective_animation(channel))
    }

    /// Retarget using an explicit animation, ignoring the ambient
    /// transaction.
    pub fn set_with(
        &self,
        target: T,
        animation: AnimationSpec,
        channel: AnimationChannel,
        state_ref: &StateRef,
    ) -> bool {
        let tx = Transaction::animated(animation);
        self.set(target, &tx, channel, state_ref)
    }

    /// Snap to a value with no animation.
    pub fn jump_to(&self, target: T, state_ref: &StateRef) {
        let slot = state_ref.get(&self.signal);
        slot.field.lock().reset_to(target);
    }

    /// Borrow the underlying signal — useful for closures that already
    /// have storage access.
    #[inline]
    pub fn underlying(&self) -> &Signal<Arc<AnimatedSlot<T>>> {
        &self.signal
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use crate::animation::{
        AnimationChannel, AnimationClock, AnimationSpec, Curve, FakeAnimationClock, Transaction,
    };
    use crate::interaction::ElementId;
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::SchedulerBinding;
    use crate::state::{OwnerInvalidation, StateSlot};

    use super::{AnimatedSignal, AnimatedSlot};

    fn build_scheduler() -> (Arc<SchedulerBinding>, Instant) {
        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let (redraw_tx, _redraw_rx) = mpsc::channel(4);
        let binding = SchedulerBinding::new(clock, redraw_tx);
        (binding, t0)
    }

    fn pump(scheduler: &Arc<SchedulerBinding>, now: Instant) {
        scheduler.handle_begin_frame(now);
        scheduler.handle_post_frame_callbacks();
    }

    #[tokio::test]
    async fn animated_signal_round_trip_via_state_storage() {
        let h = crate::test_redraw::test_redraw_harness();
        let registry = h.registry.clone();
        let storage = h.storage.clone();
        let state_ref = h.state_ref.clone();

        let id = ElementId::new();
        let (signal, slot) = crate::state::get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || Arc::new(AnimatedSlot::new(0.0_f32)),
        );
        let (scheduler, t0) = build_scheduler();
        slot.attach(&scheduler, Arc::clone(&registry), id);
        let animated = AnimatedSignal::from_signal(signal);

        let tx_anim = Transaction::animated(AnimationSpec::tween(
            Duration::from_millis(100),
            Curve::Linear,
        ));
        animated.set(10.0, &tx_anim, AnimationChannel::Opacity, &state_ref);

        assert_eq!(animated.target(&state_ref), 10.0);

        // Drive the binding forward 50ms and read the value.
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(50));

        let mid = animated.value(&state_ref);
        assert!((mid - 5.0).abs() < 0.05, "expected ~5.0, got {mid}");
    }

    #[tokio::test]
    async fn animated_signal_jump_to_skips_animation() {
        let h = crate::test_redraw::test_redraw_harness();
        let registry = h.registry.clone();
        let storage = h.storage.clone();
        let state_ref = h.state_ref.clone();

        let id = ElementId::new();
        let (signal, slot) = crate::state::get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || Arc::new(AnimatedSlot::new(0.0_f32)),
        );
        let (scheduler, _t0) = build_scheduler();
        slot.attach(&scheduler, registry, id);
        let animated = AnimatedSignal::from_signal(signal);

        animated.jump_to(7.5, &state_ref);
        assert_eq!(animated.value(&state_ref), 7.5);
        assert!(!animated.is_animating(&state_ref));
    }

    #[test]
    fn animated_slot_attach_records_subscription() {
        let slot = AnimatedSlot::new(0.0_f32);
        assert!(!slot.is_subscribed());

        let (scheduler, _t0) = build_scheduler();
        let registry = Arc::new(DirtyRegistry::new());
        slot.attach(&scheduler, registry, ElementId::new());
        assert!(slot.is_subscribed());
    }

    #[tokio::test]
    async fn animated_signal_marks_host_element_dirty_on_tick() {
        let h = crate::test_redraw::test_redraw_harness();
        let registry = h.registry.clone();
        let storage = h.storage.clone();
        let state_ref = h.state_ref.clone();

        let id = ElementId::new();
        let (signal, slot) = crate::state::get_or_init_state(
            &storage,
            id,
            StateSlot::Positional(0),
            OwnerInvalidation::Always,
            || Arc::new(AnimatedSlot::new(0.0_f32)),
        );
        let (scheduler, t0) = build_scheduler();
        slot.attach(&scheduler, Arc::clone(&registry), id);
        let animated = AnimatedSignal::from_signal(signal);

        // Drain any dirty mark left from slot construction.
        let _ = registry.drain();

        let tx_anim = Transaction::animated(AnimationSpec::tween(
            Duration::from_millis(100),
            Curve::Linear,
        ));
        animated.set(1.0, &tx_anim, AnimationChannel::Opacity, &state_ref);

        // Advance one frame; controller fires listener; element should be dirty.
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(16));

        let dirty = registry.drain();
        assert!(
            dirty.contains(&id),
            "expected host element dirty, got {dirty:?}"
        );
    }
}
