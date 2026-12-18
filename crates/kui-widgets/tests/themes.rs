//! The window's themes, headless: registration, the switches of each axis
//! (a scheme or palette switch writes the palette and runs no lane; a
//! feel switch re-runs only the readers of the cells it changes), scopes
//! with a feel of their own or the window's, fixed palette blocks, the
//! switches from a reducer, and incremental equals fresh across them.

mod common;

use std::panic::{AssertUnwindSafe, UnwindSafe, catch_unwind};
use std::sync::Mutex;

use common::{Contents, DELTA, Model, Spec, Window};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::NodeId;
use kui_core::phase::{BUILD, Config, Lease, MEASURE, PAINT, Phases, StateId};
use kui_core::visits::Visits;
use kui_records::{FrameDelta, Paint, PaletteEntry, QuadRec};
use kui_widgets::feel::Corners;
use kui_widgets::feel::{Fill, Layer, Layout, STATES, StateLook};
use kui_widgets::theme::{ACCENT_TOKENS, ALL, APP_SLOTS, CHROME_TOKENS, Srgb};
use kui_widgets::{
    AccentBlock, ChromeBlock, Component, Feel, FeelId, Finish, Look, Palette, PaletteId, Part,
    Recipe, Root, Scheme, SchemeId, State, Theme, Themes, Token, Ui,
};

const THEME: Theme = kui_widgets::probe::THEME;

/// Soft Rubber's neutral key with squarer corners: another recipe in the
/// same layout.
static SQUARE_KEY: Recipe = Recipe {
    radius: Corners::all(4.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
/// Soft Rubber but its neutral key.
static SQUARE: Feel =
    kui_widgets::probe::FEEL
        .derive("square")
        .with(Part::KEY, Finish::Neutral, &SQUARE_KEY);

/// Soft Rubber's neutral key with half its corners.
static ROUND_KEY: Recipe = Recipe {
    radius: Corners::all(8.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
/// Soft Rubber but its neutral key, another way.
static ROUND: Feel =
    kui_widgets::probe::FEEL
        .derive("round")
        .with(Part::KEY, Finish::Neutral, &ROUND_KEY);

/// Rubber's key room, another static of the same values.
static SAME_ROOM: Layout = *kui_widgets::probe::FEEL
    .recipe(Part::KEY, Finish::Neutral)
    .layout;
/// SQUARE's neutral key in that room.
static SAME_ROOM_KEY: Recipe = Recipe {
    layout: &SAME_ROOM,
    radius: Corners::all(4.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
/// SQUARE with its key room at another address.
static SAME_ROOM_FEEL: Feel =
    kui_widgets::probe::FEEL
        .derive("same room")
        .with(Part::KEY, Finish::Neutral, &SAME_ROOM_KEY);

/// A larger room for the key.
static WIDE_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 9.0,
        right: 30.0,
        bottom: 9.0,
        left: 30.0,
    },
    min: Size::new(90.0, 36.0),
};
static WIDE_KEY: Recipe = Recipe {
    layout: &WIDE_LAYOUT,
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static WIDE_DOME: Recipe = Recipe {
    layout: &WIDE_LAYOUT,
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Primary)
};
/// Soft Rubber with every key finish in the larger room.
static WIDE: Feel = kui_widgets::probe::FEEL
    .derive("wide")
    .part(Part::KEY, &WIDE_KEY)
    .with(Part::KEY, Finish::Primary, &WIDE_DOME);

/// Six faces: one over the key's cap.
static OVER_LAYERS: [Layer; 6] = [Layer::Face(Fill::Flat(Token::KeyFaceHi)); 6];
/// A key drawing past its part's cap.
static OVER_KEY: Recipe = {
    let base = kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral);
    let idle = StateLook {
        layers: &OVER_LAYERS,
        ..*base.look(State::Idle)
    };
    Recipe {
        states: [idle; STATES],
        ..*base
    }
};

/// Dark Titanium with another background and pressed low.
const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("slate")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::PressLo, Srgb::hex(0x10_12_18));
/// Persimmon's teal sibling.
const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("teal")
    .with(Token::Accent, Srgb::hex(0x00_99_88))
    .with(Token::AccentHi, Srgb::hex(0x22_bb_aa));

/// Three neutral keys and two Primary ones.
fn keys() -> Vec<Spec> {
    vec![
        Spec::new(0),
        Spec::new(1),
        Spec::new(2),
        Spec::new(3).finish(Finish::Primary),
        Spec::new(4).finish(Finish::Primary),
    ]
}

/// The lanes the visits ran: Build, Measure and Paint.
fn lanes(v: &Visits) -> [u64; 3] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PAINT)]
}

/// Each key's quads.
fn quads(w: &Window, nodes: &[NodeId]) -> Vec<Vec<QuadRec>> {
    nodes.iter().map(|&node| w.quads(node)).collect()
}

/// `node`'s face's top-left corner radius: which recipe it drew (a key's
/// quads name its own row, so two keys' quads never compare equal).
fn corner(w: &Window, node: NodeId) -> f32 {
    w.quads(node).last().expect("a face").radii_f32()[0]
}

/// The entries a palette write from `write.0` holds for slots
/// `from..from + len`.
fn slots(write: &(u32, Vec<PaletteEntry>), from: u16, len: usize) -> &[PaletteEntry] {
    let at = usize::from(from) - write.0 as usize;
    &write.1[at..at + len]
}

/// The palette slots `node`'s quads paint, fill and border, clear aside.
fn painted_slots(w: &Window, node: NodeId) -> Vec<u16> {
    w.quads(node)
        .iter()
        .flat_map(|quad| [quad.fill_paint(), quad.border_paint()])
        .filter_map(|paint| match paint? {
            Paint::Palette { slot, .. } if slot != 0 => Some(slot),
            _ => None,
        })
        .collect()
}

/// Whether every slot is in chrome block `chrome` or accent block
/// `accent`, and one is in the chrome block: a key's chrome and accent
/// tokens resolve in its look's blocks.
fn in_blocks(slots: &[u16], chrome: ChromeBlock, accent: AccentBlock) -> bool {
    let chrome = chrome.base()..chrome.base() + CHROME_TOKENS as u16;
    let accent = accent.base()..accent.base() + ACCENT_TOKENS as u16;
    slots
        .iter()
        .all(|slot| chrome.contains(slot) || accent.contains(slot))
        && slots.iter().any(|slot| chrome.contains(slot))
}

/// An id the window has not registered: one another window registered.
fn foreign_palette() -> PaletteId {
    let mut other = Window::new(&THEME, &[], &[], 1.0);
    let themes = other.themes();
    themes.add_palette(&mut other.phases.lease(), TEAL)
}

/// A scheme id the window has not registered.
fn foreign_scheme() -> SchemeId {
    let mut other = Window::new(&THEME, &[], &[], 1.0);
    let themes = other.themes();
    themes.add_scheme(&mut other.phases.lease(), SLATE)
}

/// A feel id a window that registered SQUARE alone has not: the third
/// another window registered.
fn foreign_feel() -> FeelId {
    let mut other = Window::new(&THEME, &[], &[], 1.0);
    let themes = other.themes();
    let mut lease = other.phases.lease();
    themes.add_feel(&mut lease, &SQUARE);
    themes.add_feel(&mut lease, &ROUND)
}

/// What `f`'s panic said.
fn refusal(f: impl FnOnce() + UnwindSafe) -> String {
    let payload = catch_unwind(f).expect_err("refused");
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// A feel switch writes only the cells whose recipe changed, so Paint
/// re-runs at the keys that read them and nothing else runs: SQUARE
/// changes the neutral key alone, so the three neutral keys repaint and
/// the Primary ones keep their records. Holding the held feel writes
/// nothing; switching back repaints the same three, to the records they
/// had.
#[test]
fn a_feel_switch_repaints_the_readers_of_changed_recipes_alone() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let square = themes.add_feel(&mut w.phases.lease(), &SQUARE);
    let k = w.keys();
    let before = quads(&w, &k);
    assert!(themes.set_feel(&mut w.phases.lease(), square));
    assert_eq!(lanes(&w.frame()), [0, 0, 3], "the neutral keys repaint");
    let after = quads(&w, &k);
    assert!(
        (0..3).all(|i| after[i] != before[i]),
        "the neutral keys changed"
    );
    assert_eq!(after[3..], before[3..], "the Primary keys did not");
    assert_eq!(corner(&w, k[0]), 4.0);
    assert_eq!(themes.feel(&w.phases.lease()), square);
    assert!(
        !themes.set_feel(&mut w.phases.lease(), square),
        "held already"
    );
    assert!(!w.phases.wants_frame(), "and nothing waits");
    assert!(themes.set_feel(&mut w.phases.lease(), FeelId::INSTALLED));
    assert_eq!(lanes(&w.frame()), [0, 0, 3], "back: the same three");
    assert_eq!(quads(&w, &k), before);
}

/// A feel whose layout differs re-runs Measure at the keys that read it,
/// and Paint, since their recipes differ too.
#[test]
fn a_layout_change_measures_its_readers() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let wide = themes.add_feel(&mut w.phases.lease(), &WIDE);
    assert!(themes.set_feel(&mut w.phases.lease(), wide));
    assert_eq!(lanes(&w.frame()), [0, 5, 5]);
    let square = themes.add_feel(&mut w.phases.lease(), &SQUARE);
    assert!(themes.set_feel(&mut w.phases.lease(), square));
    assert_eq!(lanes(&w.frame()), [0, 5, 5], "back to Rubber's layout");
}

/// A feel whose key room is another static of the same values measures
/// nothing: the layout cell compares by value past the address. The
/// neutral keys repaint, in SQUARE's corners.
#[test]
fn the_same_room_elsewhere_measures_nothing() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let same = themes.add_feel(&mut w.phases.lease(), &SAME_ROOM_FEEL);
    let room: &Layout = &SAME_ROOM;
    let rubber = kui_widgets::probe::FEEL
        .recipe(Part::KEY, Finish::Neutral)
        .layout;
    assert!(!std::ptr::eq(room, rubber), "the control: another address");
    assert!(themes.set_feel(&mut w.phases.lease(), same));
    assert_eq!(lanes(&w.frame()), [0, 0, 3], "no key measures");
    assert_eq!(corner(&w, w.keys()[0]), 4.0);
}

/// A scope holds a feel of its own, which a switch of the window's feel
/// leaves; following the window's, it takes the window's feel and
/// switches with it.
#[test]
fn a_scope_holds_its_own_feel_or_the_windows() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let (square, round) = {
        let mut lease = w.phases.lease();
        let square = themes.add_feel(&mut lease, &SQUARE);
        (square, themes.add_feel(&mut lease, &ROUND))
    };
    let scope = themes.add_scope(&mut w.phases.lease(), Some(round));
    w.set_scoped(Some(scope), &[Spec::new(10), Spec::new(11)]);
    let k = w.keys();
    assert_eq!(k.len(), 7);
    let corners = |w: &Window| (corner(w, k[0]), corner(w, k[5]), corner(w, k[6]));
    assert_eq!(corners(&w), (10.0, 8.0, 8.0));
    let inner = quads(&w, &k[5..]);
    assert!(themes.set_feel(&mut w.phases.lease(), square));
    assert_eq!(
        lanes(&w.frame()),
        [0, 0, 3],
        "the window's neutral keys alone"
    );
    assert_eq!(corners(&w), (4.0, 8.0, 8.0));
    assert_eq!(quads(&w, &k[5..]), inner, "the scope's keys kept theirs");
    assert!(themes.set_scope_feel(&mut w.phases.lease(), scope, None));
    assert_eq!(lanes(&w.frame()), [0, 0, 2], "it takes the window's");
    assert_eq!(corners(&w), (4.0, 4.0, 4.0));
    assert!(themes.set_feel(&mut w.phases.lease(), FeelId::INSTALLED));
    assert_eq!(
        lanes(&w.frame()),
        [0, 0, 5],
        "following, its keys switch with the window's"
    );
    assert_eq!(corners(&w), (10.0, 10.0, 10.0));
    assert!(themes.set_scope_feel(&mut w.phases.lease(), scope, Some(round)));
    assert_eq!(
        lanes(&w.frame()),
        [0, 0, 2],
        "its own again: its keys alone"
    );
    assert_eq!(corners(&w), (10.0, 8.0, 8.0));
    assert_eq!(quads(&w, &k[5..]), inner, "back to the records they had");
    assert!(themes.set_feel(&mut w.phases.lease(), square));
    assert_eq!(
        lanes(&w.frame()),
        [0, 0, 3],
        "its own feel again: the window's keys alone"
    );
    assert_eq!(corners(&w), (4.0, 8.0, 8.0));
}

/// A look binds the nodes named inside `Ui::look` alone: a key named after
/// the closure takes the column's look again.
#[test]
fn a_look_ends_with_its_closure() {
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let square = themes.add_feel(&mut w.phases.lease(), &SQUARE);
    let scope = themes.add_scope(&mut w.phases.lease(), Some(square));
    w.set_scoped(Some(scope), &[Spec::new(10)]);
    w.set_free(&[Spec::new(20)]);
    let k = w.keys();
    assert_eq!(k.len(), 2);
    assert_eq!((corner(&w, k[0]), corner(&w, k[1])), (4.0, 10.0));
}

/// A look takes another look's scope and keeps its own blocks: a key
/// under it draws the scope's feel in the look's chrome block.
#[test]
fn a_look_takes_another_looks_scope() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let (scope, chrome) = {
        let mut lease = w.phases.lease();
        let round = themes.add_feel(&mut lease, &ROUND);
        let scope = themes.add_scope(&mut lease, Some(round));
        let chrome = themes.fixed_chrome(&mut lease, SchemeId::INSTALLED);
        (scope, chrome.expect("room"))
    };
    let look = themes.look().with_chrome(chrome).with_scope_of(scope);
    assert_eq!(
        (look.chrome(), look.accent()),
        (chrome, AccentBlock::AMBIENT)
    );
    assert_eq!(look.with_chrome(ChromeBlock::AMBIENT), scope);
    w.set_scoped(Some(look), &[Spec::new(10)]);
    let k = w.keys();
    assert_eq!(corner(&w, k[5]), 8.0, "the scope's feel");
    let slots = painted_slots(&w, k[5]);
    assert!(in_blocks(&slots, chrome, AccentBlock::AMBIENT), "{slots:?}");
}

/// Keys moved to another scope keep their nodes, are rebound and draw
/// the other scope's feel; moved back, the records they had.
#[test]
fn keys_moved_to_another_scope_draw_its_feel() {
    let (mut w, themes, scope, _) = scoped_window();
    let square = themes.add_feel(&mut w.phases.lease(), &SQUARE);
    let other = themes.add_scope(&mut w.phases.lease(), Some(square));
    let k = w.keys();
    let before = quads(&w, &k[5..]);
    let corners = |w: &Window| (corner(w, k[5]), corner(w, k[6]));
    assert_eq!(corners(&w), (8.0, 8.0));
    let both = [Spec::new(10), Spec::new(11)];
    w.set_scoped(Some(other), &both);
    assert_eq!(w.keys(), k, "the same nodes");
    assert_eq!(corners(&w), (4.0, 4.0));
    w.set_scoped(Some(scope), &both);
    assert_eq!(quads(&w, &k[5..]), before);
}

/// A scheme switch writes the ambient chrome and accent blocks, one
/// range, and runs no lane; a palette switch writes the accent block
/// alone. The held scheme's background is the layer background.
#[test]
fn scheme_and_palette_switches_write_the_palette_alone() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let k = w.keys();
    let before = quads(&w, &k);
    let (slate, teal) = {
        let mut lease = w.phases.lease();
        let slate = themes.add_scheme(&mut lease, SLATE);
        (slate, themes.add_palette(&mut lease, TEAL))
    };
    assert!(!w.phases.wants_frame());
    assert!(themes.set_scheme(&mut w.phases.lease(), slate));
    assert!(w.phases.wants_frame(), "the palette write asks for a frame");
    let (visits, writes) = w.frame_palette();
    assert_eq!(visits.nodes_visited(), 0, "no lane runs");
    assert_eq!(writes.len(), 1, "one range");
    assert_eq!(
        (writes[0].0, writes[0].1.len()),
        (1, CHROME_TOKENS + ACCENT_TOKENS)
    );
    assert_eq!(
        slots(&writes[0], ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        SLATE.entries()
    );
    assert_eq!(
        slots(&writes[0], AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        kui_widgets::probe::PALETTE.entries(&SLATE)
    );
    assert_ne!(SLATE.layer_background(), THEME.layer_background());
    assert_eq!(
        themes.layer_background(&w.phases.lease()),
        SLATE.layer_background()
    );
    assert_eq!(quads(&w, &k), before, "no record changed");
    assert!(themes.set_palette(&mut w.phases.lease(), teal));
    let (visits, writes) = w.frame_palette();
    assert_eq!(visits.nodes_visited(), 0);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, u32::from(AccentBlock::AMBIENT.base()));
    assert_eq!(
        writes[0].1,
        TEAL.entries(&SLATE),
        "the accent block alone, under the held scheme"
    );
    assert!(!themes.set_scheme(&mut w.phases.lease(), slate), "held");
    assert!(!themes.set_palette(&mut w.phases.lease(), teal), "held");
    let (visits, writes) = w.frame_palette();
    assert_eq!((visits.nodes_visited(), writes.len()), (0, 0), "nothing");
    assert!(themes.set_scheme(&mut w.phases.lease(), SchemeId::INSTALLED));
    let (_, writes) = w.frame_palette();
    assert_ne!(
        TEAL.entries(&kui_widgets::probe::SCHEME),
        TEAL.entries(&SLATE)
    );
    assert_eq!(
        slots(&writes[0], AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        TEAL.entries(&kui_widgets::probe::SCHEME),
        "a scheme switch solves the palette held, not the installed one"
    );
    assert_eq!(quads(&w, &k), before, "no record changed");
}

/// A fixed chrome block keeps its scheme across a scheme switch, and a
/// key under a look that takes the fixed blocks resolves its tokens
/// there. A fixed accent block keeps its palette across a palette switch
/// and is written again, under the new scheme, on a scheme switch.
#[test]
fn fixed_blocks_keep_their_colours() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let (slate, teal, chrome, accent) = {
        let mut lease = w.phases.lease();
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let chrome = themes.fixed_chrome(&mut lease, SchemeId::INSTALLED);
        let accent = themes.fixed_accent(&mut lease, Some(teal), None);
        (slate, teal, chrome.expect("room"), accent.expect("room"))
    };
    let base = AccentBlock::AMBIENT.base() + ACCENT_TOKENS as u16;
    assert_eq!(chrome.base(), base, "after the ambient blocks");
    assert_eq!(accent.base(), base + CHROME_TOKENS as u16);
    let look = themes.look().with_chrome(chrome).with_accent(accent);
    assert_eq!((look.chrome(), look.accent()), (chrome, accent));
    w.set_scoped(Some(look), &[Spec::new(10).finish(Finish::Primary)]);
    let k = w.keys();
    let dome = w.quads(k[5]);
    let face = dome.last().expect("a face");
    assert_eq!(dome[0].fill_paint(), Some(look.paint(Token::AccentGlow)));
    assert_eq!(face.fill_paint(), Some(look.paint(Token::AccentHi)));
    assert_eq!(face.border_paint(), Some(look.paint(Token::PrimaryRim)));
    let root = themes.look();
    assert_eq!(
        w.quads(k[3]).last().expect("a face").fill_paint(),
        Some(root.paint(Token::AccentHi)),
        "the control: the window's dome resolves in the ambient block"
    );
    assert_ne!(root.paint(Token::AccentHi), look.paint(Token::AccentHi));
    let scoped = painted_slots(&w, k[5]);
    assert!(in_blocks(&scoped, chrome, accent), "{scoped:?}");
    let window = painted_slots(&w, k[3]);
    assert!(
        in_blocks(&window, ChromeBlock::AMBIENT, AccentBlock::AMBIENT),
        "the control: the window's dome in the ambient blocks, {window:?}"
    );
    assert!(themes.set_scheme(&mut w.phases.lease(), slate));
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1);
    let end = writes[0].0 as usize + writes[0].1.len();
    assert_eq!(
        end,
        usize::from(accent.base()) + ACCENT_TOKENS,
        "to the fixed accent's end"
    );
    assert_eq!(
        slots(&writes[0], chrome.base(), CHROME_TOKENS),
        kui_widgets::probe::SCHEME.entries(),
        "the fixed chrome kept its scheme"
    );
    assert_ne!(
        TEAL.entries(&SLATE),
        TEAL.entries(&kui_widgets::probe::SCHEME)
    );
    assert_eq!(
        slots(&writes[0], accent.base(), ACCENT_TOKENS),
        TEAL.entries(&SLATE),
        "the fixed accent follows the scheme"
    );
    assert!(themes.set_palette(&mut w.phases.lease(), teal));
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        (writes[0].0, writes[0].1.len()),
        (u32::from(AccentBlock::AMBIENT.base()), ACCENT_TOKENS),
        "the fixed blocks are left"
    );
}

/// An always-dark strip: a fixed chrome block, and the window's palette
/// solved under the strip's scheme. Each block is solved as its pair
/// names when made, under the window's slate: the strip's accent under
/// the strip's scheme, a pinned pair as pinned. A switch of the window's
/// palette writes the strip's accent in the new palette, still under the
/// strip's scheme; a switch of the window's scheme writes neither (the
/// strip's accent is solved against the chrome it draws on, not the
/// window's). The pinned pair follows neither.
#[test]
fn an_accent_under_a_fixed_chrome_is_solved_against_it() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let (slate, teal) = {
        let mut lease = w.phases.lease();
        let slate = themes.add_scheme(&mut lease, SLATE);
        (slate, themes.add_palette(&mut lease, TEAL))
    };
    assert!(themes.set_scheme(&mut w.phases.lease(), slate));
    w.frame_palette();
    let dark = SchemeId::INSTALLED;
    let (chrome, ink, pinned) = {
        let mut lease = w.phases.lease();
        let chrome = themes.fixed_chrome(&mut lease, dark).expect("room");
        let ink = themes.fixed_accent(&mut lease, None, Some(dark));
        let pinned = themes.fixed_accent(&mut lease, Some(teal), Some(dark));
        (chrome, ink.expect("room"), pinned.expect("room"))
    };
    assert!(chrome.base() < ink.base() && ink.base() < pinned.base());
    let titanium = &kui_widgets::probe::SCHEME;
    let persimmon = kui_widgets::probe::PALETTE;
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1, "the three blocks, one range");
    assert_eq!(
        slots(&writes[0], chrome.base(), CHROME_TOKENS),
        titanium.entries()
    );
    assert_ne!(persimmon.entries(titanium), persimmon.entries(&SLATE));
    assert_eq!(
        slots(&writes[0], ink.base(), ACCENT_TOKENS),
        persimmon.entries(titanium),
        "made: the strip's accent, under the strip's scheme"
    );
    assert_ne!(TEAL.entries(titanium), persimmon.entries(&SLATE));
    assert_eq!(
        slots(&writes[0], pinned.base(), ACCENT_TOKENS),
        TEAL.entries(titanium),
        "made: the pinned pair, as pinned"
    );
    assert!(themes.set_palette(&mut w.phases.lease(), teal));
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1);
    let end = writes[0].0 as usize + writes[0].1.len();
    assert_eq!(
        (writes[0].0, end),
        (
            u32::from(AccentBlock::AMBIENT.base()),
            usize::from(ink.base()) + ACCENT_TOKENS
        ),
        "the ambient accent to the strip's accent: the pinned pair is left"
    );
    assert_ne!(TEAL.entries(&SLATE), TEAL.entries(titanium));
    assert_eq!(
        slots(&writes[0], AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        TEAL.entries(&SLATE),
        "the window's accent, under the window's scheme"
    );
    assert_eq!(
        slots(&writes[0], ink.base(), ACCENT_TOKENS),
        TEAL.entries(titanium),
        "the strip's accent, under the strip's scheme"
    );
    assert!(themes.set_scheme(&mut w.phases.lease(), dark));
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        (writes[0].0, writes[0].1.len()),
        (1, CHROME_TOKENS + ACCENT_TOKENS),
        "the ambient blocks alone: the strip's chrome and accent are left"
    );
}

/// Fixed blocks fit below the app's slots: nine chrome blocks of nine
/// schemes, then none, then the accent blocks the rest holds; the same
/// scheme or the same accent pair again gives its block and takes no slot;
/// both axes following the window's is the ambient block; an id not
/// registered gives none.
#[test]
fn fixed_blocks_stop_below_the_apps_slots() {
    let foreign = foreign_palette();
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    let schemes = derived_schemes(&themes, &mut lease, 12);
    let first = themes.fixed_chrome(&mut lease, SchemeId::INSTALLED);
    assert_eq!(
        themes.fixed_chrome(&mut lease, SchemeId::INSTALLED),
        first,
        "the same scheme, the same block"
    );
    let fit = (usize::from(APP_SLOTS) - usize::from(first.expect("room").base())) / CHROME_TOKENS;
    assert_eq!(fit, 9, "115 + 9 x 97 = 988 <= 1,024 < 115 + 10 x 97");
    let mut last = first;
    for &scheme in &schemes[..fit - 1] {
        last = themes.fixed_chrome(&mut lease, scheme);
        assert!(last.is_some());
    }
    let end = usize::from(last.expect("room").base()) + CHROME_TOKENS;
    assert!(end <= usize::from(APP_SLOTS));
    assert!(end + CHROME_TOKENS > usize::from(APP_SLOTS));
    assert_eq!(
        themes.fixed_chrome(&mut lease, schemes[fit - 1]),
        None,
        "full"
    );
    assert_eq!(
        themes.fixed_chrome(&mut lease, SchemeId::INSTALLED),
        first,
        "full, the same scheme still gives its block"
    );
    assert_eq!(
        themes.fixed_accent(&mut lease, None, None),
        Some(AccentBlock::AMBIENT)
    );
    assert_eq!(themes.fixed_accent(&mut lease, Some(foreign), None), None);
    let remaining = usize::from(APP_SLOTS) - end;
    let fit_accents = remaining / ACCENT_TOKENS;
    let accents: Vec<_> = schemes
        .iter()
        .map(|&scheme| themes.fixed_accent(&mut lease, None, Some(scheme)))
        .collect();
    assert!(
        accents[..fit_accents].iter().all(Option::is_some),
        "remaining {remaining} slots fit {fit_accents} accent blocks after 4 chrome blocks"
    );
    assert_eq!(accents[fit_accents], None, "full");
    let mut other = Window::new(&THEME, &[], &[], 1.0);
    let themes = other.themes();
    let mut lease = other.phases.lease();
    let ink = themes.fixed_accent(&mut lease, None, Some(SchemeId::INSTALLED));
    assert!(ink.is_some());
    assert_eq!(
        themes.fixed_accent(&mut lease, None, Some(SchemeId::INSTALLED)),
        ink,
        "the same pair, the same block"
    );
    assert_ne!(
        themes.fixed_accent(
            &mut lease,
            Some(PaletteId::INSTALLED),
            Some(SchemeId::INSTALLED)
        ),
        ink,
        "another pair, another block"
    );
}

/// `count` schemes, each the probe's with a background of its own.
fn derived_schemes(themes: &Themes, lease: &mut Lease<'_>, count: u32) -> Vec<SchemeId> {
    (0..count)
        .map(|k| {
            let scheme = kui_widgets::probe::SCHEME
                .derive("fixed")
                .with(Token::Bg, Srgb::hex(0x30_30_30 + k * 0x02_02_02));
            themes.add_scheme(lease, scheme)
        })
        .collect()
}

/// The room holds 53 fixed accent blocks, and a palette switch rewrites
/// every one that follows the window's palette, past the 32nd too: one
/// write from the ambient accent block to the last block's end, each
/// block the new palette solved under its scheme.
#[test]
fn every_fixed_accent_block_follows_a_palette_switch() {
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let (made, teal) = {
        let mut lease = w.phases.lease();
        let schemes = derived_schemes(&themes, &mut lease, 54);
        let made: Vec<_> = schemes
            .iter()
            .map_while(|&scheme| {
                let block = themes.fixed_accent(&mut lease, None, Some(scheme))?;
                Some((scheme, block))
            })
            .collect();
        (made, themes.add_palette(&mut lease, TEAL))
    };
    assert_eq!(made.len(), 53, "(1,024 - 115) / 17 accent blocks fit");
    w.frame_palette();
    assert!(themes.set_palette(&mut w.phases.lease(), teal));
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1);
    let last = made.last().expect("made").1;
    let end = usize::from(last.base()) + ACCENT_TOKENS;
    assert_eq!(
        (writes[0].0, writes[0].0 as usize + writes[0].1.len()),
        (u32::from(AccentBlock::AMBIENT.base()), end),
        "the ambient accent block, then every fixed one"
    );
    for (k, &(scheme, block)) in made.iter().enumerate() {
        let k = u32::try_from(k).expect("53");
        let under = kui_widgets::probe::SCHEME
            .derive("fixed")
            .with(Token::Bg, Srgb::hex(0x30_30_30 + k * 0x02_02_02));
        assert_eq!(
            slots(&writes[0], block.base(), ACCENT_TOKENS),
            TEAL.entries(&under),
            "block {k} ({scheme:?})"
        );
    }
}

/// A mode-following chrome pair placed after 32 fixed accent blocks, the
/// 33rd fixed block, still follows a polarity flip: its block is written
/// in the pair's light scheme.
#[test]
fn a_chrome_pair_past_the_32nd_fixed_block_follows_a_flip() {
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let pair_light = SLATE
        .derive("pair-light")
        .with_dark(false)
        .with(Token::Bg, Srgb::hex(0xf0_ee_e8));
    let (pair, day) = {
        let mut lease = w.phases.lease();
        for scheme in derived_schemes(&themes, &mut lease, 32) {
            assert!(
                themes
                    .fixed_accent(&mut lease, None, Some(scheme))
                    .is_some()
            );
        }
        let dark = themes.add_scheme(&mut lease, SLATE);
        let light = themes.add_scheme(&mut lease, pair_light);
        let pair = themes.fixed_chrome_pair(&mut lease, dark, light);
        let day = kui_widgets::probe::SCHEME.derive("day").with_dark(false);
        (pair.expect("room"), themes.add_scheme(&mut lease, day))
    };
    assert_eq!(
        usize::from(pair.base()),
        usize::from(AccentBlock::AMBIENT.base()) + 33 * ACCENT_TOKENS
    );
    w.frame_palette();
    assert!(themes.set_scheme(&mut w.phases.lease(), day));
    // The painter publishes one range a frame, from the first slot that
    // changed to the last: here it ends at the pair's end.
    let (_, writes) = w.frame_palette();
    assert_eq!(writes.len(), 1);
    let (first, len) = (writes[0].0 as usize, writes[0].1.len());
    let end = usize::from(pair.base()) + CHROME_TOKENS;
    assert!(
        first <= usize::from(pair.base()) && first + len == end,
        "the pair's block is written: {first}..{}",
        first + len
    );
    assert_eq!(
        slots(&writes[0], pair.base(), CHROME_TOKENS),
        pair_light.entries()
    );
}

/// Registering the same static feel, or an equal scheme or palette, again
/// gives its id; an id not registered switches nothing.
#[test]
fn registering_again_gives_the_same_id() {
    let foreign = foreign_palette();
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    assert_eq!(
        themes.add_feel(&mut lease, &kui_widgets::probe::FEEL),
        FeelId::INSTALLED
    );
    let square = themes.add_feel(&mut lease, &SQUARE);
    assert_ne!(square, FeelId::INSTALLED);
    assert_eq!(themes.add_feel(&mut lease, &SQUARE), square);
    assert_eq!(
        themes.add_scheme(&mut lease, kui_widgets::probe::SCHEME),
        SchemeId::INSTALLED
    );
    let slate = themes.add_scheme(&mut lease, SLATE);
    assert_ne!(slate, SchemeId::INSTALLED);
    assert_eq!(themes.add_scheme(&mut lease, SLATE), slate);
    assert_eq!(
        themes.add_palette(&mut lease, kui_widgets::probe::PALETTE),
        PaletteId::INSTALLED
    );
    assert!(!themes.set_palette(&mut lease, foreign), "not registered");
    assert_eq!(themes.palette(&lease), PaletteId::INSTALLED);
    let teal = themes.add_palette(&mut lease, TEAL);
    assert_eq!(teal, foreign, "the control: now it is");
    assert!(themes.set_palette(&mut lease, teal));
}

/// A feel over a part's cap is refused at registration.
#[test]
#[should_panic(expected = "draws past a part's cap")]
fn a_feel_that_does_not_fit_is_refused() {
    static OVER: Feel =
        kui_widgets::probe::FEEL
            .derive("over")
            .with(Part::KEY, Finish::Neutral, &OVER_KEY);
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    themes.add_feel(&mut w.phases.lease(), &OVER);
}

/// A removed scope is no longer one of the themes'; the root's is never
/// removed, and its feel is the window's: a scope feel for it is
/// refused. A feel not registered is refused too.
#[test]
fn a_scope_is_removed_but_the_roots() {
    let foreign = foreign_feel();
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    let square = themes.add_feel(&mut lease, &SQUARE);
    let scope = themes.add_scope(&mut lease, None);
    assert!(
        !themes.remove_scope(&mut lease, themes.look()),
        "the root's"
    );
    assert!(
        !themes.set_scope_feel(&mut lease, themes.look(), Some(square)),
        "the root's scope holds the window's feel"
    );
    assert_eq!(themes.feel(&lease), FeelId::INSTALLED);
    assert!(
        !themes.set_scope_feel(&mut lease, scope, Some(foreign)),
        "not registered"
    );
    assert!(themes.set_scope_feel(&mut lease, scope, Some(square)));
    assert!(themes.set_scope_feel(&mut lease, scope, None));
    assert!(themes.remove_scope(&mut lease, scope));
    assert!(!themes.remove_scope(&mut lease, scope), "removed already");
    assert!(!themes.set_scope_feel(&mut lease, scope, None));
}

/// A scope of a feel not registered stops.
#[test]
#[should_panic(expected = "a registered feel")]
fn a_scope_of_a_feel_not_registered_is_refused() {
    let foreign = foreign_feel();
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    themes.add_feel(&mut lease, &SQUARE);
    themes.add_scope(&mut lease, Some(foreign));
}

/// A scheme or feel id not registered is refused by each switch and
/// fixed block, which change nothing; registered, it is taken.
#[test]
fn ids_not_registered_change_nothing() {
    let (scheme, feel) = (foreign_scheme(), foreign_feel());
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    assert!(!themes.set_scheme(&mut lease, scheme));
    assert_eq!(themes.fixed_chrome(&mut lease, scheme), None);
    assert_eq!(themes.fixed_accent(&mut lease, None, Some(scheme)), None);
    assert!(!themes.set_feel(&mut lease, feel));
    assert_eq!(
        (themes.scheme(&lease), themes.feel(&lease)),
        (SchemeId::INSTALLED, FeelId::INSTALLED)
    );
    assert_eq!(themes.add_scheme(&mut lease, SLATE), scheme);
    themes.add_feel(&mut lease, &SQUARE);
    assert_eq!(themes.add_feel(&mut lease, &ROUND), feel);
    assert!(themes.set_scheme(&mut lease, scheme), "the control");
    assert!(themes.fixed_chrome(&mut lease, scheme).is_some());
    assert!(themes.set_feel(&mut lease, feel));
}

/// With the window's themes removed, each switch and fixed block changes
/// nothing and says so, as a fired switch does.
#[test]
fn switches_on_removed_themes_change_nothing() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let (square, slate, teal, scope) = {
        let mut lease = w.phases.lease();
        let (square, slate, teal) = register(&mut lease, themes);
        (square, slate, teal, themes.add_scope(&mut lease, None))
    };
    w.frame();
    {
        let mut lease = w.phases.lease();
        assert!(lease.remove_state(themes.state()));
        assert!(!themes.set_scheme(&mut lease, slate));
        assert!(!themes.set_palette(&mut lease, teal));
        assert!(!themes.set_feel(&mut lease, square));
        assert!(!themes.set_scope_feel(&mut lease, scope, Some(square)));
        assert!(!themes.remove_scope(&mut lease, scope));
        assert_eq!(themes.fixed_chrome(&mut lease, slate), None);
        assert_eq!(themes.fixed_accent(&mut lease, Some(teal), None), None);
        lease.fire(&themes.feel_action(square), ());
    }
    let (visits, writes) = w.frame_palette();
    assert_eq!((visits.nodes_visited(), writes.len()), (0, 0), "nothing");
}

/// A window with two keys under a scope holding ROUND, and that scope.
fn scoped_window() -> (Window, Themes, Look, FeelId) {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let round = themes.add_feel(&mut w.phases.lease(), &ROUND);
    let scope = themes.add_scope(&mut w.phases.lease(), Some(round));
    w.set_scoped(Some(scope), &[Spec::new(10), Spec::new(11)]);
    assert_eq!(w.keys().len(), 7);
    (w, themes, scope, round)
}

/// After a removal: a new scope, which may take the removed one's cell
/// ids, written (it follows the window's feel, another than its own),
/// and a frame.
fn after_removal(w: &mut Window, themes: Themes, round: FeelId) -> Visits {
    let mut lease = w.phases.lease();
    let again = themes.add_scope(&mut lease, Some(round));
    assert!(themes.set_scope_feel(&mut lease, again, None));
    w.frame()
}

/// The supported order: the model change that unmounts a scope's readers
/// and `remove_scope` in one lease. The next frame's Build unmounts them
/// before a lane reads the scope; a new scope written after runs nothing
/// of theirs, and the window's feel switch reaches the window's keys
/// alone.
#[test]
fn a_scope_removed_with_its_readers_stops_nothing() {
    let (mut w, themes, scope, round) = scoped_window();
    let st = w.st;
    {
        let mut lease = w.phases.lease();
        lease.update(st, |model, marks| {
            model.scoped.set(marks, (None, Vec::new()));
        });
        assert!(themes.remove_scope(&mut lease, scope));
    }
    w.frame();
    assert_eq!(w.keys().len(), 5, "the scope's keys unmounted");
    assert_eq!(after_removal(&mut w, themes, round).lane(PAINT), 0);
    let square = themes.add_feel(&mut w.phases.lease(), &SQUARE);
    assert!(themes.set_feel(&mut w.phases.lease(), square));
    assert_eq!(lanes(&w.frame()), [0, 0, 3]);
}

/// The control: removed while its keys still read it, the scope's
/// readers keep their records until they next run, and then stop: here a
/// key's new finish runs its Paint.
#[test]
#[should_panic(expected = "which was removed")]
fn a_scope_removed_under_its_readers_stops_them() {
    let (mut w, themes, scope, round) = scoped_window();
    assert!(themes.remove_scope(&mut w.phases.lease(), scope));
    w.frame();
    after_removal(&mut w, themes, round);
    w.set_scoped(
        Some(scope),
        &[Spec::new(10).finish(Finish::Primary), Spec::new(11)],
    );
}

/// A variant changes the token it names and no other given one: each
/// checked against its literal value. A token of the wrong family, or a
/// value of the wrong opacity class, is refused.
#[test]
fn a_variant_changes_the_token_it_names() {
    let given = |token: Token| token as usize <= Token::AccentInk as usize;
    for token in ALL.into_iter().filter(|&token| given(token)) {
        let i = token as usize;
        if token.is_accent() {
            let want = match token {
                Token::Accent => Srgb::hex(0x00_99_88),
                Token::AccentHi => Srgb::hex(0x22_bb_aa),
                _ => kui_widgets::probe::PALETTE.block(&SLATE)[i - CHROME_TOKENS],
            };
            assert_eq!(TEAL.block(&SLATE)[i - CHROME_TOKENS], want, "{token:?}");
        } else {
            let want = match token {
                Token::Bg => Some(Srgb::hex(0x20_24_2a)),
                Token::PressLo => Some(Srgb::hex(0x10_12_18)),
                _ => kui_widgets::probe::SCHEME.value(token),
            };
            assert_eq!(SLATE.value(token), want, "{token:?}");
        }
    }
    let half = Srgb::rgba(0, 0, 0, 0.5);
    let scheme = |token, value| {
        move || {
            let _ = kui_widgets::probe::SCHEME.with(token, value);
        }
    };
    let palette = |token, value| {
        move || {
            let _ = kui_widgets::probe::PALETTE.with(token, value);
        }
    };
    let black = Srgb::hex(0);
    assert!(refusal(scheme(Token::Accent, black)).contains("chrome tokens only"));
    assert!(refusal(scheme(Token::Bg, half)).contains("opacity class"));
    assert!(refusal(palette(Token::Bg, black)).contains("accent tokens only"));
    assert!(refusal(palette(Token::Clear, black)).contains("accent tokens only"));
    assert!(refusal(palette(Token::Accent, half)).contains("opacity class"));
    // Primary* and AccentPressLo overrides are accepted by Palette::with/with_dark/with_light.
    let custom_pal = kui_widgets::probe::PALETTE
        .derive("custom-accent")
        .with(Token::AccentPressLo, Srgb::hex(0x11_22_33))
        .with_dark(Token::PrimaryRimHover, Srgb::black(0.35))
        .with_light(Token::PrimaryHovHi, Srgb::hex(0x44_66_88));
    let light_slate = SLATE.derive("light-slate").with_dark(false);
    assert_eq!(
        custom_pal.block(&SLATE)[Token::AccentPressLo as usize - CHROME_TOKENS],
        Srgb::hex(0x11_22_33)
    );
    assert_eq!(
        custom_pal.block(&SLATE)[Token::PrimaryRimHover as usize - CHROME_TOKENS],
        Srgb::black(0.35)
    );
    assert_eq!(
        custom_pal.block(&light_slate)[Token::PrimaryHovHi as usize - CHROME_TOKENS],
        Srgb::hex(0x44_66_88)
    );
    assert_ne!(
        custom_pal.block(&SLATE)[Token::PrimaryHovHi as usize - CHROME_TOKENS],
        Srgb::hex(0x44_66_88)
    );
    let over = Srgb::rgba(0, 0, 0, 2.0);
    let under = Srgb::rgba(0, 0, 0, -0.5);
    assert!(refusal(scheme(Token::Bg, over)).contains("opacity class"));
    assert!(refusal(scheme(Token::ShadowDrop, under)).contains("opacity class"));
    assert!(refusal(palette(Token::Accent, over)).contains("opacity class"));
    let nan = Srgb::rgba(0, 0, 0, f32::NAN);
    assert!(refusal(palette(Token::AccentSoft, nan)).contains("opacity class"));
}

/// What [`Unwinds`]'s view saw: the look outside, and the look after a
/// look's closure unwound.
static UNWOUND: Mutex<Option<(Look, Look)>> = Mutex::new(None);

/// A view whose `Ui::look` closure panics, caught inside the view.
#[derive(PartialEq)]
struct Unwinds;

impl Component for Unwinds {
    fn view(&self, ui: &mut Ui<'_>) {
        let outer = ui.current_look();
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            ui.look::<()>(Look::BARE, |_| panic!("inside a look"));
        }));
        assert!(unwound.is_err());
        *UNWOUND.lock().expect("one test") = Some((outer, ui.current_look()));
    }
}

/// `Ui::look` gives the outer look back when its closure unwinds.
#[test]
fn a_look_is_given_back_on_an_unwind() {
    let mut phases = Phases::new(Config::default(), || {}, Root::new(Unwinds));
    phases.set_viewport(64, 64, 1.0);
    let themes = {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<Unwinds>::set_look(&mut lease, themes.look()));
        themes
    };
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
    let (outer, after) = UNWOUND
        .lock()
        .expect("one test")
        .take()
        .expect("the view ran");
    assert_eq!(outer, themes.look());
    assert_ne!(outer, Look::BARE, "the control: the inner look differs");
    assert_eq!(after, outer, "given back");
}

/// The switches as actions, fired the way a button's click fires its
/// action: through a reducer's `ActionCx`.
#[test]
fn a_reducer_switches_each_axis() {
    let mut w = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = w.themes();
    let (square, slate, teal) = {
        let mut lease = w.phases.lease();
        let square = themes.add_feel(&mut lease, &SQUARE);
        let slate = themes.add_scheme(&mut lease, SLATE);
        (square, slate, themes.add_palette(&mut lease, TEAL))
    };
    w.phases.lease().fire(&themes.feel_action(square), ());
    assert_eq!(lanes(&w.frame()), [0, 0, 3]);
    w.phases.lease().fire(&themes.scheme_action(slate), ());
    let (visits, writes) = w.frame_palette();
    assert_eq!((visits.nodes_visited(), writes.len()), (0, 1));
    assert_eq!(writes[0].1.len(), CHROME_TOKENS + ACCENT_TOKENS);
    w.phases.lease().fire(&themes.palette_action(teal), ());
    let (_, writes) = w.frame_palette();
    assert_eq!(writes[0].0, u32::from(AccentBlock::AMBIENT.base()));
    let lease = w.phases.lease();
    assert_eq!(
        (
            themes.feel(&lease),
            themes.scheme(&lease),
            themes.palette(&lease)
        ),
        (square, slate, teal)
    );
}

/// What a window registers, in order, so each window gives the same ids.
fn register(lease: &mut Lease<'_>, themes: Themes) -> (FeelId, SchemeId, PaletteId) {
    let square = themes.add_feel(lease, &SQUARE);
    let slate = themes.add_scheme(lease, SLATE);
    (square, slate, themes.add_palette(lease, TEAL))
}

/// Step 4's scope: holding Rubber, its look taking a fixed chrome block
/// and the window's palette solved under that chrome's scheme, naming a
/// key and a Primary key, which draws accent tokens.
fn scope_step(lease: &mut Lease<'_>, themes: Themes, st: StateId<Model>) -> Look {
    let scope = themes.add_scope(lease, Some(FeelId::INSTALLED));
    let dark = SchemeId::INSTALLED;
    let chrome = themes.fixed_chrome(lease, dark).expect("room");
    let accent = themes.fixed_accent(lease, None, Some(dark)).expect("room");
    let look = scope.with_chrome(chrome).with_accent(accent);
    let keys = vec![Spec::new(10), Spec::new(11).finish(Finish::Primary)];
    lease.update(st, |model, marks| {
        model.scoped.set(marks, (Some(look), keys));
    });
    scope
}

/// The state after step `n`, on a fresh window's lease.
fn up_to(n: usize, lease: &mut Lease<'_>, themes: Themes, st: StateId<Model>) {
    let (square, slate, teal) = register(lease, themes);
    if n >= 1 {
        themes.set_scheme(lease, slate);
    }
    if n >= 2 {
        themes.set_palette(lease, teal);
    }
    if n >= 3 {
        themes.set_feel(lease, square);
    }
    if n >= 4 {
        let scope = scope_step(lease, themes, st);
        if n >= 5 {
            themes.set_scope_feel(lease, scope, None);
        }
    }
}

/// Incremental equals fresh across switches: after a scheme, a palette
/// and a feel switch, a scope with its own feel and a fixed block, and
/// that scope following the window's feel again, a fresh window set up
/// to the same state before its first frame has the same records, rows
/// and palette. Each step changes the contents; a fresh window a step
/// behind differs.
#[test]
fn incremental_equals_fresh_across_switches() {
    let mut live = Window::new(&THEME, &keys(), &[], 1.0);
    let themes = live.themes();
    let st = live.st;
    let (square, slate, teal) = register(&mut live.phases.lease(), themes);
    let mut last: Contents = live.contents();
    let mut check = |live: &Window, n: usize, step: &str| {
        let fresh = Window::with_setup(&THEME, &keys(), |lease, themes, st| {
            up_to(n, lease, themes, st);
        });
        let now = live.contents();
        assert!(now == fresh.contents(), "step {step}: the windows differ");
        assert!(now != last, "step {step}: nothing changed");
        last = now;
    };
    themes.set_scheme(&mut live.phases.lease(), slate);
    live.frame();
    check(&live, 1, "scheme");
    themes.set_palette(&mut live.phases.lease(), teal);
    live.frame();
    check(&live, 2, "palette");
    themes.set_feel(&mut live.phases.lease(), square);
    live.frame();
    check(&live, 3, "feel");
    let scope = scope_step(&mut live.phases.lease(), themes, st);
    live.frame();
    check(&live, 4, "a scope of its own, a fixed block");
    themes.set_scope_feel(&mut live.phases.lease(), scope, None);
    live.frame();
    check(&live, 5, "the scope follows the window's feel");
    let behind = Window::with_setup(&THEME, &keys(), |lease, themes, st| {
        up_to(4, lease, themes, st);
    });
    assert!(live.contents() != behind.contents(), "the control");
}
