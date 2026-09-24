//! Animated value, transition, and matched-geometry effect modifiers.
//!
//! Provides [`AnimationModifiers`], one slice of the modifier API. See
//! [`super`] for the full surface; importing [`super::ViewExt`]
//! alone is not enough to call these methods — each sub-trait must
//! be in scope.

use crate::animation::{
    AnimationPolicy, AnimationSpec, MatchedGeometryKey, MatchedGeometryNamespace, Transaction,
    Transition,
};
use crate::component::layout::{
    AnimatedOpacity, AnimationModifier, AnimationPolicyProvider, MatchedGeometryEffect,
    TransactionModifier, TransformEffect, TransitionView,
};
use crate::component::traits::View;
use crate::composites::{AnimatedSize, SizeAxes};
use crate::layout::Point;

/// Animated value, transition, and matched-geometry effect modifiers.
///
/// Auto-implemented for every [`View`]. Importing this trait brings the
/// methods below into scope; importing only [`super::ViewExt`] does not.
pub trait AnimationModifiers: View + Sized {
    /// Animate this view's rendered opacity to `opacity`.
    #[inline]
    fn animated_opacity(self, opacity: f32, animation: AnimationSpec) -> AnimatedOpacity<Self> {
        AnimatedOpacity::new(self, opacity, animation)
    }

    /// Animate this view's reported size when its intrinsic size changes.
    ///
    /// The wrapped view renders at its intrinsic size each frame so its
    /// inner content does not reflow during the animation; the wrapper
    /// crops to the animated bounds. Honors [`AnimationPolicy`] on the
    /// `Layout` channel — `Disabled` or `ReducedMotion` snap.
    #[inline]
    fn animated_size(self, animation: AnimationSpec) -> AnimatedSize<Self> {
        AnimatedSize::new(self, animation)
    }

    /// Animate this view's reported size, restricted to the chosen axes.
    /// See [`Self::animated_size`].
    #[inline]
    fn animated_size_axes(self, animation: AnimationSpec, axes: SizeAxes) -> AnimatedSize<Self> {
        AnimatedSize::new(self, animation).axes(axes)
    }

    /// Apply an implicit animation when `value` changes.
    #[inline]
    fn animation<Value>(
        self,
        animation: AnimationSpec,
        value: Value,
    ) -> AnimationModifier<Self, Value>
    where
        Value: Clone + PartialEq + Send + Sync + 'static,
    {
        AnimationModifier::new(self, animation, value)
    }

    /// Edit the inherited animation transaction for this subtree.
    #[inline]
    fn transaction(
        self,
        edit: impl Fn(&mut Transaction) + Send + Sync + 'static,
    ) -> TransactionModifier<Self> {
        TransactionModifier::new(self, edit)
    }

    /// Provide an animation policy to this subtree.
    #[inline]
    fn animation_policy(self, policy: AnimationPolicy) -> AnimationPolicyProvider<Self> {
        AnimationPolicyProvider::new(self, policy)
    }

    /// Apply an insertion/removal transition description.
    #[inline]
    fn transition(self, transition: Transition) -> TransitionView<Self> {
        TransitionView::new(self, transition)
    }

    /// Apply an animatable offset transform.
    #[inline]
    fn offset(self, x: f32, y: f32) -> TransformEffect<Self> {
        TransformEffect::new(self, Point::new(x, y), 1.0, 0.0)
    }

    /// Apply an animatable scale transform around the view center.
    #[inline]
    fn scale_effect(self, scale: f32) -> TransformEffect<Self> {
        TransformEffect::new(self, Point::ZERO, scale, 0.0)
    }

    /// Apply an animatable rotation transform in radians around the view center.
    #[inline]
    fn rotation_effect(self, radians: f32) -> TransformEffect<Self> {
        TransformEffect::new(self, Point::ZERO, 1.0, radians)
    }

    /// Apply a matched-geometry identity.
    #[inline]
    fn matched_geometry_effect(
        self,
        namespace: MatchedGeometryNamespace,
        id: impl std::hash::Hash,
    ) -> MatchedGeometryEffect<Self> {
        MatchedGeometryEffect::new(self, MatchedGeometryKey::new(id, namespace))
    }

    /// Apply a matched-geometry source identity.
    #[inline]
    fn matched_geometry_source(
        self,
        namespace: MatchedGeometryNamespace,
        id: impl std::hash::Hash,
    ) -> MatchedGeometryEffect<Self> {
        MatchedGeometryEffect::new(self, MatchedGeometryKey::new(id, namespace)).source()
    }

    /// Apply a matched-geometry destination identity.
    #[inline]
    fn matched_geometry_destination(
        self,
        namespace: MatchedGeometryNamespace,
        id: impl std::hash::Hash,
    ) -> MatchedGeometryEffect<Self> {
        MatchedGeometryEffect::new(self, MatchedGeometryKey::new(id, namespace)).destination()
    }
}

impl<V: View + Sized> AnimationModifiers for V {}
