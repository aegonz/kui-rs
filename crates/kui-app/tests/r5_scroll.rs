//! R5-3 end-to-end headless proof for M1's `W2a` scroll-container seam:
//!
//! 1. A 1,000-label scroll container mounted with `SegmentSpec { root: true, .. }`,
//!    `rows: 1`, and `child_row: Some(0)` draws its own chrome on `origin_row`
//!    (outside scroll & clip), while 1,000 non-root `Label` children and a
//!    nested segment-root `Badge` child hang from its `RowKind::Scroll` row.
//! 2. Scrolling updates only `Local<[f32; 2]>`: 0 `Build`/`Measure`/`Place`/`Paint`
//!    runs, 1 `Props` run, 0 record bytes uploaded, 1 `RowWrite` (64 B resolved
//!    row uploaded), and 0 steady-frame heap allocations.
//! 3. Sub-pixel scrolling staying on the same whole device pixel uploads 0 row
//!    bytes, runs 0 `Containers::update` `geom()` calls, and returns
//!    `Outcome::IdenticalComposite`.
//! 4. Labels, nested segment roots, and chrome are cut pixel-exactly at the
//!    viewport's edges at both `1×` and `2×` (`OracleTolerance::EXACT`).
//! 5. `RESYNC` (`FULL` frame) re-runs `Props` with `cx.full() == true` and
//!    restores the exact scrolled picture byte-for-byte.
//! 6. Unmounting the scrolled subtree queues `delta.remove_row` for both
//!    `origin_row` and `child_row`, clearing rows cleanly on `WindowRenderer`
//!    so stale writes afterwards are rejected.
//! 7. Moving a row holding only a `BARRIER` (`EffectRec`) causes 0 phantom
//!    damage (`Outcome::IdenticalComposite`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use image::RgbaImage;
use kui_app::testing::device;
use kui_core::cells::Local;
use kui_core::layout::{Align2, Constraints, Size};
use kui_core::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    self, Body, BuildCx, Config, MeasureCx, PaintCx, Phases, PlaceCx, PropsCx, Rd, StateId,
    TextConfig, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_oracle::{GlyphSlot, Glyphs, Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, DeltaFlags, EffectRec, FrameDelta, GlyphRec, KindId, Layer, Paint,
    PropId, QuadRec, RowIndex, RowKind, RowLocal, RowResolved, SegmentHeader, SegmentId,
};
use kui_render::regions::current_index;
use kui_render::{
    DeviceShared, GlyphRaster, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage, StyleId,
    TextStyle,
};
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = Counting::tagged(current_index);

const LABELS: usize = 1_000;
const VIEWPORT_POS: [f32; 2] = [20.0, 30.0];
const VIEWPORT_SIZE: [f32; 2] = [280.0, 200.0];
const LABEL_HEIGHT: f32 = 20.0;
const WINDOW_PTS: (u32, u32) = (640, 480);

const DELTA_CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 20,
    segments: 2_048,
    runs: 4_096,
    edits: 2_048,
    ids: 4_096,
};

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct ScrollState {
        offset: Local<[f32; 2]>,
    }
}

struct Root {
    state: Option<StateId<ScrollState>>,
    style: StyleId,
    scroll: Option<NodeId>,
}

impl Body for Root {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if self.scroll.is_some() {
            return;
        }
        let spec = MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, 4),
            rows: 1,
            ..MountSpec::new(NodeKind::new(1))
        }
        .segment(SegmentSpec {
            overlay: false,
            root: true,
        })
        .child_row(0);
        let scroll = cx
            .mount(
                Some(cx.node()),
                At::End,
                spec,
                ScrollContainer {
                    state: self
                        .state
                        .expect("scroll state inserted before first frame"),
                    style: self.style,
                    labels: Vec::new(),
                    badge: None,
                    props_runs: 0,
                    full_props_runs: 0,
                    paint_runs: 0,
                },
            )
            .expect("mount scroll container");
        self.scroll = Some(scroll);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(scroll) = self.scroll {
            cx.measure(
                scroll,
                Constraints::tight(Size::new(VIEWPORT_SIZE[0], VIEWPORT_SIZE[1])),
            );
        }
        Size::new(WINDOW_PTS.0 as f32, WINDOW_PTS.1 as f32)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(scroll) = self.scroll {
            cx.place(scroll, VIEWPORT_POS[0], VIEWPORT_POS[1]);
        }
    }
}

struct ScrollContainer {
    state: StateId<ScrollState>,
    style: StyleId,
    labels: Vec<NodeId>,
    badge: Option<NodeId>,
    props_runs: u64,
    full_props_runs: u64,
    paint_runs: u64,
}

impl Body for ScrollContainer {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if !self.labels.is_empty() {
            return;
        }
        let label_spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(32),
            ..MountSpec::new(NodeKind::new(2))
        }
        .segment(SegmentSpec {
            overlay: false,
            root: false,
        });
        let me = cx.node();
        self.labels.reserve(LABELS);
        for i in 0..LABELS {
            let color = if i % 2 == 0 {
                Color::rgb(235, 240, 250)
            } else {
                Color::rgb(175, 215, 255)
            };
            let id = cx
                .mount(
                    Some(me),
                    At::End,
                    label_spec,
                    Label {
                        text: format!("Row {i:04}: KUI scroll"),
                        style: self.style,
                        color,
                    },
                )
                .expect("mount label");
            self.labels.push(id);
        }
        // A nested segment-root child that crosses the viewport top edge at
        // scroll_y = 213.4 so both non-root and segment-root descendants are
        // verified under `child_row`.
        let badge_spec = MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, 1),
            ..MountSpec::new(NodeKind::new(3))
        }
        .segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        self.badge = Some(
            cx.mount(Some(me), At::End, badge_spec, Badge)
                .expect("mount badge"),
        );
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let label_c = Constraints::tight(Size::new(220.0, LABEL_HEIGHT));
        for &id in &self.labels {
            cx.measure(id, label_c);
        }
        if let Some(badge) = self.badge {
            cx.measure(badge, Constraints::tight(Size::new(24.0, 24.0)));
        }
        Size::new(VIEWPORT_SIZE[0], VIEWPORT_SIZE[1])
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        for (i, &id) in self.labels.iter().enumerate() {
            cx.place(id, 8.0, i as f32 * LABEL_HEIGHT);
        }
        if let Some(badge) = self.badge {
            cx.place(badge, 244.0, 205.0);
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.paint_runs += 1;
        // Chrome painted on `origin_row`: background + top/bottom border bars
        // OUTSIDE `[0, 0, VIEWPORT_SIZE[0], VIEWPORT_SIZE[1]]` so any mistaken
        // routing of the container's own paint onto `child_row` would clip or
        // scroll them away.
        cx.fill_rect(
            [0.0, 0.0, VIEWPORT_SIZE[0], VIEWPORT_SIZE[1]],
            Paint::Literal(Color::rgb(24, 28, 36)),
        );
        cx.fill_rect(
            [-2.0, -3.0, VIEWPORT_SIZE[0] + 2.0, 0.0],
            Paint::Literal(Color::rgb(90, 145, 230)),
        );
        cx.fill_rect(
            [
                -2.0,
                VIEWPORT_SIZE[1],
                VIEWPORT_SIZE[0] + 2.0,
                VIEWPORT_SIZE[1] + 3.0,
            ],
            Paint::Literal(Color::rgb(90, 145, 230)),
        );
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.props_runs += 1;
        if cx.full() {
            self.full_props_runs += 1;
        }
        let [sx, sy] = *rd.local(&rd.state(self.state).offset);
        let scroll_id = cx.row(0).expect("scroll container owns row 0");
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(-sx, -sy);
        row.params = [0.0, 0.0, VIEWPORT_SIZE[0], VIEWPORT_SIZE[1]];
        cx.delta().write_row(scroll_id, row);
    }
}

struct Label {
    text: String,
    style: StyleId,
    color: Color,
}

impl Body for Label {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let _ = cx.text(&self.text, self.style);
        Size::new(220.0, LABEL_HEIGHT)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.text_str(
            [0.0, 2.0],
            &self.text,
            self.style,
            Align2::LEFT_TOP,
            Paint::Literal(self.color),
        );
    }
}

struct Badge;

impl Body for Badge {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(24.0, 24.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect(
            [0.0, 0.0, 24.0, 24.0],
            Paint::Literal(Color::rgb(240, 160, 40)),
        );
    }
}

struct OwnedRaster {
    generation: u8,
    size: [u16; 2],
    bearing: [i16; 2],
    /// The raster's format, as kui-text drew it (RGBA for a colour glyph).
    format: kui_records::SlotFormat,
    coverage: Vec<u8>,
}

struct MirrorSeg {
    id: SegmentId,
    layer: Layer,
    order_key: u64,
    items: Vec<Item>,
}

/// Deterministic mirror of `FrameDelta` + synchronous glyph rasterizer feeding
/// both `DeviceShared::fill_glyph` and `kui_oracle::render_with_glyphs`.
struct OracleMirror {
    faces: RasterFaces,
    rasterizer: GlyphRasterizer,
    image: RasterImage,
    slots: Vec<OwnedRaster>,
    segments: BTreeMap<u32, MirrorSeg>,
    rows: BTreeMap<u32, RowLocal>,
    row_gens: BTreeMap<u32, u32>,
}

/// The slot format of a raster kui-text drew: RGBA for a colour glyph.
fn format_of(image: &RasterImage) -> kui_records::SlotFormat {
    if image.is_color() {
        kui_records::SlotFormat::Rgba8
    } else {
        kui_records::SlotFormat::Coverage
    }
}

impl OracleMirror {
    fn new(lib: &FontLibrary) -> Self {
        Self {
            faces: lib.raster_faces(),
            rasterizer: GlyphRasterizer::new(),
            image: RasterImage::new(),
            slots: Vec::new(),
            segments: BTreeMap::new(),
            rows: BTreeMap::new(),
            row_gens: BTreeMap::new(),
        }
    }

    /// Rasterize newly assigned glyph slots into `shared` and update the
    /// mirror from `delta`.
    fn apply(&mut self, shared: &DeviceShared, delta: &FrameDelta) {
        let full = delta.flags.contains(DeltaFlags::FULL);
        if full {
            self.segments.clear();
            self.rows.clear();
            self.row_gens.clear();
            self.slots.clear();
        } else if delta.flags.contains(DeltaFlags::SLOTS_RESET) {
            self.slots.clear();
        }
        for assign in delta.slot_assignments() {
            let idx = assign.slot.index() as usize;
            if self.slots.len() <= idx {
                self.slots.resize_with(idx + 1, || OwnedRaster {
                    generation: 0,
                    size: [0, 0],
                    bearing: [0, 0],
                    format: kui_records::SlotFormat::Coverage,
                    coverage: Vec::new(),
                });
            }
            let key = GlyphKey::from_bits(assign.key.words()).expect("valid glyph key");
            let drawn = self
                .faces
                .rasterize(key, &mut self.rasterizer, &mut self.image)
                .expect("bundled font face");
            if drawn {
                let [w, h] = self.image.size();
                let [bx, by] = self.image.offset();
                let size = [u16::try_from(w).unwrap(), u16::try_from(h).unwrap()];
                let bearing = [i16::try_from(bx).unwrap(), i16::try_from(by).unwrap()];
                let coverage = self.image.pixels().to_vec();
                let format = format_of(&self.image);
                if size[0] > 0 && size[1] > 0 {
                    shared
                        .fill_glyph(
                            assign.key,
                            &GlyphRaster {
                                size,
                                bearing,
                                format,
                                pixels: &coverage,
                            },
                        )
                        .expect("glyph heap room");
                }
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size,
                    bearing,
                    format,
                    coverage,
                };
            } else {
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size: [0, 0],
                    bearing: [0, 0],
                    format: kui_records::SlotFormat::Coverage,
                    coverage: Vec::new(),
                };
            }
        }
        for &id in delta.removed() {
            if self
                .segments
                .get(&id.index())
                .is_some_and(|s| s.id.generation() <= id.generation())
            {
                self.segments.remove(&id.index());
            }
        }
        for edit in delta.order_edits().iter().chain(delta.rekeys()) {
            if let Some(seg) = self.segments.get_mut(&edit.id.index())
                && seg.id == edit.id
            {
                seg.order_key = edit.key;
            }
        }
        for write in delta.segments() {
            let mut items = Vec::new();
            for run in delta.runs_of(write) {
                if let Some(quads) = delta.run_records::<QuadRec>(run) {
                    items.extend(quads.iter().copied().map(Item::Quad));
                } else if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
                    items.extend(glyphs.iter().copied().map(Item::Glyph));
                }
            }
            self.segments.insert(
                write.id.index(),
                MirrorSeg {
                    id: write.id,
                    layer: write.layer,
                    order_key: write.order_key,
                    items,
                },
            );
        }
        for &id in delta.removed_rows() {
            if self
                .row_gens
                .get(&id.index())
                .is_some_and(|&g| g <= id.generation())
            {
                self.rows.remove(&id.index());
                self.row_gens.remove(&id.index());
            }
        }
        for write in delta.rows() {
            let idx = write.id.index();
            if self
                .row_gens
                .get(&idx)
                .is_none_or(|&g| write.id.generation() >= g)
            {
                self.rows.insert(idx, write.row);
                self.row_gens.insert(idx, write.id.generation());
            }
        }
    }

    fn resolve_rows(&self) -> Vec<RowResolved> {
        let len = self
            .rows
            .keys()
            .next_back()
            .map_or(0, |&max| max as usize + 1);
        let mut out: Vec<Option<RowResolved>> = vec![None; len];
        fn resolve_one(
            idx: usize,
            rows: &BTreeMap<u32, RowLocal>,
            out: &mut [Option<RowResolved>],
        ) -> RowResolved {
            if let Some(cached) = out[idx] {
                return cached;
            }
            let Some(row) = rows.get(&(idx as u32)) else {
                out[idx] = Some(RowResolved::IDENTITY);
                return RowResolved::IDENTITY;
            };
            let parent = match row.parent() {
                Some(p) if (p.get() as usize) < out.len() => {
                    resolve_one(p.get() as usize, rows, out)
                }
                _ => RowResolved::IDENTITY,
            };
            let [axis_x, axis_y, offset] = parent.affine;
            let map =
                |[x, y]: [f32; 2]| [axis_x[0] * x + axis_y[0] * y, axis_x[1] * x + axis_y[1] * y];
            let place = |pt: [f32; 2]| {
                let [x, y] = map(pt);
                [x + offset[0], y + offset[1]]
            };
            let [col_x, col_y, origin] = row.affine;
            let mut affine = [map(col_x), map(col_y), place(origin)];
            let scale = axis_x[0];
            let near = 1.02 * 1.0e-5 * scale.max(axis_y[1]);
            let is_scale = scale > 0.0
                && axis_y[1] > 0.0
                && axis_x[1].abs() <= near
                && axis_y[0].abs() <= near
                && (axis_y[1] - scale).abs() <= 2.0 * near;
            if row.row_kind() == Some(RowKind::Scroll) && is_scale {
                let [x, y] = map(origin);
                affine[2] = [offset[0] + x.round(), offset[1] + y.round()];
            }
            let mut clip_box = parent.clip_box;
            let [x0, y0, x1, y1] = row.params;
            if matches!(row.row_kind(), Some(RowKind::Scroll | RowKind::Clip)) && x0 < x1 && y0 < y1
            {
                let corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(place);
                let (xs, ys) = (corners.map(|p| p[0]), corners.map(|p| p[1]));
                let low = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
                let high = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
                clip_box = [
                    clip_box[0].max(low(xs)),
                    clip_box[1].max(low(ys)),
                    clip_box[2].min(high(xs)),
                    clip_box[3].min(high(ys)),
                ];
            }
            let res = RowResolved::new(
                affine,
                parent.opacity * row.opacity,
                RowLocal::NO_CLIP,
                clip_box,
            );
            out[idx] = Some(res);
            res
        }
        for idx in 0..len {
            let _ = resolve_one(idx, &self.rows, &mut out);
        }
        out.into_iter()
            .map(|r| r.unwrap_or(RowResolved::IDENTITY))
            .collect()
    }

    fn assert_exact(
        &self,
        shared: &DeviceShared,
        target: &RetainedTarget,
        scale: f32,
        label: &str,
    ) -> Vec<u8> {
        let (width, height) = target.size();
        let rows = self.resolve_rows();
        let mut ordered: Vec<&MirrorSeg> = self.segments.values().collect();
        ordered.sort_by_key(|s| (s.layer as u8, s.order_key));
        let mut items = Vec::new();
        for seg in ordered {
            items.extend_from_slice(&seg.items);
        }
        let slots: Vec<GlyphSlot<'_>> = self
            .slots
            .iter()
            .map(|s| GlyphSlot {
                generation: s.generation,
                size: s.size,
                bearing: s.bearing,
                format: s.format,
                pixels: &s.coverage,
            })
            .collect();
        let dashes = DashEntry::default_table();
        let oracle = kui_oracle::render_with_glyphs(
            &Scene {
                width,
                height,
                clear: [0.0; 4],
                palette: &[],
                rows: &rows,
                dashes: &dashes,
            },
            &Glyphs {
                scale,
                slots: &slots,
            },
            &items,
        );
        assert!(
            oracle.image().pixels().any(|p| p.0[3] > 0),
            "{label}: oracle image is blank"
        );
        let raw = target.read_pixels(shared);
        let mut rgba = raw.clone();
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let actual = RgbaImage::from_raw(width, height, rgba).expect("target size");
        let report = oracle.compare(&actual, OracleTolerance::EXACT);
        assert!(report.passed, "{label} (scale={scale}): {report}");
        raw
    }
}

struct ScrollRig {
    shared: Arc<DeviceShared>,
    phases: Phases,
    state: StateId<ScrollState>,
    scroll_node: NodeId,
    scroll_origin: PropId,
    scroll_row: PropId,
    delta: FrameDelta,
    renderer: WindowRenderer,
    target: RetainedTarget,
    mirror: OracleMirror,
}

impl ScrollRig {
    fn new(scale: f32) -> Self {
        let shared = device();
        let lib = fonts();
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
        let cfg = Config {
            nodes: 2_048,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&lib), declared));
        let width = (WINDOW_PTS.0 as f32 * scale).round() as u32;
        let height = (WINDOW_PTS.1 as f32 * scale).round() as u32;

        let mut phases = Phases::new(
            cfg,
            || {},
            Root {
                state: None,
                style,
                scroll: None,
            },
        );
        let state = phases.lease().insert_state(|cx| ScrollState {
            offset: cx.local([0.0, 213.4]),
        });
        let root = phases.root();
        phases.lease().body_mut::<Root>(root).expect("root").state = Some(state);
        phases.set_viewport(width, height, scale);

        let mut delta = FrameDelta::with_capacity(DELTA_CAP);
        let first = phases.frame(true, &mut delta);
        assert!(first.shown, "initial FULL frame must show");

        let scroll_node = phases
            .body::<Root>(root)
            .unwrap()
            .scroll
            .expect("scroll mounted");
        let scroll_ref = phases.nodes().node(scroll_node).unwrap();
        let scroll_origin = scroll_ref.origin_row().expect("scroll origin");
        let scroll_row = scroll_ref.child_row().expect("scroll child_row");

        let mut renderer = WindowRenderer::new(
            &shared,
            WindowConfig {
                max_quads: 1_024,
                max_glyphs: 32_768,
                max_rows: 256,
                max_segments: 2_048,
                max_runs: 4_096,
                staging_region_bytes: 4 << 20,
                scale,
                ..WindowConfig::default()
            },
        );
        let target = RetainedTarget::new(&shared, width, height);
        let mut mirror = OracleMirror::new(&lib);
        mirror.apply(&shared, &delta);
        let apply = renderer.apply(&delta);
        assert!(!apply.resync_requested);
        let report = renderer.render(&target);
        assert_eq!(report.outcome, Outcome::Full);
        assert_eq!(renderer.counters().stale_row_writes, 0);

        Self {
            shared,
            phases,
            state,
            scroll_node,
            scroll_origin,
            scroll_row,
            delta,
            renderer,
            target,
            mirror,
        }
    }

    fn scroll_to(
        &mut self,
        y: f32,
    ) -> (
        kui_core::visits::Visits,
        usize,
        kui_render::ApplyReport,
        kui_render::FrameReport,
        Snapshot,
    ) {
        self.delta.reset();
        let before_visits = self.phases.visits();
        let before_alloc = Snapshot::now();
        self.phases.lease().update(self.state, |st, marks| {
            st.offset.set(marks, [0.0, y]);
        });
        let frame = self.phases.frame(false, &mut self.delta);
        let allocs = Snapshot::now().since(before_alloc);
        assert!(frame.shown, "scroll frame must emit RowWrite");
        let visits = self.phases.visits().since(before_visits);
        let delta_rows = self.delta.rows().len();
        assert!(
            self.delta.segments().is_empty(),
            "scroll must emit 0 segments"
        );
        let apply = self.renderer.apply(&self.delta);
        let report = self.renderer.render(&self.target);
        self.mirror.apply(&self.shared, &self.delta);
        (visits, delta_rows, apply, report, allocs)
    }

    fn assert_resync_and_unmount(&mut self, scale: f32, expected_px: &[u8]) {
        // 4. RESYNC (FULL frame) re-emits the Scroll row via Props with
        //    `cx.full() == true` and reproduces the exact scrolled picture.
        let fulls_before = self
            .phases
            .body::<ScrollContainer>(self.scroll_node)
            .unwrap()
            .full_props_runs;
        self.delta.reset();
        let full = self.phases.frame(true, &mut self.delta);
        assert!(full.shown);
        assert!(self.delta.flags.contains(DeltaFlags::FULL));
        assert_eq!(
            self.phases
                .body::<ScrollContainer>(self.scroll_node)
                .unwrap()
                .full_props_runs,
            fulls_before + 1,
            "FULL must invoke ScrollContainer::props with cx.full() == true"
        );
        assert!(
            self.delta.rows().iter().any(|w| w.id == self.scroll_row),
            "FULL delta must contain re-emitted Scroll row"
        );
        self.mirror.apply(&self.shared, &self.delta);
        let apply = self.renderer.apply(&self.delta);
        assert!(!apply.resync_requested);
        let report = self.renderer.render(&self.target);
        assert_eq!(report.outcome, Outcome::Full);
        let resync_px = self
            .mirror
            .assert_exact(&self.shared, &self.target, scale, "after_resync");
        assert_eq!(
            resync_px.as_slice(),
            expected_px,
            "RESYNC must reproduce the exact scrolled picture byte-for-byte"
        );

        // 5. Unmount removes both `origin_row` and `scroll_row`, clears the
        //    target, and subsequent stale writes to `scroll_row` are rejected.
        self.delta.reset();
        let root = self.phases.root();
        {
            let mut lease = self.phases.lease();
            lease.body_mut::<Root>(root).expect("root").scroll = None;
            lease.unmount(self.scroll_node).unwrap();
        }
        let unmount_frame = self.phases.frame(false, &mut self.delta);
        assert!(unmount_frame.shown);
        assert!(
            self.delta.removed_rows().contains(&self.scroll_origin),
            "unmount must remove scroll origin row"
        );
        assert!(
            self.delta.removed_rows().contains(&self.scroll_row),
            "unmount must remove scroll child_row"
        );
        self.mirror.apply(&self.shared, &self.delta);
        let _ = self.renderer.apply(&self.delta);
        let _unmount_report = self.renderer.render(&self.target);
        assert_eq!(self.renderer.counters().stale_row_writes, 0);
        let cleared = self.target.read_pixels(&self.shared);
        assert!(
            cleared.iter().all(|&b| b == 0),
            "unmounting the scroll subtree must clear the target"
        );

        let mut stale_delta = FrameDelta::new();
        let newer = PropId::new(self.scroll_row.index(), self.scroll_row.generation() + 1).unwrap();
        stale_delta.write_row(newer, RowLocal::new(None, RowKind::Affine));
        let _ = self.renderer.apply(&stale_delta);
        stale_delta.reset();
        stale_delta.write_row(self.scroll_row, RowLocal::new(None, RowKind::Affine));
        let _ = self.renderer.apply(&stale_delta);
        let _stale_report = self.renderer.render(&self.target);
        assert_eq!(
            self.renderer.counters().stale_row_writes,
            1,
            "stale write to unmounted scroll row must be rejected"
        );
    }
}

fn lane_visits(v: &kui_core::visits::Visits) -> (u64, u64, u64, u64, u64) {
    (
        v.lane(phase::BUILD),
        v.lane(phase::MEASURE),
        v.lane(phase::PLACE),
        v.lane(phase::PAINT),
        v.lane(phase::PROPS),
    )
}

fn run_scroll_suite(scale: f32) {
    let mut rig = ScrollRig::new(scale);
    // 1. Initial scrolled picture (y = 213.4 cuts labels & segment-root badge
    //    cleanly at the viewport top/bottom edges; chrome stays on origin_row).
    rig.mirror
        .assert_exact(&rig.shared, &rig.target, scale, "initial_scrolled");

    // 2. Warm up once, then prove steady scroll has 0 Build/Measure/Place/Paint,
    //    1 Props, 0 record bytes, 1 RowWrite (2 resolved rows: scroll + badge
    //    origin, 0 for the 1,000 labels), 0 heap allocs, and exact pixels.
    let _ = rig.scroll_to(220.0);
    let (visits, delta_rows, apply, report, allocs) = rig.scroll_to(229.1);
    assert_eq!(
        lane_visits(&visits),
        (0, 0, 0, 0, 1),
        "scroll must run ONLY Props (scale={scale}): {visits:?}"
    );
    assert_eq!(delta_rows, 1, "scroll emits exactly 1 RowWrite");
    assert_eq!(apply.record_bytes, 0, "scroll uploads 0 record bytes");
    assert_eq!(
        apply.row_bytes,
        2 * 64,
        "scroll uploads only scroll_row + nested badge origin (2 * 64 B), 0 for the 1,000 labels"
    );
    assert!(
        matches!(report.outcome, Outcome::Damaged(n) if n >= 1),
        "scroll damages only the viewport: {:?}",
        report.outcome
    );
    assert_eq!(rig.renderer.counters().stale_row_writes, 0);
    assert_eq!(
        allocs.allocs(),
        0,
        "steady scroll step must allocate 0 heap blocks on UI thread (scale={scale}): {allocs:?}"
    );
    let after_scroll_px = rig
        .mirror
        .assert_exact(&rig.shared, &rig.target, scale, "after_scroll");

    // 3. Sub-pixel scroll staying on the same whole device pixel:
    //    at 1x: 229.1 -> 229.2 both round to -229 device px;
    //    at 2x: 229.1 -> 229.15 -> -458.2 vs -458.3 both round to -458 device px.
    let subpx_y = if scale == 1.0 { 229.2 } else { 229.15 };
    let geom_before = rig.renderer.row_geom_calls();
    let (visits, delta_rows, apply, report, allocs) = rig.scroll_to(subpx_y);
    assert_eq!(lane_visits(&visits), (0, 0, 0, 0, 1));
    assert_eq!(delta_rows, 1);
    assert_eq!(apply.record_bytes, 0);
    assert_eq!(apply.row_bytes, 0, "sub-pixel no-op uploads 0 row bytes");
    assert_eq!(
        rig.renderer.row_geom_calls(),
        geom_before,
        "sub-pixel no-op skips Containers::update geom() calls"
    );
    assert_eq!(
        report.outcome,
        Outcome::IdenticalComposite,
        "sub-pixel no-op must return IdenticalComposite"
    );
    assert_eq!(allocs.allocs(), 0, "sub-pixel no-op allocates 0 blocks");

    rig.assert_resync_and_unmount(scale, &after_scroll_px);
}

#[test]
fn scroll_1k_labels_exact_at_1x() {
    run_scroll_suite(1.0);
}

#[test]
fn scroll_1k_labels_exact_at_2x() {
    run_scroll_suite(2.0);
}

/// R5-3 (`damage.rs`): preserving `BARRIER` entries in `Layering::row_entries`
/// must NOT introduce phantom damage when a row holding only an `EffectRec`
/// barrier moves.
#[test]
fn barrier_row_move_causes_no_phantom_damage() {
    let shared = device();
    let mut renderer = WindowRenderer::new(
        &shared,
        WindowConfig {
            max_quads: 64,
            max_rows: 16,
            max_segments: 16,
            ..WindowConfig::default()
        },
    );
    let target = RetainedTarget::new(&shared, 160, 120);
    let row0 = PropId::new(0, 0).unwrap();
    let row1 = PropId::new(1, 0).unwrap();
    let r0 = RowIndex::ZERO;
    let r1 = RowIndex::new(1).unwrap();

    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.write_row(row0, RowLocal::new(None, RowKind::Affine));
    delta.write_row(
        row1,
        RowLocal::new(Some(r0), RowKind::Affine).with_translation(10.0, 10.0),
    );
    let mut seg0 = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(0, 0).unwrap(),
        layer: Layer::Base,
        root_row: r0,
        order_key: 1,
        clip_group: 0,
    });
    seg0.push(&[QuadRec::new(
        [0.0, 0.0, 40.0, 40.0],
        Paint::Literal(Color::rgb(200, 50, 50)),
        r0,
    )]);
    seg0.finish();
    let mut seg1 = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(1, 0).unwrap(),
        layer: Layer::Base,
        root_row: r1,
        order_key: 2,
        clip_group: 0,
    });
    seg1.push(&[EffectRec::new([5.0, 5.0, 45.0, 45.0], 0, 0, r1)]);
    seg1.finish();

    let _ = renderer.apply(&delta);
    let first = renderer.render(&target);
    assert_eq!(first.outcome, Outcome::Full);
    assert_eq!(first.effect_barriers, 1);

    // Move row 1 (holding ONLY the no-op EffectRec barrier): must cause 0 damage.
    delta.reset();
    delta.write_row(
        row1,
        RowLocal::new(Some(r0), RowKind::Affine).with_translation(50.0, 60.0),
    );
    let _ = renderer.apply(&delta);
    let moved = renderer.render(&target);
    assert_eq!(
        moved.outcome,
        Outcome::IdenticalComposite,
        "moving a row with only a BARRIER entry must cause zero phantom damage"
    );
}
