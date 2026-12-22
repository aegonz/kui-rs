//! Verification tests for `kui-theme-trough` (WT2):
//! - Ceramic Field & Machined Dark chrome + all 5 dual-row dark/light accent
//!   palettes obey every [`Token::is_opaque`] opacity class and premultiplied
//!   invariants.
//! - Parity against `kui-theme-rubber`'s `DARK_TITANIUM` and `PERSIMMON`.
//! - Dual-row polarity flip: switching `CERAMIC_FIELD <-> MACHINED_DARK` via a
//!   single `set_scheme` automatically switches accent tokens and inks.
//! - `CLOUD` dark Primary hover visibility (distinct hover face and dark rim).
//! - Prototype sRGB color-mix values and rim-over-face alpha solving.
//! - CNC [`TROUGH`] caps (`fits()`), bordered Positive/Negative finishes,
//!   machined radii, flush `Part::FIELD_RING`, and scroll metrics distinct from
//!   Soft Rubber and `probe::FEEL`.
//! - Zero literal colours (`Paint::Literal` / `QUAD_AUX_LITERAL`) across all
//!   parts, finishes, and states.
//! - CPU pixel oracle renders (`kui-oracle`) at `1x`, `2x`, and `1.5x`
//!   fractional scales pinning Neutral, Primary, Positive, and Negative center
//!   pixels to their token sRGB values.
//! - `incremental == fresh` across scheme, palette, feel, and scoped switches
//!   with exact `Paint` counts.

use kui_core::cells::Local;
use kui_core::layout::{Axis, EdgeInsets, Size, SizedBox};
use kui_core::node::{MountSpec, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{BUILD, Body, Config, PAINT, PaintCx, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_oracle::{Item, OracleFrame, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, FrameDelta, KindId, Paint, PaletteEntry, QuadRec, RowLocal,
    RowResolved, RowWrite, flags,
};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON as RUBBER_PERSIMMON, RUBBER};
use kui_theme_trough::{
    CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PERSIMMON, PLUM, THEME_DARK, THEME_LIGHT,
    TROUGH, TROUGH_SCROLL_METRICS,
};
use kui_widgets::feel::{Fill, Layer, Press};
use kui_widgets::panels;
use kui_widgets::theme::{ALL, CHROME_TOKENS, Srgb};
use kui_widgets::{
    Button, Component, Elevation, Feel, FeelId, Finish, Lay, Look, Palette, PaletteId, Part,
    PartDraw, Position, Scheme, SchemeId, State, Theme, Themes, Token, Tone, Ui, Widget,
    WidgetProps, notice_ink, paint_part, probe,
};

/// Every part the feel styles: catalog 0's, then the panels catalog's
/// (registered with each window here). The parts it leaves to their
/// fallbacks (the generic set, for now) are not its recipes; the coverage
/// test below lists them.
fn every_part() -> Vec<Part> {
    Part::ALL
        .iter()
        .copied()
        .chain(panels::CATALOG.iter())
        .filter(|&part| TROUGH.styles(part))
        .collect()
}

const ALL_PALETTES: [Palette; 5] = [PERSIMMON, GLACIER, PLUM, CLOUD, CYAN];

fn near_rgb(got: [u8; 4], want: [u8; 3], tol: u8) -> bool {
    got[3] == 255 && (0..3).all(|c| got[c].abs_diff(want[c]) <= tol)
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round() as u8
}

/// Expected sRGB `[r, g, b]` at vertical fraction `t` along an opaque 180-degree
/// linear gradient interpolated in linear light (matching `kui-oracle` / `quad.wgsl`).
fn gradient_rgb(hi: PaletteEntry, lo: PaletteEntry, t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    [
        linear_to_srgb_u8(hi.rgba[0] * inv + lo.rgba[0] * t),
        linear_to_srgb_u8(hi.rgba[1] * inv + lo.rgba[1] * t),
        linear_to_srgb_u8(hi.rgba[2] * inv + lo.rgba[2] * t),
    ]
}

#[test]
fn opaque_tokens_and_palettes_respect_opacity_classes() {
    const {
        assert!(!CERAMIC_FIELD.is_dark(), "Ceramic Field is a light scheme");
        assert!(MACHINED_DARK.is_dark(), "Machined Dark is a dark scheme");
    }

    // R9: shared dark scheme and Persimmon palette stay in exact lockstep with
    // `kui-theme-rubber` despite zero normal crate dependency.
    assert_eq!(MACHINED_DARK, DARK_TITANIUM.derive("Machined Dark"));
    assert_eq!(PERSIMMON, RUBBER_PERSIMMON);

    for scheme in [CERAMIC_FIELD, MACHINED_DARK, DARK_TITANIUM] {
        let chrome = scheme.entries();
        for palette in ALL_PALETTES {
            let accent = palette.entries(&scheme);
            for token in ALL {
                let entry = if token.is_accent() {
                    accent[token as usize - CHROME_TOKENS]
                } else {
                    chrome[token as usize]
                };
                assert_eq!(
                    entry.rgba[3] == 1.0,
                    token.is_opaque(),
                    "{} + {} token {token:?}: {entry:?}",
                    scheme.name,
                    palette.name,
                );
                assert!(
                    entry
                        .rgba
                        .iter()
                        .all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
                    "{} + {} token {token:?}: non-finite/out-of-range {entry:?}",
                    scheme.name,
                    palette.name,
                );
                for c in &entry.rgba[..3] {
                    assert!(
                        *c <= entry.rgba[3] + 1e-6,
                        "{} + {} token {token:?} is not premultiplied: {entry:?}",
                        scheme.name,
                        palette.name,
                    );
                }
            }
        }
    }

    // Ceramic Field background must be strictly brighter than dark schemes.
    let light_bg = CERAMIC_FIELD.layer_background();
    let dark_bg = MACHINED_DARK.layer_background();
    let rubber_bg = DARK_TITANIUM.layer_background();
    assert!(light_bg.r > 220 && light_bg.g > 220 && light_bg.b > 210);
    assert!(dark_bg.r < 30 && dark_bg.g < 30 && dark_bg.b < 35);
    assert_eq!(dark_bg, rubber_bg);
}

#[test]
fn ceramic_field_mixes_and_dual_row_palettes_match_prototype() {
    // Prototype line 39: --kui-bg: #eae7e0; --kui-bay: #f7f6f2; --kui-text-strong: #14161c.
    assert_eq!(
        CERAMIC_FIELD.value(Token::Bg).unwrap().rgb,
        [0xea, 0xe7, 0xe0]
    );
    assert_eq!(
        CERAMIC_FIELD.value(Token::Bay).unwrap().rgb,
        [0xf7, 0xf6, 0xf2]
    );
    assert_eq!(
        CERAMIC_FIELD.value(Token::TextStrong).unwrap().rgb,
        [0x14, 0x16, 0x1c]
    );
    // Prototype line 1235: color-mix(in srgb, #0b8a55 13%, #f5f3ee) = (215, 229, 218).
    assert_eq!(
        CERAMIC_FIELD.value(Token::PositiveHi).unwrap().rgb,
        [215, 229, 218]
    );
    // Prototype line 1247: color-mix(in srgb, #d93829 10%, #f5f3ee) = (242, 224, 218).
    assert_eq!(
        CERAMIC_FIELD.value(Token::NegativeHi).unwrap().rgb,
        [242, 224, 218]
    );
    // Prototype line 1243 & 1255: light Smoked inks are deep forest/crimson.
    assert_eq!(
        CERAMIC_FIELD.value(Token::PositiveInk).unwrap().rgb,
        [0x06, 0x5f, 0x3a]
    );
    assert_eq!(
        CERAMIC_FIELD.value(Token::NegativeInk).unwrap().rgb,
        [0x99, 0x1b, 0x1b]
    );
    // Light rows flip inks to white (or ceramic #f7f6f2 for Cloud).
    for pal in [PERSIMMON, GLACIER, PLUM, CYAN] {
        let block = pal.block(&CERAMIC_FIELD);
        assert_eq!(
            block[Token::AccentInk as usize - CHROME_TOKENS].rgb,
            [0xff, 0xff, 0xff],
            "{} light ink",
            pal.name
        );
    }
    assert_eq!(
        CLOUD.block(&CERAMIC_FIELD)[Token::AccentInk as usize - CHROME_TOKENS].rgb,
        [0xf7, 0xf6, 0xf2]
    );
    // Dark rows select deep dark inks over saturated/light accents, and differ
    // from their light rows on every palette.
    for pal in ALL_PALETTES {
        let dark = pal.block(&MACHINED_DARK);
        let light = pal.block(&CERAMIC_FIELD);
        assert_ne!(
            dark[Token::Accent as usize - CHROME_TOKENS],
            light[Token::Accent as usize - CHROME_TOKENS],
            "{} dark and light Accent must differ",
            pal.name
        );
        let ink = dark[Token::AccentInk as usize - CHROME_TOKENS].rgb;
        assert!(
            ink[0] < 40 && ink[1] < 40 && ink[2] < 45,
            "{} dark ink should be dark: {ink:?}",
            pal.name
        );
    }
    // Primary rims solved cleanly against light-scheme accent faces (tight bounds).
    let accent = PERSIMMON.entries(&CERAMIC_FIELD);
    let rim = accent[Token::PrimaryRim as usize - CHROME_TOKENS].rgba[3];
    let press = accent[Token::PrimaryRimPress as usize - CHROME_TOKENS].rgba[3];
    assert!((0.14..0.20).contains(&rim), "light primary rim: {rim}");
    assert!(
        (0.53..0.60).contains(&press),
        "light primary press: {press}"
    );
}

#[test]
fn cloud_dark_primary_hover_contrasts_visibly_in_tokens_and_pixels() {
    let dark = CLOUD.block(&MACHINED_DARK);
    let idle_face = dark[Token::AccentHi as usize - CHROME_TOKENS];
    let hover_face = dark[Token::PrimaryHovHi as usize - CHROME_TOKENS];
    let idle_rim = dark[Token::PrimaryRim as usize - CHROME_TOKENS];
    let hover_rim = dark[Token::PrimaryRimHover as usize - CHROME_TOKENS];
    assert_ne!(
        idle_face, hover_face,
        "Cloud dark Primary hover face must not clamp to idle #ffffff"
    );
    assert_ne!(
        idle_rim, hover_rim,
        "Cloud dark Primary hover rim must differ from idle rim"
    );

    let cloud_dark = Theme::new(MACHINED_DARK, CLOUD, &TROUGH);
    let swatches = [
        Swatch {
            part: Part::KEY,
            finish: Finish::Primary,
            state: State::Idle,
            ring: false,
        },
        Swatch {
            part: Part::KEY,
            finish: Finish::Primary,
            state: State::Hover,
            ring: false,
        },
    ];
    let (_, frame) = render_swatches(&cloud_dark, &swatches, 1.0);
    let accent_entries = CLOUD.entries(&MACHINED_DARK);
    let cx = (PAD + BOX_W * 0.5).floor() as u32;
    let cy_idle = (PAD + BOX_H * 0.5).floor() as u32;
    let cy_hover = (PAD + (BOX_H + PAD) + BOX_H * 0.5).floor() as u32;
    let px_idle = frame.image().get_pixel(cx, cy_idle).0;
    let px_hover = frame.image().get_pixel(cx, cy_hover).0;
    let t_idle = (cy_idle as f32 + 0.5 - PAD) / BOX_H;
    let t_hover = (cy_hover as f32 + 0.5 - (PAD + BOX_H + PAD)) / BOX_H;
    let want_idle = gradient_rgb(
        accent_entries[Token::AccentHi as usize - CHROME_TOKENS],
        accent_entries[Token::AccentLo as usize - CHROME_TOKENS],
        t_idle,
    );
    let want_hover = gradient_rgb(
        accent_entries[Token::PrimaryHovHi as usize - CHROME_TOKENS],
        accent_entries[Token::PrimaryHovLo as usize - CHROME_TOKENS],
        t_hover,
    );
    assert!(
        near_rgb(px_idle, want_idle, 2),
        "Cloud idle Primary pixel {px_idle:?} vs {want_idle:?}"
    );
    assert!(
        near_rgb(px_hover, want_hover, 2),
        "Cloud hover Primary pixel {px_hover:?} vs {want_hover:?}"
    );
    assert_ne!(
        px_idle, px_hover,
        "Cloud dark Primary Idle vs Hover must render distinct pixels"
    );
}

#[test]
fn trough_fits_exposes_machined_recipes_and_differs_from_rubber_and_probe() {
    assert!(TROUGH.fits());
    assert_eq!(TROUGH.scroll_metrics(), TROUGH_SCROLL_METRICS);
    assert_ne!(
        TROUGH.scroll_metrics(),
        kui_theme_rubber::RUBBER_SCROLL_METRICS
    );

    assert_eq!(THEME_LIGHT.scheme(), CERAMIC_FIELD);
    assert_eq!(THEME_LIGHT.palette(), PERSIMMON);
    assert!(std::ptr::eq(THEME_LIGHT.feel(), &raw const TROUGH));
    assert_eq!(
        THEME_LIGHT.layer_background(),
        CERAMIC_FIELD.layer_background()
    );

    assert_eq!(THEME_DARK.scheme(), MACHINED_DARK);
    assert_eq!(THEME_DARK.palette(), GLACIER);
    assert!(std::ptr::eq(THEME_DARK.feel(), &raw const TROUGH));
    assert_eq!(
        THEME_DARK.layer_background(),
        MACHINED_DARK.layer_background()
    );

    // CNC Trough neutral key: 10 pt radius, hairline border, 0.5 pt vertical press.
    let key = TROUGH.recipe(Part::KEY, Finish::Neutral);
    assert_eq!(key.radius.radii().top_left, 10.0);
    assert_eq!(key.border_w, 1.0);
    assert_eq!(key.look(State::Idle).border, Token::Hairline);
    assert_eq!(key.look(State::Hover).border, Token::RaiseRimHover);
    assert_eq!(key.look(State::Pressed).border, Token::Hairline);
    assert_eq!(key.look(State::Selected).border, Token::AccentRing);
    assert_eq!(key.look(State::Selected).ink, Token::Accent);
    assert_eq!(
        key.press,
        Press {
            scale: 1.0,
            dy: 0.5
        }
    );
    for finish in Finish::ALL {
        let r = TROUGH.recipe(Part::KEY, finish);
        assert_eq!(r.motion[kui_widgets::feel::Motion::PressIn as usize].ms, 0);
        let rel = r.motion[kui_widgets::feel::Motion::Release as usize];
        assert!(rel.ms > 0 && rel.ms <= 160, "{finish:?}: rel.ms={}", rel.ms);
        assert_eq!(rel.sweep, kui_widgets::feel::Sweep::Scale);
    }

    // Trough's Positive/Negative keys carry a 1 pt Hairline border (unlike Rubber's Clear).
    for (finish, expected_ink) in [
        (Finish::Positive, Token::PositiveInk),
        (Finish::Negative, Token::NegativeInk),
    ] {
        let r = TROUGH.recipe(Part::KEY, finish);
        assert_eq!(r.radius.radii().top_left, 10.0);
        assert_eq!(r.border_w, 1.0);
        assert_eq!(r.look(State::Idle).border, Token::Hairline);
        assert_eq!(r.look(State::Idle).ink, expected_ink);
        assert_ne!(r, RUBBER.recipe(Part::KEY, finish));
        assert_ne!(r, probe::FEEL.recipe(Part::KEY, finish));
    }

    // Flush machined field ring differs from Soft Rubber's offset field ring.
    assert_ne!(
        TROUGH.recipe(Part::FIELD_RING, Finish::Neutral),
        RUBBER.recipe(Part::FIELD_RING, Finish::Neutral)
    );

    // Derived variants over exported consts stay valid.
    let tinted = CERAMIC_FIELD
        .derive("Warm Ceramic")
        .with(Token::Bg, Srgb::hex(0xf0_ec_e3));
    assert_ne!(tinted.layer_background(), CERAMIC_FIELD.layer_background());
    let custom_pal = GLACIER
        .derive("Deep Glacier")
        .with_light(Token::Accent, Srgb::hex(0x1a_52_99));
    assert_ne!(
        custom_pal.block(&CERAMIC_FIELD)[0],
        GLACIER.block(&CERAMIC_FIELD)[0]
    );
    assert_eq!(
        custom_pal.block(&MACHINED_DARK)[0],
        GLACIER.block(&MACHINED_DARK)[0]
    );
}

// ---------------------------------------------------------------------------
// Headless swatch, oracle rasterization, and incremental-vs-fresh helpers
// ---------------------------------------------------------------------------

const PAD: f32 = 16.0;
const BOX_W: f32 = 64.0;
const BOX_H: f32 = 28.0;
const WIN_W: f32 = BOX_W + 2.0 * PAD;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Swatch {
    part: Part,
    finish: Finish,
    state: State,
    ring: bool,
}

struct SwatchBody;

impl Body for SwatchBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let swatch = rd.widget::<Swatch>();
        let recipe = swatch.look.recipe(rd, swatch.part, swatch.finish);
        let ring = swatch
            .ring
            .then(|| swatch.look.recipe(rd, Part::FOCUS_RING, swatch.finish));
        let size = cx.size();
        let draw = PartDraw::new(recipe, swatch.state, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, swatch.look, draw.ring(ring));
    }
}

impl Widget for Swatch {
    type Body = SwatchBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE
                .records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap()),
            ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> SwatchBody {
        SwatchBody
    }
}

#[derive(PartialEq)]
struct SwatchGrid {
    swatches: Vec<Swatch>,
}

impl Component for SwatchGrid {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(BOX_W, BOX_H));
        ui.padding(EdgeInsets::all(PAD)).show(|ui| {
            ui.column().gap(PAD).show(|ui| {
                for (idx, &swatch) in self.swatches.iter().enumerate() {
                    ui.sized(fixed).key(idx as u64).show(|ui| {
                        ui.add(swatch);
                    });
                }
            });
        });
    }
}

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

fn resolve_rows(writes: &[RowWrite]) -> Vec<RowResolved> {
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
    fn get(i: usize, local: &[Option<RowLocal>], out: &mut [Option<RowResolved>]) -> RowResolved {
        if let Some(done) = out[i] {
            return done;
        }
        let row = local[i].expect("every referenced row is written");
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
                RowResolved::new(
                    [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]],
                    1.0,
                    RowLocal::NO_CLIP,
                    RowResolved::UNCLIPPED_BOX,
                )
            }
        })
        .collect()
}

fn replay_full(phases: &mut Phases) -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 256 << 10,
        segments: 256,
        runs: 512,
        edits: 256,
        ids: 256,
    });
    phases.frame(true, &mut delta);
    delta
}

fn render_delta(
    delta: &FrameDelta,
    clear_scheme: &Scheme,
    logical_w: f32,
    logical_h: f32,
    scale: f32,
) -> OracleFrame {
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
    for write in delta.palette_writes() {
        let entries = delta.palette_entries(write);
        let first = write.first as usize;
        palette[first..first + entries.len()].copy_from_slice(entries);
    }
    let rows = resolve_rows(delta.rows());
    let mut segments: Vec<_> = delta.segments().iter().collect();
    segments.sort_by_key(|w| (w.layer as u8, w.order_key));
    let items: Vec<Item> = segments
        .into_iter()
        .flat_map(|w| delta.runs_of(w).iter())
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .map(|&q| q.into())
        .collect();
    kui_oracle::render(
        &Scene {
            width: (logical_w * scale).ceil() as u32,
            height: (logical_h * scale).ceil() as u32,
            clear: PaletteEntry::from_color(clear_scheme.layer_background()).rgba,
            palette: &palette,
            rows: &rows,
            dashes: &DashEntry::default_table(),
        },
        &items,
    )
}

fn record_swatches(theme: &Theme, swatches: &[Swatch], scale: f32) -> FrameDelta {
    let logical_h = PAD + swatches.len() as f32 * (BOX_H + PAD);
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(
        (WIN_W * scale).ceil() as u32,
        (logical_h * scale).ceil() as u32,
        scale,
    );
    let themes = theme.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(SwatchGrid {
        swatches: swatches.to_vec(),
    }));
    replay_full(&mut phases)
}

fn render_swatches(theme: &Theme, swatches: &[Swatch], scale: f32) -> (FrameDelta, OracleFrame) {
    let logical_h = PAD + swatches.len() as f32 * (BOX_H + PAD);
    let delta = record_swatches(theme, swatches, scale);
    let frame = render_delta(&delta, &theme.scheme(), WIN_W, logical_h, scale);
    (delta, frame)
}

fn assert_no_color_literals(delta: &FrameDelta) {
    let mut total_quads = 0usize;
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if run.kind == KindId::Quad {
                for q in delta.run_records::<QuadRec>(run).expect("quad records") {
                    total_quads += 1;
                    assert!(
                        !matches!(q.fill_paint(), Some(Paint::Literal(_)))
                            && !matches!(q.border_paint(), Some(Paint::Literal(_)))
                            && (q.flags() & flags::QUAD_AUX_LITERAL) == 0,
                        "Trough record carried a literal color instead of a palette slot: {q:?}"
                    );
                }
            }
        }
    }
    assert!(total_quads > 0, "control: scene must emit quad records");
}

#[test]
fn trough_records_carry_zero_color_literals() {
    let mut swatches = Vec::new();
    for &part in &every_part() {
        for finish in Finish::ALL {
            for state in State::ALL {
                swatches.push(Swatch {
                    part,
                    finish,
                    state,
                    ring: part == Part::KEY && matches!(state, State::Idle),
                });
            }
        }
    }
    let delta_light = record_swatches(&THEME_LIGHT, &swatches, 1.0);
    assert_no_color_literals(&delta_light);

    let delta_dark = record_swatches(&THEME_DARK, &swatches, 1.0);
    assert_no_color_literals(&delta_dark);

    // Also render real Button (all 4 finishes) and Surface (all 4 elevations).
    #[derive(PartialEq)]
    struct AllControls;
    impl Component for AllControls {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().gap(8.0).show(|ui| {
                for (i, finish) in Finish::ALL.into_iter().enumerate() {
                    ui.add(Button::new(()).finish(finish).key(i as u64));
                }
                for (i, elev) in [
                    Elevation::Base,
                    Elevation::Sunken,
                    Elevation::Raised,
                    Elevation::Float,
                ]
                .into_iter()
                .enumerate()
                {
                    ui.surface(elev).key(10 + i as u64).show(|ui| {
                        ui.sized(SizedBox::fixed(Size::new(40.0, 20.0)))
                            .show(|_| {});
                    });
                }
            });
        }
    }
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(320, 480, 1.0);
    let themes = THEME_LIGHT.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(AllControls));
    let delta = replay_full(&mut phases);
    assert_no_color_literals(&delta);
}

fn assert_idle_finish_gradient_centers(
    label: &str,
    theme: &Theme,
    frame: &OracleFrame,
    scale: f32,
) {
    let neutral_idx = 0;
    let primary_idx = every_part().len() * State::ALL.len();
    let pos_idx = primary_idx + State::ALL.len();
    let neg_idx = pos_idx + State::ALL.len();
    let center_sample = |row_idx: usize| -> ([u8; 4], f32) {
        let top = PAD + row_idx as f32 * (BOX_H + PAD);
        let cx = ((PAD + BOX_W * 0.5) * scale).floor() as u32;
        let cy = ((top + BOX_H * 0.5) * scale).floor() as u32;
        let t = ((cy as f32 + 0.5) / scale - top) / BOX_H;
        (frame.image().get_pixel(cx, cy).0, t)
    };
    let chrome = theme.scheme().entries();
    let accent = theme.palette().entries(&theme.scheme());
    let (neutral_px, t_n) = center_sample(neutral_idx);
    let (primary_px, t_p) = center_sample(primary_idx);
    let (pos_px, t_pos) = center_sample(pos_idx);
    let (neg_px, t_neg) = center_sample(neg_idx);
    let want_neutral = gradient_rgb(
        chrome[Token::RaiseHi as usize],
        chrome[Token::RaiseLo as usize],
        t_n,
    );
    let want_primary = gradient_rgb(
        accent[Token::AccentHi as usize - CHROME_TOKENS],
        accent[Token::AccentLo as usize - CHROME_TOKENS],
        t_p,
    );
    let want_pos = gradient_rgb(
        chrome[Token::PositiveHi as usize],
        chrome[Token::PositiveLo as usize],
        t_pos,
    );
    let want_neg = gradient_rgb(
        chrome[Token::NegativeHi as usize],
        chrome[Token::NegativeLo as usize],
        t_neg,
    );
    assert!(
        near_rgb(neutral_px, want_neutral, 2),
        "{label} Neutral key center at scale {scale}: {neutral_px:?} vs {want_neutral:?}"
    );
    assert!(
        near_rgb(primary_px, want_primary, 2),
        "{label} Primary key center at scale {scale}: {primary_px:?} vs {want_primary:?}"
    );
    assert!(
        near_rgb(pos_px, want_pos, 2),
        "{label} Positive key center at scale {scale}: {pos_px:?} vs {want_pos:?}"
    );
    assert!(
        near_rgb(neg_px, want_neg, 2),
        "{label} Negative key center at scale {scale}: {neg_px:?} vs {want_neg:?}"
    );
    assert!(pos_px[1] > pos_px[0] && neg_px[0] > neg_px[1] && pos_px != neg_px);
}

#[test]
fn oracle_pixels_across_parts_states_finishes_and_scales() {
    let mut swatches = Vec::new();
    // Cover all parts × states (for Neutral) + all 3 non-neutral key finishes × all states.
    for &part in &every_part() {
        for state in State::ALL {
            swatches.push(Swatch {
                part,
                finish: Finish::Neutral,
                state,
                ring: part == Part::KEY && matches!(state, State::Selected),
            });
        }
    }
    for finish in [Finish::Primary, Finish::Positive, Finish::Negative] {
        for state in State::ALL {
            swatches.push(Swatch {
                part: Part::KEY,
                finish,
                state,
                ring: false,
            });
        }
    }

    let probe_light = Theme::new(CERAMIC_FIELD, PERSIMMON, &probe::FEEL);
    let rubber_light = Theme::new(CERAMIC_FIELD, PERSIMMON, &RUBBER);

    for scale in [1.0_f32, 2.0_f32, 1.5_f32] {
        let (_, trough_light) = render_swatches(&THEME_LIGHT, &swatches, scale);
        let (_, trough_light_again) = render_swatches(&THEME_LIGHT, &swatches, scale);
        let (_, trough_dark) = render_swatches(&THEME_DARK, &swatches, scale);
        let (_, probe_img) = render_swatches(&probe_light, &swatches, scale);
        let (_, rubber_img) = render_swatches(&rubber_light, &swatches, scale);

        // Determinism: identical renders match bit-for-bit.
        assert_eq!(
            trough_light.image().as_raw(),
            trough_light_again.image().as_raw(),
            "oracle render must be deterministic at scale {scale}"
        );

        // Positive control 1: TROUGH pixels differ materially from probe::FEEL.
        let diff_probe = trough_light
            .image()
            .as_raw()
            .iter()
            .zip(probe_img.image().as_raw())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_probe > 1_000,
            "TROUGH must visually differ from probe::FEEL at scale {scale} (diffs={diff_probe})"
        );

        // Positive control 2: TROUGH pixels differ materially from Soft Rubber.
        let diff_rubber = trough_light
            .image()
            .as_raw()
            .iter()
            .zip(rubber_img.image().as_raw())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_rubber > 1_000,
            "TROUGH must visually differ from RUBBER at scale {scale} (diffs={diff_rubber})"
        );

        // Positive control 3: CERAMIC_FIELD renders light ceramic ground vs dark.
        let light_corner = trough_light.image().get_pixel(2, 2).0;
        let dark_corner = trough_dark.image().get_pixel(2, 2).0;
        assert!(
            near_rgb(light_corner, CERAMIC_FIELD.value(Token::Bg).unwrap().rgb, 2),
            "CERAMIC_FIELD background at scale {scale}: {light_corner:?}"
        );
        assert!(
            near_rgb(dark_corner, MACHINED_DARK.value(Token::Bg).unwrap().rgb, 2),
            "MACHINED_DARK background at scale {scale}: {dark_corner:?}"
        );

        // Positive control 4: pin Neutral, Primary, Positive, and Negative Idle
        // key center pixels directly against their 180-degree linear gradient midpoint.
        assert_idle_finish_gradient_centers("light", &THEME_LIGHT, &trough_light, scale);
        assert_idle_finish_gradient_centers("dark", &THEME_DARK, &trough_dark, scale);
    }
}

type SnapshotContents = (
    Vec<(u32, u64, u8, u32, Vec<u8>)>,
    Vec<(u32, RowLocal)>,
    Vec<(u32, Vec<PaletteEntry>)>,
);

fn contents_of(delta: &FrameDelta) -> SnapshotContents {
    let segments = delta
        .segments()
        .iter()
        .map(|w| {
            let bytes = delta
                .runs_of(w)
                .iter()
                .flat_map(|r| delta.run_bytes(r).to_vec())
                .collect();
            (
                w.id.index(),
                w.order_key,
                w.layer as u8,
                w.root_row.get(),
                bytes,
            )
        })
        .collect();
    let rows = delta.rows().iter().map(|w| (w.id.index(), w.row)).collect();
    let palette = delta
        .palette_writes()
        .iter()
        .map(|w| (w.first, delta.palette_entries(w).to_vec()))
        .collect();
    (segments, rows, palette)
}

kui_core::state! {
    struct SwitchModel {
        scoped_look: Local<Option<Look>>,
    }
}

#[derive(PartialEq)]
struct SwitchScreen(StateId<SwitchModel>);

impl Component for SwitchScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(BOX_W, BOX_H));
        let scoped = *ui.read(&ui.state(self.0).scoped_look);
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(12.0).show(|ui| {
                for (i, finish) in Finish::ALL.into_iter().enumerate() {
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.add(Button::new(()).finish(finish));
                    });
                }
                ui.surface(Elevation::Sunken).show(|ui| {
                    ui.sized(SizedBox::fixed(Size::new(80.0, 24.0)))
                        .show(|_| {});
                });
                ui.surface(Elevation::Raised).show(|ui| {
                    ui.sized(SizedBox::fixed(Size::new(80.0, 24.0)))
                        .show(|_| {});
                });
                if let Some(look) = scoped {
                    ui.look(look, |ui| {
                        ui.sized(fixed).key(99).show(|ui| {
                            ui.add(Button::new(()).finish(Finish::Positive));
                        });
                    });
                }
            });
        });
    }
}

fn build_switch_window(
    theme: &Theme,
    scoped_feel: Option<&'static Feel>,
) -> (Phases, Themes, StateId<SwitchModel>) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(240, 420, 1.0);
    let themes = theme.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let scoped = scoped_feel.map(|feel| {
        let fid = themes.add_feel(&mut unrooted.lease(), feel);
        themes.add_scope(&mut unrooted.lease(), Some(fid))
    });
    let st = unrooted.lease().insert_state(|cx| SwitchModel {
        scoped_look: cx.local(scoped),
    });
    let mut phases = unrooted.root(themes.root(SwitchScreen(st)));
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    (phases, themes, st)
}

fn assert_matches_fresh(
    inc: &mut Phases,
    expected: &Theme,
    scoped: Option<&'static Feel>,
    msg: &str,
) {
    let (mut fresh, _, _) = build_switch_window(expected, scoped);
    assert_eq!(
        contents_of(&replay_full(inc)),
        contents_of(&replay_full(&mut fresh)),
        "{msg}"
    );
}

fn assert_ambient_accent_written(delta: &FrameDelta, expected: &[PaletteEntry]) {
    let base = usize::from(kui_widgets::theme::AccentBlock::AMBIENT.base());
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 256];
    for w in delta.palette_writes() {
        let entries = delta.palette_entries(w);
        let first = w.first as usize;
        palette[first..first + entries.len()].copy_from_slice(entries);
    }
    assert_eq!(
        &palette[base..base + expected.len()],
        expected,
        "set_scheme dark->light must rewrite ambient accent block to expected row"
    );
}

#[test]
fn incremental_equals_fresh_across_feel_scheme_and_palette_switches() {
    let start = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);
    let (mut inc, themes, _st) = build_switch_window(&start, Some(&TROUGH));

    let ceramic_id = themes.add_scheme(&mut inc.lease(), CERAMIC_FIELD);
    let machined_id = themes.add_scheme(&mut inc.lease(), MACHINED_DARK);
    let trough_id = themes.add_feel(&mut inc.lease(), &TROUGH);
    let pal_ids: Vec<(Palette, PaletteId)> = ALL_PALETTES
        .into_iter()
        .map(|p| (p, themes.add_palette(&mut inc.lease(), p)))
        .collect();
    let find_pal = |target: Palette| {
        pal_ids
            .iter()
            .find(|(p, _)| *p == target)
            .expect("registered palette")
            .1
    };
    let mut step_delta = FrameDelta::new();

    // 1. Scheme switch: DARK_TITANIUM -> CERAMIC_FIELD (0 lanes, palette write only).
    //    Single set_scheme automatically flips PERSIMMON's accent row from dark to light!
    let before = inc.visits();
    assert!(themes.set_scheme(&mut inc.lease(), ceramic_id));
    step_delta.reset();
    assert!(inc.frame(false, &mut step_delta).shown);
    assert_eq!(inc.visits().since(before), Visits::default());
    let light_persimmon = PERSIMMON.entries(&CERAMIC_FIELD);
    assert_ne!(light_persimmon[0], PERSIMMON.entries(&DARK_TITANIUM)[0]);
    assert_ambient_accent_written(&step_delta, &light_persimmon);
    assert_matches_fresh(
        &mut inc,
        &Theme::new(CERAMIC_FIELD, PERSIMMON, &RUBBER),
        Some(&TROUGH),
        "incremental != fresh after scheme switch to CERAMIC_FIELD",
    );

    // 2. Feel switch: RUBBER -> TROUGH (exact ambient nodes repaint; 0 Build).
    let expected_paints = u64::try_from(Finish::ALL.len() + 2).expect("small count");
    let before = inc.visits();
    assert!(themes.set_feel(&mut inc.lease(), trough_id));
    step_delta.reset();
    assert!(inc.frame(false, &mut step_delta).shown);
    let step = inc.visits().since(before);
    assert_eq!(step.lane(BUILD), 0, "feel switch runs 0 Build");
    assert_eq!(
        step.lane(PAINT),
        expected_paints,
        "feel switch repaints all ambient readers"
    );
    let (mut fresh, _, _) = build_switch_window(
        &Theme::new(CERAMIC_FIELD, PERSIMMON, &TROUGH),
        Some(&TROUGH),
    );
    let (inc_delta, fresh_delta) = (replay_full(&mut inc), replay_full(&mut fresh));
    assert_eq!(contents_of(&inc_delta), contents_of(&fresh_delta));
    assert_eq!(
        render_delta(&inc_delta, &CERAMIC_FIELD, 240.0, 420.0, 1.0)
            .image()
            .as_raw(),
        render_delta(&fresh_delta, &CERAMIC_FIELD, 240.0, 420.0, 1.0)
            .image()
            .as_raw(),
        "incremental oracle pixels must match fresh after feel switch"
    );

    // 3. Palette switches across all 5 dual-row palettes (0 lanes each).
    let sweep = [GLACIER, PLUM, CLOUD, CYAN, PERSIMMON];
    for palette in sweep {
        let before = inc.visits();
        assert!(themes.set_palette(&mut inc.lease(), find_pal(palette)));
        step_delta.reset();
        assert!(inc.frame(false, &mut step_delta).shown);
        assert_eq!(inc.visits().since(before), Visits::default());
    }
    assert_matches_fresh(
        &mut inc,
        &Theme::new(CERAMIC_FIELD, *sweep.last().unwrap(), &TROUGH),
        Some(&TROUGH),
        "incremental != fresh after palette sweeps",
    );

    // 4. Switch to THEME_DARK, back to RUBBER, then THEME_LIGHT.
    let before = inc.visits();
    assert!(themes.set_scheme(&mut inc.lease(), machined_id));
    assert!(themes.set_palette(&mut inc.lease(), find_pal(GLACIER)));
    step_delta.reset();
    assert!(inc.frame(false, &mut step_delta).shown);
    assert_eq!(inc.visits().since(before), Visits::default());
    assert_matches_fresh(&mut inc, &THEME_DARK, Some(&TROUGH), "THEME_DARK parity");

    let before = inc.visits();
    assert!(themes.set_feel(&mut inc.lease(), FeelId::INSTALLED));
    step_delta.reset();
    assert!(inc.frame(false, &mut step_delta).shown);
    let step = inc.visits().since(before);
    assert_eq!((step.lane(BUILD), step.lane(PAINT)), (0, expected_paints));
    assert_matches_fresh(
        &mut inc,
        &Theme::new(MACHINED_DARK, GLACIER, &RUBBER),
        Some(&TROUGH),
        "back to RUBBER parity",
    );

    assert!(themes.set_scheme(&mut inc.lease(), ceramic_id));
    assert!(themes.set_palette(&mut inc.lease(), find_pal(PERSIMMON)));
    assert!(themes.set_feel(&mut inc.lease(), trough_id));
    step_delta.reset();
    let _ = inc.frame(false, &mut step_delta);
    assert_matches_fresh(&mut inc, &THEME_LIGHT, Some(&TROUGH), "THEME_LIGHT parity");
    assert!(themes.set_scheme(&mut inc.lease(), SchemeId::INSTALLED));
    assert!(
        !themes.set_palette(&mut inc.lease(), PaletteId::INSTALLED),
        "PERSIMMON interns to PaletteId::INSTALLED"
    );
}

fn collect_quads(delta: &FrameDelta) -> Vec<QuadRec> {
    delta
        .segments()
        .iter()
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn lum(p: [u8; 4]) -> u16 {
    u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2])
}

#[test]
fn full_fidelity_gradients_bevel_catchlights_and_inset_cushions() {
    use kui_records::QuadVariant;

    let swatches = [
        Swatch {
            part: Part::KEY,
            finish: Finish::Neutral,
            state: State::Idle,
            ring: false,
        },
        Swatch {
            part: Part::KEY,
            finish: Finish::Neutral,
            state: State::Pressed,
            ring: false,
        },
        Swatch {
            part: Part::KEY,
            finish: Finish::Positive,
            state: State::Selected,
            ring: false,
        },
        Swatch {
            part: Part::SUNKEN,
            finish: Finish::Neutral,
            state: State::Idle,
            ring: false,
        },
    ];
    for theme in [&THEME_LIGHT, &THEME_DARK] {
        let (delta, frame) = render_swatches(theme, &swatches, 2.0);
        assert_no_color_literals(&delta);
        let quads = collect_quads(&delta);
        assert!(quads.iter().any(QuadRec::is_gradient));
        assert!(quads.iter().any(|q| {
            q.variant() == Some(QuadVariant::InsetShadow)
                && q.shadow_params().0 == 0.0
                && q.inset_offset() == [0.0, 1.0]
        }));
        assert!(
            quads
                .iter()
                .any(|q| q.variant() == Some(QuadVariant::InsetShadow) && q.shadow_params().0 > 0.0)
        );
        let top_bevel = frame
            .image()
            .get_pixel(
                ((PAD + BOX_W * 0.5) * 2.0) as u32,
                ((PAD + 1.5) * 2.0) as u32,
            )
            .0;
        let low_face = frame
            .image()
            .get_pixel(
                ((PAD + BOX_W * 0.5) * 2.0) as u32,
                ((PAD + BOX_H - 3.0) * 2.0) as u32,
            )
            .0;
        assert!(
            lum(top_bevel) > lum(low_face),
            "{}: top bevel ({top_bevel:?}) > gradient lo ({low_face:?})",
            theme.scheme().name
        );
    }

    let rubber_theme = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);
    let (rubber_delta, rubber_frame) = render_swatches(&rubber_theme, &swatches, 2.0);
    assert_no_color_literals(&rubber_delta);
    let rubber_quads = collect_quads(&rubber_delta);
    assert!(rubber_quads.iter().any(QuadRec::is_gradient));
    assert!(
        rubber_quads
            .iter()
            .any(|q| q.variant() == Some(QuadVariant::InsetShadow) && q.shadow_params().0 > 0.0)
    );
    let bay_y = PAD + 3.0 * (BOX_H + PAD);
    let bay_top = rubber_frame
        .image()
        .get_pixel(
            ((PAD + BOX_W * 0.5) * 2.0) as u32,
            ((bay_y + 2.5) * 2.0) as u32,
        )
        .0;
    let bay_mid = rubber_frame
        .image()
        .get_pixel(
            ((PAD + BOX_W * 0.5) * 2.0) as u32,
            ((bay_y + BOX_H * 0.65) * 2.0) as u32,
        )
        .0;
    assert!(
        lum(bay_top) < lum(bay_mid),
        "Soft Rubber bay inset shadow must darken top rim ({bay_top:?}) vs interior ({bay_mid:?})"
    );
}

/// MT-D6 §11 test 8: `TROUGH`'s `Refused` drawn records differ from every
/// other state's in every finish of `ACTION_PAD` and `READOUT`.
#[test]
fn trough_refused_records_differ_from_every_other_state() {
    for part in [panels::ACTION_PAD, Part::READOUT] {
        for finish in Finish::ALL {
            let swatches: Vec<Swatch> = State::ALL
                .into_iter()
                .map(|state| Swatch {
                    part,
                    finish,
                    state,
                    ring: false,
                })
                .collect();
            let delta = record_swatches(&THEME_LIGHT, &swatches, 1.0);
            let mut segs: Vec<_> = delta.segments().iter().collect();
            segs.sort_by_key(|s| s.order_key);
            assert_eq!(segs.len(), State::ALL.len());
            let by_state: Vec<Vec<QuadRec>> = segs
                .into_iter()
                .map(|s| {
                    delta
                        .runs_of(s)
                        .iter()
                        .filter_map(|r| delta.run_records::<QuadRec>(r))
                        .flatten()
                        .copied()
                        .collect()
                })
                .collect();
            let refused = &by_state[State::Refused as usize];
            assert!(!refused.is_empty());
            for state in State::ALL {
                if state == State::Refused {
                    continue;
                }
                let other = &by_state[state as usize];
                // Compare geometry/paint/flags ignoring y-offset of swatch rows.
                let normalize = |qs: &[QuadRec]| -> Vec<_> {
                    let base_y = qs.first().map_or(0.0, |q| q.rect[1]);
                    qs.iter()
                        .map(|q| {
                            (
                                [q.rect[0], q.rect[1] - base_y, q.rect[2], q.rect[3] - base_y],
                                q.radii,
                                q.fill(),
                                q.border(),
                                q.border_bits,
                                q.aux,
                                q.flags(),
                            )
                        })
                        .collect()
                };
                assert_ne!(
                    normalize(refused),
                    normalize(other),
                    "TROUGH {part:?} {finish:?} Refused must differ from {state:?} when drawn"
                );
            }
        }
    }
}

/// MT-D6 §11 tests 9 (data) & 10 (aliases): under both `RUBBER` and `TROUGH`,
/// every new recipe has instant motion and `EffectSet::NONE`, non-toned
/// columns alias `Neutral` by pointer, toned columns differ from `Neutral`,
/// `ROW_MARK`'s `Primary`/`Warning` differ from `Neutral`, and toned `CHIP`
/// columns differ in ink from `Neutral`.
#[test]
fn rubber_and_trough_obey_mt_d6_motion_and_alias_contracts() {
    use kui_widgets::feel::{MOTIONS, Motion, Transition};
    use kui_widgets::fx::EffectSet;

    for feel in [&RUBBER, &TROUGH] {
        // Test 9 (data): every new part (index >= 7) has instant motion and EffectSet::NONE.
        for &part in &every_part()[7..] {
            for finish in Finish::ALL {
                let r = feel.recipe(part, finish);
                let mut motion = r.motion;
                if part == Part::THUMB {
                    // A switch's knob slides: its one motion.
                    let slide = std::mem::replace(
                        &mut motion[Motion::Select as usize],
                        Transition::INSTANT,
                    );
                    assert_eq!(slide.ms, 110, "{} {part:?} {finish:?}", feel.name);
                }
                assert_eq!(
                    motion,
                    [Transition::INSTANT; MOTIONS],
                    "{} {part:?} {finish:?} must have instant motion until S-anim",
                    feel.name
                );
                assert_eq!(
                    feel.effect_set(part, finish),
                    &EffectSet::NONE,
                    "{} {part:?} {finish:?} must have EffectSet::NONE",
                    feel.name
                );
            }
        }
        // MICRO_KEY scales under RUBBER (0.982) and keeps scale 1.0 under TROUGH; STRIP_KEY is NONE.
        let micro_scale = feel.recipe(Part::MICRO_KEY, Finish::Neutral).press.scale;
        if std::ptr::eq(feel, &raw const RUBBER) {
            assert!(micro_scale < 1.0, "RUBBER MicroKey scales on press");
        } else {
            assert_eq!(micro_scale, 1.0, "TROUGH MicroKey has scale 1.0");
        }
        assert_eq!(
            feel.recipe(Part::STRIP_KEY, Finish::Neutral).press,
            Press::NONE,
            "{} StripKey has Press::NONE",
            feel.name
        );

        // Test 10 (aliases): non-toned columns are pointer-equal to Neutral;
        // toned columns differ from Neutral in Idle layer or token.
        for &part in &every_part() {
            let neutral = feel.recipe(part, Finish::Neutral);
            let neutral_idle = neutral.look(State::Idle);
            for finish in Finish::ALL {
                let r = feel.recipe(part, finish);
                if !part.toned(finish) {
                    assert!(
                        std::ptr::eq(r, neutral),
                        "{} {part:?} {finish:?} is not toned and must alias Neutral",
                        feel.name
                    );
                } else {
                    let idle = r.look(State::Idle);
                    assert!(
                        !std::ptr::eq(r, neutral)
                            && (idle.layers != neutral_idle.layers
                                || idle.border != neutral_idle.border
                                || idle.ink != neutral_idle.ink),
                        "{} {part:?} {finish:?} is toned and must differ from Neutral in Idle",
                        feel.name
                    );
                }
            }
        }
        let mark_n = feel
            .recipe(Part::ROW_MARK, Finish::Neutral)
            .look(State::Idle);
        assert_ne!(
            feel.recipe(Part::ROW_MARK, Finish::Primary)
                .look(State::Idle),
            mark_n
        );
        assert_ne!(
            feel.recipe(Part::ROW_MARK, Finish::Warning)
                .look(State::Idle),
            mark_n
        );
        let chip_n_ink = feel
            .recipe(Part::CHIP, Finish::Neutral)
            .look(State::Idle)
            .ink;
        for finish in [
            Finish::Primary,
            Finish::Positive,
            Finish::Negative,
            Finish::Warning,
        ] {
            assert_ne!(
                feel.recipe(Part::CHIP, finish).look(State::Idle).ink,
                chip_n_ink,
                "{} Chip {finish:?} ink must differ from Neutral",
                feel.name
            );
        }
    }
}

// ---------------------------------------------------------------------------
// MT-D6 §11 Tests 4 & 4b: Full distinct-recipe pixel oracle matrix and
// Refused pixel distinctness gate (>= 32 px at 1x by >= 8/255, scaling with
// scale^2) across TROUGH, RUBBER placeholders, and probe::FEEL.
// ---------------------------------------------------------------------------

const MATRIX_W: f32 = 32.0;
const MATRIX_H: f32 = 18.0;
const MATRIX_PAD: f32 = 4.0;
const MATRIX_COLS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq)]
struct RunSwatch {
    part: Part,
    finish: Finish,
    state: State,
    ring: bool,
    position: Position,
    axis: Axis,
}

struct RunSwatchBody;

impl Body for RunSwatchBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let s = rd.widget::<RunSwatch>();
        let recipe = s.look.recipe(rd, s.part, s.finish);
        let ring = if s.ring {
            s.part.ring().map(|r| s.look.recipe(rd, r, s.finish))
        } else {
            None
        };
        let size = cx.size();
        let draw = PartDraw::new(recipe, s.state, [0.0, 0.0, size.width, size.height])
            .run(s.position, s.axis)
            .ring(ring);
        let _ = paint_part(cx, s.look, draw);
    }
}

impl Widget for RunSwatch {
    type Body = RunSwatchBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE
                .records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap()),
            ..MountSpec::new(NodeKind::new(3)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> RunSwatchBody {
        RunSwatchBody
    }
}

#[derive(PartialEq)]
struct RunGrid {
    swatches: Vec<RunSwatch>,
    cols: usize,
    cell_w: f32,
    cell_h: f32,
}

impl Component for RunGrid {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(self.cell_w, self.cell_h));
        ui.padding(EdgeInsets::all(MATRIX_PAD)).show(|ui| {
            ui.column().gap(MATRIX_PAD).show(|ui| {
                for (r, row) in self.swatches.chunks(self.cols).enumerate() {
                    ui.row().gap(MATRIX_PAD).key(r as u64).show(|ui| {
                        for (c, &sw) in row.iter().enumerate() {
                            ui.sized(fixed).key(c as u64).show(|ui| {
                                ui.add(sw);
                            });
                        }
                    });
                }
            });
        });
    }
}

fn render_run_grid(
    theme: &Theme,
    swatches: &[RunSwatch],
    cols: usize,
    cell_w: f32,
    cell_h: f32,
    scale: f32,
) -> (FrameDelta, OracleFrame) {
    let rows = swatches.len().div_ceil(cols);
    let logical_w = MATRIX_PAD + cols as f32 * (cell_w + MATRIX_PAD);
    let logical_h = MATRIX_PAD + rows as f32 * (cell_h + MATRIX_PAD);
    let config = Config {
        nodes: (swatches.len() * 2 + rows * 2 + 64).max(1024),
        rows: (swatches.len() * 2 + rows * 2 + 64).max(1024),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(
        (logical_w * scale).ceil() as u32,
        (logical_h * scale).ceil() as u32,
        scale,
    );
    let themes = theme.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(RunGrid {
        swatches: swatches.to_vec(),
        cols,
        cell_w,
        cell_h,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 1 << 20,
        segments: swatches.len() + 64,
        runs: swatches.len() * 2 + 128,
        edits: swatches.len() + 64,
        ids: swatches.len() + 64,
    });
    phases.frame(true, &mut delta);
    let frame = render_delta(&delta, &theme.scheme(), logical_w, logical_h, scale);
    (delta, frame)
}

fn distinct_matrix_swatches() -> Vec<RunSwatch> {
    let mut out = Vec::new();
    for &part in &every_part() {
        for finish in Finish::ALL {
            if finish != Finish::Neutral && !part.toned(finish) {
                continue;
            }
            if part.positioned() {
                for state in State::ALL {
                    for position in [
                        Position::Only,
                        Position::First,
                        Position::Middle,
                        Position::Last,
                    ] {
                        for axis in [Axis::Row, Axis::Column] {
                            out.push(RunSwatch {
                                part,
                                finish,
                                state,
                                ring: state == State::Idle,
                                position,
                                axis,
                            });
                        }
                    }
                }
            } else {
                for state in State::ALL {
                    out.push(RunSwatch {
                        part,
                        finish,
                        state,
                        ring: part.ring().is_some() && state == State::Idle,
                        position: Position::Only,
                        axis: Axis::Row,
                    });
                }
            }
        }
    }
    out
}

fn diff_pixels_in_cell(
    frame: &OracleFrame,
    cell_a: (usize, usize),
    cell_b: (usize, usize),
    cell_size: (f32, f32),
    scale: f32,
    min_channel_delta: u8,
) -> usize {
    let img = frame.image();
    let (row_a, col_a) = cell_a;
    let (row_b, col_b) = cell_b;
    let (cell_w, cell_h) = cell_size;
    let left_a = ((MATRIX_PAD + col_a as f32 * (cell_w + MATRIX_PAD)) * scale).floor() as u32;
    let top_a = ((MATRIX_PAD + row_a as f32 * (cell_h + MATRIX_PAD)) * scale).floor() as u32;
    let left_b = ((MATRIX_PAD + col_b as f32 * (cell_w + MATRIX_PAD)) * scale).floor() as u32;
    let top_b = ((MATRIX_PAD + row_b as f32 * (cell_h + MATRIX_PAD)) * scale).floor() as u32;
    let w = (cell_w * scale).floor() as u32;
    let h = (cell_h * scale).floor() as u32;
    let mut count = 0usize;
    for dy in 0..h {
        for dx in 0..w {
            let pa = img.get_pixel(left_a + dx, top_a + dy).0;
            let pb = img.get_pixel(left_b + dx, top_b + dy).0;
            let max_d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
            if max_d >= min_channel_delta {
                count += 1;
            }
        }
    }
    count
}

fn min_refused_diff_pixels(
    theme: &Theme,
    part: Part,
    position: Position,
    axis: Axis,
    scale: f32,
) -> usize {
    let cell_w = 64.0;
    let cell_h = 32.0;
    let cols = State::ALL.len();
    let mut swatches = Vec::with_capacity(Finish::ALL.len() * cols);
    for finish in Finish::ALL {
        for state in State::ALL {
            swatches.push(RunSwatch {
                part,
                finish,
                state,
                ring: false,
                position,
                axis,
            });
        }
    }
    let (_, frame) = render_run_grid(theme, &swatches, cols, cell_w, cell_h, scale);
    let refused_col = State::Refused as usize;
    let mut min_diff = usize::MAX;
    for f in 0..Finish::ALL.len() {
        for s in 0..State::ALL.len() {
            if s == refused_col {
                continue;
            }
            let diff =
                diff_pixels_in_cell(&frame, (f, refused_col), (f, s), (cell_w, cell_h), scale, 8);
            min_diff = min_diff.min(diff);
        }
    }
    min_diff
}

/// MT-D6 §11 test 4 (MT-11b-2 + MT-11c): oracle pixels per distinct recipe ×
/// state × feel (and × position × axis for positioned parts) across
/// `probe::FEEL`, `TROUGH`, and `RUBBER` at 1x, 2x, and 1.5x scales.
#[test]
fn oracle_pixels_for_every_distinct_recipe_state_position_and_feel() {
    let swatches = distinct_matrix_swatches();
    // 58 unpositioned distinct (part, finish) × 7 states + 12 positioned × 7 × 4 × 2 = 1078.
    assert_eq!(swatches.len(), 58 * 7 + 12 * 7 * 4 * 2);

    let probe_light = Theme::new(CERAMIC_FIELD, PERSIMMON, &probe::FEEL);
    let trough_light = THEME_LIGHT;
    let rubber_light = Theme::new(CERAMIC_FIELD, PERSIMMON, &RUBBER);
    let rubber_dark = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);

    let count_diff = |a: &OracleFrame, b: &OracleFrame| -> usize {
        a.image()
            .as_raw()
            .chunks_exact(4)
            .zip(b.image().as_raw().chunks_exact(4))
            .filter(|(pa, pb)| pa != pb)
            .count()
    };

    for scale in [1.0_f32, 2.0_f32, 1.5_f32] {
        let (delta_t, img_t) = render_run_grid(
            &trough_light,
            &swatches,
            MATRIX_COLS,
            MATRIX_W,
            MATRIX_H,
            scale,
        );
        assert_no_color_literals(&delta_t);
        let (_, img_p) = render_run_grid(
            &probe_light,
            &swatches,
            MATRIX_COLS,
            MATRIX_W,
            MATRIX_H,
            scale,
        );
        let (delta_r, img_r) = render_run_grid(
            &rubber_light,
            &swatches,
            MATRIX_COLS,
            MATRIX_W,
            MATRIX_H,
            scale,
        );
        assert_no_color_literals(&delta_r);

        // Verify bit-exact determinism for both TROUGH and RUBBER at 1.0x and
        // fractional 1.5x (avoiding redundant 2.0x re-render CPU).
        if scale < 2.0 {
            let (_, trough_repeat) = render_run_grid(
                &trough_light,
                &swatches,
                MATRIX_COLS,
                MATRIX_W,
                MATRIX_H,
                scale,
            );
            assert_eq!(
                img_t.image().as_raw(),
                trough_repeat.image().as_raw(),
                "TROUGH distinct matrix must be bit-exact deterministic at scale {scale}"
            );
            let (_, rubber_repeat) = render_run_grid(
                &rubber_light,
                &swatches,
                MATRIX_COLS,
                MATRIX_W,
                MATRIX_H,
                scale,
            );
            assert_eq!(
                img_r.image().as_raw(),
                rubber_repeat.image().as_raw(),
                "RUBBER distinct matrix must be bit-exact deterministic at scale {scale}"
            );
        }

        assert!(
            count_diff(&img_t, &img_p) > 5_000,
            "TROUGH vs probe::FEEL must differ materially at scale {scale}"
        );
        assert!(
            count_diff(&img_t, &img_r) > 5_000,
            "TROUGH vs RUBBER must differ materially at scale {scale}"
        );
        assert!(
            count_diff(&img_r, &img_p) > 5_000,
            "RUBBER vs probe::FEEL must differ materially at scale {scale}"
        );

        // Positive control: the 19 MT-11b/c parts alone differ visually between TROUGH and RUBBER.
        let new_only: Vec<RunSwatch> = swatches
            .iter()
            .copied()
            .filter(|s| s.part.id().local() >= 7 && s.state == State::Idle)
            .collect();
        let (_, new_t) = render_run_grid(
            &trough_light,
            &new_only,
            MATRIX_COLS,
            MATRIX_W,
            MATRIX_H,
            scale,
        );
        let (_, new_r) = render_run_grid(
            &rubber_light,
            &new_only,
            MATRIX_COLS,
            MATRIX_W,
            MATRIX_H,
            scale,
        );
        assert!(
            count_diff(&new_t, &new_r) > 500,
            "TROUGH and RUBBER 19 new-part recipes must visually differ at scale {scale}"
        );
    }

    assert_rubber_dark_and_light_matrix_differ(&swatches, &rubber_dark, &rubber_light);
    assert_positioned_runs_render_distinct_pixels(&trough_light);
    assert_positioned_runs_render_distinct_pixels(&rubber_light);
    assert_positioned_runs_render_distinct_pixels(&rubber_dark);
}

fn assert_rubber_dark_and_light_matrix_differ(swatches: &[RunSwatch], dark: &Theme, light: &Theme) {
    let (delta_dark, frame_dark) =
        render_run_grid(dark, swatches, MATRIX_COLS, MATRIX_W, MATRIX_H, 1.0);
    assert_no_color_literals(&delta_dark);
    let (_, frame_light) = render_run_grid(light, swatches, MATRIX_COLS, MATRIX_W, MATRIX_H, 1.0);
    let diff = frame_dark
        .image()
        .as_raw()
        .chunks_exact(4)
        .zip(frame_light.image().as_raw().chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        diff > 10_000,
        "RUBBER dark vs light must differ materially across the {}-swatch matrix",
        swatches.len()
    );
}

fn assert_positioned_runs_render_distinct_pixels(theme: &Theme) {
    // Positive control: positioned runs visibly differ across First/Middle/Last/Only and Row/Column.
    let pos_cases = [
        (Position::Only, Axis::Row),
        (Position::First, Axis::Row),
        (Position::Middle, Axis::Row),
        (Position::Last, Axis::Row),
        (Position::First, Axis::Column),
        (Position::Last, Axis::Column),
    ];
    for part in [Part::GROUP_SEGMENT, Part::STRIP_SEGMENT, panels::ACTION_PAD] {
        let pos_swatches: Vec<RunSwatch> = pos_cases
            .iter()
            .map(|&(position, axis)| RunSwatch {
                part,
                finish: Finish::Neutral,
                state: State::Idle,
                ring: true,
                position,
                axis,
            })
            .collect();
        let (_, pos_frame) =
            render_run_grid(theme, &pos_swatches, pos_cases.len(), 64.0, 32.0, 1.0);
        for a in 0..pos_cases.len() {
            for b in (a + 1)..pos_cases.len() {
                let d = diff_pixels_in_cell(&pos_frame, (0, a), (0, b), (64.0, 32.0), 1.0, 8);
                assert!(
                    d > 0,
                    "{} positioned {part:?} {:?} and {:?} must render distinct pixels",
                    theme.feel().name,
                    pos_cases[a],
                    pos_cases[b]
                );
            }
        }
    }
}

/// MT-D6 §11 test 4b: `Refused` differs from every other state in every finish
/// and scheme by at least 32 pixels at 1x (scaled by `scale^2`) by >= 8/255 in
/// one channel, at `Only`/`First`/`Last` for `ACTION_PAD` and `Only` for `READOUT`,
/// plus a planted negative control that passes `fits()` and fails 4b.
#[test]
fn oracle_refused_pixels_differ_across_finishes_schemes_positions_and_scales() {
    let themes = [
        ("TROUGH light", THEME_LIGHT),
        ("TROUGH dark", THEME_DARK),
        ("RUBBER dark", Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER)),
        (
            "RUBBER light",
            Theme::new(CERAMIC_FIELD, PERSIMMON, &RUBBER),
        ),
    ];

    for scale in [1.0_f32, 2.0_f32, 1.5_f32] {
        let min_px = (32.0 * scale * scale).ceil() as usize;
        for (label, theme) in &themes {
            for (pos, axis) in [
                (Position::Only, Axis::Row),
                (Position::First, Axis::Row),
                (Position::Last, Axis::Row),
                (Position::First, Axis::Column),
                (Position::Last, Axis::Column),
            ] {
                let diff = min_refused_diff_pixels(theme, panels::ACTION_PAD, pos, axis, scale);
                assert!(
                    diff >= min_px,
                    "{label} ActionPad {pos:?}/{axis:?} at {scale}x: min_diff={diff} < {min_px}"
                );
            }
            let diff =
                min_refused_diff_pixels(theme, Part::READOUT, Position::Only, Axis::Row, scale);
            assert!(
                diff >= min_px,
                "{label} Readout Only at {scale}x: min_diff={diff} < {min_px}"
            );
        }
    }

    // Planted control (MT-D6 §11 test 4b): a Refused whose only change is a face
    // token holding the exact same scheme Srgb value passes `fits()` and fails 4b!
    use kui_widgets::feel::{Fill, Layer, Recipe, StateLook};
    const SAME_COLOR_SCHEME: Scheme = CERAMIC_FIELD.derive("same-bay-presslo").with(
        Token::PressLo,
        match CERAMIC_FIELD.value(Token::Bay) {
            Some(v) => v,
            None => panic!("Bay is a chrome token"),
        },
    );
    static FAKE_REFUSED_LAYERS: [Layer; 1] = [Layer::Face(Fill::Flat(Token::PressLo))];
    static FAKE_IDLE_LAYERS: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bay))];
    static FAKE_READOUT: Recipe = {
        let mut r = *TROUGH.recipe(Part::READOUT, Finish::Neutral);
        let idle = StateLook {
            border: Token::BezelRim,
            ink: Token::Text,
            layers: &FAKE_IDLE_LAYERS,
        };
        let refused = StateLook {
            border: Token::BezelRim,
            ink: Token::Text,
            layers: &FAKE_REFUSED_LAYERS,
        };
        r.states = [idle, idle, idle, idle, idle, idle, refused];
        r
    };
    static FAKE_FEEL: Feel = TROUGH
        .derive("fake-refused-same-color")
        .part(Part::READOUT, &FAKE_READOUT);
    assert!(
        FAKE_FEEL.fits(),
        "planted control must pass structural Feel::fits()"
    );
    let fake_theme = Theme::new(SAME_COLOR_SCHEME, PERSIMMON, &FAKE_FEEL);
    let fake_diff =
        min_refused_diff_pixels(&fake_theme, Part::READOUT, Position::Only, Axis::Row, 1.0);
    assert_eq!(
        fake_diff, 0,
        "planted control with equal scheme color must fail 4b (diff={fake_diff} < 32)"
    );
}

/// The catalog-0 parts TROUGH may leave to their fallbacks: the generic set
/// (1.2 A4), until the PR of each control that draws one gives CNC Trough
/// its look. The list only shrinks: styling a part on it fails the test
/// below until the part leaves the list.
const UNSTYLED: [Part; 0] = [];

/// CNC Trough gives a row of its own to every catalog-0 part but the ones on
/// [`UNSTYLED`], to none of those, and to every part of the panels catalog
/// (catalog note §5.4 item 8).
#[test]
fn trough_covers_catalog0_and_the_panels() {
    for &part in Part::ALL {
        let allowed = UNSTYLED.iter().any(|u| u.is(part));
        assert_eq!(
            TROUGH.styles(part),
            !allowed,
            "{part:?} {}",
            if allowed {
                "is styled: take it off UNSTYLED"
            } else {
                "has no row of its own"
            }
        );
    }
    for part in panels::CATALOG.iter() {
        assert!(TROUGH.styles(part), "{part:?} has no row of its own");
    }
}

/// The WCAG contrast of two colours, each over `ground` where it is
/// translucent.
fn contrast(a: Srgb, b: Srgb, ground: Srgb) -> f32 {
    let luminance = |c: Srgb| {
        let alpha = c.alpha.clamp(0.0, 1.0);
        let [r, g, b] = std::array::from_fn(|i| {
            let over = alpha * f32::from(c.rgb[i]) + (1.0 - alpha) * f32::from(ground.rgb[i]);
            let v = over / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The text a pop-up's card (`part`: a popover's, a tooltip's) carries
/// reads on both ends of its face, at 4.5:1 at least, in every scheme of
/// the theme.
fn assert_card_text_reads(feel: &Feel, part: Part, schemes: &[Scheme]) {
    let look = feel.recipe(part, Finish::Neutral).look(State::Idle);
    let faces: Vec<Token> = look
        .layers
        .iter()
        .flat_map(|layer| match *layer {
            Layer::Face(Fill::Flat(token)) => vec![token],
            Layer::Face(Fill::Gradient { from, to, .. }) => vec![from, to],
            _ => Vec::new(),
        })
        .collect();
    assert!(!faces.is_empty(), "{part:?}'s card has a face");
    for scheme in schemes {
        let value = |token| scheme.value(token).expect("a chrome token");
        let ground = value(Token::Bg);
        for &face in &faces {
            let ratio = contrast(value(look.ink), value(face), ground);
            assert!(
                ratio >= 4.5,
                "{}: {:?} on {face:?} is {ratio:.2}:1",
                scheme.name,
                look.ink
            );
        }
    }
}

/// A popover's card is styled, within its part's room, and its text reads.
#[test]
fn trough_styles_the_popover_card_and_its_text_reads() {
    assert!(TROUGH.styles(Part::POPOVER));
    assert!(TROUGH.fits());
    assert_card_text_reads(&TROUGH, Part::POPOVER, &[CERAMIC_FIELD, MACHINED_DARK]);
}

/// A tooltip's card is styled with one outer drop, the tight one: it shades
/// less than the popover's card, whose deep drop reaches far past it. Its
/// text reads.
#[test]
fn trough_styles_the_tooltip_card_with_one_drop_and_its_text_reads() {
    assert!(TROUGH.styles(Part::TOOLTIP));
    assert!(TROUGH.fits());
    let look = TROUGH
        .recipe(Part::TOOLTIP, Finish::Neutral)
        .look(State::Idle);
    let drops = look
        .layers
        .iter()
        .filter(|layer| matches!(layer, Layer::Outer(_)))
        .count();
    assert_eq!(drops, 1, "one outer drop");
    assert_card_text_reads(&TROUGH, Part::TOOLTIP, &[CERAMIC_FIELD, MACHINED_DARK]);
}

/// A checkbox's box is styled in both its finishes, in its part's room:
/// off and on are two recipes, on draws its glyph in the accent's ink, and
/// a disabled box, on or off, mutes its glyph.
#[test]
fn trough_styles_the_checkbox() {
    assert!(TROUGH.styles(Part::CHECK));
    assert!(TROUGH.fits());
    let off = TROUGH.recipe(Part::CHECK, Finish::Neutral);
    let on = TROUGH.recipe(Part::CHECK, Finish::Primary);
    assert!(!std::ptr::eq(off, on), "off and on are two recipes");
    for state in [State::Idle, State::Hover, State::Pressed, State::Selected] {
        assert_eq!(on.look(state).ink, Token::AccentInk, "{state:?}");
    }
    assert_eq!(off.look(State::Selected).ink, Token::AccentInk);
    for recipe in [off, on] {
        assert_eq!(recipe.look(State::Disabled).ink, Token::Muted);
        assert_eq!(recipe.layout.min, Size::new(18.0, 18.0));
    }
}

/// A notice's glyph and text take [`notice_ink`] of its tone: each NOTICE
/// recipe's ink is that ink, so they read on the face it draws.
#[test]
fn trough_notice_inks_are_the_widgets() {
    // A muted notice shares the plain face and takes the muted ink on it.
    for tone in [
        Tone::Plain,
        Tone::Accent,
        Tone::Positive,
        Tone::Negative,
        Tone::Warning,
    ] {
        assert_eq!(
            TROUGH
                .recipe(Part::NOTICE, tone.finish())
                .look(State::Idle)
                .ink,
            notice_ink(tone),
            "{tone:?}"
        );
    }
}
