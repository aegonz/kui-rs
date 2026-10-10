//! `SectionCache`: the client-app `LayerCache` pattern, and the chart's six sections.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use kui::interaction::ElementId;
use kui::layout::Rect;
use kui::render::{BoundaryCaptureId, Layer, Primitive, PrimitiveId, RenderContext};

use super::model::{Candle, ChartModelReplica};
use super::paint::{self, ChartGeometry};

/// The six retained sections of the replica chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SectionKind {
    /// Background and plot fill.
    Background,
    /// Price gridlines.
    HorizontalGrid,
    /// Time gridlines.
    VerticalGrid,
    /// Session separators.
    SessionSeparators,
    /// Price axis and last-price tag.
    PriceAxis,
    /// Size-dependent backfill strip.
    Backfill,
}

impl SectionKind {
    /// Paint order.
    pub const ALL: [Self; 6] = [
        Self::Background,
        Self::HorizontalGrid,
        Self::VerticalGrid,
        Self::SessionSeparators,
        Self::PriceAxis,
        Self::Backfill,
    ];
}

/// Outcome of a section's last render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionStatus {
    /// Not rendered yet.
    Idle,
    /// Replayed from cache.
    Hit,
    /// Repainted.
    Miss,
}

/// Hash fingerprint parts.
pub fn fingerprint(parts: &[u64]) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

/// One retained section: replays its primitives on a fingerprint hit.
///
/// On a hit it replays inside `with_repaint_boundary_slice(cache_hit = true)`
/// and resubmits the same `Arc<Layer>`, which is what makes the renderer
/// populate its boundary cache on the first hit after a change (MR-07).
pub struct SectionCache {
    id: ElementId,
    fingerprint: Option<u64>,
    primitives: Vec<Primitive>,
    /// The id of the capture `primitives` holds: taken on each miss, and put
    /// on every slice that replays it.
    capture_id: BoundaryCaptureId,
    layer: Option<Arc<Layer>>,
    status: SectionStatus,
}

impl SectionCache {
    /// An empty cache with a stable boundary id.
    pub fn new() -> Self {
        Self {
            id: ElementId::new(),
            fingerprint: None,
            primitives: Vec::new(),
            capture_id: BoundaryCaptureId::next(),
            layer: None,
            status: SectionStatus::Idle,
        }
    }

    /// The boundary id.
    pub const fn id(&self) -> ElementId {
        self.id
    }

    /// The last render's outcome.
    pub const fn status(&self) -> SectionStatus {
        self.status
    }

    /// Primitives held for replay.
    pub fn cached_primitive_count(&self) -> usize {
        self.primitives.len()
    }

    /// Replay on a fingerprint hit, otherwise run `draw` and cache its output.
    pub fn render(
        &mut self,
        ctx: &mut RenderContext,
        fingerprint: u64,
        draw: impl FnOnce(&mut RenderContext),
    ) {
        if self.fingerprint == Some(fingerprint) {
            self.status = SectionStatus::Hit;
            if self.primitives.is_empty() {
                return;
            }
            let primitives = &self.primitives;
            let ((), token) =
                ctx.with_repaint_boundary_slice(self.id, self.capture_id, true, None, |inner| {
                    for primitive in primitives {
                        inner.add(primitive.clone());
                    }
                });
            if let (Some(token), Some(layer)) = (token, self.layer.as_ref()) {
                ctx.submit_boundary_layer(token, Arc::clone(layer));
            }
            return;
        }
        self.status = SectionStatus::Miss;
        let captured = ctx.record_to_buffer(draw);
        self.fingerprint = Some(fingerprint);
        self.capture_id = BoundaryCaptureId::next();
        if captured.is_empty() {
            self.layer = None;
            self.primitives = captured;
            return;
        }
        let id = self.id;
        let ((), token) =
            ctx.with_repaint_boundary_slice(id, self.capture_id, false, None, |inner| {
                for primitive in &captured {
                    inner.add(primitive.clone());
                }
            });
        self.layer = token.map(|token| {
            let layer = picture_layer(id, &captured);
            ctx.submit_boundary_layer(token, Arc::clone(&layer));
            layer
        });
        self.primitives = captured;
    }
}

impl Default for SectionCache {
    fn default() -> Self {
        Self::new()
    }
}

fn picture_layer(id: ElementId, primitives: &[Primitive]) -> Arc<Layer> {
    let primitives_arc: Arc<[Primitive]> = Arc::from(primitives.to_vec().into_boxed_slice());
    let ids: Arc<[PrimitiveId]> = Arc::from(
        (0..primitives.len())
            .map(|index| PrimitiveId::element(id, index as u64))
            .collect::<Box<[_]>>(),
    );
    let bounds = primitives
        .iter()
        .filter_map(Primitive::bounds)
        .reduce(|acc, next| acc.union(&next))
        .unwrap_or(Rect::ZERO);
    Layer::picture(id, bounds, primitives_arc, ids)
}

/// The chart's six sections, in [`SectionKind::ALL`] order.
pub struct ChartSections {
    caches: [SectionCache; 6],
}

impl ChartSections {
    /// Six empty caches.
    pub fn new() -> Self {
        Self {
            caches: std::array::from_fn(|_| SectionCache::new()),
        }
    }

    /// Each section's last outcome.
    pub fn statuses(&self) -> [SectionStatus; 6] {
        std::array::from_fn(|index| self.caches[index].status())
    }

    /// Render all six sections.
    ///
    /// Fingerprints: every section includes the size; the grids and axis follow
    /// the price range; the time grid and separators follow the first visible
    /// bar and the replay scroll; the axis and backfill follow the 4 Hz mock.
    pub fn render(
        &mut self,
        ctx: &mut RenderContext,
        geometry: &ChartGeometry,
        model: &ChartModelReplica,
        visible: &[Candle],
        grid_lines: usize,
    ) {
        let [width, height] = geometry.size_key();
        let first_time = visible.first().map_or(0, |candle| candle.time_s as u64);
        let lines = grid_lines as u64;
        let [background, horizontal, vertical, separators, axis, backfill] = &mut self.caches;
        background.render(ctx, fingerprint(&[width, height]), |ctx| {
            paint::paint_background(ctx, geometry);
        });
        horizontal.render(
            ctx,
            fingerprint(&[width, height, geometry.price_bucket(), lines]),
            |ctx| paint::paint_horizontal_grid(ctx, geometry, grid_lines),
        );
        vertical.render(
            ctx,
            fingerprint(&[width, height, first_time, geometry.scroll_key(), lines]),
            |ctx| paint::paint_vertical_grid(ctx, geometry, visible, grid_lines),
        );
        separators.render(
            ctx,
            fingerprint(&[width, height, first_time, geometry.scroll_key()]),
            |ctx| paint::paint_session_separators(ctx, geometry, visible),
        );
        axis.render(
            ctx,
            fingerprint(&[
                width,
                height,
                geometry.price_bucket(),
                model.mock_seq,
                lines,
            ]),
            |ctx| paint::paint_price_axis(ctx, geometry, grid_lines, model.last_price),
        );
        backfill.render(ctx, fingerprint(&[width, height, model.mock_seq]), |ctx| {
            paint::paint_backfill(ctx, geometry, model);
        });
    }
}

impl Default for ChartSections {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use kui::layout::Size;
    use kui::style::Color;

    use super::*;
    use crate::weights::ReplicaWeights;

    fn square(ctx: &mut RenderContext) {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::rgb(1, 2, 3));
    }

    #[test]
    fn a_repeated_fingerprint_replays_as_a_cache_hit_slice() {
        let mut cache = SectionCache::new();
        let mut first = RenderContext::new();
        cache.render(&mut first, 7, square);
        assert_eq!(cache.status(), SectionStatus::Miss);
        assert_eq!(first.boundary_slices().len(), 1);
        assert!(!first.boundary_slices()[0].cache_hit);

        let mut second = RenderContext::new();
        cache.render(&mut second, 7, |_| {
            unreachable!("a hit must not re-run the painter")
        });
        assert_eq!(cache.status(), SectionStatus::Hit);
        assert_eq!(second.boundary_slices().len(), 1);
        assert!(second.boundary_slices()[0].cache_hit);
        assert_eq!(second.primitives().len(), 1);
    }

    /// A replay names the capture it replays, and a repaint is a new one:
    /// the renderer keys its retained geometry on that id.
    #[test]
    fn a_replay_carries_the_id_of_the_capture_it_replays() {
        let mut cache = SectionCache::new();
        let slice_of = |cache: &mut SectionCache, fingerprint: u64| {
            let mut ctx = RenderContext::new();
            cache.render(&mut ctx, fingerprint, square);
            ctx.boundary_slices()[0]
        };
        let painted = slice_of(&mut cache, 7);
        let replayed = slice_of(&mut cache, 7);
        assert!(replayed.cache_hit);
        assert_eq!(replayed.capture_id, painted.capture_id);
        assert_eq!(slice_of(&mut cache, 7).capture_id, painted.capture_id);

        let repainted = slice_of(&mut cache, 8);
        assert!(!repainted.cache_hit);
        assert_ne!(repainted.capture_id, painted.capture_id);
        assert_eq!(slice_of(&mut cache, 8).capture_id, repainted.capture_id);
    }

    #[test]
    fn a_changed_fingerprint_repaints() {
        let mut cache = SectionCache::new();
        cache.render(&mut RenderContext::new(), 1, square);
        let mut next = RenderContext::new();
        cache.render(&mut next, 2, square);
        assert_eq!(cache.status(), SectionStatus::Miss);
        assert!(!next.boundary_slices()[0].cache_hit);
    }

    #[test]
    fn the_chart_emits_six_slices_and_hits_them_all_when_nothing_changes() {
        let weights = ReplicaWeights::default();
        let model = ChartModelReplica::synthetic(&weights);
        let visible = model.visible(weights.visible_candles);
        let geometry = ChartGeometry::new(Size::new(900.0, 600.0), visible, 0);
        let mut sections = ChartSections::new();
        let mut first = RenderContext::new();
        sections.render(&mut first, &geometry, &model, visible, weights.grid_lines);
        assert_eq!(first.boundary_slices().len(), 6);
        assert!(
            sections
                .statuses()
                .iter()
                .all(|status| *status == SectionStatus::Miss)
        );

        let mut second = RenderContext::new();
        sections.render(&mut second, &geometry, &model, visible, weights.grid_lines);
        assert!(
            sections
                .statuses()
                .iter()
                .all(|status| *status == SectionStatus::Hit)
        );
        assert!(second.boundary_slices().iter().all(|slice| slice.cache_hit));
    }

    #[test]
    fn a_mock_upsert_misses_the_mock_driven_sections_only() {
        let weights = ReplicaWeights::default();
        let mut model = ChartModelReplica::synthetic(&weights);
        let mut sections = ChartSections::new();
        let size = Size::new(900.0, 600.0);
        let visible = model.visible(weights.visible_candles).to_vec();
        let geometry = ChartGeometry::new(size, &visible, 0);
        sections.render(
            &mut RenderContext::new(),
            &geometry,
            &model,
            &visible,
            weights.grid_lines,
        );
        model.apply_mock_upsert(1);
        let visible = model.visible(weights.visible_candles).to_vec();
        let geometry = ChartGeometry::new(size, &visible, 0);
        sections.render(
            &mut RenderContext::new(),
            &geometry,
            &model,
            &visible,
            weights.grid_lines,
        );
        let [background, _, vertical, _, axis, backfill] = sections.statuses();
        assert_eq!(background, SectionStatus::Hit);
        assert_eq!(vertical, SectionStatus::Miss);
        assert_eq!(axis, SectionStatus::Miss);
        assert_eq!(backfill, SectionStatus::Miss);
    }
}
