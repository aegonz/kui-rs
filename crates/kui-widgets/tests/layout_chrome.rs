//! W1a-2a layout & chrome tests: `Spacer`, `Divider`, `Surface` (`Deck`,
//! `Bay`, `Raised`, `Float`), and `ui.grid` (`GridLayout` / `Tracks`).
//!
//! Covers:
//! - Layout geometry at 1x, 1.5x and 2x (including bit-for-bit parity with
//!   `kui_core::layout::Grid` and zero-hang empty-columns guard);
//! - Exact segment / reserve / lane visit counts across edits and switches;
//! - Record-level no-literal-colour gate (`LIT0`, `LIT1`, `QUAD_AUX_LITERAL`)
//!   over both `QuadRec` and `LineRec`, with planted positive controls;
//! - CPU pixel oracle (`kui-oracle`, quads + lines) at 1x, 1.5x and 2x;
//! - Incremental == Fresh oracle across layout edits and scheme/palette/feel/
//!   scope switches (tree shape, totals, replay bytes, and oracle pixels).

use std::sync::Arc;

use kui_core::cells::{ByPtr, Local};
use kui_core::layout::{
    Axis, Cross, EdgeInsets, Grid, MainSize, ParentData, Size, SizedBox, Track,
};
use kui_core::node::{NodeFlags, NodeId, RecordReserve, ReserveTotals};
use kui_core::phase::{BUILD, Body, Config, MEASURE, PAINT, PLACE, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_oracle::{Item, OracleFrame, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, FrameDelta, KindId, LineRec, Paint, PaletteEntry, QuadRec,
    QuadVariant, RowIndex, RowLocal, RowResolved, flags as rec,
};
use kui_types::Color;
use kui_widgets::feel::{Layout, Recipe};
use kui_widgets::theme::{CHROME_TOKENS, Srgb};
use kui_widgets::{
    Button, Component, Divider, DividerBody, Elevation, Feel, FeelId, Finish, Lay, Look, Palette,
    PaletteId, Part, Root, Scheme, SchemeId, Spacer, SpacerBody, SurfaceBody, Theme, Themes, Token,
    Tracks, Ui,
};

const THEME: Theme = kui_widgets::probe::THEME;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("slate")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::Bay, Srgb::hex(0x16_1a_22))
    .with(Token::RaiseHi, Srgb::hex(0x2b_30_3c))
    .with(Token::FloatHi, Srgb::hex(0x28_2d_38))
    .with(Token::Hairline, Srgb::rgba(255, 255, 255, 0.25));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("teal")
    .with(Token::Accent, Srgb::hex(0x00_99_88))
    .with(Token::AccentHi, Srgb::hex(0x22_bb_aa));

static SHARP_RAISED: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(3.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::Raised, Finish::Neutral)
};
static SHARP_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("sharp raised")
    .part(Part::Raised, &SHARP_RAISED);

static WIDE_BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(16.0),
    min: Size::new(40.0, 28.0),
};
static WIDE_BAY: Recipe = Recipe {
    layout: &WIDE_BAY_LAYOUT,
    ..*kui_widgets::probe::FEEL.recipe(Part::Bay, Finish::Neutral)
};
static WIDE_BAY_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("wide bay")
    .part(Part::Bay, &WIDE_BAY);

fn lanes(v: Visits) -> [u64; 4] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)]
}

fn bounds(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("laid out");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(cur) = at {
        let rect = phases.rect(cur).expect("laid out");
        x += rect[0];
        y += rect[1];
        at = nodes.node(cur).and_then(|n| n.parent());
    }
    [x, y, x + width, y + height]
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(children.into_iter().rev());
    }
    out
}

fn quads_of(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    let Some(write) = delta
        .segments()
        .iter()
        .find(|w| w.id.index() == node.index())
    else {
        return Vec::new();
    };
    delta
        .runs_of(write)
        .iter()
        .filter_map(|run| delta.run_records::<QuadRec>(run))
        .flatten()
        .copied()
        .collect()
}

fn lines_of(delta: &FrameDelta, node: NodeId) -> Vec<LineRec> {
    let Some(write) = delta
        .segments()
        .iter()
        .find(|w| w.id.index() == node.index())
    else {
        return Vec::new();
    };
    delta
        .runs_of(write)
        .iter()
        .filter_map(|run| delta.run_records::<LineRec>(run))
        .flatten()
        .copied()
        .collect()
}

fn quad_is_literal(quad: &QuadRec) -> bool {
    quad.flags() & (rec::LIT0 | rec::LIT1 | rec::QUAD_AUX_LITERAL) != 0
}

fn line_is_literal(line: &LineRec) -> bool {
    line.flags() & rec::LIT0 != 0
}

fn resolve_rows(writes: &[kui_records::RowWrite]) -> Vec<RowResolved> {
    let len = writes
        .iter()
        .map(|w| w.id.index() as usize + 1)
        .max()
        .unwrap_or(0);
    let mut local = vec![None; len];
    for w in writes {
        local[w.id.index() as usize] = Some(w.row);
    }
    let mut out: Vec<Option<RowResolved>> = vec![None; len];
    fn compose(outer: [[f32; 2]; 3], inner: [[f32; 2]; 3]) -> [[f32; 2]; 3] {
        let apply = |v: [f32; 2]| {
            [
                outer[0][0] * v[0] + outer[1][0] * v[1],
                outer[0][1] * v[0] + outer[1][1] * v[1],
            ]
        };
        let t = apply(inner[2]);
        [
            apply(inner[0]),
            apply(inner[1]),
            [t[0] + outer[2][0], t[1] + outer[2][1]],
        ]
    }
    fn get(i: usize, local: &[Option<RowLocal>], out: &mut [Option<RowResolved>]) -> RowResolved {
        if let Some(done) = out[i] {
            return done;
        }
        let row = local[i].expect("written row");
        let affine = match row.parent() {
            None => row.affine,
            Some(parent) => compose(get(parent.get() as usize, local, out).affine, row.affine),
        };
        let resolved = RowResolved::new(affine, 1.0, RowLocal::NO_CLIP, RowResolved::UNCLIPPED_BOX);
        out[i] = Some(resolved);
        resolved
    }
    (0..len)
        .map(|i| {
            if local[i].is_some() {
                get(i, &local, &mut out)
            } else {
                RowResolved::IDENTITY
            }
        })
        .collect()
}

/// Rasterize every quad and line in `delta` through `kui-oracle`.
fn rasterize(delta: &FrameDelta, width: u32, height: u32, clear: Color) -> OracleFrame {
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
    for write in delta.palette_writes() {
        let entries = delta.palette_entries(write);
        let first = write.first as usize;
        palette[first..first + entries.len()].copy_from_slice(entries);
    }
    let rows = resolve_rows(delta.rows());
    let mut segments: Vec<_> = delta.segments().iter().collect();
    segments.sort_by_key(|w| (w.layer as u8, w.order_key));
    let mut items = Vec::new();
    for write in segments {
        for run in delta.runs_of(write) {
            if let Some(quads) = delta.run_records::<QuadRec>(run) {
                items.extend(quads.iter().copied().map(Item::Quad));
            } else if let Some(lines) = delta.run_records::<LineRec>(run) {
                items.extend(lines.iter().copied().map(Item::Line));
            }
        }
    }
    kui_oracle::render(
        &Scene {
            width,
            height,
            clear: PaletteEntry::from_color(clear).rgba,
            palette: &palette,
            rows: &rows,
            dashes: &DashEntry::default_table(),
        },
        &items,
    )
}

fn srgb(theme: &Theme, token: Token) -> [u8; 3] {
    let scheme = theme.scheme();
    let c = scheme
        .value(token)
        .unwrap_or_else(|| theme.palette().block(&scheme)[token as usize - CHROME_TOKENS]);
    c.rgb
}

fn near(a: [u8; 4], b: [u8; 3], tol: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tol)
}

// ---------------------------------------------------------------------------
// 1. Spacer
// ---------------------------------------------------------------------------

#[test]
fn spacer_flex_and_fixed_layout_without_segments_or_paint() {
    kui_core::state! {
        struct Model {
            gap: Local<f32>,
        }
    }

    #[derive(PartialEq)]
    struct Screen(Option<StateId<Model>>);

    impl Component for Screen {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            let gap = *ui.read(&ui.state(self.0.expect("st")).gap);
            ui.build().column().show(|ui| {
                // Row 200 wide: fixed 30, flex(1) spacer, fixed 50 -> spacer gets 120.
                ui.build().sized(SizedBox::width(200.0)).show(|ui| {
                    ui.build().row().main_size(MainSize::Max).show(|ui| {
                        ui.add(Spacer::width(30.0));
                        ui.add(Spacer::new().flex(1));
                        ui.add(Spacer::fixed(Size::new(50.0, 12.0)));
                    });
                });
                // Dynamic fixed spacer + square + invalid negative/NaN guard.
                ui.add(Spacer::height(gap));
                ui.add(Spacer::square(14.0));
                ui.add(Spacer::fixed(Size::new(-8.0, f32::NAN)));
            });
        }
    }

    // Runs under Look::BARE (no theme installed).
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(400, 400, 2.0);
    let st = unrooted.lease().insert_state(|cx| Model {
        gap: cx.local(10.0),
    });
    let mut phases = unrooted.root(Root::new(Screen(Some(st))));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let first = {
        let before = phases.visits();
        phases.frame(false, &mut delta);
        delta.reset();
        phases.visits().since(before)
    };
    assert!(
        first.lane(PAINT) <= 1,
        "only the window root has a segment; spacers never paint (got {})",
        first.lane(PAINT)
    );

    let spacers = nodes_of::<SpacerBody>(&phases);
    assert_eq!(spacers.len(), 6);
    for &s in &spacers {
        let n = phases.nodes().node(s).expect("mounted");
        assert_eq!(n.flags(), NodeFlags::NONE);
        assert_eq!(n.reserve(), RecordReserve::NONE);
        assert!(phases.stored_segment(s).is_none());
    }
    // Row children: [0, 0, 30, 0], [30, 0, 150, 0], [150, 0, 200, 12]
    assert_eq!(bounds(&phases, spacers[0]), [0.0, 0.0, 30.0, 0.0]);
    assert_eq!(bounds(&phases, spacers[1]), [30.0, 0.0, 150.0, 0.0]);
    assert_eq!(bounds(&phases, spacers[2]), [150.0, 0.0, 200.0, 12.0]);
    // Dynamic height(10), square(14), invalid(-8, NaN) -> (0, 0)
    assert_eq!(bounds(&phases, spacers[3]), [0.0, 12.0, 0.0, 22.0]);
    assert_eq!(bounds(&phases, spacers[4]), [0.0, 22.0, 14.0, 36.0]);
    assert_eq!(bounds(&phases, spacers[5]), [0.0, 36.0, 0.0, 36.0]);

    // Changing gap re-runs Measure & Place, 0 Paint, keeps same NodeId.
    phases.lease().update(st, |m, marks| m.gap.set(marks, 24.0));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let v = phases.visits().since(before);
    assert_eq!(v.lane(PAINT), 0, "spacer edit paints nothing");
    assert!(v.lane(MEASURE) >= 1 && v.lane(PLACE) >= 1);
    assert_eq!(nodes_of::<SpacerBody>(&phases), spacers, "no remount");
    assert_eq!(bounds(&phases, spacers[3]), [0.0, 12.0, 0.0, 36.0]);
    assert_eq!(bounds(&phases, spacers[4]), [0.0, 36.0, 14.0, 50.0]);
}

// ---------------------------------------------------------------------------
// 2. Divider
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "install one with `Theme::install`")]
fn divider_with_no_theme_says_how_to_install_one() {
    #[derive(PartialEq)]
    struct Bare;
    impl Component for Bare {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            ui.add(Divider::horizontal());
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Root::new(Bare));
    phases.set_viewport(100, 100, 1.0);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
}

#[derive(PartialEq)]
struct DividerBoard;

impl Component for DividerBoard {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build().padding(EdgeInsets::all(10.0)).show(|ui| {
            ui.build().column().gap(10.0).show(|ui| {
                ui.build().sized(SizedBox::width(100.0)).show(|ui| {
                    ui.add(Divider::horizontal().token(Token::Accent));
                });
                ui.build().sized(SizedBox::width(100.0)).show(|ui| {
                    ui.add(
                        Divider::horizontal()
                            .token(Token::Accent)
                            .insets(10.0, 20.0),
                    );
                });
                ui.build()
                    .sized(SizedBox::fixed(Size::new(100.0, 40.0)))
                    .show(|ui| {
                        ui.build().row().cross(Cross::Stretch).show(|ui| {
                            ui.add(Spacer::width(20.0));
                            ui.add(Divider::vertical().token(Token::Accent));
                        });
                    });
                ui.build().sized(SizedBox::width(100.0)).show(|ui| {
                    ui.add(Divider::horizontal().thickness(0.0));
                });
                ui.build().sized(SizedBox::width(100.0)).show(|ui| {
                    ui.add(Divider::horizontal().thickness(-2.0));
                });
                ui.build().sized(SizedBox::width(100.0)).show(|ui| {
                    ui.add(Divider::horizontal().token(Token::Clear));
                });
                ui.build().sized(SizedBox::width(100.0)).show(|ui| {
                    ui.add(Divider::horizontal().inset(60.0));
                });
            });
        });
    }
}

fn check_divider_pixels(phases: &Phases, divs: &[NodeId], img: &OracleFrame, scale: f32) {
    let bg = srgb(&THEME, Token::Bg);
    let accent = srgb(&THEME, Token::Accent);
    let px = |x: u32, y: u32| img.image().get_pixel(x, y).0;

    let b0 = bounds(phases, divs[0]);
    let y_top = (b0[1] * scale).round() as u32;
    let y_bot = (b0[3] * scale).round() as u32;
    let x_mid = ((b0[0] + b0[2]) * 0.5 * scale).floor() as u32;
    assert!(y_bot > y_top, "scale {scale}");
    for y in y_top..y_bot {
        assert!(
            near(px(x_mid, y), accent, 2),
            "scale {scale} row {y} inside divider 0: {:?} vs {accent:?}",
            px(x_mid, y)
        );
    }
    assert!(
        near(px(x_mid, y_top - 1), bg, 1),
        "scale {scale}: no bleed above"
    );
    assert!(
        near(px(x_mid, y_bot), bg, 1),
        "scale {scale}: no bleed below"
    );

    let b1 = bounds(phases, divs[1]);
    let y1 = (b1[1] * scale).round() as u32;
    let x_in_left = ((b1[0] + 4.0) * scale).floor() as u32;
    let x_in_right = ((b1[2] - 8.0) * scale).floor() as u32;
    let x_on = ((b1[0] + 40.0) * scale).floor() as u32;
    assert!(near(px(x_in_left, y1), bg, 1), "scale {scale}: start inset");
    assert!(near(px(x_in_right, y1), bg, 1), "scale {scale}: end inset");
    assert!(near(px(x_on, y1), accent, 2), "scale {scale}: inset rule");

    let b2 = bounds(phases, divs[2]);
    let x_left = (b2[0] * scale).round() as u32;
    let x_right = (b2[2] * scale).round() as u32;
    let y_mid = ((b2[1] + b2[3]) * 0.5 * scale).floor() as u32;
    assert!(x_right > x_left, "scale {scale}");
    for x in x_left..x_right {
        assert!(
            near(px(x, y_mid), accent, 2),
            "scale {scale} col {x} inside vertical divider: {:?}",
            px(x, y_mid)
        );
    }
    assert!(
        near(px(x_left - 1, y_mid), bg, 1),
        "scale {scale}: no bleed left"
    );
    assert!(
        near(px(x_right, y_mid), bg, 1),
        "scale {scale}: no bleed right"
    );
}

#[test]
fn divider_horizontal_and_vertical_records_snapping_and_pixels() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let (pw, ph) = ((140.0 * scale).ceil() as u32, (160.0 * scale).ceil() as u32);
        let mut phases = Phases::new(Config::default(), || {}, Root::new(DividerBoard));
        phases.set_viewport(pw, ph, scale);
        let (themes, look) = {
            let mut lease = phases.lease();
            let themes = THEME.install(&mut lease);
            assert!(Root::<DividerBoard>::set_look(&mut lease, themes.look()));
            (themes, themes.look())
        };
        let mut delta = FrameDelta::with_capacity(DELTA);
        phases.frame(false, &mut delta);
        delta.reset();
        phases.replay(&mut delta);

        let divs = nodes_of::<DividerBody>(&phases);
        assert_eq!(divs.len(), 7);
        for &d in &divs {
            assert_eq!(
                phases.nodes().node(d).expect("mounted").reserve(),
                RecordReserve::NONE.records(KindId::Line, 1)
            );
        }

        let l0 = lines_of(&delta, divs[0]);
        assert_eq!(l0.len(), 1, "scale {scale}");
        assert_eq!(l0[0].color_paint(), Some(look.paint(Token::Accent)));
        assert_ne!(l0[0].flags() & rec::SNAP, 0, "snapped");
        assert!(!line_is_literal(&l0[0]), "no LIT0");
        assert_eq!(l0[0].width, 1.0);

        let l1 = lines_of(&delta, divs[1]);
        assert_eq!(l1.len(), 1);
        let b1 = bounds(&phases, divs[1]);
        assert!((l1[0].ab[0] - (b1[0] + 10.0)).abs() < 1e-4);
        assert!((l1[0].ab[2] - (b1[2] - 20.0)).abs() < 1e-4);

        let l2 = lines_of(&delta, divs[2]);
        assert_eq!(l2.len(), 1);
        assert_eq!(l2[0].ab[0], l2[0].ab[2], "vertical line");

        for &deg in &divs[3..] {
            assert!(lines_of(&delta, deg).is_empty(), "degenerate draws nothing");
        }
        assert_eq!(phases.paint_stats().over_reserve, 0);
        assert_eq!(phases.paint_stats().chunk_moves, 0);

        let img = rasterize(&delta, pw, ph, THEME.layer_background());
        delta.reset();
        check_divider_pixels(&phases, &divs, &img, scale);

        let sharp = themes.add_feel(&mut phases.lease(), &SHARP_FEEL);
        assert!(themes.set_feel(&mut phases.lease(), sharp));
        let before = phases.visits();
        phases.frame(false, &mut delta);
        delta.reset();
        assert_eq!(lanes(phases.visits().since(before)), [0, 0, 0, 0]);

        let teal = themes.add_palette(&mut phases.lease(), TEAL);
        assert!(themes.set_palette(&mut phases.lease(), teal));
        let before = phases.visits();
        phases.frame(false, &mut delta);
        assert!(!delta.palette_writes().is_empty());
        delta.reset();
        assert_eq!(lanes(phases.visits().since(before)), [0, 0, 0, 0]);
        phases.replay(&mut delta);
        let after_img = rasterize(&delta, pw, ph, THEME.layer_background());
        assert_ne!(
            img.image().as_raw(),
            after_img.image().as_raw(),
            "palette switch changes divider pixels without re-recording"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Surface (Deck / Bay / Raised / Float)
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "install one with `Theme::install`")]
fn surface_with_no_theme_says_how_to_install_one() {
    #[derive(PartialEq)]
    struct Bare;
    impl Component for Bare {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            ui.build().surface(Elevation::Raised).show(|_| {});
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Root::new(Bare));
    phases.set_viewport(100, 100, 1.0);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
}

kui_core::state! {
    struct SurfaceModel {
        dynamic: Local<Elevation>,
        custom_pad: Local<Option<EdgeInsets>>,
    }
}

#[derive(PartialEq)]
struct SurfaceBoard(Option<StateId<SurfaceModel>>);

impl Component for SurfaceBoard {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let model = ui.state(self.0.expect("st"));
        let dynamic = *ui.read(&model.dynamic);
        let custom_pad = *ui.read(&model.custom_pad);
        ui.build().padding(EdgeInsets::all(40.0)).show(|ui| {
            ui.build().column().gap(40.0).show(|ui| {
                for (i, elev) in Elevation::ALL.into_iter().enumerate() {
                    ui.build().surface(elev).key(i as u64).show(|ui| {
                        ui.build()
                            .sized(SizedBox::fixed(Size::new(60.0, 24.0)))
                            .show(|ui| {
                                ui.add(Divider::horizontal().token(Token::Accent).thickness(12.0));
                            });
                    });
                }
                let mut surf = ui.build().surface(dynamic);
                if let Some(pad) = custom_pad {
                    surf = surf.padding(pad);
                }
                surf.show(|ui| {
                    ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                });
            });
        });
    }
}

fn check_surface_records(delta: &FrameDelta, surfaces: &[NodeId], look: Look) {
    let deck_q = quads_of(delta, surfaces[0]);
    assert_eq!(deck_q.len(), 1);
    assert_eq!(deck_q[0].fill_paint(), Some(look.paint(Token::Bg)));
    assert_eq!(deck_q[0].border_width(), 0.0);
    assert_eq!(deck_q[0].radii_f32(), [0.0; 4]);

    let bay_q = quads_of(delta, surfaces[1]);
    assert_eq!(bay_q.len(), 3, "face and two inset shadows");
    assert_eq!(bay_q[0].fill_paint(), Some(look.paint(Token::Bay)));
    assert_eq!(bay_q[0].border_paint(), Some(look.paint(Token::PressRim)));
    assert_eq!(bay_q[0].border_width(), 1.0);
    assert_eq!(bay_q[0].radii_f32(), [10.0; 4]);
    assert_eq!(bay_q[1].variant(), Some(QuadVariant::InsetShadow));
    assert_eq!(bay_q[2].variant(), Some(QuadVariant::InsetShadow));

    let raised_q = quads_of(delta, surfaces[2]);
    assert_eq!(raised_q.len(), 3, "drop, lift, face");
    assert_eq!(raised_q[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(
        raised_q[0].fill_paint(),
        Some(look.paint(Token::ShadowDrop))
    );
    assert_eq!(
        raised_q[1].fill_paint(),
        Some(look.paint(Token::ShadowLift))
    );
    assert_eq!(raised_q[2].fill_paint(), Some(look.paint(Token::RaiseHi)));
    assert_eq!(
        raised_q[2].border_paint(),
        Some(look.paint(Token::RaiseRim))
    );
    assert_eq!(raised_q[2].radii_f32(), [12.0; 4]);

    let float_q = quads_of(delta, surfaces[3]);
    assert_eq!(float_q.len(), 3, "deep drop, tight drop, face");
    assert_eq!(float_q[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(
        float_q[0].fill_paint(),
        Some(look.paint(Token::FloatShadowDeep))
    );
    assert_eq!(
        float_q[1].fill_paint(),
        Some(look.paint(Token::FloatShadowTight))
    );
    assert_eq!(float_q[2].fill_paint(), Some(look.paint(Token::FloatHi)));
    assert_eq!(float_q[2].border_paint(), Some(look.paint(Token::FloatRim)));
    assert_eq!(float_q[2].radii_f32(), [14.0; 4]);
}

fn check_surface_pixels(phases: &Phases, surfaces: &[NodeId], img: &OracleFrame, scale: f32) {
    let px_at = |pt: [f32; 2]| {
        let x = (pt[0] * scale).floor() as u32;
        let y = (pt[1] * scale).floor() as u32;
        img.image().get_pixel(x, y).0
    };
    let accent = srgb(&THEME, Token::Accent);
    for (i, face_token) in [Token::Bg, Token::Bay, Token::RaiseHi, Token::FloatHi]
        .into_iter()
        .enumerate()
    {
        let b = bounds(phases, surfaces[i]);
        let center = [(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5];
        assert!(
            near(px_at(center), accent, 3),
            "scale {scale} elev {i}: child paints over surface: {:?}",
            px_at(center)
        );
        if i >= 1 {
            let pad_pt = [b[2] - 4.0, (b[1] + b[3]) * 0.5];
            assert!(
                near(px_at(pad_pt), srgb(&THEME, face_token), 4),
                "scale {scale} elev {i}: padding shows {face_token:?}: {:?}",
                px_at(pad_pt)
            );
        }
    }
    let bg = srgb(&THEME, Token::Bg);
    let below_bay = bounds(phases, surfaces[1]);
    assert!(near(
        px_at([(below_bay[0] + below_bay[2]) * 0.5, below_bay[3] + 6.0]),
        bg,
        1
    ));
    let below_raised = bounds(phases, surfaces[2]);
    assert!(
        !near(
            px_at([
                (below_raised[0] + below_raised[2]) * 0.5,
                below_raised[3] + 6.0
            ]),
            bg,
            1
        ),
        "scale {scale}: Raised casts an outer drop shadow"
    );
    let below_float = bounds(phases, surfaces[3]);
    assert!(
        !near(
            px_at([
                (below_float[0] + below_float[2]) * 0.5,
                below_float[3] + 8.0
            ]),
            bg,
            1
        ),
        "scale {scale}: Float casts an outer drop shadow"
    );
}

#[test]
fn surface_elevations_records_layout_pixels_and_in_place_switching() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let (pw, ph) = ((260.0 * scale).ceil() as u32, (620.0 * scale).ceil() as u32);
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(pw, ph, scale);
        let (st, themes) = {
            let mut lease = unrooted.lease();
            let st = lease.insert_state(|cx| SurfaceModel {
                dynamic: cx.local(Elevation::Deck),
                custom_pad: cx.local(None),
            });
            let themes = THEME.install(&mut lease);
            (st, themes)
        };
        let look = themes.look();
        let mut phases = unrooted.root(themes.root(SurfaceBoard(Some(st))));
        let mut delta = FrameDelta::with_capacity(DELTA);
        phases.frame(false, &mut delta);
        delta.reset();
        phases.replay(&mut delta);

        let surfaces = nodes_of::<SurfaceBody>(&phases);
        assert_eq!(surfaces.len(), 5);
        check_surface_records(&delta, &surfaces, look);

        for (i, expected_inset) in [0.0_f32, 8.0, 12.0, 12.0].into_iter().enumerate() {
            let child = phases
                .nodes()
                .children(surfaces[i])
                .expect("mounted")
                .iter()
                .next()
                .expect("child");
            let crect = phases.rect(child).expect("child rect");
            let snapped = (expected_inset * scale).round() / scale;
            assert!(
                (crect[0] - snapped).abs() < 1e-4 && (crect[1] - snapped).abs() < 1e-4,
                "scale {scale} elev {i}: got {crect:?}, expected offset {snapped}"
            );
        }

        let img = rasterize(&delta, pw, ph, THEME.layer_background());
        delta.reset();
        check_surface_pixels(&phases, &surfaces, &img, scale);

        let dyn_node = surfaces[4];
        for (elev, want_quads) in [
            (Elevation::Bay, 3),
            (Elevation::Raised, 3),
            (Elevation::Float, 3),
            (Elevation::Deck, 1),
        ] {
            phases
                .lease()
                .update(st, |m, marks| m.dynamic.set(marks, elev));
            phases.frame(false, &mut delta);
            delta.reset();
            phases.replay(&mut delta);
            assert_eq!(nodes_of::<SurfaceBody>(&phases)[4], dyn_node, "kept node");
            assert_eq!(quads_of(&delta, dyn_node).len(), want_quads, "{elev:?}");
            delta.reset();
        }
        phases.lease().update(st, |m, marks| {
            m.dynamic.set(marks, Elevation::Raised);
            m.custom_pad.set(marks, Some(EdgeInsets::all(20.0)));
        });
        phases.frame(false, &mut delta);
        delta.reset();
        let dyn_child = phases
            .nodes()
            .children(dyn_node)
            .expect("mounted")
            .iter()
            .next()
            .expect("spacer");
        let snapped_20 = (20.0 * scale).round() / scale;
        let crect = phases.rect(dyn_child).expect("child");
        assert!((crect[0] - snapped_20).abs() < 1e-4 && (crect[1] - snapped_20).abs() < 1e-4);
        assert_eq!(phases.paint_stats().over_reserve, 0);
        assert_eq!(phases.paint_stats().chunk_moves, 0);
    }
}

kui_core::state! {
    struct MixedModel {
        scoped: Local<Option<Look>>,
    }
}

#[derive(PartialEq)]
struct MixedBoard(Option<StateId<MixedModel>>);

impl Component for MixedBoard {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let scoped = *ui.read(&ui.state(self.0.expect("st")).scoped);
        ui.build().column().gap(8.0).show(|ui| {
            ui.build().surface(Elevation::Deck).show(|ui| {
                ui.add(Spacer::square(10.0));
            });
            ui.build().surface(Elevation::Bay).show(|ui| {
                ui.add(Spacer::square(10.0));
            });
            ui.build().surface(Elevation::Raised).show(|ui| {
                ui.add(Divider::horizontal());
                ui.add(Button::new(()));
            });
            ui.build().surface(Elevation::Float).show(|ui| {
                ui.add(Spacer::square(10.0));
            });
            if let Some(look) = scoped {
                ui.look(look, |ui| {
                    ui.build().surface(Elevation::Raised).show(|ui| {
                        ui.add(Spacer::square(10.0));
                    });
                });
            }
        });
    }
}

#[test]
fn surface_feel_and_scheme_switches_visit_only_affected_lanes() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let st = lease.insert_state(|cx| MixedModel {
            scoped: cx.local(None),
        });
        let themes = THEME.install(&mut lease);
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(MixedBoard(Some(st))));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    delta.reset();

    // Paint-only feel override on Part::Raised repaints ONLY the 1 Raised surface.
    let sharp = themes.add_feel(&mut phases.lease(), &SHARP_FEEL);
    assert!(themes.set_feel(&mut phases.lease(), sharp));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(
        lanes(phases.visits().since(before)),
        [0, 0, 0, 1],
        "only Raised repaints; Deck/Bay/Float/Divider/Spacer/Button stay untouched"
    );

    // Layout-changing feel override on Part::Bay runs Measure+Place without Build.
    let wide_bay = themes.add_feel(&mut phases.lease(), &WIDE_BAY_FEEL);
    assert!(themes.set_feel(&mut phases.lease(), wide_bay));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let v = phases.visits().since(before);
    assert_eq!(v.lane(BUILD), 0, "feel switch never runs Build");
    assert!(v.lane(MEASURE) >= 1 && v.lane(PLACE) >= 1);
    let bay = nodes_of::<SurfaceBody>(&phases)[1];
    let bay_child = phases
        .nodes()
        .children(bay)
        .expect("mounted")
        .iter()
        .next()
        .expect("spacer");
    assert_eq!(
        phases.rect(bay_child).expect("rect")[..2],
        [16.0, 16.0],
        "Bay child moved to new feel insets"
    );

    // Scheme switch runs ZERO lanes.
    let slate = themes.add_scheme(&mut phases.lease(), SLATE);
    assert!(themes.set_scheme(&mut phases.lease(), slate));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    assert!(!delta.palette_writes().is_empty());
    delta.reset();
    assert_eq!(lanes(phases.visits().since(before)), [0, 0, 0, 0]);

    // Scoped fixed_chrome + scoped feel on a Surface subtree.
    let (fixed_block, scoped_look) = {
        let mut lease = phases.lease();
        let fixed_block = themes
            .fixed_chrome(&mut lease, SchemeId::INSTALLED)
            .expect("fixed block");
        let scope = themes.add_scope(&mut lease, Some(sharp));
        (fixed_block, scope.with_chrome(fixed_block))
    };
    phases
        .lease()
        .update(st, |m, marks| m.scoped.set(marks, Some(scoped_look)));
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    let scoped_surface = *nodes_of::<SurfaceBody>(&phases).last().expect("scoped");
    let sq = quads_of(&delta, scoped_surface);
    assert_eq!(
        sq.last().expect("face").radii_f32(),
        [3.0; 4],
        "scoped feel"
    );
    let Some(Paint::Palette { slot, .. }) = sq.last().expect("face").fill_paint() else {
        panic!("expected palette slot");
    };
    assert!(
        (fixed_block.base()..fixed_block.base() + CHROME_TOKENS as u16).contains(&slot),
        "scoped surface uses fixed chrome block: slot {slot}, base {}",
        fixed_block.base()
    );
}

// ---------------------------------------------------------------------------
// 4. ui.grid (GridLayout / Tracks)
// ---------------------------------------------------------------------------

const GRID_TEST_COLS: &[Track] = &[
    Track::Fixed(50.0),
    Track::Auto,
    Track::Fraction(1),
    Track::Fraction(2),
];

const GRID_CELL_SIZES: [(f32, f32); 6] = [
    (20.0, 12.0),
    (35.0, 18.0),
    (10.0, 10.0),
    (15.0, 14.0),
    (40.0, 16.0),
    (25.0, 11.0),
];

kui_core::state! {
    struct GridModel {
        tick: Local<u64>,
        gap: Local<f32>,
        shared: Local<Option<ByPtr<Arc<[Track]>>>>,
        empty: Local<bool>,
    }
}

#[derive(PartialEq)]
struct GridScreen(Option<StateId<GridModel>>);

impl Component for GridScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let model = ui.state(self.0.expect("st"));
        let _ = *ui.read(&model.tick);
        let gap = *ui.read(&model.gap);
        let empty = *ui.read(&model.empty);
        let tracks = if empty {
            Tracks::Static(&[])
        } else if let Some(shared) = ui.read(&model.shared) {
            Tracks::Shared(shared.share())
        } else {
            Tracks::Static(GRID_TEST_COLS)
        };
        ui.build().sized(SizedBox::width(300.0)).show(|ui| {
            ui.build().grid(tracks).gap(gap).show(|ui| {
                if !empty {
                    for (i, (w, h)) in GRID_CELL_SIZES.into_iter().enumerate() {
                        ui.add(Spacer::fixed(Size::new(w, h)).key(i as u64));
                    }
                }
            });
        });
    }
}

fn core_grid_reference(scale: f32) -> (Phases, Vec<NodeId>) {
    struct FixedBox(Size);
    impl Body for FixedBox {
        fn measure(
            &self,
            _rd: &Rd<'_, lane::Measure>,
            cx: &mut kui_core::phase::MeasureCx<'_>,
        ) -> Size {
            cx.constraints().constrain(self.0)
        }
    }
    let mut core = Phases::new(Config::default(), || {}, ());
    core.set_viewport((400.0 * scale) as u32, (400.0 * scale) as u32, scale);
    let cells = {
        let mut lease = core.lease();
        let root = lease.root();
        let sized = lease
            .mount(
                Some(root),
                kui_core::slots::At::End,
                kui_core::node::MountSpec::new(kui_core::node::NodeKind::new(0)),
                SizedBox::width(300.0),
            )
            .expect("sized");
        let grid = lease
            .mount(
                Some(sized),
                kui_core::slots::At::End,
                kui_core::node::MountSpec::new(kui_core::node::NodeKind::new(0)),
                Grid::new(GRID_TEST_COLS.to_vec(), 6.0),
            )
            .expect("grid");
        GRID_CELL_SIZES
            .into_iter()
            .map(|(cw, ch)| {
                lease
                    .mount(
                        Some(grid),
                        kui_core::slots::At::End,
                        kui_core::node::MountSpec::new(kui_core::node::NodeKind::new(0)),
                        FixedBox(Size::new(cw, ch)),
                    )
                    .expect("cell")
            })
            .collect()
    };
    let mut delta = FrameDelta::with_capacity(DELTA);
    core.frame(false, &mut delta);
    delta.reset();
    (core, cells)
}

#[test]
fn grid_adapter_matches_core_grid_visits_shared_tracks_and_empty_guard() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport((400.0 * scale) as u32, (400.0 * scale) as u32, scale);
        let st = unrooted.lease().insert_state(|cx| GridModel {
            tick: cx.local(0),
            gap: cx.local(6.0),
            shared: cx.local(None),
            empty: cx.local(false),
        });
        let mut w = unrooted.root(Root::new(GridScreen(Some(st))));
        let mut delta = FrameDelta::with_capacity(DELTA);
        w.frame(false, &mut delta);
        delta.reset();

        let (core, core_cells) = core_grid_reference(scale);
        let ui_cells = nodes_of::<SpacerBody>(&w);
        assert_eq!(ui_cells.len(), core_cells.len());
        for (u, c) in ui_cells.iter().zip(&core_cells) {
            assert_eq!(
                bounds(&w, *u),
                bounds(&core, *c),
                "scale {scale}: ui.grid matches kui_core::layout::Grid bit-for-bit"
            );
        }

        // Equal rebuild runs Build only (0 Measure, 0 Place).
        w.lease()
            .update(st, |m, marks| m.tick.edit(marks, |t| *t += 1));
        let before = w.visits();
        w.frame(false, &mut delta);
        delta.reset();
        assert_eq!(lanes(w.visits().since(before)), [1, 0, 0, 0]);

        // Gap change shrinks the 2 Fraction columns (cells 2 & 3) and grows Grid
        // height (Grid + SizedBox + Root), leaving the 4 Fixed/Auto cells unvisited:
        // 1 Build, 5 Measures (Grid+SizedBox+Root + 2 Fraction cells), 5 Places, 0 Paint.
        w.lease().update(st, |m, marks| m.gap.set(marks, 12.0));
        let before = w.visits();
        w.frame(false, &mut delta);
        delta.reset();
        let v = w.visits().since(before);
        assert_eq!(
            lanes(v),
            [1, 5, 5, 0],
            "gap change: 1 Build, 5 Measures (Grid+SizedBox+Root+2 Fr cells, 0 Fixed/Auto cells), 5 Places, 0 Paint"
        );
        assert!(bounds(&w, ui_cells[4])[1] > bounds(&core, core_cells[4])[1]);

        // Shared Tracks via ByPtr<Arc<[Track]>>.
        let shared: ByPtr<Arc<[Track]>> =
            ByPtr::new(Arc::from([Track::Fixed(100.0), Track::Fixed(100.0)]));
        w.lease()
            .update(st, |m, marks| m.shared.set(marks, Some(shared.share())));
        w.frame(false, &mut delta);
        delta.reset();
        assert_eq!(bounds(&w, ui_cells[0])[2], 100.0);
        assert_eq!(bounds(&w, ui_cells[1])[0], 112.0);
        assert_eq!(bounds(&w, ui_cells[1])[2], 212.0);

        // Equal rebuild with Tracks::Shared runs 0 Measure, 0 Place.
        w.lease()
            .update(st, |m, marks| m.tick.edit(marks, |t| *t += 1));
        let before = w.visits();
        w.frame(false, &mut delta);
        delta.reset();
        assert_eq!(lanes(w.visits().since(before)), [1, 0, 0, 0]);

        // Empty columns with no children measures to Size::ZERO cleanly.
        w.lease().update(st, |m, marks| m.empty.set(marks, true));
        w.frame(false, &mut delta);
        delta.reset();
        let root_child = w
            .nodes()
            .children(w.root())
            .expect("root")
            .iter()
            .next()
            .expect("sized");
        let grid_node = w
            .nodes()
            .children(root_child)
            .expect("sized")
            .iter()
            .next()
            .expect("grid");
        assert_eq!(w.rect(grid_node).unwrap(), [0.0, 0.0, 300.0, 0.0]);
    }
}

#[test]
fn grid_gap_change_in_fixed_box_runs_exactly_one_measure_and_one_place() {
    const FIXED_COLS: &[Track] = &[Track::Fixed(50.0), Track::Fixed(50.0)];
    kui_core::state! {
        struct GapOnly {
            gap: Local<f32>,
        }
    }
    #[derive(PartialEq)]
    struct FixedGrid(Option<StateId<GapOnly>>);
    impl Component for FixedGrid {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            let gap = *ui.read(&ui.state(self.0.expect("st")).gap);
            ui.build()
                .sized(SizedBox::fixed(Size::new(300.0, 120.0)))
                .show(|ui| {
                    ui.build().grid(FIXED_COLS).gap(gap).show(|ui| {
                        for (i, (w, h)) in GRID_CELL_SIZES.into_iter().enumerate() {
                            ui.add(Spacer::fixed(Size::new(w, h)).key(i as u64));
                        }
                    });
                });
        }
    }
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let st = unrooted
        .lease()
        .insert_state(|cx| GapOnly { gap: cx.local(4.0) });
    let mut w = unrooted.root(Root::new(FixedGrid(Some(st))));
    let mut delta = FrameDelta::with_capacity(DELTA);
    w.frame(false, &mut delta);
    delta.reset();

    w.lease().update(st, |m, marks| m.gap.set(marks, 10.0));
    let before = w.visits();
    w.frame(false, &mut delta);
    let v = w.visits().since(before);
    assert_eq!(
        lanes(v),
        [1, 1, 1, 0],
        "fixed-box gap change must run exactly 1 Build, 1 Measure, 1 Place, 0 Paint"
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "GridLayout with empty columns must not have children")]
fn grid_empty_columns_with_children_trips_debug_assert() {
    #[derive(PartialEq)]
    struct BadGrid;
    impl Component for BadGrid {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            ui.build().grid(&[][..]).show(|ui| {
                ui.add(Spacer::square(10.0));
            });
        }
    }
    let mut w = Phases::new(Config::default(), || {}, Root::new(BadGrid));
    w.set_viewport(200, 200, 1.0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    w.frame(false, &mut delta);
}

#[test]
fn thin_divider_snaps_measured_thickness_to_drawn_pixel_floor() {
    #[derive(PartialEq)]
    struct ThinDiv;
    impl Component for ThinDiv {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            ui.build().column().show(|ui| {
                ui.add(Divider::horizontal().thickness(0.25));
                ui.add(Spacer::height(10.0));
            });
        }
    }
    for scale in [1.0_f32, 2.0_f32] {
        let mut w = Phases::new(Config::default(), || {}, Root::new(ThinDiv));
        w.set_viewport((200.0 * scale) as u32, (200.0 * scale) as u32, scale);
        {
            let mut lease = w.lease();
            let themes = THEME.install(&mut lease);
            assert!(Root::<ThinDiv>::set_look(&mut lease, themes.look()));
        }
        let mut delta = FrameDelta::with_capacity(DELTA);
        w.frame(false, &mut delta);
        let div = nodes_of::<DividerBody>(&w)[0];
        let spc = nodes_of::<SpacerBody>(&w)[0];
        let expected_h = 1.0 / scale;
        assert_eq!(
            w.rect(div).unwrap()[3],
            expected_h,
            "scale {scale}: thin 0.25pt divider must measure 1 device px ({expected_h}pt)"
        );
        assert!(
            w.rect(spc).unwrap()[1] >= expected_h,
            "scale {scale}: next sibling must start at or after snapped divider height"
        );
    }
}

#[test]
fn vertical_divider_in_unbounded_cross_axis_collapses_vs_bounded_control() {
    #[derive(PartialEq)]
    struct VertDivs;
    impl Component for VertDivs {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            ui.build().column().show(|ui| {
                // Unbounded cross height inside column: vertical divider measures 0 tall & draws 0 lines.
                ui.build().row().show(|ui| {
                    ui.add(Spacer::square(20.0));
                    ui.add(Divider::vertical());
                    ui.add(Spacer::square(20.0));
                });
                // Bounded control: row inside fixed height 40pt -> divider measures 40pt & draws 1 line.
                ui.build().sized(SizedBox::height(40.0)).show(|ui| {
                    ui.build().row().show(|ui| {
                        ui.add(Spacer::square(20.0));
                        ui.add(Divider::vertical());
                        ui.add(Spacer::square(20.0));
                    });
                });
            });
        }
    }
    let mut w = Phases::new(Config::default(), || {}, Root::new(VertDivs));
    w.set_viewport(200, 200, 1.0);
    {
        let mut lease = w.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<VertDivs>::set_look(&mut lease, themes.look()));
    }
    let mut delta = FrameDelta::with_capacity(DELTA);
    w.frame(false, &mut delta);
    let divs = nodes_of::<DividerBody>(&w);
    assert_eq!(divs.len(), 2);
    assert_eq!(w.rect(divs[0]).unwrap()[3], 0.0, "unbounded collapses to 0");
    assert_eq!(
        lines_of(&delta, divs[0]).len(),
        0,
        "collapsed divider draws 0 lines"
    );
    assert_eq!(w.rect(divs[1]).unwrap()[3], 40.0, "bounded spans 40pt");
    assert_eq!(
        lines_of(&delta, divs[1]).len(),
        1,
        "bounded vertical divider draws 1 line"
    );
}

// ---------------------------------------------------------------------------
// 5. Record-level no-literal-colour gate (LIT0 / LIT1 / QUAD_AUX_LITERAL)
// ---------------------------------------------------------------------------

#[test]
fn no_literal_colors_in_any_w1a_2a_record_with_controls() {
    #[derive(PartialEq)]
    struct EveryWidget {
        fixed_look: Option<Look>,
    }

    impl Component for EveryWidget {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            static COLS: &[Track] = &[Track::Fixed(140.0), Track::Fraction(1)];
            ui.build().grid(COLS).gap(8.0).show(|ui| {
                for (i, elev) in Elevation::ALL.into_iter().enumerate() {
                    ui.build().surface(elev).key(i as u64).show(|ui| {
                        ui.build().column().gap(4.0).show(|ui| {
                            ui.add(Button::new(()));
                            ui.add(Divider::horizontal());
                            ui.add(Spacer::height(4.0));
                            ui.add(Button::new(()).primary());
                        });
                    });
                }
                ui.build().row().cross(Cross::Stretch).show(|ui| {
                    ui.add(Divider::vertical().token(Token::Seam));
                    ui.add(Spacer::new().flex(1));
                    ui.add(Divider::vertical().token(Token::Accent));
                });
                if let Some(look) = self.fixed_look {
                    ui.look(look, |ui| {
                        ui.build().surface(Elevation::Raised).show(|ui| {
                            ui.add(Divider::horizontal().token(Token::Hairline));
                        });
                    });
                }
            });
        }
    }

    let mut unrooted = Phases::unrooted(
        Config {
            nodes: 256,
            rows: 64,
            ..Config::default()
        },
        || {},
        |_| {},
    );
    unrooted.set_viewport(400, 600, 2.0);
    let (themes, fixed_look) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let fixed = themes
            .fixed_chrome(&mut lease, SchemeId::INSTALLED)
            .expect("fixed chrome");
        let fixed_look = themes.look().with_chrome(fixed);
        (themes, fixed_look)
    };
    let mut phases = unrooted.root(themes.root(EveryWidget {
        fixed_look: Some(fixed_look),
    }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);

    let mut quad_count = 0usize;
    let mut line_count = 0usize;
    for write in delta.segments() {
        for run in delta.runs_of(write) {
            if let Some(quads) = delta.run_records::<QuadRec>(run) {
                for quad in quads {
                    quad_count += 1;
                    assert!(
                        !quad_is_literal(quad),
                        "quad in {:?} carries literal flag: {quad:?}",
                        write.id
                    );
                }
            } else if let Some(lines) = delta.run_records::<LineRec>(run) {
                for line in lines {
                    line_count += 1;
                    assert!(
                        !line_is_literal(line),
                        "line in {:?} carries LIT0: {line:?}",
                        write.id
                    );
                }
            }
        }
    }
    assert!(
        quad_count >= 15,
        "positive control: inspected quads ({quad_count})"
    );
    assert!(
        line_count >= 7,
        "positive control: inspected lines ({line_count})"
    );

    // Planted positive controls: literal QuadRec (LIT0 and LIT1) and literal LineRec (LIT0).
    let lit_quad_fill = QuadRec::new(
        [0.0, 0.0, 10.0, 10.0],
        Paint::Literal(Color::rgb(1, 2, 3)),
        RowIndex::ZERO,
    );
    let lit_quad_border = QuadRec::new([0.0, 0.0, 10.0, 10.0], Paint::slot(1), RowIndex::ZERO)
        .with_border(Paint::Literal(Color::rgb(4, 5, 6)), 1.0);
    let lit_line = LineRec::new(
        [0.0, 0.5],
        [10.0, 0.5],
        1.0,
        Paint::Literal(Color::rgb(7, 8, 9)),
        RowIndex::ZERO,
    );
    assert!(quad_is_literal(&lit_quad_fill), "control: LIT0 on quad");
    assert!(quad_is_literal(&lit_quad_border), "control: LIT1 on quad");
    assert!(line_is_literal(&lit_line), "control: LIT0 on line");
}

// ---------------------------------------------------------------------------
// 6. Incremental == Fresh oracle across edits and theme/feel/scope switches
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct OracleSpec {
    outer_elev: Elevation,
    outer_pad: Option<EdgeInsets>,
    div_axis: Axis,
    div_token: Token,
    div_inset: f32,
    spacer_h: f32,
    spacer_flex: u16,
    grid_gap: f32,
    grid_cols: Vec<Track>,
    use_shared_tracks: bool,
    order: Vec<u64>,
    scheme_idx: usize,
    palette_idx: usize,
    feel_idx: usize,
    scope_feel_idx: Option<usize>,
    use_fixed_chrome: bool,
}

kui_core::state! {
    struct OracleModel {
        spec: Local<OracleSpec>,
        shared_tracks: Local<ByPtr<Arc<[Track]>>>,
        scoped_look: Local<Look>,
    }
}

#[derive(PartialEq)]
struct OracleScreen(Option<StateId<OracleModel>>);

impl Component for OracleScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let model = ui.state(self.0.expect("st"));
        let spec = ui.read(&model.spec);
        let shared = ui.read(&model.shared_tracks);
        let scoped = *ui.read(&model.scoped_look);

        let tracks = if spec.use_shared_tracks {
            Tracks::Shared(shared.share())
        } else {
            static TWO: &[Track] = &[Track::Fixed(90.0), Track::Fraction(1)];
            static THREE: &[Track] = &[Track::Fixed(60.0), Track::Auto, Track::Fraction(1)];
            if spec.grid_cols.len() == 3 {
                Tracks::Static(THREE)
            } else {
                Tracks::Static(TWO)
            }
        };
        ui.build().padding(EdgeInsets::all(24.0)).show(|ui| {
            let mut outer = ui.build().surface(spec.outer_elev);
            if let Some(pad) = spec.outer_pad {
                outer = outer.padding(pad);
            }
            outer.show(|ui| {
                ui.build().column().gap(8.0).show(|ui| {
                    ui.build().grid(tracks).gap(spec.grid_gap).show(|ui| {
                        for &id in &spec.order {
                            let elev = if id % 2 == 0 {
                                Elevation::Bay
                            } else {
                                Elevation::Raised
                            };
                            ui.build().surface(elev).key(id).show(|ui| {
                                ui.add(Button::new(()).finish(if id % 2 == 0 {
                                    Finish::Neutral
                                } else {
                                    Finish::Primary
                                }));
                            });
                        }
                    });
                    let div = match spec.div_axis {
                        Axis::Row => Divider::horizontal(),
                        Axis::Column => Divider::vertical(),
                    }
                    .token(spec.div_token)
                    .inset(spec.div_inset);
                    ui.build()
                        .sized(SizedBox::fixed(Size::new(200.0, 12.0)))
                        .show(|ui| {
                            ui.add(div);
                        });
                    ui.build().sized(SizedBox::width(200.0)).show(|ui| {
                        ui.build().row().main_size(MainSize::Max).show(|ui| {
                            ui.add(Spacer::fixed(Size::new(20.0, spec.spacer_h)));
                            ui.add(Spacer::new().data(if spec.spacer_flex > 0 {
                                ParentData::flex(spec.spacer_flex)
                            } else {
                                ParentData::NONE
                            }));
                            ui.add(Button::new(()));
                        });
                    });
                    ui.look(scoped, |ui| {
                        ui.build().surface(Elevation::Float).show(|ui| {
                            ui.add(Divider::horizontal().token(Token::Accent));
                        });
                    });
                });
            });
        });
    }
}

type ReplayContents = (
    Vec<(u32, u64, u8, u32, Vec<u8>)>,
    Vec<(u32, RowLocal)>,
    Vec<(u32, Vec<PaletteEntry>)>,
);

struct OracleWindow {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<OracleModel>,
    themes: Themes,
    schemes: [SchemeId; 2],
    palettes: [PaletteId; 2],
    feels: [FeelId; 3],
    scope: Look,
    fixed_chrome: kui_widgets::ChromeBlock,
}

impl OracleWindow {
    fn new(spec: &OracleSpec) -> Self {
        let mut unrooted = Phases::unrooted(
            Config {
                nodes: 256,
                rows: 64,
                ..Config::default()
            },
            || {},
            |_| {},
        );
        unrooted.set_viewport(360, 420, 1.0);
        let (st, themes, schemes, palettes, feels, scope, fixed_chrome) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let slate = themes.add_scheme(&mut lease, SLATE);
            let teal = themes.add_palette(&mut lease, TEAL);
            let sharp = themes.add_feel(&mut lease, &SHARP_FEEL);
            let wide_bay = themes.add_feel(&mut lease, &WIDE_BAY_FEEL);
            let schemes = [SchemeId::INSTALLED, slate];
            let palettes = [PaletteId::INSTALLED, teal];
            let feels = [FeelId::INSTALLED, sharp, wide_bay];
            let scope = themes.add_scope(&mut lease, spec.scope_feel_idx.map(|i| feels[i]));
            let fixed_chrome = themes
                .fixed_chrome(&mut lease, SchemeId::INSTALLED)
                .expect("fixed chrome");
            let scoped_look = if spec.use_fixed_chrome {
                scope.with_chrome(fixed_chrome)
            } else {
                scope
            };
            let _ = themes.set_scheme(&mut lease, schemes[spec.scheme_idx]);
            let _ = themes.set_palette(&mut lease, palettes[spec.palette_idx]);
            let _ = themes.set_feel(&mut lease, feels[spec.feel_idx]);
            let st = lease.insert_state(|cx| OracleModel {
                spec: cx.local(spec.clone()),
                shared_tracks: cx.local(ByPtr::new(Arc::from(spec.grid_cols.clone()))),
                scoped_look: cx.local(scoped_look),
            });
            (st, themes, schemes, palettes, feels, scope, fixed_chrome)
        };
        let phases = unrooted.root(themes.root(OracleScreen(Some(st))));
        let mut w = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            themes,
            schemes,
            palettes,
            feels,
            scope,
            fixed_chrome,
        };
        w.frame();
        w
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    fn apply(&mut self, spec: &OracleSpec) {
        let scoped_look = if spec.use_fixed_chrome {
            self.scope.with_chrome(self.fixed_chrome)
        } else {
            self.scope
        };
        {
            let mut lease = self.phases.lease();
            let _ = self
                .themes
                .set_scheme(&mut lease, self.schemes[spec.scheme_idx]);
            let _ = self
                .themes
                .set_palette(&mut lease, self.palettes[spec.palette_idx]);
            let _ = self.themes.set_feel(&mut lease, self.feels[spec.feel_idx]);
            let _ = self.themes.set_scope_feel(
                &mut lease,
                self.scope,
                spec.scope_feel_idx.map(|i| self.feels[i]),
            );
            let shared = ByPtr::new(Arc::from(spec.grid_cols.clone()));
            lease.update(self.st, |m, marks| {
                m.spec.set(marks, spec.clone());
                m.shared_tracks.set(marks, shared);
                m.scoped_look.set(marks, scoped_look);
            });
        }
        self.frame();
    }

    fn shape(&self) -> Vec<(usize, [f32; 4], NodeFlags, RecordReserve, usize)> {
        let nodes = self.phases.nodes();
        let mut out = Vec::new();
        let mut stack = vec![(self.phases.root(), 0usize)];
        while let Some((node, depth)) = stack.pop() {
            let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
            let at = nodes.node(node).expect("mounted");
            let rect = self.phases.rect(node).expect("laid out");
            out.push((depth, rect, at.flags(), at.reserve(), children.len()));
            stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
        }
        out
    }

    fn totals(&self) -> (usize, ReserveTotals, u32) {
        let nodes = self.phases.nodes();
        (nodes.len(), nodes.reserve_totals(), nodes.live_rows())
    }

    fn replay_and_pixels(&mut self) -> (ReplayContents, Vec<u8>) {
        let mut delta = FrameDelta::with_capacity(DELTA);
        self.phases.frame(true, &mut delta);
        let resolved_rows = resolve_rows(delta.rows());
        let mut segs: Vec<_> = delta
            .segments()
            .iter()
            .map(|w| {
                // Canonicalize each record's opaque row handle into its resolved
                // affine/opacity bytes so recycled row IDs after remove+insert
                // compare equal whenever resolved geometry and paint match.
                let mut canonical = Vec::new();
                let push_row = |buf: &mut Vec<u8>, idx: u32| {
                    let row = resolved_rows
                        .get(idx as usize)
                        .copied()
                        .unwrap_or(RowResolved::IDENTITY);
                    for col in row.affine {
                        for v in col {
                            buf.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                    buf.extend_from_slice(&row.opacity.to_le_bytes());
                };
                for r in delta.runs_of(w) {
                    if let Some(quads) = delta.run_records::<QuadRec>(r) {
                        for &q in quads {
                            for v in q.rect {
                                canonical.extend_from_slice(&v.to_le_bytes());
                            }
                            for v in q.radii_f32() {
                                canonical.extend_from_slice(&v.to_le_bytes());
                            }
                            canonical.extend_from_slice(&q.fill().bits().to_le_bytes());
                            canonical.extend_from_slice(&q.border().bits().to_le_bytes());
                            canonical.extend_from_slice(&q.border_bits.to_le_bytes());
                            canonical.extend_from_slice(&q.aux.to_le_bytes());
                            canonical.extend_from_slice(&q.flags().to_le_bytes());
                            push_row(&mut canonical, kui_records::Record::row(&q));
                        }
                    } else if let Some(lines) = delta.run_records::<LineRec>(r) {
                        for &l in lines {
                            canonical.extend_from_slice(&format!("{l:?}").into_bytes());
                            push_row(&mut canonical, kui_records::Record::row(&l));
                        }
                    } else {
                        canonical.extend_from_slice(delta.run_bytes(r));
                    }
                }
                (w.order_key, w.layer as u8, canonical)
            })
            .collect();
        segs.sort_by_key(|s| (s.1, s.0));
        // Normalize order keys to rank order since live node IDs/order keys can
        // differ after remove+insert while paint order and resolved records match.
        let normalized = segs
            .into_iter()
            .enumerate()
            .map(|(rank, (_, layer, bytes))| (rank as u32, 0u64, layer, 0u32, bytes))
            .collect();
        let palette = delta
            .palette_writes()
            .iter()
            .map(|w| (w.first, delta.palette_entries(w).to_vec()))
            .collect();
        let clear = self.themes.layer_background(&self.phases.lease());
        let img = rasterize(&delta, 360, 420, clear);
        (
            (normalized, Vec::new(), palette),
            img.image().as_raw().clone(),
        )
    }
}

type OracleStep = (&'static str, Box<dyn FnOnce(&mut OracleSpec)>);

fn oracle_steps() -> Vec<OracleStep> {
    vec![
        (
            "outer elevation -> Float",
            Box::new(|s| s.outer_elev = Elevation::Float),
        ),
        (
            "outer custom padding + Bay",
            Box::new(|s| {
                s.outer_elev = Elevation::Bay;
                s.outer_pad = Some(EdgeInsets::all(16.0));
            }),
        ),
        (
            "divider token + inset",
            Box::new(|s| {
                s.div_token = Token::Accent;
                s.div_inset = 16.0;
            }),
        ),
        ("divider vertical", Box::new(|s| s.div_axis = Axis::Column)),
        (
            "spacer height + unflex",
            Box::new(|s| {
                s.spacer_h = 18.0;
                s.spacer_flex = 0;
            }),
        ),
        (
            "grid gap + 3 columns static",
            Box::new(|s| {
                s.grid_gap = 10.0;
                s.grid_cols = vec![Track::Fixed(60.0), Track::Auto, Track::Fraction(1)];
            }),
        ),
        (
            "grid shared tracks + reorder kids",
            Box::new(|s| {
                s.use_shared_tracks = true;
                s.grid_cols = vec![Track::Fixed(80.0), Track::Fraction(1)];
                s.order = vec![4, 2, 1, 3];
            }),
        ),
        (
            "remove + insert child",
            Box::new(|s| s.order = vec![2, 5, 3]),
        ),
        ("scheme -> SLATE", Box::new(|s| s.scheme_idx = 1)),
        ("palette -> TEAL", Box::new(|s| s.palette_idx = 1)),
        ("feel -> SHARP_FEEL", Box::new(|s| s.feel_idx = 1)),
        (
            "feel -> WIDE_BAY_FEEL (layout change)",
            Box::new(|s| s.feel_idx = 2),
        ),
        (
            "scoped feel + fixed chrome",
            Box::new(|s| {
                s.scope_feel_idx = Some(1);
                s.use_fixed_chrome = true;
            }),
        ),
        (
            "outer elevation -> Deck + restore scheme/feel",
            Box::new(|s| {
                s.outer_elev = Elevation::Deck;
                s.outer_pad = None;
                s.scheme_idx = 0;
                s.feel_idx = 0;
            }),
        ),
    ]
}

#[test]
fn incremental_equals_fresh_across_layout_chrome_and_theme_switches() {
    let mut spec = OracleSpec {
        outer_elev: Elevation::Raised,
        outer_pad: None,
        div_axis: Axis::Row,
        div_token: Token::Hairline,
        div_inset: 0.0,
        spacer_h: 8.0,
        spacer_flex: 1,
        grid_gap: 6.0,
        grid_cols: vec![Track::Fixed(90.0), Track::Fraction(1)],
        use_shared_tracks: false,
        order: vec![1, 2, 3, 4],
        scheme_idx: 0,
        palette_idx: 0,
        feel_idx: 0,
        scope_feel_idx: None,
        use_fixed_chrome: false,
    };

    let mut live = OracleWindow::new(&spec);
    let mut distinct_frames = 0usize;
    let mut prev_pixels = live.replay_and_pixels().1;

    for (label, mutate) in oracle_steps() {
        mutate(&mut spec);
        live.apply(&spec);
        let mut fresh = OracleWindow::new(&spec);

        assert_eq!(
            (live.shape(), live.totals()),
            (fresh.shape(), fresh.totals()),
            "step '{label}': incremental tree/layout/totals differ from fresh"
        );
        let (live_contents, live_px) = live.replay_and_pixels();
        let (fresh_contents, fresh_px) = fresh.replay_and_pixels();
        assert_eq!(
            live_contents, fresh_contents,
            "step '{label}': incremental replay contents differ from fresh"
        );
        assert_eq!(
            live_px, fresh_px,
            "step '{label}': incremental pixels differ from fresh"
        );
        if live_px != prev_pixels {
            distinct_frames += 1;
            prev_pixels = live_px;
        }
    }
    assert!(
        distinct_frames >= 8,
        "positive control: edits & switches changed rendered pixels ({distinct_frames} distinct frames)"
    );
}
