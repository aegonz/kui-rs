//! Render primitives and context for GPU drawing.
//!
//! This module provides the fundamental rendering types:
//!
//! - **Primitives**: Basic shapes ([`RectPrimitive`], [`CirclePrimitive`], [`LinePrimitive`], etc.)
//! - **Context**: [`RenderContext`] for building draw lists
//! - **Styling**: [`BoxStyle`] for rectangle styling
//!
//! # Architecture
//!
//! Components produce [`Primitive`]s through the [`RenderContext`]. These primitives
//! are collected and then submitted to the GPU renderer.
//!
//! ```text
//! Component::render() -> RenderContext -> Vec<Primitive> -> GPU
//! ```
//!
//! # Example
//!
//! ```ignore
//! use kui::render::{RenderContext, BoxStyle};
//! use kui::style::Color;
//! use kui::layout::Rect;
//!
//! fn render(ctx: &mut RenderContext, bounds: Rect) {
//!     // Simple filled rectangle
//!     ctx.fill_rect(bounds, Color::BLUE);
//!     
//!     // Styled rectangle
//!     ctx.draw_rect(bounds, &BoxStyle::new()
//!         .fill(Color::BLUE)
//!         .corner_radius(8.0));
//!     
//!     // Clipped rendering
//!     ctx.with_clip(bounds, |ctx| {
//!         ctx.fill_circle(bounds.center(), 50.0, Color::RED);
//!     });
//! }
//! ```
//!
//! # Crate-internal retained structures (KUI v2 X01)
//!
//! The retained display list and the layer-tree differ are crate-internal;
//! their internals are replaced in V4. The retained scene IR had no consumer
//! and is deleted. None of these may be named outside the crate:
//!
//! ```compile_fail,E0603
//! use kui::render::DisplayList;
//! ```
//!
//! ```compile_fail,E0603
//! use kui::render::display_list::DisplayListReplayScratch;
//! ```
//!
//! ```compile_fail,E0603
//! use kui::render::LayerTreeDiffer;
//! ```
//!
//! ```compile_fail,E0603
//! use kui::render::layer::LayerTreeDiffer;
//! ```
//!
//! The layer family and the boundary-slice recording API stay public (the
//! kui-canary `SectionCache` builds on them until V4):
//!
//! ```
//! use std::sync::Arc;
//!
//! use kui::interaction::ElementId;
//! use kui::render::{BoundaryCaptureId, Layer, LayerContent, LayerProperties, RenderContext};
//! use kui::scene::SceneId;
//!
//! fn section_cache_surface(ctx: &mut RenderContext, id: ElementId, layer: &Arc<Layer>) {
//!     let _captured = ctx.record_to_buffer(|_inner| {});
//!     // One id per capture, kept with the captured primitives.
//!     let capture = BoundaryCaptureId::next();
//!     let ((), token) = ctx.with_repaint_boundary_slice(id, capture, true, None, |_inner| {});
//!     if let Some(token) = token {
//!         ctx.submit_boundary_layer(token, Arc::clone(layer));
//!     }
//! }
//!
//! let _ = section_cache_surface;
//! let _ = LayerProperties::ROOT;
//! let _: Option<(LayerContent, SceneId)> = None;
//! ```

mod context;
pub(crate) mod display_list;
mod frame_snapshot;
pub mod golden;
mod gpu;

#[cfg(test)]
pub(crate) use gpu::TestGpuFixture;
pub mod layer;
mod primitives;
pub mod property_tree;
mod recorded;
mod shader_registry;

pub use context::{BoundarySliceToken, BoxStyle, RenderContext, ShapeBuilder};
pub(crate) use display_list::{DisplayList, DisplayListReplay, DisplayListReplayScratch};
pub use frame_snapshot::{FrameSnapshot, PendingWindowGeometry};
pub use golden::{assert_primitives_snapshot, primitive_signature};
#[expect(
    unused_imports,
    reason = "nothing outside `render::gpu` names it until the window's Paint re-arm is wired to the set"
)]
pub(crate) use gpu::Repaint;
pub use gpu::{
    PipelineDesc, PipelineKind, PipelineReady, PipelineSet, PipelineVariant, RenderWorkCounts,
    UnifiedRenderer,
};
#[cfg(any(test, feature = "test-introspection"))]
pub use gpu::{PlacedGlyphImage, placed_text_glyphs};
pub(crate) use layer::LayerTreeDiffer;
pub use layer::{Layer, LayerContent, LayerProperties};
pub use primitives::{
    BackdropBlurPrimitive, CirclePrimitive, FillRule, GroupEffect, GroupPrimitive, ImagePrimitive,
    LinePrimitive, PathCommand, PathPrimitive, Primitive, RectPrimitive, ShaderPrimitive,
    ShadowPrimitive, StaticGraphicPrimitive, TextPrimitive, VectorSupersamplingPolicy,
    structural_hash_primitives,
};
pub(crate) use primitives::{PrependedPrimitiveSource, PrimitiveSource};
pub use property_tree::{
    ClipNode, ClipNodeId, EffectNode, EffectNodeId, PropertyNodeDiff, PropertyNodeRefs,
    PropertyTreeSet, ScrollNode, ScrollNodeId, TransformNode, TransformNodeId,
};
pub use recorded::{
    BoundaryCaptureId, BoundarySlice, PrimitiveId, PrimitiveScope, RecordedPrimitives,
};
pub use shader_registry::{
    LayoutField, RegisteredShader, ShaderFlavor, ShaderId, ShaderLayout, ShaderRegistry,
    ShaderSchema, ShaderSource, ShaderUniforms, UniformField, UniformKind, emit_user_uniforms_wgsl,
    engine_preamble_wgsl,
};
