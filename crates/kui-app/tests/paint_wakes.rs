//! Paint wakes in a window: a node's Paint asks to paint
//! again at a frame time, and the window builds the first frame sampling
//! at or after it, and none for it before; one asking every frame gets
//! every refresh on the paced displays with one Paint and no layout; no
//! frame comes for a wake while the window is covered, the device is lost
//! or the node is out of view, and none of the motion settings stops one.

use std::time::{Duration, Instant};

use kui_app::Viewport;
use kui_app::testing::{Env, Harness, Step};
use kui_core::anim::{Activity, Curve, MotionMode, Track};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PROPS, PaintCx, PlaceCx, PropsCx, Rd,
    lane,
};
use kui_core::slots::At;
use kui_core::time::FrameInstant;
use kui_frame::{ControlFlow, PaceDisplay, RefreshKind};
use kui_host::app::window_loop::UiCore;
use kui_host::event::WindowEvent;
use kui_records::{RowKind, RowLocal};
use kui_types::Size;

const MS: Duration = Duration::from_millis(1);
const US: Duration = Duration::from_micros(1);
const S: Duration = Duration::from_secs(1);
/// Each paced frame's GPU time.
const GPU: Duration = Duration::from_millis(1);
const HZ_120: Duration = Duration::from_nanos(8_333_333);
const HZ_165: Duration = Duration::from_nanos(6_057_669);
const HZ_75: Duration = Duration::from_nanos(13_333_333);
const HZ_60: Duration = Duration::from_nanos(16_666_667);

/// What a waker asks in each Paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Nothing,
    NextFrame,
    /// `at`, past or not.
    At(FrameInstant),
    /// `at`, until a frame samples it; then nothing.
    Once(FrameInstant),
    /// `by` after the sample of the next Paint, then as [`Ask::Once`].
    After(Duration),
    /// `by` after each Paint's sample, every Paint.
    Every(Duration),
    /// `first` after the sample of the next Paint, then as [`Ask::Every`]
    /// with `every`: a wake, then one `every` after each fire.
    AfterThenEvery(Duration, Duration),
    /// `first` after the sample of the next Paint, then as [`Ask::Once`]
    /// at `second` after that sample: two wakes, each at its own time.
    AfterThenOnce(Duration, Duration),
}

/// A node that asks `ask` and draws its Paint count (each Paint's records
/// differ from the last: a sample a whole second after the last, as a
/// wake that fires on its own time samples, drew the same as it when the
/// drawing followed the sample time), keeping each Paint's sample.
struct Waker {
    ask: Ask,
    samples: Vec<FrameInstant>,
}

impl Waker {
    const fn new(ask: Ask) -> Self {
        Self {
            ask,
            samples: Vec::new(),
        }
    }
}

impl Body for Waker {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let sample = cx.sample_time();
        self.samples.push(sample);
        match self.ask {
            Ask::Nothing => {}
            Ask::NextFrame => cx.repaint_next_frame(),
            Ask::At(at) => cx.repaint_at(at),
            Ask::After(by) => {
                self.ask = Ask::Once(sample + by);
                cx.repaint_at(sample + by);
            }
            Ask::Once(at) if at > sample => cx.repaint_at(at),
            Ask::Once(_) => self.ask = Ask::Nothing,
            Ask::Every(by) => cx.repaint_at(sample + by),
            Ask::AfterThenEvery(first, every) => {
                self.ask = Ask::Every(every);
                cx.repaint_at(sample + first);
            }
            Ask::AfterThenOnce(first, second) => {
                self.ask = Ask::Once(sample + second);
                cx.repaint_at(sample + first);
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let width = 1.0 + (self.samples.len() % 100) as f32;
        cx.fill_rect([0.0, 0.0, width, 4.0], kui_records::Paint::slot(1));
    }
}

/// A 200 × 100 port at the top left that scrolls its child by `y`; the
/// child sits 20 points down.
struct Port {
    y: f32,
}

impl Body for Port {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 10.0, 20.0);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_child_offset(0.0, -self.y);
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -self.y);
            row.params = [0.0, 0.0, 200.0, 100.0];
            cx.delta().write_row(row0, row);
        }
    }
}

struct Root;

impl Body for Root {}

/// A parent that measures its first child only while `show` is set: how
/// KUI hides a child (unmeasured, size 0, its offset kept).
struct Gate {
    show: bool,
}

impl Body for Gate {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show
            && let Some(child) = cx.first_child()
        {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }
}

/// The control for a covered window: a node whose ease on channel 0 moves
/// its row every frame, the frame path wakes did not change.
struct Eased;

impl Body for Eased {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if let (Some(value), Some(row)) = (cx.anim_value(0), cx.row(0)) {
            let local = RowLocal::new(None, RowKind::Affine).with_translation(value * 100.0, 0.0);
            cx.delta().write_row(row, local);
        }
    }
}

fn waking() -> MountSpec {
    MountSpec {
        flags: NodeFlags::WAKES,
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

/// A window of `env` holding a waker for each of `asks` under its root.
fn wakers(env: Env, asks: &[Ask]) -> (Harness, Vec<NodeId>) {
    let mut nodes = Vec::new();
    let harness = Harness::with_root(env, Config::default(), |cx| {
        let root = cx.root();
        for &ask in asks {
            let node = cx
                .mount(Some(root), At::End, waking(), Waker::new(ask))
                .expect("the waker mounts");
            nodes.push(node);
        }
        Root
    });
    (harness, nodes)
}

fn samples(harness: &Harness, node: NodeId) -> &[FrameInstant] {
    &harness.body::<Waker>(node).expect("a waker").samples
}

fn paints(harness: &Harness, node: NodeId) -> usize {
    samples(harness, node).len()
}

/// Set `node`'s ask; with `repaint`, mark its Paint (a write it reads).
fn set_ask(harness: &mut Harness, node: NodeId, ask: Ask, repaint: bool) {
    if repaint {
        harness.edit_body::<Waker, _>(node, LaneBits::from_bits(1 << PAINT), |waker| {
            waker.ask = ask;
        });
    } else {
        harness.edit(|lease| lease.body_mut::<Waker>(node).expect("a waker").ask = ask);
    }
}

/// The frame sampled last.
fn sampled(harness: &Harness) -> FrameInstant {
    FrameInstant::from_input(harness.core().planned_target())
}

/// A wake 0.1 ms before one frame's sample and one 0.1 ms after
/// another's: one build each, the first frame sampling at or after it.
#[test]
fn a_wake_builds_the_first_frame_sampling_at_or_after_it() {
    for (name, offset, frames) in [("before", -1, 10), ("after", 1, 11)] {
        let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing]);
        let node = nodes[0];
        // The Paint that asks samples on the window's grid: the wake is
        // 0.1 ms off its tenth refresh.
        let tenth = 10 * HZ_120;
        let by = if offset < 0 {
            tenth - MS / 10
        } else {
            tenth + MS / 10
        };
        set_ask(&mut harness, node, Ask::After(by), true);
        let asked = harness.step();
        assert_eq!(asked.builds, 1, "{name}: the asking frame");
        let from = sampled(&harness);
        let run = harness.steps(20);
        assert_eq!(run.builds, 1, "{name}: one build for the wake: {run:?}");
        let fired = *samples(&harness, node).last().expect("a Paint");
        assert_eq!(fired - from, frames * HZ_120, "{name}: on the grid");
        assert!(fired >= from + by, "{name}: at or after its wake");
        assert!(fired - (from + by) < HZ_120, "{name}: the first such frame");
    }
}

/// Beside a node that paints every frame (every refresh built), a wake
/// still paints first in the frame sampling at or after it, never in the
/// one before.
#[test]
fn a_wake_beside_every_frame_paints_first_at_or_after_it() {
    for (name, offset, frames) in [("before", -1, 10), ("after", 1, 11)] {
        let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing, Ask::Nothing]);
        let (node, every) = (nodes[0], nodes[1]);
        set_ask(&mut harness, every, Ask::NextFrame, true);
        harness.step();
        let tenth = 10 * HZ_120;
        let by = if offset < 0 {
            tenth - MS / 10
        } else {
            tenth + MS / 10
        };
        set_ask(&mut harness, node, Ask::After(by), true);
        harness.step();
        let from = sampled(&harness);
        let run = harness.steps(20);
        assert_eq!(run.builds, 20, "{name}: every refresh built: {run:?}");
        assert_eq!(paints(&harness, node), 3, "{name}: mount, ask, wake");
        let fired = *samples(&harness, node).last().expect("a Paint");
        assert_eq!(
            fired - from,
            frames * HZ_120,
            "{name}: its frame, none before"
        );
    }
}

/// The display drops from 120 to 75 Hz while an unpaced window (the
/// scheduler's slots: no pacer runs here) is parked on a wake a second out
/// (the headless display's ticks, vsyncs and readings move to the 75 Hz
/// grid from the vsync of the change): the wake fires once, in one build,
/// on the first frame sampling at or after it, under one 75 Hz refresh
/// late, and an every-frame waker then samples every 75 Hz refresh, on
/// the grid of the change. The paced displays' case is
/// `a_paced_wake_across_a_refresh_change_fires_once_at_or_after_it`.
#[test]
fn a_wake_across_a_refresh_change_fires_once_at_or_after_it() {
    let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing]);
    let node = nodes[0];
    set_ask(&mut harness, node, Ask::After(S), true);
    harness.step();
    let at = sampled(&harness) + S;
    harness.steps(12);
    let grid = FrameInstant::from_input(harness.change_period(HZ_75));
    assert_eq!(harness.period(), HZ_75);
    let before = paints(&harness, node);
    let run = harness.steps(90);
    assert_eq!(paints(&harness, node), before + 1, "fired once: {run:?}");
    assert_eq!(run.builds, 1, "the wake's frame alone: {run:?}");
    let fired = *samples(&harness, node).last().expect("a Paint");
    assert!(fired >= at, "at or after its wake");
    assert!(
        fired - at < HZ_75,
        "the first frame at or after it: {:?} late",
        fired - at
    );
    // The display runs at 75 Hz: an every-frame waker samples every 75 Hz
    // slot, on the grid of the change.
    set_ask(&mut harness, node, Ask::NextFrame, true);
    let from = paints(&harness, node);
    let run = harness.steps(8);
    let after = &samples(&harness, node)[from..];
    assert_eq!((run.builds, after.len()), (8, 8), "every refresh: {run:?}");
    for pair in after.windows(2) {
        assert_eq!(pair[1] - pair[0], HZ_75, "75 Hz apart: {after:?}");
    }
    assert_eq!(
        (after[0] - grid).as_nanos() % HZ_75.as_nanos(),
        0,
        "on the 75 Hz grid of the change"
    );
}

/// The DELL: 165 Hz, fixed rate, another display than the panel's.
const DELL: PaceDisplay = PaceDisplay {
    id: 2,
    period_ns: 6_057_669,
    kind: RefreshKind::Fixed,
};

/// How a test's display changes: its rate (`FrameIntervalChanged`), or
/// the window moves to another display (`DisplayChanged`, as the runner
/// reports every move between screens).
#[derive(Clone, Copy, Debug)]
enum DisplayChange {
    Rate(Duration),
    Display(PaceDisplay),
}

impl DisplayChange {
    /// The new period.
    fn period(self) -> Duration {
        match self {
            Self::Rate(period) => period,
            Self::Display(display) => Duration::from_nanos(display.period_ns),
        }
    }

    /// Make the change. Returns the new grid's origin.
    fn apply(self, harness: &mut Harness) -> Instant {
        match self {
            Self::Rate(period) => harness.change_period(period),
            Self::Display(display) => {
                let max = harness.env().max_drawable_px;
                harness.change_display(display, max)
            }
        }
    }
}

/// What one paced wake across a rate change measured.
#[derive(Debug)]
struct RateChange {
    /// Deadlines the change's own iteration armed: the re-arm.
    rearms: u64,
    /// Builds from the change to the wake's Paint and after it.
    builds: u64,
    /// Of them, builds that presented nothing.
    clean: u64,
    /// The fire frame's sample after the wake.
    late: Duration,
    /// The fire frame's sample after the new grid's last vsync.
    phase: Duration,
}

/// A paced window on `env` parked on a wake `by` after a Paint's sample,
/// its display changing by `change` 12 refreshes later. Its link is stopped,
/// so its thread sleeps to the armed deadline, and nothing else wakes it:
/// it is woken as hardware wakes it ([`Harness::wake_once`]; a refresh
/// step would iterate on a tick a stopped link never sends, and a wake
/// already due would build early there), first by the change's event,
/// then by its deadline, then stepped a refresh at a time. Returns the
/// measurement, the harness, the waker and the new grid's origin.
fn rate_change(
    name: &str,
    env: Env,
    by: Duration,
    change: DisplayChange,
) -> (RateChange, Harness, NodeId, FrameInstant) {
    let to = change.period();
    let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
    let node = nodes[0];
    set_ask(&mut harness, node, Ask::After(by), true);
    harness.step();
    let Some(&Waker {
        ask: Ask::Once(at), ..
    }) = harness.body::<Waker>(node)
    else {
        panic!("{name}: the waker asked");
    };
    harness.steps(12);
    assert!(
        !harness.link_running() && harness.armed().is_some(),
        "{name}: parked on its wake"
    );
    let grid = FrameInstant::from_input(change.apply(&mut harness));
    assert_eq!(harness.period(), to);
    let before = paints(&harness, node);
    let (builds, clean) = (harness.core().builds(), harness.core().clean());
    let far = harness.now() + 2 * S;
    let arms = harness.arms();
    assert!(
        harness.wake_once(far).is_some(),
        "{name}: the change wakes it"
    );
    let rearms = harness.arms() - arms;
    while paints(&harness, node) == before && !harness.link_running() {
        assert!(
            harness.wake_once(far).is_some(),
            "{name}: woken by its deadline"
        );
    }
    // To 1.5 s past the change: the wake is under 1.1 s out.
    let refreshes = u32::try_from((3 * S / 2).as_nanos() / to.as_nanos()).expect("a count");
    harness.steps(refreshes);
    assert_eq!(paints(&harness, node), before + 1, "{name}: fired once");
    let fired = *samples(&harness, node).last().expect("a Paint");
    assert!(fired >= at, "{name}: at or after its wake");
    let phase = Duration::from_nanos(
        u64::try_from((fired - grid).as_nanos() % to.as_nanos()).expect("under a period"),
    );
    let measured = RateChange {
        rearms,
        builds: harness.core().builds() - builds,
        clean: harness.core().clean() - clean,
        late: fired - at,
        phase,
    };
    (measured, harness, node, grid)
}

/// F-620 (a), F-629: a rate change on the paced displays while the window
/// is parked on a wake about a second out, at 14 wake phases 1 ms apart:
/// the panel (adaptive, depth 2) dropping from 120 to 75 Hz and rising
/// from 120 to 165 Hz, the window moving from the panel to the DELL (165
/// Hz, fixed: `DisplayChanged`, as the runner reports a move), and a fixed
/// display (depth 1) rising from 75 to 165 Hz. The window loop's `follow`
/// clears the pacer's grid at the change, and the loop solves the parked
/// present deadline again on the pacer's first plan there (F-446; F-629
/// told the core that plan's lead instead).
///
/// The change's own iteration re-arms the deadline once, at that plan's
/// start, with no grid (none is known on the new display until a frame
/// there). The pacer, its grid cleared, plans that frame to sample the
/// wake, so it fires in one build, in the frame sampling the wake itself:
/// 0 ns late at every phase, on a drop and on a rise, with no clean build
/// first. That frame anchors the pacer's grid
/// at its target, off the display's vsyncs (the fire samples anywhere in
/// the new period); once a reading teaches the pacer the display's grid,
/// an every-frame waker samples on it.
///
/// Before F-629 the parked window kept the deadline it armed on the old
/// grid with the old lead (`present_at_or_after(at) - lead`), so the fire
/// sampled at the first old-grid present at or after the wake, less the
/// old lead, plus the new one: 120 -> 75 Hz 4.08 to 12.08 ms late; 75 ->
/// 165 Hz 0.88 to 7.88 ms late, with a clean build first at 6 of the 14
/// phases (where the old grid's round-up was under the lead's fall).
#[test]
fn a_paced_wake_across_a_refresh_change_fires_once_at_or_after_it() {
    let adaptive = RefreshKind::Adaptive;
    for (name, from, change, kind, depth) in [
        (
            "120 -> 75 Hz",
            HZ_120,
            DisplayChange::Rate(HZ_75),
            adaptive,
            2,
        ),
        (
            "120 -> 165 Hz",
            HZ_120,
            DisplayChange::Rate(HZ_165),
            adaptive,
            2,
        ),
        (
            "panel -> DELL",
            HZ_120,
            DisplayChange::Display(DELL),
            adaptive,
            2,
        ),
        (
            "75 -> 165 Hz fixed",
            HZ_75,
            DisplayChange::Rate(HZ_165),
            RefreshKind::Fixed,
            1,
        ),
    ] {
        let env = Env::PANEL.with_period(from).paced(kind, GPU, depth);
        let to = change.period();
        let mut runs = Vec::new();
        for k in 0..14_u32 {
            let (run, ..) = rate_change(name, env, S + k * MS, change);
            println!("{name}, wake +{k} ms: {run:?}");
            assert_eq!(run.rearms, 1, "{name}, +{k} ms: one re-arm: {run:?}");
            assert_eq!(
                (run.builds, run.clean),
                (1, 0),
                "{name}, +{k} ms: the wake's frame alone: {run:?}"
            );
            assert!(run.late < to, "{name}, +{k} ms: under a new period late");
            runs.push(run);
        }
        let range = |pick: fn(&RateChange) -> Duration| {
            let all = || runs.iter().map(pick);
            (
                all().min().unwrap_or_default(),
                all().max().unwrap_or_default(),
            )
        };
        let (late, phase) = (range(|run| run.late), range(|run| run.phase));
        println!(
            "{name}: late {:?} to {:?}; the fire past a new-grid vsync {:?} to {:?}",
            late.0, late.1, phase.0, phase.1
        );
        assert_eq!(late.1, Duration::ZERO, "{name}: the fire samples the wake");
        // A reading teaches the pacer the new grid: once it settles, an
        // every-frame waker samples every new refresh, on the new grid.
        let (_, mut harness, node, grid) = rate_change(name, env, S, change);
        set_ask(&mut harness, node, Ask::NextFrame, true);
        harness.steps(PACER_SETTLES);
        let from = paints(&harness, node);
        let run = harness.steps(8);
        let after = &samples(&harness, node)[from..];
        assert_eq!(
            (run.builds, after.len()),
            (8, 8),
            "{name}: every refresh: {run:?}"
        );
        for pair in after.windows(2) {
            assert_eq!(pair[1] - pair[0], to, "{name}: a refresh apart: {after:?}");
        }
        assert_eq!(
            (after[0] - grid).as_nanos() % to.as_nanos(),
            0,
            "{name}: on the new grid"
        );
    }
}

/// F-629, on the glass clock (F-449) and the present deadline (F-446): a
/// change landing `ahead` before the start the window parked on (the frame
/// that shows the wake starts its glass offset and its lead before it) is
/// solved again at once: the change's own wake builds the wake's frame
/// where the new display's first plan starts it by then, else re-arms ahead
/// of now. Either way one build, sampling at or after the wake. The frame's
/// own glass reading: under two new periods after the wake, and within a
/// new period of its sample (the first frame on the new grid has no phase
/// yet, so it can land before its sample, and before its wake by up to its
/// call lead, at most 3/4 of the new refresh: on the rise at 5 ms, 0.8 ms;
/// F-667's named residual). Its glass offset is the one
/// [`kui_frame::Pacer::follow`] seeded (F-667: two of the new refreshes).
/// Before F-667 the offset held across the change was the panel's two
/// refreshes (16.7 ms): the frame sampled 0 to 7.7 ms after its wake while
/// it reached the glass 28.3 to 36.7 ms after it on the drop (the display
/// two 75 Hz refreshes deep), and sampled at its wake while it reached the
/// glass 11.3 to 13.6 ms after it on the rise. Before F-629
/// the window stayed parked to its old deadline and fired a new lead past
/// it; before the present deadline took the first target the work can make
/// (F-446), a wake the new lead could not reach waited a whole new period,
/// for the lattice through its own glass (its frame landed a period late).
#[test]
fn a_paced_wake_inside_the_new_lead_is_solved_again_at_the_change() {
    let env = Env::PANEL.paced(RefreshKind::Adaptive, GPU, 2);
    for (name, to) in [("120 -> 75 Hz", HZ_75), ("120 -> 165 Hz", HZ_165)] {
        for ahead in [MS, 3 * MS, 5 * MS] {
            let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
            let node = nodes[0];
            set_ask(&mut harness, node, Ask::After(S), true);
            harness.step();
            let Some(&Waker {
                ask: Ask::Once(at), ..
            }) = harness.body::<Waker>(node)
            else {
                panic!("{name}: the waker asked");
            };
            harness.steps(12);
            let start = harness.armed().expect("parked on its wake");
            assert_eq!(
                harness.wake_once(start - ahead),
                None,
                "{name}, {ahead:?}: parked to {ahead:?} before its start"
            );
            let (paints_before, builds) = (paints(&harness, node), harness.core().builds());
            harness.change_period(to);
            assert!(
                harness.wake_once(harness.now()).is_some(),
                "{name}: the change"
            );
            if paints(&harness, node) == paints_before {
                assert!(
                    harness.armed().is_some_and(|armed| armed > harness.now()),
                    "{name}, {ahead:?}: re-armed ahead of now"
                );
            }
            harness.steps(60);
            assert_eq!(paints(&harness, node), paints_before + 1, "{name}: once");
            assert_eq!(harness.core().builds(), builds + 1, "{name}: one build");
            let fired = *samples(&harness, node).last().expect("a Paint");
            assert!(fired >= at, "{name}, {ahead:?}: at or after its wake");
            let glass = harness
                .last_glass()
                .map(FrameInstant::from_input)
                .expect("its glass");
            let (after_wake, after_sample) = (signed(glass, at), signed(glass, fired));
            println!("{name}, {ahead:?}: glass - wake {after_wake}, glass - sample {after_sample}");
            let t = i128::try_from(to.as_nanos()).expect("in range");
            let lead = 3 * t / 4;
            assert!(
                fired - at < 2 * to,
                "{name}, {ahead:?}: under two new periods late"
            );
            assert!(
                after_wake > -lead && after_wake < 2 * t && after_sample.abs() < t,
                "{name}, {ahead:?}: glass - wake {after_wake}, glass - sample {after_sample}"
            );
        }
    }
}

/// F-629: a rate change while the window is parked on nothing (no wake,
/// no animation: its link stopped, no deadline armed) arms nothing and
/// builds nothing, on a drop and on a rise; a duplicate of the change (the
/// same rate again) neither. A wake a later frame asks is solved on the
/// new rate then (F-446: the core keeps no copy of it).
#[test]
fn a_paced_rate_change_with_nothing_parked_arms_and_builds_nothing() {
    for (name, to) in [("120 -> 75 Hz", HZ_75), ("120 -> 165 Hz", HZ_165)] {
        let env = Env::PANEL.paced(RefreshKind::Adaptive, GPU, 2);
        let (mut harness, _) = wakers(env, &[Ask::Nothing]);
        harness.steps(12);
        assert!(
            !harness.link_running() && harness.armed().is_none(),
            "{name}: idle"
        );
        let (arms, builds) = (harness.arms(), harness.core().builds());
        harness.change_period(to);
        assert!(
            harness.wake_once(harness.now()).is_some(),
            "{name}: the change"
        );
        harness.send(WindowEvent::FrameIntervalChanged { interval: to });
        let far = harness.now() + 2 * S;
        assert_eq!(harness.run_until(far), 1, "{name}: the duplicate alone");
        assert_eq!(harness.arms(), arms, "{name}: no deadline armed");
        assert_eq!(harness.armed(), None, "{name}: none armed");
        assert_eq!(harness.core().builds(), builds, "{name}: no build");
    }
}

/// A display that reports no refresh period (`period_ns == 0`), moving the
/// window loop onto the scheduler's slots path (F-635).
const PERIODLESS: PaceDisplay = PaceDisplay {
    id: 3,
    period_ns: 0,
    kind: RefreshKind::Fixed,
};

/// F-635: drive a parked wake across a display/rate switch onto the
/// scheduler's slots path (or back to a paced display), measuring re-arms,
/// builds, clean builds and lateness. When `settle_first` is `true`, an
/// every-frame waker first settles the pacer (learning e.g. depth-2's ~20 ms
/// lead) before parking the timed wake. When `with_ticks` is `false`, the
/// fire is driven purely by armed deadlines on extrapolated slots (no link
/// ticks after the switch).
#[allow(clippy::too_many_arguments)]
fn slots_switch(
    name: &str,
    env: Env,
    by: Duration,
    change: DisplayChange,
    settle_first: bool,
    with_ticks: bool,
) -> RateChange {
    let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
    let node = nodes[0];
    if settle_first {
        set_ask(&mut harness, node, Ask::NextFrame, true);
        harness.steps(PACER_SETTLES);
    }
    set_ask(&mut harness, node, Ask::After(by), true);
    harness.step();
    let Some(&Waker {
        ask: Ask::Once(at), ..
    }) = harness.body::<Waker>(node)
    else {
        panic!("{name}: the waker asked");
    };
    harness.steps(12);
    assert!(
        !harness.link_running() && harness.armed().is_some(),
        "{name}: parked on its wake"
    );
    let grid = FrameInstant::from_input(change.apply(&mut harness));
    let slot_period = harness.period();
    let before = paints(&harness, node);
    let (builds, clean) = (harness.core().builds(), harness.core().clean());
    let far = harness.now() + 2 * S;
    let arms = harness.arms();
    assert!(
        harness.wake_once(far).is_some(),
        "{name}: the change wakes it"
    );
    let rearms = harness.arms() - arms;
    if with_ticks {
        // Drive refreshes past the wake (1.5 s out): any ticks the restarted
        // link wants re-anchor the scheduler, then the armed deadline fires.
        let refreshes =
            u32::try_from((3 * S / 2).as_nanos() / slot_period.as_nanos()).expect("a count");
        harness.steps(refreshes);
    } else {
        // Pure deadline wakes (no ticks): proves extrapolated slots stay exact.
        while paints(&harness, node) == before {
            assert!(
                harness.wake_once(far).is_some(),
                "{name}: woken by its deadline"
            );
        }
        // Drain the firing frame's presented-reading timer (if any); no
        // second build may run and the loop must park with nothing armed.
        harness.run_until(far);
        assert_eq!(
            harness.armed(),
            None,
            "{name}: nothing armed after the fire"
        );
    }
    assert_eq!(paints(&harness, node), before + 1, "{name}: fired once");
    let fired = *samples(&harness, node).last().expect("a Paint");
    assert!(fired >= at, "{name}: at or after its wake");
    let phase = Duration::from_nanos(
        u64::try_from((fired - grid).as_nanos() % slot_period.as_nanos()).expect("under a period"),
    );
    RateChange {
        rearms,
        builds: harness.core().builds() - builds,
        clean: harness.core().clean() - clean,
        late: fired - at,
        phase,
    }
}

/// F-635: extending F-629's 14-wake-time sweep to switches onto the
/// scheduler's slots path — paced (120 Hz adaptive depth-2, both fresh and
/// settled at depth 2, plus 75 Hz fixed depth-1) switching to a display with
/// no refresh period via `DisplayChanged` or `FrameIntervalChanged(0)` —
/// both with link ticks and on pure extrapolated deadlines, plus unpaced
/// `FrameIntervalChanged` (75 -> 165 Hz rise and 120 -> 75 Hz drop). Every
/// phase re-arms once, fires in one build with zero clean builds, and lands
/// strictly under one slot late.
#[test]
fn a_paced_wake_switching_to_a_periodless_display_fires_once_under_one_slot() {
    let adaptive = RefreshKind::Adaptive;
    let fixed = RefreshKind::Fixed;
    for (name, env, change, settle_first, with_ticks) in [
        (
            "120 Hz settled depth-2 -> period-less (DisplayChanged, ticks)",
            Env::PANEL.with_period(HZ_120).paced(adaptive, GPU, 2),
            DisplayChange::Display(PERIODLESS),
            true,
            true,
        ),
        (
            "120 Hz paced -> period-less (DisplayChanged, ticks)",
            Env::PANEL.with_period(HZ_120).paced(adaptive, GPU, 2),
            DisplayChange::Display(PERIODLESS),
            false,
            true,
        ),
        (
            "120 Hz settled depth-2 -> period-less (DisplayChanged, no ticks)",
            Env::PANEL.with_period(HZ_120).paced(adaptive, GPU, 2),
            DisplayChange::Display(PERIODLESS),
            true,
            false,
        ),
        (
            "120 Hz settled depth-2 -> period-less (FrameIntervalChanged(0))",
            Env::PANEL.with_period(HZ_120).paced(adaptive, GPU, 2),
            DisplayChange::Rate(Duration::ZERO),
            true,
            true,
        ),
        (
            "165 Hz fixed depth-1 -> period-less (DisplayChanged)",
            Env::PANEL.with_period(HZ_165).paced(fixed, GPU, 1),
            DisplayChange::Display(PERIODLESS),
            true,
            true,
        ),
        (
            "75 Hz fixed depth-1 -> period-less (DisplayChanged)",
            Env::PANEL.with_period(HZ_75).paced(fixed, GPU, 1),
            DisplayChange::Display(PERIODLESS),
            true,
            true,
        ),
        (
            "75 -> 165 Hz unpaced (FrameIntervalChanged)",
            Env::PANEL.with_period(HZ_75),
            DisplayChange::Rate(HZ_165),
            false,
            true,
        ),
        (
            "120 -> 75 Hz unpaced (FrameIntervalChanged)",
            Env::PANEL.with_period(HZ_120),
            DisplayChange::Rate(HZ_75),
            false,
            true,
        ),
    ] {
        let expected_slot = if change.period().is_zero() {
            env.period
        } else {
            change.period()
        };
        let mut max_late = Duration::ZERO;
        for k in 0..14_u32 {
            let run = slots_switch(name, env, S + k * MS, change, settle_first, with_ticks);
            println!("{name}, wake +{k} ms: {run:?}");
            assert_eq!(
                (run.builds, run.clean),
                (1, 0),
                "{name}, +{k} ms: one build, zero clean: {run:?}"
            );
            assert!(
                run.late < expected_slot,
                "{name}, +{k} ms: {:?} late, not under slot {expected_slot:?}",
                run.late
            );
            assert_eq!(run.rearms, 1, "{name}, +{k} ms: one re-arm: {run:?}");
            max_late = max_late.max(run.late);
        }
        println!("{name}: max late {max_late:?} (< {expected_slot:?})");
    }

    // Exact slot boundary and inside the 250 us jitter band: even when `at`
    // lands right on a slot boundary or 100 us before it, the slots' solve
    // keeps lateness strictly under one slot with zero clean builds.
    let env = Env::PANEL.with_period(HZ_120).paced(adaptive, GPU, 2);
    for (label, by) in [
        ("exact 120 slots", HZ_120 * 120),
        (
            "100 us before slot boundary",
            HZ_120 * 120 - Duration::from_micros(100),
        ),
    ] {
        let run = slots_switch(
            label,
            env,
            by,
            DisplayChange::Display(PERIODLESS),
            true,
            false,
        );
        assert_eq!(run.rearms, 1, "{label}: one re-arm: {run:?}");
        assert_eq!((run.builds, run.clean), (1, 0), "{label}: {run:?}");
        assert!(
            run.late < HZ_120,
            "{label}: {:?} late, not under {HZ_120:?}",
            run.late
        );
    }
}

/// F-635 control: switching from a period-less display (slots path) back to a
/// paced display (`DELL`, 165 Hz fixed) across 14 wake times re-arms once,
/// fires in one build with zero clean builds, and samples `at` with 0 ns late.
#[test]
fn a_periodless_wake_switching_to_a_paced_display_fires_once_at_zero_lateness() {
    let env = Env::PANEL
        .with_period(HZ_120)
        .paced(RefreshKind::Adaptive, GPU, 2);
    let max = env.max_drawable_px;
    for k in 0..14_u32 {
        let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
        let node = nodes[0];
        // Move onto the period-less display and run a frame there so the core
        // holds the slots-path grid and lead before parking on the timed wake.
        harness.change_display(PERIODLESS, max);
        harness.step();
        set_ask(&mut harness, node, Ask::After(S + k * MS), true);
        harness.step();
        let Some(&Waker {
            ask: Ask::Once(at), ..
        }) = harness.body::<Waker>(node)
        else {
            panic!("+{k} ms: the waker asked");
        };
        harness.steps(12);
        assert!(
            !harness.link_running() && harness.armed().is_some(),
            "+{k} ms: parked on slots wake"
        );
        harness.change_display(DELL, max);
        assert_eq!(harness.period(), HZ_165);
        let before = paints(&harness, node);
        let (builds, clean) = (harness.core().builds(), harness.core().clean());
        let far = harness.now() + 2 * S;
        let arms = harness.arms();
        assert!(harness.wake_once(far).is_some(), "+{k} ms: the switch");
        assert_eq!(harness.arms() - arms, 1, "+{k} ms: one re-arm");
        while paints(&harness, node) == before && !harness.link_running() {
            assert!(
                harness.wake_once(far).is_some(),
                "+{k} ms: woken by its deadline"
            );
        }
        let refreshes = u32::try_from((3 * S / 2).as_nanos() / HZ_165.as_nanos()).expect("a count");
        harness.steps(refreshes);
        assert_eq!(paints(&harness, node), before + 1, "+{k} ms: fired once");
        assert_eq!(
            (
                harness.core().builds() - builds,
                harness.core().clean() - clean
            ),
            (1, 0),
            "+{k} ms: one build, zero clean"
        );
        let fired = *samples(&harness, node).last().expect("a Paint");
        assert_eq!(fired, at, "+{k} ms: 0 ns late on paced return");
    }
}

/// F-635, on the glass clock (F-449) and the present deadline (F-446):
/// switching to a period-less display `ahead` before the start the window
/// parked on (on the panel, two refreshes and its lead before the wake)
/// solves the wake again on the scheduler's slots: their frame for it, the
/// first slot whose target is at or after the wake, starts later than the
/// paced one, so the loop re-arms ahead of now and fires there once, with
/// one build and no clean build, under one slot late.
#[test]
fn a_paced_wake_near_switch_to_periodless_fires_once_without_clean_build() {
    let env = Env::PANEL
        .with_period(HZ_120)
        .paced(RefreshKind::Adaptive, GPU, 2);
    let max = env.max_drawable_px;
    for ahead in [Duration::from_micros(100), MS, 3 * MS, 5 * MS] {
        let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
        let node = nodes[0];
        set_ask(&mut harness, node, Ask::After(S), true);
        harness.step();
        let Some(&Waker {
            ask: Ask::Once(at), ..
        }) = harness.body::<Waker>(node)
        else {
            panic!("{ahead:?}: the waker asked");
        };
        harness.steps(12);
        let start = harness.armed().expect("parked on its wake");
        assert_eq!(
            harness.wake_once(start - ahead),
            None,
            "{ahead:?}: parked to {ahead:?} before its start"
        );
        let (paints_before, builds, clean) = (
            paints(&harness, node),
            harness.core().builds(),
            harness.core().clean(),
        );
        harness.change_display(PERIODLESS, max);
        assert!(
            harness.wake_once(harness.now()).is_some(),
            "{ahead:?}: the switch"
        );
        assert_eq!(
            paints(&harness, node),
            paints_before,
            "{ahead:?}: waited for the re-armed deadline"
        );
        assert!(
            harness.armed().is_some_and(|armed| armed > harness.now()),
            "{ahead:?}: re-armed ahead of now"
        );
        harness.steps(60);
        assert_eq!(paints(&harness, node), paints_before + 1, "{ahead:?}: once");
        assert_eq!(
            (
                harness.core().builds() - builds,
                harness.core().clean() - clean
            ),
            (1, 0),
            "{ahead:?}: one build, zero clean"
        );
        let fired = *samples(&harness, node).last().expect("a Paint");
        assert!(fired >= at, "{ahead:?}: at or after its wake");
        assert!(
            fired - at < HZ_120,
            "{ahead:?}: {:?} late, not under {HZ_120:?}",
            fired - at
        );
    }
}

/// F-635: switching to a period-less display while idle (no wake, no
/// animation) arms nothing and builds nothing, via either `DisplayChanged`
/// or `FrameIntervalChanged(0)`, and a duplicate switch does nothing either.
#[test]
fn a_periodless_switch_with_nothing_parked_arms_and_builds_nothing() {
    let env = Env::PANEL
        .with_period(HZ_120)
        .paced(RefreshKind::Adaptive, GPU, 2);
    for (name, change) in [
        (
            "DisplayChanged(period_ns=0)",
            DisplayChange::Display(PERIODLESS),
        ),
        (
            "FrameIntervalChanged(0)",
            DisplayChange::Rate(Duration::ZERO),
        ),
    ] {
        let (mut harness, _) = wakers(env, &[Ask::Nothing]);
        harness.steps(12);
        assert!(
            !harness.link_running() && harness.armed().is_none(),
            "{name}: idle"
        );
        let (arms, builds) = (harness.arms(), harness.core().builds());
        change.apply(&mut harness);
        assert!(
            harness.wake_once(harness.now()).is_some(),
            "{name}: the switch"
        );
        change.apply(&mut harness);
        let far = harness.now() + 2 * S;
        assert_eq!(harness.run_until(far), 1, "{name}: the duplicate alone");
        assert_eq!(harness.arms(), arms, "{name}: no deadline armed");
        assert_eq!(harness.armed(), None, "{name}: none armed");
        assert_eq!(harness.core().builds(), builds, "{name}: no build");
    }
}

/// F-650: an unpaced window (the scheduler's slots) parked on a wake about
/// a second out sees its display's rate change one refresh after its last
/// frame, while its link still runs its idle slots. The scheduler ignores
/// the reading then (DLH-c) and takes the new grid from the next tick, on
/// which the loop solves the parked present deadline again (F-446; F-650
/// told the core to drop its copy of the grid). Dropping to 75 Hz and
/// rising to 165 Hz, at wake phases 1 ms apart over 67 ms (the 66.67 ms in
/// which the 120 Hz and the 75 Hz grids repeat together), the wake fires
/// once, in one build, with no clean build, under one new refresh late.
/// Each rate's failing phases are listed together.
///
/// Before F-650 (ada06de7d) the reset was keyed on the reading, which the
/// ticking scheduler ignored, so the core kept the 120 Hz grid and the
/// asking frame's lead, and the wake fired on the old grid: a clean build
/// first at some phases of each rate.
#[test]
fn a_slots_wake_across_a_rate_change_while_the_link_ticks_fires_once() {
    let mut failures = Vec::new();
    for (name, to) in [("120 -> 75 Hz", HZ_75), ("120 -> 165 Hz", HZ_165)] {
        let failed = failures.len();
        let mut max_late = Duration::ZERO;
        for k in 0..67_u32 {
            let label = format!("{name}, +{k} ms");
            let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing]);
            let node = nodes[0];
            set_ask(&mut harness, node, Ask::After(S + k * MS), true);
            harness.step();
            let Some(&Waker {
                ask: Ask::Once(at), ..
            }) = harness.body::<Waker>(node)
            else {
                panic!("{label}: the waker asked");
            };
            harness.step();
            assert!(
                harness.link_running() && harness.armed().is_some(),
                "{label}: the link still ticks, the wake armed"
            );
            harness.change_period(to);
            let before = paints(&harness, node);
            let (builds, clean) = (harness.core().builds(), harness.core().clean());
            let refreshes = u32::try_from((3 * S / 2).as_nanos() / to.as_nanos()).expect("a count");
            harness.steps(refreshes);
            let fire = (
                paints(&harness, node) - before,
                harness.core().builds() - builds,
                harness.core().clean() - clean,
            );
            let fired = *samples(&harness, node).last().expect("a Paint");
            let late = fired - at;
            if fire != (1, 1, 0) || fired < at || late >= to {
                failures.push(format!(
                    "{label}: (paints, builds, clean) {fire:?}, sampled {late:?} after its wake \
                     (at or after it: {}), not one paint in one build, under {to:?}",
                    fired >= at
                ));
            }
            max_late = max_late.max(late);
        }
        println!(
            "{name}: max late {max_late:?} (< {to:?}), {} failing phases",
            failures.len() - failed
        );
    }
    assert!(
        failures.is_empty(),
        "{} failing phases:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// What one wake's fire measured, from the step before it to its Paint.
#[derive(Debug)]
struct Fire {
    /// Builds, and of them builds that presented nothing.
    builds: u64,
    clean: u64,
    /// The fire's sample after its wake.
    late: Duration,
    /// Its sample.
    sampled: FrameInstant,
}

/// Step `harness` a refresh at a time (`wake_once` while its link is
/// stopped and `by_wakes`, else `step`) until `node` paints again, for at
/// most `within`. Returns what the fire of a wake at `at` measured.
fn fire(
    name: &str,
    harness: &mut Harness,
    node: NodeId,
    at: FrameInstant,
    within: Duration,
    by_wakes: bool,
) -> Fire {
    let before = paints(harness, node);
    let (builds, clean) = (harness.core().builds(), harness.core().clean());
    let far = harness.now() + within;
    while paints(harness, node) == before {
        assert!(harness.now() < far, "{name}: fired within {within:?}");
        if by_wakes && !harness.link_running() {
            assert!(
                harness.wake_once(far).is_some(),
                "{name}: woken by its deadline"
            );
        } else {
            harness.step();
        }
    }
    assert_eq!(paints(harness, node), before + 1, "{name}: fired once");
    let sampled = *samples(harness, node).last().expect("a Paint");
    assert!(sampled >= at, "{name}: at or after its wake");
    Fire {
        builds: harness.core().builds() - builds,
        clean: harness.core().clean() - clean,
        late: sampled - at,
        sampled,
    }
}

/// A window of `env` asking `ask` (a wake `first` after its next Paint,
/// then another), parked on the first with its link stopped: the harness,
/// the waker and the first wake.
fn parked_twice(
    name: &str,
    env: Env,
    ask: Ask,
    first: Duration,
) -> (Harness, NodeId, FrameInstant) {
    let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
    let node = nodes[0];
    set_ask(&mut harness, node, ask, true);
    harness.step();
    let at = *samples(&harness, node).last().expect("the asking Paint") + first;
    harness.steps(12);
    assert!(
        !harness.link_running() && harness.armed().is_some(),
        "{name}: parked on its wake"
    );
    (harness, node, at)
}

/// F-650: an unpaced window (the scheduler's slots, its link stopped)
/// parked on a wake about a second out moves to a display that reports no
/// period but refreshes on another grid than the old one (60 Hz, 165 Hz, or
/// 120 Hz at another phase), which the loop learns only from the ticks of
/// the link that the wake's own frame restarts. The waker asks a second
/// wake a second and half an old refresh after the first, off the first's
/// phase on the old grid (where a stale grid and the first fire's stale
/// lead would cancel), and the new grid is placed so that wake lies `k`/14
/// of a new refresh past a new vsync. At 14 such phases (the
/// first wakes 1 ms apart over more than an old refresh, the second wakes
/// across a whole new one) each fire is one build with no clean build: the
/// first under one old refresh late (on the old grid's slots, the only grid
/// the loop knows then), the second under one new refresh late and on the
/// new grid. Each grid's failing phases are listed together.
///
/// Before F-650 (ada06de7d) the core kept the first fire's grid, from the
/// old display's slots, for the second wake (rounded up to that grid, less
/// the first fire's lead): the second fire then built clean first, or came
/// more than a new refresh late, at some phases of each grid.
#[test]
fn a_periodless_display_hiding_a_new_grid_fires_the_next_wake_on_it() {
    let env = Env::PANEL.with_period(HZ_120);
    let then = S + HZ_120 / 2;
    let mut failures = Vec::new();
    for (name, to) in [
        ("-> 60 Hz, no period", HZ_60),
        ("-> 165 Hz, no period", HZ_165),
        ("-> 120 Hz at another phase, no period", HZ_120),
    ] {
        let failed = failures.len();
        let mut max_late = Duration::ZERO;
        for k in 0..14_u32 {
            // The first wakes lie 6 to 19 ms past an old vsync; with the
            // second wakes' phases on the new grid, a 120 Hz new grid then
            // lies 1.8 to 7.1 ms off the old one.
            let wake = S + (6 + k) * MS;
            let offset = k * to / 14;
            let label = format!(
                "{name}, first +{} ms, second {offset:?} past a vsync",
                6 + k
            );
            let (mut harness, node, at) =
                parked_twice(&label, env, Ask::AfterThenOnce(wake, wake + then), wake);
            let next = at + then;
            // The new grid's first vsync, within a new refresh of the
            // clock, `offset` short of a new vsync's distance to `next`.
            let ahead =
                (next - FrameInstant::from_input(harness.now())).as_nanos() - offset.as_nanos();
            let phase = match u64::try_from(ahead % to.as_nanos()).expect("under a refresh") {
                0 => to,
                ns => Duration::from_nanos(ns),
            };
            let max = harness.env().max_drawable_px;
            let grid = FrameInstant::from_input(
                harness.change_display_on_grid(PERIODLESS, max, to, phase),
            );
            assert_eq!(
                (next - grid).as_nanos() % to.as_nanos(),
                offset.as_nanos(),
                "{label}: the second wake's phase on the new grid"
            );
            let first = fire(&label, &mut harness, node, at, 2 * S, true);
            if (first.builds, first.clean) != (1, 0) || first.late >= HZ_120 {
                failures.push(format!(
                    "{label}: the first fire, not one build with zero clean under one old \
                     refresh late: {first:?}"
                ));
            }
            let second = fire(&label, &mut harness, node, next, 2 * S, true);
            let on_grid = (second.sampled - grid)
                .as_nanos()
                .is_multiple_of(to.as_nanos());
            if (second.builds, second.clean) != (1, 0) || second.late >= to || !on_grid {
                failures.push(format!(
                    "{label}: the second fire, not one build with zero clean under one new \
                     refresh late on the new grid (on it: {on_grid}): {second:?}"
                ));
            }
            max_late = max_late.max(second.late);
        }
        println!(
            "{name}: second fires' max late {max_late:?} (< {to:?}), {} failures",
            failures.len() - failed
        );
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// F-650, with the present deadline (F-446): each build takes 2 ms before
/// its present call (u + r). A paced window parked on a wake about a second
/// out moves to a display that reports no period (the same physical grid;
/// its drawables reach the glass at the first vsync after their present
/// call), and the waker asks again a second after each fire. The slots
/// solve each wake to the start of the first slot whose target is at or
/// after it, so every fire, the first after the switch too, starts its
/// slot's lead before its refresh and makes it: at 14 first-wake phases
/// 1 ms apart, each fire's glass reading is under one refresh after its
/// wake, in one build with no clean build.
///
/// Before F-446 the first fire after the switch started only
/// `FrameScheduler::first_lead` (250 us) before its wake, so where its
/// refresh came under 1.75 ms after the wake it reached the glass a refresh
/// late; F-650 then kept the slot's planned lead for the second. Before
/// F-650 (ada06de7d) the first fire's lead stuck for later timed wakes too.
/// The positive control: a build of over a refresh misses at every fire.
#[test]
fn a_slots_wake_after_a_switch_makes_its_refresh_from_the_first_fire() {
    let env = Env::PANEL
        .with_period(HZ_120)
        .paced(RefreshKind::Adaptive, GPU, 2);
    for (cost, phases, makes) in [(2 * MS, 14_u32, true), (HZ_120 + MS, 2, false)] {
        for k in 0..phases {
            let label = format!("{cost:?}, +{k} ms");
            let wake = S + k * MS;
            let (mut harness, node, at) =
                parked_twice(&label, env, Ask::AfterThenEvery(wake, S), wake);
            let max = harness.env().max_drawable_px;
            harness.change_display(PERIODLESS, max);
            harness.set_glass_depth(0);
            harness.charge_builds(cost);
            let mut next = at;
            for fire_no in ["first", "second"] {
                let fired = fire(&label, &mut harness, node, next, 2 * S, true);
                assert_eq!(
                    (fired.builds, fired.clean),
                    (1, 0),
                    "{label}: the {fire_no} fire, one build, zero clean: {fired:?}"
                );
                let glass = FrameInstant::from_input(harness.last_glass().expect("presented"));
                assert!(
                    glass >= next,
                    "{label}: the {fire_no} fire on the glass after its wake"
                );
                assert_eq!(
                    glass - next < HZ_120,
                    makes,
                    "{label}: the {fire_no} fire's glass {:?} after its wake",
                    glass - next
                );
                next = fired.sampled + S;
            }
        }
    }
}

/// Refreshes a paced window takes to settle: its pacer skips a refresh
/// or two as it learns the display, for any every-frame source (an ease's
/// too: `a_paced_window_settles_alike_for_a_wake_and_an_ease`).
const PACER_SETTLES: u32 = 64;

/// A window of `env` with one node eased on channel 0 over 20 s from now:
/// a frame every refresh, the frame path wakes did not change.
fn eased(env: Env) -> Harness {
    let mut node = None;
    let mut harness = Harness::with_root(env, Config::default(), |cx| {
        let root = cx.root();
        let spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        };
        node = Some(cx.mount(Some(root), At::End, spec, Eased).expect("mounts"));
        Root
    });
    let (node, t0) = (node.expect("the eased node"), harness.now());
    harness.edit(|lease| {
        let track = Track::new(0.0, 1.0, t0, 20 * S, Curve::Linear);
        assert!(lease.register_track(node, 0, Activity::Essential, track));
    });
    harness
}

/// The refreshes of `refreshes` without one build and one present, as
/// (refresh, builds, presents).
fn misses(harness: &mut Harness, refreshes: u32) -> Vec<(u32, u64, u64)> {
    (0..refreshes)
        .filter_map(|refresh| {
            let step = harness.step();
            (step.frames != 1 || step.builds != 1).then_some((refresh, step.builds, step.frames))
        })
        .collect()
}

/// The paced displays' pacer skips the same refreshes as it settles for a
/// node asking every frame as for an every-frame ease, all of them within
/// [`PACER_SETTLES`]: the warm-up hides nothing of the wakes'.
#[test]
fn a_paced_window_settles_alike_for_a_wake_and_an_ease() {
    for (name, period, kind, depth, refreshes) in [
        ("120 Hz adaptive", HZ_120, RefreshKind::Adaptive, 2, 240),
        ("165.08 Hz fixed", HZ_165, RefreshKind::Fixed, 1, 330),
        ("75 Hz fixed", HZ_75, RefreshKind::Fixed, 1, 150),
    ] {
        let env = Env::PANEL.with_period(period).paced(kind, GPU, depth);
        let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
        set_ask(&mut harness, nodes[0], Ask::NextFrame, true);
        let wake = misses(&mut harness, refreshes);
        let ease = misses(&mut eased(env), refreshes);
        println!("{name}: skipped settling {wake:?}");
        assert_eq!(wake, ease, "{name}: the ease's skips");
        assert!(
            wake.iter().all(|&(refresh, ..)| refresh < PACER_SETTLES),
            "{name}: a skip after the pacer settled: {wake:?}"
        );
    }
}

/// A change a motion test makes to a window.
type Change = fn(&mut Harness);

/// A node asking every frame on `env`'s paced display: the counts of
/// `refreshes` refreshes once the pacer settles, with `setup` run before
/// it asks and `mid` halfway through. Then its Paint asks nothing and the
/// window goes idle.
fn every_frame(env: Env, refreshes: u32, setup: Change, mid: Change) -> Step {
    let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
    let node = nodes[0];
    setup(&mut harness);
    set_ask(&mut harness, node, Ask::NextFrame, true);
    harness.steps(PACER_SETTLES);
    let climbs = harness.core().phases().wake_stats().climbs;
    let mut run = Step::default();
    let mut missed = Vec::new();
    for refresh in 0..refreshes {
        if refresh == refreshes / 2 {
            mid(&mut harness);
        }
        let step = harness.step();
        if step.frames != 1 || step.builds != 1 {
            missed.push((refresh, step.builds, step.frames));
        }
        run.add(step);
    }
    assert!(
        missed.is_empty(),
        "refreshes with other than one build and one present: {missed:?}"
    );
    assert_eq!(
        harness.core().phases().wake_stats().climbs,
        climbs,
        "no view test after the first: {run:?}"
    );
    assert_eq!(
        harness.core().phases().every_frame_wakers(harness.period()),
        [node]
    );
    // Its Paint asks nothing: the window goes idle.
    set_ask(&mut harness, node, Ask::Nothing, true);
    harness.assert_idle(16);
    run
}

/// The counts a run of `refreshes` every-frame refreshes must show: every
/// refresh presents, each build one Paint and no layout. Returns the
/// builds past the presents (k).
fn assert_every_refresh(name: &str, run: &Step, refreshes: u32) -> u64 {
    let n = u64::from(refreshes);
    assert_eq!(run.frames, n, "{name}: a present each refresh: {run:?}");
    assert!(run.builds >= n, "{name}: {run:?}");
    assert_eq!(
        run.visits.lane(PAINT),
        run.builds,
        "{name}: one Paint a build: {run:?}"
    );
    for (lane, which) in [(BUILD, "Build"), (MEASURE, "Measure"), (PLACE, "Place")] {
        assert_eq!(run.visits.lane(lane), 0, "{name}: no {which}: {run:?}");
    }
    run.builds - n
}

/// `repaint_next_frame` on the paced displays (the panel's 120 Hz
/// adaptive, the DELL's 165.08 Hz and the LG's 75 Hz fixed) over 2 s:
/// every refresh builds and presents, each with one Paint and no layout.
#[test]
fn every_frame_wakes_take_every_refresh_on_the_paced_displays() {
    for (name, period, kind, depth, refreshes) in [
        ("120 Hz adaptive", HZ_120, RefreshKind::Adaptive, 2, 240),
        ("165.08 Hz fixed", HZ_165, RefreshKind::Fixed, 1, 330),
        ("75 Hz fixed", HZ_75, RefreshKind::Fixed, 1, 150),
    ] {
        let env = Env::PANEL.with_period(period).paced(kind, GPU, depth);
        let run = every_frame(env, refreshes, |_| {}, |_| {});
        let k = assert_every_refresh(name, &run, refreshes);
        println!(
            "{name}: {refreshes} refreshes, builds {} (k = {k})",
            run.builds
        );
        assert_eq!(k, 0, "{name}: builds past the presents: {run:?}");
    }
}

/// No motion setting stops a Paint wake: Reduce Motion at open and
/// mid-run, `MotionMode::Off` and `Calm` mid-run, and an ambient idle
/// timeout long past leave the every-frame counts as they are.
#[test]
fn motion_settings_never_stop_a_wake() {
    let env = Env::PANEL.paced(RefreshKind::Adaptive, GPU, 2);
    let refreshes = 120;
    let none: Change = |_| {};
    let control = every_frame(env, refreshes, none, none);
    assert_every_refresh("control", &control, refreshes);
    let runs: [(&str, Env, Change, Change); 5] = [
        (
            "reduce motion at open",
            env.with_reduce_motion(true),
            none,
            none,
        ),
        ("reduce motion mid-run", env, none, |harness| {
            harness.system_preferences(true, false);
        }),
        ("motion off", env, none, |harness| {
            harness.edit(|lease| lease.set_motion_mode(MotionMode::Off));
        }),
        ("motion calm", env, none, |harness| {
            harness.edit(|lease| lease.set_motion_mode(MotionMode::Calm));
        }),
        (
            "ambient idle timeout",
            env,
            |harness| harness.edit(|lease| lease.set_ambient_idle_timeout(Some(MS))),
            none,
        ),
    ];
    for (name, env, setup, mid) in runs {
        let run = every_frame(env, refreshes, setup, mid);
        assert_every_refresh(name, &run, refreshes);
        assert_eq!(run, control, "{name}: the control's counts");
    }
}

/// Cover the window and run its clock 10 s: the wakes of its parked
/// thread and the frames built.
fn cover_for_10_s(harness: &mut Harness) -> (u32, u64) {
    let builds = harness.core().builds();
    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    harness.run_until(covered);
    let wakes = harness.run_until(covered + 10 * S);
    (wakes, harness.core().builds() - builds)
}

/// Covered, no frame comes for an every-frame wake or a 1 s one over
/// 10 s, and the thread wakes no more than for an every-frame ease;
/// exposure builds one frame, in which both fire once.
#[test]
fn a_covered_window_builds_nothing_for_wakes_and_fires_them_on_exposure() {
    let mut eased = eased(Env::PANEL);
    assert_eq!(eased.steps(4).frames, 4, "the control presents every frame");
    let control = cover_for_10_s(&mut eased);
    assert_eq!(control.1, 0, "the control builds nothing covered");
    let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing, Ask::Nothing]);
    let (every, second) = (nodes[0], nodes[1]);
    set_ask(&mut harness, every, Ask::NextFrame, true);
    set_ask(&mut harness, second, Ask::After(S), true);
    harness.steps(4);
    let before = (paints(&harness, every), paints(&harness, second));
    let (wakes, builds) = cover_for_10_s(&mut harness);
    assert_eq!(builds, 0, "built while covered");
    assert_eq!(wakes, control.0, "woke more than the every-frame ease");
    // The window itself asks for nothing while covered, a wake due or not
    // (the scheduler parks a covered window too).
    assert!(harness.core().phases().next_paint_wake().is_some(), "due");
    let now = harness.now();
    assert_eq!(
        UiCore::<()>::next_wake(harness.core_mut(), now),
        ControlFlow::Break,
        "a covered window's wake"
    );
    set_ask(&mut harness, every, Ask::Nothing, false);
    harness.send(WindowEvent::Occluded { occluded: false });
    let shown = harness.steps(16);
    assert_eq!(shown.builds, 1, "one frame on exposure: {shown:?}");
    assert_eq!(
        (paints(&harness, every), paints(&harness, second)),
        (before.0 + 1, before.1 + 1),
        "both fired once"
    );
}

/// With the device lost no frame comes for a wake; the next frame (a
/// write's) fires every overdue wake once.
#[test]
fn a_lost_device_builds_nothing_for_wakes() {
    let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing, Ask::Nothing]);
    let (every, second) = (nodes[0], nodes[1]);
    set_ask(&mut harness, every, Ask::NextFrame, true);
    set_ask(&mut harness, second, Ask::After(S), true);
    harness.steps(2);
    harness.core_mut().plant_device_lost();
    let before = (paints(&harness, every), paints(&harness, second));
    let lost = harness.steps(240);
    assert_eq!(
        (lost.builds, lost.frames),
        (0, 0),
        "a lost device: {lost:?}"
    );
    set_ask(&mut harness, every, Ask::Nothing, false);
    harness.edit(|_| {});
    let next = harness.steps(16);
    assert_eq!(next.builds, 1, "the write's frame alone: {next:?}");
    assert_eq!(
        (paints(&harness, every), paints(&harness, second)),
        (before.0 + 1, before.1 + 1),
        "each overdue wake once"
    );
}

/// A content loss answered by a FULL delta, with a wake pending: the wake
/// fires once at its time, and the window then rests.
#[test]
fn a_content_loss_keeps_a_pending_wake_to_one_fire() {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_pixels();
    let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
    let node = nodes[0];
    set_ask(&mut harness, node, Ask::After(100 * MS), true);
    harness.steps(2);
    let before = paints(&harness, node);
    harness.core_mut().lose_content();
    let presents = harness.presents();
    let run = harness.steps(36);
    assert_eq!(paints(&harness, node), before + 1, "fired once: {run:?}");
    assert!(harness.presents() > presents, "the FULL frame presents");
    harness.assert_idle(16);
}

/// Out of view, a pending wake builds nothing over 2 s; a write paints it
/// once, then nothing; scrolled back after its time, it paints in the
/// frame that scrolls it.
#[test]
fn a_wake_out_of_view_builds_nothing() {
    let mut nodes = Vec::new();
    let mut harness = Harness::with_root(Env::PANEL, Config::default(), |cx| {
        let root = cx.root();
        let spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(2))
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        };
        let port = cx
            .mount(Some(root), At::End, spec, Port { y: 0.0 })
            .expect("the port mounts");
        let node = cx
            .mount(Some(port), At::End, waking(), Waker::new(Ask::Nothing))
            .expect("the waker mounts");
        nodes.extend([port, node]);
        Root
    });
    let (port, node) = (nodes[0], nodes[1]);
    let scroll = |harness: &mut Harness, y: f32| {
        harness.edit_body::<Port, _>(port, LaneBits::from_bits(1 << PROPS), |port| port.y = y);
    };
    set_ask(&mut harness, node, Ask::After(S), true);
    harness.step();
    let at = sampled(&harness) + S;
    scroll(&mut harness, 200.0);
    let out = harness.step();
    assert_eq!(out.builds, 1, "the scroll's frame");
    let away = harness.steps(240);
    assert_eq!(away.builds, 0, "out of view over 2 s: {away:?}");
    assert_eq!(
        paints(&harness, node),
        2,
        "its first Paint and the asking one"
    );
    // A write paints it once, and it restates its wake, past by now: it
    // stays out of view.
    set_ask(&mut harness, node, Ask::At(at), true);
    let written = harness.steps(120);
    assert_eq!(written.builds, 1, "the write's frame alone: {written:?}");
    assert_eq!(paints(&harness, node), 3);
    // Back in view past its time: painted in the scrolling frame.
    set_ask(&mut harness, node, Ask::Nothing, false);
    scroll(&mut harness, 0.0);
    let back = harness.step();
    assert_eq!(back.builds, 1);
    assert_eq!(paints(&harness, node), 4, "painted in the scrolling frame");
    assert!(*samples(&harness, node).last().expect("a Paint") >= at);
    harness.assert_idle(16);
}

/// Unmounting a node with a pending wake leaves nothing to build for; the
/// entry swapped into its slot fires at its own time.
#[test]
fn an_unmounted_wake_builds_nothing() {
    let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing, Ask::Nothing, Ask::Nothing]);
    let (first, second, third) = (nodes[0], nodes[1], nodes[2]);
    set_ask(&mut harness, first, Ask::After(500 * MS), true);
    set_ask(&mut harness, second, Ask::After(S), true);
    set_ask(&mut harness, third, Ask::After(2 * S), true);
    harness.step();
    let from = sampled(&harness);
    harness.edit(|lease| lease.unmount(first).expect("unmounts"));
    assert_eq!(harness.step().builds, 1, "the unmount's frame");
    let quiet = harness.steps(100);
    assert_eq!(quiet.builds, 0, "nothing for the unmounted wake: {quiet:?}");
    harness.edit(|lease| lease.unmount(second).expect("unmounts"));
    harness.step();
    let before = paints(&harness, third);
    let run = harness.steps(160);
    assert_eq!(run.builds, 1, "the third's wake alone: {run:?}");
    assert_eq!(paints(&harness, third), before + 1);
    let fired = *samples(&harness, third).last().expect("a Paint");
    assert!(fired >= from + 2 * S && fired - (from + 2 * S) < HZ_120);
}

/// The refreshes from now until `at`, and two more.
fn refreshes_until(harness: &Harness, at: FrameInstant) -> u32 {
    let now = FrameInstant::from_input(harness.now());
    u32::try_from((at - now).as_nanos() / HZ_120.as_nanos() + 2).expect("a few refreshes")
}

/// A Paint wake and an armed long press: the wake's frame comes first, and
/// the long press still fires at its deadline.
#[test]
fn a_wake_merges_with_a_long_press() {
    let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing]);
    let (root, node) = (harness.root(), nodes[0]);
    harness.edit(|lease| {
        lease
            .set_flags(root, NodeFlags::POINTER | NodeFlags::GESTURES)
            .expect("the root's flags");
    });
    harness.steps(2);
    set_ask(&mut harness, node, Ask::After(200 * MS), true);
    harness.step();
    let wake = sampled(&harness) + 200 * MS;
    harness.pointer_button(true, 10.0, 10.0);
    harness.steps(2);
    let press = harness
        .core()
        .phases()
        .next_deadline()
        .expect("the long press's timer");
    assert!(
        FrameInstant::from_input(press) > wake,
        "the wake comes first"
    );
    let before = paints(&harness, node);
    let run = harness.steps(refreshes_until(&harness, wake));
    assert_eq!(run.builds, 1, "the wake's frame alone: {run:?}");
    assert_eq!(paints(&harness, node), before + 1, "the wake fired");
    assert_eq!(
        harness.armed(),
        Some(press),
        "the long press's deadline stays armed"
    );
    let _ = harness.run_until(press + 20 * MS);
    assert_eq!(
        harness.core().phases().next_deadline(),
        None,
        "the long press fired"
    );
}

/// A Paint wake and a delayed animation start: each gets its frame at its
/// own time, the earlier first.
#[test]
fn a_wake_merges_with_an_animation_deadline() {
    for (name, anim_ms, wake_ms) in [("animation first", 50, 200), ("wake first", 200, 50)] {
        let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing]);
        let node = nodes[0];
        set_ask(&mut harness, node, Ask::After(wake_ms * MS), true);
        harness.step();
        let from = sampled(&harness);
        let start = from + anim_ms * MS;
        let start_at = harness.core().planned_target() + anim_ms * MS;
        harness.edit(|lease| {
            let track = Track::new(0.0, 1.0, start_at, 20 * MS, Curve::Linear);
            assert!(lease.register_track(node, 0, Activity::Essential, track));
        });
        harness.step();
        let mut built = Vec::new();
        for _ in 0..40 {
            if harness.step().builds > 0 {
                built.push(sampled(&harness));
            }
        }
        let first = *built.first().expect("a frame");
        let earliest = from + anim_ms.min(wake_ms) * MS;
        assert!(
            first >= earliest && first - earliest < HZ_120,
            "{name}: the first frame at the earlier deadline: {built:?}"
        );
        let wake = from + wake_ms * MS;
        let fired = *samples(&harness, node).last().expect("a Paint");
        assert!(
            fired >= wake && fired - wake < HZ_120,
            "{name}: the wake at its time"
        );
        assert!(
            built.iter().any(|&at| at >= start && at - start < HZ_120),
            "{name}: the animation at its time: {built:?}"
        );
    }
}

/// An every-frame waker hidden by its parent's Measure (its kept origin
/// in the window) lets the window idle: no build, present, link or
/// deadline for it. Shown again, it paints every refresh.
#[test]
fn a_hidden_every_frame_wake_lets_the_window_idle() {
    let mut ids = None;
    let mut harness = Harness::with_root(Env::PANEL, Config::default(), |cx| {
        let root = cx.root();
        let gate = cx
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(2)),
                Gate { show: true },
            )
            .expect("the gate mounts");
        let node = cx
            .mount(Some(gate), At::End, waking(), Waker::new(Ask::Nothing))
            .expect("the waker mounts");
        ids = Some((gate, node));
        Root
    });
    let (gate, node) = ids.expect("mounted");
    set_ask(&mut harness, node, Ask::NextFrame, true);
    let before = paints(&harness, node);
    harness.steps(8);
    assert!(paints(&harness, node) >= before + 6, "shown: it paints");
    let show = |harness: &mut Harness, show: bool| {
        harness.edit_body::<Gate, _>(gate, LaneBits::from_bits(1 << MEASURE), |gate| {
            gate.show = show;
        });
    };
    show(&mut harness, false);
    harness.step();
    let hidden = paints(&harness, node);
    harness.assert_idle(16);
    assert_eq!(paints(&harness, node), hidden, "hidden: no Paint");
    show(&mut harness, true);
    harness.steps(8);
    assert!(
        paints(&harness, node) >= hidden + 6,
        "shown again: it paints"
    );
}

/// The idle floor names a node that asks for every frame, and one that
/// asks a little after each sample: its wake rounds up to the next
/// present, so it takes every refresh too.
#[test]
fn the_idle_floor_names_every_frame_wakers() {
    let (mut harness, nodes) = wakers(Env::PANEL, &[Ask::Nothing, Ask::Nothing]);
    let (node, near) = (nodes[0], nodes[1]);
    set_ask(&mut harness, node, Ask::NextFrame, true);
    set_ask(&mut harness, near, Ask::Every(MS), true);
    harness.steps(2);
    let before = paints(&harness, near);
    harness.steps(8);
    assert!(
        paints(&harness, near) >= before + 6,
        "near: about every refresh"
    );
    let phases = harness.core().phases();
    assert_eq!(phases.every_frame_wakers(harness.period()), [node, near]);
    assert_eq!(
        phases.every_frame_wakers(Duration::ZERO),
        [node],
        "the sample alone misses the near one"
    );
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        harness.assert_idle(4);
    }))
    .expect_err("an every-frame waker is not idle");
    let message = failed
        .downcast_ref::<String>()
        .expect("a formatted message");
    assert!(message.contains(&format!("{node:?}")), "{message}");
    assert!(message.contains(&format!("{near:?}")), "{message}");
}

/// [`fire`] by wakes only, each `slack` after the deadline armed for it, as
/// an OS timer fires late; stepped a refresh at a time while the link runs.
fn fire_late(
    name: &str,
    harness: &mut Harness,
    node: NodeId,
    at: FrameInstant,
    slack: Duration,
) -> Fire {
    let before = paints(harness, node);
    let (builds, clean) = (harness.core().builds(), harness.core().clean());
    let far = harness.now() + 2 * S;
    while paints(harness, node) == before {
        assert!(harness.now() < far, "{name}: fired within 2 s");
        if harness.link_running() {
            harness.step();
            continue;
        }
        let armed = harness.armed().expect("woken by its deadline");
        let late = armed + slack;
        if late > harness.now() {
            harness.advance_clock(late - harness.now());
        }
        assert!(
            harness.wake_once(harness.now()).is_some(),
            "{name}: woken by its deadline"
        );
    }
    assert_eq!(paints(harness, node), before + 1, "{name}: fired once");
    let sampled = *samples(harness, node).last().expect("a Paint");
    assert!(sampled >= at, "{name}: at or after its wake");
    Fire {
        builds: harness.core().builds() - builds,
        clean: harness.core().clean() - clean,
        late: sampled - at,
        sampled,
    }
}

/// F-629's council (MT-D4 Am-5 as amended), on the present deadline
/// (F-446): a 1 Hz clock (a wake a second after each Paint's sample) parked
/// across the sweep's rate changes, at 14 phases 1 ms apart. Its first tick
/// after the change samples the wake itself; its second, a second on, is
/// solved on the grid the first tick's reading taught the pacer, so it
/// fires in one build with no clean build, in the first frame whose glass
/// on the new grid is at or after it: under one new refresh late, on the
/// new display's vsyncs; the same when every timer fires 300 us late
/// (under the start's tolerance: a late wake keeps its frame). The frame's
/// own glass reading is on a new vsync too. The pacer has not yet read the
/// new display's floor: the glass offset is the one
/// [`kui_frame::Pacer::follow`] seeded (F-667). On a new rate that is the
/// old floor's refreshes, the display's depth, so the frame is on the
/// glass at its sample. On the DELL, not seen before, it is one DELL
/// refresh (the panel's floor of two, capped at one), and the harness
/// keeps its glass two refreshes deep after the move: the frame reaches
/// the glass one refresh after its sample (two while the seed was no
/// higher than the held offset, which had not yet followed the panel's
/// floor; late, never early).
///
/// Before F-446 a second wake before the first on-grid frame woke at its
/// old present less the lead and the pacer, with no plan in hand, replanned
/// it from `now + work + m`: on F-650 every phase of the drop landed one or
/// two refreshes late (15 to 27 ms). The present deadline needed two more
/// fixes for it: the loop waits for the first reading on the new display's
/// refreshes, not the old (a drop's reading came after the wait, and the
/// second tick was solved on the first frame's off-grid anchor), and a wake
/// whose start comes after its time stays a present deadline (as plain
/// demand, a timer a little late lost the frame it woke for).
#[test]
fn a_one_hertz_clocks_second_tick_after_a_rate_change_lands_on_the_new_grid() {
    let adaptive = RefreshKind::Adaptive;
    for (name, from, change, kind, depth) in [
        (
            "120 -> 75 Hz",
            HZ_120,
            DisplayChange::Rate(HZ_75),
            adaptive,
            2,
        ),
        (
            "120 -> 165 Hz",
            HZ_120,
            DisplayChange::Rate(HZ_165),
            adaptive,
            2,
        ),
        (
            "panel -> DELL",
            HZ_120,
            DisplayChange::Display(DELL),
            adaptive,
            2,
        ),
        (
            "75 -> 165 Hz fixed",
            HZ_75,
            DisplayChange::Rate(HZ_165),
            RefreshKind::Fixed,
            1,
        ),
    ] {
        let env = Env::PANEL.with_period(from).paced(kind, GPU, depth);
        let to = change.period();
        let mut failures = Vec::new();
        for (k, slack) in (0..14_u32).flat_map(|k| [(k, Duration::ZERO), (k, 300 * US)]) {
            let label = format!("{name}, +{k} ms, timers {slack:?} late");
            let by = S + k * MS;
            let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
            let node = nodes[0];
            set_ask(&mut harness, node, Ask::AfterThenEvery(by, S), true);
            harness.step();
            let at = *samples(&harness, node).last().expect("the asking Paint") + by;
            harness.steps(12);
            assert!(
                !harness.link_running() && harness.armed().is_some(),
                "{label}: parked on its first tick"
            );
            let grid = FrameInstant::from_input(change.apply(&mut harness));
            let first = fire(&label, &mut harness, node, at, 2 * S, true);
            assert_eq!(
                first.late,
                Duration::ZERO,
                "{label}: the first tick samples its wake"
            );
            let second = fire_late(&label, &mut harness, node, first.sampled + S, slack);
            let phase = (second.sampled - grid).as_nanos() % to.as_nanos();
            // The frame's own glass reading, not only its sample (the
            // pacer's glass estimate, which agreeing with itself would prove
            // nothing): on a new vsync, at its sample on a new rate, and a
            // refresh after it on the DELL (the harness's glass stays two
            // deep; the seed is one refresh).
            let wanted = match change {
                DisplayChange::Rate(_) => Duration::ZERO,
                DisplayChange::Display(_) => to * (depth - 1),
            };
            let glass = harness.last_glass().map(FrameInstant::from_input);
            let on_glass = glass.is_some_and(|glass| {
                glass >= second.sampled
                    && (glass - grid).as_nanos().is_multiple_of(to.as_nanos())
                    && glass - second.sampled == wanted
            });
            println!(
                "{label}: second tick {second:?}, {phase} ns past a new vsync, glass {glass:?}"
            );
            if (second.builds, second.clean) != (1, 0)
                || second.late >= to
                || phase != 0
                || !on_glass
            {
                failures.push(format!(
                    "{label}: {second:?}, {phase} ns past a new vsync, glass {glass:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "{name}: {failures:#?}");
    }
}

/// `a` less `b`, signed, in ns.
fn signed(a: FrameInstant, b: FrameInstant) -> i128 {
    let ns = |by: Duration| i128::try_from(by.as_nanos()).expect("in range");
    if a >= b { ns(a - b) } else { -ns(b - a) }
}

/// The LG: 75 Hz, fixed rate, a third display.
const LG: PaceDisplay = PaceDisplay {
    id: 3,
    period_ns: 13_338_291,
    kind: RefreshKind::Fixed,
};

/// What one tick of a 1 Hz clock measured: its frame's glass less its
/// wake, and less its sample (signed ns).
#[derive(Clone, Copy, Debug)]
struct Tick {
    after_wake: i128,
    after_sample: i128,
}

/// A window on `env` moving through `moves` (each a display and the
/// refreshes deep it lands frames, from the move on). On each display it
/// first paints every refresh for a second, so the pacer reads the
/// display's floor and its glass offset reaches it; then a 1 Hz clock (a
/// wake `by` after a Paint's sample, then a second after each) parks on
/// its next tick, and the window moves. Returns the two ticks after each
/// move.
fn ticks_across_moves(
    label: &str,
    env: Env,
    by: Duration,
    moves: &[(PaceDisplay, u32)],
) -> Vec<[Tick; 2]> {
    let (mut harness, nodes) = wakers(env, &[Ask::Nothing]);
    let node = nodes[0];
    let mut period = env.period;
    let mut ticks = Vec::new();
    for &(display, depth) in moves {
        set_ask(&mut harness, node, Ask::NextFrame, true);
        let refreshes = S.as_nanos() / period.as_nanos();
        harness.steps(u32::try_from(refreshes).expect("refreshes"));
        set_ask(&mut harness, node, Ask::AfterThenEvery(by, S), true);
        harness.step();
        let mut at = *samples(&harness, node).last().expect("the asking Paint") + by;
        harness.steps(12);
        assert!(
            !harness.link_running() && harness.armed().is_some(),
            "{label}: parked on a tick"
        );
        let max = harness.env().max_drawable_px;
        harness.change_display(display, max);
        harness.set_glass_depth(depth);
        period = Duration::from_nanos(display.period_ns);
        let mut tick = || {
            let fired = fire(label, &mut harness, node, at, 2 * S, true);
            let glass = harness
                .last_glass()
                .map(FrameInstant::from_input)
                .expect("the tick's glass");
            let tick = Tick {
                after_wake: signed(glass, at),
                after_sample: signed(glass, fired.sampled),
            };
            at = fired.sampled + S;
            harness.steps(12);
            tick
        };
        ticks.push([tick(), tick()]);
    }
    ticks
}

/// F-667: a 1 Hz clock's ticks across display moves, each a present
/// deadline, at 14 phases 1 ms apart, the window settled on each display
/// before it moves. The second tick after each move is on the glass at or
/// after its wake, and exactly at its sample where the seed is the new
/// display's depth: onto the DELL, not seen before, from the LG one or two
/// deep and from the panel two deep (one DELL refresh, the old depth
/// capped at one); back onto the DELL from the LG, and back onto the panel
/// from the DELL, the depth each last read there. Onto the LG two deep,
/// not seen before, the seed (one LG refresh) errs low: the frame lands
/// one LG refresh after its sample, never before its wake (with the seed
/// no higher than the DELL's held offset, 20.6 ms after it). With the held
/// offset kept across the move, as before F-667, the second ticks landed
/// before their wake by up to 6.9 ms (LG -> DELL), 9.7 ms (panel -> DELL)
/// and 20.3 ms (LG two deep -> DELL, and back onto the DELL from it); with
/// the seed for an unseen display not capped at one refresh, up to 6.0 ms
/// onto the DELL from a display two deep.
///
/// Named residual: the first tick after a move is planned with no phase
/// on the new grid (F-629's first plan: its target is the wake less the
/// offset), so it can land before its wake, by up to its call lead (at
/// most 3/4 of the new refresh, pacing rule 5), whatever the seed: 6.1 ms
/// at worst here, back onto the panel.
#[test]
fn a_one_hertz_clocks_ticks_land_at_or_after_them_across_moves() {
    let lg_1 = PaceDisplay { id: 1, ..LG };
    let dell_1 = PaceDisplay { id: 1, ..DELL };
    let t_lg = i128::from(LG.period_ns);
    let on = |display: PaceDisplay, depth| {
        Env::PANEL
            .with_period(Duration::from_nanos(display.period_ns))
            .paced(display.kind, GPU, depth)
    };
    let panel = Env::PANEL.paced(RefreshKind::Adaptive, GPU, 2);
    let panel_1 = PaceDisplay {
        id: 1,
        period_ns: 8_333_333,
        kind: RefreshKind::Adaptive,
    };
    // Each move's second tick: its glass less its sample, as the seed puts
    // it.
    let mut failures = Vec::new();
    for (name, env, moves, behind) in [
        ("LG -> DELL", on(lg_1, 1), &[(DELL, 1)][..], &[0][..]),
        (
            "LG two deep -> DELL",
            on(lg_1, 2),
            &[(DELL, 1)][..],
            &[0][..],
        ),
        ("panel -> DELL", panel, &[(DELL, 1)][..], &[0][..]),
        (
            "panel -> DELL -> panel",
            panel,
            &[(DELL, 1), (panel_1, 2)][..],
            &[0, 0][..],
        ),
        (
            "DELL -> LG two deep -> DELL",
            on(dell_1, 1),
            &[(LG, 2), (dell_1, 1)][..],
            &[t_lg, 0][..],
        ),
    ] {
        for k in 0..14_u32 {
            let label = format!("{name}, +{k} ms");
            let ticks = ticks_across_moves(&label, env, S + k * MS, moves);
            println!("{label}: {ticks:?}");
            for (((display, _), [first, second]), behind) in moves.iter().zip(&ticks).zip(behind) {
                let lead = 3 * i128::from(display.period_ns) / 4;
                if first.after_wake <= -lead
                    || second.after_wake < 0
                    || second.after_sample != *behind
                {
                    failures.push(format!("{label}: onto {display:?}: {first:?}, {second:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
