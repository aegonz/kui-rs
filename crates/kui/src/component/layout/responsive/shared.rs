//! Shared helpers used across the responsive layout siblings.

use crate::component::traits::AnyElement;
use crate::overlay::OverlayRequest;
use crate::responsive::{Responsive, StyleContext};

use crate::layout::Length;

#[derive(Clone, Copy)]
pub(super) enum AxisKind {
    Inline,
    Block,
}

pub(super) fn resolve_length(
    responsive: Option<&Responsive<Length>>,
    ctx: &StyleContext,
    axis: AxisKind,
) -> Option<f32> {
    let parent = match axis {
        AxisKind::Inline => ctx.container.inline_size,
        AxisKind::Block => ctx.container.block_size,
    };
    responsive.and_then(|value| value.resolve(ctx).resolve(parent))
}

pub(super) fn clamp_dimension(value: f32, min: Option<f32>, max: Option<f32>) -> f32 {
    value.clamp(min.unwrap_or(0.0), max.unwrap_or(f32::INFINITY))
}

pub(super) fn collect_overlay_requests_recursive(
    element: &dyn AnyElement,
    requests: &mut Vec<OverlayRequest>,
) {
    element.collect_overlay_requests(requests);
    if !element.allows_overlay_descendant_collection() {
        return;
    }
    for child in element.children() {
        collect_overlay_requests_recursive(child.as_ref(), requests);
    }
}
