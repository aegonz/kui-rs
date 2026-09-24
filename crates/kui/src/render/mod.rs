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

mod context;
pub mod display_list;
mod frame_snapshot;
pub mod golden;
mod gpu;

#[cfg(test)]
pub(crate) use gpu::TestGpuFixture;
pub mod layer;
mod primitives;
pub mod property_tree;
mod recorded;
mod scene;
mod shader_registry;

pub use context::{BoundarySliceToken, BoxStyle, RenderContext, ShapeBuilder};
pub use display_list::{
    DisplayList, DisplayListBuilder, DisplayListReplay, DisplayListReplayScratch, DisplayOpHeader,
    DisplayOpId, DisplayOpKind, DisplayOpRef,
};
pub use frame_snapshot::{FrameSnapshot, PendingWindowGeometry};
pub use golden::{assert_primitives_snapshot, primitive_signature};
pub use gpu::UnifiedRenderer;
pub use layer::{Layer, LayerContent, LayerDiffStats, LayerProperties, LayerTreeDiffer};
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
pub use recorded::{BoundarySlice, PrimitiveId, PrimitiveScope, RecordedPrimitives};
pub use scene::{BlendMode, Scene, SceneLayer, SceneNode, ScenePaint};
pub use shader_registry::{
    LayoutField, RegisteredShader, ShaderFlavor, ShaderId, ShaderLayout, ShaderRegistry,
    ShaderSchema, ShaderSource, ShaderUniforms, UniformField, UniformKind, emit_user_uniforms_wgsl,
    engine_preamble_wgsl,
};
