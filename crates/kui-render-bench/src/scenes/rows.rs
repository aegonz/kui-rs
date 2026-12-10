//! The row-tree scene `render/rows_*` (A4): 1k or 4k active rows arranged in
//! depth-5 scrolled panes across the retained target at scale 2.
//!
//! Each pane is a disjoint tile with 31 rows and 24 leaf quads:
//! - depth 0: root row `0` (`RowKind::Affine`, scale 2.0)
//! - depth 1: pane container (`RowKind::Affine`, parent = root)
//! - depth 2: scroll viewport (`RowKind::Scroll`, parent = pane, axis-aligned
//!   clip viewport `[0, 0, PANE_W, PANE_H]` in the pane's local units)
//! - depth 3: inner content transform (`RowKind::Affine`, parent = scroll)
//! - depth 4: 4 opacity layers (`RowKind::Opacity`, parent = content)
//! - depth 5: 24 leaf rows (`RowKind::Affine`, 6 per opacity layer), each
//!   holding one 1-quad segment drawn on that leaf row.
//!
//! At [`RowsSize::K1`] (`33` panes = `11 × 3`) the scene populates `1,024`
//! rows (`0..1024`) and `792` quads. At [`RowsSize::K4`] (`132` panes =
//! `12 × 11`) it populates `4,093` rows (`0..4093`, inside `max_rows = 4096`)
//! and `3,168` quads. Pane 0 has the same viewport size in both sizes so the
//! GPU work of redrawing pane 0 stays fixed while the row table scales 4×.
//!
//! - **row_scroll_1**: moves pane 0's depth-2 `Scroll` row by ±1.5 pt (±3 px
//!   at 2×), changing 30 resolved rows while keeping the viewport fixed.
//! - **row_scroll_subpx**: alternates pane 0's depth-2 `Scroll` row between
//!   `-10.1` and `-10.2` pt (at 2×: `-20.2` and `-20.4` px, both snapping to
//!   `-20` device px), uploading 0 row bytes and returning
//!   `IdenticalComposite`.
//! - **row_pan_pane**: pans pane 0's depth-1 `Affine` container by ±1.0 pt
//!   (±2 px at 2×), changing 31 resolved rows and moving pane 0's viewport.
//! - **row_whole**: translates root row 0 by ±1.0 pt (±2 px at 2×), changing
//!   every active row in the table.

use kui_records::{
    DeltaFlags, FrameDelta, Layer, Paint, PaletteEntry, PropId, QuadRec, RowIndex, RowKind,
    RowLocal, SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;

use super::SceneGrid;
use super::quads::{self, Phase, SCALE};

/// Rows per pane: 1 pane Affine + 1 Scroll + 1 content Affine + 4 Opacity + 24 leaf Affines.
pub const ROWS_PER_PANE: u32 = 31;
/// Opacity groups per pane (depth 4).
const OPACITY_GROUPS: u32 = 4;
/// Leaf rows (and leaf quads) per opacity group (depth 5).
const LEAVES_PER_GROUP: u32 = 6;
/// Leaf rows (and leaf quads) per pane.
pub const LEAVES_PER_PANE: u32 = OPACITY_GROUPS * LEAVES_PER_GROUP;
/// Pane viewport width and height, in points (same at 1k and 4k).
const PANE_W: f32 = 120.0;
const PANE_H: f32 = 82.0;
/// Cell spacing between pane origins, in points (strictly larger than
/// `PANE_W`/`PANE_H` so panning a pane by 1 pt never overlaps a neighbour).
const CELL_W: f32 = 126.0;
const CELL_H: f32 = 88.0;
/// Margin from the target's top-left corner, in points.
const MARGIN: f32 = 4.0;
/// Palette entries.
const PALETTE: usize = 8;
/// Initial scroll offset of pane 0 (and sub-pixel phase low value), in points.
/// At 2× scale, `-10.1` and `-10.2` map to `-20.2` and `-20.4` device px,
/// both snapping to `-20.0` whole device px.
const SUBPX_A: f32 = 10.1;
const SUBPX_B: f32 = 10.2;
/// Step for [`Phase::RowScroll1`], in points (`3.0` device px at 2×).
const SCROLL_STEP_PT: f32 = 1.5;
/// Maximum scroll offset for [`Phase::RowScroll1`], in points.
const SCROLL_MAX_PT: f32 = 24.0;

/// How many active rows a [`RowsScene`] populates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowsSize {
    /// 33 panes (`11 × 3`): `1,024` active rows (`0..1024`), `792` leaf quads.
    K1,
    /// 132 panes (`12 × 11`): `4,093` active rows (`0..4093`), `3,168` leaf quads.
    K4,
}

impl RowsSize {
    /// Columns and rows of panes.
    pub const fn grid(self) -> (u32, u32) {
        match self {
            Self::K1 => (11, 3),
            Self::K4 => (12, 11),
        }
    }

    /// Number of panes.
    pub const fn panes(self) -> u32 {
        let (cols, rows) = self.grid();
        cols * rows
    }

    /// Active rows in the scene (root row `0` plus every pane's rows).
    pub const fn row_count(self) -> u32 {
        1 + self.panes() * ROWS_PER_PANE
    }

    /// Leaf segments (one quad per leaf row).
    pub const fn leaf_count(self) -> u32 {
        self.panes() * LEAVES_PER_PANE
    }

    /// The name in reports and bench IDs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::K1 => "1k",
            Self::K4 => "4k",
        }
    }
}

/// The app side of the depth-5 row-tree benchmark scene.
#[derive(Debug, Clone)]
pub struct RowsScene {
    size: RowsSize,
    palette: Vec<PaletteEntry>,
    /// Root row 0 x-translation, in points (toggled by `RowWhole`).
    root_x: f32,
    /// Pane 0 extra x-pan, in points (toggled by `RowPanPane`).
    pane0_pan_x: f32,
    /// Pane 0 scroll offset, in points (moved by `RowScroll1` / `RowScrollSubpx`).
    pane0_scroll_y: f32,
    /// Direction of `RowScroll1`.
    scroll_down: bool,
    /// Sub-pixel alternation state for `RowScrollSubpx`.
    subpx_high: bool,
}

impl RowsScene {
    /// Build a row-tree scene of `size` with pane 0 scrolled to `SUBPX_A`.
    pub fn new(size: RowsSize) -> Self {
        let palette = (0..PALETTE as u64)
            .map(|slot| PaletteEntry::from_color(quads::color(slot * 7919 + 17)))
            .collect();
        Self {
            size,
            palette,
            root_x: 0.0,
            pane0_pan_x: 0.0,
            pane0_scroll_y: SUBPX_A,
            scroll_down: true,
            subpx_high: false,
        }
    }

    /// The scene's size.
    pub const fn size(&self) -> RowsSize {
        self.size
    }

    /// First row index of `pane` (its depth-1 `Affine` container).
    pub const fn pane_row(pane: u32) -> u32 {
        1 + pane * ROWS_PER_PANE
    }

    /// Depth-2 `Scroll` row index of `pane`.
    pub const fn scroll_row(pane: u32) -> u32 {
        Self::pane_row(pane) + 1
    }

    /// Depth-3 inner content `Affine` row index of `pane`.
    const fn content_row(pane: u32) -> u32 {
        Self::pane_row(pane) + 2
    }

    /// Depth-4 `Opacity` row index for `group` (`0..OPACITY_GROUPS`) of `pane`.
    const fn opacity_row(pane: u32, group: u32) -> u32 {
        Self::pane_row(pane) + 3 + group
    }

    /// Depth-5 leaf `Affine` row index for `leaf` (`0..LEAVES_PER_PANE`) of `pane`.
    const fn leaf_row(pane: u32, leaf: u32) -> u32 {
        Self::pane_row(pane) + 3 + OPACITY_GROUPS + leaf
    }

    fn root_local(&self) -> RowLocal {
        RowLocal::new(None, RowKind::Affine).with_affine([
            [SCALE, 0.0],
            [0.0, SCALE],
            [self.root_x * SCALE, 0.0],
        ])
    }

    fn pane_local(&self, pane: u32) -> RowLocal {
        let (cols, _) = self.size.grid();
        let col = pane % cols;
        let row = pane / cols;
        let x = MARGIN + col as f32 * CELL_W + if pane == 0 { self.pane0_pan_x } else { 0.0 };
        let y = MARGIN + row as f32 * CELL_H;
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_translation(x, y)
    }

    fn scroll_local(&self, pane: u32) -> RowLocal {
        let parent = RowIndex::new(Self::pane_row(pane)).expect("pane row fits");
        let scroll_y = if pane == 0 {
            self.pane0_scroll_y
        } else {
            SUBPX_A
        };
        let mut row = RowLocal::new(Some(parent), RowKind::Scroll).with_translation(0.0, -scroll_y);
        row.params = [0.0, 0.0, PANE_W, PANE_H];
        row
    }

    fn write_pane(&self, delta: &mut FrameDelta, pane: u32) {
        let pane_idx = Self::pane_row(pane);
        let scroll_idx = Self::scroll_row(pane);
        let content_idx = Self::content_row(pane);

        delta.write_row(
            PropId::new(pane_idx, 0).expect("pane id"),
            self.pane_local(pane),
        );
        delta.write_row(
            PropId::new(scroll_idx, 0).expect("scroll id"),
            self.scroll_local(pane),
        );
        delta.write_row(
            PropId::new(content_idx, 0).expect("content id"),
            RowLocal::new(
                Some(RowIndex::new(scroll_idx).expect("scroll")),
                RowKind::Affine,
            )
            .with_translation(2.0, 2.0),
        );

        let content_parent = RowIndex::new(content_idx).expect("content");
        for group in 0..OPACITY_GROUPS {
            let op_idx = Self::opacity_row(pane, group);
            let mut op = RowLocal::new(Some(content_parent), RowKind::Opacity);
            op.opacity = 0.90 + 0.025 * group as f32;
            delta.write_row(PropId::new(op_idx, 0).expect("opacity id"), op);
        }

        let tile_w = (PANE_W - 8.0) / LEAVES_PER_GROUP as f32;
        let tile_h = (PANE_H - 8.0) / OPACITY_GROUPS as f32;
        for group in 0..OPACITY_GROUPS {
            let op_parent = RowIndex::new(Self::opacity_row(pane, group)).expect("opacity");
            for item in 0..LEAVES_PER_GROUP {
                let leaf = group * LEAVES_PER_GROUP + item;
                let leaf_idx = Self::leaf_row(pane, leaf);
                let lx = item as f32 * tile_w;
                let ly = group as f32 * tile_h;
                delta.write_row(
                    PropId::new(leaf_idx, 0).expect("leaf id"),
                    RowLocal::new(Some(op_parent), RowKind::Affine).with_translation(lx, ly),
                );

                let seg_id = pane * LEAVES_PER_PANE + leaf;
                let row_index = RowIndex::new(leaf_idx).expect("leaf row");
                let rect = [0.5, 0.5, tile_w - 0.5, tile_h - 0.5];
                let fill = Paint::slot(((pane + leaf) as usize % PALETTE) as u16);
                let quad = QuadRec::new(rect, fill, row_index).with_common_flags(flags::SNAP);
                let header = SegmentHeader {
                    id: SegmentId::new(seg_id, 0).expect("seg id"),
                    layer: Layer::Base,
                    root_row: row_index,
                    order_key: u64::from(seg_id) * 16,
                    clip_group: 0,
                };
                let mut seg = delta.begin_segment(header);
                seg.push(&[quad]);
                seg.finish();
            }
        }
    }

    /// A window's capacities for the scene: `max_rows = 4096` for both sizes.
    pub fn config(&self) -> WindowConfig {
        let segments = self.size.leaf_count().next_power_of_two().max(4096);
        WindowConfig {
            max_quads: (2 * segments).max(8192),
            max_lines: 4096,
            max_glyphs: 4096,
            max_rows: 4096,
            max_segments: segments,
            max_runs: segments,
            ..WindowConfig::default()
        }
    }

    /// Everything, as a FULL delta: root row 0, all panes (depth 5), all leaf
    /// segments, and the palette.
    pub fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::new();
        delta.flags.insert(DeltaFlags::FULL);
        delta.write_row(PropId::new(0, 0).expect("row 0"), self.root_local());
        for pane in 0..self.size.panes() {
            self.write_pane(&mut delta, pane);
        }
        delta
            .write_palette(0, &self.palette)
            .expect("the palette fits");
        delta
    }

    /// Reset `delta` and record the next frame of `phase` into it.
    pub fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        match phase {
            Phase::RowScroll1 => {
                let next = self.pane0_scroll_y
                    + if self.scroll_down {
                        SCROLL_STEP_PT
                    } else {
                        -SCROLL_STEP_PT
                    };
                if !(0.0..=SCROLL_MAX_PT).contains(&next) {
                    self.scroll_down = !self.scroll_down;
                }
                self.pane0_scroll_y += if self.scroll_down {
                    SCROLL_STEP_PT
                } else {
                    -SCROLL_STEP_PT
                };
                delta.write_row(
                    PropId::new(Self::scroll_row(0), 0).expect("scroll 0"),
                    self.scroll_local(0),
                );
            }
            Phase::RowScrollSubpx => {
                self.subpx_high = !self.subpx_high;
                self.pane0_scroll_y = if self.subpx_high { SUBPX_B } else { SUBPX_A };
                delta.write_row(
                    PropId::new(Self::scroll_row(0), 0).expect("scroll 0"),
                    self.scroll_local(0),
                );
            }
            Phase::RowPanPane => {
                self.pane0_pan_x = if self.pane0_pan_x == 0.0 { 1.0 } else { 0.0 };
                delta.write_row(
                    PropId::new(Self::pane_row(0), 0).expect("pane 0"),
                    self.pane_local(0),
                );
            }
            Phase::RowWhole => {
                self.root_x = if self.root_x == 0.0 { 1.0 } else { 0.0 };
                delta.write_row(PropId::new(0, 0).expect("row 0"), self.root_local());
            }
            _ => {}
        }
    }
}

/// The rows scene's family.
pub const FAMILY: &str = "rows";

impl SceneGrid for RowsScene {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        self.size.name()
    }

    fn records(&self) -> usize {
        self.size.leaf_count() as usize
    }

    fn config(&self) -> WindowConfig {
        Self::config(self)
    }

    fn full(&self) -> FrameDelta {
        Self::full(self)
    }

    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        Self::next(self, phase, delta);
    }

    fn phases(&self) -> &'static [Phase] {
        &[
            Phase::RowScroll1,
            Phase::RowScrollSubpx,
            Phase::RowPanPane,
            Phase::RowWhole,
        ]
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kui_records::RowResolved;
    use kui_render::{DeviceOptions, DeviceShared, Outcome, RetainedTarget, WindowRenderer};

    use super::*;
    use crate::scenes::quads::TARGET;

    #[test]
    fn tree_counts_and_depth_match_spec() {
        assert_eq!(RowsSize::K1.row_count(), 1_024);
        assert_eq!(RowsSize::K4.row_count(), 4_093);
        assert!(RowsSize::K4.row_count() <= 4_096);

        for size in [RowsSize::K1, RowsSize::K4] {
            let scene = RowsScene::new(size);
            let full = scene.full();
            assert_eq!(full.rows().len(), size.row_count() as usize);
            assert_eq!(full.segments().len(), size.leaf_count() as usize);
            assert_eq!(scene.config().max_rows, 4_096);

            // Verify every leaf row sits at exact depth 5 from root row 0.
            let mut parents = vec![None; size.row_count() as usize];
            for write in full.rows() {
                parents[write.id.index() as usize] = write.row.parent().map(RowIndex::get);
            }
            let first_leaf = RowsScene::leaf_row(0, 0);
            let last_leaf = RowsScene::leaf_row(size.panes() - 1, LEAVES_PER_PANE - 1);
            for leaf in [first_leaf, last_leaf] {
                let mut depth = 0u32;
                let mut cur = leaf;
                while let Some(p) = parents[cur as usize] {
                    depth += 1;
                    cur = p;
                }
                assert_eq!(cur, 0);
                assert_eq!(depth, 5);
            }
        }
    }

    #[test]
    fn phases_upload_expected_rows_and_outcomes() {
        let Ok(shared) = DeviceShared::new(&DeviceOptions::from_env()) else {
            return;
        };
        let shared = Arc::new(shared);
        let row_bytes = size_of::<RowResolved>() as u64;

        for size in [RowsSize::K1, RowsSize::K4] {
            let mut scene = RowsScene::new(size);
            let mut window = WindowRenderer::new(&shared, scene.config());
            let target = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
            let full = scene.full();
            let _ = window.apply(&full);
            let _ = window.render(&target);

            let mut delta = FrameDelta::new();

            // Sub-pixel scroll stays on the same whole device pixel:
            // 0 row bytes uploaded, 0 record bytes, IdenticalComposite.
            for _ in 0..4 {
                scene.next(Phase::RowScrollSubpx, &mut delta);
                assert_eq!(delta.rows().len(), 1);
                assert_eq!(delta.segments().len(), 0);
                let applied = window.apply(&delta);
                let frame = window.render(&target);
                assert_eq!(applied.row_bytes, 0, "{size:?}");
                assert_eq!(applied.record_bytes, 0, "{size:?}");
                assert_eq!(frame.outcome, Outcome::IdenticalComposite, "{size:?}");
            }

            // Scrolling pane 0 by 1.5 pt moves its Scroll row + 29 descendants = 30 rows,
            // and draws only pane 0's damaged viewport rect.
            scene.next(Phase::RowScroll1, &mut delta);
            let applied = window.apply(&delta);
            let frame = window.render(&target);
            assert_eq!(applied.row_bytes, 30 * row_bytes, "{size:?}");
            assert_eq!(applied.record_bytes, 0, "{size:?}");
            assert!(
                matches!(frame.outcome, Outcome::Damaged(n) if n >= 1),
                "{size:?}: {:?}",
                frame.outcome
            );

            // Panning pane 0 moves all 31 rows of pane 0 and draws in damaged rects.
            scene.next(Phase::RowPanPane, &mut delta);
            let applied = window.apply(&delta);
            let frame = window.render(&target);
            assert_eq!(applied.row_bytes, 31 * row_bytes, "{size:?}");
            assert_eq!(applied.record_bytes, 0, "{size:?}");
            assert!(
                matches!(frame.outcome, Outcome::Damaged(n) if n >= 1),
                "{size:?}: {:?}",
                frame.outcome
            );

            // Translating root row 0 changes every active row in the table.
            scene.next(Phase::RowWhole, &mut delta);
            let applied = window.apply(&delta);
            let _ = window.render_full(&target);
            assert_eq!(
                applied.row_bytes,
                u64::from(size.row_count()) * row_bytes,
                "{size:?}"
            );
            assert_eq!(applied.record_bytes, 0, "{size:?}");
        }
    }
}
