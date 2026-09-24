//! Retained scene IR for the renderer migration path.
//!
//! The current renderer still consumes [`Primitive`] lists. This module gives
//! components and asset importers a more expressive target that can grow toward
//! Vello/Peniko-style rendering concepts without forcing every primitive API to
//! change at once.

use crate::layout::{Rect, Transform2D};
use crate::style::Color;

use super::Primitive;

/// Scene blend mode.
///
/// NOTE: only [`BlendMode::Normal`] is implemented by the
/// primitive-flatten path ([`Scene::to_primitives`]); other modes have
/// no `Primitive` representation yet and trip a `debug_assert` there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendMode {
    /// Source over destination.
    #[default]
    Normal,
    /// Multiply blend mode.
    Multiply,
    /// Screen blend mode.
    Screen,
    /// Overlay blend mode.
    Overlay,
}

/// Solid/image paint placeholder for scene-backed rendering.
///
/// Gradient fills live on `style::Paint` (which plumbs through `Primitive`);
/// `ScenePaint` is a placeholder for the eventual scene IR migration and
/// only keeps the variants currently consumed (solid + image).
#[derive(Debug, Clone, PartialEq)]
pub enum ScenePaint {
    /// Solid color paint.
    Solid(Color),
    /// Image paint by asset key.
    Image(String),
}

/// A scene layer with transform, clipping, opacity, and blend metadata.
#[derive(Debug, Clone)]
pub struct SceneLayer {
    /// Layer transform.
    pub transform: Transform2D,
    /// Rectangular clip.
    pub clip: Option<Rect>,
    /// Layer opacity.
    pub opacity: f32,
    /// Blend mode. Only [`BlendMode::Normal`] flattens; see [`BlendMode`].
    pub blend_mode: BlendMode,
    /// Child nodes.
    pub nodes: Vec<SceneNode>,
}

impl Default for SceneLayer {
    fn default() -> Self {
        Self {
            transform: Transform2D::IDENTITY,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            nodes: Vec::new(),
        }
    }
}

/// One scene node.
#[derive(Debug, Clone)]
pub enum SceneNode {
    /// Existing primitive during migration.
    Primitive(Primitive),
    /// Nested layer.
    Layer(SceneLayer),
}

/// Retained scene document.
#[derive(Debug, Clone, Default)]
pub struct Scene {
    nodes: Vec<SceneNode>,
}

impl Scene {
    /// Create an empty scene.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a scene from legacy primitives.
    #[inline]
    pub fn from_primitives(primitives: Vec<Primitive>) -> Self {
        Self {
            nodes: primitives.into_iter().map(SceneNode::Primitive).collect(),
        }
    }

    /// Add one node.
    #[inline]
    pub fn push(&mut self, node: SceneNode) {
        self.nodes.push(node);
    }

    /// Scene nodes.
    #[inline]
    pub fn nodes(&self) -> &[SceneNode] {
        &self.nodes
    }

    /// Flatten all legacy primitives in insertion order.
    pub fn to_primitives(&self) -> Vec<Primitive> {
        let mut primitives = Vec::new();
        for node in &self.nodes {
            flatten_node(node, &mut primitives);
        }
        primitives
    }
}

fn flatten_node(node: &SceneNode, primitives: &mut Vec<Primitive>) {
    match node {
        SceneNode::Primitive(primitive) => primitives.push(primitive.clone()),
        SceneNode::Layer(layer) => {
            // Blend modes have no `Primitive` equivalent yet — the
            // flatten silently renders Normal. Surface the gap loudly
            // in debug builds instead of silently mis-compositing
            // (audit J10b).
            debug_assert!(
                layer.blend_mode == BlendMode::Normal,
                "Scene::to_primitives: blend mode {:?} is not implemented by the                  primitive flatten; the layer renders as BlendMode::Normal",
                layer.blend_mode
            );
            let mut children = Vec::new();
            for node in &layer.nodes {
                flatten_node(node, &mut children);
            }
            // Apply the layer transform to the flattened children
            // (audit J10b — it was previously dropped). Inner layers
            // have already folded their transform into the children by
            // the time this (outer) layer applies its own, so the outer
            // transform must compose on the PARENT side — world =
            // outer ∘ inner — via `pre_transformed`. Plain `transformed`
            // composes on the local side (outer-first), which is wrong
            // for any non-commuting pair (audit J10).
            if !layer.transform.is_identity() {
                for primitive in &mut children {
                    *primitive = primitive.pre_transformed(&layer.transform);
                }
            }
            if layer.opacity < 1.0 {
                for primitive in &mut children {
                    primitive.multiply_opacity(layer.opacity);
                }
            }
            if let Some(clip) = layer.clip {
                // The clip is layer-local, so it transforms with the
                // children. `transform_rect` is the axis-aligned image
                // of the rect — exact for translate/scale; a rotated
                // layer clip degrades to its AABB (the flatten target
                // has no rotated-clip representation).
                let clip = if layer.transform.is_identity() {
                    clip
                } else {
                    layer.transform.transform_rect(clip)
                };
                primitives.push(Primitive::clipped_group(children, clip));
            } else {
                primitives.extend(children);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Rect;

    #[test]
    fn scene_flattens_layer_opacity_and_clip_to_primitives() {
        let mut layer = SceneLayer {
            opacity: 0.5,
            clip: Some(Rect::from_xywh(0.0, 0.0, 10.0, 10.0)),
            ..SceneLayer::default()
        };
        layer
            .nodes
            .push(SceneNode::Primitive(Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Color::WHITE,
            )));
        let mut scene = Scene::new();
        scene.push(SceneNode::Layer(layer));

        let primitives = scene.to_primitives();

        let [Primitive::Group(group)] = primitives.as_slice() else {
            panic!("expected clipped group");
        };
        let [Primitive::Rect(rect)] = group.primitives.as_slice() else {
            panic!("expected rect");
        };
        assert_eq!(
            rect.fill,
            Some(crate::style::Paint::Solid(Color::rgba(255, 255, 255, 127)))
        );
    }

    /// Audit J10b: `to_primitives` must apply `layer.transform` to the
    /// flattened children (and the clip), not silently drop it.
    #[test]
    fn scene_flattens_layer_transform_into_primitives() {
        let mut layer = SceneLayer {
            transform: Transform2D::translate(100.0, 50.0),
            ..SceneLayer::default()
        };
        layer
            .nodes
            .push(SceneNode::Primitive(Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Color::WHITE,
            )));
        let mut scene = Scene::new();
        scene.push(SceneNode::Layer(layer));

        let primitives = scene.to_primitives();
        let [Primitive::Rect(rect)] = primitives.as_slice() else {
            panic!("expected one rect");
        };
        assert_eq!(
            rect.world_bounds(),
            Rect::from_xywh(100.0, 50.0, 10.0, 10.0),
            "layer transform must reach the flattened primitive"
        );
    }

    /// Layer-local clips translate together with the children.
    #[test]
    fn scene_transforms_the_clip_with_the_children() {
        let mut layer = SceneLayer {
            transform: Transform2D::translate(20.0, 0.0),
            clip: Some(Rect::from_xywh(0.0, 0.0, 5.0, 5.0)),
            ..SceneLayer::default()
        };
        layer
            .nodes
            .push(SceneNode::Primitive(Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Color::WHITE,
            )));
        let mut scene = Scene::new();
        scene.push(SceneNode::Layer(layer));

        let primitives = scene.to_primitives();
        let [Primitive::Group(group)] = primitives.as_slice() else {
            panic!("expected clipped group");
        };
        assert_eq!(
            group.clip,
            Some(Rect::from_xywh(20.0, 0.0, 5.0, 5.0)),
            "clip is layer-local and must transform with the children"
        );
    }

    /// Nested layers compose their transforms inner-first: the world
    /// mapping is `outer ∘ inner`, so for outer = translate(10, 0) and
    /// inner = scale(2) a unit-origin rect lands at x = 10, not x = 20.
    /// The pair is deliberately NON-commuting — a translate∘translate
    /// fixture cannot distinguish the fold direction (audit J10).
    #[test]
    fn scene_composes_nested_layer_transforms() {
        let mut inner = SceneLayer {
            transform: Transform2D::scale(2.0, 2.0),
            ..SceneLayer::default()
        };
        inner
            .nodes
            .push(SceneNode::Primitive(Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Color::WHITE,
            )));
        let mut outer = SceneLayer {
            transform: Transform2D::translate(10.0, 0.0),
            ..SceneLayer::default()
        };
        outer.nodes.push(SceneNode::Layer(inner));
        let mut scene = Scene::new();
        scene.push(SceneNode::Layer(outer));

        let primitives = scene.to_primitives();
        let [Primitive::Rect(rect)] = primitives.as_slice() else {
            panic!("expected one rect");
        };
        assert_eq!(
            rect.world_bounds(),
            Rect::from_xywh(10.0, 0.0, 20.0, 20.0),
            "nested layer transforms must compose inner-first \
             (world = outer ∘ inner)"
        );
    }

    /// The clip fold must agree with the geometry fold under nested
    /// non-commuting transforms: an inner-layer-local clip maps through
    /// `outer ∘ inner` exactly like the children it clips (audit J10).
    #[test]
    fn scene_composes_nested_clip_with_non_commuting_transforms() {
        let mut inner = SceneLayer {
            transform: Transform2D::scale(2.0, 2.0),
            clip: Some(Rect::from_xywh(0.0, 0.0, 5.0, 5.0)),
            ..SceneLayer::default()
        };
        inner
            .nodes
            .push(SceneNode::Primitive(Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Color::WHITE,
            )));
        let mut outer = SceneLayer {
            transform: Transform2D::translate(10.0, 0.0),
            ..SceneLayer::default()
        };
        outer.nodes.push(SceneNode::Layer(inner));
        let mut scene = Scene::new();
        scene.push(SceneNode::Layer(outer));

        let primitives = scene.to_primitives();
        let [Primitive::Group(group)] = primitives.as_slice() else {
            panic!("expected clipped group");
        };
        assert_eq!(
            group.clip,
            Some(Rect::from_xywh(10.0, 0.0, 10.0, 10.0)),
            "inner-layer clip maps through outer ∘ inner"
        );
        let [Primitive::Rect(rect)] = group.primitives.as_slice() else {
            panic!("expected rect inside the clipped group");
        };
        assert_eq!(
            rect.world_bounds(),
            Rect::from_xywh(10.0, 0.0, 20.0, 20.0),
            "clipped children compose the same way as the clip"
        );
    }
}
