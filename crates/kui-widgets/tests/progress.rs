//! The progress bar: as wide as its place; filled as far as its value goes,
//! to a whole device pixel; a new value is one Paint, and one too small to
//! show redraws nothing; past its limit it is full and `Negative`.

use std::time::Instant;

use kui_core::cells::Local;
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, Phases, StateId};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, QuadRec};
use kui_widgets::feel::{Fill, Layer, Recipe};
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{Component, Feel, Finish, Part, Progress, Theme, Themes, Token, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 32,
    runs: 128,
    edits: 32,
    ids: 64,
};
/// The page's width, in points.
const WIDTH: f32 = 200.0;

static GROOVE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bay))];
static GOOD: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Accent))];
static OVER: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Danger))];
const fn flat(layers: &'static [Layer], part: Part) -> Recipe {
    Recipe {
        layout: part.room(),
        ..Recipe::flat(layers, Token::Text)
    }
}
static TRACK: Recipe = flat(&GROOVE, Part::TRACK);
static FILL: Recipe = flat(&GOOD, Part::FILL);
static FILL_OVER: Recipe = flat(&OVER, Part::FILL);
static TESTED: Feel = FEEL
    .derive("progress")
    .part(Part::TRACK, &TRACK)
    .part(Part::FILL, &FILL)
    .with(Part::FILL, Finish::Negative, &FILL_OVER);

kui_core::state! {
    struct Job {
        done: Local<f32>,
    }
}

#[derive(PartialEq)]
struct View(StateId<Job>);

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().show(|ui| {
            ui.add(Progress::of(Job::done(self.0)).tones(0.8, 1.0));
        });
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
    job: StateId<Job>,
    /// The Paints its first frame ran.
    first_paints: u64,
}

impl Window {
    fn new(done: f32) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport((WIDTH * 2.0) as u32, 100, 2.0);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, &TESTED).install(&mut lease);
        let job = lease.insert_state(|cx| Job {
            done: cx.local(done),
        });
        let phases = unrooted.root(themes.root(View(job)));
        let mut window = Self {
            phases,
            themes,
            delta: FrameDelta::with_capacity(CAP),
            job,
            first_paints: 0,
        };
        [.., window.first_paints] = window.frame();
        window
    }

    /// The next frame's visits of Build, Measure, Place and Paint.
    fn frame(&mut self) -> [u64; 4] {
        let before = self.phases.visits();
        self.delta.reset();
        let _ = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT].map(|lane| made.lane(lane))
    }

    fn set(&mut self, done: f32) -> [u64; 4] {
        let _ = self.phases.lease().update(self.job, |job, marks| {
            job.done.set(marks, done);
        });
        self.frame()
    }

    /// The width of the bar's quad filled with `token`, in points.
    fn width(&self, token: Token) -> Option<f32> {
        let fill = Some(self.themes.look().paint(token));
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let segments = delta.segments().iter();
        let mut quads = segments
            .flat_map(|segment| delta.runs_of(segment).iter())
            .filter_map(|run| delta.run_records::<QuadRec>(run))
            .flatten();
        let quad = quads.find(|quad| quad.fill_paint() == fill)?;
        let [x0, _, x1, _] = quad.rect;
        Some(x1 - x0)
    }
}

/// A bar on a page reaches the screen: its first frame runs its Paint and
/// writes a segment that holds its groove. (Only a node mounted with a
/// segment paints; the first version had none, and drew nothing at all.)
#[test]
fn a_mounted_bar_paints() {
    let window = Window::new(0.0);
    assert!(window.first_paints > 0, "its Paint ran");
    assert!(!window.delta.segments().is_empty(), "and wrote a segment");
    assert!(window.width(Token::Bay).is_some(), "with its groove");
}

/// The groove takes its place's whole width, and the fill its share of it;
/// a new value is one Paint and lays nothing out.
#[test]
fn the_fill_is_the_values_share_of_the_place() {
    let mut window = Window::new(0.0);
    assert_eq!(window.width(Token::Bay), Some(WIDTH));
    assert_eq!(window.width(Token::Accent), None, "nothing done");
    assert_eq!(window.set(0.25), [0, 0, 0, 1]);
    assert_eq!(window.width(Token::Accent), Some(50.0));
}

/// A value whose end falls on the same device pixel writes no segment, so
/// the screen is not redrawn; one a pixel on does.
#[test]
fn a_change_too_small_to_show_redraws_nothing() {
    let mut window = Window::new(0.5);
    // Half a point is a device pixel at scale 2: 1/400 of the bar.
    let _ = window.set(0.5 + 0.4 / 400.0);
    assert!(window.delta.segments().is_empty(), "under half a pixel");
    let _ = window.set(0.5 + 1.0 / 400.0);
    assert_eq!(window.delta.segments().len(), 1, "control: a whole pixel");
    assert_eq!(window.width(Token::Accent), Some(100.5));
}

/// Past the limit the bar is full and `Negative`; no number empties it.
#[test]
fn past_its_limit_it_is_full_and_negative() {
    let mut window = Window::new(1.0);
    assert_eq!(window.width(Token::Accent), Some(WIDTH), "full, not over");
    let _ = window.set(1.5);
    assert_eq!(window.width(Token::Danger), Some(WIDTH));
    let _ = window.set(f32::NAN);
    assert_eq!(window.width(Token::Danger), None);
    assert_eq!(window.width(Token::Accent), None);
}

/// The first pixels of the fill stay inside the groove's round end: as high
/// as they are long, in the middle of the bar.
#[test]
fn the_first_pixels_stay_inside_the_round_end() {
    let window = Window::new(1.0 / 400.0);
    let fill = Some(window.themes.look().paint(Token::Accent));
    let mut delta = FrameDelta::with_capacity(CAP);
    window.phases.replay(&mut delta);
    let quad = delta
        .segments()
        .iter()
        .flat_map(|segment| delta.runs_of(segment).iter())
        .filter_map(|run| delta.run_records::<QuadRec>(run))
        .flatten()
        .find(|quad| quad.fill_paint() == fill)
        .expect("a dot");
    assert_eq!(quad.rect, [0.0, 1.75, 0.5, 2.25]);
}

/// Once warm, a new value is one Paint and allocates nothing.
#[test]
fn a_warm_change_allocates_nothing() {
    let mut window = Window::new(0.0);
    for done in [0.25, 0.5, 0.25, 0.5] {
        let _ = window.set(done);
    }
    for done in [0.25, 0.5] {
        let before = Snapshot::now();
        let made = window.set(done);
        let allocs = Snapshot::now().since(before).allocs();
        assert_eq!(made, [0, 0, 0, 1], "one Paint");
        assert_eq!(allocs, 0, "to {done}");
    }
    assert_eq!(window.phases.recheck_paint(), []);
    let planted = Snapshot::now();
    drop(std::hint::black_box(Box::new(7_u64)));
    assert_eq!(
        Snapshot::now().since(planted).allocs(),
        1,
        "the count counts"
    );
}
