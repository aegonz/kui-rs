//! The checkbox and the value API it shares with every form control: a flip
//! costs one Paint and allocates nothing; `bind` writes the cell, then runs
//! `.then`; `of` changes nothing until the app does; a mixed box asks for
//! on; Enter passes on and Space flips, on its release; an on box marks
//! nothing for hover or press; its node and its label are its target; one
//! element of an array repaints its own row; a blocked box is drawn
//! blocked and still works.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::node::{NodeFlags, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, EventCx, LensAtMut, MEASURE, PAINT, PLACE,
    PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, QuadRec, SlotRef};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY, TEST_ICONS};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconWeight, IconWeights};
use kui_widgets::feel::{Fill, Layer, Recipe, State, StateLook};
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{
    Change, Checkbox, Component, Feel, Finish, GLYPHS, Glyph, GlyphRoles, Part, Root, Theme,
    Themes, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The page's width, in points.
const WIDTH: f32 = 320.0;
/// The rows of the array test.
const ROWS: u32 = 3;
const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

/// The checkbox's kind in the widgets catalog.
const CHECKBOX: NodeKind = NodeKind::of(CatalogId::WIDGETS, 43);

/// Every glyph is the test set's first icon but the dash, its second, so
/// a test tells the dash from the check.
const ROLES_OF: [(Glyph, IconId); GLYPHS] = {
    const CHECK: IconId = IconId {
        set: CatalogId::TEST,
        index: 0,
    };
    const DASH: IconId = IconId {
        set: CatalogId::TEST,
        index: 1,
    };
    let mut roles = [(Glyph::Disclosure, CHECK); GLYPHS];
    let mut at = 0;
    while at < GLYPHS {
        roles[at].0 = Glyph::ALL[at];
        if matches!(Glyph::ALL[at], Glyph::Mixed) {
            roles[at].1 = DASH;
        }
        at += 1;
    }
    roles
};
const WEIGHTS: IconWeights = IconWeights {
    regular: IconWeight::Regular,
    small: IconWeight::Regular,
};
static ROLES: GlyphRoles = GlyphRoles::new(&[&TEST_ICONS], WEIGHTS, &ROLES_OF);

static OFF_FACE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bay))];
static ON_FACE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Accent))];
/// Off: a flat face of `Bay`. On: a flat face of `Accent`, its glyph in
/// `AccentInk`. Both in the part's room (18 by 18).
static OFF: Recipe = Recipe {
    layout: Part::CHECK.room(),
    ..Recipe::flat(&OFF_FACE, Token::Text)
};
static ON: Recipe = Recipe {
    layout: Part::CHECK.room(),
    ..Recipe::flat(&ON_FACE, Token::AccentInk)
};

/// The probe's feel with icons and a flat box for each of the two
/// finishes.
static TESTED: Feel = FEEL
    .derive("checkbox")
    .with_glyphs(&ROLES)
    .part(Part::CHECK, &OFF)
    .with(Part::CHECK, Finish::Primary, &ON);

static MUTED_FACE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Muted))];
static BLOCKED_FACE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Danger))];

/// `recipe` with a face of its own when disabled (`Muted`) and when
/// blocked (`Danger`), both with a muted ink, so a test tells the states
/// apart.
const fn stated(mut recipe: Recipe) -> Recipe {
    recipe.states[State::Disabled as usize] = StateLook {
        border: Token::Clear,
        ink: Token::Muted,
        layers: &MUTED_FACE,
    };
    recipe.states[State::Blocked as usize] = StateLook {
        border: Token::Clear,
        ink: Token::Muted,
        layers: &BLOCKED_FACE,
    };
    recipe
}
static STATED_OFF: Recipe = stated(Recipe {
    layout: Part::CHECK.room(),
    ..Recipe::flat(&OFF_FACE, Token::Text)
});
static STATED_ON: Recipe = stated(Recipe {
    layout: Part::CHECK.room(),
    ..Recipe::flat(&ON_FACE, Token::AccentInk)
});

/// As [`TESTED`], with a disabled and a blocked face of their own.
static STATED: Feel = FEEL
    .derive("stated")
    .with_glyphs(&ROLES)
    .part(Part::CHECK, &STATED_OFF)
    .with(Part::CHECK, Finish::Primary, &STATED_ON);

/// The probe's feel with icons and no row for the box: it draws the key's
/// lent recipe (`CHECK` falls back to `KEY`).
static LENT: Feel = FEEL.derive("lent").with_glyphs(&ROLES);

/// On: the on face with a `Clear` ink, which draws no mark.
static CLEAR_ON: Recipe = Recipe {
    layout: Part::CHECK.room(),
    ..Recipe::flat(&ON_FACE, Token::Clear)
};

/// As [`TESTED`], but its on recipe's ink is `Clear`.
static CLEAR: Feel = FEEL
    .derive("clear")
    .with_glyphs(&ROLES)
    .part(Part::CHECK, &OFF)
    .with(Part::CHECK, Finish::Primary, &CLEAR_ON);

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        let builder = FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY);
        Arc::new(builder.icon_sets(&[&TEST_ICONS]).build())
    }))
}

kui_core::state! {
    struct Page {
        on: Local<bool>,
        mixed: Local<bool>,
        /// Blocks the box of [`Show::Blocked`].
        blocked: Local<bool>,
        /// The last change the app's reducer got, with the cell's value
        /// when it ran.
        seen: Local<Option<(Change<bool>, bool)>>,
        runs: Local<u32>,
        picked: Box<[Local<bool>]>,
        /// The Enter and Space presses that reached the root.
        bubbled: Local<[u32; 2]>,
    }
}

kui_core::state! {
    /// A second state, which a box can show and the app can remove.
    struct Aside {
        on: Local<bool>,
    }
}

/// Row `at`'s cell (`#[inline(never)]`, so every lens holds one address).
#[inline(never)]
fn picked(page: &Page, at: u32) -> &Local<bool> {
    &page.picked[at as usize]
}

#[inline(never)]
fn picked_mut(page: &mut Page, at: u32) -> &mut Local<bool> {
    &mut page.picked[at as usize]
}

/// The cell after row `at`'s, written: beside [`picked`], a `get_mut`
/// that reaches another cell than its `get`.
#[inline(never)]
fn picked_next_mut(page: &mut Page, at: u32) -> &mut Local<bool> {
    &mut page.picked[at as usize + 1]
}

/// Row `at`'s cell, for a box bound to it.
const fn picked_at(st: StateId<Page>, at: u32) -> LensAtMut<Page, Local<bool>> {
    LensAtMut::new(st, picked, picked_mut, at)
}

/// The app's reducer: it notes the change and the cell's value then.
fn record(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), change: Change<bool>) {
    let _ = cx.update(st, |page, marks| {
        let cell = *page.on.current();
        page.seen.set(marks, Some((change, cell)));
        page.runs.edit(marks, |runs| *runs += 1);
    });
}

/// What the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    /// A labelled box bound to `on`, telling the app too.
    Bound,
    /// A labelled box showing `on`, handing each change to the app.
    Of,
    /// As `Of`, mixed while `mixed` is.
    Mixed,
    /// A box bound to `on` with no label, in a row.
    Bare,
    /// A disabled labelled box bound to `on`.
    Disabled,
    /// A labelled box bound to `on`, telling the app too, blocked while
    /// `blocked` is.
    Blocked,
    /// A row a box, each bound to its element of `picked`.
    Rows,
    /// A box bound through a lens that reads `picked[0]` and writes
    /// `picked[1]`.
    Crossed,
    /// A box showing [`Aside`]'s `on`, handing each change to the app.
    Aside,
    /// As `Of`, mixed while [`Aside`]'s `on` is.
    AsideMixed,
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    aside: StateId<Aside>,
    show: Show,
    style: StyleId,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let (st, style) = (self.st, self.style);
        let told = Action::new(st, (), record);
        ui.column().show(|ui| match self.show {
            Show::Bound => {
                ui.add(
                    Checkbox::bind(Page::on(st))
                        .label("Play sounds", style)
                        .then(told),
                );
            }
            Show::Of => {
                ui.add(Checkbox::of(Page::on(st), told).label("Play sounds", style));
            }
            Show::Mixed => {
                ui.add(
                    Checkbox::of(Page::on(st), told)
                        .mixed(Page::mixed(st))
                        .label("Show all", style),
                );
            }
            Show::Bare => {
                ui.row().show(|ui| {
                    ui.add(Checkbox::bind(Page::on(st)));
                });
            }
            Show::Disabled => {
                ui.add(
                    Checkbox::bind(Page::on(st))
                        .label("Play sounds", style)
                        .enabled(false),
                );
            }
            Show::Blocked => {
                ui.add(
                    Checkbox::bind(Page::on(st))
                        .label("Play sounds", style)
                        .then(told)
                        .blocked(Page::blocked(st)),
                );
            }
            Show::Rows => {
                for at in 0..ROWS {
                    ui.row().key(u64::from(at)).show(|ui| {
                        ui.add(Checkbox::bind(picked_at(st, at)).label("A row", style));
                    });
                }
            }
            Show::Crossed => {
                let crossed = LensAtMut::new(st, picked, picked_next_mut, 0);
                ui.add(Checkbox::bind(crossed));
            }
            Show::Aside => {
                ui.add(Checkbox::of(Aside::on(self.aside), told));
            }
            Show::AsideMixed => {
                ui.add(Checkbox::of(Page::on(st), told).mixed(Aside::on(self.aside)));
            }
        });
    }
}

/// The window's root: the page, and a log of the Enter and Space presses
/// that bubble up to it (it takes keys, as a form does).
struct BubbleRoot {
    inner: Root<View>,
    st: StateId<Page>,
}

impl Body for BubbleRoot {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.inner.build(rd, cx);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Key {
            key: Key::Named(key),
            pressed: true,
            ..
        } = *event
        else {
            return Handled::No;
        };
        let at = match key {
            NamedKey::Enter => 0,
            NamedKey::Space => 1,
            _ => return Handled::No,
        };
        let st = self.st;
        let _ = cx.lease().update(st, |page, marks| {
            page.bubbled.edit(marks, |bubbled| bubbled[at] += 1);
        });
        Handled::Yes
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    aside: StateId<Aside>,
    t0: Instant,
    now: Duration,
}

impl Window {
    fn new(show: Show) -> Self {
        Self::with_feel(show, &TESTED)
    }

    /// `show` under `feel`.
    fn with_feel(show: Show, feel: &'static Feel) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let config = Config {
            nodes: 256,
            rows: 64,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport((WIDTH * 2.0) as u32, 400, 2.0);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, feel).install(&mut lease);
        let st = lease.insert_state(|cx| Page {
            on: cx.local(false),
            mixed: cx.local(false),
            blocked: cx.local(false),
            seen: cx.local(None),
            runs: cx.local(0),
            picked: (0..ROWS).map(|_| cx.local(false)).collect(),
            bubbled: cx.local([0; 2]),
        });
        let aside = lease.insert_state(|cx| Aside {
            on: cx.local(false),
        });
        let inner = themes.root(View {
            st,
            aside,
            show,
            style,
        });
        let mut phases = unrooted.root(BubbleRoot { inner, st });
        let root = phases.root();
        phases
            .lease()
            .set_flags(root, NodeFlags::KEYS)
            .expect("the root");
        let mut window = Self {
            phases,
            themes,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::default(),
            st,
            aside,
            t0: Instant::now(),
            now: Duration::ZERO,
        };
        let _ = window.frame();
        window
    }

    /// The next frame, a refresh later: the visits of Build, Measure,
    /// Place, Paint and Props.
    fn frame(&mut self) -> [u64; 5] {
        self.now += Duration::from_millis(8);
        let before = self.phases.visits();
        self.delta.reset();
        let _ = self
            .phases
            .frame_sampled(false, self.t0 + self.now, &mut self.delta);
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| made.lane(lane))
    }

    /// The checkboxes, in tree order.
    fn boxes(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let (mut out, mut stack) = (Vec::new(), vec![self.phases.root()]);
        while let Some(id) = stack.pop() {
            if nodes.node(id).expect("mounted").kind() == CHECKBOX {
                out.push(id);
            }
            let kids: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    /// The one checkbox.
    fn the_box(&self) -> NodeId {
        let [node] = self.boxes()[..] else {
            panic!("one checkbox");
        };
        node
    }

    /// `node`'s box in the window: `[x0, y0, x1, y1]`.
    fn bounds(&self, node: NodeId) -> [f32; 4] {
        let nodes = self.phases.nodes();
        let [_, _, w, h] = self.phases.rect(node).expect("laid out");
        let (mut x, mut y, mut at) = (0.0, 0.0, Some(node));
        while let Some(id) = at {
            let rect = self.phases.rect(id).expect("laid out");
            x += rect[0];
            y += rect[1];
            at = nodes.node(id).and_then(|node| node.parent());
        }
        [x, y, x + w, y + h]
    }

    /// The records of `R`'s kind `node` holds now.
    fn records<R: kui_records::Record + Copy>(&self, node: NodeId) -> Vec<R> {
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let mut out = Vec::new();
        for write in delta.segments() {
            if write.id.index() != node.index() {
                continue;
            }
            for run in delta.runs_of(write) {
                out.extend_from_slice(delta.run_records::<R>(run).unwrap_or_default());
            }
        }
        out
    }

    /// Whether `node` draws its box on: its face is the on recipe's.
    fn drawn_on(&self, node: NodeId) -> bool {
        self.has_face(node, Token::Accent)
    }

    /// Whether `node` draws a face filled with `token`.
    fn has_face(&self, node: NodeId, token: Token) -> bool {
        let fill = Some(self.themes.look().paint(token));
        let quads = self.records::<QuadRec>(node);
        quads.iter().any(|quad| quad.fill_paint() == fill)
    }

    /// The slots of the glyphs `node` draws in `token`'s ink.
    fn slots_in(&self, node: NodeId, token: Token) -> Vec<SlotRef> {
        let ink = self.themes.look().paint(token).word();
        let glyphs = self.records::<GlyphRec>(node).into_iter();
        glyphs
            .filter(|glyph| glyph.color() == ink)
            .map(|glyph| glyph.slot)
            .collect()
    }

    /// The glyphs `node` draws in `token`'s ink.
    fn glyphs_in(&self, node: NodeId, token: Token) -> usize {
        let ink = self.themes.look().paint(token).word();
        let glyphs = self.records::<GlyphRec>(node);
        glyphs.iter().filter(|glyph| glyph.color() == ink).count()
    }

    /// A press and release of the primary button at `at`, then a frame.
    fn click_at(&mut self, at: Point) -> [u64; 5] {
        let stamp = Stamp::at(Instant::now());
        for input in [
            Input::Down {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            },
            Input::Up {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            },
        ] {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    /// A click `dx` points right of `node`'s left edge, half way down.
    fn click(&mut self, node: NodeId, dx: f32) -> [u64; 5] {
        let [x0, y0, _, y1] = self.bounds(node);
        self.click_at(Point::new(x0 + dx, 0.5 * (y0 + y1)))
    }

    /// A click on `node`, handled with no frame after it: a box that shows
    /// a state that is gone would panic in its next Paint.
    fn click_unpainted(&mut self, node: NodeId) {
        let [x0, y0, _, y1] = self.bounds(node);
        let at = Point::new(x0 + 10.0, 0.5 * (y0 + y1));
        let stamp = Stamp::at(Instant::now());
        for input in [
            Input::Down {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            },
            Input::Up {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            },
        ] {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
    }

    /// `inputs`, then a frame.
    fn send(&mut self, inputs: impl IntoIterator<Item = Input>) -> [u64; 5] {
        for input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    /// A press of `key` (`pressed`) or its release, alone, then a frame.
    fn key_edge(&mut self, key: NamedKey, pressed: bool) -> [u64; 5] {
        self.send([Input::Key {
            key: Key::Named(key),
            code: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(Instant::now()),
        }])
    }

    /// A press and release of `key`, then a frame.
    fn key(&mut self, key: NamedKey) -> [u64; 5] {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: InputText::EMPTY,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    /// The app writes the page, then a frame.
    fn write(&mut self, write: impl FnOnce(&mut Page, &mut kui_core::phase::Marks)) -> [u64; 5] {
        let st = self.st;
        let _ = self.phases.lease().update(st, write);
        self.frame()
    }

    /// Reads the page.
    fn read<R>(&mut self, read: impl FnOnce(&Page, &kui_core::phase::Lease<'_>) -> R) -> R {
        let lease = self.phases.lease();
        read(lease.state(self.st).expect("the page"), &lease)
    }

    fn on(&mut self) -> bool {
        self.read(|page, lease| *page.on.get(lease))
    }

    fn seen(&mut self) -> Option<(Change<bool>, bool)> {
        self.read(|page, lease| *page.seen.get(lease))
    }

    fn bubbled(&mut self) -> [u32; 2] {
        self.read(|page, lease| *page.bubbled.get(lease))
    }
}

/// One frame's visits: a Paint, and nothing else.
const ONE_PAINT: [u64; 5] = [0, 0, 0, 1, 0];
/// One frame's visits: none.
const NOTHING: [u64; 5] = [0; 5];

/// A flip of a bound box by a click, by Space and by the app
/// is one Paint and nothing else; once warm, a flip allocates nothing.
#[test]
fn a_flip_is_one_paint_and_allocates_nothing() {
    let mut window = Window::new(Show::Bound);
    let node = window.the_box();
    assert!(!window.drawn_on(node), "off at first");
    assert_eq!(window.click(node, 10.0), ONE_PAINT, "by a click");
    assert!(window.on() && window.drawn_on(node));
    assert_eq!(window.glyphs_in(node, Token::AccentInk), 1, "the check");
    let _ = window.key(NamedKey::Tab);
    assert_eq!(window.key(NamedKey::Space), ONE_PAINT, "by Space");
    assert!(!window.on() && !window.drawn_on(node));
    assert_eq!(window.glyphs_in(node, Token::AccentInk), 0, "no glyph off");
    let by_app = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    assert_eq!(by_app, ONE_PAINT, "by the app");
    assert!(window.drawn_on(node));
    // Warm: one more flip each way; then one each way, counted (on draws
    // the check, off draws none).
    let _ = window.click(node, 10.0);
    let _ = window.click(node, 10.0);
    assert!(window.on());
    for to in [false, true] {
        let before = Snapshot::now();
        let made = window.click(node, 10.0);
        let allocs = Snapshot::now().since(before).allocs();
        assert_eq!(window.on(), to);
        assert_eq!(made, ONE_PAINT, "a flip to {to}");
        assert_eq!(allocs, 0, "a warm flip to {to} allocates nothing");
    }
    assert_eq!(window.phases.recheck_paint(), [], "every flip was painted");
    let planted = Snapshot::now();
    let kept = Box::new(7_u64);
    assert_eq!(
        Snapshot::now().since(planted).allocs(),
        1,
        "the count counts"
    );
    drop(kept);
}

/// `bind` writes the cell first, then runs `.then` with the change
/// from the old value to the new.
#[test]
fn bind_writes_the_cell_then_tells_the_app() {
    let mut window = Window::new(Show::Bound);
    let node = window.the_box();
    let _ = window.click(node, 10.0);
    let on = Change {
        from: false,
        to: true,
    };
    assert_eq!(window.seen(), Some((on, true)), "the cell was written");
    let _ = window.click(node, 10.0);
    let off = Change {
        from: true,
        to: false,
    };
    assert_eq!(window.seen(), Some((off, false)));
    assert_eq!(window.read(|page, lease| *page.runs.get(lease)), 2);
}

/// `of` hands the change to the app and writes nothing itself: the
/// box stays off until the app writes the cell.
#[test]
fn of_changes_nothing_until_the_app_does() {
    let mut window = Window::new(Show::Of);
    let node = window.the_box();
    let _ = window.click(node, 10.0);
    let asked = Change {
        from: false,
        to: true,
    };
    assert_eq!(window.seen(), Some((asked, false)), "asked, not written");
    assert!(!window.on() && !window.drawn_on(node));
    let by_app = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    assert_eq!(by_app, ONE_PAINT);
    assert!(window.drawn_on(node));
}

/// A click that reaches a box after the app removed the state it shows,
/// before the view drops the box, asks for nothing: there is no value to
/// change from. The same click asked before the removal.
#[test]
fn a_box_whose_state_is_gone_asks_for_nothing() {
    let mut window = Window::new(Show::Aside);
    let node = window.the_box();
    let _ = window.click(node, 10.0);
    let asked = Change {
        from: false,
        to: true,
    };
    assert_eq!(window.seen(), Some((asked, false)), "the control: it asks");
    let aside = window.aside;
    assert!(window.phases.lease().remove_state(aside), "removed");
    window.click_unpainted(node);
    assert_eq!(
        window.read(|page, lease| *page.runs.get(lease)),
        1,
        "nothing more asked"
    );
}

/// A box whose mixed cell's state is gone is not mixed: a click on a box
/// that is on asks for off.
#[test]
fn a_box_whose_mixed_state_is_gone_is_not_mixed() {
    let mut window = Window::new(Show::AsideMixed);
    let node = window.the_box();
    let _ = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    let aside = window.aside;
    assert!(window.phases.lease().remove_state(aside), "removed");
    window.click_unpainted(node);
    let asked = Change {
        from: true,
        to: false,
    };
    assert_eq!(window.seen(), Some((asked, true)), "off, not on");
}

/// A mixed box shows its dash on the on face whatever its value,
/// and a click on it asks for on; once the app clears it, a click asks
/// for the other value.
#[test]
fn a_click_on_a_mixed_box_asks_for_on() {
    let mut window = Window::new(Show::Mixed);
    let node = window.the_box();
    let _ = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    let check = window.slots_in(node, Token::AccentInk);
    let _ = window.write(|page, marks| {
        let _ = page.on.set(marks, false);
        let _ = page.mixed.set(marks, true);
    });
    assert!(window.drawn_on(node), "mixed draws the on face");
    let dash = window.slots_in(node, Token::AccentInk);
    assert_eq!((check.len(), dash.len()), (1, 1));
    assert_ne!(check, dash, "the dash, not the check");
    let _ = window.click(node, 10.0);
    let from_off = Change {
        from: false,
        to: true,
    };
    assert_eq!(window.seen(), Some((from_off, false)));
    let _ = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    let _ = window.click(node, 10.0);
    let from_on = Change {
        from: true,
        to: true,
    };
    assert_eq!(window.seen(), Some((from_on, true)), "on, not the other");
    let _ = window.write(|page, marks| {
        let _ = page.mixed.set(marks, false);
    });
    let _ = window.click(node, 10.0);
    let plain = Change {
        from: true,
        to: false,
    };
    assert_eq!(window.seen(), Some((plain, true)), "unmixed: the other");
    assert_eq!(window.phases.recheck_paint(), [], "each step was painted");
}

/// With the focus on a box (by Tab), a bare Enter passes on to the
/// root, which takes keys, and flips nothing; Space flips the box and
/// does not pass on.
#[test]
fn enter_passes_on_and_space_flips() {
    let mut window = Window::new(Show::Bound);
    let node = window.the_box();
    let _ = window.key(NamedKey::Tab);
    assert_eq!(window.phases.focused(), Some(node), "Tab reaches the box");
    let _ = window.key(NamedKey::Enter);
    assert_eq!(window.bubbled(), [1, 0], "Enter reached the root");
    assert!(!window.on(), "and flipped nothing");
    let _ = window.key(NamedKey::Space);
    assert!(window.on(), "Space flips it");
    assert_eq!(window.bubbled(), [1, 0], "and stays with the box");
}

/// Space asks on its release, as a key does: its press alone asks for
/// nothing.
#[test]
fn space_asks_on_its_release() {
    let mut window = Window::new(Show::Bound);
    let _ = window.key(NamedKey::Tab);
    let _ = window.key_edge(NamedKey::Space, true);
    assert!(!window.on(), "the press");
    assert_eq!(window.seen(), None, "asks for nothing");
    let _ = window.key_edge(NamedKey::Space, false);
    let on = Change {
        from: false,
        to: true,
    };
    assert_eq!(window.seen(), Some((on, true)), "the release does");
}

/// An on box is drawn selected whatever the pointer does, so its hover and
/// its press mark nothing (an off box's hover does: the control), and a
/// recheck finds it drawn as it would draw; a press a cancel ends asks for
/// nothing.
#[test]
fn an_on_box_repaints_for_no_hover_or_press() {
    let mut window = Window::new(Show::Bare);
    let node = window.the_box();
    let [x0, y0, _, y1] = window.bounds(node);
    let over = Point::new(x0 + 10.0, 0.5 * (y0 + y1));
    let away = Point::new(WIDTH - 2.0, 190.0);
    let stamp = || Stamp::at(Instant::now());
    let to = |at| Input::Move { at, stamp: stamp() };
    let button = |down: bool| {
        let (button, modifiers) = (Pointer::Primary, Modifiers::NONE);
        if down {
            Input::Down {
                button,
                at: over,
                modifiers,
                stamp: stamp(),
            }
        } else {
            Input::Up {
                button,
                at: over,
                modifiers,
                stamp: stamp(),
            }
        }
    };
    assert_eq!(window.send([to(over)]), ONE_PAINT, "an off box's hover");
    assert_eq!(window.send([to(away)]), ONE_PAINT, "and its end");
    let by_app = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    assert_eq!(by_app, ONE_PAINT);
    assert_eq!(window.send([to(over)]), NOTHING, "an on box's hover");
    // It marks nothing because it draws nothing new: a recheck agrees.
    assert_eq!(
        window.phases.recheck_paint(),
        [],
        "an on box draws the same under the pointer"
    );
    assert_eq!(window.send([button(true)]), NOTHING, "its press");
    assert_eq!(window.phases.recheck_paint(), [], "and held");
    let cancel = Input::Cancel { stamp: stamp() };
    assert_eq!(window.send([cancel]), NOTHING, "a cancel");
    assert_eq!(
        window.send([button(false)]),
        NOTHING,
        "the release after it"
    );
    assert!(window.on(), "on still");
    assert_eq!(window.seen(), None, "and nothing was asked");
    assert_eq!(window.send([to(away)]), NOTHING, "the hover's end");
}

/// A box with no label is at least 20 by 20 points, around its 18
/// point box; with a label, a click on the label flips it.
#[test]
fn its_node_and_its_label_are_its_target() {
    let mut window = Window::new(Show::Bare);
    let node = window.the_box();
    let [x0, y0, x1, y1] = window.bounds(node);
    assert!(x1 - x0 >= 20.0 && y1 - y0 >= 20.0, "{:?}", [x0, y0, x1, y1]);
    let quads = window.records::<QuadRec>(node);
    let face = quads.first().expect("its face");
    assert_eq!(face.rect[2] - face.rect[0], 18.0, "the box is 18 wide");
    assert_eq!(face.rect[3] - face.rect[1], 18.0, "and 18 high");
    let _ = window.click_at(Point::new(x0 + 0.5, y0 + 0.5));
    assert!(window.on(), "a click on the hit square's corner");

    assert_eq!(face.rect[0], 1.0, "centred in the 20-point hit square");

    let mut window = Window::new(Show::Bound);
    let node = window.the_box();
    let [x0, _, x1, _] = window.bounds(node);
    assert!(x1 - x0 > 60.0, "the label widens it");
    let label = window.records::<GlyphRec>(node);
    assert!(!label.is_empty(), "the label's glyphs");
    for glyph in &label {
        // Right of the hit square (20 points): never over the box.
        assert!(glyph.origin[0] > 20.0, "{:?}", glyph.origin);
    }
    let _ = window.click(node, 50.0);
    assert!(window.on(), "a click on the label");
}

/// Under a feel with no row for the box, it draws the key's lent recipe
/// in the box's own room (ADR-055 decision 12), as Measure counts it: the
/// node and its label stand where they do under a feel that styles it.
#[test]
fn a_lent_recipe_keeps_the_boxs_own_room() {
    let place = |window: &Window| {
        let node = window.the_box();
        let label = window.records::<GlyphRec>(node);
        let first = label.first().expect("the label's glyphs").origin;
        (window.bounds(node), first)
    };
    let styled = place(&Window::new(Show::Bound));
    let window = Window::with_feel(Show::Bound, &LENT);
    assert_eq!(place(&window), styled);
    // The box itself: the key's face in the box's 18 points, not the
    // key's 30 cut to the 20-point hit square.
    let node = window.the_box();
    let face = Some(window.themes.look().paint(Token::RaiseHi));
    let quads = window.records::<QuadRec>(node);
    let quad = quads.iter().find(|quad| quad.fill_paint() == face);
    let [x0, y0, x1, y1] = quad.expect("the key's face").rect;
    assert!(x1 - x0 <= 18.0 && y1 - y0 <= 18.0, "{:?}", [x0, y0, x1, y1]);
    assert_eq!(0.5 * (x0 + x1), 10.0, "centred in the hit square");
}

/// Boxes bound to the elements of an array, a row each: a click on
/// one writes its own element and repaints its own box alone, and so does
/// the app's write to one element.
#[test]
fn an_elements_box_repaints_its_own_row() {
    let mut window = Window::new(Show::Rows);
    let boxes = window.boxes();
    assert_eq!(boxes.len(), 3);
    assert_eq!(window.click(boxes[1], 10.0), ONE_PAINT);
    let picked = |window: &mut Window| {
        window.read(|page, lease| {
            page.picked
                .iter()
                .map(|cell| *cell.get(lease))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(picked(&mut window), [false, true, false]);
    let drawn: Vec<bool> = boxes.iter().map(|&node| window.drawn_on(node)).collect();
    assert_eq!(drawn, [false, true, false]);
    let by_app = window.write(|page, marks| {
        let _ = page.picked[2].set(marks, true);
    });
    assert_eq!(by_app, ONE_PAINT, "element 2's box alone");
    assert!(window.drawn_on(boxes[2]));
}

/// An on box whose recipe's ink is `Clear` draws no mark, as on every
/// control (the same box under a feel with an ink draws one: the
/// control); disabled, it keeps its mark, in `Muted`.
#[test]
fn a_clear_ink_draws_no_mark() {
    let marks = |feel: &'static Feel| {
        let mut window = Window::with_feel(Show::Bare, feel);
        let node = window.the_box();
        let _ = window.write(|page, marks| {
            let _ = page.on.set(marks, true);
        });
        assert!(window.drawn_on(node), "on");
        window.records::<GlyphRec>(node).len()
    };
    assert_eq!(marks(&TESTED), 1, "the control: its mark");
    assert_eq!(marks(&CLEAR), 0, "a Clear ink: no mark");

    let mut window = Window::with_feel(Show::Disabled, &CLEAR);
    let node = window.the_box();
    let words = window.glyphs_in(node, Token::Muted);
    let _ = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    assert_eq!(window.glyphs_in(node, Token::Muted), words + 1, "its mark");
}

/// A box bound through a lens whose read and write reach two cells stops
/// a debug build at its first write: it would never show what it wrote.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a bound control's lens reads one cell and writes another")]
fn a_lens_whose_halves_disagree_stops_a_debug_write() {
    let mut window = Window::new(Show::Crossed);
    let node = window.the_box();
    let _ = window.click(node, 10.0);
}

/// A disabled box that is on keeps its glyph, muted, and a click asks for
/// nothing.
#[test]
fn a_disabled_box_keeps_its_glyph_muted() {
    let mut window = Window::new(Show::Disabled);
    let node = window.the_box();
    let words = window.glyphs_in(node, Token::Muted);
    assert!(words > 0, "the label, muted");
    let _ = window.write(|page, marks| {
        let _ = page.on.set(marks, true);
    });
    assert_eq!(window.glyphs_in(node, Token::AccentInk), 0);
    assert_eq!(window.glyphs_in(node, Token::Muted), words + 1, "its glyph");
    let _ = window.click(node, 10.0);
    assert!(window.on(), "a click does nothing");
}

/// A box blocked by a cell is drawn blocked: its recipe's blocked face,
/// not its disabled one, with its label and mark muted as a disabled
/// box's; a flip of the cell is one Paint, and once warm allocates
/// nothing. It still takes a click and Space, asks for the other value and
/// tells the app.
#[test]
fn a_blocked_box_draws_blocked_and_still_works() {
    let mut blocked = Window::with_feel(Show::Blocked, &STATED);
    let mut disabled = Window::with_feel(Show::Disabled, &STATED);
    let [a, b] = [blocked.the_box(), disabled.the_box()];
    let words = |window: &Window, node| window.records::<GlyphRec>(node);
    assert!(blocked.has_face(a, Token::Bay), "at rest");
    assert!(disabled.has_face(b, Token::Muted), "the disabled face");
    let flip = blocked.write(|page, marks| {
        let _ = page.blocked.set(marks, true);
    });
    assert_eq!(flip, ONE_PAINT, "a flip of the blocking cell");
    assert!(blocked.has_face(a, Token::Danger), "the blocked face");
    assert!(!blocked.has_face(a, Token::Muted), "not the disabled one");
    assert_eq!(words(&blocked, a), words(&disabled, b), "its label muted");
    for window in [&mut blocked, &mut disabled] {
        let _ = window.write(|page, marks| {
            let _ = page.on.set(marks, true);
        });
    }
    assert!(blocked.has_face(a, Token::Danger), "on, still blocked");
    assert_eq!(words(&blocked, a), words(&disabled, b), "its mark muted");
    let _ = blocked.click(a, 10.0);
    assert!(!blocked.on(), "a click asks for the other value");
    let off = Change {
        from: true,
        to: false,
    };
    assert_eq!(blocked.seen(), Some((off, false)), "and the app is told");
    let _ = blocked.key(NamedKey::Tab);
    assert_eq!(blocked.phases.focused(), Some(a), "Tab reaches it");
    let _ = blocked.key(NamedKey::Space);
    assert!(blocked.on(), "Space asks too");
    let flip = blocked.write(|page, marks| {
        let _ = page.blocked.set(marks, false);
    });
    assert_eq!(flip, ONE_PAINT, "and back");
    assert!(blocked.drawn_on(a), "drawn on, not blocked");
    // Warm (one flip each way first), a flip of the blocking cell each way
    // allocates nothing.
    for to in [true, false] {
        let _ = blocked.write(|page, marks| {
            let _ = page.blocked.set(marks, to);
        });
    }
    for to in [true, false] {
        let before = Snapshot::now();
        let made = blocked.write(|page, marks| {
            let _ = page.blocked.set(marks, to);
        });
        let allocs = Snapshot::now().since(before).allocs();
        assert_eq!(made, ONE_PAINT, "blocked {to}");
        assert_eq!(allocs, 0, "blocked {to} allocates nothing");
    }
    assert_eq!(blocked.phases.recheck_paint(), [], "every flip was painted");
}

/// A blocked box shows no hover or press, as a disabled one does, so those
/// mark nothing; the click still asks.
#[test]
fn a_blocked_box_repaints_for_no_hover_or_press() {
    let mut window = Window::new(Show::Blocked);
    let _ = window.write(|page, marks| {
        let _ = page.blocked.set(marks, true);
    });
    let node = window.the_box();
    let [x0, y0, _, y1] = window.bounds(node);
    let over = Point::new(x0 + 10.0, 0.5 * (y0 + y1));
    let away = Point::new(WIDTH - 2.0, 190.0);
    let stamp = || Stamp::at(Instant::now());
    let to = |at| Input::Move { at, stamp: stamp() };
    assert_eq!(window.send([to(over)]), NOTHING, "its hover");
    assert_eq!(window.phases.recheck_paint(), [], "draws the same");
    let down = Input::Down {
        button: Pointer::Primary,
        at: over,
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    };
    assert_eq!(window.send([down]), NOTHING, "its press");
    assert_eq!(window.phases.recheck_paint(), [], "and held");
    let up = Input::Up {
        button: Pointer::Primary,
        at: over,
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    };
    assert_eq!(window.send([up]), ONE_PAINT, "the release flips it");
    assert!(window.on());
    let unblocked = window.write(|page, marks| {
        let _ = page.blocked.set(marks, false);
    });
    assert_eq!(unblocked, ONE_PAINT, "unblocked under the pointer");
    assert_eq!(window.phases.recheck_paint(), [], "drawn as it would draw");
    assert_eq!(window.send([to(away)]), NOTHING, "an on box's hover's end");
}
