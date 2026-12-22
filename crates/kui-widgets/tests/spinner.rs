//! The spinner and the busy bar at exact sample times, with no window loop:
//! what each Paint draws, when it asks for the next one, and the figure's
//! pixels. A frame runs at every sample a test names, whether one was asked
//! for or not, so a Paint counted here is one the widget asked for.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::layout::{Size, SizedBox};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId};
use kui_core::time::FrameInstant;
use kui_oracle::{Item, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, FrameDelta, LineCap, LineRec, Paint, PaletteEntry, QuadRec, Record,
    RowLocal, RowResolved,
};
use kui_widgets::probe::{THEME, cycle_epoch};
use kui_widgets::{BusyBar, Component, Mute, Spinner, Themes, Token, Ui};

const MS: Duration = Duration::from_millis(1);
const S: Duration = Duration::from_secs(1);
/// The breath's period where motion is reduced, and the strengths it steps
/// through: from full down to 0.45 in twelve steps and back.
const BREATH: Duration = Duration::from_secs(2);
const BREATH_STEPS: usize = 13;
/// A 120 Hz refresh.
const REFRESH: Duration = Duration::from_nanos(8_333_333);
/// The bar's width, in points.
const BAR: f32 = 200.0;

kui_core::state! {
    struct Page {
        busy: Local<bool>,
        /// Mounts the second figure of [`Show::Two`].
        second: Local<bool>,
        /// Gives the figure of [`Show::Delayed`] the default delay.
        late: Local<bool>,
    }
}

/// What the page shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Show {
    Spinner,
    /// Shown at once.
    AtOnce,
    Stepped,
    /// Under a look that mutes motion.
    Muted,
    /// Of this size, at once.
    Sized(f32),
    /// One at once, and one more once `second` is set.
    Two,
    /// A bar this wide, or in a row, which gives it no width.
    Bar(Option<f32>),
    /// A bar 20 points wide, after the default delay: its part moves a
    /// pixel every few refreshes, so pacing by the pixel would skip most.
    BarAfterDelay,
    /// At once, or after the default delay while `late` is set.
    Delayed,
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    show: Show,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let busy = Page::busy(self.st);
        let at_once = Spinner::new().after(Duration::ZERO);
        ui.column().show(|ui| match self.show {
            Show::Spinner => {
                ui.add(Spinner::new().active(busy));
            }
            Show::AtOnce => {
                ui.add(at_once.active(busy));
            }
            Show::Stepped => {
                ui.add(at_once.stepped().active(busy));
            }
            Show::Muted => {
                let muted = ui.current_look().mute(Mute::MOTION);
                ui.look(muted, |ui| {
                    ui.add(at_once.active(busy));
                });
            }
            Show::Sized(size) => {
                ui.add(at_once.size(size).ink(Token::Text));
            }
            Show::Two => {
                ui.add(at_once.clone());
                if *ui.read(&ui.state(self.st).second) {
                    ui.add(at_once);
                }
            }
            Show::Delayed => {
                let late = *ui.read(&ui.state(self.st).late);
                let spinner = if late { Spinner::new() } else { at_once };
                ui.add(spinner.active(busy));
            }
            Show::BarAfterDelay => {
                ui.sized(SizedBox::fixed(Size::new(20.0, 20.0))).show(|ui| {
                    ui.column().show(|ui| {
                        ui.add(BusyBar::new().active(busy));
                    });
                });
            }
            Show::Bar(width) => {
                let bar = BusyBar::new().after(Duration::ZERO).active(busy);
                match width {
                    Some(width) => {
                        ui.sized(SizedBox::fixed(Size::new(width, 20.0)))
                            .show(|ui| {
                                ui.column().show(|ui| {
                                    ui.add(bar);
                                });
                            });
                    }
                    None => {
                        ui.row().show(|ui| {
                            ui.add(bar);
                        });
                    }
                }
            }
        });
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
    st: StateId<Page>,
    t0: Instant,
    scale: f32,
    /// Every row the frames wrote: no replay holds those a node's Props
    /// writes.
    rows: BTreeMap<u32, RowLocal>,
}

impl Window {
    /// A window showing `show`, its wait off, its first frame sampled at
    /// `t0`.
    fn new(show: Show, t0: Instant, scale: f32) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport((240.0 * scale) as u32, (64.0 * scale) as u32, scale);
        let (st, themes) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                busy: cx.local(false),
                second: cx.local(false),
                late: cx.local(false),
            });
            (st, themes)
        };
        let mut window = Self {
            phases: unrooted.root(themes.root(View { st, show })),
            themes,
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 64 << 10,
                segments: 64,
                runs: 128,
                edits: 64,
                ids: 64,
            }),
            st,
            t0,
            scale,
            rows: BTreeMap::new(),
        };
        let _ = window.frame(Duration::ZERO);
        window
    }

    /// A window at 2x whose clock starts on the wait figures' cycle epoch:
    /// each frame is at the same place of their cycles in every run.
    fn now(show: Show) -> Self {
        Self::new(show, cycle_epoch(), 2.0)
    }

    /// One frame sampled at `t0 + at`: the visits of Build, Measure, Place,
    /// Paint and Props.
    fn frame(&mut self, at: Duration) -> [u64; 5] {
        self.run(false, at)
    }

    fn run(&mut self, full: bool, at: Duration) -> [u64; 5] {
        let before = self.phases.visits();
        self.delta.reset();
        let _ = self
            .phases
            .frame_sampled(full, self.t0 + at, &mut self.delta);
        for write in self.delta.rows() {
            self.rows.insert(write.id.index(), write.row);
        }
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| made.lane(lane))
    }

    fn set_busy(&mut self, busy: bool) {
        self.phases
            .lease()
            .update(self.st, |page, marks| page.busy.set(marks, busy));
    }

    fn set_late(&mut self, late: bool) {
        self.phases
            .lease()
            .update(self.st, |page, marks| page.late.set(marks, late));
    }

    fn set_motion(&mut self, mode: MotionMode) {
        self.themes.set_motion(&mut self.phases.lease(), mode);
    }

    /// When the window next wakes for a Paint, from `t0`.
    fn wake(&self) -> Option<Duration> {
        self.phases.next_paint_wake().map(|at| at - self.t0)
    }

    /// The figures, in tree order.
    fn figures(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let (mut out, mut stack) = (Vec::new(), vec![self.phases.root()]);
        while let Some(id) = stack.pop() {
            let node = nodes.node(id).expect("mounted");
            if node.flags().contains(NodeFlags::WAKES) {
                out.push(id);
            }
            let children: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
            stack.extend(children.into_iter().rev());
        }
        out
    }

    fn replay(&self) -> FrameDelta {
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 64 << 10,
            segments: 64,
            runs: 128,
            edits: 64,
            ids: 64,
        });
        self.phases.replay(&mut delta);
        delta
    }

    /// The `nth` figure's records of `R`'s kind, each with its row.
    fn records<R: Record + Copy>(&self, nth: usize) -> Vec<(R, u32)> {
        let (node, delta) = (self.figures()[nth], self.replay());
        let mut out = Vec::new();
        for write in delta.segments() {
            if write.id.index() != node.index() {
                continue;
            }
            for run in delta.runs_of(write) {
                let records = delta.run_records::<R>(run).unwrap_or_default();
                out.extend(records.iter().map(|&record| (record, run.row)));
            }
        }
        out
    }

    /// The `nth` figure's lines.
    fn lines(&self, nth: usize) -> Vec<LineRec> {
        let lines = self.records(nth).into_iter();
        lines.map(|(line, _)| line).collect()
    }

    /// The bar's quads, each as its box and what its own rows shift and
    /// fade it by.
    fn quads(&self) -> Vec<([f32; 4], f32, f32)> {
        let node = self.figures()[0];
        let origin = self.phases.origin_row(node).map(|row| row.index());
        let quads = self.records::<QuadRec>(0).into_iter();
        quads
            .map(|(quad, row)| {
                let (mut shift, mut strength) = (0.0, 1.0);
                let mut row = Some(row);
                while let Some(at) = row.filter(|_| row != origin) {
                    let local = self.rows[&at];
                    shift += local.affine[2][0];
                    strength *= local.opacity;
                    row = local.parent().map(|parent| parent.get());
                }
                (quad.rect, shift, strength)
            })
            .collect()
    }

    /// The `nth` figure's spokes' strengths, 0 to 255, from the top.
    fn strengths(&self, nth: usize) -> Vec<u8> {
        let of = |line: &LineRec| match line.color_paint() {
            Some(Paint::Palette { alpha, .. }) => alpha,
            other => panic!("a spoke in a theme's ink, not {other:?}"),
        };
        self.lines(nth).iter().map(of).collect()
    }

    /// A lone spinner's pixels over black: each one's red.
    fn coverage(&self) -> (usize, Vec<u8>) {
        let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
        for entry in &mut palette {
            entry.rgba = [1.0; 4];
        }
        let origin = RowResolved::new(
            [[self.scale, 0.0], [0.0, self.scale], [0.0, 0.0]],
            1.0,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        let lines = self.records::<LineRec>(0);
        let side = (self.phases.rect(self.figures()[0]).expect("laid out")[2] * self.scale) as u32;
        let rows = vec![origin; lines[0].1 as usize + 1];
        let items: Vec<Item> = lines.into_iter().map(|(line, _)| line.into()).collect();
        let scene = Scene {
            width: side,
            height: side,
            clear: [0.0, 0.0, 0.0, 1.0],
            palette: &palette,
            rows: &rows,
            dashes: &DashEntry::default_table(),
        };
        let frame = kui_oracle::render(&scene, &items);
        let red = frame.image().pixels().map(|pixel| pixel.0[0]).collect();
        (side as usize, red)
    }
}

/// Where Paint's visits are in what [`Window::frame`] returns.
const PAINTS: usize = 3;

/// `paints` Paints, each followed by the bar's Props when `props`.
const fn only(paints: u64, props: bool) -> [u64; 5] {
    [0, 0, 0, paints, if props { paints } else { 0 }]
}

/// `lanes` at every refresh from `from` to `to`, summed.
fn refreshes(window: &mut Window, from: Duration, to: Duration) -> [u64; 5] {
    let mut sum = [0; 5];
    let mut at = from;
    while at < to {
        let made = window.frame(at);
        sum = std::array::from_fn(|lane| sum[lane] + made[lane]);
        at += REFRESH;
    }
    sum
}

#[test]
fn a_wait_shows_nothing_for_300_ms_and_asks_for_one_frame() {
    let mut window = Window::now(Show::Spinner);
    assert_eq!((window.lines(0), window.wake()), (vec![], None), "off");
    window.set_busy(true);
    assert_eq!(window.frame(10 * MS), only(1, false), "the wait starts");
    assert_eq!(window.wake(), Some(310 * MS), "one wake, at its end");
    assert_eq!(
        refreshes(&mut window, 11 * MS, 309 * MS),
        only(0, false),
        "a Paint during the delay"
    );
    assert_eq!(window.frame(309 * MS), only(0, false), "299 ms into it");
    assert_eq!(window.lines(0), vec![]);
    assert_eq!(window.frame(310 * MS), only(1, false), "300 ms into it");
    assert_eq!(window.lines(0).len(), 8);
    // Faint first, then its full strength within 200 ms.
    let peak = |window: &Window| *window.strengths(0).iter().max().expect("eight");
    let mut last = peak(&window);
    assert_eq!(last, 0);
    for at in [350, 400, 450, 500] {
        assert_eq!(window.frame(at * MS), only(1, false));
        let now = peak(&window);
        assert!(now > last, "{now} after {last} at {at} ms");
        last = now;
    }
    let _ = window.frame(510 * MS);
    assert!(peak(&window) > 225, "full strength: {}", peak(&window));
}

#[test]
fn an_answer_within_the_delay_draws_nothing_and_the_next_wait_has_its_own() {
    let mut window = Window::now(Show::Spinner);
    window.set_busy(true);
    let _ = window.frame(10 * MS);
    window.set_busy(false);
    assert_eq!(window.frame(290 * MS), only(1, false));
    assert_eq!((window.lines(0), window.wake()), (vec![], None));
    window.set_busy(true);
    let _ = window.frame(300 * MS);
    assert_eq!(window.wake(), Some(600 * MS), "a new wait, a new delay");
    let _ = window.frame(600 * MS);
    assert_eq!(window.lines(0).len(), 8);
    // Switched off it goes in that frame, and asks for no other.
    window.set_busy(false);
    let _ = window.frame(610 * MS);
    assert_eq!((window.lines(0), window.wake()), (vec![], None));
    assert_eq!(
        refreshes(&mut window, 620 * MS, 2 * S),
        only(0, false),
        "a Paint while it is off"
    );
}

/// A wait's delay only shortens while the wait lasts: a figure shown at
/// once is neither hidden nor faded when its delay goes back to 300 ms
/// within the first 300 ms (as a Request's does when an app's edit ends a
/// press's hold). At full strength its brightest spoke is at least
/// 1 - 0.8 / 7 of the ink's alpha, whatever the turn. The next wait has
/// the delay it is given.
#[test]
fn a_delay_lengthened_while_it_shows_does_not_hide_the_figure() {
    let mut window = Window::now(Show::Delayed);
    let peak = |window: &Window| window.strengths(0).into_iter().max().unwrap_or(0);
    window.set_busy(true);
    let _ = window.frame(10 * MS);
    let full = peak(&window);
    assert!(full > 0, "at once");
    window.set_late(true);
    let mut at = 110 * MS;
    while at < 700 * MS {
        let _ = window.frame(at);
        let now = peak(&window);
        // A count of margin for the alphas' rounding.
        assert!(
            (u32::from(now) + 1) * 100 >= u32::from(full) * 88,
            "{now} at {at:?}"
        );
        at += REFRESH;
    }
    window.set_busy(false);
    let _ = window.frame(710 * MS);
    window.set_busy(true);
    let _ = window.frame(720 * MS);
    assert_eq!((window.lines(0), window.wake()), (vec![], Some(1020 * MS)));
}

#[test]
fn it_turns_once_a_second_and_every_figure_is_at_the_same_place() {
    let mut window = Window::now(Show::Two);
    let _ = window.frame(100 * MS);
    let first = window.strengths(0);
    assert_eq!(first.len(), 8);
    assert!(
        *first.iter().min().expect("eight") >= 45,
        "a spoke gone: {first:?}"
    );
    // An eighth of a turn later each spoke is as the one before it was:
    // clockwise.
    let _ = window.frame(225 * MS);
    let next = window.strengths(0);
    for (i, &was) in first.iter().enumerate() {
        let now = next[(i + 1) % 8];
        assert!(now.abs_diff(was) <= 1, "{first:?} then {next:?}");
    }
    let _ = window.frame(1_100 * MS);
    assert_eq!(window.strengths(0), first, "a whole turn");
    // No spoke jumps from one refresh to the next.
    let (mut last, mut at) = (first.clone(), 1_100 * MS);
    while at < 2_100 * MS {
        at += REFRESH;
        let _ = window.frame(at);
        let now = window.strengths(0);
        for (was, is) in last.iter().zip(&now) {
            assert!(is.abs_diff(*was) <= 15, "{last:?} then {now:?}");
        }
        last = now;
    }
    // One mounted 2.37 s in is where the first one is.
    window
        .phases
        .lease()
        .update(window.st, |page, marks| page.second.set(marks, true));
    let _ = window.frame(2_370 * MS);
    assert_eq!(window.strengths(0), window.strengths(1));
    let _ = window.frame(2_700 * MS);
    assert_eq!(window.strengths(0), window.strengths(1));
    assert_ne!(window.strengths(0), first, "0.7 of a turn on");
}

/// A test's clock may start before the process's first wait: the turn is
/// the same one, counted back.
#[test]
fn a_sample_before_the_first_wait_of_the_process_is_on_the_same_turn() {
    let now = Instant::now();
    // Shown at once, so the cycle epoch has been read by now, here or by
    // an earlier test.
    let _ = Window::new(Show::Two, now, 2.0);
    // Earlier than any other test's samples, and than the epoch.
    let early = now.checked_sub(100 * S).expect("up for longer");
    let mut before = Window::new(Show::Two, early, 2.0);
    let mut after = Window::new(Show::Two, early + 2_000 * S, 2.0);
    for at in [130 * MS, 777 * MS] {
        let _ = (before.frame(at), after.frame(at));
        assert_eq!(before.strengths(0), after.strengths(0), "at {at:?}");
    }
}

/// A recheck draws as the frame would and changes nothing, the wait's
/// start included.
#[test]
fn a_recheck_does_not_start_the_wait() {
    let mut window = Window::now(Show::Spinner);
    window.set_busy(true);
    let later = FrameInstant::from_input(window.t0 + 5 * S);
    let _ = window.phases.recheck_paint_at(later);
    let _ = window.frame(10 * MS);
    assert_eq!(window.wake(), Some(310 * MS));
}

#[test]
fn stepped_it_paints_eight_times_a_second() {
    let mut window = Window::now(Show::Stepped);
    window.set_busy(true);
    let _ = window.frame(10 * MS);
    assert_eq!(
        refreshes(&mut window, 20 * MS, 2_020 * MS),
        only(16, false),
        "over two seconds"
    );
    // Nothing it draws changes before the step it asked for.
    let wake = window.wake().expect("the next step");
    for before in [100 * MS, 50 * MS, MS] {
        let sample = FrameInstant::from_input(window.t0 + wake - before);
        assert_eq!(window.phases.recheck_paint_at(sample), vec![]);
    }
    let was = window.strengths(0);
    let _ = window.frame(wake);
    let mut turned = was;
    turned.rotate_right(1);
    assert_eq!(window.strengths(0), turned, "one spoke on");
}

/// The figure where motion is reduced: every spoke alike, never gone,
/// changing at most 15 times a second, and as its wake says.
fn breathes(window: &mut Window, from: Duration) {
    let mut seen = Vec::new();
    let mut paints = 0;
    let mut each_second = [0; 10];
    let mut at = from;
    while at < from + 10 * S {
        let made = window.frame(at);
        assert_eq!(made, only(made[PAINTS], false));
        paints += made[PAINTS];
        each_second[(at - from).as_secs() as usize] += made[PAINTS];
        let spokes = window.strengths(0);
        assert_eq!(spokes, vec![spokes[0]; 8], "a spoke of its own at {at:?}");
        seen.push(spokes[0]);
        at += REFRESH;
    }
    assert!((60..=150).contains(&paints), "{paints} Paints in 10 s");
    assert!(each_second.iter().all(|&n| n <= 15), "{each_second:?}");
    let (low, high) = (
        *seen.iter().min().expect("seen"),
        *seen.iter().max().expect("seen"),
    );
    assert!((110..=125).contains(&low), "the faintest: {low}");
    assert!(high >= 250, "the strongest: {high}");
    let wake = window.wake().expect("the next step");
    let sample = FrameInstant::from_input(window.t0 + wake.saturating_sub(MS));
    assert_eq!(window.phases.recheck_paint_at(sample), vec![]);
}

#[test]
fn where_motion_is_reduced_it_fades_and_does_not_turn() {
    for mode in [MotionMode::Calm, MotionMode::Off] {
        let mut window = Window::now(Show::AtOnce);
        window.set_motion(mode);
        window.set_busy(true);
        breathes(&mut window, 10 * MS);
    }
    let mut window = Window::now(Show::Muted);
    window.set_busy(true);
    breathes(&mut window, 10 * MS);
    // The delay is the same, and no fade-in is played after it.
    let mut window = Window::now(Show::Spinner);
    window.set_motion(MotionMode::Off);
    window.set_busy(true);
    let _ = window.frame(10 * MS);
    assert_eq!((window.lines(0), window.wake()), (vec![], Some(310 * MS)));
    let _ = window.frame(310 * MS);
    assert!(window.strengths(0)[0] >= 110, "{:?}", window.strengths(0));
}

#[test]
fn reducing_motion_stops_a_turning_figure_at_its_next_paint() {
    let mut window = Window::now(Show::AtOnce);
    window.set_busy(true);
    let _ = window.frame(10 * MS);
    let turning = window.strengths(0);
    assert_ne!(turning, vec![turning[0]; 8]);
    window.set_motion(MotionMode::Off);
    breathes(&mut window, 20 * MS);
    // And back: the next step asks for every frame again.
    window.set_motion(MotionMode::Full);
    let wake = window.wake().expect("its next step");
    let _ = window.frame(wake);
    let turning = window.strengths(0);
    assert_ne!(turning, vec![turning[0]; 8]);
    assert_eq!(window.frame(wake + REFRESH), only(1, false));
}

/// Crisp on both pixel densities, at every strength the breath shows: the
/// figure is the same turned by a quarter and mirrored, and a slanted spoke
/// is as heavy as a level one.
#[test]
fn its_spokes_are_even_at_1x_and_2x() {
    for scale in [1.0, 2.0] {
        for size in [12.0, 16.0, 17.0, 24.0, 32.0] {
            // The clock starts on the cycles' epoch, so each frame here is
            // at the same step of the breath in every run, whatever ran
            // before it in the process.
            let mut window = Window::new(Show::Sized(size), cycle_epoch(), scale);
            // Every spoke at one strength.
            window.set_motion(MotionMode::Off);
            let _ = window.frame(3 * S);
            // One whole breath, step by step.
            let start = window.wake().expect("its next step");
            let (mut wake, mut strengths) = (start, BTreeSet::new());
            while wake < start + BREATH {
                let _ = window.frame(wake);
                strengths.insert(window.strengths(0)[0]);
                spokes_are_even(&window, size, scale);
                wake = window.wake().expect("its next step");
            }
            assert_eq!(
                strengths.len(),
                BREATH_STEPS,
                "{size} pt at {scale}x: every step of the breath, {strengths:?}"
            );
        }
    }
}

/// The figure's records and pixels at the one strength its spokes show.
fn spokes_are_even(window: &Window, points: f32, scale: f32) {
    let alpha = window.strengths(0)[0];
    let lines = window.lines(0);
    assert!(lines.iter().all(|line| line.cap() == Some(LineCap::Round)));
    let (side, red) = window.coverage();
    assert_eq!(side % 2, 0, "an even side");
    assert_eq!(side, ((points * scale * 0.5).round() * 2.0) as usize);
    // The figure is exact: about its centre, spoke `i` turned a
    // quarter is spoke `i + 2`, and mirrored left to right spoke
    // `8 - i`, to the last bit a device pixel holds here.
    let centre = side as f32 / 2.0;
    let ends = |i: usize| {
        let [ax, ay, bx, by] = lines[i % 8].ab.map(|v| v * scale - centre);
        [[ax, ay], [bx, by]]
    };
    let near = |p: [[f32; 2]; 2], q: [[f32; 2]; 2]| {
        (p.as_flattened().iter().zip(q.as_flattened())).all(|(p, q)| (p - q).abs() < 1e-4)
    };
    for i in 0..8 {
        let turned = ends(i).map(|[x, y]| [-y, x]);
        let mirrored = ends(i).map(|[x, y]| [-x, y]);
        assert!(
            near(turned, ends(i + 2)),
            "{points} pt at {scale}x: {i} turned"
        );
        assert!(
            near(mirrored, ends(8 - i)),
            "{points} pt at {scale}x: {i} mirrored"
        );
        assert_eq!(lines[i].width, lines[0].width);
    }
    // Its pixels: each pixel's ink goes to the spoke whose direction
    // is nearest. The level spokes are a quarter turn of each other,
    // and so are the slanted ones; the level spokes' ink is the same
    // to the bit. Not so the slanted ones': the reference rasterizer
    // does not sample a pixel the same way turned a quarter, so a
    // slanted cap and its turned image cover their edge pixels a little
    // differently (pixel by pixel the figure is not even, though its
    // records are). Summed over a spoke, that comes to at most about
    // 0.2 of one pixel's coverage, at 24 points on 2x and at every step
    // of the breath: about 0.26 % of a spoke's ink, too little to see.
    // The ink is the coverage times the spokes' alpha in linear light,
    // so the slack is a quarter of a pixel's coverage times that alpha.
    let at = |x: usize, y: usize| red[y * side + x];
    let mut spokes = [0.0_f32; 8];
    for y in 0..side {
        for x in 0..side {
            let (dx, dy) = (x as f32 + 0.5 - centre, y as f32 + 0.5 - centre);
            let turn = dy.atan2(dx) / std::f32::consts::FRAC_PI_4;
            let ink = kui_types::srgb_to_linear(f32::from(at(x, y)) / 255.0);
            spokes[(turn.round() as i32).rem_euclid(8) as usize] += ink;
        }
    }
    let edges = 0.25 * f32::from(alpha) / 255.0;
    for (which, first, slack) in [("level", 0, 1e-3), ("slanted", 1, edges)] {
        let (low, high) = (spokes.iter().skip(first).step_by(2))
            .fold((f32::MAX, 0.0_f32), |(low, high), &ink| {
                (low.min(ink), high.max(ink))
            });
        assert!(
            high - low <= slack,
            "{points} pt at {scale}x, alpha {alpha}: the {which} spokes' ink differs by {}: {spokes:?}",
            high - low
        );
    }
    // From 24 points on 2x up the slack stays under the least step a
    // spoke's ink has, one alpha level (a level spoke's ink over its
    // alpha), so on an even figure a spoke one level fainter fails.
    if points * scale >= 48.0 {
        let step = spokes[0] / f32::from(alpha);
        assert!(
            edges < step,
            "{points} pt at {scale}x, alpha {alpha}: a slack of {edges} misses a spoke {step} fainter"
        );
    }
    let level = spokes.iter().step_by(2).sum::<f32>();
    let slanted = spokes.iter().skip(1).step_by(2).sum::<f32>();
    let ratio = slanted / level;
    assert!(
        (0.93..1.07).contains(&ratio),
        "{points} pt at {scale}x, alpha {alpha}: slanted {slanted} against level {level}"
    );
}

/// Under 8 device pixels across, it draws nothing and asks for nothing.
#[test]
fn a_size_with_no_room_for_the_figure_draws_nothing_and_asks_nothing() {
    for size in [0.0, 1.0, 3.0, -4.0, f32::NAN] {
        let mut window = Window::new(Show::Sized(size), cycle_epoch(), 2.0);
        assert_eq!((window.lines(0), window.wake()), (vec![], None), "{size}");
        assert_eq!(refreshes(&mut window, 10 * MS, S), [0; 5], "{size}");
    }
    // The control: 4 points is 8 device pixels.
    let window = Window::new(Show::Sized(4.0), cycle_epoch(), 2.0);
    assert_eq!(window.lines(0).len(), 8);
    assert!(window.wake().is_some());
}

/// Its moving part goes there and back in whole device pixels, by its rows
/// alone, and it asks for a frame only when that part reaches another
/// pixel: at every refresh it is where a bar shown afresh at that sample
/// is.
#[test]
fn the_bar_travels_there_and_back_on_its_rows_alone() {
    let mut window = Window::now(Show::Bar(Some(BAR)));
    assert_eq!((window.quads(), window.wake()), (vec![], None), "off");
    window.set_busy(true);
    assert_eq!(window.frame(10 * MS), only(1, true));
    let drawn = window.quads();
    let track = drawn[0];
    assert_eq!(track.0[2] - track.0[0], BAR, "the track: {track:?}");
    let records = window
        .phases
        .stored_segment(window.figures()[0])
        .expect("its segment")
        .records;
    let (mut shifts, mut paints, mut skipped) = (Vec::new(), 0, 0);
    let mut at = 10 * MS;
    while at < 3_210 * MS {
        at += REFRESH;
        let made = window.frame(at);
        if made == [0; 5] {
            skipped += 1;
        } else {
            assert_eq!(made, only(1, true), "at {at:?}");
            paints += 1;
        }
        let mut fresh = Window::new(Show::Bar(Some(BAR)), window.t0, 2.0);
        fresh.set_busy(true);
        let _ = fresh.frame(at);
        assert_eq!(window.quads(), fresh.quads(), "at {at:?}");
        assert_eq!(
            window
                .phases
                .stored_segment(window.figures()[0])
                .expect("its segment")
                .records,
            records,
            "the records changed at {at:?}"
        );
        let quads = window.quads();
        assert_eq!(quads[0].1, 0.0, "the track moved");
        let (rect, shift, strength) = quads[quads.len() - 1];
        assert!((strength - 1.0).abs() < 1e-6);
        assert_eq!((shift * 2.0).fract(), 0.0, "{shift} is between pixels");
        assert!(
            shift >= 0.0 && rect[2] + shift <= BAR + 1e-3,
            "out of the track: {rect:?} by {shift}"
        );
        shifts.push(shift);
    }
    // At 2x, 280 pixels there and back in 1.6 s: most refreshes, not all.
    assert!(
        paints > 300 && skipped > 0,
        "{paints} Paints, {skipped} skipped"
    );
    let far = BAR - BAR * 0.3;
    let max = shifts.iter().copied().fold(0.0, f32::max);
    let min = shifts.iter().copied().fold(BAR, f32::min);
    assert_eq!((min, max), (0.0, far), "from {min} to {max} of {far}");
    // Two sweeps: it turns round four times.
    shifts.dedup();
    let turns = shifts
        .windows(3)
        .filter(|three| (three[1] - three[0]) * (three[2] - three[1]) < 0.0)
        .count();
    assert!((3..=4).contains(&turns), "{turns} turns");
    window.set_busy(false);
    let _ = window.frame(at + REFRESH);
    assert_eq!((window.quads(), window.wake()), (vec![], None), "off");
}

/// While it fades in after its delay, every refresh is a Paint: each is
/// another strength. Then it goes by the pixel.
#[test]
fn the_bar_fades_in_at_every_refresh() {
    let mut window = Window::now(Show::BarAfterDelay);
    window.set_busy(true);
    assert_eq!(window.frame(10 * MS), only(1, false));
    assert_eq!(window.wake(), Some(310 * MS));
    let mut at = 310 * MS;
    let mut last = -1.0;
    while at < 505 * MS {
        assert_eq!(window.frame(at), only(1, true), "at {at:?}");
        let quads = window.quads();
        let strength = quads[quads.len() - 1].2;
        assert!(strength > last && strength < 1.0, "{strength} at {at:?}");
        last = strength;
        at += REFRESH;
    }
}

/// In a row it has no width: it draws nothing and asks for nothing. Too
/// short for its part to travel, it fades down and back as where motion
/// is reduced.
#[test]
fn a_bar_with_no_room_to_travel() {
    let mut window = Window::now(Show::Bar(None));
    window.set_busy(true);
    assert_eq!(window.frame(10 * MS), only(1, false));
    assert_eq!((window.quads(), window.wake()), (vec![], None), "no width");
    assert_eq!(refreshes(&mut window, 20 * MS, S), [0; 5], "no width");
    let mut window = Window::now(Show::Bar(Some(4.0)));
    window.set_busy(true);
    let mut paints = 0;
    let mut at = 10 * MS;
    while at < 2 * S {
        let made = window.frame(at);
        assert_eq!(made, only(made[PAINTS], true));
        paints += made[PAINTS];
        let quads = window.quads();
        let (rect, shift, _) = quads[quads.len() - 1];
        assert_eq!((rect[2] - rect[0], shift), (4.0, 0.0));
        at += REFRESH;
    }
    assert!((12..=30).contains(&paints), "{paints} Paints in 2 s");
}

#[test]
fn where_motion_is_reduced_the_bar_is_full_and_fades() {
    let mut window = Window::now(Show::Bar(Some(BAR)));
    window.set_motion(MotionMode::Off);
    window.set_busy(true);
    let mut paints = 0;
    let mut strengths = Vec::new();
    let mut at = 10 * MS;
    while at < 10 * S {
        let made = window.frame(at);
        assert_eq!(made, only(made[PAINTS], true));
        paints += made[PAINTS];
        let quads = window.quads();
        let (rect, shift, strength) = quads[quads.len() - 1];
        assert_eq!((rect[2] - rect[0], shift), (BAR, 0.0));
        strengths.push(strength);
        at += REFRESH;
    }
    assert!((60..=150).contains(&paints), "{paints} Paints in 10 s");
    let max = strengths.iter().copied().fold(0.0, f32::max);
    let min = strengths.iter().copied().fold(1.0, f32::min);
    assert!(
        (0.98..=1.0).contains(&max) && (0.44..0.5).contains(&min),
        "{min} to {max}"
    );
    // A recheck at another time changes nothing a FULL frame then writes.
    let wake = window.wake().expect("its next step");
    let last = window.quads();
    let sample = FrameInstant::from_input(window.t0 + wake + 900 * MS);
    let _ = window.phases.recheck_paint_at(sample);
    let _ = window.run(true, wake - MS);
    assert_eq!(window.quads(), last);
}
