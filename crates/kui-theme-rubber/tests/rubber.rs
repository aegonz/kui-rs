//! Verification tests for `kui-theme-rubber`: prototype palette entries,
//! rim-over-face alpha solving, color mixes, recipe caps, Positive/Negative
//! finishes, dual dark/light Persimmon rows, and theme install.

use kui_core::phase::{Config, PAINT, Phases, Rd, lane};
use kui_records::{FrameDelta, KindId, Paint, QuadRec, QuadVariant};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER, RUBBER_SCROLL_METRICS, THEME};
use kui_widgets::theme::{ALL, CHROME_TOKENS, Srgb};
use kui_widgets::{Button, Component, Finish, Look, Part, State, Token, Ui};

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
            .recipe(Part::Key, Finish::Neutral)
            .radius
            .radii()
            .top_left,
        13.0
    );
    assert_eq!(RUBBER.recipe(Part::Key, Finish::Primary).press.dy, 1.5);
    assert_eq!(
        RUBBER
            .recipe(Part::Key, Finish::Neutral)
            .look(State::Idle)
            .layers
            .len(),
        5
    );
    // Positive and Negative have dedicated borderless Soft Rubber recipes matching
    // `2026-11-23-soft-rubber-translation.md` §2 (idle, hover glow, pressed sheen).
    let neutral = RUBBER.recipe(Part::Key, Finish::Neutral);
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
        let r = RUBBER.recipe(Part::Key, finish);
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
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
            ui.add(Button::new(()).primary());
            ui.add(Button::new(()).finish(Finish::Positive));
            ui.add(Button::new(()).finish(Finish::Negative));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(320, 200, 1.0);
    let themes = THEME.install(&mut unrooted.lease());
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
        let r = RUBBER.recipe(Part::Key, finish);
        assert_eq!(r.motion[Motion::PressIn as usize].ms, 0);
        let rel = r.motion[Motion::Release as usize];
        assert!(rel.ms > 0 && rel.ms <= 160, "{finish:?}: rel.ms={}", rel.ms);
        assert_eq!(rel.sweep, Sweep::Scale);
    }

    #[derive(PartialEq)]
    struct OneKey;
    impl Component for OneKey {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 100, 1.0);
    let themes = THEME.install(&mut unrooted.lease());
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
