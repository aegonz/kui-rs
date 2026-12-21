//! The open part registry on a window's phases, headless (ADR-055
//! decisions 11 and 12): a declared part draws its feel's row; a part
//! without one draws its fallback's in the same finish, with no effects
//! and its own room; a feel switch rewrites every registered catalog's
//! cells; the install checks; the sealed path; and a read of a part whose
//! catalog is not registered.
//!
//! Each test's reader records what a scope gave it in this thread's lists
//! (each test runs on its own thread, and the phases run its lanes there).

use std::cell::RefCell;
use std::ptr;

use kui_core::anim::Curve as FxCurve;
use kui_core::layout::Size;
use kui_core::node::{CatalogId, MountSpec, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, MEASURE, MeasureCx, PAINT, PROPS, PaintCx, Phases, Rd, lane};
use kui_core::visits::Visits;
use kui_records::FrameDelta;

use crate::catalog::{Catalog, PartId, PartSpec, Shape, room};
use crate::feel::{
    CatalogLook, Corners, EMPTY, FINISHES, Feel, Finish, Kernel, Layout, Part, PartRow, Recipe,
};
use crate::fx::{Ambient, AmbientKind, Anchor, Blend, EffectSet, Emitter, Sprite, States};
use crate::look::{
    Look, RELEASE_UNREGISTERED, Theme, UNREGISTERED_HERE, WidgetProps, unregistered_reads,
};
use crate::panels;
use crate::probe;
use crate::theme::AccentBlock;
use crate::themes::{SchemeId, Themes};
use crate::{Component, Lay, Ui, Widget};

mod generic;
mod lent_rooms;

const APP_ID: CatalogId = CatalogId::app(0);
const REQUIRED_ID: CatalogId = CatalogId::app(1);

/// An app catalog: a key the test feels style, a part that lends KEY's
/// row in a room of its own, and a well that lends SUNKEN's.
static APP_SPECS: [PartSpec; 3] = [
    PartSpec::new(5, &room::KEY)
        .interactive(Part::FOCUS_RING.id())
        .falls_back_to(Part::KEY.id())
        .named("STYLED", PartId::of(APP_ID, 0)),
    PartSpec::new(5, &room::COMPACT)
        .falls_back_to(Part::KEY.id())
        .toned(&[Finish::Primary])
        .named("LENT", PartId::of(APP_ID, 1)),
    PartSpec::new(3, &room::WELL)
        .falls_back_to(Part::SUNKEN.id())
        .named("WELL", PartId::of(APP_ID, 2)),
];
static APP: Catalog = Catalog::new(APP_ID, "app", &[], &APP_SPECS);
/// Another catalog under the app catalog's id.
static APP_TWIN: Catalog = Catalog::new(APP_ID, "app twin", &[], &APP_SPECS);

const STYLED: Part = APP.at(0);
const LENT: Part = APP.at(1);
const WELL: Part = APP.at(2);

/// A catalog of required parts, one of each shape.
static REQUIRED_SPECS: [PartSpec; 3] = [
    PartSpec::new(4, &room::WELL).named("REQUIRED_BOX", PartId::of(REQUIRED_ID, 0)),
    PartSpec::new(1, &room::NONE)
        .shaped(Shape::Ring)
        .named("REQUIRED_RING", PartId::of(REQUIRED_ID, 1)),
    PartSpec::new(1, &room::NONE)
        .shaped(Shape::FlushRing)
        .named("REQUIRED_FLUSH", PartId::of(REQUIRED_ID, 2)),
];
static REQUIRED: Catalog = Catalog::new(REQUIRED_ID, "required", &[], &REQUIRED_SPECS);

const REQUIRED_BOX: Part = REQUIRED.at(0);
const REQUIRED_RING: Part = REQUIRED.at(1);
const REQUIRED_FLUSH: Part = REQUIRED.at(2);

/// The probe key with other corners: the styled part's recipe.
static STYLED_KEY: Recipe = Recipe {
    radius: Corners::all(9.0),
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
/// The same with still other corners: the second feel's.
static STYLED_KEY_2: Recipe = Recipe {
    radius: Corners::all(11.0),
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};

static APP_ROWS: [Option<PartRow>; 1] = [Some(PartRow::all(&STYLED_KEY))];
static APP_LOOK: CatalogLook = CatalogLook::new(&APP, &APP_ROWS);
/// The same rows in another look.
static APP_ROWS_SAME: [Option<PartRow>; 1] = [Some(PartRow::all(&STYLED_KEY))];
static APP_LOOK_SAME: CatalogLook = CatalogLook::new(&APP, &APP_ROWS_SAME);
static APP_ROWS_2: [Option<PartRow>; 1] = [Some(PartRow::all(&STYLED_KEY_2))];
static APP_LOOK_2: CatalogLook = CatalogLook::new(&APP, &APP_ROWS_2);

/// The probe feel, styling the app catalog's key.
static STYLING: Feel = probe::FEEL.derive("styling").with_catalog(&APP_LOOK);
/// The same rows through another feel and look.
static STYLING_SAME: Feel = probe::FEEL
    .derive("styling same")
    .with_catalog(&APP_LOOK_SAME);
/// The styling feel with another recipe for the app key alone.
static STYLING_2: Feel = STYLING.derive("styling 2").with_catalog(&APP_LOOK_2);

/// A drift on a Primary part at rest.
static DRIFT: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 8,
            speed: [6.0, 18.0],
            cone: [240.0, 300.0],
            gravity: -4.0,
            drag: 1.0,
            size: [6.0, 2.0],
            fade: FxCurve::EaseOut,
            token: crate::Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_000,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};
static DRIFT_FX: EffectSet = EffectSet::NONE.ambient(&DRIFT);

/// The app key's row with a drift in Primary: the same recipes as
/// [`APP_ROWS`].
static AMBIENT_ROWS: [Option<PartRow>; 1] = [Some(PartRow::all(&STYLED_KEY).with_fx([
    &EffectSet::NONE,
    &DRIFT_FX,
    &EffectSet::NONE,
    &EffectSet::NONE,
    &EffectSet::NONE,
]))];
static AMBIENT_LOOK: CatalogLook = CatalogLook::new(&APP, &AMBIENT_ROWS);
/// The styling feel whose app key drifts: no recipe differs.
static AMBIENT: Feel = probe::FEEL.derive("ambient").with_catalog(&AMBIENT_LOOK);

/// The probe feel with a drift on its Primary key.
static GLOW: Feel = probe::FEEL
    .derive("glow")
    .fx(Part::KEY, Finish::Primary, &DRIFT_FX);

/// The probe feel styling the required catalog: its rows are the probe's
/// raised box, focus ring and segment ring.
static REQUIRED_ROWS: [Option<PartRow>; 3] = [
    Some(PartRow::all(
        probe::FEEL.recipe(Part::RAISED, Finish::Neutral),
    )),
    Some(PartRow::all(
        probe::FEEL.recipe(Part::FOCUS_RING, Finish::Neutral),
    )),
    Some(PartRow::all(
        probe::FEEL.recipe(Part::SEGMENT_RING, Finish::Neutral),
    )),
];
static REQUIRED_LOOK: CatalogLook = CatalogLook::new(&REQUIRED, &REQUIRED_ROWS);
static COVERING: Feel = probe::FEEL.derive("covering").with_catalog(&REQUIRED_LOOK);

/// The app catalog's lent part given KEY's recipes as its own row, so
/// its layout is KEY's, not its room; the key as before.
static LENT_OWN_ROWS: [Option<PartRow>; 2] = [
    Some(PartRow::all(&STYLED_KEY)),
    Some(PartRow::of([
        probe::FEEL.recipe(Part::KEY, Finish::ALL[0]),
        probe::FEEL.recipe(Part::KEY, Finish::ALL[1]),
        probe::FEEL.recipe(Part::KEY, Finish::ALL[2]),
        probe::FEEL.recipe(Part::KEY, Finish::ALL[3]),
        probe::FEEL.recipe(Part::KEY, Finish::ALL[4]),
    ])),
];
static LENT_OWN_LOOK: CatalogLook = CatalogLook::new(&APP, &LENT_OWN_ROWS);
static STYLING_LENT: Feel = probe::FEEL
    .derive("styling lent")
    .with_catalog(&LENT_OWN_LOOK);

/// A look of the twin catalog, which shares the app catalog's id.
static TWIN_LOOK: CatalogLook = CatalogLook::new(&APP_TWIN, &APP_ROWS);
static TWIN_STYLING: Feel = probe::FEEL.derive("twin").with_catalog(&TWIN_LOOK);

/// The app catalog again, at another address: what each use of a catalog
/// declared as a `const` is.
static APP_AGAIN: Catalog = Catalog::new(APP_ID, "app", &[], &APP_SPECS);
static AGAIN_LOOK: CatalogLook = CatalogLook::new(&APP_AGAIN, &APP_ROWS);
static AGAIN_STYLING: Feel = probe::FEEL.derive("again").with_catalog(&AGAIN_LOOK);

const _: () = assert!(STYLING.fits() && STYLING_2.fits() && AMBIENT.fits() && GLOW.fits());
const _: () = assert!(COVERING.fits() && STYLING_LENT.fits() && TWIN_STYLING.fits());
const _: () = assert!(AGAIN_STYLING.fits());

/// What a reader was given in Paint: its part, the finish, the recipe and
/// the layout.
type Seen = (Part, Finish, &'static Recipe, &'static Layout);

thread_local! {
    /// Every reader's reads in Paint, in order.
    static SEEN: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
    /// Every reader's layout read in Measure.
    static MEASURED: RefCell<Vec<(Part, Size)>> = const { RefCell::new(Vec::new()) };
}

/// The reads recorded since the last call.
fn seen() -> Vec<Seen> {
    SEEN.with_borrow_mut(std::mem::take)
}

/// A node that reads `part`'s layout in Measure and its recipe in every
/// finish and its layout in Paint, through its look, and draws nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reader {
    part: Part,
}

struct ReaderBody;

impl Body for ReaderBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let w = rd.widget::<Reader>();
        let min = w.look.layout(rd, w.part).min;
        MEASURED.with_borrow_mut(|m| m.push((w.part, min)));
        cx.constraints()
            .constrain(Size::new(min.width.max(4.0), min.height.max(4.0)))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let w = rd.widget::<Reader>();
        let layout = w.look.layout(rd, w.part);
        SEEN.with_borrow_mut(|seen| {
            for finish in Finish::ALL {
                seen.push((w.part, finish, w.look.recipe(rd, w.part, finish), layout));
            }
        });
    }
}

impl Widget for Reader {
    type Body = ReaderBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::of(CatalogId::TEST, 236)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> ReaderBody {
        ReaderBody
    }
}

/// A reader per part, in a column: under the window's scope, or under
/// `sealed` when it is set.
#[derive(PartialEq)]
struct Board {
    parts: Vec<Part>,
    sealed: Option<Look>,
}

impl Board {
    fn of(parts: &[Part]) -> Self {
        Self {
            parts: parts.to_vec(),
            sealed: None,
        }
    }
}

impl Board {
    fn readers(&self, ui: &mut Ui<'_>) {
        for (i, &part) in self.parts.iter().enumerate() {
            ui.add(Reader { part }.key(i as u64));
        }
    }
}

impl Component for Board {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().show(|ui| match self.sealed {
            Some(look) => ui.look(look, |ui| self.readers(ui)),
            None => self.readers(ui),
        });
    }
}

/// A window of `board` under `feel` with `catalogs` registered, past its
/// first frame.
struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
}

impl Window {
    fn new(feel: &'static Feel, catalogs: &[&'static Catalog], board: Board) -> Self {
        let theme = Theme::new(probe::SCHEME, probe::PALETTE, feel);
        let config = Config {
            nodes: 256,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(256, 2_048, 1.0);
        let themes = theme.install_with(&mut unrooted.lease(), catalogs);
        let mut phases = unrooted.root(themes.root(board));
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        delta.reset();
        Self {
            phases,
            themes,
            delta,
        }
    }

    /// Switch the window's feel to `feel` (registered here) and run the
    /// frame; what it visited.
    fn switch(&mut self, feel: &'static Feel) -> Visits {
        let id = self.themes.add_feel(&mut self.phases.lease(), feel);
        let before = self.phases.visits();
        assert!(self.themes.set_feel(&mut self.phases.lease(), id));
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }
}

/// Every part of `catalogs`, catalog 0's first.
fn every_part(catalogs: &[&'static Catalog]) -> Vec<Part> {
    Part::ALL
        .iter()
        .copied()
        .chain(catalogs.iter().flat_map(|c| c.parts().iter().map(Part::of)))
        .collect()
}

/// A feel whose every row, in every catalog registered here and every
/// finish, is a recipe of its own (the probe's, with its own corners), but
/// the app well's, which lends SUNKEN's. Leaked for the test's life.
fn unique_feel() -> &'static Feel {
    let mut n = 0.0_f32;
    let mut row = |part: Part| -> PartRow {
        PartRow::of(std::array::from_fn(|f| {
            n += 0.25;
            let recipe: &'static Recipe = Box::leak(Box::new(Recipe {
                radius: Corners::all(n),
                ..*probe::FEEL.recipe(part, Finish::ALL[f])
            }));
            recipe
        }))
    };
    let mut feel = probe::FEEL.derive("unique");
    for &part in Part::ALL {
        feel = feel.row(part, row(part));
    }
    for catalog in [&panels::CATALOG, &APP] {
        let rows: Vec<Option<PartRow>> = catalog
            .parts()
            .iter()
            .map(Part::of)
            .map(|part| (!part.is(WELL)).then(|| row(part)))
            .collect();
        let look: &'static CatalogLook = Box::leak(Box::new(CatalogLook::new(
            catalog,
            Box::leak(rows.into_boxed_slice()),
        )));
        feel = feel.with_catalog(look);
    }
    assert!(feel.fits());
    Box::leak(Box::new(feel))
}

/// A part the feel styles draws the feel's row, not its fallback's.
#[test]
fn declared_part_draws_feel_row() {
    let _w = Window::new(&STYLING, &[&APP], Board::of(&[STYLED]));
    let seen = seen();
    assert_eq!(seen.len(), FINISHES);
    for (part, finish, recipe, layout) in seen {
        assert!(
            ptr::eq(recipe, &raw const STYLED_KEY),
            "{part:?} {finish:?} draws the feel's row"
        );
        assert!(
            ptr::eq(layout, STYLED_KEY.layout),
            "{part:?}'s row's layout"
        );
    }
    assert!(
        !ptr::eq(
            STYLING.recipe(Part::KEY, Finish::Neutral),
            &raw const STYLED_KEY
        ),
        "control: the fallback's recipe is another"
    );
}

/// A part the feel does not style draws its fallback's recipe in the
/// finish asked for, so a toned fallback keeps its tone.
#[test]
fn fallback_keeps_finish() {
    let _w = Window::new(&probe::FEEL, &[&APP], Board::of(&[STYLED, LENT]));
    let seen = seen();
    assert_eq!(seen.len(), 2 * FINISHES);
    for (part, finish, recipe, _) in seen {
        assert!(
            ptr::eq(recipe, probe::FEEL.recipe(Part::KEY, finish)),
            "{part:?} {finish:?} draws KEY's {finish:?} recipe"
        );
        assert!(ptr::eq(
            probe::FEEL.recipe(part, finish),
            probe::FEEL.recipe(Part::KEY, finish)
        ));
    }
    assert!(
        !ptr::eq(
            probe::FEEL.recipe(Part::KEY, Finish::Primary),
            probe::FEEL.recipe(Part::KEY, Finish::Neutral)
        ),
        "control: KEY's Primary is its own recipe"
    );
}

/// A fallback lends its recipes and never its effects.
#[test]
fn fallback_lends_no_effects() {
    assert!(
        ptr::eq(
            GLOW.effect_set(Part::KEY, Finish::Primary),
            &raw const DRIFT_FX
        ),
        "control: KEY's Primary drifts"
    );
    for part in [STYLED, LENT] {
        for finish in Finish::ALL {
            assert!(
                ptr::eq(GLOW.recipe(part, finish), GLOW.recipe(Part::KEY, finish)),
                "{part:?} {finish:?} lends KEY's recipe"
            );
            assert!(
                *GLOW.effect_set(part, finish) == EffectSet::NONE,
                "{part:?} {finish:?} lends no effect"
            );
            assert!(GLOW.ambient(part, finish).is_none());
        }
    }
}

/// A lent row's layout is the part's own room, in Measure and Paint, not
/// the fallback's layout.
#[test]
fn lent_part_keeps_its_room() {
    let _w = Window::new(&probe::FEEL, &[&APP], Board::of(&[LENT]));
    let key_min = probe::FEEL.layout(Part::KEY).min;
    assert_ne!(room::COMPACT.min, key_min, "control: the rooms differ");
    assert!(ptr::eq(probe::FEEL.layout(LENT), &raw const room::COMPACT));
    let measured = MEASURED.with_borrow_mut(std::mem::take);
    assert_eq!(
        measured,
        vec![(LENT, room::COMPACT.min)],
        "LENT measures at its room"
    );
    let seen = seen();
    assert_eq!(seen.len(), FINISHES);
    for (_, _, _, layout) in seen {
        assert!(
            ptr::eq(layout, &raw const room::COMPACT),
            "LENT paints in its room"
        );
    }
}

/// A feel switch that changes an app part's row alone repaints that
/// part's reader alone, with the new recipe.
#[test]
fn feel_switch_repaints_declared_part_only() {
    let mut w = Window::new(&STYLING, &[&APP], Board::of(&[Part::KEY, STYLED, LENT]));
    assert_eq!(seen().len(), 3 * FINISHES);
    let visits = w.switch(&STYLING_2);
    assert_eq!(visits.lane(MEASURE), 0);
    assert_eq!(visits.lane(PAINT), 1, "only the app key's reader repaints");
    let seen = seen();
    assert_eq!(seen.len(), FINISHES);
    for (part, finish, recipe, _) in seen {
        assert_eq!(part, STYLED);
        assert!(
            ptr::eq(recipe, &raw const STYLED_KEY_2),
            "{finish:?} reads the new row"
        );
    }
}

/// Three catalogs' cells hold, at every part and finish, exactly the
/// feel's row for that part: each styled one its own recipe.
#[test]
fn catalog_slices_exact() {
    let feel = unique_feel();
    let catalogs: [&'static Catalog; 2] = [&panels::CATALOG, &APP];
    let parts = every_part(&catalogs);
    let _w = Window::new(feel, &catalogs, Board::of(&parts));
    let seen = seen();
    assert_eq!(seen.len(), parts.len() * FINISHES);
    let mut own = std::collections::HashSet::new();
    for (part, finish, recipe, layout) in seen {
        assert!(
            ptr::eq(recipe, feel.recipe(part, finish)),
            "{part:?} {finish:?} reads its own cell"
        );
        assert!(ptr::eq(layout, feel.layout(part)), "{part:?}'s layout cell");
        if feel.styles(part) {
            assert!(
                own.insert(ptr::from_ref(recipe)),
                "{part:?} {finish:?}'s recipe is its own"
            );
        }
    }
    assert_eq!(own.len(), (parts.len() - 1) * FINISHES, "every styled cell");
    assert!(!feel.styles(WELL), "control: the well is lent");
}

/// Two catalogs with one id stop the install.
#[test]
#[should_panic(expected = "one owner per catalog id")]
fn duplicate_catalog_id_panics() {
    let _w = Window::new(&probe::FEEL, &[&APP, &APP_TWIN], Board::of(&[]));
}

/// The control: one catalog listed twice registers once.
#[test]
fn one_catalog_listed_twice_registers_once() {
    let _w = Window::new(&STYLING, &[&APP, &APP], Board::of(&[STYLED]));
    assert_eq!(seen().len(), FINISHES);
}

/// A feel that lacks a required part of a registered catalog stops the
/// install.
#[test]
#[should_panic(expected = "a required part of catalog \"required\"")]
fn required_part_refused_at_install() {
    let _w = Window::new(&probe::FEEL, &[&REQUIRED], Board::of(&[]));
}

/// The same feel added after the install stops too.
#[test]
#[should_panic(expected = "a required part of catalog \"required\"")]
fn required_part_refused_at_add_feel() {
    let mut w = Window::new(&COVERING, &[&REQUIRED], Board::of(&[]));
    let _ = w.switch(&probe::FEEL);
}

/// The control: a feel that styles the required parts installs and draws
/// them.
#[test]
fn a_covering_feel_installs() {
    let _w = Window::new(
        &COVERING,
        &[&REQUIRED],
        Board::of(&[REQUIRED_BOX, REQUIRED_RING, REQUIRED_FLUSH]),
    );
    let seen = seen();
    assert_eq!(seen.len(), 3 * FINISHES);
    for (part, finish, recipe, _) in seen {
        let want = if part.is(REQUIRED_BOX) {
            Part::RAISED
        } else if part.is(REQUIRED_RING) {
            Part::FOCUS_RING
        } else {
            Part::SEGMENT_RING
        };
        assert!(
            ptr::eq(recipe, probe::FEEL.recipe(want, Finish::Neutral)),
            "{part:?} {finish:?} draws its row, {want:?}'s Neutral recipe"
        );
    }
}

/// A sealed look reads the same row as the window's scope for every part
/// of every registered catalog, styled or lent.
#[test]
fn sealed_equals_scope() {
    let feel = unique_feel();
    let catalogs: [&'static Catalog; 2] = [&panels::CATALOG, &APP];
    let parts = every_part(&catalogs);
    let _scoped = Window::new(feel, &catalogs, Board::of(&parts));
    let scoped = seen();
    let _sealed = Window::new(
        &probe::FEEL,
        &catalogs,
        Board {
            parts,
            sealed: Some(Look::sealed(feel)),
        },
    );
    let sealed = seen();
    assert_eq!(sealed.len(), scoped.len());
    for (s, c) in sealed.iter().zip(&scoped) {
        assert_eq!((s.0, s.1), (c.0, c.1));
        assert!(ptr::eq(s.2, c.2), "{:?} {:?}: one recipe", s.0, s.1);
        assert!(ptr::eq(s.3, c.3), "{:?}: one layout", s.0);
    }
}

/// A part of a catalog the window did not register stops a debug build.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "its catalog is not registered")]
fn unregistered_catalog_debug_panics() {
    let _w = Window::new(&probe::FEEL, &[], Board::of(&[WELL]));
}

/// A release build draws the part's declared fallback in its own room,
/// and counts the read.
#[test]
fn unregistered_catalog_release_draws_the_fallback() {
    RELEASE_UNREGISTERED.set(true);
    let (before, here) = (unregistered_reads(), UNREGISTERED_HERE.get());
    let _w = Window::new(&STYLING, &[], Board::of(&[WELL, LENT, STYLED]));
    RELEASE_UNREGISTERED.set(false);
    // Each reader: its layout in Measure and Paint, its recipe in five
    // finishes.
    assert_eq!(
        UNREGISTERED_HERE.get() - here,
        3 * (2 + 5),
        "each read counts"
    );
    assert!(
        unregistered_reads() >= before + 21,
        "in the public count too"
    );
    let seen = seen();
    assert_eq!(seen.len(), 3 * FINISHES);
    for (part, finish, recipe, layout) in seen {
        let fallback = part.fallback().expect("each app part names a fallback");
        assert!(
            ptr::eq(recipe, STYLING.recipe(fallback, finish)),
            "{part:?} {finish:?} draws {fallback:?}'s recipe"
        );
        assert!(ptr::eq(layout, part.room()), "{part:?} keeps its room");
    }
}

/// A release build draws a required part of an unregistered catalog as
/// the kernel part of its shape: BASE for a box, FOCUS_RING for a ring,
/// nothing for a flush ring.
#[test]
fn unregistered_required_part_draws_kernel() {
    RELEASE_UNREGISTERED.set(true);
    let here = UNREGISTERED_HERE.get();
    let _w = Window::new(
        &probe::FEEL,
        &[],
        Board::of(&[REQUIRED_BOX, REQUIRED_RING, REQUIRED_FLUSH]),
    );
    RELEASE_UNREGISTERED.set(false);
    assert_eq!(
        UNREGISTERED_HERE.get() - here,
        3 * (2 + 5),
        "each read counts"
    );
    let seen = seen();
    assert_eq!(seen.len(), 3 * FINISHES);
    for (part, finish, recipe, layout) in seen {
        let want: &Recipe = match part.shape() {
            Shape::Box => probe::FEEL.recipe(Part::BASE, finish),
            Shape::Ring => probe::FEEL.recipe(Part::FOCUS_RING, finish),
            Shape::FlushRing => &EMPTY,
        };
        assert!(ptr::eq(recipe, want), "{part:?} {finish:?}'s stand-in");
        assert!(ptr::eq(layout, part.room()), "{part:?} keeps its room");
    }
}

/// An app catalog's ambient effect counts in `idles`; a still feel idles.
#[test]
fn catalog_ambient_breaks_idles() {
    assert!(STYLING.idles(), "control: no ambient effect");
    assert!(!AMBIENT.idles(), "the app key's drift plays");
    assert!(AMBIENT.derive("still").still().idles());
    assert!(AMBIENT.derive("no fx").no_fx().idles());
    assert!(
        AMBIENT
            .derive("fx from")
            .fx_from(&STYLING.derive("quiet").no_fx())
            .idles(),
        "a feel whose looks' effects are off turns them off"
    );
    assert!(
        !AMBIENT.derive("fx from").fx_from(&STYLING).idles(),
        "a catalog look carries its parts' effects: catalog 0's table is copied, the look's \
         drift stays"
    );
    assert_eq!(
        *AMBIENT.effect_set(STYLED, Finish::Primary),
        DRIFT_FX,
        "control: the look's drift"
    );
    let quiet = AMBIENT.derive("no fx").no_fx();
    for finish in Finish::ALL {
        assert_eq!(
            *quiet.effect_set(STYLED, finish),
            EffectSet::NONE,
            "{finish:?}: no_fx turns the look's effects off too"
        );
    }
}

/// A switch that changes only an app part's ambient effect asks one full
/// `Props` pass, and draws nothing new.
#[test]
fn catalog_ambient_switch_props_pass() {
    let mut w = Window::new(&STYLING, &[&APP], Board::of(&[STYLED, Part::KEY]));
    let _ = seen();
    let same = w.switch(&STYLING_SAME);
    assert_eq!(
        (same.lane(PAINT), same.lane(PROPS)),
        (0, 0),
        "control: the same rows and effects run neither lane"
    );
    let ambient = w.switch(&AMBIENT);
    assert_eq!(ambient.lane(PAINT), 0, "no recipe changed");
    assert!(ambient.lane(PROPS) > 0, "the ambient switch runs Props");
    assert!(
        STYLING.same_ambient(&STYLING_SAME),
        "control: no effects either side"
    );
    assert!(
        !probe::FEEL.same_ambient(&AMBIENT) && !AMBIENT.same_ambient(&probe::FEEL),
        "a look's drift on one side only differs"
    );
}

/// The probe's row for catalog-0 part `part`.
fn probe_row(part: Part) -> PartRow {
    PartRow::of(std::array::from_fn(|f| {
        probe::FEEL.recipe(part, Finish::ALL[f])
    }))
}

/// The probe's kernel rows.
fn probe_kernel() -> Kernel {
    Kernel {
        key: probe_row(Part::KEY),
        focus_ring: probe_row(Part::FOCUS_RING),
        field_ring: probe_row(Part::FIELD_RING),
        base: probe_row(Part::BASE),
        sunken: probe_row(Part::SUNKEN),
        raised: probe_row(Part::RAISED),
        float: probe_row(Part::FLOAT),
    }
}

/// A feel of the probe's kernel and its catalog-0 required rows alone:
/// every other catalog-0 part lends its fallback's row. Its KEY drifts in
/// Primary.
fn bare() -> Feel {
    bare_of(&probe_kernel())
}

/// [`bare`] over `kernel`: the probe's rows for catalog 0's other
/// required parts.
fn bare_of(kernel: &Kernel) -> Feel {
    let mut feel = Feel::new("bare", *kernel, probe::SCROLL_METRICS);
    for &part in Part::ALL {
        if part.required() && !feel.styles(part) {
            feel = feel.row(part, probe_row(part));
        }
    }
    feel.fx(Part::KEY, Finish::Primary, &DRIFT_FX)
}

/// Catalog 0's lent rows: each part the feel does not style draws its
/// fallback's recipe in each finish, with no effects, in its own room; a
/// new fallback row moves it along; a feel switch and a sealed look read
/// the same.
#[test]
fn catalog0_lent_row_follows_the_rule() {
    let bare: &'static Feel = Box::leak(Box::new(bare()));
    assert!(bare.fits(), "the kernel and the required rows fit");
    assert!(
        !Feel::new("kernel", probe_kernel(), probe::SCROLL_METRICS).fits(),
        "control: a kernel alone lacks catalog 0's other required parts"
    );
    let lent: Vec<Part> = Part::ALL
        .iter()
        .copied()
        .filter(|p| !p.required())
        .collect();
    assert_eq!(lent.len(), 17, "control: 7 + A4's 10 lent parts");
    assert_eq!(
        *bare.effect_set(Part::KEY, Finish::Primary),
        DRIFT_FX,
        "control: KEY's Primary drifts"
    );
    assert!(
        !ptr::eq(Part::MICRO_KEY.room(), bare.layout(Part::KEY)),
        "control: MICRO_KEY's room is not KEY's layout"
    );
    for &part in &lent {
        let fallback = part.fallback().expect("a lent part has a fallback");
        assert!(!bare.styles(part), "{part:?} is lent");
        assert!(
            ptr::eq(bare.layout(part), part.room()),
            "{part:?} keeps its room"
        );
        for finish in Finish::ALL {
            assert!(
                ptr::eq(bare.recipe(part, finish), bare.recipe(fallback, finish)),
                "{part:?} {finish:?} draws {fallback:?}'s"
            );
            assert_eq!(
                *bare.effect_set(part, finish),
                EffectSet::NONE,
                "{part:?} {finish:?} lends no effect"
            );
        }
    }
    // Another feel's effects for a part this feel lends stay out.
    let other = bare.derive("other").row(
        Part::MICRO_KEY,
        probe_row(Part::MICRO_KEY).with_fx([&DRIFT_FX; FINISHES]),
    );
    assert_eq!(
        *other.effect_set(Part::MICRO_KEY, Finish::Primary),
        DRIFT_FX
    );
    let copied = bare.derive("copied").fx_from(&other);
    for finish in Finish::ALL {
        assert_eq!(
            *copied.effect_set(Part::MICRO_KEY, finish),
            EffectSet::NONE,
            "{finish:?}: fx_from brings no effect to a lent part"
        );
    }
    // A new KEY row moves the parts that lend it.
    let keyed: Vec<Part> = lent
        .iter()
        .copied()
        .filter(|p| p.fallback().is_some_and(|f| f.is(Part::KEY)))
        .collect();
    assert_eq!(keyed.len(), 5, "control: the five KEY lenders");
    let moved: &'static Feel = Box::leak(Box::new(
        bare.derive("moved")
            .row(Part::KEY, PartRow::all(&STYLED_KEY)),
    ));
    for finish in Finish::ALL {
        for &part in &keyed {
            assert!(ptr::eq(moved.recipe(part, finish), &raw const STYLED_KEY));
        }
    }
    let mut w = Window::new(bare, &[], Board::of(&lent));
    let seen_bare = seen();
    assert_eq!(seen_bare.len(), lent.len() * FINISHES);
    for (part, finish, recipe, layout) in seen_bare {
        assert!(
            ptr::eq(recipe, bare.recipe(part, finish)),
            "{part:?} {finish:?}'s cell"
        );
        assert!(ptr::eq(layout, part.room()), "{part:?}'s layout cell");
    }
    let visits = w.switch(moved);
    assert_eq!(
        visits.lane(PAINT),
        keyed.len() as u64,
        "the parts that lend KEY's repaint"
    );
    assert_eq!(visits.lane(MEASURE), 0, "their rooms stay");
    let seen_moved = seen();
    assert_eq!(seen_moved.len(), keyed.len() * FINISHES);
    for (part, _, recipe, _) in seen_moved {
        assert!(keyed.iter().any(|k| k.is(part)), "{part:?} lends KEY's");
        assert!(
            ptr::eq(recipe, &raw const STYLED_KEY),
            "{part:?} reads KEY's new row"
        );
    }
    let _sealed = Window::new(
        &probe::FEEL,
        &[],
        Board {
            parts: lent.clone(),
            sealed: Some(Look::sealed(bare)),
        },
    );
    let seen_sealed = seen();
    assert_eq!(seen_sealed.len(), lent.len() * FINISHES);
    for (part, finish, recipe, layout) in seen_sealed {
        assert!(
            ptr::eq(recipe, bare.recipe(part, finish)),
            "sealed {part:?} {finish:?}"
        );
        assert!(ptr::eq(layout, part.room()), "sealed {part:?}'s room");
    }
}

/// One finish of a lent row cannot be given: it would freeze the others
/// and take the fallback's room.
#[test]
#[should_panic(expected = "Feel::with changes one finish of a row the feel gives")]
fn with_on_a_lent_part_panics() {
    let _ = bare().with(Part::MICRO_KEY, Finish::Primary, &STYLED_KEY);
}

/// Nor can a lent row's effects.
#[test]
#[should_panic(expected = "a lent row carries none")]
fn fx_on_a_lent_part_panics() {
    let _ = bare().fx(Part::MICRO_KEY, Finish::Primary, &DRIFT_FX);
}

/// A switch that changes an app part's layout (its own row's to its
/// room's, here the other way) re-runs its Measure; the same rows do not.
#[test]
fn feel_switch_remeasures_declared_part() {
    let mut w = Window::new(&STYLING, &[&APP], Board::of(&[STYLED, LENT]));
    let _ = seen();
    MEASURED.with_borrow_mut(Vec::clear);
    let same = w.switch(&STYLING_SAME);
    assert_eq!(
        same.lane(MEASURE),
        0,
        "control: the same rows measure nothing"
    );
    let own = w.switch(&STYLING_LENT);
    assert!(
        own.lane(MEASURE) > 0,
        "LENT measures again (and its column)"
    );
    let measured = MEASURED.with_borrow_mut(std::mem::take);
    let key = probe::FEEL.layout(Part::KEY).min;
    assert_eq!(measured, [(LENT, key)], "at its own row's layout");
    assert_ne!(LENT.room().min, key, "control: its room differs");
}

/// A switch from a feel with the app catalog's look to one without lends
/// each app part KEY's row in its room: LENT, whose own row had KEY's
/// layout, measures again at its room; both repaint with the new feel's
/// KEY recipes. The switch back restores the look's rows.
#[test]
fn switch_to_a_feel_without_the_look_lends_the_rows() {
    let mut w = Window::new(&STYLING_LENT, &[&APP], Board::of(&[STYLED, LENT]));
    assert_eq!(seen().len(), 2 * FINISHES);
    MEASURED.with_borrow_mut(Vec::clear);
    let key = probe::FEEL.layout(Part::KEY).min;
    assert_ne!(LENT.room().min, key, "control: LENT's room differs");

    let off = w.switch(&probe::FEEL);
    assert_eq!(off.lane(PAINT), 2, "STYLED's recipes and LENT's room move");
    assert!(
        off.lane(MEASURE) > 0,
        "LENT measures again (and its column)"
    );
    let measured = MEASURED.with_borrow_mut(std::mem::take);
    assert_eq!(measured, [(LENT, room::COMPACT.min)], "at its room");
    let seen_off = seen();
    assert_eq!(seen_off.len(), 2 * FINISHES);
    for (part, finish, recipe, layout) in seen_off {
        assert!(
            ptr::eq(recipe, probe::FEEL.recipe(Part::KEY, finish)),
            "{part:?} {finish:?} draws KEY's recipe"
        );
        assert_eq!(*layout, *part.room(), "{part:?} paints in its room");
    }

    let back = w.switch(&STYLING_LENT);
    assert_eq!(back.lane(PAINT), 2, "both take the look's rows again");
    let measured = MEASURED.with_borrow_mut(std::mem::take);
    assert_eq!(measured, [(LENT, key)], "at its own row's layout");
    let seen_back = seen();
    assert_eq!(seen_back.len(), 2 * FINISHES);
    for (part, finish, recipe, _) in seen_back {
        assert!(
            ptr::eq(recipe, STYLING_LENT.recipe(part, finish)),
            "{part:?} {finish:?} reads the look's row"
        );
    }
    assert!(
        ptr::eq(
            STYLING_LENT.recipe(STYLED, Finish::Neutral),
            &raw const STYLED_KEY
        ),
        "control: the look styles STYLED"
    );
}

/// Between two feels without the app catalog's look, a new KEY row moves
/// every app part that lends it, each in its room, and measures nothing.
#[test]
fn look_less_switch_moves_the_lent_rows() {
    let moved: &'static Feel = Box::leak(Box::new(
        probe::FEEL
            .derive("moved key")
            .row(Part::KEY, PartRow::all(&STYLED_KEY)),
    ));
    let mut w = Window::new(&probe::FEEL, &[&APP], Board::of(&[STYLED, LENT, WELL]));
    assert_eq!(seen().len(), 3 * FINISHES);
    let visits = w.switch(moved);
    assert_eq!(
        visits.lane(PAINT),
        2,
        "STYLED and LENT repaint; WELL lends SUNKEN"
    );
    assert_eq!(visits.lane(MEASURE), 0, "their rooms stay");
    let seen = seen();
    assert_eq!(seen.len(), 2 * FINISHES);
    for (part, finish, recipe, layout) in seen {
        assert!(part.is(STYLED) || part.is(LENT), "{part:?}");
        assert!(
            ptr::eq(recipe, &raw const STYLED_KEY),
            "{part:?} {finish:?} reads KEY's new row"
        );
        assert_eq!(*layout, *part.room(), "{part:?} paints in its room");
    }
}

/// One catalog met at two addresses, as a `const` catalog's uses are,
/// stops the install and names the cause.
#[test]
#[should_panic(expected = "declare the catalog as a `static`, not a `const`")]
fn a_catalog_at_two_addresses_panics() {
    let _w = Window::new(&probe::FEEL, &[&APP, &APP_AGAIN], Board::of(&[]));
}

/// So does a feel's look of the catalog's other copy.
#[test]
#[should_panic(expected = "declare the catalog as a `static`, not a `const`")]
fn a_look_of_the_catalog_at_another_address_panics() {
    let _w = Window::new(&AGAIN_STYLING, &[&APP], Board::of(&[]));
}

/// A sealed feel that lacks a required part of a registered catalog stops
/// a debug build when the part is drawn.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "has no row for required part REQUIRED_BOX")]
fn sealed_required_part_debug_panics() {
    let _w = Window::new(
        &COVERING,
        &[&REQUIRED],
        Board {
            parts: vec![REQUIRED_BOX],
            sealed: Some(Look::sealed(&probe::FEEL)),
        },
    );
}

/// A release build draws the stand-in there, in the part's room, and
/// counts the read.
#[test]
fn sealed_required_part_release_draws_kernel() {
    RELEASE_UNREGISTERED.set(true);
    let (before, here) = (unregistered_reads(), UNREGISTERED_HERE.get());
    let _w = Window::new(
        &COVERING,
        &[&REQUIRED],
        Board {
            parts: vec![REQUIRED_BOX],
            sealed: Some(Look::sealed(&probe::FEEL)),
        },
    );
    RELEASE_UNREGISTERED.set(false);
    // Its layout in Measure and Paint, its recipe in five finishes.
    assert_eq!(UNREGISTERED_HERE.get() - here, 2 + 5, "each read counts");
    assert!(
        unregistered_reads() >= before + 7,
        "in the public count too"
    );
    let seen = seen();
    assert_eq!(seen.len(), FINISHES);
    for (part, finish, recipe, layout) in seen {
        assert!(ptr::eq(recipe, probe::FEEL.recipe(Part::BASE, finish)));
        assert!(ptr::eq(layout, part.room()));
    }
}

/// A feel that styles another catalog under a registered catalog's id
/// stops the install.
#[test]
#[should_panic(expected = "but the window registers catalog \"app\" under that id")]
fn a_look_of_another_catalog_under_a_registered_id_panics() {
    let _w = Window::new(&TWIN_STYLING, &[&APP], Board::of(&[]));
}

thread_local! {
    /// Every colour reader's paint, in order.
    static COLOURED: RefCell<Vec<kui_records::Paint>> = const { RefCell::new(Vec::new()) };
}

/// A node that paints one catalog colour through its look, recording the
/// paint, and draws nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ColourReader {
    colour: crate::Colour,
}

struct ColourReaderBody;

impl Body for ColourReaderBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let w = rd.widget::<ColourReader>();
        let paint = w.look.colour(rd, w.colour);
        COLOURED.with_borrow_mut(|coloured| coloured.push(paint));
    }
}

impl Widget for ColourReader {
    type Body = ColourReaderBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::of(CatalogId::TEST, 235)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> ColourReaderBody {
        ColourReaderBody
    }
}

/// One colour reader, of the chart shape's first series, under `look`.
#[derive(PartialEq)]
struct ColourBoard {
    look: Look,
}

impl Component for ColourBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.look(self.look, |ui| {
            ui.add(ColourReader {
                colour: crate::ab::CHART_SHAPE.colour(0),
            });
        });
    }
}

/// A window of the colour reader with `catalogs` registered, past its
/// first frame, and the accent block its look has: the window's, or with
/// `fixed` one of its own.
fn colour_window(catalogs: &[&'static Catalog], fixed: bool) -> (Phases, AccentBlock) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(64, 64, 1.0);
    let (themes, look) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install_with(&mut lease, catalogs);
        let block = if fixed {
            (themes.fixed_accent(&mut lease, None, Some(SchemeId::INSTALLED))).expect("room")
        } else {
            AccentBlock::AMBIENT
        };
        (themes, themes.look().with_accent(block))
    };
    let mut phases = unrooted.root(themes.root(ColourBoard { look }));
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    (phases, look.accent())
}

/// A colour of a catalog the window did not register, read in an ambient
/// scope, stops a debug build, as a part of one does.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "its catalog is not registered")]
fn unregistered_colour_debug_panics() {
    let _window = colour_window(&[], false);
}

/// So does one read in a scope that fixes its accent alone: it draws its
/// chrome colours from the window's extension too.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "its catalog is not registered")]
fn unregistered_colour_under_a_fixed_accent_debug_panics() {
    let _window = colour_window(&[], true);
}

/// A release build draws the colour's fallback (its token in the look's
/// blocks) and counts the read, in an ambient scope and in one that fixes
/// its accent alone; a registered catalog's colour counts nothing, and
/// draws its extension slot, or in the second scope, as it reaches the
/// accent, the same fallback.
#[test]
fn unregistered_colour_release_counts_and_falls_back() {
    for fixed in [false, true] {
        RELEASE_UNREGISTERED.set(true);
        let here = UNREGISTERED_HERE.get();
        let (_phases, accent) = colour_window(&[], fixed);
        RELEASE_UNREGISTERED.set(false);
        assert_eq!(UNREGISTERED_HERE.get() - here, 1, "the read counts");
        assert_eq!(accent == AccentBlock::AMBIENT, !fixed, "the control");
        assert_eq!(
            COLOURED.with_borrow_mut(std::mem::take),
            [kui_records::Paint::slot(accent.base())],
            "series 0 falls back to Accent"
        );
        let (_phases, accent) = colour_window(&[&crate::ab::CHART_SHAPE], fixed);
        assert_eq!(
            UNREGISTERED_HERE.get() - here,
            1,
            "a registered read counts nothing"
        );
        let slot = if fixed {
            accent.base()
        } else {
            crate::theme::FIXED_SLOTS
        };
        assert_eq!(
            COLOURED.with_borrow_mut(std::mem::take),
            [kui_records::Paint::slot(slot)],
            "the extension's first slot, or the scope's own accent"
        );
    }
}
