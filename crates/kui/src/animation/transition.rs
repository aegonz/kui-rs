use std::sync::Arc;

use crate::layout::{Point, Size, Transform2D};

/// Edge used by move and push transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// Top edge.
    Top,
    /// Bottom edge.
    Bottom,
    /// Leading/left edge.
    Leading,
    /// Trailing/right edge.
    Trailing,
}

impl Edge {
    /// Offset of an edge for a view of the given `size`.
    #[inline]
    pub fn offset_for_size(self, size: Size) -> Point {
        match self {
            Self::Top => Point::new(0.0, -size.height),
            Self::Bottom => Point::new(0.0, size.height),
            Self::Leading => Point::new(-size.width, 0.0),
            Self::Trailing => Point::new(size.width, 0.0),
        }
    }
}

/// Whether a transition is entering or exiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionPhase {
    /// Inserting into the tree.
    Insertion,
    /// Removing from the tree.
    Removal,
}

/// Render effect produced by a transition at a sampled progress value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionEffect {
    /// Opacity multiplier.
    pub opacity: f32,
    /// Transform to apply before rendering.
    pub transform: Transform2D,
    /// Blur radius (px) applied to the transitioning content.
    pub blur: f32,
}

impl TransitionEffect {
    /// Identity transition effect.
    pub const IDENTITY: Self = Self {
        opacity: 1.0,
        transform: Transform2D::IDENTITY,
        blur: 0.0,
    };

    fn combined(self, other: Self) -> Self {
        Self {
            opacity: self.opacity * other.opacity,
            transform: self.transform.then(&other.transform),
            blur: self.blur + other.blur,
        }
    }
}

/// Anchor point for [`Transition::scale_anchored`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionScale {
    /// Scale factor at the start of the transition.
    pub factor: f32,
    /// Anchor point as `(x, y)` fractions of the view's size.
    pub anchor: (f32, f32),
}

impl TransitionScale {
    /// Centered scale.
    #[inline]
    pub const fn centered(factor: f32) -> Self {
        Self {
            factor,
            anchor: (0.5, 0.5),
        }
    }

    /// Scale around an arbitrary anchor.
    #[inline]
    pub const fn anchored(factor: f32, anchor: (f32, f32)) -> Self {
        Self { factor, anchor }
    }
}

/// Strength of a blur transition (radius in points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlurAmount(pub f32);

/// Custom transition effect computed from progress alone.
pub type ModifierFn = Arc<dyn Fn(f32, Size) -> TransitionEffect + Send + Sync>;

/// View insertion/removal transition.
#[derive(Clone)]
pub enum Transition {
    /// No visual transition.
    Identity,
    /// Fade in/out.
    Opacity,
    /// Scale from/to the supplied factor (centered).
    Scale(f32),
    /// Scale from/to the supplied factor with an anchor.
    AnchoredScale(TransitionScale),
    /// Offset from/to the supplied point.
    Offset(Point),
    /// Move from/to an edge of the view's size.
    MoveFrom(Edge),
    /// Push: insertion slides in from `edge`; removal slides out to the
    /// opposite edge.
    Push(Edge),
    /// Slide: convenience wrapper for the SwiftUI `.slide` transition
    /// (insert from leading, remove to trailing).
    Slide,
    /// Blur with the given peak radius.
    Blur(BlurAmount),
    /// Expand from a fractional scale (insertion grows, removal shrinks).
    ExpandFrom(f32),
    /// Custom transition computed from a progress sample.
    Modifier {
        /// Effect at the active end of the transition (`amount = 1.0`).
        active: ModifierFn,
        /// Effect at the identity end of the transition (`amount = 0.0`).
        identity: ModifierFn,
    },
    /// Combine two transitions.
    Combined(Box<Transition>, Box<Transition>),
    /// Use different transitions for insertion and removal.
    Asymmetric {
        /// Insertion transition.
        insertion: Box<Transition>,
        /// Removal transition.
        removal: Box<Transition>,
    },
}

impl std::fmt::Debug for Transition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Identity => f.write_str("Identity"),
            Self::Opacity => f.write_str("Opacity"),
            Self::Scale(s) => write!(f, "Scale({s})"),
            Self::AnchoredScale(s) => write!(f, "AnchoredScale({s:?})"),
            Self::Offset(p) => write!(f, "Offset({p:?})"),
            Self::MoveFrom(e) => write!(f, "MoveFrom({e:?})"),
            Self::Push(e) => write!(f, "Push({e:?})"),
            Self::Slide => f.write_str("Slide"),
            Self::Blur(b) => write!(f, "Blur({b:?})"),
            Self::ExpandFrom(s) => write!(f, "ExpandFrom({s})"),
            Self::Modifier { .. } => f.write_str("Modifier"),
            Self::Combined(a, b) => write!(f, "Combined({a:?}, {b:?})"),
            Self::Asymmetric { insertion, removal } => {
                write!(f, "Asymmetric({insertion:?}, {removal:?})")
            }
        }
    }
}

impl PartialEq for Transition {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Identity, Self::Identity)
            | (Self::Opacity, Self::Opacity)
            | (Self::Slide, Self::Slide) => true,
            (Self::Scale(a), Self::Scale(b)) => a == b,
            (Self::AnchoredScale(a), Self::AnchoredScale(b)) => a == b,
            (Self::Offset(a), Self::Offset(b)) => a == b,
            (Self::MoveFrom(a), Self::MoveFrom(b)) | (Self::Push(a), Self::Push(b)) => a == b,
            (Self::Blur(a), Self::Blur(b)) => a == b,
            (Self::ExpandFrom(a), Self::ExpandFrom(b)) => a == b,
            (Self::Combined(a1, a2), Self::Combined(b1, b2)) => a1 == b1 && a2 == b2,
            (
                Self::Asymmetric {
                    insertion: ai,
                    removal: ar,
                },
                Self::Asymmetric {
                    insertion: bi,
                    removal: br,
                },
            ) => ai == bi && ar == br,
            // Modifier transitions use identity comparison via Arc pointer.
            (
                Self::Modifier {
                    active: a1,
                    identity: i1,
                },
                Self::Modifier {
                    active: a2,
                    identity: i2,
                },
            ) => Arc::ptr_eq(a1, a2) && Arc::ptr_eq(i1, i2),
            _ => false,
        }
    }
}

impl Transition {
    /// Identity transition.
    #[inline]
    pub const fn identity() -> Self {
        Self::Identity
    }

    /// Opacity transition.
    #[inline]
    pub const fn opacity() -> Self {
        Self::Opacity
    }

    /// Scale transition (centered).
    #[inline]
    pub const fn scale(factor: f32) -> Self {
        Self::Scale(factor)
    }

    /// Scale transition around `anchor` (`(0,0)` is top-left, `(1,1)` is
    /// bottom-right).
    #[inline]
    pub const fn scale_anchored(factor: f32, anchor: (f32, f32)) -> Self {
        Self::AnchoredScale(TransitionScale { factor, anchor })
    }

    /// Offset transition.
    #[inline]
    pub const fn offset(offset: Point) -> Self {
        Self::Offset(offset)
    }

    /// Move transition from an edge.
    #[inline]
    pub const fn move_from(edge: Edge) -> Self {
        Self::MoveFrom(edge)
    }

    /// Push transition: insertion enters from `edge`, removal exits to the
    /// opposite edge.
    #[inline]
    pub const fn push(edge: Edge) -> Self {
        Self::Push(edge)
    }

    /// SwiftUI-style `.slide` transition: insert from leading, remove to
    /// trailing.
    #[inline]
    pub fn slide() -> Self {
        Self::Slide
    }

    /// Blur transition with peak radius `radius`.
    #[inline]
    pub const fn blur(radius: f32) -> Self {
        Self::Blur(BlurAmount(radius))
    }

    /// Expand from `initial_scale` (centered). Symmetric to scale but
    /// reads more naturally for "grow into / shrink out of".
    #[inline]
    pub const fn expand_from(initial_scale: f32) -> Self {
        Self::ExpandFrom(initial_scale)
    }

    /// Combine two transitions.
    #[inline]
    #[must_use]
    pub fn combined(self, other: Self) -> Self {
        Self::Combined(Box::new(self), Box::new(other))
    }

    /// Asymmetric insertion/removal transition.
    #[inline]
    pub fn asymmetric(insertion: Self, removal: Self) -> Self {
        Self::Asymmetric {
            insertion: Box::new(insertion),
            removal: Box::new(removal),
        }
    }

    /// Custom transition described by `active` (the "active" effect at full
    /// transition strength) and `identity` (the rest position).
    pub fn modifier<A, I>(active: A, identity: I) -> Self
    where
        A: Fn(f32, Size) -> TransitionEffect + Send + Sync + 'static,
        I: Fn(f32, Size) -> TransitionEffect + Send + Sync + 'static,
    {
        Self::Modifier {
            active: Arc::new(active),
            identity: Arc::new(identity),
        }
    }

    /// Resolve the phase-specific transition.
    pub fn for_phase(&self, phase: TransitionPhase) -> &Self {
        match (self, phase) {
            (Self::Asymmetric { insertion, .. }, TransitionPhase::Insertion) => insertion,
            (Self::Asymmetric { removal, .. }, TransitionPhase::Removal) => removal,
            _ => self,
        }
    }

    /// Compute the render effect for sampled progress. Transform and numeric
    /// effects preserve progress outside `0.0..=1.0`; opacity clamps here at
    /// its bounded semantic sink.
    pub fn effect(&self, phase: TransitionPhase, progress: f32, size: Size) -> TransitionEffect {
        // `amount` is how much "active" we still are: 1 at the far end of
        // the transition, 0 at identity.
        let amount = match phase {
            TransitionPhase::Insertion => 1.0 - progress,
            TransitionPhase::Removal => progress,
        };

        match self.for_phase(phase) {
            Self::Identity => TransitionEffect::IDENTITY,
            Self::Opacity => TransitionEffect {
                opacity: (1.0 - amount).clamp(0.0, 1.0),
                transform: Transform2D::IDENTITY,
                blur: 0.0,
            },
            Self::Scale(initial) => {
                let scale = 1.0 + (*initial - 1.0) * amount;
                TransitionEffect {
                    opacity: 1.0,
                    transform: Transform2D::translate(size.width * 0.5, size.height * 0.5)
                        .then(&Transform2D::scale_uniform(scale))
                        .then(&Transform2D::translate(
                            -size.width * 0.5,
                            -size.height * 0.5,
                        )),
                    blur: 0.0,
                }
            }
            Self::AnchoredScale(scale_spec) => {
                let scale = 1.0 + (scale_spec.factor - 1.0) * amount;
                let pivot_x = size.width * scale_spec.anchor.0;
                let pivot_y = size.height * scale_spec.anchor.1;
                TransitionEffect {
                    opacity: 1.0,
                    transform: Transform2D::translate(pivot_x, pivot_y)
                        .then(&Transform2D::scale_uniform(scale))
                        .then(&Transform2D::translate(-pivot_x, -pivot_y)),
                    blur: 0.0,
                }
            }
            Self::Offset(offset) => TransitionEffect {
                opacity: 1.0,
                transform: Transform2D::from_translation(Point::new(
                    offset.x * amount,
                    offset.y * amount,
                )),
                blur: 0.0,
            },
            Self::MoveFrom(edge) => {
                let offset = edge.offset_for_size(size);
                Self::Offset(offset).effect(phase, progress, size)
            }
            Self::Push(edge) => {
                let edge_offset = edge.offset_for_size(size);
                let offset = match phase {
                    // Coming in from `edge`.
                    TransitionPhase::Insertion => edge_offset,
                    // Going out to the opposite edge.
                    TransitionPhase::Removal => Point::new(-edge_offset.x, -edge_offset.y),
                };
                Self::Offset(offset).effect(phase, progress, size)
            }
            Self::Slide => {
                let inner = match phase {
                    TransitionPhase::Insertion => Self::MoveFrom(Edge::Leading),
                    TransitionPhase::Removal => Self::MoveFrom(Edge::Trailing),
                };
                inner.effect(phase, progress, size)
            }
            Self::Blur(BlurAmount(radius)) => TransitionEffect {
                opacity: 1.0,
                transform: Transform2D::IDENTITY,
                blur: radius * amount,
            },
            Self::ExpandFrom(initial) => Self::Scale(*initial).effect(phase, progress, size),
            Self::Modifier { active, identity } => {
                let active_effect = active(amount, size);
                let identity_effect = identity(amount, size);
                blend_effects(identity_effect, active_effect, amount)
            }
            Self::Combined(first, second) => first
                .effect(phase, progress, size)
                .combined(second.effect(phase, progress, size)),
            Self::Asymmetric { .. } => unreachable!("for_phase removes Asymmetric"),
        }
    }
}

fn blend_effects(a: TransitionEffect, b: TransitionEffect, t: f32) -> TransitionEffect {
    TransitionEffect {
        opacity: (a.opacity + (b.opacity - a.opacity) * t).clamp(0.0, 1.0),
        transform: if t < 0.5 { a.transform } else { b.transform },
        blur: a.blur + (b.blur - a.blur) * t,
    }
}

impl Default for Transition {
    #[inline]
    fn default() -> Self {
        Self::Identity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_transition_maps_insert_and_remove() {
        let size = Size::new(100.0, 50.0);

        assert_eq!(
            Transition::opacity()
                .effect(TransitionPhase::Insertion, 0.25, size)
                .opacity,
            0.25
        );
        assert_eq!(
            Transition::opacity()
                .effect(TransitionPhase::Removal, 0.25, size)
                .opacity,
            0.75
        );
    }

    #[test]
    fn combined_transition_multiplies_opacity() {
        let effect = Transition::opacity()
            .combined(Transition::scale(0.9))
            .effect(TransitionPhase::Insertion, 0.5, Size::new(10.0, 10.0));

        assert_eq!(effect.opacity, 0.5);
        assert_ne!(effect.transform, Transform2D::IDENTITY);
    }

    #[test]
    fn slide_inserts_from_leading_and_removes_to_trailing() {
        let size = Size::new(100.0, 20.0);
        let insert = Transition::slide().effect(TransitionPhase::Insertion, 0.0, size);
        let remove = Transition::slide().effect(TransitionPhase::Removal, 1.0, size);
        // At the start of insertion the view is far off to the left; at the end
        // of removal it has slid off to the right.
        assert_ne!(insert.transform, Transform2D::IDENTITY);
        assert_ne!(remove.transform, Transform2D::IDENTITY);
    }

    #[test]
    fn push_uses_opposite_edge_for_removal() {
        let size = Size::new(100.0, 50.0);
        let inserted = Transition::push(Edge::Leading)
            .effect(TransitionPhase::Insertion, 0.0, size)
            .transform;
        let removed = Transition::push(Edge::Leading)
            .effect(TransitionPhase::Removal, 1.0, size)
            .transform;
        assert_ne!(inserted, removed);
    }

    #[test]
    fn blur_radius_scales_with_amount() {
        let size = Size::new(10.0, 10.0);
        let half = Transition::blur(20.0)
            .effect(TransitionPhase::Insertion, 0.5, size)
            .blur;
        let full = Transition::blur(20.0)
            .effect(TransitionPhase::Insertion, 0.0, size)
            .blur;
        assert!((half - 10.0).abs() < 1e-3);
        assert!((full - 20.0).abs() < 1e-3);
    }

    #[test]
    fn expand_from_matches_scale() {
        let size = Size::new(10.0, 10.0);
        assert_eq!(
            Transition::expand_from(0.5).effect(TransitionPhase::Insertion, 0.5, size),
            Transition::scale(0.5).effect(TransitionPhase::Insertion, 0.5, size)
        );
    }

    #[test]
    fn anchored_scale_uses_supplied_anchor() {
        let size = Size::new(100.0, 100.0);
        let centered = Transition::scale(0.5).effect(TransitionPhase::Insertion, 0.0, size);
        let anchored = Transition::scale_anchored(0.5, (0.0, 0.0)).effect(
            TransitionPhase::Insertion,
            0.0,
            size,
        );
        assert_ne!(centered.transform, anchored.transform);
    }

    #[test]
    fn modifier_transition_invokes_callbacks() {
        let size = Size::new(10.0, 10.0);
        let transition = Transition::modifier(
            |_amount, _size| TransitionEffect {
                opacity: 0.0,
                transform: Transform2D::IDENTITY,
                blur: 4.0,
            },
            |_amount, _size| TransitionEffect::IDENTITY,
        );
        let effect = transition.effect(TransitionPhase::Insertion, 0.5, size);
        assert!(effect.blur > 0.0 && effect.blur < 4.0);
    }

    #[test]
    fn transition_transform_preserves_overshooting_progress() {
        let effect =
            Transition::scale(0.5).effect(TransitionPhase::Insertion, 1.25, Size::new(0.0, 0.0));

        assert_eq!(
            effect.transform.transform_point(Point::new(8.0, 0.0)),
            Point::new(9.0, 0.0),
        );
    }

    #[test]
    fn bounded_opacity_sink_still_clamps() {
        let transition = Transition::opacity();
        let size = Size::new(10.0, 10.0);

        assert_eq!(
            transition
                .effect(TransitionPhase::Insertion, -0.25, size)
                .opacity,
            0.0,
        );
        assert_eq!(
            transition
                .effect(TransitionPhase::Insertion, 1.25, size)
                .opacity,
            1.0,
        );
    }
}
