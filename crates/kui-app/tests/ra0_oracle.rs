//! M1 Exit #2d direct `kui_oracle` GPU pixel proof for the `RA0` first-app
//! screen at `1x` and `2x`:
//! - Verifies `RA0`'s 1,000 keyed `ListRow` labels cut pixel-exactly at the
//!   `Scroll` viewport's top and bottom edges against `kui_oracle` under
//!   `OracleTolerance::EXACT` (`0/0/0`) at both `1x` and `2x`.
//! - Verifies the complete `RA0`-style screen (`Surface::deck`,
//!   `Surface::raised`, `Divider`, `Button`, `TextField`, `GridLayout`, and
//!   `Scroll::new(st).chassis(Elevation::Bay)` with `1,000` `ListRow`s)
//!   against `kui_oracle` under `OracleTolerance::SDF_EDGES` (`0` interior
//!   diff) at `1x` and `2x`, with `0` exterior pixel bleed outside the scroll
//!   viewport.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use image::RgbaImage;
use kui_core::input::{Input, Modifiers, Pending, Stamp};
use kui_core::layout::{Align2, Cross, EdgeInsets, Flex, MainSize, Size, SizedBox, Track};
use kui_core::node::NodeFlags;
use kui_core::phase::{Config, Phases, Rd, StateId, TextConfig, lane};
use kui_oracle::{GlyphSlot, Glyphs, Item, OracleFrame, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, DeltaFlags, FrameDelta, GlyphRec, LineRec, PaletteEntry, QuadRec,
    RowLocal, RowResolved,
};
use kui_render::{
    DeviceOptions, DeviceShared, GlyphRaster, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_text::testing::plex_sans;
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage, StyleId,
    TextStyle,
};
use kui_types::Color;
use kui_widgets::{
    Button, Component, Divider, Elevation, Feel, FieldState, GridLayout, Label, Palette, Root,
    Scheme, Scroll, ScrollState, Surface, Text, TextField, Theme, Token, Ui,
};

const DECK: Color = Color::rgb(0x14, 0x16, 0x1a);
const LIST_COUNT: usize = 1_000;
const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 2 << 20,
    segments: 4_096,
    runs: 8_192,
    edits: 8_192,
    ids: 8_192,
};

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(plex_sans())))
}

fn shared_device() -> Arc<DeviceShared> {
    static DEV: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(DEV.get_or_init(|| {
        DeviceShared::new(&DeviceOptions::default()).expect("Metal adapter for ra0_oracle")
    }))
}

fn row_label(index: usize) -> Text {
    static LABELS: OnceLock<Box<[Text]>> = OnceLock::new();
    let table = LABELS.get_or_init(|| {
        (0..LIST_COUNT)
            .map(|i| Text::shared(format!("Row {i:04} - Telemetry feed")))
            .collect::<Vec<_>>()
            .into_boxed_slice()
    });
    table[index].share()
}

fn deck_clear_linear() -> [f32; 4] {
    PaletteEntry::from_color(DECK).rgba
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ListRow {
    index: u32,
    style: StyleId,
}

impl Component for ListRow {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(Label::text(row_label(self.index as usize), self.style));
    }
}

kui_core::state! {
    struct FormModel {
        symbol: FieldState,
        note: FieldState,
    }
}

#[derive(PartialEq)]
struct SharpListScreen {
    scroll: Option<StateId<ScrollState>>,
    style: StyleId,
}

impl Component for SharpListScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let Some(scroll) = self.scroll else {
            return;
        };
        ui.padding(EdgeInsets::all(24.0), |ui| {
            ui.sized(SizedBox::fixed(Size::new(360.0, 260.0)), |ui| {
                ui.scroll(Scroll::new(scroll), |ui| {
                    ui.padding(EdgeInsets::symmetric(8.0, 6.0), |ui| {
                        ui.column(
                            Flex::column()
                                .gap(4.0)
                                .main_size(MainSize::Min)
                                .cross(Cross::Stretch),
                            |ui| {
                                for i in 0..LIST_COUNT {
                                    #[expect(clippy::cast_possible_truncation)]
                                    let index = i as u32;
                                    ui.key(i as u64).add(ListRow {
                                        index,
                                        style: self.style,
                                    });
                                }
                            },
                        );
                    });
                });
            });
        });
    }
}

#[derive(PartialEq)]
struct FullRa0Scene {
    form: Option<StateId<FormModel>>,
    scroll: Option<StateId<ScrollState>>,
    heading: StyleId,
    body: StyleId,
    caption: StyleId,
}

impl FullRa0Scene {
    fn view_left_column(&self, form: StateId<FormModel>, ui: &mut Ui<'_>) {
        const COLS: [Track; 2] = [Track::Fixed(56.0), Track::Fraction(1)];
        ui.sized(SizedBox::width(320.0), |ui| {
            ui.column(Flex::column().gap(12.0).cross(Cross::Stretch), |ui| {
                ui.surface(Surface::raised().padding(EdgeInsets::all(12.0)), |ui| {
                    ui.row(
                        Flex::row()
                            .gap(10.0)
                            .main_size(MainSize::Min)
                            .cross(Cross::Center),
                        |ui| {
                            ui.add(Button::labeled("Increment", self.body, ()));
                            ui.add(Label::text("Count: 7", self.body));
                        },
                    );
                });
                ui.surface(Surface::raised().padding(EdgeInsets::all(12.0)), |ui| {
                    ui.column(
                        Flex::column()
                            .gap(8.0)
                            .main_size(MainSize::Min)
                            .cross(Cross::Stretch),
                        |ui| {
                            ui.grid(GridLayout::new(&COLS).gap(8.0), |ui| {
                                ui.add(Label::text("Symbol", self.caption).ink(Token::Muted));
                                ui.add(
                                    TextField::of(
                                        form,
                                        |m| &m.symbol,
                                        |m| &mut m.symbol,
                                        self.body,
                                    )
                                    .placeholder("AAPL")
                                    .width(190.0),
                                );
                                ui.add(Label::text("Note", self.caption).ink(Token::Muted));
                                ui.add(
                                    TextField::of(form, |m| &m.note, |m| &mut m.note, self.body)
                                        .placeholder("Limit order")
                                        .width(190.0),
                                );
                            });
                            ui.row(Flex::row().gap(10.0).cross(Cross::Center), |ui| {
                                ui.add(Button::labeled("Submit", self.body, ()).primary());
                                ui.add(
                                    Label::text("#1: NVDA / LMT", self.caption)
                                        .ink(Token::Muted)
                                        .align(Align2::LEFT_CENTER),
                                );
                            });
                        },
                    );
                });
            });
        });
    }
}

impl Component for FullRa0Scene {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let (Some(form), Some(scroll)) = (self.form, self.scroll) else {
            return;
        };
        ui.surface(Surface::deck().padding(EdgeInsets::all(16.0)), |ui| {
            ui.column(Flex::column().gap(12.0).cross(Cross::Stretch), |ui| {
                ui.add(Label::text("KUI Reference - M1", self.heading));
                ui.add(Divider::horizontal());
                ui.flex(1)
                    .row(Flex::row().gap(16.0).cross(Cross::Stretch), |ui| {
                        self.view_left_column(form, ui);
                        ui.flex(1).surface(
                            Surface::raised().padding(EdgeInsets::all(12.0)),
                            |ui| {
                                ui.column(Flex::column().gap(8.0).cross(Cross::Stretch), |ui| {
                                    ui.add(
                                        Label::text("Labels (1,000)", self.caption)
                                            .ink(Token::Muted),
                                    );
                                    ui.flex(1).scroll(
                                        Scroll::new(scroll).chassis(Elevation::Bay),
                                        |ui| {
                                            ui.padding(EdgeInsets::symmetric(10.0, 8.0), |ui| {
                                                ui.column(
                                                    Flex::column()
                                                        .gap(4.0)
                                                        .main_size(MainSize::Min)
                                                        .cross(Cross::Stretch),
                                                    |ui| {
                                                        for i in 0..LIST_COUNT {
                                                            #[expect(
                                                                clippy::cast_possible_truncation
                                                            )]
                                                            let index = i as u32;
                                                            ui.key(i as u64).add(ListRow {
                                                                index,
                                                                style: self.body,
                                                            });
                                                        }
                                                    },
                                                );
                                            });
                                        },
                                    );
                                });
                            },
                        );
                    });
            });
        });
    }
}

struct OwnedRaster {
    generation: u8,
    size: [u16; 2],
    bearing: [i16; 2],
    coverage: Vec<u8>,
}

struct MirrorSeg {
    id: kui_records::SegmentId,
    layer: kui_records::Layer,
    order_key: u64,
    items: Vec<Item>,
}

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
        if delta.flags.contains(DeltaFlags::FULL) {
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
            if row.row_kind() == Some(kui_records::RowKind::Scroll) && is_scale {
                let [x, y] = map(origin);
                affine[2] = [offset[0] + x.round(), offset[1] + y.round()];
            }
            let mut clip_box = parent.clip_box;
            let [x0, y0, x1, y1] = row.params;
            if matches!(
                row.row_kind(),
                Some(kui_records::RowKind::Scroll | kui_records::RowKind::Clip)
            ) && x0 < x1
                && y0 < y1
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
            let resolved = RowResolved::new(
                affine,
                parent.opacity * row.opacity,
                RowLocal::NO_CLIP,
                clip_box,
            );
            out[idx] = Some(resolved);
            resolved
        }
        for idx in 0..len {
            let _ = resolve_one(idx, &self.rows, &mut out);
        }
        out.into_iter()
            .map(|r| r.unwrap_or(RowResolved::IDENTITY))
            .collect()
    }

    fn render_oracle(&self, width: u32, height: u32, scale: f32) -> OracleFrame {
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
        kui_oracle::render_with_glyphs(
            &Scene {
                width,
                height,
                clear: deck_clear_linear(),
                rows: &rows,
                palette: &self.palette,
                dashes: &dashes,
            },
            &Glyphs {
                scale,
                slots: &slots,
            },
            &items,
        )
    }
}

fn read_target_rgba(shared: &DeviceShared, target: &RetainedTarget) -> RgbaImage {
    let (width, height) = target.size();
    let mut rgba = target.read_pixels(shared);
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    RgbaImage::from_raw(width, height, rgba).expect("RGBA image dims")
}

fn make_renderer(shared: &Arc<DeviceShared>, scale: f32) -> WindowRenderer {
    let [r, g, b, a] = deck_clear_linear().map(f64::from);
    WindowRenderer::new(
        shared,
        WindowConfig {
            max_quads: 16_384,
            max_lines: 4_096,
            max_glyphs: 65_536,
            max_rows: 8_192,
            max_segments: 4_096,
            staging_region_bytes: 4 << 20,
            clear: wgpu::Color { r, g, b, a },
            scale,
            ..WindowConfig::default()
        },
    )
}

struct GpuRig {
    shared: Arc<DeviceShared>,
    renderer: WindowRenderer,
    target: RetainedTarget,
    mirror: OracleMirror,
    scale: f32,
}

impl GpuRig {
    fn new(lib: &FontLibrary, w_px: u32, h_px: u32, scale: f32) -> Self {
        let shared = shared_device();
        let renderer = make_renderer(&shared, scale);
        let target = RetainedTarget::new(&shared, w_px, h_px);
        let mirror = OracleMirror::new(lib);
        Self {
            shared,
            renderer,
            target,
            mirror,
            scale,
        }
    }

    fn render_and_compare(
        &mut self,
        delta: &FrameDelta,
        tolerance: OracleTolerance,
        label: &str,
    ) -> RgbaImage {
        self.mirror.apply(&self.shared, delta);
        let _ = self.renderer.begin_frame();
        let _ = self.renderer.apply(delta);
        let report = self.renderer.render(&self.target);
        assert!(
            !report.device_lost && !report.awaiting_resync,
            "{label}: render report failed: {report:?}"
        );
        let actual = read_target_rgba(&self.shared, &self.target);
        let (w, h) = self.target.size();
        let expected = self.mirror.render_oracle(w, h, self.scale);
        let cmp = expected.compare(&actual, tolerance);
        assert!(cmp.passed, "{label}: GPU != kui_oracle: {cmp}");
        actual
    }
}

fn verify_sharp_list_at_scale(scale: f32) {
    let lib = fonts();
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
    let cfg = Config::default().with_text(TextConfig::new(Arc::clone(&lib), declared));
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(SharpListScreen {
            scroll: None,
            style,
        }),
    );
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (w_px, h_px) = ((420.0 * scale) as u32, (320.0 * scale) as u32);
    phases.set_viewport(w_px, h_px, scale);
    let scroll_st = {
        let mut lease = phases.lease();
        let themes =
            Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER).install(&mut lease);
        assert!(Root::<SharpListScreen>::set_look(&mut lease, themes.look()));
        let scroll_st = lease.insert_state(ScrollState::new);
        let root_id = lease.root();
        lease
            .body_mut::<Root<SharpListScreen>>(root_id)
            .unwrap()
            .component
            .scroll = Some(scroll_st);
        scroll_st
    };

    let mut rig = GpuRig::new(&lib, w_px, h_px, scale);
    let mut delta = FrameDelta::with_capacity(CAP);

    phases.frame(true, &mut delta);
    let initial = rig.render_and_compare(
        &delta,
        OracleTolerance::EXACT,
        &format!("sharp_1k_initial@{scale}x"),
    );
    let vp = find_scroll_viewport_rect(&phases);
    // Verify the 1,000 labels never bleed outside the Scroll viewport even on
    // frame 1 (every pixel outside `vp` must equal the untouched `DECK` clear).
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (vx0, vy0, vx1, vy1) = (
        (vp[0] * scale).floor().max(0.0) as u32,
        (vp[1] * scale).floor().max(0.0) as u32,
        (vp[2] * scale).ceil().min(w_px as f32) as u32,
        (vp[3] * scale).ceil().min(h_px as f32) as u32,
    );
    let clear_px = *initial.get_pixel(0, 0);
    let mut frame1_bleed = 0usize;
    for py in 0..h_px {
        for px in 0..w_px {
            if !(px >= vx0 && px < vx1 && py >= vy0 && py < vy1)
                && *initial.get_pixel(px, py) != clear_px
            {
                frame1_bleed += 1;
            }
        }
    }
    assert_eq!(
        frame1_bleed, 0,
        "scale {scale}x: {frame1_bleed} pixels leaked outside Scroll viewport {vp:?}"
    );

    // Scroll to straddling offsets where glyph strokes intersect both top and
    // bottom clip edges of the scroll viewport: EXACT (0/0/0) match vs oracle,
    // visible movement inside the viewport, and 0 exterior bleed!
    for y in [213.5_f32, 4_811.25_f32] {
        ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, y);
        delta.reset();
        phases.frame(false, &mut delta);
        let scrolled = rig.render_and_compare(
            &delta,
            OracleTolerance::EXACT,
            &format!("sharp_1k_scroll_{y}@{scale}x"),
        );
        assert_no_exterior_scroll_bleed(&initial, &scrolled, vp, scale);
    }
}

#[test]
fn ra0_scroll_list_cut_exact_against_kui_oracle_at_1x_and_2x() {
    verify_sharp_list_at_scale(1.0);
    verify_sharp_list_at_scale(2.0);
}

fn find_scroll_viewport_rect(phases: &Phases) -> [f32; 4] {
    fn walk(phases: &Phases, id: kui_core::node::NodeId, origin: [f32; 2]) -> Option<[f32; 4]> {
        let node = phases.nodes().node(id)?;
        let [rx, ry, rw, rh] = phases.rect(id).unwrap_or([0.0; 4]);
        let x0 = origin[0] + rx;
        let y0 = origin[1] + ry;
        if node.flags().contains(NodeFlags::SCROLLS_Y) {
            return Some([x0, y0, x0 + rw, y0 + rh]);
        }
        let [ox, oy] = phases.child_offset(id);
        if let Some(children) = phases.nodes().children(id) {
            for c in children {
                if let Some(found) = walk(phases, c, [x0 + ox, y0 + oy]) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(phases, phases.root(), [0.0, 0.0]).expect("Scroll node present")
}

fn assert_no_exterior_scroll_bleed(
    initial: &RgbaImage,
    scrolled: &RgbaImage,
    vp: [f32; 4],
    scale: f32,
) {
    let (w_px, h_px) = initial.dimensions();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (x0, y0, x1, y1) = (
        (vp[0] * scale).floor().max(0.0) as u32,
        (vp[1] * scale).floor().max(0.0) as u32,
        (vp[2] * scale).ceil().min(w_px as f32) as u32,
        (vp[3] * scale).ceil().min(h_px as f32) as u32,
    );
    let mut outside_diff = 0usize;
    let mut inside_diff = 0usize;
    for py in 0..h_px {
        for px in 0..w_px {
            if initial.get_pixel(px, py) != scrolled.get_pixel(px, py) {
                if px >= x0 && px < x1 && py >= y0 && py < y1 {
                    inside_diff += 1;
                } else {
                    outside_diff += 1;
                }
            }
        }
    }
    assert_eq!(outside_diff, 0, "scale {scale}x: exterior scroll bleed");
    assert!(
        inside_diff > 500,
        "scale {scale}x: expected viewport change"
    );
}

fn verify_full_scene_at_scale(scale: f32) {
    let lib = fonts();
    let mut declared = DeclaredStyles::new();
    let heading = declared.declare(&TextStyle::default().font_size(18.0).bold().max_lines(1));
    let body = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
    let caption = declared.declare(&TextStyle::default().font_size(12.0).max_lines(1));
    let cfg = Config::default().with_text(TextConfig::new(Arc::clone(&lib), declared));
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(FullRa0Scene {
            form: None,
            scroll: None,
            heading,
            body,
            caption,
        }),
    );
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (w_px, h_px) = ((900.0 * scale) as u32, (560.0 * scale) as u32);
    phases.set_viewport(w_px, h_px, scale);
    let (form_st, scroll_st) = {
        let mut lease = phases.lease();
        let themes =
            Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER).install(&mut lease);
        assert!(Root::<FullRa0Scene>::set_look(&mut lease, themes.look()));
        let form_st = lease.insert_state(|cx| FormModel {
            symbol: FieldState::with_capacity(cx, 128),
            note: FieldState::with_capacity(cx, 128),
        });
        let scroll_st = lease.insert_state(ScrollState::new);
        let root_id = lease.root();
        let comp = &mut lease
            .body_mut::<Root<FullRa0Scene>>(root_id)
            .unwrap()
            .component;
        comp.form = Some(form_st);
        comp.scroll = Some(scroll_st);
        (form_st, scroll_st)
    };

    let mut rig = GpuRig::new(&lib, w_px, h_px, scale);
    let mut delta = FrameDelta::with_capacity(CAP);

    phases.frame(true, &mut delta);
    let initial = rig.render_and_compare(
        &delta,
        OracleTolerance::SDF_EDGES,
        &format!("ra0_full_initial@{scale}x"),
    );
    let vp = find_scroll_viewport_rect(&phases);

    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, 213.5);
    delta.reset();
    phases.frame(false, &mut delta);
    let scrolled = rig.render_and_compare(
        &delta,
        OracleTolerance::SDF_EDGES,
        &format!("ra0_full_scrolled@{scale}x"),
    );
    assert_no_exterior_scroll_bleed(&initial, &scrolled, vp, scale);

    // Focus Symbol field via Tab twice (Increment -> Symbol), type "NVDA", and
    // scroll deeper -> still matches kui_oracle under SDF_EDGES (0 interior diff)!
    let mut pending = Pending::new();
    let now = Instant::now();
    let stamp = Stamp {
        os: now,
        received: now,
    };
    for _ in 0..2 {
        pending.push(Input::Key {
            key: kui_core::input::Key::Named(kui_core::input::NamedKey::Tab),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: kui_core::input::Text::EMPTY,
            stamp,
        });
    }
    phases.dispatch(&mut pending, now);
    let _ = phases.lease().update(form_st, |m, marks| {
        let _ = m.symbol.set_text(marks, "NVDA");
    });
    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, 4_811.25);
    delta.reset();
    phases.frame(false, &mut delta);
    let _ = rig.render_and_compare(
        &delta,
        OracleTolerance::SDF_EDGES,
        &format!("ra0_full_typed_and_scrolled@{scale}x"),
    );
}

#[test]
fn ra0_full_screen_matches_kui_oracle_at_1x_and_2x() {
    verify_full_scene_at_scale(1.0);
    verify_full_scene_at_scale(2.0);
}
