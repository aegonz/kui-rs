//! The window's themes, headless: registration, the switches of each axis
//! (a scheme or palette switch writes the palette and runs no lane; a
//! feel switch re-runs only the readers of the cells it changes), scopes
//! with a feel of their own or the window's, fixed palette blocks, the
//! switches from a reducer, and incremental equals fresh across them.

mod common;

use common::{Contents, Model, Spec, Window};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::NodeId;
use kui_core::paint::CornerRadii;
use kui_core::phase::{BUILD, Lease, MEASURE, PAINT, StateId};
use kui_core::visits::Visits;
use kui_records::{PaletteEntry, QuadRec};
use kui_widgets::feel::{Fill, Layer, Layout, STATES, StateLook};
use kui_widgets::theme::{ACCENT_TOKENS, APP_SLOTS, CHROME_TOKENS, Srgb};
use kui_widgets::{
    Block, Feel, FeelId, Finish, Look, Palette, PaletteId, Part, Recipe, Scheme, SchemeId, State,
    Theme, Themes, Token,
};

const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

/// Soft Rubber's neutral key with squarer corners: another recipe in the
/// same layout.
static SQUARE_KEY: Recipe = Recipe {
    radius: CornerRadii::all(4.0),
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
};
/// Soft Rubber but its neutral key.
static SQUARE: Feel = Feel::RUBBER
    .derive("square")
    .with(Part::Key, Finish::Neutral, &SQUARE_KEY);

/// Soft Rubber's neutral key with half its corners.
static ROUND_KEY: Recipe = Recipe {
    radius: CornerRadii::all(8.0),
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
};
/// Soft Rubber but its neutral key, another way.
static ROUND: Feel = Feel::RUBBER
    .derive("round")
    .with(Part::Key, Finish::Neutral, &ROUND_KEY);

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
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
};
static WIDE_DOME: Recipe = Recipe {
    layout: &WIDE_LAYOUT,
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Primary)
};
/// Soft Rubber with every key finish in the larger room.
static WIDE: Feel = Feel::RUBBER.derive("wide").part(Part::Key, &WIDE_KEY).with(
    Part::Key,
    Finish::Primary,
    &WIDE_DOME,
);

/// Six faces: one over the key's cap.
static OVER_LAYERS: [Layer; 6] = [Layer::Face(Fill::Flat(Token::RubFaceHi)); 6];
/// A key drawing past its part's cap.
static OVER_KEY: Recipe = {
    let base = Feel::RUBBER.recipe(Part::Key, Finish::Neutral);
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
const SLATE: Scheme = Scheme::DARK_TITANIUM
    .derive("slate")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::PressLo, Srgb::hex(0x10_12_18));
/// Persimmon's teal sibling.
const TEAL: Palette = Palette::PERSIMMON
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

/// An id the window has not registered: one another window registered.
fn foreign_palette() -> PaletteId {
    let mut other = Window::new(&THEME, &[], &[], 1.0);
    let themes = other.themes();
    themes.add_palette(&mut other.phases.lease(), TEAL)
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
    assert_eq!(corners(&w), (13.0, 8.0, 8.0));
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
    assert_eq!(corners(&w), (13.0, 13.0, 13.0));
    assert!(themes.set_scope_feel(&mut w.phases.lease(), scope, Some(round)));
    assert_eq!(
        lanes(&w.frame()),
        [0, 0, 2],
        "its own again: its keys alone"
    );
    assert_eq!(corners(&w), (13.0, 8.0, 8.0));
    assert_eq!(quads(&w, &k[5..]), inner, "back to the records they had");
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
    assert_eq!((corner(&w, k[0]), corner(&w, k[1])), (4.0, 13.0));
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
    assert!(themes.set_scheme(&mut w.phases.lease(), slate));
    let (visits, writes) = w.frame_palette();
    assert_eq!(visits.nodes_visited(), 0, "no lane runs");
    assert_eq!(writes.len(), 1, "one range");
    assert_eq!(
        (writes[0].0, writes[0].1.len()),
        (1, CHROME_TOKENS + ACCENT_TOKENS)
    );
    assert_eq!(
        slots(&writes[0], Block::CHROME.base(), CHROME_TOKENS),
        SLATE.entries()
    );
    assert_eq!(
        slots(&writes[0], Block::ACCENT.base(), ACCENT_TOKENS),
        Palette::PERSIMMON.entries(&SLATE)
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
    assert_eq!(writes[0].0, u32::from(Block::ACCENT.base()));
    assert_eq!(
        writes[0].1,
        TEAL.entries(&SLATE),
        "the accent block alone, under the held scheme"
    );
    assert!(!themes.set_scheme(&mut w.phases.lease(), slate), "held");
    assert!(!themes.set_palette(&mut w.phases.lease(), teal), "held");
    let (visits, writes) = w.frame_palette();
    assert_eq!((visits.nodes_visited(), writes.len()), (0, 0), "nothing");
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
        let accent = themes.fixed_accent(&mut lease, teal);
        (slate, teal, chrome.expect("room"), accent.expect("room"))
    };
    let base = Block::ACCENT.base() + ACCENT_TOKENS as u16;
    assert_eq!(chrome.base(), base, "after the ambient blocks");
    assert_eq!(accent.base(), base + CHROME_TOKENS as u16);
    let look = themes.look().with_chrome(chrome).with_accent(accent);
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
        Scheme::DARK_TITANIUM.entries(),
        "the fixed chrome kept its scheme"
    );
    assert_ne!(TEAL.entries(&SLATE), TEAL.entries(&Scheme::DARK_TITANIUM));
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
        (u32::from(Block::ACCENT.base()), ACCENT_TOKENS),
        "the fixed blocks are left"
    );
}

/// Fixed blocks fit below the app's slots: four chrome blocks, then
/// none; an id not registered gives none.
#[test]
fn fixed_blocks_stop_below_the_apps_slots() {
    let foreign = foreign_palette();
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    let mut last = None;
    for _ in 0..4 {
        last = themes.fixed_chrome(&mut lease, SchemeId::INSTALLED);
        assert!(last.is_some());
    }
    let end = usize::from(last.expect("room").base()) + CHROME_TOKENS;
    assert!(end <= usize::from(APP_SLOTS));
    assert!(end + CHROME_TOKENS > usize::from(APP_SLOTS));
    assert_eq!(themes.fixed_chrome(&mut lease, SchemeId::INSTALLED), None);
    assert_eq!(themes.fixed_accent(&mut lease, foreign), None);
}

/// Registering the same static feel, or an equal scheme or palette, again
/// gives its id; an id not registered switches nothing.
#[test]
fn registering_again_gives_the_same_id() {
    let foreign = foreign_palette();
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    assert_eq!(themes.add_feel(&mut lease, Feel::RUBBER), FeelId::INSTALLED);
    let square = themes.add_feel(&mut lease, &SQUARE);
    assert_ne!(square, FeelId::INSTALLED);
    assert_eq!(themes.add_feel(&mut lease, &SQUARE), square);
    assert_eq!(
        themes.add_scheme(&mut lease, Scheme::DARK_TITANIUM),
        SchemeId::INSTALLED
    );
    let slate = themes.add_scheme(&mut lease, SLATE);
    assert_ne!(slate, SchemeId::INSTALLED);
    assert_eq!(themes.add_scheme(&mut lease, SLATE), slate);
    assert_eq!(
        themes.add_palette(&mut lease, Palette::PERSIMMON),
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
    static OVER: Feel = Feel::RUBBER
        .derive("over")
        .with(Part::Key, Finish::Neutral, &OVER_KEY);
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    themes.add_feel(&mut w.phases.lease(), &OVER);
}

/// A removed scope is no longer one of the themes'; the root's is never
/// removed.
#[test]
fn a_scope_is_removed_but_the_roots() {
    let mut w = Window::new(&THEME, &[], &[], 1.0);
    let themes = w.themes();
    let mut lease = w.phases.lease();
    let scope = themes.add_scope(&mut lease, None);
    assert!(
        !themes.remove_scope(&mut lease, themes.look()),
        "the root's"
    );
    assert!(themes.set_scope_feel(&mut lease, scope, None));
    assert!(themes.remove_scope(&mut lease, scope));
    assert!(!themes.remove_scope(&mut lease, scope), "removed already");
    assert!(!themes.set_scope_feel(&mut lease, scope, None));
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
    assert_eq!(writes[0].0, u32::from(Block::ACCENT.base()));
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

/// Step 4's scope: holding Rubber, its look taking a fixed chrome block,
/// naming one key.
fn scope_step(lease: &mut Lease<'_>, themes: Themes, st: StateId<Model>) -> Look {
    let scope = themes.add_scope(lease, Some(FeelId::INSTALLED));
    let chrome = themes
        .fixed_chrome(lease, SchemeId::INSTALLED)
        .expect("room");
    let look = scope.with_chrome(chrome);
    lease.update(st, |model, marks| {
        model.scoped.set(marks, (Some(look), vec![Spec::new(10)]));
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
