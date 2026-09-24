//! Visual effect wrappers for views.

mod animated_opacity;
mod blur;
mod compositing_group;
mod drawing_group;
mod mask;
mod opacity;
mod shader;
mod shadowed;

#[cfg(test)]
mod tests;

pub use animated_opacity::{AnimatedOpacity, AnimatedOpacityElement};
pub use blur::{Blur, BlurElement};
pub use compositing_group::{CompositingGroup, CompositingGroupElement};
pub use drawing_group::{DrawingGroup, DrawingGroupElement};
pub use mask::{Mask, MaskElement};
pub use opacity::{Opacity, OpacityElement};
pub use shader::{ShaderEffect, ShaderEffectElement};
pub use shadowed::{Shadowed, ShadowedElement};

use crate::component::ElementNode;
use crate::component::context::BuildContext;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::View;
use crate::layout::Rect;
use crate::reconciler::Reconciler;

// Re-exports for the `tests` submodule's `use super::*;` glob, preserving
// the symbol set the original single-file `effects.rs` had at module
// scope. Production code reaches these symbols through their own canonical
// paths.
#[cfg(test)]
pub(super) use crate::animation::Curve;
#[cfg(test)]
pub(super) use crate::component::traits::Element;
#[cfg(test)]
pub(super) use crate::layout::Size;
#[cfg(test)]
pub(super) use crate::lifecycle::MountContext;
#[cfg(test)]
pub(super) use crate::render::RenderContext;
#[cfg(test)]
pub(super) use std::time::Duration;

pub(super) fn reconcile_child<Content: View>(
    view: &Content,
    element: &mut ElementNode,
    child_bounds: Rect,
    retained: &mut RetainedRemovals,
    ctx: &mut BuildContext,
) -> crate::component::RebuildOutcome {
    // Outcome-preserving single-child reconcile (audit G1 step 3): the
    // child's structural signal passes through; a type switch replaces
    // the element and reports StructureChanged.
    Reconciler::reconcile_child_outcome(view, element, child_bounds, retained, ctx)
}
