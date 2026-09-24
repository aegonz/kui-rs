//! Retained display-list buffer for render primitive replay.
//!
//! The current renderer still consumes [`Primitive`] streams. This module
//! starts the retained DisplayList path as a bridge: ops keep packed headers
//! with owner ids, visual rects, property-node refs, and payload indexes, while
//! replay converts back to the existing primitive stream.

use std::hash::{Hash, Hasher};

use rstar::{AABB, RTree, RTreeObject};

use crate::layout::Rect;

use super::primitives::structural_hash_primitives;
use super::{Primitive, PrimitiveId, PrimitiveSource, PropertyNodeRefs};

/// Stable display op id within one retained display list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DisplayOpId(usize);

impl DisplayOpId {
    /// Return the display op's dense index.
    #[inline]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Primitive-kind tag stored in display op headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayOpKind {
    /// Rectangle primitive.
    Rect,
    /// Circle / ellipse primitive.
    Circle,
    /// Line primitive.
    Line,
    /// Text primitive.
    Text,
    /// Path primitive.
    Path,
    /// Group primitive.
    Group,
    /// Shadow primitive.
    Shadow,
    /// Image primitive.
    Image,
    /// Static graphic primitive.
    StaticGraphic,
    /// Backdrop blur primitive.
    BackdropBlur,
    /// User shader primitive.
    Shader,
}

impl DisplayOpKind {
    #[inline]
    const fn from_primitive(primitive: &Primitive) -> Self {
        match primitive {
            Primitive::Rect(_) => Self::Rect,
            Primitive::Circle(_) => Self::Circle,
            Primitive::Line(_) => Self::Line,
            Primitive::Text(_) => Self::Text,
            Primitive::Path(_) => Self::Path,
            Primitive::Group(_) => Self::Group,
            Primitive::Shadow(_) => Self::Shadow,
            Primitive::Image(_) => Self::Image,
            Primitive::StaticGraphic(_) => Self::StaticGraphic,
            Primitive::BackdropBlur(_) => Self::BackdropBlur,
            Primitive::Shader(_) => Self::Shader,
        }
    }
}

/// Packed display-list op header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayOpHeader {
    /// Dense op id in paint order.
    pub id: DisplayOpId,
    /// Primitive kind for quick filtering / diagnostics.
    pub kind: DisplayOpKind,
    /// Stable owner id from the primitive recorder.
    pub owner: PrimitiveId,
    /// Conservative visual rect. `None` means the op is unbounded or requires
    /// measurement unavailable at recording time, so damage replay must include
    /// it for every damaged region.
    pub visual_rect: Option<Rect>,
    /// Active render property nodes for this op.
    pub properties: PropertyNodeRefs,
    /// Index into the primitive payload buffer.
    pub payload_index: usize,
}

/// Borrowed display op.
#[derive(Debug, Clone, Copy)]
pub struct DisplayOpRef<'a> {
    /// Op header.
    pub header: &'a DisplayOpHeader,
    /// Existing primitive payload used by the renderer bridge.
    pub primitive: &'a Primitive,
}

/// Borrowed sparse replay view over retained DisplayList primitive payloads.
#[derive(Debug, Clone, Copy)]
pub struct DisplayListReplay<'a> {
    list: &'a DisplayList,
    indices: &'a [usize],
}

impl<'a> DisplayListReplay<'a> {
    /// Number of retained ops included in this replay.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.indices.len()
    }

    /// Whether the replay contains no ops.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Iterate replayed primitive payloads in paint order.
    pub fn primitives(&self) -> impl Iterator<Item = &'a Primitive> + '_ {
        self.indices
            .iter()
            .map(move |&index| self.list.op_ref(index).primitive)
    }
}

impl PrimitiveSource for DisplayListReplay<'_> {
    #[inline]
    fn visit_primitives(&self, visitor: &mut dyn FnMut(&Primitive)) {
        for primitive in self.primitives() {
            visitor(primitive);
        }
    }
}

/// Reusable scratch storage for sparse DisplayList replay.
///
/// The retained DisplayList bridge still feeds the renderer with primitive
/// slices. Sparse replay needs a temporary op-index list plus a temporary
/// primitive payload list; keeping both buffers alive across frames avoids
/// allocation churn in damage-only redraw paths.
#[derive(Debug, Default)]
pub struct DisplayListReplayScratch {
    indices: Vec<usize>,
    primitives: Vec<Primitive>,
}

impl DisplayListReplayScratch {
    /// Create empty replay scratch storage.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            indices: Vec::new(),
            primitives: Vec::new(),
        }
    }

    /// Clear all replayed contents while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.indices.clear();
        self.primitives.clear();
    }

    /// Return the most recently replayed primitive slice.
    #[inline]
    #[must_use]
    pub fn primitives(&self) -> &[Primitive] {
        &self.primitives
    }

    #[cfg(test)]
    fn capacities(&self) -> (usize, usize) {
        (self.indices.capacity(), self.primitives.capacity())
    }
}

/// Builder for retained display lists.
#[derive(Debug, Default)]
pub struct DisplayListBuilder {
    headers: Vec<DisplayOpHeader>,
    primitives: Vec<Primitive>,
}

impl DisplayListBuilder {
    /// Create an empty display-list builder.
    #[cfg(test)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            headers: Vec::new(),
            primitives: Vec::new(),
        }
    }

    /// Create an empty builder with capacity for `capacity` ops.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            headers: Vec::with_capacity(capacity),
            primitives: Vec::with_capacity(capacity),
        }
    }

    /// Append a primitive payload and its retained header.
    pub fn push(
        &mut self,
        primitive: Primitive,
        owner: PrimitiveId,
        properties: PropertyNodeRefs,
    ) -> DisplayOpId {
        let id = DisplayOpId(self.headers.len());
        let payload_index = self.primitives.len();
        self.headers.push(DisplayOpHeader {
            id,
            kind: DisplayOpKind::from_primitive(&primitive),
            owner,
            visual_rect: primitive.bounds(),
            properties,
            payload_index,
        });
        self.primitives.push(primitive);
        id
    }

    /// Finish the retained display list.
    #[must_use]
    pub fn build(self) -> DisplayList {
        DisplayList::from_parts(self.headers, self.primitives)
    }
}

/// Retained display list with a spatial index over bounded ops.
#[derive(Debug)]
pub struct DisplayList {
    headers: Vec<DisplayOpHeader>,
    primitives: Vec<Primitive>,
    spatial_index: RTree<DisplayOpSpatialEntry>,
    unbounded_ops: Vec<usize>,
    structural_hash: u64,
}

impl DisplayList {
    /// Build a display list from the current primitive recorder outputs.
    #[must_use]
    pub fn from_primitives(
        primitives: &[Primitive],
        ids: &[PrimitiveId],
        property_refs: &[PropertyNodeRefs],
    ) -> Self {
        assert_eq!(
            primitives.len(),
            ids.len(),
            "display-list primitive ids must match primitive count"
        );
        assert_eq!(
            primitives.len(),
            property_refs.len(),
            "display-list property refs must match primitive count"
        );
        let mut builder = DisplayListBuilder::with_capacity(primitives.len());
        for ((primitive, id), refs) in primitives.iter().zip(ids).zip(property_refs) {
            builder.push(primitive.clone(), *id, *refs);
        }
        builder.build()
    }

    fn from_parts(headers: Vec<DisplayOpHeader>, primitives: Vec<Primitive>) -> Self {
        debug_assert_eq!(
            headers.len(),
            primitives.len(),
            "display-list headers and primitive payloads must match length"
        );
        let mut indexed = Vec::new();
        let mut unbounded_ops = Vec::new();
        for header in &headers {
            if let Some(rect) = header.visual_rect.filter(|rect| !rect.is_empty()) {
                indexed.push(DisplayOpSpatialEntry {
                    op_index: header.id.index(),
                    rect,
                });
            } else {
                unbounded_ops.push(header.id.index());
            }
        }
        let structural_hash = structural_hash_display_list(&headers, &primitives);
        Self {
            headers,
            primitives,
            spatial_index: RTree::bulk_load(indexed),
            unbounded_ops,
            structural_hash,
        }
    }

    /// Return display op headers in paint order.
    #[inline]
    #[must_use]
    pub fn headers(&self) -> &[DisplayOpHeader] {
        &self.headers
    }

    /// Return primitive payloads in paint order.
    #[inline]
    #[must_use]
    pub fn primitives(&self) -> &[Primitive] {
        &self.primitives
    }

    /// Number of display ops.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.headers.len()
    }

    /// Whether the list contains no ops.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }

    /// Stable structural hash over headers, property refs, and primitive payloads.
    #[inline]
    #[must_use]
    pub const fn structural_hash(&self) -> u64 {
        self.structural_hash
    }

    /// Iterate every op in paint order.
    pub fn ops(&self) -> impl Iterator<Item = DisplayOpRef<'_>> + '_ {
        (0..self.headers.len()).map(|index| self.op_ref(index))
    }

    /// Replay every op into the existing primitive-stream renderer bridge.
    ///
    /// This is a **test / bench convenience** that clones the full primitive
    /// payload buffer. The retained DisplayList aims for a zero-clone replay
    /// path; production callers must use
    /// [`replay_intersecting_refs_into`](Self::replay_intersecting_refs_into)
    /// (borrowed sparse view, no clone) or
    /// [`replay_intersecting_regions_into`](Self::replay_intersecting_regions_into)
    /// (owned sparse list backed by reusable scratch) instead.
    #[must_use]
    pub fn replay(&self) -> Vec<Primitive> {
        self.primitives.clone()
    }

    /// Iterate ops whose visual rect intersects `damage`, preserving paint order.
    ///
    /// Unbounded ops are included for every damage rect so missing visual bounds
    /// never produce stale pixels.
    pub fn intersecting_ops(&self, damage: Rect) -> impl Iterator<Item = DisplayOpRef<'_>> + '_ {
        let indices = self.intersecting_indices_for_rects(std::slice::from_ref(&damage));
        indices.into_iter().map(|index| self.op_ref(index))
    }

    /// Replay only ops intersecting `damage`, preserving paint order.
    #[must_use]
    pub fn replay_intersecting(&self, damage: Rect) -> Vec<Primitive> {
        self.intersecting_ops(damage)
            .map(|op| op.primitive.clone())
            .collect()
    }

    /// Replay only ops intersecting at least one damaged rectangle,
    /// preserving paint order and de-duplicating ops that overlap multiple
    /// rects.
    #[must_use]
    pub fn replay_intersecting_regions(&self, damage_rects: &[Rect]) -> Vec<Primitive> {
        self.intersecting_indices_for_rects(damage_rects)
            .into_iter()
            .map(|index| self.op_ref(index).primitive.clone())
            .collect()
    }

    /// Replay damaged ops into reusable scratch storage.
    ///
    /// The returned slice is valid until the next call that mutates `scratch`.
    pub fn replay_intersecting_regions_into<'a>(
        &self,
        damage_rects: &[Rect],
        scratch: &'a mut DisplayListReplayScratch,
    ) -> &'a [Primitive] {
        scratch.clear();
        self.intersecting_indices_for_rects_into(damage_rects, &mut scratch.indices);
        scratch.primitives.reserve(scratch.indices.len());
        for &index in &scratch.indices {
            scratch
                .primitives
                .push(self.op_ref(index).primitive.clone());
        }
        scratch.primitives()
    }

    /// Build a borrowed sparse replay view into retained primitive payloads.
    pub fn replay_intersecting_refs_into<'a>(
        &'a self,
        damage_rects: &[Rect],
        scratch: &'a mut DisplayListReplayScratch,
    ) -> DisplayListReplay<'a> {
        scratch.clear();
        self.intersecting_indices_for_rects_into(damage_rects, &mut scratch.indices);
        DisplayListReplay {
            list: self,
            indices: &scratch.indices,
        }
    }

    fn intersecting_indices_for_rects(&self, damage_rects: &[Rect]) -> Vec<usize> {
        let mut indices = Vec::new();
        self.intersecting_indices_for_rects_into(damage_rects, &mut indices);
        indices
    }

    fn intersecting_indices_for_rects_into(&self, damage_rects: &[Rect], indices: &mut Vec<usize>) {
        indices.clear();
        if damage_rects.is_empty() {
            return;
        }

        for damage in damage_rects {
            let envelope = AABB::from_corners(
                [damage.left(), damage.top()],
                [damage.right(), damage.bottom()],
            );
            indices.extend(
                self.spatial_index
                    .locate_in_envelope_intersecting(&envelope)
                    .map(|entry| entry.op_index),
            );
        }
        indices.extend(self.unbounded_ops.iter().copied());
        indices.sort_unstable();
        indices.dedup();
    }

    #[inline]
    fn op_ref(&self, index: usize) -> DisplayOpRef<'_> {
        let header = &self.headers[index];
        DisplayOpRef {
            header,
            primitive: &self.primitives[header.payload_index],
        }
    }
}

impl PartialEq for DisplayList {
    fn eq(&self, other: &Self) -> bool {
        self.headers == other.headers && self.primitives == other.primitives
    }
}

#[derive(Debug, Clone, Copy)]
struct DisplayOpSpatialEntry {
    op_index: usize,
    rect: Rect,
}

impl RTreeObject for DisplayOpSpatialEntry {
    type Envelope = AABB<[f32; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(
            [self.rect.left(), self.rect.top()],
            [self.rect.right(), self.rect.bottom()],
        )
    }
}

fn structural_hash_display_list(headers: &[DisplayOpHeader], primitives: &[Primitive]) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    for header in headers {
        header.id.hash(&mut hasher);
        header.kind.hash(&mut hasher);
        header.owner.hash(&mut hasher);
        hash_rect_opt(header.visual_rect, &mut hasher);
        header.properties.hash(&mut hasher);
        hasher.write_u64(structural_hash_primitives(std::slice::from_ref(
            &primitives[header.payload_index],
        )));
    }
    hasher.finish()
}

fn hash_rect_opt(rect: Option<Rect>, hasher: &mut impl Hasher) {
    if let Some(rect) = rect {
        hasher.write_u8(1);
        hash_f32(rect.origin.x, hasher);
        hash_f32(rect.origin.y, hasher);
        hash_f32(rect.size.width, hasher);
        hash_f32(rect.size.height, hasher);
    } else {
        hasher.write_u8(0);
    }
}

#[inline]
fn hash_f32(value: f32, hasher: &mut impl Hasher) {
    hasher.write_u32(value.to_bits());
}

#[cfg(test)]
mod tests {
    use super::{DisplayList, DisplayListBuilder, DisplayListReplayScratch, DisplayOpKind};
    use crate::layout::{Point, Rect, Transform2D};
    use crate::render::{Primitive, PrimitiveId, PropertyNodeRefs, PropertyTreeSet, RenderContext};
    use crate::style::{Color, TextStyle};

    #[test]
    fn display_list_replays_primitives_in_paint_order() {
        let primitives = vec![
            Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
            Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE),
        ];
        let ids = vec![PrimitiveId::root(1), PrimitiveId::root(2)];
        let refs = vec![PropertyNodeRefs::ROOT; primitives.len()];

        let list = DisplayList::from_primitives(&primitives, &ids, &refs);

        assert_eq!(list.len(), 2);
        assert_eq!(list.replay(), primitives);
        assert_eq!(list.headers()[0].kind, DisplayOpKind::Rect);
        assert_eq!(list.headers()[0].owner, ids[0]);
        assert_eq!(list.headers()[0].properties, PropertyNodeRefs::ROOT);
        assert_eq!(
            list.headers()[0].visual_rect,
            Some(Rect::from_xywh(0.0, 0.0, 10.0, 10.0))
        );
    }

    #[test]
    fn display_list_replays_only_ops_intersecting_damage_in_paint_order() {
        let mut builder = DisplayListBuilder::new();
        let first = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        let second = Primitive::filled_rect(Rect::from_xywh(30.0, 0.0, 10.0, 10.0), Color::BLUE);
        let third = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

        builder.push(first, PrimitiveId::root(0), PropertyNodeRefs::ROOT);
        builder.push(second.clone(), PrimitiveId::root(1), PropertyNodeRefs::ROOT);
        builder.push(third.clone(), PrimitiveId::root(2), PropertyNodeRefs::ROOT);
        let list = builder.build();

        let replayed = list.replay_intersecting(Rect::from_xywh(12.0, 12.0, 2.0, 2.0));

        assert_eq!(replayed, vec![third]);
        assert_eq!(
            list.intersecting_ops(Rect::from_xywh(29.0, 0.0, 3.0, 10.0))
                .map(|op| op.header.owner)
                .collect::<Vec<_>>(),
            vec![PrimitiveId::root(1)]
        );
        assert_eq!(
            list.replay_intersecting(Rect::from_xywh(0.0, 0.0, 100.0, 100.0))[1],
            second
        );
    }

    #[test]
    fn display_list_replays_multi_rect_damage_once_in_paint_order() {
        let mut builder = DisplayListBuilder::new();
        let first = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        let second = Primitive::filled_rect(Rect::from_xywh(12.0, 0.0, 10.0, 10.0), Color::BLUE);
        let third = Primitive::text("unbounded", Point::ZERO, TextStyle::default());

        builder.push(first.clone(), PrimitiveId::root(0), PropertyNodeRefs::ROOT);
        builder.push(second.clone(), PrimitiveId::root(1), PropertyNodeRefs::ROOT);
        builder.push(third.clone(), PrimitiveId::root(2), PropertyNodeRefs::ROOT);
        let list = builder.build();

        assert_eq!(
            list.replay_intersecting_regions(&[
                Rect::from_xywh(5.0, 0.0, 20.0, 10.0),
                Rect::from_xywh(6.0, 0.0, 2.0, 2.0),
            ]),
            vec![first, second, third]
        );
    }

    #[test]
    fn display_list_replay_scratch_reuses_sparse_buffers() {
        let mut builder = DisplayListBuilder::new();
        let first = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        let second = Primitive::filled_rect(Rect::from_xywh(12.0, 0.0, 10.0, 10.0), Color::BLUE);
        let third = Primitive::filled_rect(Rect::from_xywh(40.0, 0.0, 10.0, 10.0), Color::WHITE);

        builder.push(first.clone(), PrimitiveId::root(0), PropertyNodeRefs::ROOT);
        builder.push(second.clone(), PrimitiveId::root(1), PropertyNodeRefs::ROOT);
        builder.push(third, PrimitiveId::root(2), PropertyNodeRefs::ROOT);
        let list = builder.build();
        let mut scratch = DisplayListReplayScratch::new();

        let damage = [Rect::from_xywh(0.0, 0.0, 24.0, 10.0)];
        let replayed = list.replay_intersecting_regions_into(&damage, &mut scratch);
        assert_eq!(replayed, [first.clone(), second.clone()]);
        let capacities_after_first_replay = scratch.capacities();
        assert!(capacities_after_first_replay.0 > 0);
        assert!(capacities_after_first_replay.1 > 0);

        assert!(
            list.replay_intersecting_regions_into(&[], &mut scratch)
                .is_empty()
        );
        assert_eq!(scratch.capacities(), capacities_after_first_replay);

        let replayed_again = list.replay_intersecting_regions_into(&damage, &mut scratch);
        assert_eq!(replayed_again, [first, second]);
        assert_eq!(scratch.capacities(), capacities_after_first_replay);
    }

    #[test]
    fn display_list_sparse_replay_view_borrows_original_primitives() {
        let mut builder = DisplayListBuilder::new();
        let first = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        let second = Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE);

        builder.push(first, PrimitiveId::root(0), PropertyNodeRefs::ROOT);
        builder.push(second, PrimitiveId::root(1), PropertyNodeRefs::ROOT);
        let list = builder.build();
        let mut scratch = DisplayListReplayScratch::new();

        let replay = list
            .replay_intersecting_refs_into(&[Rect::from_xywh(19.0, 0.0, 2.0, 10.0)], &mut scratch);
        let replayed = replay.primitives().collect::<Vec<_>>();

        assert_eq!(replayed.len(), 1);
        assert!(std::ptr::eq(replayed[0], &raw const list.primitives()[1]));
    }

    #[test]
    fn display_list_hash_is_stable_and_includes_property_refs() {
        let primitive = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        let owner = PrimitiveId::root(7);
        let mut trees = PropertyTreeSet::new();
        let transformed = PropertyNodeRefs {
            transform: trees.append_transform(
                PropertyNodeRefs::ROOT.transform,
                Transform2D::translate(10.0, 0.0),
                None,
            ),
            ..PropertyNodeRefs::ROOT
        };

        let root_list = DisplayList::from_primitives(
            std::slice::from_ref(&primitive),
            &[owner],
            &[PropertyNodeRefs::ROOT],
        );
        let same_root_list = DisplayList::from_primitives(
            std::slice::from_ref(&primitive),
            &[owner],
            &[PropertyNodeRefs::ROOT],
        );
        let transformed_list = DisplayList::from_primitives(
            std::slice::from_ref(&primitive),
            &[owner],
            &[transformed],
        );

        assert_eq!(
            root_list.structural_hash(),
            same_root_list.structural_hash()
        );
        assert_ne!(
            root_list.structural_hash(),
            transformed_list.structural_hash()
        );
    }

    #[test]
    fn render_context_builds_display_list_with_per_primitive_property_refs() {
        let mut ctx = RenderContext::new();
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        ctx.with_transform(Transform2D::translate(20.0, 0.0), |ctx| {
            ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::BLUE);
        });

        let list = ctx.display_list();
        let primitive_property_refs = ctx.primitive_property_refs().collect::<Vec<_>>();

        assert_eq!(list.len(), 2);
        assert_eq!(list.replay().as_slice(), ctx.primitives());
        assert_eq!(list.headers()[0].properties, PropertyNodeRefs::ROOT);
        assert_ne!(list.headers()[1].properties, PropertyNodeRefs::ROOT);
        assert_eq!(list.headers()[1].properties, primitive_property_refs[1]);
    }

    #[test]
    fn render_context_display_list_cache_invalidates_when_primitives_change() {
        let mut ctx = RenderContext::new();
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);

        assert_eq!(ctx.display_list().len(), 1);
        assert_eq!(ctx.display_list().len(), 1);

        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE);

        assert_eq!(ctx.display_list().len(), 2);
    }
}
