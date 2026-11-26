//! M1 Exit #2d direct `kui_oracle` GPU pixel proof for the `RA0` first-app
//! screen at `1x` and `2x`:
//! - Verifies `RA0`'s 1,000 keyed `ListRow` labels cut pixel-exactly at the
//!   `Scroll` viewport's top and bottom edges against `kui_oracle` under
//!   `OracleTolerance::EXACT` (`0/0/0`) at both `1x` and `2x`.
//! - Verifies a 1:1 layout-and-widget mirror of `kui_reference::Reference`
//!   (`Surface::deck`, `Surface::raised`, `Divider`, `CounterPanel`,
//!   `FormPanel` with `GridLayout` + `TextField` + `Spacer`, and `ListPanel`
//!   with `Scroll::new(st).chassis(Elevation::Bay)` + `1,000` keyed `ListRow`s)
//!   against `kui_oracle` under `OracleTolerance::SDF_EDGES` (`0` interior
//!   diff) at `1x` and `2x`, with `0` exterior pixel bleed outside the scroll
//!   viewport.
//!   (`dependency_gate` isolates `kui-reference` from `kui-oracle` and Cargo
//!   forbids a cyclic `kui-app -> kui-reference` dev-dependency, so `FullRa0Scene`
//!   mirrors `kui_reference::Reference`'s exact structure, dimensions, gaps,
//!   padding, styles, and `Scheme::DARK_TITANIUM.layer_background()` clear 1:1
//!   and asserts structural parity.)

mod common;

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use common::OracleMirror;
use image::RgbaImage;
use kui_core::input::{Input, Modifiers, Pending, Stamp};
use kui_core::layout::{Align2, Cross, EdgeInsets, Flex, MainSize, Size, SizedBox, Track};
use kui_core::node::NodeFlags;
use kui_core::phase::{Config, Phases, Rd, StateId, TextConfig, lane};
use kui_oracle::OracleTolerance;
use kui_records::{DeltaCapacity, FrameDelta, PaletteEntry};
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};
use kui_text::testing::plex_sans;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_types::Color;
use kui_widgets::{
    Button, Component, Divider, Elevation, Feel, FieldState, GridLayout, Label, Palette, Root,
    Scheme, Scroll, ScrollState, Spacer, Surface, Text, TextField, Theme, Token, Ui,
};

const DECK: Color = Scheme::DARK_TITANIUM.layer_background();
const LIST_COUNT: u32 = 1_000;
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
            .map(|i| Text::shared(Arc::<str>::from(format!("Row {i:04} - Telemetry feed"))))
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
                                    ui.key(u64::from(i)).add(ListRow {
                                        index: i,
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

/// 1:1 structural and styling mirror of `kui_reference::Reference`.
#[derive(PartialEq)]
struct FullRa0Scene {
    form: Option<StateId<FormModel>>,
    scroll: Option<StateId<ScrollState>>,
    heading: StyleId,
    body: StyleId,
    value: StyleId,
    caption: StyleId,
}

impl FullRa0Scene {
    fn view_left_column(&self, form: StateId<FormModel>, ui: &mut Ui<'_>) {
        const FORM_COLUMNS: [Track; 2] = [Track::Fixed(64.0), Track::Fraction(1)];
        ui.sized(SizedBox::width(360.0), |ui| {
            ui.column(Flex::column().gap(12.0).cross(Cross::Stretch), |ui| {
                ui.surface(Surface::raised().padding(EdgeInsets::all(14.0)), |ui| {
                    ui.column(
                        Flex::column()
                            .gap(10.0)
                            .main_size(MainSize::Min)
                            .cross(Cross::Stretch),
                        |ui| {
                            ui.add(Label::text("Counter", self.caption).ink(Token::Muted));
                            ui.row(
                                Flex::row()
                                    .gap(12.0)
                                    .main_size(MainSize::Min)
                                    .cross(Cross::Center),
                                |ui| {
                                    ui.add(Button::labeled("Increment", self.body, ()));
                                    ui.sized(SizedBox::fixed(Size::new(160.0, 26.0)), |ui| {
                                        ui.add(
                                            Label::text("Count: 7", self.value)
                                                .align(Align2::LEFT_CENTER),
                                        );
                                    });
                                },
                            );
                        },
                    );
                });
                ui.surface(Surface::raised().padding(EdgeInsets::all(14.0)), |ui| {
                    ui.column(
                        Flex::column()
                            .gap(10.0)
                            .main_size(MainSize::Min)
                            .cross(Cross::Stretch),
                        |ui| {
                            ui.add(Label::text("Order Form", self.caption).ink(Token::Muted));
                            ui.grid(GridLayout::new(&FORM_COLUMNS).gap(10.0), |ui| {
                                ui.add(Label::text("Symbol", self.caption).ink(Token::Muted));
                                ui.add(
                                    TextField::of(
                                        form,
                                        |m| &m.symbol,
                                        |m| &mut m.symbol,
                                        self.body,
                                    )
                                    .placeholder("AAPL")
                                    .width(220.0),
                                );
                                ui.add(Label::text("Note", self.caption).ink(Token::Muted));
                                ui.add(
                                    TextField::of(form, |m| &m.note, |m| &mut m.note, self.body)
                                        .placeholder("Limit order")
                                        .width(220.0),
                                );
                            });
                            ui.add(Spacer::height(2.0));
                            ui.row(Flex::row().gap(12.0).cross(Cross::Center), |ui| {
                                ui.add(Button::labeled("Submit", self.body, ()).primary());
                                ui.flex(1).sized(SizedBox::height(20.0), |ui| {
                                    ui.add(
                                        Label::text("#1: NVDA / LMT", self.caption)
                                            .ink(Token::Muted)
                                            .align(Align2::LEFT_CENTER),
                                    );
                                });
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
            ui.column(Flex::column().gap(14.0).cross(Cross::Stretch), |ui| {
                ui.add(Label::text("KUI Reference - M1", self.heading));
                ui.add(Divider::horizontal());
                ui.flex(1)
                    .row(Flex::row().gap(16.0).cross(Cross::Stretch), |ui| {
                        self.view_left_column(form, ui);
                        ui.flex(1).surface(
                            Surface::raised().padding(EdgeInsets::all(14.0)),
                            |ui| {
                                ui.column(Flex::column().gap(10.0).cross(Cross::Stretch), |ui| {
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
                                                            ui.key(u64::from(i)).add(ListRow {
                                                                index: i,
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
        let expected = self
            .mirror
            .render_oracle(w, h, self.scale, deck_clear_linear());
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

fn assert_ra0_structural_parity(phases: &Phases, vp: [f32; 4]) {
    let mut focusables = 0usize;
    let mut scrolls = 0usize;
    let mut labels = 0usize;
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        if let Some(node) = phases.nodes().node(id) {
            if node.flags().contains(NodeFlags::FOCUSABLE) {
                focusables += 1;
            }
            if node.flags().contains(NodeFlags::SCROLLS_Y) {
                scrolls += 1;
            }
            if phases
                .body::<kui_widgets::LabelBody<kui_widgets::Text>>(id)
                .is_some()
            {
                labels += 1;
            }
        }
        if let Some(children) = phases.nodes().children(id) {
            stack.extend(children);
        }
    }
    assert_eq!(
        focusables, 4,
        "RA0 has 4 focusable controls (Increment, Symbol, Note, Submit)"
    );
    assert_eq!(scrolls, 1, "RA0 has 1 vertical Scroll");
    // 1,000 ListRow labels + 6 static labels (heading, Counter, Order Form,
    // Symbol, Note, Labels (1,000)) + 2 readout labels (Count, submitted).
    assert_eq!(
        labels,
        LIST_COUNT as usize + 8,
        "1:1 mirror label count must match RA0"
    );
    // At 1280x800: deck padding 16 + left column 360 + row gap 16 + list panel
    // padding 14 = 406.0 pt left edge; width = 1280 - 406 - 14 - 16 = 844.0 pt.
    assert!(
        (vp[0] - 406.0).abs() <= 1.0 && ((vp[2] - vp[0]) - 844.0).abs() <= 1.0,
        "unexpected RA0 Scroll viewport rect at 1280x800: {vp:?}"
    );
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
    let value = declared.declare(&TextStyle::default().font_size(16.0).bold().max_lines(1));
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
            value,
            caption,
        }),
    );
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (w_px, h_px) = ((1280.0 * scale) as u32, (800.0 * scale) as u32);
    phases.set_viewport(w_px, h_px, scale);
    let (form_st, scroll_st) = {
        let mut lease = phases.lease();
        let themes =
            Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER).install(&mut lease);
        assert!(Root::<FullRa0Scene>::set_look(&mut lease, themes.look()));
        let form_st = lease.insert_state(|cx| FormModel {
            symbol: FieldState::with_capacity(cx, 256),
            note: FieldState::with_capacity(cx, 256),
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
    assert_ra0_structural_parity(&phases, vp);

    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, 213.5);
    delta.reset();
    phases.frame(false, &mut delta);
    let scrolled = rig.render_and_compare(
        &delta,
        OracleTolerance::SDF_EDGES,
        &format!("ra0_full_scrolled@{scale}x"),
    );
    assert_no_exterior_scroll_bleed(&initial, &scrolled, vp, scale);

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
