//! Verification tests for `kui-theme-rubber`: prototype palette entries,
//! rim-over-face alpha solving, color mixes, recipe caps, Positive/Negative
//! finishes, dual dark/light Persimmon rows, and theme install.

use kui_core::layout::{Axis, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Config, PAINT, PaintCx, Phases, Rd, lane};
use kui_records::{DeltaCapacity, FrameDelta, KindId, Paint, QuadRec, QuadVariant};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER, RUBBER_SCROLL_METRICS, THEME};
use kui_widgets::feel::{Fill, Layer, MOTIONS, Motion, Press, Shade, Transition};
use kui_widgets::fx::EffectSet;
use kui_widgets::panels;
use kui_widgets::theme::{ALL, CHROME_TOKENS, Srgb};
use kui_widgets::{
    Button, Component, Feel, Finish, Look, Part, PartDraw, Position, Scheme, State, Token, Tone,
    Ui, Widget, WidgetProps, notice_ink, paint_part,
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
        .filter(|&part| RUBBER.styles(part))
        .collect()
}

#[test]
fn opaque_tokens_are_opaque_entries() {
    let chrome = DARK_TITANIUM.entries();
    let accent = PERSIMMON.entries(&DARK_TITANIUM);
    for token in ALL {
        let e = if token.is_accent() {
            accent[token as usize - CHROME_TOKENS]
        } else {
            chrome[token as usize]
        };
        assert_eq!(e.rgba[3] == 1.0, token.is_opaque(), "{token:?}: {e:?}");
        assert!(
            e.rgba
                .iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        );
        for c in &e.rgba[..3] {
            assert!(*c <= e.rgba[3] + 1e-6, "{token:?} is premultiplied");
        }
    }
}

#[test]
fn a_rim_is_solved_against_the_face_it_sits_on() {
    let accent = PERSIMMON.entries(&DARK_TITANIUM);
    let rim = accent[Token::PrimaryRim as usize - CHROME_TOKENS].rgba[3];
    assert!((0.16..0.20).contains(&rim), "{rim}");
    let hover = accent[Token::PrimaryRimHover as usize - CHROME_TOKENS].rgba[3];
    let press = accent[Token::PrimaryRimPress as usize - CHROME_TOKENS].rgba[3];
    assert!((0.27..0.33).contains(&hover), "{hover}");
    assert!((0.52..0.60).contains(&press), "{press}");
    let light = accent[Token::PrimaryLight as usize - CHROME_TOKENS].rgba[3];
    let inset = accent[Token::PrimaryInset as usize - CHROME_TOKENS].rgba[3];
    assert!((0.24..0.28).contains(&light), "{light}");
    assert!((0.68..0.73).contains(&inset), "{inset}");
}

#[test]
fn mixes_and_dual_persimmon_rows_match_the_prototype() {
    // color-mix(in srgb, #1f222a 82%, #14161a) = (29, 32, 39).
    assert_eq!(
        DARK_TITANIUM.value(Token::KeyFaceHi).unwrap().rgb,
        [29, 32, 39]
    );
    // brightness(1.06) of #ff713d = (255, 120, 65).
    let dark_block = PERSIMMON.block(&DARK_TITANIUM);
    let hov = dark_block[Token::PrimaryHovHi as usize - CHROME_TOKENS];
    assert_eq!(hov.rgb, [255, 120, 65]);
    assert_eq!(
        dark_block[Token::Accent as usize - CHROME_TOKENS].rgb,
        [0xff, 0x55, 0x1a]
    );
    assert_eq!(
        dark_block[Token::AccentInk as usize - CHROME_TOKENS].rgb,
        [0x12, 0x08, 0x04]
    );

    // Light row switches automatically under a light scheme.
    let light_scheme = DARK_TITANIUM.derive("Light Test").with_dark(false);
    let light_block = PERSIMMON.block(&light_scheme);
    assert_eq!(
        light_block[Token::Accent as usize - CHROME_TOKENS].rgb,
        [0xff, 0x4d, 0x00]
    );
    assert_eq!(
        light_block[Token::AccentInk as usize - CHROME_TOKENS].rgb,
        [0xff, 0xff, 0xff]
    );
}

#[test]
fn rubber_fits_and_exposes_expected_recipes_and_bundle() {
    assert!(RUBBER.fits());
    assert_eq!(THEME.scheme(), DARK_TITANIUM);
    assert_eq!(THEME.palette(), PERSIMMON);
    assert!(std::ptr::eq(THEME.feel(), &raw const RUBBER));
    assert_eq!(THEME.layer_background(), DARK_TITANIUM.layer_background());
    assert_eq!(RUBBER.scroll_metrics(), RUBBER_SCROLL_METRICS);
    assert_eq!(
        RUBBER
            .recipe(Part::KEY, Finish::Neutral)
            .radius
            .radii()
            .top_left,
        13.0
    );
    assert_eq!(RUBBER.recipe(Part::KEY, Finish::Primary).press.dy, 1.5);
    assert_eq!(
        RUBBER
            .recipe(Part::KEY, Finish::Neutral)
            .look(State::Idle)
            .layers
            .len(),
        5
    );
    // Positive and Negative have dedicated borderless Soft Rubber recipes matching
    // `2026-11-23-soft-rubber-translation.md` §2 (idle, hover glow, pressed sheen).
    let neutral = RUBBER.recipe(Part::KEY, Finish::Neutral);
    for (finish, expected_ink, expected_glow, expected_sheen) in [
        (
            Finish::Positive,
            Token::PositiveInk,
            Token::SuccessGlow,
            Token::PositiveSheen,
        ),
        (
            Finish::Negative,
            Token::NegativeInk,
            Token::DangerGlow,
            Token::NegativeSheen,
        ),
    ] {
        let r = RUBBER.recipe(Part::KEY, finish);
        assert_ne!(r, neutral, "{finish:?} must not alias Neutral");
        assert_eq!(r.radius.radii().top_left, 13.0);
        assert_eq!(r.look(State::Idle).border, Token::Clear);
        assert_eq!(r.look(State::Idle).ink, expected_ink);
        assert_eq!(r.look(State::Idle).layers.len(), 5);
        // Hover: 5 layers including outer glow `(0, 0, σ7, spread -5)`.
        let hover_layers = r.look(State::Hover).layers;
        assert_eq!(hover_layers.len(), 5);
        assert!(
            hover_layers.contains(&kui_widgets::feel::Layer::Outer(
                kui_widgets::feel::Shade::new(0.0, 0.0, 7.0, expected_glow).spread(-5.0)
            )),
            "{finish:?} hover must include outer glow {expected_glow:?}"
        );
        // Pressed: inner sheen at `(-3.0, -3.0, σ4.0)`.
        let pressed_layers = r.look(State::Pressed).layers;
        assert!(
            pressed_layers.contains(&kui_widgets::feel::Layer::Inner(
                kui_widgets::feel::Shade::new(-3.0, -3.0, 4.0, expected_sheen)
            )),
            "{finish:?} pressed must include inner sheen (-3, -3, σ4) {expected_sheen:?}"
        );
    }
    // N3: custom brand palette built via public `accent_row` derives Primary
    // hover and pressed faces from the brand hue (never Persimmon orange).
    let teal = kui_widgets::Palette::new(
        "Brand Teal",
        kui_theme_rubber::accent_row(
            Srgb::hex(0x00_99_88),
            Srgb::hex(0x14_b8_a6),
            Srgb::hex(0x0f_76_6e),
            Srgb::rgba(0, 153, 136, 0.16),
            Srgb::rgba(0, 153, 136, 0.44),
            Srgb::rgba(0, 153, 136, 0.82),
            Srgb::hex(0x04_1a_17),
        ),
        kui_theme_rubber::accent_row(
            Srgb::hex(0x0d_94_88),
            Srgb::hex(0x14_b8_a6),
            Srgb::hex(0x0f_76_6e),
            Srgb::rgba(13, 148, 136, 0.13),
            Srgb::rgba(13, 148, 136, 0.34),
            Srgb::rgba(13, 148, 136, 0.82),
            Srgb::hex(0xff_ff_ff),
        ),
    );
    let teal_dark = teal.block(&DARK_TITANIUM);
    let persimmon_dark = PERSIMMON.block(&DARK_TITANIUM);
    assert_eq!(
        teal_dark[Token::PrimaryHovHi as usize - CHROME_TOKENS],
        Srgb::hex(0x14_b8_a6).brightness(1.06)
    );
    assert_eq!(
        teal_dark[Token::PrimaryPrsHi as usize - CHROME_TOKENS],
        Srgb::hex(0x0f_76_6e).brightness(0.94)
    );
    assert_ne!(
        teal_dark[Token::PrimaryHovHi as usize - CHROME_TOKENS],
        persimmon_dark[Token::PrimaryHovHi as usize - CHROME_TOKENS]
    );
    // Verify derived schemes/palettes work cleanly over the exported consts.
    let custom = DARK_TITANIUM
        .derive("Custom")
        .with(Token::Bg, Srgb::hex(0x10_12_15));
    assert_ne!(custom.layer_background(), DARK_TITANIUM.layer_background());
}

/// `quad` is an idle key's mirrored inner-shadow pair, one record: `lift`
/// at `(1.5, 1.5)` and `shade` at `(-1.5, -1.5)` in colour word 1, sigma
/// 1.5, radius 13.
fn assert_inner_pair(quad: &QuadRec, look: Look, lift: Token, shade: Token) {
    assert_eq!(quad.variant(), Some(QuadVariant::InsetShadow));
    assert!(
        quad.is_inset_pair(),
        "the mirrored inner shadows draw as one"
    );
    assert_eq!(quad.fill_paint(), Some(look.paint(lift)));
    assert_eq!(quad.mirror_paint(), Some(look.paint(shade)));
    assert_eq!(quad.inset_offset(), [1.5, 1.5]);
    assert_eq!(quad.shadow_params(), (1.5, 0.0));
    assert_eq!(quad.radii_f32(), [13.0; 4]);
}

/// `quad` is one inner shadow, not a mirrored pair.
fn assert_lone_inner(quad: &QuadRec) {
    assert_eq!(quad.variant(), Some(QuadVariant::InsetShadow));
    assert!(!quad.is_inset_pair(), "a lone inner shadow stays single");
}

#[test]
fn rubber_theme_installs_and_paints_buttons_in_kui_widgets() {
    #[derive(PartialEq)]
    struct Panel;

    impl Component for Panel {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
            ui.add(Button::new(()).primary());
            ui.add(Button::new(()).finish(Finish::Positive));
            ui.add(Button::new(()).finish(Finish::Negative));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(320, 200, 1.0);
    let themes = THEME.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(Panel));
    let mut delta = FrameDelta::new();
    let frame = phases.frame(true, &mut delta);
    assert!(frame.shown);
    assert!(phases.visits().lane(PAINT) >= 4);
    assert!(!delta.segments().is_empty());

    // Soft Rubber draws each key's outer shadows, angled gradient face, and
    // inset shadows strictly via palette slots (zero literal colors, including
    // QUAD_AUX_LITERAL): neutral/positive/negative have 2 outer + 145deg
    // gradient face + their 2 mirrored inner shadows as one pair record
    // (radius 13, transparent border); Primary has 2 outer + 160deg gradient
    // face (border width 1) + 1 inner light (shrunk by the 1 pt border).
    let look = themes.look();
    let mut key_quads: Vec<Vec<QuadRec>> = Vec::new();
    for seg in delta.segments() {
        let mut qs = Vec::new();
        for run in delta.runs_of(seg) {
            if run.kind == KindId::Quad {
                qs.extend_from_slice(delta.run_records::<QuadRec>(run).expect("quad records"));
            }
        }
        if !qs.is_empty() {
            key_quads.push(qs);
        }
    }
    assert_eq!(key_quads.len(), 4, "all four finishes");
    let neutral = &key_quads[0];
    assert_eq!(neutral.len(), 4, "2 outer + gradient face + 1 inner pair");
    assert_eq!(neutral[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(neutral[0].fill_paint(), Some(look.paint(Token::ShadowDrop)));
    assert_eq!(neutral[1].fill_paint(), Some(look.paint(Token::KeyLift)));
    let nface = &neutral[2];
    assert!(
        nface.is_gradient(),
        "rubber neutral face draws its gradient"
    );
    assert_eq!(nface.fill_paint(), Some(look.paint(Token::KeyFaceHi)));
    assert_eq!(
        nface.gradient_end_paint(),
        Some(look.paint(Token::KeyFaceLo))
    );
    assert_eq!(
        nface.gradient_angle_turn(),
        kui_records::encode_gradient_angle(145.0)
    );
    assert_eq!(
        nface.border_width(),
        0.0,
        "rubber neutral border is transparent"
    );
    assert_eq!(nface.radii_f32(), [13.0; 4]);
    assert_inner_pair(&neutral[3], look, Token::KeyLift, Token::KeyShade);

    let primary = &key_quads[1];
    assert_eq!(primary.len(), 4, "2 outer + gradient face + 1 inner");
    assert_eq!(primary[0].fill_paint(), Some(look.paint(Token::AccentGlow)));
    let pface = &primary[2];
    assert!(
        pface.is_gradient(),
        "rubber primary face draws its gradient"
    );
    assert_eq!(pface.fill_paint(), Some(look.paint(Token::AccentHi)));
    assert_eq!(
        pface.gradient_end_paint(),
        Some(look.paint(Token::AccentLo))
    );
    assert_eq!(
        pface.gradient_angle_turn(),
        kui_records::encode_gradient_angle(160.0)
    );
    assert_eq!(pface.border_paint(), Some(look.paint(Token::PrimaryRim)));
    assert_eq!(pface.border_width(), 1.0);
    assert_eq!(pface.radii_f32(), [13.0; 4]);
    assert_lone_inner(&primary[3]);
    assert_eq!(
        primary[3].radii_f32(),
        [12.0; 4],
        "bordered key shrinks inner shadow radius by border_w"
    );

    let positive = &key_quads[2];
    assert_eq!(positive.len(), 4, "2 outer + gradient face + 1 inner pair");
    assert_inner_pair(&positive[3], look, Token::PositiveSheen, Token::TintShade);
    let pos_face = &positive[2];
    assert!(pos_face.is_gradient());
    assert_eq!(pos_face.fill_paint(), Some(look.paint(Token::PositiveHi)));
    assert_eq!(
        pos_face.gradient_end_paint(),
        Some(look.paint(Token::PositiveLo))
    );
    assert_eq!(pos_face.border_width(), 0.0);
    assert_eq!(pos_face.radii_f32(), [13.0; 4]);

    let negative = &key_quads[3];
    assert_eq!(negative.len(), 4, "2 outer + gradient face + 1 inner pair");
    assert_inner_pair(&negative[3], look, Token::NegativeSheen, Token::TintShade);
    let neg_face = &negative[2];
    assert!(neg_face.is_gradient());
    assert_eq!(neg_face.fill_paint(), Some(look.paint(Token::NegativeHi)));
    assert_eq!(
        neg_face.gradient_end_paint(),
        Some(look.paint(Token::NegativeLo))
    );
    assert_eq!(neg_face.border_width(), 0.0);
    assert_eq!(neg_face.radii_f32(), [13.0; 4]);

    for qs in &key_quads {
        for q in qs {
            assert!(
                !matches!(q.fill_paint(), Some(Paint::Literal(_)))
                    && !matches!(q.border_paint(), Some(Paint::Literal(_)))
                    && (q.flags() & kui_records::flags::QUAD_AUX_LITERAL) == 0,
                "Soft Rubber records must use palette slots, never literals: {q:?}"
            );
        }
    }
}

#[test]
fn rubber_tactile_release_motion_eases_within_160ms_and_settles() {
    use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Point, Stamp};
    use kui_core::phase::PROPS;
    use kui_widgets::feel::{Motion, Sweep};
    use std::time::{Duration, Instant};

    for finish in Finish::ALL {
        let r = RUBBER.recipe(Part::KEY, finish);
        assert_eq!(r.motion[Motion::PressIn as usize].ms, 0);
        let rel = r.motion[Motion::Release as usize];
        assert!(rel.ms > 0 && rel.ms <= 160, "{finish:?}: rel.ms={}", rel.ms);
        assert_eq!(rel.sweep, Sweep::Scale);
    }

    #[derive(PartialEq)]
    struct OneKey;
    impl Component for OneKey {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 100, 1.0);
    let themes = THEME.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(OneKey));
    let mut delta = FrameDelta::new();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    let mut pending = Pending::new();
    let pt = Point::new(20.0, 15.0);
    pending.push(Input::Move {
        at: pt,
        stamp: Stamp::at(t0),
    });
    pending.push(Input::Down {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0),
    });
    phases.dispatch(&mut pending, t0);
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();
    assert_eq!(phases.active_animations(), 0, "PressIn snaps immediately");

    let t_rel = t0 + Duration::from_millis(20);
    pending.push(Input::Up {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t_rel),
    });
    phases.dispatch(&mut pending, t_rel);
    phases.frame_sampled(false, t_rel, &mut delta);
    delta.reset();
    assert_eq!(phases.active_animations(), 1);

    let before = phases.visits();
    phases.frame_sampled(false, t_rel + Duration::from_millis(60), &mut delta);
    let mid = phases.visits().since(before);
    assert_eq!(mid.lane(PAINT), 0);
    assert_eq!(mid.lane(PROPS), 1);
    delta.reset();

    phases.frame_sampled(false, t_rel + Duration::from_millis(160), &mut delta);
    delta.reset();
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
}

/// MT-11c: verify all 19 new Soft Rubber × Smoked recipes match
/// the Soft Rubber translation design (§2–§5) and
/// the design prototype (`f765fbe4735e0088…`), pass compile-time
/// `RUBBER.fits()` and `RUBBER.idles()`, and emit zero literal colors across
/// every part, finish, state, position, and axis.
#[allow(clippy::too_many_lines)]
#[test]
fn rubber_mt11c_recipes_match_soft_rubber_translation_and_carry_zero_literals() {
    const _: () = {
        assert!(RUBBER.fits());
        assert!(RUBBER.idles());
    };

    // Cushion shells & keycaps (radii, borderless vs Hint border, shadow specs).
    assert_eq!(
        RUBBER
            .recipe(Part::MICRO_KEY, Finish::Neutral)
            .radius
            .radii()
            .top_left,
        8.0
    );
    let micro = RUBBER.recipe(Part::MICRO_KEY, Finish::Neutral);
    assert_eq!(micro.press.scale, 0.982);
    assert_eq!(micro.look(State::Idle).layers.len(), 4);
    assert_eq!(micro.look(State::Hover).layers.len(), 4);
    // Recorded deviation (soft-rubber §2 :60): MICRO_KEY hover keeps micro shadows `(3,4,σ4)` / `(-2,-2,σ2.5)`.
    assert!(
        micro
            .look(State::Hover)
            .layers
            .contains(&Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)))
    );
    assert!(
        micro
            .look(State::Hover)
            .layers
            .contains(&Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)))
    );

    let seg_grp = RUBBER.recipe(Part::SEGMENT_GROUP, Finish::Neutral);
    assert_eq!(seg_grp.radius.radii().top_left, 13.0);
    assert_eq!(seg_grp.look(State::Idle).layers.len(), 5);
    assert!(
        seg_grp
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(
                -1.5,
                -1.5,
                1.5,
                Token::KeyShadeGroup
            )))
    );

    let seg_grp_row = RUBBER.recipe(Part::SEGMENT_GROUP_IN_ROW, Finish::Neutral);
    assert_eq!(
        seg_grp_row.radius.radii().top_left,
        13.0,
        "MT-D6 §5/§8: in-row group keeps standalone group radius 13"
    );
    assert!(
        seg_grp_row
            .look(State::Idle)
            .layers
            .contains(&Layer::Outer(Shade::new(2.0, 3.0, 3.0, Token::ShadowDrop)))
    );

    let strip = RUBBER.recipe(Part::STRIP, Finish::Neutral);
    assert_eq!(strip.radius.radii().top_left, 11.0);
    assert!(
        strip
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(
                -1.5,
                -1.5,
                1.5,
                Token::KeyShadeStrip
            )))
    );

    let strip_key = RUBBER.recipe(Part::STRIP_KEY, Finish::Neutral);
    assert_eq!(strip_key.radius.radii().top_left, 11.0);
    assert_eq!(strip_key.press, Press::NONE);
    assert_eq!(
        strip_key.look(State::Idle).layers,
        &strip.look(State::Idle).layers[..4],
        "StripKey idle is Strip cushion without its under-shade"
    );

    let action_bay = RUBBER.recipe(panels::ACTION_BAY, Finish::Neutral);
    assert_eq!(action_bay.radius.radii().top_left, 14.0);
    assert_eq!(action_bay.look(State::Idle).layers.len(), 4);

    // Positioned segments & action pads.
    let grp_n = RUBBER.recipe(Part::GROUP_SEGMENT, Finish::Neutral);
    assert_eq!((grp_n.radius.radii().top_left, grp_n.seam_w), (12.0, 1.0));
    assert!(
        grp_n
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftSeam)))
    );
    assert!(grp_n.look(State::Idle).layers.contains(&Layer::Seam {
        token: Token::KeySeam
    }));
    for finish in [Finish::Positive, Finish::Negative, Finish::Warning] {
        let smoked = RUBBER.recipe(Part::GROUP_SEGMENT, finish);
        assert!(
            !smoked
                .look(State::Idle)
                .layers
                .contains(&Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftSeam))),
            "Smoked GroupSegment {finish:?} omits KeyLiftSeam catch-line"
        );
        assert!(smoked.look(State::Idle).layers.contains(&Layer::Seam {
            token: Token::KeySeam
        }));
    }

    let strip_n = RUBBER.recipe(Part::STRIP_SEGMENT, Finish::Neutral);
    assert_eq!(
        (strip_n.radius.radii().top_left, strip_n.seam_w),
        (11.0, 1.0)
    );
    assert!(
        strip_n
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(
                1.0,
                0.0,
                0.0,
                Token::KeyLiftStrip
            )))
    );

    // ActionPad: radius 13, face-only hover (no ink change, no glow), key-depth press.
    for finish in [
        Finish::Neutral,
        Finish::Positive,
        Finish::Negative,
        Finish::Warning,
    ] {
        let pad = RUBBER.recipe(panels::ACTION_PAD, finish);
        assert_eq!((pad.radius.radii().top_left, pad.seam_w), (13.0, 1.0));
        assert_eq!(
            pad.look(State::Hover).ink,
            pad.look(State::Idle).ink,
            "ActionPad {finish:?} hover changes face only (no ink change)"
        );
        assert!(
            !pad.look(State::Hover)
                .layers
                .iter()
                .any(|l| matches!(l, Layer::Outer(_))),
            "ActionPad {finish:?} hover carries no outer glow"
        );
        assert!(
            pad.look(State::Pressed)
                .layers
                .contains(&Layer::Inner(Shade::new(
                    5.0,
                    6.0,
                    6.5,
                    Token::ShadowInsetDark
                ))),
            "ActionPad {finish:?} pressed uses key depth (5, 6, σ6.5)"
        );
        assert_eq!(pad.look(State::Blocked).ink, Token::MutedDim);
        assert_eq!(pad.look(State::Refused).layers.len(), 5);
    }

    // Hint, Readout, Table parts.
    let hint = RUBBER.recipe(Part::HINT, Finish::Neutral);
    assert_eq!((hint.radius.radii().top_left, hint.border_w), (4.0, 1.0));
    assert_eq!(hint.look(State::Idle).border, Token::PressRim);
    assert_eq!(hint.look(State::Disabled).border, Token::Clear);
    assert_eq!(hint.look(State::Disabled).ink, Token::MutedDim);

    let readout = RUBBER.recipe(Part::READOUT, Finish::Neutral);
    assert_eq!(
        (readout.radius.radii().top_left, readout.border_w),
        (10.0, 0.0)
    );
    assert!(
        readout
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(
                2.5,
                3.5,
                4.0,
                Token::ShadowInsetDark
            )))
    );
    assert!(
        RUBBER
            .recipe(Part::READOUT, Finish::Positive)
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)))
    );
    assert!(
        RUBBER
            .recipe(Part::READOUT, Finish::Negative)
            .look(State::Idle)
            .layers
            .contains(&Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)))
    );

    let half_sel = RUBBER
        .recipe(panels::HALF_ROW, Finish::Neutral)
        .look(State::Selected);
    assert_eq!(half_sel.layers.len(), 5);
    assert!(half_sel.layers.contains(&Layer::Face(Fill::Gradient {
        angle: kui_widgets::feel::GradientAngle::deg(180.0),
        from: Token::PressHi,
        to: Token::AccentPressLo,
    })));
    assert!(
        half_sel
            .layers
            .contains(&Layer::Inner(Shade::new(-3.0, 0.0, 0.0, Token::Accent)))
    );
    assert_eq!(
        RUBBER
            .recipe(panels::CENTER_CELL, Finish::Neutral)
            .look(State::Selected)
            .layers
            .len(),
        3
    );
    assert_eq!(
        RUBBER
            .recipe(Part::TABLE_HEAD, Finish::Neutral)
            .look(State::Idle)
            .layers,
        &[Layer::Outer(
            Shade::new(0.0, 8.0, 7.0, Token::HeadShadow).spread(-6.0)
        )]
    );

    // Paint all 26 parts × 5 finishes × 7 states (plus positions on positioned parts)
    // and verify zero literal colors anywhere in Soft Rubber's emitted records.
    let mut items = Vec::new();
    for &part in &every_part() {
        for finish in Finish::ALL {
            for state in State::ALL {
                if part.positioned() {
                    for position in [
                        Position::Only,
                        Position::First,
                        Position::Middle,
                        Position::Last,
                    ] {
                        for axis in [Axis::Row, Axis::Column] {
                            items.push(RubberSwatch {
                                part,
                                finish,
                                state,
                                ring: state == State::Idle,
                                position,
                                axis,
                            });
                        }
                    }
                } else {
                    items.push(RubberSwatch {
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
    let delta = paint_rubber_swatches(&items);
    let mut quad_count = 0usize;
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                for q in qs {
                    quad_count += 1;
                    assert!(
                        !matches!(q.fill_paint(), Some(Paint::Literal(_)))
                            && !matches!(q.border_paint(), Some(Paint::Literal(_)))
                            && (q.flags() & kui_records::flags::QUAD_AUX_LITERAL) == 0,
                        "RUBBER emitted a literal color: {q:?}"
                    );
                }
            }
        }
    }
    assert!(
        quad_count > 3_000,
        "painted full Soft Rubber matrix ({quad_count} quads)"
    );
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RubberSwatch {
    part: Part,
    finish: Finish,
    state: State,
    ring: bool,
    position: Position,
    axis: Axis,
}

struct RubberSwatchBody;

impl Body for RubberSwatchBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let s = rd.widget::<RubberSwatch>();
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

impl Widget for RubberSwatch {
    type Body = RubberSwatchBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE
                .records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap()),
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 247)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> RubberSwatchBody {
        RubberSwatchBody
    }
}

#[derive(PartialEq)]
struct RubberSwatchGrid(Vec<RubberSwatch>);

impl Component for RubberSwatchGrid {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(64.0, 32.0));
        ui.column().gap(2.0).show(|ui| {
            for (r, row) in self.0.chunks(16).enumerate() {
                ui.row().gap(2.0).key(r as u64).show(|ui| {
                    for (c, &sw) in row.iter().enumerate() {
                        ui.sized(fixed).key(c as u64).show(|ui| {
                            ui.add(sw);
                        });
                    }
                });
            }
        });
    }
}

fn paint_rubber_swatches(swatches: &[RubberSwatch]) -> FrameDelta {
    let rows = swatches.len().div_ceil(16);
    let cap = (swatches.len() * 2 + rows * 2 + 64).max(1024);
    let config = Config {
        nodes: cap,
        rows: cap,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(1200, (rows as u32 * 36 + 64).max(128), 1.0);
    let themes = THEME.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(RubberSwatchGrid(swatches.to_vec())));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 2 << 20,
        segments: swatches.len() + 64,
        runs: swatches.len() * 2 + 128,
        edits: swatches.len() + 64,
        ids: swatches.len() + 64,
    });
    phases.frame(true, &mut delta);
    delta
}

/// MT-D6 §11 (MT-11c gate): `RUBBER`'s `Refused` drawn records differ from
/// every other state in every finish of `ACTION_PAD` (across `Only`/`First`/`Last`
/// in `Row` and `Column`) and `READOUT` (`Only`).
#[test]
fn rubber_refused_records_differ_from_every_other_state_when_drawn() {
    let cases = [
        (panels::ACTION_PAD, Position::Only, Axis::Row),
        (panels::ACTION_PAD, Position::First, Axis::Row),
        (panels::ACTION_PAD, Position::Last, Axis::Row),
        (panels::ACTION_PAD, Position::First, Axis::Column),
        (panels::ACTION_PAD, Position::Last, Axis::Column),
        (Part::READOUT, Position::Only, Axis::Row),
    ];
    for (part, position, axis) in cases {
        for finish in Finish::ALL {
            let swatches: Vec<RubberSwatch> = State::ALL
                .into_iter()
                .map(|state| RubberSwatch {
                    part,
                    finish,
                    state,
                    ring: false,
                    position,
                    axis,
                })
                .collect();
            let delta = paint_rubber_swatches(&swatches);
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
            let normalize = |qs: &[QuadRec]| -> Vec<_> {
                let base_x = qs.first().map_or(0.0, |q| q.rect[0]);
                let base_y = qs.first().map_or(0.0, |q| q.rect[1]);
                qs.iter()
                    .map(|q| {
                        (
                            [
                                q.rect[0] - base_x,
                                q.rect[1] - base_y,
                                q.rect[2] - base_x,
                                q.rect[3] - base_y,
                            ],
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
            let ref_norm = normalize(refused);
            for state in State::ALL {
                if state == State::Refused {
                    continue;
                }
                assert_ne!(
                    ref_norm,
                    normalize(&by_state[state as usize]),
                    "RUBBER {part:?} {finish:?} {position:?}/{axis:?} Refused must differ from {state:?} when drawn"
                );
            }
        }
    }
}

/// MT-D6 §11 (MT-11c gate: test 9 & test 10): every new Soft Rubber recipe has
/// instant motion and `EffectSet::NONE`, `MICRO_KEY` scales on press (`0.982`)
/// while `STRIP_KEY` and segments/pads use `Press::NONE`, non-toned finishes
/// alias `Neutral` by pointer, toned finishes differ in `Idle`, `ROW_MARK`
/// distinguishes `Neutral`/`Primary`/`Warning`, and every toned `CHIP` ink
/// differs from `Neutral`'s.
#[test]
fn rubber_obeys_mt_d6_test_9_motion_and_test_10_alias_contracts() {
    for &part in &every_part()[7..] {
        for finish in Finish::ALL {
            let r = RUBBER.recipe(part, finish);
            let mut motion = r.motion;
            if part == Part::THUMB {
                // A switch's knob slides: its one motion.
                let slide =
                    std::mem::replace(&mut motion[Motion::Select as usize], Transition::INSTANT);
                assert_eq!(slide.ms, 110, "RUBBER {part:?} {finish:?}");
            }
            assert_eq!(
                motion,
                [Transition::INSTANT; MOTIONS],
                "RUBBER {part:?} {finish:?} must keep instant motion until S-anim"
            );
            assert_eq!(
                RUBBER.effect_set(part, finish),
                &EffectSet::NONE,
                "RUBBER {part:?} {finish:?} must keep EffectSet::NONE"
            );
            if part == Part::MICRO_KEY {
                assert_eq!(r.press.scale, 0.982);
            } else {
                assert_eq!(
                    r.press,
                    Press::NONE,
                    "RUBBER {part:?} {finish:?} must have Press::NONE"
                );
            }
        }
    }

    for &part in &every_part() {
        let neutral = RUBBER.recipe(part, Finish::Neutral);
        let neutral_idle = neutral.look(State::Idle);
        for finish in Finish::ALL {
            let r = RUBBER.recipe(part, finish);
            if !part.toned(finish) {
                assert!(
                    std::ptr::eq(r, neutral),
                    "RUBBER {part:?} {finish:?} is not toned and must alias Neutral"
                );
            } else {
                let idle = r.look(State::Idle);
                assert!(
                    !std::ptr::eq(r, neutral)
                        && (idle.layers != neutral_idle.layers
                            || idle.border != neutral_idle.border
                            || idle.ink != neutral_idle.ink),
                    "RUBBER {part:?} {finish:?} is toned and must differ from Neutral in Idle"
                );
            }
        }
    }

    let mark_n = RUBBER
        .recipe(Part::ROW_MARK, Finish::Neutral)
        .look(State::Idle);
    assert_ne!(
        RUBBER
            .recipe(Part::ROW_MARK, Finish::Primary)
            .look(State::Idle),
        mark_n
    );
    assert_ne!(
        RUBBER
            .recipe(Part::ROW_MARK, Finish::Warning)
            .look(State::Idle),
        mark_n
    );
    assert_ne!(
        RUBBER
            .recipe(Part::ROW_MARK, Finish::Primary)
            .look(State::Idle),
        RUBBER
            .recipe(Part::ROW_MARK, Finish::Warning)
            .look(State::Idle)
    );

    let chip_n_ink = RUBBER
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
            RUBBER.recipe(Part::CHIP, finish).look(State::Idle).ink,
            chip_n_ink,
            "RUBBER Chip {finish:?} ink must differ from Neutral"
        );
    }
}

/// The catalog-0 parts RUBBER may leave to their fallbacks: the generic set
/// (1.2 A4), until the PR of each control that draws one gives Soft Rubber
/// its look. The list only shrinks: styling a part on it fails the test
/// below until the part leaves the list.
const UNSTYLED: [Part; 0] = [];

/// Soft Rubber gives a row of its own to every catalog-0 part but the ones on
/// [`UNSTYLED`], to none of those, and to every part of the panels catalog
/// (catalog note §5.4 item 8).
#[test]
fn rubber_covers_catalog0_and_the_panels() {
    for &part in Part::ALL {
        let allowed = UNSTYLED.iter().any(|u| u.is(part));
        assert_eq!(
            RUBBER.styles(part),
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
        assert!(RUBBER.styles(part), "{part:?} has no row of its own");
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
fn rubber_styles_the_popover_card_and_its_text_reads() {
    assert!(RUBBER.styles(Part::POPOVER));
    assert!(RUBBER.fits());
    assert_card_text_reads(&RUBBER, Part::POPOVER, &[DARK_TITANIUM]);
}

/// A tooltip's card is styled with one outer drop, the tight one: it shades
/// less than the popover's card, whose deep drop reaches far past it. Its
/// text reads.
#[test]
fn rubber_styles_the_tooltip_card_with_one_drop_and_its_text_reads() {
    assert!(RUBBER.styles(Part::TOOLTIP));
    assert!(RUBBER.fits());
    let look = RUBBER
        .recipe(Part::TOOLTIP, Finish::Neutral)
        .look(State::Idle);
    let drops = look
        .layers
        .iter()
        .filter(|layer| matches!(layer, Layer::Outer(_)))
        .count();
    assert_eq!(drops, 1, "one outer drop");
    assert_card_text_reads(&RUBBER, Part::TOOLTIP, &[DARK_TITANIUM]);
}

/// A checkbox's box is styled in both its finishes, in its part's room:
/// off and on are two recipes, on draws its glyph in the accent's ink, and
/// a disabled box, on or off, mutes its glyph.
#[test]
fn rubber_styles_the_checkbox() {
    assert!(RUBBER.styles(Part::CHECK));
    assert!(RUBBER.fits());
    let off = RUBBER.recipe(Part::CHECK, Finish::Neutral);
    let on = RUBBER.recipe(Part::CHECK, Finish::Primary);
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
fn rubber_notice_inks_are_the_widgets() {
    // A muted notice shares the plain face and takes the muted ink on it.
    for tone in [
        Tone::Plain,
        Tone::Accent,
        Tone::Positive,
        Tone::Negative,
        Tone::Warning,
    ] {
        assert_eq!(
            RUBBER
                .recipe(Part::NOTICE, tone.finish())
                .look(State::Idle)
                .ink,
            notice_ink(tone),
            "{tone:?}"
        );
    }
}
