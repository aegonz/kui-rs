//! The radio list: a click on a circle or its label chooses on its release,
//! in one Paint with no Build; a press that is cancelled or leaves its row
//! chooses nothing; the arrows pass rows that are off and never wrap; Space
//! chooses when none is chosen and Enter passes on; the list is one Tab
//! stop, as wide as its place; a choice by the pointer draws as one by keys.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Button as Pointer, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{ParentData, Size, SizedBox};
use kui_core::node::{NodeFlags, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, EventCx, MEASURE, PAINT, PLACE, Phases, Rd,
    StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, QuadRec};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_types::catalog::CatalogId;
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{Change, Component, Lay, RadioList, RadioOptions, Root, Text, Theme, Themes, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};
/// The radio list's kind in the widgets catalog.
const RADIO_LIST: NodeKind = NodeKind::of(CatalogId::WIDGETS, 53);
/// The page's width, in points.
const WIDTH: f32 = 320.0;
/// From one row to the next: a 20 point row and an 8 point gap.
const PITCH: f32 = 28.0;
const NAMES: &[&str] = &["Name", "Date", "Amount", "Category"];
/// Labels of two lines each in 200 points.
const LONG: &[&str] = &[
    "Remind me a week before a bill is due",
    "Remind me on the day a bill is due only",
];

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct Page {
        sort: Local<u8>,
        off: Local<u32>,
        changes: Local<Vec<Change<u8>>>,
        /// The height of the block beside the list ([`Shape::Beside`]).
        tall: Local<f32>,
        /// The primary clicks that reached the card around the list.
        card: Local<u32>,
    }
}

/// Where the list stands.
#[derive(Debug, Clone, PartialEq)]
enum Shape {
    /// Alone on the page, over these options.
    Page(RadioOptions),
    /// In a row 320 points wide beside a block of 120: it shrinks to 200,
    /// where its long labels wrap.
    Beside,
}

/// The window's root: the page on a card that takes every primary click its
/// controls leave it.
struct Card {
    inner: Root<View>,
    st: StateId<Page>,
}

impl Body for Card {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.inner.build(rd, cx);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Click {
            button: Pointer::Primary,
            ..
        } = *event
        else {
            return Handled::No;
        };
        let _ = cx.lease().update(self.st, |page, marks| {
            page.card.edit(marks, |clicks| *clicks += 1);
        });
        Handled::Yes
    }
}

fn note(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), change: Change<u8>) {
    let _ = cx.update(st, |page, marks| {
        page.changes.edit(marks, |seen| seen.push(change));
    });
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    style: StyleId,
    /// A style whose text wraps.
    wraps: StyleId,
    shape: Shape,
    enabled: bool,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st;
        let Shape::Page(options) = &self.shape else {
            let tall = *ui.read(&ui.state(st).tall);
            ui.row().show(|ui| {
                let list = RadioList::bind(Page::sort(st), self.wraps, LONG);
                ui.add(list.data(ParentData::shrink(1)));
                ui.sized(SizedBox::fixed(Size::new(120.0, tall)))
                    .show(|_| {});
            });
            return;
        };
        ui.column().show(|ui| {
            ui.add(
                RadioList::bind(Page::sort(st), self.style, options.clone())
                    .disabled(Page::off(st))
                    .then(Action::new(st, (), note))
                    .enabled(self.enabled),
            );
        });
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    t0: Instant,
    now: Duration,
}

impl Window {
    /// The list with row `sort` chosen and the rows of `off` off.
    fn new(sort: u8, off: u32) -> Self {
        Self::made(sort, off, true)
    }

    fn made(sort: u8, off: u32, enabled: bool) -> Self {
        Self::shaped(sort, off, enabled, Shape::Page(NAMES.into()))
    }

    fn shaped(sort: u8, off: u32, enabled: bool, shape: Shape) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let wraps = declared.declare(&TextStyle::default().font_size(13.0));
        let config = Config::default().with_text(TextConfig::new(fonts(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport((WIDTH * 2.0) as u32, 400, 2.0);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, &FEEL).install(&mut lease);
        let st = lease.insert_state(|cx| Page {
            sort: cx.local(sort),
            off: cx.local(off),
            // Room for every change a test makes: its log allocates nothing.
            changes: cx.local(Vec::with_capacity(32)),
            tall: cx.local(20.0),
            card: cx.local(0),
        });
        let inner = themes.root(View {
            st,
            style,
            wraps,
            shape,
            enabled,
        });
        let mut phases = unrooted.root(Card { inner, st });
        let root = phases.root();
        phases
            .lease()
            .set_flags(root, NodeFlags::POINTER | NodeFlags::GESTURES)
            .expect("the root");
        let mut window = Self {
            phases,
            themes,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::default(),
            st,
            t0: Instant::now(),
            now: Duration::ZERO,
        };
        let _ = window.frame();
        window
    }

    /// The next frame's visits of Build, Measure, Place and Paint.
    fn frame(&mut self) -> [u64; 4] {
        self.now += Duration::from_millis(8);
        let before = self.phases.visits();
        self.delta.reset();
        let _ = (self.phases).frame_sampled(false, self.t0 + self.now, &mut self.delta);
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT].map(|lane| made.lane(lane))
    }

    fn send(&mut self, inputs: impl IntoIterator<Item = Input>) -> [u64; 4] {
        for input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    fn nodes(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let (mut out, mut stack) = (Vec::new(), vec![self.phases.root()]);
        while let Some(id) = stack.pop() {
            out.push(id);
            stack.extend(nodes.children(id).expect("mounted").iter());
        }
        out
    }

    fn list(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let kind = |&id: &NodeId| nodes.node(id).expect("mounted").kind() == RADIO_LIST;
        self.nodes().into_iter().find(kind).expect("a radio list")
    }

    fn sort(&mut self) -> u8 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("the page").sort.get(&lease)
    }

    fn changes(&mut self) -> Vec<Change<u8>> {
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        page.changes.get(&lease).clone()
    }

    /// The primary clicks the card got.
    fn card(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("the page").card.get(&lease)
    }

    /// Every quad and glyph the list draws now.
    fn records(&self) -> (Vec<QuadRec>, Vec<GlyphRec>) {
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let (mut quads, mut glyphs) = (Vec::new(), Vec::new());
        for write in delta.segments() {
            for run in delta.runs_of(write) {
                quads.extend_from_slice(delta.run_records::<QuadRec>(run).unwrap_or_default());
                glyphs.extend_from_slice(delta.run_records::<GlyphRec>(run).unwrap_or_default());
            }
        }
        (quads, glyphs)
    }

    /// Give the list the focus as the Tab key does, its ring shown.
    fn focus(&mut self) {
        let node = self.list();
        self.phases.lease().focus(Some(node));
        let _ = self.send([]);
    }
}

/// The middle of row `row`'s circle.
fn circle(row: u8) -> Point {
    Point::new(10.0, f32::from(row) * PITCH + 10.0)
}

fn down(at: Point) -> Input {
    Input::Down {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

fn up(at: Point) -> Input {
    Input::Up {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

fn moved(at: Point) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(Instant::now()),
    }
}

fn key(key: NamedKey, pressed: bool) -> Input {
    Input::Key {
        key: Key::Named(key),
        code: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A click on a circle, or on its label, chooses that row as the button
/// comes up, with one Paint and nothing laid out; a click on the chosen row
/// asks for nothing.
#[test]
fn a_click_chooses_on_its_release_without_a_build() {
    let mut window = Window::new(0, 0);
    let _ = window.send([down(circle(2))]);
    assert_eq!(window.sort(), 0, "a press alone chooses nothing");
    assert_eq!(window.send([up(circle(2))]), [0, 0, 0, 1]);
    assert_eq!(window.sort(), 2, "its release does");
    let label = Point::new(40.0, PITCH + 10.0);
    let _ = window.send([down(label), up(label)]);
    assert_eq!(window.sort(), 1, "the label is part of the target");
    let _ = window.send([down(circle(1)), up(circle(1))]);
    let chosen = [(0, 2), (2, 1)].map(|(from, to)| Change { from, to });
    assert_eq!(window.changes(), chosen, "once for each new choice");
}

/// A press chooses nothing when the window takes it back, when it ends on
/// another row or leaves its row on the way, and beside the label.
#[test]
fn a_press_that_does_not_end_where_it_began_chooses_nothing() {
    let mut window = Window::new(0, 0);
    let cancel = Input::Cancel {
        stamp: Stamp::at(Instant::now()),
    };
    let _ = window.send([down(circle(2)), cancel, up(circle(2))]);
    let _ = window.send([down(circle(2)), up(circle(3))]);
    // Each move in a batch of its own: two in one are merged.
    let _ = window.send([down(circle(2))]);
    let _ = window.send([moved(circle(3))]);
    let _ = window.send([moved(circle(2)), up(circle(2))]);
    let beside = Point::new(WIDTH - 10.0, circle(2).y);
    let _ = window.send([down(beside), up(beside)]);
    let between = Point::new(10.0, 24.0);
    let _ = window.send([down(between), up(between)]);
    assert_eq!(window.changes(), []);
    let _ = window.send([down(circle(2)), up(circle(2))]);
    assert_eq!(window.sort(), 2, "control: a whole click chooses");
}

/// A press the window takes back lets its row go: the row draws as one the
/// pointer is only over.
#[test]
fn a_cancelled_press_lets_its_row_go() {
    let mut over = Window::new(0, 0);
    let _ = over.send([moved(circle(2))]);
    let mut window = Window::new(0, 0);
    let _ = window.send([moved(circle(2)), down(circle(2))]);
    assert_ne!(window.records(), over.records(), "control: held");
    let _ = window.send([Input::Cancel {
        stamp: Stamp::at(Instant::now()),
    }]);
    let _ = window.send([moved(circle(2))]);
    assert_eq!(window.records(), over.records());
}

/// A row that is off, and a disabled list, take no click.
#[test]
fn a_row_that_is_off_takes_no_click() {
    let mut window = Window::new(0, 0b0100);
    let _ = window.send([down(circle(2)), up(circle(2))]);
    assert_eq!(window.sort(), 0);
    let _ = window.send([down(circle(3)), up(circle(3))]);
    assert_eq!(window.sort(), 3, "control: the next row is on");

    let mut window = Window::made(0, 0, false);
    let _ = window.send([down(circle(3)), up(circle(3))]);
    assert_eq!(window.sort(), 0, "a disabled list");
}

/// The arrows move the choice past a row that is off and stop at the end;
/// Home and End go to the ends; each is one Paint.
#[test]
fn the_keys_move_the_choice() {
    let mut window = Window::new(0, 0b0010);
    window.focus();
    assert_eq!(window.send([key(NamedKey::ArrowDown, true)]), [0, 0, 0, 1]);
    assert_eq!(window.sort(), 2, "past the second, which is off");
    let _ = window.send([key(NamedKey::End, true)]);
    assert_eq!(window.sort(), 3);
    let _ = window.send([key(NamedKey::ArrowDown, true)]);
    assert_eq!(window.sort(), 3, "no wrap");
    let _ = window.send([key(NamedKey::Home, true)]);
    assert_eq!(window.sort(), 0);
}

/// With none chosen, Space chooses the first on its release; with one
/// chosen it changes nothing; Enter is the form's.
#[test]
fn space_chooses_the_first_when_none_is_chosen() {
    let mut window = Window::new(u8::MAX, 0b0001);
    window.focus();
    let _ = window.send([key(NamedKey::Enter, true), key(NamedKey::Enter, false)]);
    let _ = window.send([key(NamedKey::Space, true)]);
    assert_eq!(window.sort(), u8::MAX, "Enter passes on, and Space is held");
    let _ = window.send([key(NamedKey::Space, false)]);
    assert_eq!(window.sort(), 1, "the first that is on");
    let _ = window.send([key(NamedKey::Space, true), key(NamedKey::Space, false)]);
    assert_eq!(window.sort(), 1);
}

/// The list is one Tab stop, as wide as its place, with 28 point rows.
#[test]
fn it_is_one_stop_as_wide_as_its_place() {
    let window = Window::new(0, 0);
    let nodes = window.phases.nodes();
    let stops = window.nodes().into_iter().filter(|&id| {
        let flags = nodes.node(id).expect("mounted").flags();
        flags.contains(NodeFlags::FOCUSABLE) && flags.contains(NodeFlags::TAB_CONTROL)
    });
    assert_eq!(stops.count(), 1);
    let [_, _, width, height] = window.phases.rect(window.list()).expect("laid out");
    assert_eq!(width, WIDTH);
    assert_eq!(height, 4.0 * PITCH - 8.0);
}

/// A choice made by the pointer draws as the same choice made by keys, once
/// the pointer and the focus are gone.
#[test]
fn a_choice_by_the_pointer_draws_as_one_by_keys() {
    let mut clicked = Window::new(0, 0);
    let _ = clicked.send([
        down(circle(1)),
        up(circle(1)),
        moved(Point::new(300.0, 190.0)),
    ]);
    let mut keyed = Window::new(0, 0);
    keyed.focus();
    let _ = keyed.send([key(NamedKey::ArrowDown, true)]);
    let ringed = keyed.records();
    keyed.phases.lease().focus(None);
    // The list hears the loss at the dispatch.
    let _ = keyed.send([]);
    assert_eq!(clicked.sort(), keyed.sort());
    assert_eq!(clicked.records(), keyed.records());
    assert_ne!(clicked.records(), ringed, "control: the focus ring shows");
    let fresh = Window::new(1, 0);
    assert_eq!(fresh.records(), keyed.records(), "and as a fresh list");
    let _ = keyed.themes;
}

/// A list draws what a fresh Paint of it would, after each kind of input.
#[test]
fn a_recheck_agrees_after_every_input() {
    let mut window = Window::new(0, 0b0100);
    let _ = window.send([down(circle(1))]);
    assert_eq!(window.phases.recheck_paint(), [], "held");
    let _ = window.send([up(circle(1))]);
    window.focus();
    let _ = window.send([key(NamedKey::ArrowDown, true)]);
    assert_eq!(window.sort(), 3);
    assert_eq!(window.phases.recheck_paint(), [], "chosen by a key");
}

/// The rows lie where the size the list was given put them, though its
/// parent asked its size at another width since: a block beside it grows,
/// and the row measures again.
#[test]
fn the_rows_stay_where_the_committed_size_put_them() {
    let mut window = Window::shaped(0, 0, true, Shape::Beside);
    let [_, _, width, height] = window.phases.rect(window.list()).expect("laid out");
    assert_eq!(width, 200.0, "it shrank");
    let before = window.records();
    // Two rows of two lines each, 8 points apart, each circle in the middle
    // of its own.
    let row = 0.5 * (height - 8.0);
    assert!(row > 24.0, "control: they wrap: {row}");
    let second = Point::new(10.0, height - 0.5 * row);
    let centred = |quad: &QuadRec| 0.5 * (quad.rect[1] + quad.rect[3]) - second.y;
    assert!(
        before.0.iter().any(|quad| centred(quad).abs() <= 0.5),
        "the second circle beside its own lines"
    );
    let st = window.st;
    let _ = window.phases.lease().update(st, |page, marks| {
        page.tall.set(marks, 40.0);
    });
    let _ = window.frame();
    assert_eq!(window.phases.recheck_paint(), []);
    assert_eq!(window.records(), before);
    // Its first points: another pitch would put them in the gap above.
    let top = Point::new(10.0, height - row + 1.0);
    let _ = window.send([down(top), up(top)]);
    assert_eq!(window.sort(), 1, "a click on the second row finds it");
}

/// A press that began on a row is the list's to its end: let go a little
/// off the row, it chooses nothing, and the card around the list hears no
/// click. A click beside the labels is the card's.
#[test]
fn a_press_on_a_row_never_clicks_the_card_around_it() {
    let mut window = Window::new(0, 0);
    // The third row is 56 to 76: 3 points from here is past its end, and
    // inside the slop that still makes a click.
    let (low, past) = (Point::new(10.0, 75.0), Point::new(10.0, 78.0));
    let _ = window.send([down(low)]);
    let _ = window.send([moved(past), up(past)]);
    assert_eq!((window.sort(), window.card()), (0, 0));
    let _ = window.send([down(circle(2)), up(circle(2))]);
    assert_eq!((window.sort(), window.card()), (2, 0), "nor on a choice");
    let beside = Point::new(WIDTH - 10.0, circle(2).y);
    let _ = window.send([down(beside), up(beside)]);
    assert_eq!((window.sort(), window.card()), (2, 1), "beside the labels");
}

/// An up off the rows with no move before it still ends the press: a later
/// up over that row chooses nothing.
#[test]
fn an_up_with_no_move_before_it_ends_the_press() {
    let mut window = Window::new(0, 0);
    let beside = Point::new(WIDTH - 10.0, circle(2).y);
    let _ = window.send([down(circle(2)), up(beside)]);
    let _ = window.send([moved(circle(2)), up(circle(2))]);
    assert_eq!(window.sort(), 0);
}

/// A press on a list the keyboard focused takes its focus ring away.
#[test]
fn a_press_takes_the_focus_ring_away() {
    let mut clicked = Window::new(0, 0);
    clicked.focus();
    let _ = clicked.send([key(NamedKey::ArrowDown, true)]);
    let ringed = clicked.records();
    let _ = clicked.send([down(circle(1)), up(circle(1))]);
    let _ = clicked.send([moved(Point::new(300.0, 190.0))]);
    assert_ne!(clicked.records(), ringed, "control: it had one");
    assert_eq!(clicked.records(), Window::new(1, 0).records());
}

/// Space chooses whatever modifier came down while it was held; one held
/// before it leaves the key to the app.
#[test]
fn space_is_released_under_any_modifier() {
    let with = |pressed, modifiers| Input::Key {
        key: Key::Named(NamedKey::Space),
        code: None,
        pressed,
        repeat: false,
        modifiers,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    };
    let mut window = Window::new(u8::MAX, 0);
    window.focus();
    let _ = window.send([with(true, Modifiers::ALT), with(false, Modifiers::ALT)]);
    assert_eq!(window.sort(), u8::MAX, "the app's shortcut");
    let _ = window.send([with(true, Modifiers::NONE), with(false, Modifiers::SHIFT)]);
    assert_eq!(window.sort(), 0);
}

/// Options made at run time, in the user's language say, draw as constants
/// do.
#[test]
fn options_made_at_run_time_draw_as_constants_do() {
    let made = ["Name", "Date", "Amount", "Category"].map(|s| Text::shared(Arc::from(s)));
    let shared = RadioOptions::from(ByPtr::new(Arc::<[Text]>::from(made)));
    assert_eq!(shared.len(), NAMES.len());
    let mut window = Window::shaped(0, 0, true, Shape::Page(shared));
    assert_eq!(window.records(), Window::new(0, 0).records());
    let _ = window.send([down(circle(3)), up(circle(3))]);
    assert_eq!(window.sort(), 3);
}

/// A row the app turns off while it is pressed chooses nothing.
#[test]
fn a_row_turned_off_while_it_is_pressed_chooses_nothing() {
    let mut window = Window::new(0, 0);
    let _ = window.send([down(circle(2))]);
    let st = window.st;
    let _ = window.phases.lease().update(st, |page, marks| {
        page.off.set(marks, 0b0100);
    });
    let _ = window.frame();
    let _ = window.send([up(circle(2))]);
    assert_eq!(window.sort(), 0);
}

/// Once warm, a choice allocates nothing.
#[test]
fn a_warm_choice_allocates_nothing() {
    let mut window = Window::new(0, 0);
    for row in [1, 2, 1, 2] {
        let _ = window.send([down(circle(row)), up(circle(row))]);
    }
    for row in [1, 2] {
        let before = Snapshot::now();
        let made = window.send([down(circle(row)), up(circle(row))]);
        let allocs = Snapshot::now().since(before).allocs();
        assert_eq!(window.sort(), row);
        assert_eq!(made, [0, 0, 0, 1], "one Paint");
        assert_eq!(allocs, 0, "to {row}");
    }
    let planted = Snapshot::now();
    drop(std::hint::black_box(Box::new(7_u64)));
    assert_eq!(
        Snapshot::now().since(planted).allocs(),
        1,
        "the count counts"
    );
}
