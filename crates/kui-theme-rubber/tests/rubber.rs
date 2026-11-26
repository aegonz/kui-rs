//! Verification tests for `kui-theme-rubber`: prototype palette entries,
//! rim-over-face alpha solving, color mixes, recipe caps, Positive/Negative
//! finishes, dual dark/light Persimmon rows, and theme install.

use kui_core::phase::{Config, PAINT, Phases, Rd, lane};
use kui_records::{FrameDelta, KindId, Paint, QuadRec, QuadVariant};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER, RUBBER_SCROLL_METRICS, THEME};
use kui_widgets::theme::{ALL, CHROME_TOKENS, Srgb};
use kui_widgets::{Button, Component, Finish, Part, State, Token, Ui};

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
    let mut light_scheme = DARK_TITANIUM.derive("Light Test");
    light_scheme.dark = false;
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
        RUBBER.recipe(Part::Key, Finish::Neutral).radius.top_left,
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
    // Positive and Negative have dedicated borderless Soft Rubber recipes.
    let neutral = RUBBER.recipe(Part::Key, Finish::Neutral);
    for (finish, expected_ink) in [
        (Finish::Positive, Token::PositiveInk),
        (Finish::Negative, Token::NegativeInk),
    ] {
        let r = RUBBER.recipe(Part::Key, finish);
        assert_ne!(r, neutral, "{finish:?} must not alias Neutral");
        assert_eq!(r.radius.top_left, 13.0);
        assert_eq!(r.look(State::Idle).border, Token::Clear);
        assert_eq!(r.look(State::Idle).ink, expected_ink);
        assert_eq!(r.look(State::Idle).layers.len(), 5);
    }
    // Verify derived schemes/palettes work cleanly over the exported consts.
    let custom = DARK_TITANIUM
        .derive("Custom")
        .with(Token::Bg, Srgb::hex(0x10_12_15));
    assert_ne!(custom.layer_background(), DARK_TITANIUM.layer_background());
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

    // Soft Rubber draws each key's outer shadows + flat face strictly via
    // palette slots (zero literal colors): neutral uses ShadowDrop / KeyLift /
    // KeyFaceHi with transparent border and radius 13; Primary uses AccentGlow
    // / AccentHi / PrimaryRim with border width 1; Positive/Negative use their
    // tinted faces with transparent border and radius 13.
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
    assert_eq!(neutral.len(), 3);
    assert_eq!(neutral[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(neutral[0].fill_paint(), Some(look.paint(Token::ShadowDrop)));
    assert_eq!(neutral[1].fill_paint(), Some(look.paint(Token::KeyLift)));
    let nface = neutral.last().expect("neutral face");
    assert_eq!(nface.fill_paint(), Some(look.paint(Token::KeyFaceHi)));
    assert_eq!(nface.border_w, 0.0, "rubber neutral border is transparent");
    assert_eq!(nface.radii_f32(), [13.0; 4]);

    let primary = &key_quads[1];
    assert_eq!(primary.len(), 3);
    assert_eq!(primary[0].fill_paint(), Some(look.paint(Token::AccentGlow)));
    let pface = primary.last().expect("primary face");
    assert_eq!(pface.fill_paint(), Some(look.paint(Token::AccentHi)));
    assert_eq!(pface.border_paint(), Some(look.paint(Token::PrimaryRim)));
    assert_eq!(pface.border_w, 1.0);
    assert_eq!(pface.radii_f32(), [13.0; 4]);

    let pos_face = key_quads[2].last().expect("positive face");
    assert_eq!(pos_face.fill_paint(), Some(look.paint(Token::PositiveHi)));
    assert_eq!(pos_face.border_w, 0.0);
    assert_eq!(pos_face.radii_f32(), [13.0; 4]);

    let neg_face = key_quads[3].last().expect("negative face");
    assert_eq!(neg_face.fill_paint(), Some(look.paint(Token::NegativeHi)));
    assert_eq!(neg_face.border_w, 0.0);
    assert_eq!(neg_face.radii_f32(), [13.0; 4]);

    for qs in &key_quads {
        for q in qs {
            assert!(
                !matches!(q.fill_paint(), Some(Paint::Literal(_)))
                    && !matches!(q.border_paint(), Some(Paint::Literal(_))),
                "Soft Rubber records must use palette slots, never literals: {q:?}"
            );
        }
    }
}
