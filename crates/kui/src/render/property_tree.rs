//! Retained render property trees.
//!
//! This module is the first structural rendering foundation for moving KUI
//! away from ad hoc per-frame clip / transform / effect stacks. Trees are
//! stored as flat vectors with stable per-frame node ids, matching the shape
//! used by modern retained renderers: layers and future display-list ops can
//! carry cheap node references instead of baking every property into the
//! primitive stream.

use rustc_hash::FxHashMap;

use crate::interaction::ElementId;
use crate::layout::{Point, Rect, Transform2D};

macro_rules! node_id {
    ($name:ident) => {
        #[doc = "Index into a property-tree node array."]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name(usize);

        impl $name {
            /// Root node id. The root is always index zero.
            pub const ROOT: Self = Self(0);

            /// Map this id to its slot in the backing vector.
            ///
            /// IDs are stored 1-based (`ROOT = 0`, first appended node `= 1`)
            /// while the backing vector is 0-based, so non-root ids map to
            /// `index - 1`. Returns `None` for [`Self::ROOT`] so callers
            /// uniformly route the root case through the static fallback
            /// rather than a separate `id == ROOT` branch.
            #[inline]
            const fn slot(self) -> Option<usize> {
                match self.0 {
                    0 => None,
                    n => Some(n - 1),
                }
            }
        }
    };
}

node_id!(TransformNodeId);
node_id!(ClipNodeId);
node_id!(EffectNodeId);
node_id!(ScrollNodeId);

/// Property-node references attached to a layer or future display-list op.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PropertyNodeRefs {
    /// Cumulative transform space for the drawing command.
    pub transform: TransformNodeId,
    /// Active clip node, or the unclipped root.
    pub clip: ClipNodeId,
    /// Active effect node.
    pub effect: EffectNodeId,
    /// Active scroll node.
    pub scroll: ScrollNodeId,
}

impl PropertyNodeRefs {
    /// Root property refs: identity transform, no clip, full opacity, no scroll.
    pub const ROOT: Self = Self {
        transform: TransformNodeId::ROOT,
        clip: ClipNodeId::ROOT,
        effect: EffectNodeId::ROOT,
        scroll: ScrollNodeId::ROOT,
    };
}

/// A transform-tree node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformNode {
    /// Parent transform.
    pub parent: Option<TransformNodeId>,
    /// Local transform relative to `parent`.
    pub local: Transform2D,
    /// Cumulative transform from local space to world space.
    pub world: Transform2D,
    /// Producing element, when this node came from an element boundary.
    pub owner: Option<ElementId>,
}

/// A clip-tree node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipNode {
    /// Parent clip.
    pub parent: Option<ClipNodeId>,
    /// Transform space for `local_rect`.
    pub transform: TransformNodeId,
    /// Local clip rectangle before transform.
    pub local_rect: Rect,
    /// Cumulative world-space clip. `None` means unclipped.
    pub world_clip: Option<Rect>,
    /// Producing element, when this node came from an element boundary.
    pub owner: Option<ElementId>,
}

/// An effect-tree node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectNode {
    /// Parent effect.
    pub parent: Option<EffectNodeId>,
    /// Local opacity contribution.
    pub local_opacity: f32,
    /// Cumulative opacity after applying parent effects.
    pub opacity: f32,
    /// Producing element, when this node came from an element boundary.
    pub owner: Option<ElementId>,
}

/// A scroll-tree node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollNode {
    /// Parent scroll node.
    pub parent: Option<ScrollNodeId>,
    /// Local scroll offset contributed by this node.
    pub local_offset: Point,
    /// Cumulative scroll offset.
    pub offset: Point,
    /// Visible viewport in this scroll node's local space.
    pub viewport: Rect,
    /// Scrollable content bounds in this scroll node's local space.
    pub content_bounds: Rect,
    /// Producing element, when this node came from an element boundary.
    pub owner: Option<ElementId>,
}

/// Flat render property-tree set for a frame.
#[derive(Debug, Clone)]
pub struct PropertyTreeSet {
    transforms: Vec<TransformNode>,
    clips: Vec<ClipNode>,
    effects: Vec<EffectNode>,
    scrolls: Vec<ScrollNode>,
    element_refs: FxHashMap<ElementId, PropertyNodeRefs>,
}

impl Default for PropertyTreeSet {
    fn default() -> Self {
        Self::new()
    }
}

impl PropertyTreeSet {
    /// Create a tree set containing only root property nodes.
    #[must_use]
    pub fn new() -> Self {
        Self {
            transforms: Vec::new(),
            clips: Vec::new(),
            effects: Vec::new(),
            scrolls: Vec::new(),
            element_refs: FxHashMap::default(),
        }
    }

    /// Root property refs for this tree set.
    #[inline]
    #[must_use]
    pub const fn root_refs(&self) -> PropertyNodeRefs {
        PropertyNodeRefs::ROOT
    }

    /// Clear all non-root nodes while retaining backing allocation.
    pub fn clear(&mut self) {
        self.transforms.clear();
        self.clips.clear();
        self.effects.clear();
        self.scrolls.clear();
        self.element_refs.clear();
    }

    /// Append a transform node under `parent`.
    pub fn append_transform(
        &mut self,
        parent: TransformNodeId,
        local: Transform2D,
        owner: Option<ElementId>,
    ) -> TransformNodeId {
        let parent_world = self.transform(parent).world;
        let id = TransformNodeId(self.transforms.len() + 1);
        self.transforms.push(TransformNode {
            parent: Some(parent),
            local,
            world: parent_world.then(&local),
            owner,
        });
        id
    }

    /// Append a clip node under `parent`.
    pub fn append_clip(
        &mut self,
        parent: ClipNodeId,
        transform: TransformNodeId,
        local_rect: Rect,
        owner: Option<ElementId>,
    ) -> ClipNodeId {
        let transformed_rect = self.transform_world(transform).transform_rect(local_rect);
        let world_clip = match self.clip(parent).world_clip {
            Some(parent_clip) => Some(
                parent_clip
                    .intersection(&transformed_rect)
                    .unwrap_or(Rect::ZERO),
            ),
            None => Some(transformed_rect),
        };
        let id = ClipNodeId(self.clips.len() + 1);
        self.clips.push(ClipNode {
            parent: Some(parent),
            transform,
            local_rect,
            world_clip,
            owner,
        });
        id
    }

    /// Append an effect node under `parent`.
    pub fn append_effect(
        &mut self,
        parent: EffectNodeId,
        opacity: f32,
        owner: Option<ElementId>,
    ) -> EffectNodeId {
        let local_opacity = opacity.clamp(0.0, 1.0);
        let id = EffectNodeId(self.effects.len() + 1);
        self.effects.push(EffectNode {
            parent: Some(parent),
            local_opacity,
            opacity: self.effect(parent).opacity * local_opacity,
            owner,
        });
        id
    }

    /// Append a scroll node under `parent`.
    pub fn append_scroll(
        &mut self,
        parent: ScrollNodeId,
        local_offset: Point,
        viewport: Rect,
        content_bounds: Rect,
        owner: Option<ElementId>,
    ) -> ScrollNodeId {
        let parent_offset = self.scroll(parent).offset;
        let id = ScrollNodeId(self.scrolls.len() + 1);
        self.scrolls.push(ScrollNode {
            parent: Some(parent),
            local_offset,
            offset: parent_offset + local_offset,
            viewport,
            content_bounds,
            owner,
        });
        id
    }

    /// Associate an element with the property refs active for its layer/op.
    pub fn map_element(&mut self, element: ElementId, refs: PropertyNodeRefs) {
        self.element_refs.insert(element, refs);
    }

    /// Return property refs previously mapped for `element`.
    #[must_use]
    pub fn refs_for_element(&self, element: ElementId) -> Option<PropertyNodeRefs> {
        self.element_refs.get(&element).copied()
    }

    /// Return a transform node by id.
    #[inline]
    #[must_use]
    pub fn transform(&self, id: TransformNodeId) -> &TransformNode {
        match id.slot() {
            None => &ROOT_TRANSFORM_NODE,
            Some(slot) => &self.transforms[slot],
        }
    }

    /// Return a clip node by id.
    #[inline]
    #[must_use]
    pub fn clip(&self, id: ClipNodeId) -> &ClipNode {
        match id.slot() {
            None => &ROOT_CLIP_NODE,
            Some(slot) => &self.clips[slot],
        }
    }

    /// Return an effect node by id.
    #[inline]
    #[must_use]
    pub fn effect(&self, id: EffectNodeId) -> &EffectNode {
        match id.slot() {
            None => &ROOT_EFFECT_NODE,
            Some(slot) => &self.effects[slot],
        }
    }

    /// Return a scroll node by id.
    #[inline]
    #[must_use]
    pub fn scroll(&self, id: ScrollNodeId) -> &ScrollNode {
        match id.slot() {
            None => &ROOT_SCROLL_NODE,
            Some(slot) => &self.scrolls[slot],
        }
    }

    /// Return the cumulative world transform for `id`.
    #[inline]
    #[must_use]
    pub fn transform_world(&self, id: TransformNodeId) -> Transform2D {
        self.transform(id).world
    }

    /// Return the cumulative world clip for `id`.
    #[inline]
    #[must_use]
    pub fn clip_world(&self, id: ClipNodeId) -> Option<Rect> {
        self.clip(id).world_clip
    }

    /// Return cumulative opacity for `id`.
    #[inline]
    #[must_use]
    pub fn effect_opacity(&self, id: EffectNodeId) -> f32 {
        self.effect(id).opacity
    }

    /// Return cumulative scroll offset for `id`.
    #[inline]
    #[must_use]
    pub fn scroll_offset(&self, id: ScrollNodeId) -> Point {
        self.scroll(id).offset
    }

    /// Map a local paint rect through transform and clip refs.
    #[must_use]
    pub fn map_paint_rect(&self, refs: PropertyNodeRefs, local_rect: Rect) -> Option<Rect> {
        let world = self
            .transform_world(refs.transform)
            .transform_rect(local_rect);
        self.clip_world(refs.clip)
            .map_or(Some(world), |clip| clip.intersection(&world))
    }

    fn try_transform(&self, id: TransformNodeId) -> Option<&TransformNode> {
        match id.slot() {
            None => Some(&ROOT_TRANSFORM_NODE),
            Some(slot) => self.transforms.get(slot),
        }
    }

    fn try_clip(&self, id: ClipNodeId) -> Option<&ClipNode> {
        match id.slot() {
            None => Some(&ROOT_CLIP_NODE),
            Some(slot) => self.clips.get(slot),
        }
    }

    fn try_effect(&self, id: EffectNodeId) -> Option<&EffectNode> {
        match id.slot() {
            None => Some(&ROOT_EFFECT_NODE),
            Some(slot) => self.effects.get(slot),
        }
    }

    fn try_scroll(&self, id: ScrollNodeId) -> Option<&ScrollNode> {
        match id.slot() {
            None => Some(&ROOT_SCROLL_NODE),
            Some(slot) => self.scrolls.get(slot),
        }
    }
}

static ROOT_TRANSFORM_NODE: TransformNode = TransformNode {
    parent: None,
    local: Transform2D::IDENTITY,
    world: Transform2D::IDENTITY,
    owner: None,
};

static ROOT_CLIP_NODE: ClipNode = ClipNode {
    parent: None,
    transform: TransformNodeId::ROOT,
    local_rect: Rect::INFINITE,
    world_clip: None,
    owner: None,
};

static ROOT_EFFECT_NODE: EffectNode = EffectNode {
    parent: None,
    local_opacity: 1.0,
    opacity: 1.0,
    owner: None,
};

static ROOT_SCROLL_NODE: ScrollNode = ScrollNode {
    parent: None,
    local_offset: Point::ZERO,
    offset: Point::ZERO,
    viewport: Rect::INFINITE,
    content_bounds: Rect::INFINITE,
    owner: None,
};

/// Per-property change classification for one layer/op's property refs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PropertyNodeDiff {
    /// The cumulative transform changed.
    pub transform_changed: bool,
    /// The cumulative clip changed.
    pub clip_changed: bool,
    /// The cumulative effect state changed.
    pub effect_changed: bool,
    /// The cumulative scroll state changed.
    pub scroll_changed: bool,
}

impl PropertyNodeDiff {
    /// Compare previous and current property refs across two tree sets.
    #[must_use]
    pub fn between(
        previous: &PropertyTreeSet,
        previous_refs: PropertyNodeRefs,
        current: &PropertyTreeSet,
        current_refs: PropertyNodeRefs,
    ) -> Self {
        Self {
            transform_changed: previous
                .try_transform(previous_refs.transform)
                .zip(current.try_transform(current_refs.transform))
                .is_none_or(|(prev, curr)| prev.world != curr.world),
            clip_changed: previous
                .try_clip(previous_refs.clip)
                .zip(current.try_clip(current_refs.clip))
                .is_none_or(|(prev, curr)| prev.world_clip != curr.world_clip),
            effect_changed: previous
                .try_effect(previous_refs.effect)
                .zip(current.try_effect(current_refs.effect))
                .is_none_or(|(prev, curr)| prev.opacity != curr.opacity),
            scroll_changed: previous
                .try_scroll(previous_refs.scroll)
                .zip(current.try_scroll(current_refs.scroll))
                .is_none_or(|(prev, curr)| {
                    prev.offset != curr.offset
                        || prev.viewport != curr.viewport
                        || prev.content_bounds != curr.content_bounds
                }),
        }
    }

    /// True when only the transform changed.
    #[inline]
    #[must_use]
    pub const fn is_transform_only(self) -> bool {
        self.transform_changed && !self.clip_changed && !self.effect_changed && !self.scroll_changed
    }

    /// True when no tracked property changed.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.transform_changed
            && !self.clip_changed
            && !self.effect_changed
            && !self.scroll_changed
    }
}

#[cfg(test)]
mod tests {
    use crate::interaction::ElementId;
    use crate::layout::{Point, Rect, Transform2D};

    use super::{
        EffectNodeId, PropertyNodeDiff, PropertyNodeRefs, PropertyTreeSet, ScrollNodeId,
        TransformNodeId,
    };

    #[test]
    fn root_refs_are_identity_and_stable() {
        let trees = PropertyTreeSet::new();

        assert_eq!(trees.root_refs(), PropertyNodeRefs::ROOT);
        assert_eq!(
            trees.transform_world(TransformNodeId::ROOT),
            Transform2D::IDENTITY
        );
        assert_eq!(trees.clip_world(PropertyNodeRefs::ROOT.clip), None);
        assert_eq!(trees.effect_opacity(EffectNodeId::ROOT), 1.0);
        assert_eq!(trees.scroll_offset(ScrollNodeId::ROOT), Point::ZERO);
    }

    #[test]
    fn transform_nodes_compose_with_parent_and_map_elements() {
        let mut trees = PropertyTreeSet::new();
        let owner = ElementId::from_raw(42);
        let parent = trees.append_transform(
            TransformNodeId::ROOT,
            Transform2D::translate(10.0, 20.0),
            None,
        );
        let child = trees.append_transform(parent, Transform2D::scale(2.0, 3.0), Some(owner));
        let refs = PropertyNodeRefs {
            transform: child,
            ..PropertyNodeRefs::ROOT
        };

        trees.map_element(owner, refs);

        assert_eq!(
            trees
                .transform_world(child)
                .transform_point(Point::new(2.0, 4.0)),
            Point::new(14.0, 32.0)
        );
        assert_eq!(trees.refs_for_element(owner), Some(refs));
    }

    #[test]
    fn clip_nodes_resolve_world_intersection_through_transform() {
        let mut trees = PropertyTreeSet::new();
        let transform = trees.append_transform(
            TransformNodeId::ROOT,
            Transform2D::translate(50.0, 10.0),
            None,
        );
        let parent = trees.append_clip(
            PropertyNodeRefs::ROOT.clip,
            TransformNodeId::ROOT,
            Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
            None,
        );
        let child = trees.append_clip(
            parent,
            transform,
            Rect::from_xywh(10.0, 10.0, 100.0, 20.0),
            None,
        );

        assert_eq!(
            trees.clip_world(child),
            Some(Rect::from_xywh(60.0, 20.0, 40.0, 20.0))
        );
    }

    #[test]
    fn clip_nodes_preserve_empty_intersection_as_zero_rect() {
        let mut trees = PropertyTreeSet::new();
        let parent = trees.append_clip(
            PropertyNodeRefs::ROOT.clip,
            TransformNodeId::ROOT,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            None,
        );
        let child = trees.append_clip(
            parent,
            TransformNodeId::ROOT,
            Rect::from_xywh(20.0, 20.0, 10.0, 10.0),
            None,
        );

        assert_eq!(trees.clip_world(child), Some(Rect::ZERO));
        assert_eq!(
            trees.map_paint_rect(
                PropertyNodeRefs {
                    clip: child,
                    ..PropertyNodeRefs::ROOT
                },
                Rect::from_xywh(20.0, 20.0, 10.0, 10.0),
            ),
            None
        );
    }

    #[test]
    fn effect_and_scroll_nodes_accumulate_from_parent() {
        let mut trees = PropertyTreeSet::new();
        let effect = trees.append_effect(EffectNodeId::ROOT, 0.5, None);
        let child_effect = trees.append_effect(effect, 0.25, None);
        let scroll = trees.append_scroll(
            ScrollNodeId::ROOT,
            Point::new(2.0, 3.0),
            Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
            Rect::from_xywh(0.0, 0.0, 200.0, 200.0),
            None,
        );
        let child_scroll = trees.append_scroll(
            scroll,
            Point::new(5.0, 7.0),
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            Rect::from_xywh(0.0, 0.0, 300.0, 300.0),
            None,
        );

        assert_eq!(trees.effect_opacity(child_effect), 0.125);
        assert_eq!(trees.scroll_offset(child_scroll), Point::new(7.0, 10.0));
    }

    #[test]
    fn diff_classifies_transform_only_changes() {
        let owner = ElementId::from_raw(7);
        let mut previous = PropertyTreeSet::new();
        let previous_transform = previous.append_transform(
            TransformNodeId::ROOT,
            Transform2D::translate(1.0, 0.0),
            Some(owner),
        );
        let previous_refs = PropertyNodeRefs {
            transform: previous_transform,
            ..PropertyNodeRefs::ROOT
        };
        previous.map_element(owner, previous_refs);

        let mut current = PropertyTreeSet::new();
        let current_transform = current.append_transform(
            TransformNodeId::ROOT,
            Transform2D::translate(2.0, 0.0),
            Some(owner),
        );
        let current_refs = PropertyNodeRefs {
            transform: current_transform,
            ..PropertyNodeRefs::ROOT
        };
        current.map_element(owner, current_refs);

        let diff = PropertyNodeDiff::between(&previous, previous_refs, &current, current_refs);

        assert!(diff.transform_changed);
        assert!(!diff.clip_changed);
        assert!(!diff.effect_changed);
        assert!(!diff.scroll_changed);
        assert!(diff.is_transform_only());
    }
}
