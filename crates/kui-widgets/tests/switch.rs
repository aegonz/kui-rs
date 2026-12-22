//! The switch: a click or Space flips a bound one on its release, in one
//! Paint with no Build; a press that is cancelled or let go outside asks
//! for nothing; Enter passes on; the knob slides to its exact place, jumps
//! with reduced motion, stays when the app refuses, and stands at the
//! app's value when the app writes one in the middle of a slide.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::node::{NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, QuadRec};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_types::catalog::CatalogId;
use kui_widgets::feel::{Curve, Fill, Layer, Motion, Recipe, State, Sweep, Transition};
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{Change, Component, Feel, Finish, Label, Part, Switch, Theme, Themes, Token, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};
/// The switch's kind in the widgets catalog.
const SWITCH: NodeKind = NodeKind::of(CatalogId::WIDGETS, 51);
/// How far the knob travels, in points: a 36 point groove, an 18 point
/// knob, a point left at each end.
const TRAVEL: f32 = 16.0;
/// A refresh.
const FRAME: Duration = Duration::from_millis(8);

static GROOVE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bay))];
static FILLED: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Accent))];
static KNOB: [Layer; 1] = [Layer::Face(Fill::Flat(Token::TextStrong))];
static KNOB_BLOCKED: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Danger))];
static TRACK: Recipe = Recipe {
    layout: Part::TRACK.room(),
    ..Recipe::flat(&GROOVE, Token::Text)
};
static FILL: Recipe = Recipe {
    layout: Part::FILL.room(),
    ..Recipe::flat(&FILLED, Token::Text)
};
/// A flat knob that slides for 80 ms, in a straight line.
static THUMB: Recipe = {
    let mut thumb = Recipe {
        layout: Part::THUMB.room(),
        ..Recipe::flat(&KNOB, Token::Text)
    };
    thumb.motion[Motion::Select as usize] = Transition {
        ms: 80,
        curve: Curve::Linear,
        sweep: Sweep::Flip,
    };
    thumb.states[State::Blocked as usize].layers = &KNOB_BLOCKED;
    thumb
};
static TESTED: Feel = FEEL
    .derive("switch")
    .part(Part::TRACK, &TRACK)
    .part(Part::FILL, &FILL)
    .part(Part::THUMB, &THUMB);

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

kui_core::state! {
    struct Page {
        on: Local<bool>,
        /// Whether the app takes a change it is handed.
        takes: Local<bool>,
        changes: Local<Vec<Change<bool>>>,
    }
}

/// The app's reducer: it notes the change, and takes it if it may.
fn decide(cx: &mut ActionCx<'_>, st: StateId<Page>, (): (), change: Change<bool>) {
    let _ = cx.update(st, |page, marks| {
        page.changes.edit(marks, |seen| seen.push(change));
        if *page.takes.current() {
            page.on.set(marks, change.to);
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    /// Bound to the cell, with a label.
    Bound,
    /// The app decides.
    Of,
    /// Bound, and disabled.
    Disabled,
    /// Bound, and drawn blocked.
    Blocked,
    /// [`Self::Bound`] over the same words as a label of their own.
    OverLabel,
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    show: Show,
    style: StyleId,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let (st, style) = (self.st, self.style);
        ui.column().show(|ui| match self.show {
            Show::Bound => {
                ui.add(Switch::bind(Page::on(st)).label("Play sounds", style));
            }
            Show::Of => {
                ui.add(Switch::of(Page::on(st)).then(Action::new(st, (), decide)));
            }
            Show::Disabled => {
                ui.add(Switch::bind(Page::on(st)).enabled(false));
            }
            Show::Blocked => {
                ui.add(Switch::bind(Page::on(st)).blocked(true));
            }
            Show::OverLabel => {
                ui.add(Switch::bind(Page::on(st)).label("Play sounds", style));
                ui.add(Label::text("Play sounds", style));
            }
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
    /// The knob's row, found once: a frame allocates nothing of the test's.
    row: Option<u32>,
    /// The knob's row's translation, from the frames' row writes.
    shift: f32,
}

impl Window {
    fn new(show: Show) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let config = Config::default().with_text(TextConfig::new(fonts(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(640, 400, 2.0);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, &TESTED).install(&mut lease);
        let st = lease.insert_state(|cx| Page {
            on: cx.local(false),
            takes: cx.local(true),
            changes: cx.local(Vec::new()),
        });
        let phases = unrooted.root(themes.root(View { st, show, style }));
        let mut window = Self {
            phases,
            themes,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::default(),
            st,
            t0: Instant::now(),
            now: Duration::ZERO,
            row: None,
            shift: f32::NAN,
        };
        let _ = window.frame();
        assert_eq!(window.shift, 0.0, "the first frame places the knob");
        let _ = window.frame();
        window
    }

    /// The next frame, a refresh later: the visits of Build, Measure,
    /// Place, Paint and Props.
    fn frame(&mut self) -> [u64; 5] {
        self.now += FRAME;
        let before = self.phases.visits();
        self.delta.reset();
        let _ = (self.phases).frame_sampled(false, self.t0 + self.now, &mut self.delta);
        let row = self.row.unwrap_or_else(|| {
            let nodes = self.phases.nodes();
            let row = nodes.node(self.node()).expect("mounted").rows().get(0);
            row.expect("the knob's row").index()
        });
        self.row = Some(row);
        if let Some(write) = self.delta.rows().iter().find(|w| w.id.index() == row) {
            self.shift = write.row.affine[2][0];
        }
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| made.lane(lane))
    }

    fn node(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let mut stack = vec![self.phases.root()];
        while let Some(id) = stack.pop() {
            if nodes.node(id).expect("mounted").kind() == SWITCH {
                return id;
            }
            stack.extend(nodes.children(id).expect("mounted").iter());
        }
        panic!("a switch");
    }

    /// The knob's shift from its resting place, as its row was last
    /// written.
    const fn shift(&self) -> f32 {
        self.shift
    }

    /// The left edge of the quad filled with `token`, if there is one.
    fn quad(&self, token: Token) -> Option<f32> {
        let fill = Some(self.themes.look().paint(token));
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let segments = delta.segments().iter();
        let mut quads = segments
            .flat_map(|segment| delta.runs_of(segment).iter())
            .filter_map(|run| delta.run_records::<QuadRec>(run))
            .flatten();
        quads
            .find(|quad| quad.fill_paint() == fill)
            .map(|quad| quad.rect[0])
    }

    /// Where the knob shows, from the groove's left edge.
    fn knob(&self) -> f32 {
        let at = self.quad(Token::TextStrong).expect("a knob");
        at + self.shift() - self.quad(Token::Bay).expect("a groove")
    }

    fn send(&mut self, inputs: impl IntoIterator<Item = Input>) -> [u64; 5] {
        for input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    /// The middle of the switch's groove, in the window (the switch sits
    /// at the page's corner).
    fn middle(&self) -> Point {
        let [_, _, _, height] = self.phases.rect(self.node()).expect("laid out");
        Point::new(18.0, 0.5 * height)
    }

    fn write(&mut self, write: impl FnOnce(&mut Page, &mut kui_core::phase::Marks)) -> [u64; 5] {
        let st = self.st;
        let _ = self.phases.lease().update(st, write);
        self.frame()
    }

    fn on(&mut self) -> bool {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("the page").on.get(&lease)
    }

    fn changes(&mut self) -> Vec<Change<bool>> {
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        page.changes.get(&lease).clone()
    }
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

/// The window takes the press back (it lost key focus with the button
/// down).
fn cancel() -> Input {
    Input::Cancel {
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

/// A click flips the cell as the button comes up, with one Paint and no
/// Build, Measure or Place, and the fill shows in that frame.
#[test]
fn a_click_flips_a_bound_switch_on_its_release_without_a_build() {
    let mut window = Window::new(Show::Bound);
    let at = window.middle();
    assert_eq!(window.quad(Token::Accent), None, "off: no fill");
    let _ = window.send([down(at)]);
    assert!(!window.on(), "a press alone changes nothing");
    let [build, measure, place, paint, _] = window.send([up(at)]);
    assert!(window.on(), "its release flips it");
    assert_eq!([build, measure, place, paint], [0, 0, 0, 1]);
    assert!(window.quad(Token::Accent).is_some(), "the fill at once");
    let _ = window.send([down(at), up(at)]);
    assert!(!window.on(), "and back");
}

/// Space flips it as it comes up, with the same work, and Enter does not.
#[test]
fn space_flips_on_its_release_and_enter_does_not() {
    let mut window = Window::new(Show::Bound);
    let node = window.node();
    window.phases.lease().focus(Some(node));
    let _ = window.send([]);
    let _ = window.send([key(NamedKey::Space, true)]);
    assert!(!window.on(), "held");
    let [build, measure, place, paint, _] = window.send([key(NamedKey::Space, false)]);
    assert!(window.on());
    assert_eq!([build, measure, place, paint], [0, 0, 0, 1]);
    let _ = window.send([key(NamedKey::Enter, true), key(NamedKey::Enter, false)]);
    assert!(window.on(), "Enter is the form's");
}

/// A press that the window takes back, one let go outside, and any on a
/// disabled switch ask for nothing.
#[test]
fn a_cancelled_press_asks_for_nothing() {
    let mut window = Window::new(Show::Of);
    let at = window.middle();
    let _ = window.send([down(at), cancel(), up(at)]);
    let _ = window.send([down(at), up(Point::new(300.0, 190.0))]);
    assert_eq!(window.changes(), [], "cancelled, and let go outside");
    let _ = window.send([down(at), up(at)]);
    let flip = Change {
        from: false,
        to: true,
    };
    assert_eq!(window.changes(), [flip], "control: a whole click asks");

    let mut window = Window::new(Show::Disabled);
    let at = window.middle();
    let _ = window.send([down(at), up(at)]);
    assert!(!window.on(), "disabled");
}

/// The knob leaves its old place, moves one way, and ends exactly at its
/// resting place, after which nothing more runs.
#[test]
fn the_knob_slides_to_its_exact_place() {
    let mut window = Window::new(Show::Bound);
    let (at, off) = (window.middle(), window.knob());
    let _ = window.send([down(at), up(at)]);
    let mut seen = vec![window.knob()];
    for _ in 0..20 {
        let made = window.frame();
        assert!(
            made == [0, 0, 0, 0, 1] || made == [0; 5],
            "a slide moves a row and draws nothing: {made:?}"
        );
        seen.push(window.knob());
    }
    assert_eq!(window.phases.recheck_paint(), []);
    assert!(
        seen[0] < off + 0.25 * TRAVEL,
        "it starts from off: {seen:?}"
    );
    assert!(seen.windows(2).all(|pair| pair[1] >= pair[0]), "{seen:?}");
    assert!(
        seen.iter()
            .any(|&x| x > off + 0.25 * TRAVEL && x < off + 0.75 * TRAVEL),
        "it is seen on its way: {seen:?}"
    );
    assert_eq!(*seen.last().expect("frames"), off + TRAVEL, "exactly on");
    assert_eq!(window.shift(), 0.0);
    assert_eq!(window.frame(), [0; 5], "at rest, nothing runs");
}

/// Turned back on its way, the knob goes back from where it is.
#[test]
fn a_flip_in_the_middle_of_a_slide_turns_back_with_no_jump() {
    let mut window = Window::new(Show::Bound);
    let (at, off) = (window.middle(), window.knob());
    let _ = window.send([down(at), up(at)]);
    for _ in 0..5 {
        let _ = window.frame();
    }
    let on_its_way = window.knob();
    assert!(on_its_way > off && on_its_way < off + TRAVEL);
    let _ = window.send([down(at), up(at)]);
    let step = TRAVEL * FRAME.as_secs_f32() / 0.080;
    let turned = window.knob();
    assert!(
        (turned - on_its_way).abs() <= 1.5 * step,
        "from {on_its_way} to {turned} in one frame"
    );
    for _ in 0..20 {
        let _ = window.frame();
    }
    assert_eq!(window.knob(), off);
}

/// With reduced motion the knob is at its place in the flip's own frame.
#[test]
fn with_reduced_motion_the_knob_jumps() {
    let mut window = Window::new(Show::Bound);
    window.phases.set_motion_mode(MotionMode::Off);
    let _ = window.frame();
    let (at, off) = (window.middle(), window.knob());
    let _ = window.send([down(at), up(at)]);
    assert_eq!(window.knob(), off + TRAVEL);
    assert_eq!(window.frame(), [0; 5]);
}

/// A change the app refuses moves nothing and draws no more frames; one it
/// takes slides.
#[test]
fn a_refused_change_never_moves_the_knob() {
    let mut window = Window::new(Show::Of);
    let _ = window.write(|page, marks| {
        page.takes.set(marks, false);
    });
    let (at, off) = (window.middle(), window.knob());
    let _ = window.send([down(at), up(at)]);
    assert_eq!(window.changes().len(), 1, "it asked");
    for _ in 0..4 {
        assert_eq!(window.knob(), off);
        assert_eq!(window.frame()[4], 0, "no slide runs");
    }
    let _ = window.write(|page, marks| {
        page.takes.set(marks, true);
    });
    let _ = window.send([down(at), up(at)]);
    let _ = window.frame();
    assert!(window.shift() < 0.0, "control: a change taken slides");
}

/// The app's own write shows at once, also in the middle of a slide the
/// other way.
#[test]
fn a_value_the_app_writes_shows_at_once() {
    let mut window = Window::new(Show::Bound);
    let off = window.knob();
    let _ = window.write(|page, marks| {
        page.on.set(marks, true);
    });
    assert_eq!(window.knob(), off + TRAVEL, "no slide for the app's write");
    let at = window.middle();
    let _ = window.send([down(at), up(at)]);
    let _ = window.frame();
    assert!(window.shift() > 0.0, "sliding to off");
    let _ = window.write(|page, marks| {
        page.on.set(marks, true);
    });
    for _ in 0..12 {
        assert_eq!(window.knob(), off + TRAVEL, "at the app's value");
        let _ = window.frame();
    }
}

/// Its groove, fill and knob are the theme's parts; the fill is `Primary`.
#[test]
fn it_draws_the_themes_parts() {
    assert_eq!(TESTED.recipe(Part::TRACK, Finish::Neutral), &TRACK);
    let mut window = Window::new(Show::Bound);
    assert_eq!(window.knob(), 1.0, "a point from the groove's left end");
    let _ = window.write(|page, marks| {
        page.on.set(marks, true);
    });
    assert_eq!(window.quad(Token::Bay), window.quad(Token::Accent));
    assert_eq!(window.knob(), 1.0 + TRAVEL);
}

/// A click on its label's last letter flips it, as one on its groove does;
/// past the label's end is not the switch.
#[test]
fn its_label_is_part_of_its_target() {
    let mut window = Window::new(Show::OverLabel);
    let y = window.middle().y;
    let node = window.node();
    let nodes = window.phases.nodes();
    let column = nodes.node(node).expect("mounted").parent().expect("a page");
    let words = nodes.children(column).expect("mounted").iter().next_back();
    let words = words.expect("the label");
    assert_ne!(words, node);
    let width = |id| window.phases.rect(id).expect("laid out")[2];
    let (width, words) = (width(node), width(words));
    assert!(words > 40.0, "control: {words}");
    // The groove is 36 points wide, and 8 stand between it and the words.
    assert!(
        (width - (44.0 + words)).abs() <= 0.5,
        "all of the words: {width}, {words}"
    );
    let last = Point::new(44.0 + words - 2.0, y);
    let _ = window.send([down(last), up(last)]);
    assert!(window.on());
    let past = Point::new(width + 20.0, y);
    let _ = window.send([down(past), up(past)]);
    assert!(window.on(), "past its end");
}

/// Blocked, it draws so and still works.
#[test]
fn a_blocked_switch_draws_blocked_and_still_works() {
    let mut window = Window::new(Show::Blocked);
    assert!(window.quad(Token::Danger).is_some(), "the blocked knob");
    let at = window.middle();
    let _ = window.send([down(at), up(at)]);
    assert!(window.on());
}

/// The app wrote the value back in the middle of a slide: a new flip starts
/// from where the knob stands, not from where the old slide got to.
#[test]
fn a_flip_after_the_apps_write_starts_from_rest() {
    let mut window = Window::new(Show::Bound);
    let (at, off) = (window.middle(), window.knob());
    let _ = window.send([down(at), up(at)]);
    for _ in 0..5 {
        let _ = window.frame();
    }
    let _ = window.write(|page, marks| {
        page.on.set(marks, false);
    });
    assert_eq!(window.knob(), off, "at the app's value");
    let _ = window.send([down(at), up(at)]);
    assert!(
        window.knob() < off + 0.25 * TRAVEL,
        "from {off}: {}",
        window.knob()
    );
}

/// Once warm, a flip and its whole slide allocate nothing.
#[test]
fn a_warm_flip_allocates_nothing() {
    let mut window = Window::new(Show::Bound);
    let at = window.middle();
    let flip = |window: &mut Window| {
        let _ = window.send([down(at), up(at)]);
        for _ in 0..20 {
            let _ = window.frame();
        }
    };
    for _ in 0..4 {
        flip(&mut window);
    }
    for to in [true, false] {
        let before = Snapshot::now();
        flip(&mut window);
        let allocs = Snapshot::now().since(before).allocs();
        assert_eq!(window.on(), to);
        assert_eq!(allocs, 0, "to {to}");
    }
    let planted = Snapshot::now();
    drop(std::hint::black_box(Box::new(7_u64)));
    assert_eq!(
        Snapshot::now().since(planted).allocs(),
        1,
        "the count counts"
    );
}
