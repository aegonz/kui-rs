//! The spinner and the busy bar in a window: what one costs at each
//! refresh, what stops its frames (the wait off, a covered window, out of
//! view, a hidden parent), and that it is drawn in the overlay band, under
//! a pop-up and cut at its scroll view's edge.

use std::time::Duration;

use kui_app::testing::{CompositeHarness, Env, Harness, Step};
use kui_app::{SetupCx, Viewport};
use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, BUILD, Body, Config, MEASURE, Marks, MeasureCx, PAINT, PLACE, PROPS, PaintCx, Phases,
    PlaceCx, Rd, StateId, lane,
};
use kui_counters::alloc::Counting;
use kui_host::event::WindowEvent;
use kui_records::{Layer, Paint};
use kui_types::Color;
use kui_widgets::popup::Anchor;
use kui_widgets::{
    BusyBar, Component, Container, Popup, PopupState, Root, ScrollState, Spacer, Spinner, Ui,
    Widget,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

kui_core::state! {
    struct Page {
        busy: Local<bool>,
        shown: Local<bool>,
        open: Local<PopupState>,
    }
}

fn dismissed(page: &mut Page, marks: &mut Marks) {
    page.open.edit(marks, PopupState::close);
}

/// Which figure the page shows, and where.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Show {
    Spinner,
    Stepped,
    Bar,
    /// A spinner 30 points down a 100 x 40 scroll view at (20, 20).
    Scrolled,
    /// A spinner at (60, 70), wholly under the opaque sheet of a pop-up of
    /// (20, 20)'s, which lists below it from y = 40.
    UnderPopup,
}

/// The spinners' size, in points.
const SIZE: f32 = 24.0;

/// A parent that measures its child only while `show` is set: how KUI
/// hides a child.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Gate {
    show: bool,
}

impl Container for Gate {}

impl Body for Gate {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        match cx.first_child().filter(|_| self.show) {
            Some(child) => cx.measure(child, cx.constraints()),
            None => Size::new(0.0, 0.0),
        }
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, 0.0);
        }
    }
}

/// A pop-up's content: one opaque quad over its box, so that what it
/// covers is seen to be covered. A pop-up's own panel paints nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Sheet;

struct SheetBody;

impl Widget for Sheet {
    type Body = SheetBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default())
    }

    fn make() -> SheetBody {
        SheetBody
    }
}

impl Body for SheetBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(160.0, 80.0))
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let Size { width, height } = cx.size();
        let ink = Paint::Literal(Color::rgba(200, 40, 40, 255));
        cx.fill_rect([0.0, 0.0, width, height], ink);
    }
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
    show: Show,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let busy = Page::busy(self.st);
        let spinner = Spinner::new().size(SIZE).after(Duration::ZERO).active(busy);
        let page = ui.state(self.st);
        let (shown, open) = (*ui.read(&page.shown), *ui.read(&page.open));
        ui.padding(EdgeInsets::all(20.0))
            .show(|ui| match self.show {
                Show::Spinner => {
                    ui.container(Gate { show: shown }).show(|ui| {
                        ui.add(spinner);
                    });
                }
                Show::Stepped => {
                    ui.add(spinner.stepped());
                }
                Show::Bar => {
                    ui.add(BusyBar::new().after(Duration::ZERO).active(busy));
                }
                Show::Scrolled => {
                    ui.sized(SizedBox::fixed(Size::new(100.0, 40.0)))
                        .show(|ui| {
                            ui.scroll(self.scroll).vertical().show(|ui| {
                                ui.column().show(|ui| {
                                    ui.add(Spacer::height(30.0));
                                    ui.add(spinner);
                                    ui.add(Spacer::height(400.0));
                                });
                            });
                        });
                }
                Show::UnderPopup => {
                    ui.column().show(|ui| {
                        let anchor = ui.add(Spacer::fixed(Size::new(100.0, 20.0)));
                        ui.add(Spacer::height(30.0));
                        ui.row().show(|ui| {
                            ui.add(Spacer::width(40.0));
                            ui.add(spinner);
                        });
                        let on = Action::on(self.st, dismissed);
                        let anchor = Anchor::node(anchor.expect("mounted"));
                        ui.popup(&open, Popup::list(anchor, on)).show(|ui| {
                            ui.add(Sheet);
                        });
                    });
                }
            });
    }
}

struct Ids {
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
}

fn root(cx: &mut SetupCx<'_>, show: Show, ids: &mut Option<Ids>) -> Root<View> {
    let themes = kui_theme_rubber::THEME.install(cx);
    let st = cx.insert_state(|c| Page {
        busy: c.local(false),
        shown: c.local(true),
        open: c.local(PopupState::new()),
    });
    let scroll = cx.insert_state(ScrollState::new);
    *ids = Some(Ids { st, scroll });
    themes.root(View { st, scroll, show })
}

/// A window of `show`, its wait off, settled.
fn window(env: Env, show: Show) -> (Harness, Ids) {
    let mut ids = None;
    let harness = Harness::with_root(env, Config::default(), |cx| root(cx, show, &mut ids));
    (harness, ids.expect("made"))
}

fn set_busy(harness: &mut Harness, ids: &Ids, busy: bool) {
    harness.edit(|lease| lease.update(ids.st, |page, marks| page.busy.set(marks, busy)));
}

/// The page's only figure.
fn figure(phases: &Phases) -> NodeId {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        let node = nodes.node(id).expect("mounted");
        if node.flags().contains(NodeFlags::WAKES) {
            return id;
        }
        stack.extend(nodes.children(id).expect("mounted").iter());
    }
    panic!("no figure");
}

fn lanes(step: &Step) -> [u64; 5] {
    [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| step.visits.lane(lane))
}

/// Each refresh costs a turning spinner one Paint and nothing else. The
/// bar costs one Paint and one Props at a refresh where its moving part
/// reaches another device pixel, most of them, and nothing at the others.
/// Neither allocates.
#[test]
fn a_refresh_costs_one_paint_and_no_allocation() {
    for (show, cost) in [
        (Show::Spinner, [0, 0, 0, 1, 0]),
        (Show::Bar, [0, 0, 0, 1, 1]),
    ] {
        let (mut harness, ids) = window(Env::PANEL, show);
        set_busy(&mut harness, &ids, true);
        let _ = harness.steps(8);
        let mut built = 0;
        for refresh in 0..600 {
            let step = harness.step();
            let made = (step.frames, step.builds, lanes(&step));
            built += step.builds;
            assert!(
                made == (1, 1, cost) || show == Show::Bar && made == (0, 0, [0; 5]),
                "{show:?}, refresh {refresh}: {made:?}"
            );
            assert_eq!(
                step.allocs.allocs(),
                0,
                "{show:?}, refresh {refresh}: {step:?}"
            );
        }
        let least = if show == Show::Bar { 480 } else { 600 };
        assert!((least..=600).contains(&built), "{show:?}: {built} frames");
    }
    // Eight a second when it goes in steps.
    let (mut harness, ids) = window(Env::PANEL, Show::Stepped);
    set_busy(&mut harness, &ids, true);
    let _ = harness.steps(8);
    let step = harness.steps(600);
    assert_eq!((step.builds, lanes(&step)), (40, [0, 0, 0, 40, 0]));
}

#[test]
fn nobody_sees_it_so_it_asks_for_no_frame() {
    // Off from the start, and off again.
    let (mut harness, ids) = window(Env::PANEL, Show::Spinner);
    assert_eq!(harness.steps(600).builds, 0, "never on");
    set_busy(&mut harness, &ids, true);
    assert_eq!(harness.steps(16).builds, 16, "the control");
    set_busy(&mut harness, &ids, false);
    assert_eq!(harness.step().builds, 1, "the frame it goes in");
    assert_eq!(harness.steps(600).builds, 0, "off again");

    // Its parent hides it, and shows it again.
    set_busy(&mut harness, &ids, true);
    let _ = harness.steps(4);
    let show = |harness: &mut Harness, shown| {
        harness.edit(|lease| lease.update(ids.st, |page, marks| page.shown.set(marks, shown)));
    };
    show(&mut harness, false);
    let _ = harness.steps(2);
    assert_eq!(harness.steps(600).builds, 0, "hidden");
    show(&mut harness, true);
    let _ = harness.steps(2);
    assert_eq!(harness.steps(16).builds, 16, "shown again");

    // Its window is covered, and shown again.
    let builds = harness.core().builds();
    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    let _ = harness.run_until(covered + Duration::from_secs(10));
    assert_eq!(harness.core().builds(), builds, "covered");
    harness.send(WindowEvent::Occluded { occluded: false });
    let _ = harness.steps(2);
    assert_eq!(harness.steps(16).builds, 16, "uncovered");

    // It is scrolled out of view, and back.
    let (mut harness, ids) = window(Env::PANEL, Show::Scrolled);
    set_busy(&mut harness, &ids, true);
    let _ = harness.steps(2);
    assert_eq!(harness.steps(16).builds, 16, "in view in part");
    harness.edit(|lease| ScrollState::set_offset(lease, ids.scroll, 0.0, 200.0));
    let _ = harness.steps(2);
    assert_eq!(harness.steps(600).builds, 0, "scrolled out");
    harness.edit(|lease| ScrollState::set_offset(lease, ids.scroll, 0.0, 0.0));
    let _ = harness.steps(2);
    assert_eq!(harness.steps(16).builds, 16, "scrolled back");
}

/// A window drawn and composited at 1x, its wait on when `busy`, stepped
/// past the pop-up's entry; `open` opens the pop-up.
fn composited(show: Show, busy: bool, open: bool) -> CompositeHarness {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 240,
            height: 160,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((240, 160)));
    let mut ids = None;
    let mut harness =
        CompositeHarness::with_root(env, Config::default(), |cx| root(cx, show, &mut ids));
    let ids = ids.expect("made");
    harness.edit(|lease| {
        lease.update(ids.st, |page, marks| {
            page.busy.set(marks, busy);
            if open {
                page.open.edit(marks, PopupState::open);
            }
        });
    });
    let _ = harness.steps(60);
    harness
}

/// The pixels that differ, by place.
fn differing(a: &CompositeHarness, b: &CompositeHarness) -> Vec<(usize, usize)> {
    let (a, b) = (a.composited_pixels(), b.composited_pixels());
    a.chunks_exact(4)
        .zip(b.chunks_exact(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| (i % 240, i / 240))
        .collect()
}

fn within(pixels: &[(usize, usize)], [x0, y0, x1, y1]: [usize; 4]) -> bool {
    pixels
        .iter()
        .all(|&(x, y)| (x0..x1).contains(&x) && (y0..y1).contains(&y))
}

/// A step of it draws the band again, over a retained picture nobody
/// draws again. The spinner steps at every refresh; the bar when its part
/// reaches another pixel, which is most refreshes but not every one.
#[test]
fn its_steps_leave_the_retained_picture_alone() {
    for show in [Show::UnderPopup, Show::Bar] {
        let mut busy = composited(show, true, false);
        let phases = busy.core().phases();
        let segment = phases.stored_segment(figure(phases)).expect("its segment");
        assert_eq!(segment.layer, Layer::Overlay);
        let step = busy.steps(60);
        let steps = if show == Show::Bar { step.frames } else { 60 };
        assert!(steps >= 30, "{show:?} stepped {steps} times of 60");
        assert_eq!(
            (step.frames, step.builds, step.clean),
            (steps, steps, steps),
            "{show:?}: a retained redraw"
        );
        let pixels = differing(&busy, &composited(show, false, false));
        assert!(!pixels.is_empty(), "{show:?} is on screen");
    }
}

#[test]
fn an_open_pop_up_covers_it() {
    let closed = differing(
        &composited(Show::UnderPopup, true, false),
        &composited(Show::UnderPopup, false, false),
    );
    assert!(closed.len() > 40, "with the pop-up closed: {closed:?}");
    assert!(within(&closed, [60, 70, 84, 94]), "{closed:?}");
    let open = composited(Show::UnderPopup, true, true);
    let covered = differing(&open, &composited(Show::UnderPopup, false, true));
    assert_eq!(covered, vec![], "it shows through the open pop-up");
    let panel = differing(&open, &composited(Show::UnderPopup, true, false));
    assert!(
        closed.iter().all(|pixel| panel.contains(pixel)),
        "the pop-up lies over the figure"
    );
}

#[test]
fn it_is_cut_at_its_scroll_views_edge() {
    let drawn = differing(
        &composited(Show::Scrolled, true, false),
        &composited(Show::Scrolled, false, false),
    );
    // The view ends at y = 60; the figure spans 50 to 74.
    assert!(!drawn.is_empty(), "its upper part shows");
    assert!(within(&drawn, [20, 50, 44, 60]), "{drawn:?}");
}
