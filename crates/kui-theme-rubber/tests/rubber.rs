//! Verification tests for `kui-theme-rubber`: prototype palette entries,
//! rim-over-face alpha solving, color mixes, recipe caps, and theme install.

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
fn mixes_match_the_prototype() {
    // color-mix(in srgb, #1f222a 82%, #14161a) = (29, 32, 39).
    assert_eq!(
        DARK_TITANIUM.value(Token::RubFaceHi).unwrap().rgb,
        [29, 32, 39]
    );
    // brightness(1.06) of #ff713d = (255, 120, 65).
    let block = PERSIMMON.block(&DARK_TITANIUM);
    let hov = block[Token::PrimaryHovHi as usize - CHROME_TOKENS];
    assert_eq!(hov.rgb, [255, 120, 65]);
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
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(320, 120, 1.0);
    let themes = THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(Panel));
    let mut delta = FrameDelta::new();
    let frame = phases.frame(true, &mut delta);
    assert!(frame.shown);
    assert!(phases.visits().lane(PAINT) >= 2);
    assert!(!delta.segments().is_empty());

    // Soft Rubber draws each key's outer shadows + flat face strictly via
    // palette slots (zero literal colors): neutral uses ShadowDrop / RubLift /
    // RubFaceHi with transparent border and radius 13; Primary uses AccentGlow
    // / AccentHi / PrimaryRim with border width 1.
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
    assert_eq!(key_quads.len(), 2, "neutral and primary keys");
    let neutral = &key_quads[0];
    assert_eq!(neutral.len(), 3);
    assert_eq!(neutral[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(neutral[0].fill_paint(), Some(look.paint(Token::ShadowDrop)));
    assert_eq!(neutral[1].fill_paint(), Some(look.paint(Token::RubLift)));
    let nface = neutral.last().expect("neutral face");
    assert_eq!(nface.fill_paint(), Some(look.paint(Token::RubFaceHi)));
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
