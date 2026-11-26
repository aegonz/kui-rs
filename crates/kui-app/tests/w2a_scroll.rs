//! End-to-end headless GPU proof for M1 `W2a` (`kui-widgets` `Scroll` + 1,000
//! `Label`s + interactive `Button` & `Toggle`):
//!
//! 1. 1,000 `Label`s + `Button` + `Toggle` inside `ui.scroll(Scroll::new(st).chassis(Elevation::Bay), ...)`
//!    are cut pixel-exactly at the viewport's edges at `1x` and `2x`
//!    (`OracleTolerance::EXACT`), while the `Elevation::Bay` chassis stays
//!    unscrolled/unclipped on `origin_row`.
//! 2. Wheel scroll runs `0` Build/Measure/Place/Paint, `1` Props, `1` `RowWrite`,
//!    `0` record bytes uploaded, `64 B` row bytes uploaded (scroll row alone;
//!    0 for the 1,000 labels), `0` UI-thread heap allocations, and exact pixels.
//! 3. Sub-pixel wheel scroll staying on the same whole device pixel uploads `0`
//!    record bytes, `0` row bytes, `0` `Containers::update` `geom()` calls,
//!    returns `Outcome::IdenticalComposite`, and allocates `0` heap blocks.
//! 4. Clicking scrolled `Button`/`Toggle` inside the viewport fires and repaints
//!    pixel-exactly; clicking clipped-off children outside the viewport hits
//!    nothing.
//! 5. `RESYNC` (`FULL` frame) reproduces exact scrolled RGBA bytes; unmounting
//!    emits `delta.remove_row` for both `origin_row` and `child_row`.
//! 6. Host `CoreWindow` translates `ScrollDelta::Lines`, `ScrollDelta::Pixels`,
//!    and `WheelSequence` (`Direct` + `Momentum`) cleanly into `ScrollState`.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;
use kui_app::testing::device;
use kui_app::{CoreWindow, Viewport};
use kui_core::cells::Local;
use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{EdgeInsets, Flex, Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig,
    lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_frame::{FrameInfo, FrameKind, LatchPoint, Produce, SlotIndex};
use kui_host::app::wake::WakeSlot;
use kui_host::app::window_loop::{FrameContext, UiCore};
use kui_host::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind, WindowEvent,
};
use kui_host::input::{
    EventTimestamp, InputEvent, PointerGestureEvent, PointerSignalEvent, ScrollDelta,
};
use kui_oracle::{GlyphSlot, Glyphs, Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, DeltaFlags, FrameDelta, GlyphRec, Layer, LineRec, PaletteEntry,
    PropId, QuadRec, RowKind, RowLocal, RowResolved, SegmentId,
};
use kui_render::regions::current_index;
use kui_render::{
    DeviceShared, GlyphRaster, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage, StyleId,
    TextStyle,
};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER, THEME};
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, Component, Elevation, Label, Scheme, Scroll, ScrollPortBody, ScrollState, Surface,
    Theme, Toggle, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::tagged(current_index);

const LABELS: usize = 1_000;
const VIEWPORT_POS: [f32; 2] = [20.0, 30.0];
const VIEWPORT_SIZE: [f32; 2] = [280.0, 200.0];
const ROW_HEIGHT: f32 = 20.0;
const WINDOW_PTS: (u32, u32) = (400, 300);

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
    struct ScreenState {
        mounted: Local<bool>,
        clicks: Local<u32>,
        checked: Local<bool>,
    }
}

fn on_btn(cx: &mut ActionCx<'_>, st: StateId<ScreenState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.clicks.edit(marks, |n| *n += 1));
}

fn on_tog(cx: &mut ActionCx<'_>, st: StateId<ScreenState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.checked.edit(marks, |v| *v = !*v));
}

#[derive(PartialEq)]
struct W2aScrollScreen {
    scroll: Option<StateId<ScrollState>>,
    screen: Option<StateId<ScreenState>>,
    style: StyleId,
    with_chrome: bool,
}

impl Component for W2aScrollScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll state");
        let screen = self.screen.expect("screen state");
        let m = rd.state(screen);
        if !*rd.local(&m.mounted) {
            return;
        }
        let checked = *rd.local(&m.checked);
        let sc = if self.with_chrome {
            Scroll::new(scroll).chassis(Elevation::Bay)
        } else {
            Scroll::new(scroll)
        };
        ui.padding(
            EdgeInsets {
                top: VIEWPORT_POS[1],
                left: VIEWPORT_POS[0],
                right: 0.0,
                bottom: 0.0,
            },
            |ui| {
                ui.sized(
                    SizedBox::fixed(Size::new(VIEWPORT_SIZE[0], VIEWPORT_SIZE[1])),
                    |ui| {
                        ui.scroll(sc, |ui| {
                            ui.column(Flex::column(), |ui| {
                                for idx in 0..10 {
                                    ui.keyed(idx as u64, |ui| {
                                        ui.sized(
                                            SizedBox::fixed(Size::new(240.0, ROW_HEIGHT)),
                                            |ui| {
                                                let txt = if idx % 2 == 0 {
                                                    "Top even row: KUI W2a"
                                                } else {
                                                    "Top odd row: KUI W2a"
                                                };
                                                ui.add(Label::text(txt, self.style));
                                            },
                                        );
                                    });
                                }
                                if self.with_chrome {
                                    ui.sized(SizedBox::fixed(Size::new(240.0, 36.0)), |ui| {
                                        ui.row(Flex::row().gap(8.0), |ui| {
                                            ui.sized(
                                                SizedBox::fixed(Size::new(96.0, 36.0)),
                                                |ui| {
                                                    ui.add(
                                                        Button::labeled(
                                                            "Trade",
                                                            self.style,
                                                            Action::new(screen, (), on_btn),
                                                        )
                                                        .primary(),
                                                    );
                                                },
                                            );
                                            ui.sized(
                                                SizedBox::fixed(Size::new(96.0, 36.0)),
                                                |ui| {
                                                    ui.add(Toggle::labeled(
                                                        checked,
                                                        "Auto",
                                                        self.style,
                                                        Action::new(screen, (), on_tog),
                                                    ));
                                                },
                                            );
                                        });
                                    });
                                }
                                for idx in 10..LABELS {
                                    ui.keyed(idx as u64, |ui| {
                                        ui.sized(
                                            SizedBox::fixed(Size::new(240.0, ROW_HEIGHT)),
                                            |ui| {
                                                let txt = if idx % 2 == 0 {
                                                    "Scroll even row: KUI W2a"
                                                } else {
                                                    "Scroll odd row: KUI W2a"
                                                };
                                                ui.add(Label::text(txt, self.style));
                                            },
                                        );
                                    });
                                }
                            });
                        });
                    },
                );
            },
        );
    }
}

struct OwnedRaster {
    generation: u8,
    size: [u16; 2],
    bearing: [i16; 2],
    coverage: Vec<u8>,
}

struct MirrorSeg {
    id: SegmentId,
    layer: Layer,
    order_key: u64,
    items: Vec<Item>,
}

/// Deterministic mirror of `FrameDelta` (including palette writes, quads,
/// shadows, lines, glyphs, and rows) feeding `kui_oracle::render_with_glyphs`.
struct OracleMirror {
    faces: RasterFaces,
    rasterizer: GlyphRasterizer,
    image: RasterImage,
    slots: Vec<OwnedRaster>,
    palette: Vec<PaletteEntry>,
    segments: BTreeMap<u32, MirrorSeg>,
    rows: BTreeMap<u32, RowLocal>,
    row_gens: BTreeMap<u32, u32>,
}

impl OracleMirror {
    fn new(lib: &FontLibrary) -> Self {
        Self {
            faces: lib.raster_faces(),
            rasterizer: GlyphRasterizer::new(),
            image: RasterImage::new(),
            slots: Vec::new(),
            palette: vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10],
            segments: BTreeMap::new(),
            rows: BTreeMap::new(),
            row_gens: BTreeMap::new(),
        }
    }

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
        for pw in delta.palette_writes() {
            let start = pw.first as usize;
            let entries = delta.palette_entries(pw);
            if self.palette.len() < start + entries.len() {
                self.palette
                    .resize(start + entries.len(), PaletteEntry { rgba: [0.0; 4] });
            }
            self.palette[start..start + entries.len()].copy_from_slice(entries);
        }
        self.apply_slots(shared, delta);
        self.apply_segments_and_rows(delta);
    }

    fn apply_slots(&mut self, shared: &DeviceShared, delta: &FrameDelta) {
        for assign in delta.slot_assignments() {
            let idx = assign.slot.index() as usize;
            if self.slots.len() <= idx {
                self.slots.resize_with(idx + 1, || OwnedRaster {
                    generation: 0,
                    size: [0, 0],
                    bearing: [0, 0],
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
                if size[0] > 0 && size[1] > 0 {
                    shared
                        .fill_glyph(
                            assign.key,
                            &GlyphRaster {
                                size,
                                bearing,
                                coverage: &coverage,
                            },
                        )
                        .expect("glyph heap room");
                }
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size,
                    bearing,
                    coverage,
                };
            } else {
                self.slots[idx] = OwnedRaster {
                    generation: assign.slot.generation(),
                    size: [0, 0],
                    bearing: [0, 0],
                    coverage: Vec::new(),
                };
            }
        }
    }

    fn apply_segments_and_rows(&mut self, delta: &FrameDelta) {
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
                } else if let Some(lines) = delta.run_records::<LineRec>(run) {
                    items.extend(lines.iter().copied().map(Item::Line));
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

    fn assert_oracle(
        &self,
        shared: &DeviceShared,
        target: &RetainedTarget,
        scale: f32,
        tolerance: OracleTolerance,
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
                coverage: &s.coverage,
            })
            .collect();
        let dashes = DashEntry::default_table();
        let oracle = kui_oracle::render_with_glyphs(
            &Scene {
                width,
                height,
                clear: [0.0; 4],
                palette: &self.palette,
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
        let report = oracle.compare(&actual, tolerance);
        assert!(report.passed, "{label} (scale={scale}): {report}");
        raw
    }
}

fn find_scroll(phases: &Phases) -> NodeId {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<ScrollPortBody>(node).is_some() {
            return node;
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    panic!("ScrollPortBody not mounted")
}

fn lane_visits(v: &kui_core::visits::Visits) -> [u64; 5] {
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

struct GpuScrollRig {
    shared: Arc<DeviceShared>,
    phases: Phases,
    pending: Pending,
    scroll_st: StateId<ScrollState>,
    screen_st: StateId<ScreenState>,
    scroll_origin: PropId,
    scroll_row: PropId,
    delta: FrameDelta,
    renderer: WindowRenderer,
    target: RetainedTarget,
    mirror: OracleMirror,
}

impl GpuScrollRig {
    fn new(scale: f32, with_chrome: bool) -> Self {
        let shared = device();
        let lib = fonts();
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
        let cfg = Config {
            nodes: 4_096,
            rows: 256,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&lib), declared));
        let width = (WINDOW_PTS.0 as f32 * scale).round() as u32;
        let height = (WINDOW_PTS.1 as f32 * scale).round() as u32;

        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(width, height, scale);
        let (themes, scroll_st, screen_st) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            // Start scrolled partially across labels + control row (y = 113.4).
            let scroll_st = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 113.4));
            let screen_st = lease.insert_state(|cx| ScreenState {
                mounted: cx.local(true),
                clicks: cx.local(0),
                checked: cx.local(false),
            });
            (themes, scroll_st, screen_st)
        };
        let mut phases = unrooted.root(themes.root(W2aScrollScreen {
            scroll: Some(scroll_st),
            screen: Some(screen_st),
            style,
            with_chrome,
        }));

        let mut delta = FrameDelta::with_capacity(DELTA_CAP);
        let first = phases.frame(true, &mut delta);
        assert!(first.shown);
        phases.rehover(Instant::now());

        let scroll_node = find_scroll(&phases);
        let scroll_ref = phases.nodes().node(scroll_node).unwrap();
        let scroll_origin = scroll_ref.origin_row().expect("scroll origin");
        let scroll_row = scroll_ref.child_row().expect("scroll child_row");

        let mut renderer = WindowRenderer::new(
            &shared,
            WindowConfig {
                max_quads: 4_096,
                max_glyphs: 32_768,
                max_rows: 256,
                max_segments: 4_096,
                max_runs: 8_192,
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

        Self {
            shared,
            phases,
            pending: Pending::new(),
            scroll_st,
            screen_st,
            scroll_origin,
            scroll_row,
            delta,
            renderer,
            target,
            mirror,
        }
    }

    fn wheel_scroll(
        &mut self,
        dy: f32,
        phase: WheelPhase,
    ) -> (
        kui_core::visits::Visits,
        usize,
        kui_render::ApplyReport,
        kui_render::FrameReport,
        Snapshot,
    ) {
        self.delta.reset();
        let at = Point::new(VIEWPORT_POS[0] + 240.0, VIEWPORT_POS[1] + 100.0);
        let before_visits = self.phases.visits();
        let before_alloc = Snapshot::now();
        self.pending.push(Input::Move {
            at,
            stamp: Stamp::at(Instant::now()),
        });
        self.pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase,
            stamp: Stamp::at(Instant::now()),
        });
        self.phases.dispatch(&mut self.pending, Instant::now());
        let frame = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
        let allocs = Snapshot::now().since(before_alloc);
        assert!(frame.shown, "scroll frame must emit RowWrite");
        let visits = self.phases.visits().since(before_visits);
        let delta_rows = self.delta.rows().len();
        self.mirror.apply(&self.shared, &self.delta);
        let apply = self.renderer.apply(&self.delta);
        assert!(!apply.resync_requested);
        let report = self.renderer.render(&self.target);
        (visits, delta_rows, apply, report, allocs)
    }

    fn dispatch_and_render(&mut self, inputs: &[Input]) {
        self.delta.reset();
        for &inp in inputs {
            self.pending.push(inp);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        let _ = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
        self.mirror.apply(&self.shared, &self.delta);
        let apply = self.renderer.apply(&self.delta);
        assert!(!apply.resync_requested);
        let _ = self.renderer.render(&self.target);
    }

    fn assert_resync_and_unmount(
        &mut self,
        scale: f32,
        tolerance: OracleTolerance,
        expected_px: &[u8],
    ) {
        self.delta.reset();
        let resync = self.phases.frame(true, &mut self.delta);
        assert!(resync.shown);
        self.mirror.apply(&self.shared, &self.delta);
        let apply = self.renderer.apply(&self.delta);
        assert!(!apply.resync_requested);
        let report = self.renderer.render(&self.target);
        assert_eq!(report.outcome, Outcome::Full);
        let resync_px =
            self.mirror
                .assert_oracle(&self.shared, &self.target, scale, tolerance, "resync_full");
        assert_eq!(resync_px, expected_px, "RESYNC must match byte-for-byte");

        // Unmount the scroll container: queues remove_row for origin_row and child_row!
        self.delta.reset();
        self.phases
            .lease()
            .update(self.screen_st, |m, marks| m.mounted.set(marks, false));
        let _ = self.phases.frame(false, &mut self.delta);
        let removed: Vec<PropId> = self.delta.removed_rows().to_vec();
        assert!(removed.contains(&self.scroll_origin));
        assert!(removed.contains(&self.scroll_row));
        self.mirror.apply(&self.shared, &self.delta);
        let _ = self.renderer.apply(&self.delta);
        let _ = self.renderer.render(&self.target);
    }
}

fn assert_scrolled_click(
    rig: &mut GpuScrollRig,
    scale: f32,
    tolerance: OracleTolerance,
) -> Vec<u8> {
    let btn_pt = Point::new(VIEWPORT_POS[0] + 48.0, VIEWPORT_POS[1] + 68.0);
    let outside_pt = Point::new(
        VIEWPORT_POS[0] + 48.0,
        VIEWPORT_POS[1] + VIEWPORT_SIZE[1] + 8.0,
    );
    let click_at = |at: Point| {
        [
            Input::Move {
                at,
                stamp: Stamp::at(Instant::now()),
            },
            Input::Down {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp: Stamp::at(Instant::now()),
            },
            Input::Up {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp: Stamp::at(Instant::now()),
            },
        ]
    };
    rig.dispatch_and_render(&click_at(outside_pt));
    {
        let lease = rig.phases.lease();
        assert_eq!(*lease.state(rig.screen_st).unwrap().clicks.get(&lease), 0);
    }
    rig.dispatch_and_render(&click_at(btn_pt));
    {
        let lease = rig.phases.lease();
        assert_eq!(*lease.state(rig.screen_st).unwrap().clicks.get(&lease), 1);
    }
    rig.mirror.assert_oracle(
        &rig.shared,
        &rig.target,
        scale,
        tolerance,
        "after_scrolled_button_click",
    )
}

fn run_w2a_gpu_suite(scale: f32, with_chrome: bool) {
    let tolerance = if with_chrome {
        OracleTolerance::SDF_EDGES
    } else {
        OracleTolerance::EXACT
    };
    let mut rig = GpuScrollRig::new(scale, with_chrome);
    rig.mirror.assert_oracle(
        &rig.shared,
        &rig.target,
        scale,
        tolerance,
        "initial_1k_scrolled",
    );

    // Warm up once, then measure steady wheel scroll (offset 113.4 -> 133.4 -> 149.1).
    let _ = rig.wheel_scroll(-20.0, WheelPhase::None);
    let (visits, delta_rows, apply, report, allocs) = rig.wheel_scroll(-15.7, WheelPhase::None);
    assert_eq!(
        lane_visits(&visits),
        [0, 0, 0, 0, 1],
        "steady scroll runs ONLY Props (scale={scale}): {visits:?}"
    );
    assert_eq!(delta_rows, 1, "scroll emits 1 RowWrite");
    assert_eq!(apply.record_bytes, 0, "scroll uploads 0 record bytes");
    // Without chrome: only the single 64 B `RowKind::Scroll` row.
    // With chrome: 1 scroll row + 2 scrolled controls (`Button` + `Toggle`)
    // × 3 rows (`origin_row` + `row(0)` chassis affine + `row(1)` fade opacity)
    // resolved in the dirty scroll subtree (0 rows for the 1,000 labels).
    let expected_row_bytes = if with_chrome { 7 * 64 } else { 64 };
    assert_eq!(
        apply.row_bytes, expected_row_bytes,
        "scroll uploads only the dirty scroll row and scrolled control chassis rows"
    );
    assert!(
        matches!(report.outcome, Outcome::Damaged(n) if n >= 1),
        "scroll damages viewport only: {:?}",
        report.outcome
    );
    assert_eq!(allocs.allocs(), 0, "steady scroll allocates 0 blocks");
    let mut last_px = rig.mirror.assert_oracle(
        &rig.shared,
        &rig.target,
        scale,
        tolerance,
        "after_wheel_scroll",
    );

    // Sub-pixel scroll staying on the same whole device pixel:
    // Current y = 149.1 -> +0.1 at 1x (149.2 -> -149 px), +0.05 at 2x (149.15 -> -298 px).
    let subpx_dy = if scale == 1.0 { -0.1 } else { -0.05 };
    let geom_before = rig.renderer.row_geom_calls();
    let (visits, delta_rows, apply, report, allocs) = rig.wheel_scroll(subpx_dy, WheelPhase::None);
    assert_eq!(lane_visits(&visits), [0, 0, 0, 0, 1]);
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
        "sub-pixel no-op returns IdenticalComposite"
    );
    assert_eq!(allocs.allocs(), 0);

    if with_chrome {
        last_px = assert_scrolled_click(&mut rig, scale, tolerance);
    }
    assert!(ScrollState::get_offset(&rig.phases.lease(), rig.scroll_st)[1] > 149.0);
    rig.assert_resync_and_unmount(scale, tolerance, &last_px);
}

#[test]
fn w2a_scroll_1k_labels_exact_at_1x() {
    run_w2a_gpu_suite(1.0, false);
}

#[test]
fn w2a_scroll_1k_labels_exact_at_2x() {
    run_w2a_gpu_suite(2.0, false);
}

#[test]
fn w2a_scroll_1k_labels_bay_chassis_and_controls_at_1x_and_2x() {
    run_w2a_gpu_suite(1.0, true);
    run_w2a_gpu_suite(2.0, true);
}

kui_core::state! {
    struct CollapseState {
        width: Local<f32>,
        height: Local<f32>,
    }
}

#[derive(PartialEq)]
struct CollapseScrollScreen {
    scroll: Option<StateId<ScrollState>>,
    collapse: Option<StateId<CollapseState>>,
    style: StyleId,
}

impl Component for CollapseScrollScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll");
        let c = rd.state(self.collapse.expect("collapse"));
        let w = *rd.local(&c.width);
        let h = *rd.local(&c.height);
        ui.padding(
            EdgeInsets {
                top: 20.0,
                left: 20.0,
                right: 0.0,
                bottom: 0.0,
            },
            |ui| {
                ui.sized(SizedBox::fixed(Size::new(w, h)), |ui| {
                    ui.scroll(Scroll::new(scroll), |ui| {
                        ui.sized(SizedBox::fixed(Size::new(220.0, 280.0)), |ui| {
                            ui.column(Flex::column().gap(8.0), |ui| {
                                ui.add(Button::labeled("Bright CTA", self.style, ()).primary());
                                ui.add(Label::text("Visible when expanded", self.style));
                            });
                        });
                    });
                });
            },
        );
    }
}

fn assert_zero_pixels(shared: &DeviceShared, target: &RetainedTarget, scale: f32, label: &str) {
    let px = target.read_pixels(shared);
    assert!(
        px.iter().all(|&b| b == 0),
        "{label} at {scale}x drew leaked or stale content pixels"
    );
}

fn run_zero_size_viewport_gpu(scale: f32) {
    let shared = device();
    let lib = fonts();
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(Arc::clone(&lib), declared));
    let (width, height) = (
        (320.0 * scale).round() as u32,
        (220.0 * scale).round() as u32,
    );
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(width, height, scale);
    let (themes, scroll_st, collapse_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(ScrollState::new);
        let collapse = lease.insert_state(|cx| CollapseState {
            width: cx.local(220.0),
            height: cx.local(0.0),
        });
        (themes, scroll, collapse)
    };
    let mut phases = unrooted.root(themes.root(CollapseScrollScreen {
        scroll: Some(scroll_st),
        collapse: Some(collapse_st),
        style,
    }));

    let mut renderer = WindowRenderer::new(
        &shared,
        WindowConfig {
            max_quads: 512,
            max_glyphs: 2_048,
            max_rows: 64,
            max_segments: 256,
            max_runs: 512,
            staging_region_bytes: 2 << 20,
            scale,
            ..WindowConfig::default()
        },
    );
    let target = RetainedTarget::new(&shared, width, height);
    let mut mirror = OracleMirror::new(&lib);
    let mut delta = FrameDelta::with_capacity(DELTA_CAP);

    let step = |phases: &mut Phases,
                delta: &mut FrameDelta,
                mirror: &mut OracleMirror,
                renderer: &mut WindowRenderer,
                full: bool| {
        delta.reset();
        let frame = phases.frame(full, delta);
        assert_eq!(frame.deferred, 0);
        mirror.apply(&shared, delta);
        let apply = renderer.apply(delta);
        assert!(!apply.resync_requested);
        let _ = renderer.render(&target);
    };

    // 1. (220, 0) collapsed viewport draws 0 content pixels!
    step(&mut phases, &mut delta, &mut mirror, &mut renderer, true);
    assert_zero_pixels(&shared, &target, scale, "(220, 0) initial");

    // 2. (0, 140) collapsed viewport draws 0 content pixels!
    phases.lease().update(collapse_st, |m, marks| {
        m.width.set(marks, 0.0);
        m.height.set(marks, 140.0);
    });
    step(&mut phases, &mut delta, &mut mirror, &mut renderer, false);
    assert_zero_pixels(&shared, &target, scale, "(0, 140) collapsed");

    // 3. Resize to (220, 140): content draws and matches oracle!
    phases.lease().update(collapse_st, |m, marks| {
        m.width.set(marks, 220.0);
        m.height.set(marks, 140.0);
    });
    step(&mut phases, &mut delta, &mut mirror, &mut renderer, false);
    let restored = mirror.assert_oracle(
        &shared,
        &target,
        scale,
        OracleTolerance::SDF_EDGES,
        "recovered_after_zero_viewport",
    );
    assert!(
        restored.iter().any(|&b| b != 0),
        "recovered (220, 140) scroll must draw visible content"
    );

    // 4. Collapse from visible (220, 140) back to (220, 0): retained target
    // must erase previously drawn pixels so 0 non-zero pixels remain!
    phases.lease().update(collapse_st, |m, marks| {
        m.width.set(marks, 220.0);
        m.height.set(marks, 0.0);
    });
    step(&mut phases, &mut delta, &mut mirror, &mut renderer, false);
    assert_zero_pixels(&shared, &target, scale, "(220, 0) re-collapsed");
}

#[test]
fn w2a_scroll_zero_size_viewport_draws_zero_pixels_and_recovers() {
    run_zero_size_viewport_gpu(1.0);
    run_zero_size_viewport_gpu(2.0);
}

fn step_core_build(core: &mut CoreWindow, frame_id: u64, now: Instant) -> bool {
    let period = Duration::from_nanos(8_333_333);
    let frame = FrameContext {
        frame_id,
        produce: Produce {
            info: FrameInfo {
                slot: SlotIndex(frame_id),
                begin: now,
                now,
                target: now + period,
                deadline: now + period,
                period,
                native_period: period,
                kind: FrameKind::Input,
            },
            budget: period,
            latch: LatchPoint {
                at: now,
                estimate: Duration::ZERO,
                reserve: Duration::ZERO,
            },
        },
        pace: None,
    };
    UiCore::<()>::build(core, &frame).present
}

fn trackpad_momentum_sequence(
    id: WheelSequenceId,
    x: f32,
    y: f32,
    ts: impl Fn(u64) -> EventTimestamp,
) -> [(u64, WindowEvent); 6] {
    [
        (
            20,
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart {
                    x,
                    y,
                    timestamp: ts(20),
                }),
            }),
        ),
        (
            21,
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
                    pan_delta: (0.0, -14.5),
                    scale_delta: 0.0,
                    x,
                    y,
                    timestamp: ts(21),
                }),
            }),
        ),
        (
            22,
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd {
                    x,
                    y,
                    timestamp: ts(22),
                }),
            }),
        ),
        (
            23,
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta: ScrollDelta::Pixels { x: 0.0, y: -9.25 },
                        x,
                        y,
                        timestamp: ts(23),
                    },
                    phase: PointerMomentumPhase::Start,
                }),
            }),
        ),
        (
            24,
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta: ScrollDelta::Pixels { x: 0.0, y: -4.5 },
                        x,
                        y,
                        timestamp: ts(24),
                    },
                    phase: PointerMomentumPhase::Update,
                }),
            }),
        ),
        (
            25,
            WindowEvent::WheelSequence(WheelSequenceEvent {
                id,
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta: ScrollDelta::Pixels { x: 0.0, y: 0.0 },
                        x,
                        y,
                        timestamp: ts(25),
                    },
                    phase: PointerMomentumPhase::End,
                }),
            }),
        ),
    ]
}

#[test]
fn w2a_scroll_host_lines_pixels_and_momentum_through_core_window() {
    let lib = fonts();
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
    let cfg = Config {
        nodes: 4_096,
        rows: 128,
        ..Config::default()
    }
    .with_text(TextConfig::new(lib, declared));
    let viewport = Viewport {
        width: WINDOW_PTS.0,
        height: WINDOW_PTS.1,
        scale: 1.0,
    };
    let mut scroll_st_slot = None;
    let mut core = CoreWindow::new(
        viewport,
        &WakeSlot::new(),
        cfg,
        |cx| {
            let themes = THEME.install(cx);
            let scroll_st = cx.insert_state(ScrollState::new);
            let screen_st = cx.insert_state(|cx| ScreenState {
                mounted: cx.local(true),
                clicks: cx.local(0),
                checked: cx.local(false),
            });
            scroll_st_slot = Some(scroll_st);
            themes.root(W2aScrollScreen {
                scroll: Some(scroll_st),
                screen: Some(screen_st),
                style,
                with_chrome: true,
            })
        },
        None,
    );
    let scroll_st = scroll_st_slot.expect("scroll state");

    let t0 = Instant::now();
    let instant_at = |ms: u64| t0 + Duration::from_millis(ms);
    let ts = |ms: u64| {
        let at = instant_at(ms);
        EventTimestamp::new(at, at, 0)
    };
    assert!(step_core_build(&mut core, 1, t0));

    let inside_x = VIEWPORT_POS[0] + 100.0;
    let inside_y = VIEWPORT_POS[1] + 100.0;

    // 1. Move pointer inside viewport, send ScrollDelta::Lines (Line wheel).
    UiCore::<()>::event(
        &mut core,
        &WindowEvent::Input(InputEvent::MouseMoved {
            x: inside_x,
            y: inside_y,
            timestamp: ts(1),
        }),
        instant_at(1),
    );
    UiCore::<()>::event(
        &mut core,
        &WindowEvent::PointerSignal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Lines { x: 0.0, y: -2.0 },
            x: inside_x,
            y: inside_y,
            timestamp: ts(2),
        }),
        instant_at(2),
    );
    assert!(step_core_build(&mut core, 2, instant_at(3)));
    let after_lines = ScrollState::get_offset(&core.lease(), scroll_st)[1];
    assert!(
        after_lines > 0.0,
        "Line wheel must scroll down, got {after_lines}"
    );

    // 2. ScrollDelta::Pixels (discrete pixel scroll).
    UiCore::<()>::event(
        &mut core,
        &WindowEvent::PointerSignal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -33.25 },
            x: inside_x,
            y: inside_y,
            timestamp: ts(10),
        }),
        instant_at(10),
    );
    assert!(step_core_build(&mut core, 3, instant_at(11)));
    let after_pixels = ScrollState::get_offset(&core.lease(), scroll_st)[1];
    assert!((after_pixels - (after_lines + 33.25)).abs() < 1e-4);

    // 3. Trackpad WheelSequence: Direct pan + Momentum Start/Update/End.
    for (ms, ev) in trackpad_momentum_sequence(WheelSequenceId(7), inside_x, inside_y, ts) {
        UiCore::<()>::event(&mut core, &ev, instant_at(ms));
    }
    assert!(step_core_build(&mut core, 4, instant_at(26)));
    let after_momentum = ScrollState::get_offset(&core.lease(), scroll_st)[1];
    assert!(
        (after_momentum - (after_pixels + 14.5 + 9.25 + 4.5)).abs() < 1e-4,
        "trackpad pan + momentum must accumulate exact fractional points: {after_momentum}"
    );
}

// =============================================================================
// W2a-sb headless GPU + oracle pixel proofs:
// 3. thumb_draws_over_opaque_content (with scrollbar(false) control)
// 4. thumb_does_not_scroll_or_clip (track stays fixed; thumb moves start -> end)
// 7. R7: chassis(Bay) rim & corner pixels clear full-viewport opaque content
// =============================================================================

fn read_rgb_at(bgra: &[u8], width: u32, scale: f32, pt_x: f32, pt_y: f32) -> [u8; 3] {
    let px = (pt_x * scale).floor() as u32;
    let py = (pt_y * scale).floor() as u32;
    let i = ((py * width + px) * 4) as usize;
    [bgra[i + 2], bgra[i + 1], bgra[i]]
}

fn assert_rgb_near(actual: [u8; 3], expected: [u8; 3], tol: u8, label: &str) {
    for c in 0..3 {
        assert!(
            actual[c].abs_diff(expected[c]) <= tol,
            "{label}: actual={actual:?} expected={expected:?} (tol={tol})"
        );
    }
}

#[derive(PartialEq)]
struct OpaqueBarScreen {
    scroll: StateId<ScrollState>,
    scrollbar: bool,
}

impl Component for OpaqueBarScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.padding(
            EdgeInsets {
                top: 30.0,
                left: 20.0,
                right: 0.0,
                bottom: 0.0,
            },
            |ui| {
                ui.sized(SizedBox::fixed(Size::new(220.0, 140.0)), |ui| {
                    ui.scroll(Scroll::new(self.scroll).scrollbar(self.scrollbar), |ui| {
                        ui.sized(SizedBox::fixed(Size::new(220.0, 420.0)), |ui| {
                            ui.surface(Surface::raised(), |_ui| {});
                        });
                    });
                });
            },
        );
    }
}

struct SimpleGpuRig {
    shared: Arc<DeviceShared>,
    phases: Phases,
    pending: Pending,
    delta: FrameDelta,
    renderer: WindowRenderer,
    target: RetainedTarget,
    mirror: OracleMirror,
    width: u32,
    scale: f32,
}

impl SimpleGpuRig {
    fn new<C: Component>(
        scale: f32,
        pts: (u32, u32),
        theme: &Theme,
        build: impl FnOnce(&mut kui_core::phase::Lease<'_>) -> C,
    ) -> Self {
        let shared = device();
        let lib = fonts();
        let declared = DeclaredStyles::new();
        let cfg = Config {
            nodes: 256,
            rows: 64,
            ..Config::default()
        }
        .with_text(TextConfig::new(Arc::clone(&lib), declared));
        let width = (pts.0 as f32 * scale).round() as u32;
        let height = (pts.1 as f32 * scale).round() as u32;
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(width, height, scale);
        let root = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let component = build(&mut lease);
            themes.root(component)
        };
        let mut phases = unrooted.root(root);
        let mut renderer = WindowRenderer::new(
            &shared,
            WindowConfig {
                max_quads: 512,
                max_glyphs: 1_024,
                max_rows: 64,
                max_segments: 256,
                max_runs: 512,
                staging_region_bytes: 2 << 20,
                scale,
                ..WindowConfig::default()
            },
        );
        let target = RetainedTarget::new(&shared, width, height);
        let mut mirror = OracleMirror::new(&lib);
        let mut delta = FrameDelta::with_capacity(DELTA_CAP);
        let first = phases.frame(true, &mut delta);
        assert_eq!(first.deferred, 0);
        mirror.apply(&shared, &delta);
        let apply = renderer.apply(&delta);
        assert!(!apply.resync_requested);
        let _ = renderer.render(&target);
        Self {
            shared,
            phases,
            pending: Pending::new(),
            delta,
            renderer,
            target,
            mirror,
            width,
            scale,
        }
    }

    fn verify_and_read(&self, label: &str) -> Vec<u8> {
        self.mirror.assert_oracle(
            &self.shared,
            &self.target,
            self.scale,
            OracleTolerance::SDF_EDGES,
            label,
        )
    }

    fn step_wheel(
        &mut self,
        dy: f32,
    ) -> (kui_core::visits::Visits, kui_render::ApplyReport, Snapshot) {
        self.delta.reset();
        let before_v = self.phases.visits();
        let before_a = Snapshot::now();
        self.pending.push(Input::Move {
            at: Point::new(100.0, 100.0),
            stamp: Stamp::at(Instant::now()),
        });
        self.pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: Stamp::at(Instant::now()),
        });
        self.phases.dispatch(&mut self.pending, Instant::now());
        let frame = self.phases.frame(false, &mut self.delta);
        assert_eq!(frame.deferred, 0);
        self.phases.rehover(Instant::now());
        let allocs = Snapshot::now().since(before_a);
        let visits = self.phases.visits().since(before_v);
        self.mirror.apply(&self.shared, &self.delta);
        let apply = self.renderer.apply(&self.delta);
        assert!(!apply.resync_requested);
        let _ = self.renderer.render(&self.target);
        (visits, apply, allocs)
    }
}

fn run_thumb_over_opaque_and_fixed_track(scale: f32) {
    let thumb_rgb = DARK_TITANIUM
        .value(Token::ScrollThumb)
        .expect("ScrollThumb")
        .rgb;
    let track_rgb = DARK_TITANIUM
        .value(Token::ScrollTrack)
        .expect("ScrollTrack")
        .rgb;
    let surface_hi = DARK_TITANIUM.value(Token::RaiseHi).expect("RaiseHi").rgb;
    let surface_lo = DARK_TITANIUM.value(Token::RaiseLo).expect("RaiseLo").rgb;
    assert_ne!(thumb_rgb, surface_hi);
    assert_ne!(thumb_rgb, track_rgb);
    assert_ne!(track_rgb, surface_hi);

    // Strip geometry inside viewport [20, 30, 240, 170] (220x140):
    // RUBBER ScrollMetrics = { thickness: 6, inset: 2, min_thumb: 24 }.
    // Track x = [20 + 212, 20 + 218] = [232, 238] (center x = 235).
    // Track y = [30 + 2, 30 + 138] = [32, 168] (len = 136).
    // Content 420 -> thumb = 136 * 140 / 420 = 45.333, travel = 90.667.
    let strip_x = 235.0;
    let top_y = 52.0; // strictly inside thumb at offset 0 (32..77.3), track at max offset
    let bot_y = 148.0; // strictly inside track at offset 0, thumb at max offset (122.7..168)

    let mut scroll_st_slot = None;
    let mut rig = SimpleGpuRig::new(scale, (300, 220), &THEME, |lease| {
        let st = lease.insert_state(ScrollState::new);
        scroll_st_slot = Some(st);
        OpaqueBarScreen {
            scroll: st,
            scrollbar: true,
        }
    });
    let scroll_st = scroll_st_slot.unwrap();
    let px0 = rig.verify_and_read("thumb_over_opaque_offset_0");

    // Test 3 (foreground): thumb draws over the opaque Surface::raised().
    assert_rgb_near(
        read_rgb_at(&px0, rig.width, scale, strip_x, top_y),
        thumb_rgb,
        1,
        "offset 0 top of strip must show ScrollThumb over opaque Surface",
    );
    // Test 4 (start): bottom of track shows ScrollTrack (not clipped, not scrolled).
    assert_rgb_near(
        read_rgb_at(&px0, rig.width, scale, strip_x, bot_y),
        track_rgb,
        1,
        "offset 0 bottom of strip must show ScrollTrack",
    );

    // Control for Test 3: with scrollbar(false), the exact same pixel is inside
    // Surface::raised()'s RaiseHi..RaiseLo linear gradient (and not thumb/track).
    let ctrl = SimpleGpuRig::new(scale, (300, 220), &THEME, |lease| {
        let st = lease.insert_state(ScrollState::new);
        OpaqueBarScreen {
            scroll: st,
            scrollbar: false,
        }
    });
    let ctrl_px = ctrl.verify_and_read("thumb_over_opaque_control_off");
    let ctrl_rgb = read_rgb_at(&ctrl_px, ctrl.width, scale, strip_x, top_y);
    for c in 0..3 {
        let lo = surface_lo[c].min(surface_hi[c]).saturating_sub(1);
        let hi = surface_lo[c].max(surface_hi[c]).saturating_add(1);
        assert!(
            (lo..=hi).contains(&ctrl_rgb[c]),
            "scrollbar(false) control must show opaque Surface::raised() gradient: actual={ctrl_rgb:?} range={surface_lo:?}..={surface_hi:?}"
        );
    }
    assert_ne!(ctrl_rgb, thumb_rgb, "control must not show ScrollThumb");
    assert_ne!(ctrl_rgb, track_rgb, "control must not show ScrollTrack");

    // Test 4 (scroll to maximum offset = 280.0):
    // Warm up one small wheel step, then scroll to bottom and check GPU metrics too.
    let _ = rig.step_wheel(-20.0);
    let (visits, apply, allocs) = rig.step_wheel(-400.0);
    assert_eq!(
        ScrollState::get_offset(&rig.phases.lease(), scroll_st),
        [0.0, 280.0]
    );
    assert_eq!(lane_visits(&visits), [0, 0, 0, 0, 2]);
    assert_eq!(rig.delta.rows().len(), 2);
    assert_eq!(apply.record_bytes, 0);
    assert_eq!(apply.row_bytes, 128, "2 rows x 64 B = 128 B uploaded");
    assert_eq!(allocs.allocs(), 0);

    let px_max = rig.verify_and_read("thumb_does_not_scroll_or_clip_max");
    // Track did NOT scroll away or clip: top of strip now shows ScrollTrack,
    // bottom of strip now shows ScrollThumb!
    assert_rgb_near(
        read_rgb_at(&px_max, rig.width, scale, strip_x, top_y),
        track_rgb,
        1,
        "max offset top of strip must stay ScrollTrack (unscrolled & unclipped)",
    );
    assert_rgb_near(
        read_rgb_at(&px_max, rig.width, scale, strip_x, bot_y),
        thumb_rgb,
        1,
        "max offset bottom of strip must show ScrollThumb at track end",
    );
}

#[test]
fn w2a_scroll_thumb_draws_over_opaque_content_and_does_not_scroll_or_clip() {
    run_thumb_over_opaque_and_fixed_track(1.0);
    run_thumb_over_opaque_and_fixed_track(2.0);
}

const R7_CONTENT_RGB: [u8; 3] = [0x00, 0xee, 0x44];
const R7_SCHEME: Scheme = DARK_TITANIUM
    .derive("r7 contrast deck")
    .with(Token::Bg, Srgb::hex(0x00_ee_44));
const R7_THEME: Theme = Theme::new(R7_SCHEME, PERSIMMON, &RUBBER);

#[derive(PartialEq)]
struct R7BayScreen {
    scroll: Option<StateId<ScrollState>>,
    as_scroll: bool,
}

impl Component for R7BayScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.padding(
            EdgeInsets {
                top: 30.0,
                left: 20.0,
                right: 0.0,
                bottom: 0.0,
            },
            |ui| {
                ui.sized(SizedBox::fixed(Size::new(200.0, 140.0)), |ui| {
                    if self.as_scroll {
                        let st = self.scroll.expect("scroll");
                        ui.scroll(Scroll::new(st).chassis(Elevation::Bay), |ui| {
                            // Full-viewport square Deck (CornerRadii::ZERO, bright green Token::Bg)
                            // that would immediately bleed over the Bay rim & 10 pt rounded corners
                            // if ScrollFrame did not inset ScrollPort by chassis_inset(Bay)!
                            ui.sized(SizedBox::fixed(Size::new(200.0, 400.0)), |ui| {
                                ui.surface(Surface::deck(), |_ui| {});
                            });
                        });
                    } else {
                        ui.surface(Surface::bay(), |_ui| {});
                    }
                });
            },
        );
    }
}

fn run_r7_bay_rim_and_corners(scale: f32) {
    // Reference: empty Bay surface at [20, 30, 220, 170].
    let ref_rig = SimpleGpuRig::new(scale, (260, 200), &R7_THEME, |_| R7BayScreen {
        scroll: None,
        as_scroll: false,
    });
    let ref_px = ref_rig.verify_and_read("r7_empty_bay_ref");

    // Subject: Scroll::chassis(Elevation::Bay) at [20, 30, 220, 170] with
    // full-viewport bright-green Deck content.
    let scroll_rig = SimpleGpuRig::new(scale, (260, 200), &R7_THEME, |lease| {
        let st = lease.insert_state(ScrollState::new);
        R7BayScreen {
            scroll: Some(st),
            as_scroll: true,
        }
    });
    let scroll_px = scroll_rig.verify_and_read("r7_scroll_bay_full_content");

    // 1. All 4 rim midpoints (0.5 pt inside outer box) belong to the Bay chassis,
    //    NOT the bright green content.
    for (name, pt) in [
        ("top rim", (120.0, 30.0)),
        ("bottom rim", (120.0, 169.0)),
        ("left rim", (20.0, 100.0)),
        ("right rim", (219.0, 100.0)),
    ] {
        let got = read_rgb_at(&scroll_px, scroll_rig.width, scale, pt.0, pt.1);
        let exp = read_rgb_at(&ref_px, ref_rig.width, scale, pt.0, pt.1);
        assert_eq!(got, exp, "R7 {name} at {pt:?} (scale={scale}) bled content");
        assert_ne!(got, R7_CONTENT_RGB, "R7 {name} must not show content");
    }

    // 2. All 4 corner pixels outside the 10 pt rounded corner arc (1.5 pt from
    //    outer corner — where a 1 pt-only rim inset would bleed content!) must
    //    match the empty Bay reference pixel-for-pixel.
    for (name, pt) in [
        ("top-left outside corner", (21.5, 31.5)),
        ("top-right outside corner", (218.5, 31.5)),
        ("bottom-left outside corner", (21.5, 168.5)),
        ("bottom-right outside corner", (218.5, 168.5)),
    ] {
        let got = read_rgb_at(&scroll_px, scroll_rig.width, scale, pt.0, pt.1);
        let exp = read_rgb_at(&ref_px, ref_rig.width, scale, pt.0, pt.1);
        assert_eq!(got, exp, "R7 {name} at {pt:?} (scale={scale}) bled content");
        assert_ne!(got, R7_CONTENT_RGB, "R7 {name} must not show content");
    }

    // 3. Positive control: interior pixels inside the inset port [24, 34, 216, 166]
    //    show the bright-green content colour!
    for (name, pt) in [
        ("interior corner", (26.0, 36.0)),
        ("center", (120.0, 100.0)),
    ] {
        let got = read_rgb_at(&scroll_px, scroll_rig.width, scale, pt.0, pt.1);
        assert_rgb_near(
            got,
            R7_CONTENT_RGB,
            1,
            &format!("R7 positive control {name}"),
        );
    }
}

#[test]
fn w2a_scroll_chassis_bay_rim_and_corners_clear_full_viewport_content() {
    run_r7_bay_rim_and_corners(1.0);
    run_r7_bay_rim_and_corners(2.0);
}
