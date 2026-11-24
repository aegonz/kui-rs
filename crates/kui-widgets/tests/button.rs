//! The key button on a themed window, headless: what activates it (two
//! clicks in one batch, Enter, Space; not a drag-out, a cancel or a
//! disabled key), the focus ring's rule, the cursor, the lanes a hover
//! and a press re-run, its reserve, its records under Soft Rubber at M1
//! fidelity, its pixels rasterized by kui-oracle at three scales, and
//! incremental equals fresh for the root look in every state.

mod common;

use common::{Spec, Window, click, down, flags, key, leave, move_to, tab, take_cursor, up};
use kui_core::input::{CursorIcon, Input, NamedKey, Point, Stamp};
use kui_core::node::{NodeFlags, RecordReserve};
use kui_core::phase::{BUILD, MEASURE, PAINT};
use kui_records::{KindId, Paint, QuadRec, QuadVariant, RowIndex, flags as rec};
use kui_types::Color;
use kui_widgets::theme::{CHROME_TOKENS, Srgb};
use kui_widgets::{Feel, Finish, Look, Palette, Part, Root, Scheme, State, Theme, Token};

const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

/// A key's records at M1 fidelity, by state: outer shadows and the face
/// (inner shadows are skipped), plus the ring when it shows.
fn m1_count(finish: Finish, state: State) -> usize {
    match (finish, state) {
        (_, State::Disabled | State::Blocked) => 1,
        (Finish::Primary, State::Pressed | State::Selected) => 2,
        (_, State::Pressed | State::Selected) => 1,
        _ => 3,
    }
}

/// The root's look.
fn look(w: &Window) -> Look {
    w.phases
        .body::<Root<common::Screen>>(w.phases.root())
        .expect("the root")
        .look()
}

/// `token`'s value under the theme.
fn srgb(token: Token) -> Srgb {
    let scheme = THEME.scheme;
    scheme
        .value(token)
        .unwrap_or_else(|| THEME.palette.block(&scheme)[token as usize - CHROME_TOKENS])
}

/// Two pixels within `tolerance` per channel.
fn near(a: [u8; 4], b: [u8; 3], tolerance: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tolerance)
}

/// Whether a quad names a literal colour.
fn literal(quad: &QuadRec) -> bool {
    quad.flags() & (rec::LIT0 | rec::LIT1 | rec::QUAD_AUX_LITERAL) != 0
}

#[test]
fn two_clicks_in_one_batch_fire_twice() {
    let mut w = Window::new(THEME, &[Spec::new(7)], &[], 2.0);
    let key = w.keys()[0];
    let at = w.at(key, 0.5, 0.5);
    let [d, u] = click(at);
    w.send(&[move_to(at), d, u, d, u]);
    assert_eq!(w.clicks(), [7, 7]);
}

/// An up outside, after a drag-out, does not fire; nor does an up inside
/// after the pointer left and came back (the drag-out let the press go);
/// nor one after a cancel.
#[test]
fn a_drag_out_or_a_cancel_lets_the_press_go() {
    let mut w = Window::new(THEME, &[Spec::new(0)], &[], 2.0);
    let k = w.keys()[0];
    let (inside, outside) = (w.at(k, 0.5, 0.5), w.at(k, 0.5, 1.5));
    w.send(&[move_to(inside), down(inside)]);
    assert_eq!(w.state(k, true), State::Pressed);
    w.send(&[move_to(outside)]);
    assert_eq!(w.state(k, true), State::Idle, "dragged out");
    w.send(&[up(outside)]);
    // Out and back in, each its own batch (a batch coalesces moves).
    w.send(&[move_to(inside), down(inside)]);
    w.send(&[move_to(outside)]);
    w.send(&[move_to(inside)]);
    assert_eq!(w.state(k, true), State::Hover, "back over it, not pressed");
    w.send(&[up(inside)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.send(&[
        down(inside),
        Input::Cancel {
            stamp: Stamp::at(std::time::Instant::now()),
        },
    ]);
    assert_eq!(w.state(k, true), State::Hover, "the cancel let it go");
    w.send(&[up(inside)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    // The control: a plain click fires.
    w.send(&click(inside));
    assert_eq!(w.clicks(), [0]);
}

/// Tab skips a disabled key; Enter fires on its down and not on a repeat;
/// Space presses on its down and fires on its up.
#[test]
fn enter_and_space_activate_the_focused_key() {
    let keys = [Spec::new(0), Spec::new(1).enabled(false), Spec::new(2)];
    let mut w = Window::new(THEME, &keys, &[], 2.0);
    let k = w.keys();
    assert!(!flags(&w, k[1]).contains(NodeFlags::FOCUSABLE));
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k[0]));
    w.send(&tab());
    assert_eq!(
        w.phases.focused(),
        Some(k[2]),
        "the disabled key is skipped"
    );
    w.send(&[key(NamedKey::Enter, true, false)]);
    w.send(&[
        key(NamedKey::Enter, true, true),
        key(NamedKey::Enter, false, false),
    ]);
    assert_eq!(w.clicks(), [2]);
    w.send(&[key(NamedKey::Space, true, false)]);
    assert_eq!(w.state(k[2], true), State::Pressed);
    assert_eq!(w.clicks(), [2], "Space fires on its up");
    w.send(&[key(NamedKey::Space, false, false)]);
    assert_eq!(w.clicks(), [2, 2]);
    assert_eq!(w.state(k[2], true), State::Idle);
}

/// The ring shows for keyboard focus only: a click focuses without it, a
/// Tab shows it, and a pointer down on the focused key clears it. The
/// program's focus follows the core's advice (`visible`), never the
/// cause: no ring after a click, the ring after a key press.
#[test]
fn the_ring_follows_keyboard_focus() {
    let keys = [Spec::new(0), Spec::new(1)];
    let mut w = Window::new(THEME, &keys, &[], 2.0);
    let k = w.keys();
    let (a, b) = (w.at(k[0], 0.5, 0.5), w.at(k[1], 0.5, 0.5));
    w.send(&click(a));
    assert_eq!(w.phases.focused(), Some(k[0]), "a click focuses");
    assert!(!w.interaction(k[0]).ring(true), "with no ring");
    assert_eq!(w.quads(k[0]).len(), m1_count(Finish::Neutral, State::Hover));
    w.send(&tab());
    assert_eq!(w.phases.focused(), Some(k[1]));
    assert!(w.interaction(k[1]).ring(true));
    assert_eq!(
        w.quads(k[1]).len(),
        m1_count(Finish::Neutral, State::Idle) + 1,
        "the ring"
    );
    w.send(&[move_to(b), down(b)]);
    assert!(!w.interaction(k[1]).ring(true), "a pointer down clears it");
    assert_eq!(
        w.quads(k[1]).len(),
        m1_count(Finish::Neutral, State::Pressed)
    );
    w.send(&[up(b)]);
    assert_eq!(w.clicks(), [0, 1]);
    w.phases.lease().focus(Some(k[0]));
    w.frame();
    assert_eq!(w.phases.focused(), Some(k[0]), "the program's focus");
    assert!(!w.interaction(k[0]).ring(true), "after a click: no ring");
    // An arrow the keys do not take: the last input that tells is a key.
    w.send(&[
        key(NamedKey::ArrowDown, true, false),
        key(NamedKey::ArrowDown, false, false),
    ]);
    w.phases.lease().focus(Some(k[1]));
    w.frame();
    assert_eq!(w.phases.focused(), Some(k[1]));
    assert!(
        w.interaction(k[1]).ring(true),
        "after a key press: the ring"
    );
    w.frame();
    assert_eq!(
        w.quads(k[1]).len(),
        m1_count(Finish::Neutral, State::Hover) + 1,
        "drawn"
    );
}

/// A disabled key draws the interlock, never fires and never presses;
/// disabling a held key lets its press go, so its up does not fire.
#[test]
fn a_disabled_key_never_fires() {
    let mut w = Window::new(THEME, &[Spec::new(0).enabled(false)], &[], 2.0);
    let k = w.keys()[0];
    let at = w.at(k, 0.5, 0.5);
    w.send(&[move_to(at), down(at)]);
    assert_eq!(w.state(k, false), State::Disabled);
    assert_eq!(w.quads(k).len(), m1_count(Finish::Neutral, State::Disabled));
    w.send(&[up(at), key(NamedKey::Enter, true, false)]);
    assert_eq!(w.clicks(), Vec::<u32>::new());
    w.set_keys(&[Spec::new(0)]);
    w.send(&[down(at)]);
    assert_eq!(w.state(k, true), State::Pressed);
    w.set_keys(&[Spec::new(0).enabled(false)]);
    w.send(&[move_to(at), up(at)]);
    assert_eq!(w.clicks(), Vec::<u32>::new(), "disabled mid-press");
    w.set_keys(&[Spec::new(0)]);
    w.send(&click(at));
    assert_eq!(w.clicks(), [0], "the control: enabled again, it fires");
}

/// A hover and a press each re-run the key's Paint alone; a click's
/// write, which no view reads, re-runs nothing else. The control: a
/// finish change rebuilds the screen and repaints the key.
#[test]
fn hover_and_press_repaint_the_key_alone() {
    let mut w = Window::new(THEME, &[Spec::new(0), Spec::new(1)], &[], 2.0);
    let k = w.keys()[0];
    let at = w.at(k, 0.5, 0.5);
    let lanes = |v: kui_core::visits::Visits| [v.lane(BUILD), v.lane(MEASURE), v.lane(PAINT)];
    assert_eq!(lanes(w.send(&[move_to(at)])), [0, 0, 1], "hover");
    assert_eq!(lanes(w.send(&[down(at)])), [0, 0, 1], "press");
    assert_eq!(lanes(w.send(&[up(at)])), [0, 0, 1], "release and click");
    assert_eq!(lanes(w.send(&[move_to(at)])), [0, 0, 0], "nothing changed");
    assert_eq!(w.clicks(), [0]);
    let visits = w.set_keys(&[Spec::new(0).finish(Finish::Primary), Spec::new(1)]);
    assert_eq!(visits.lane(BUILD), 1, "the screen's Build: the control");
    assert_eq!(visits.lane(PAINT), 1, "the rebound key");
}

/// The cursor is the pointer over an enabled key and `not-allowed` over a
/// disabled one, asked again when a hovered key is rebound.
#[test]
fn the_cursor_says_whether_a_key_takes_the_click() {
    let keys = [Spec::new(0), Spec::new(1).enabled(false)];
    let mut w = Window::new(THEME, &keys, &[], 2.0);
    let k = w.keys();
    let _ = take_cursor(&mut w);
    w.send(&[move_to(w.at(k[0], 0.5, 0.5))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::Pointer));
    w.send(&[move_to(w.at(k[1], 0.5, 0.5))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::NotAllowed));
    w.send(&[move_to(Point::new(2.0, 2.0))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::Default));
    w.send(&[move_to(w.at(k[0], 0.5, 0.5))]);
    assert_eq!(take_cursor(&mut w), Some(CursorIcon::Pointer));
    w.set_keys(&[Spec::new(0).enabled(false), Spec::new(1).enabled(false)]);
    assert_eq!(
        take_cursor(&mut w),
        Some(CursorIcon::NotAllowed),
        "asked again"
    );
}

/// Every key reserves its part's cap and the ring's, whatever its finish
/// or state, and draws within it: a state or finish change never grows a
/// buffer (A26).
#[test]
fn the_reserve_is_the_largest_list_not_a_sum() {
    let reserve =
        RecordReserve::NONE.records(KindId::Quad, Part::Key.cap() + Part::FocusRing.cap());
    assert_eq!(Part::Key.cap() + Part::FocusRing.cap(), 6, "Soft Rubber §3");
    let keys = [
        Spec::new(0),
        Spec::new(1).finish(Finish::Primary),
        Spec::new(2).enabled(false),
    ];
    let mut w = Window::new(THEME, &keys, &[], 2.0);
    let k = w.keys();
    let reserves = |w: &Window| -> Vec<RecordReserve> {
        k.iter()
            .map(|&n| w.phases.nodes().node(n).expect("mounted").reserve())
            .collect()
    };
    assert_eq!(reserves(&w), [reserve; 3]);
    w.set_keys(&[
        Spec::new(0).finish(Finish::SmokedCrimson),
        Spec::new(1),
        Spec::new(2).finish(Finish::Primary),
    ]);
    assert_eq!(w.keys(), k, "rebound, not remounted");
    assert_eq!(reserves(&w), [reserve; 3]);
    w.send(&tab());
    w.send(&[move_to(w.at(k[0], 0.5, 0.5)), down(w.at(k[0], 0.5, 0.5))]);
    for &n in &k {
        assert!(w.kinds(n).iter().all(|&kind| kind == KindId::Quad));
        assert!(w.quads(n).len() <= 6);
    }
}

/// Soft Rubber at M1: each state's records are its outer shadows and its
/// face, flat at the gradient's first stop, in palette slots of the
/// root's look; the Primary dome's face is bordered with its rim. No
/// record names a literal colour.
#[test]
fn rubber_draws_its_recipes_at_m1() {
    let keys = [Spec::new(0), Spec::new(1).finish(Finish::Primary)];
    let mut w = Window::new(THEME, &keys, &[], 2.0);
    let look = look(&w);
    let k = w.keys();
    let face = |quads: &[QuadRec]| *quads.last().expect("a face");
    let neutral = w.quads(k[0]);
    assert_eq!(neutral.len(), 3);
    assert_eq!(neutral[0].variant(), Some(QuadVariant::Shadow));
    assert_eq!(neutral[0].fill_paint(), Some(look.paint(Token::ShadowDrop)));
    assert_eq!(neutral[1].fill_paint(), Some(look.paint(Token::RubLift)));
    assert_eq!(
        face(&neutral).fill_paint(),
        Some(look.paint(Token::RubFaceHi))
    );
    assert_eq!(
        face(&neutral).border_w,
        0.0,
        "rubber's border is transparent"
    );
    assert_eq!(face(&neutral).radii_f32(), [13.0; 4]);
    let dome = w.quads(k[1]);
    assert_eq!(dome[0].fill_paint(), Some(look.paint(Token::AccentGlow)));
    assert_eq!(face(&dome).fill_paint(), Some(look.paint(Token::AccentHi)));
    assert_eq!(
        face(&dome).border_paint(),
        Some(look.paint(Token::PrimaryRim))
    );
    assert_eq!(face(&dome).border_w, 1.0);
    let (a, b) = (w.at(k[0], 0.5, 0.5), w.at(k[1], 0.5, 0.5));
    w.send(&[move_to(a)]);
    assert_eq!(
        face(&w.quads(k[0])).fill_paint(),
        Some(look.paint(Token::RaiseHoverHi))
    );
    w.send(&[move_to(b), down(b)]);
    let pressed = w.quads(k[1]);
    assert_eq!(pressed.len(), 2, "the close glow and the face");
    assert_eq!(
        face(&pressed).fill_paint(),
        Some(look.paint(Token::PrimaryPrsHi))
    );
    assert_eq!(
        face(&pressed).border_paint(),
        Some(look.paint(Token::PrimaryRimPress))
    );
    for &n in &k {
        assert!(!w.quads(n).iter().any(literal), "{n:?} names a literal");
    }
    // The control: a literal colour is seen.
    let planted = QuadRec::new(
        [0.0; 4],
        Paint::Literal(Color::rgb(1, 2, 3)),
        RowIndex::ZERO,
    );
    assert!(literal(&planted));
}

/// The pixels kui-oracle rasterizes from the records, at 1x, 2x and 1.5x:
/// each state's face is its token's colour (flat at M1), the ring is
/// `Accent` between 2 and 4 points outside the key focused by Tab and
/// absent elsewhere, an idle key casts its drop below and right, and a
/// held one casts none.
#[test]
fn the_keys_pixels_at_three_scales() {
    let bg = srgb(Token::Bg).rgb;
    for scale in [1.0, 2.0, 1.5] {
        let keys = [
            Spec::new(0),
            Spec::new(1).finish(Finish::Primary),
            Spec::new(2).enabled(false),
        ];
        let mut w = Window::new(THEME, &keys, &[], scale);
        let k = w.keys();
        let centre = |w: &Window, n| w.at(n, 0.5, 0.5);
        let ring_at = |w: &Window, n| {
            let [x0, y0, _, y1] = w.bounds(n);
            Point::new(x0 - 3.0, (y0 + y1) / 2.0)
        };
        let drop_at = |w: &Window, n| {
            let [_, _, x1, y1] = w.bounds(n);
            Point::new(x1 + 4.0, y1 + 6.0)
        };
        let frame = w.pixels();
        let px = |w: &Window, at| w.pixel(&frame, at);
        let cases = [
            (k[0], Token::RubFaceHi),
            (k[1], Token::AccentHi),
            (k[2], Token::PressHi),
        ];
        for (n, token) in cases {
            let got = px(&w, centre(&w, n));
            assert!(near(got, srgb(token).rgb, 2), "{scale}x {token:?}: {got:?}");
        }
        assert!(
            near(px(&w, Point::new(2.0, 2.0)), bg, 1),
            "{scale}x background"
        );
        let drop = px(&w, drop_at(&w, k[0]));
        assert!(
            drop[0] < bg[0] && drop[1] < bg[1],
            "{scale}x idle drop: {drop:?}"
        );
        assert!(
            !near(px(&w, ring_at(&w, k[0])), srgb(Token::Accent).rgb, 40),
            "no ring yet"
        );
        // Hold the neutral key with the pointer: no outer shadow.
        let a = centre(&w, k[0]);
        w.send(&[move_to(a), down(a)]);
        let frame = w.pixels();
        let px = |w: &Window, at| w.pixel(&frame, at);
        let got = px(&w, centre(&w, k[0]));
        assert!(
            near(got, srgb(Token::PressHi).rgb, 2),
            "{scale}x held key: {got:?}"
        );
        let held = px(&w, drop_at(&w, k[0]));
        assert!(
            near(held, bg, 1),
            "{scale}x a held key casts no drop: {held:?}"
        );
        // Let go (still over it), Tab to the dome and hold it with Space.
        w.send(&[up(a)]);
        w.send(&tab());
        w.send(&[key(NamedKey::Space, true, false)]);
        let frame = w.pixels();
        let px = |w: &Window, at| w.pixel(&frame, at);
        let got = px(&w, centre(&w, k[0]));
        assert!(
            near(got, srgb(Token::RaiseHoverHi).rgb, 2),
            "{scale}x hovered key: {got:?}"
        );
        let ring = px(&w, ring_at(&w, k[1]));
        assert!(
            near(ring, srgb(Token::Accent).rgb, 2),
            "{scale}x ring: {ring:?}"
        );
        let got = px(&w, centre(&w, k[1]));
        assert!(
            near(got, srgb(Token::PrimaryPrsHi).rgb, 2),
            "{scale}x held dome: {got:?}"
        );
        assert!(
            !near(px(&w, ring_at(&w, k[0])), srgb(Token::Accent).rgb, 40),
            "one ring"
        );
        // The positive control: the states' faces differ.
        let faces = [
            Token::RubFaceHi,
            Token::RaiseHoverHi,
            Token::PressHi,
            Token::AccentHi,
        ];
        for (i, a) in faces.iter().enumerate() {
            for b in &faces[i + 1..] {
                assert_ne!(srgb(*a).rgb, srgb(*b).rgb, "{a:?} {b:?}");
            }
        }
        assert_ne!(srgb(Token::AccentHi).rgb, srgb(Token::PrimaryPrsHi).rgb);
    }
}

/// Incremental equals fresh for the root look, key button in every state:
/// after each step, a fresh window from the same keys, given the input
/// that brings it to the same interaction, holds the same records, rows
/// and palette.
#[test]
fn incremental_equals_fresh_for_the_root_look() {
    let mut keys = vec![
        Spec::new(0),
        Spec::new(1).finish(Finish::Primary),
        Spec::new(2).finish(Finish::SmokedEmerald),
        Spec::new(3).enabled(false),
    ];
    let mut live = Window::new(THEME, &keys, &[], 2.0);
    let k = live.keys();
    let c0 = live.at(k[0], 0.5, 0.5);
    let check = |live: &Window, keys: &[Spec], inputs: &[Input], step: &str| {
        let mut fresh = Window::new(THEME, keys, &[], 2.0);
        if !inputs.is_empty() {
            fresh.send(inputs);
        }
        assert!(
            live.contents() == fresh.contents(),
            "step {step}: the windows differ"
        );
    };
    let [tab_down, tab_up] = tab();
    check(&live, &keys, &[], "idle");
    live.send(&[move_to(c0)]);
    check(&live, &keys, &[move_to(c0)], "hover");
    live.send(&[down(c0)]);
    check(&live, &keys, &[move_to(c0), down(c0)], "pressed");
    live.send(&[up(c0)]);
    check(&live, &keys, &[move_to(c0)], "released");
    live.send(&tab());
    let to_k1 = [move_to(c0), tab_down, tab_up, tab_down, tab_up];
    check(&live, &keys, &to_k1, "the ring on the dome");
    live.send(&[key(NamedKey::Space, true, false)]);
    let mut held = to_k1.to_vec();
    held.push(key(NamedKey::Space, true, false));
    check(&live, &keys, &held, "the dome held by Space");
    live.send(&[key(NamedKey::Space, false, false)]);
    check(&live, &keys, &to_k1, "Space let go");
    keys[0] = keys[0].enabled(false);
    live.set_keys(&keys);
    check(
        &live,
        &keys,
        &[move_to(c0), tab_down, tab_up],
        "hovered, then disabled",
    );
    keys[1] = keys[1].finish(Finish::SmokedCrimson);
    live.set_keys(&keys);
    check(
        &live,
        &keys,
        &[move_to(c0), tab_down, tab_up],
        "a finish change",
    );
    live.send(&[leave()]);
    keys[0] = keys[0].enabled(true);
    live.set_keys(&keys);
    check(
        &live,
        &keys,
        &[tab_down, tab_up, tab_down, tab_up],
        "enabled again",
    );
    assert_eq!(live.clicks(), [0, 1]);
}
