//! Tooltips: a tip's delay and what cancels it, its warm-up, a list
//! scrolling under a resting pointer, a covered window, the app's active
//! state, and a tip's place in layout (design 1.4 §7, tests E5-1 to E5-7,
//! F-1085).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::ByPtr;
use kui_core::input::{
    BlurCause, Button as Pointer, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point,
    Stamp, Text, WheelPhase,
};
use kui_core::layout::{Cross, Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::overlay::{Placed, Side};
use kui_core::phase::{Body, Config, EventCx, MeasureCx, Phases, Rd, StateId, TextConfig, lane};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{
    AppRoot, Button, Component, LabelBody, Lay, Popup, PopupState, ScrollState, Spacer, TIP_DELAY,
    TipHost, Ui, Widget, WidgetProps,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

const STYLE: StyleId = StyleId::at(0);

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// The tips' names, in every scene.
const TIPS: [&str; 16] = [
    "a", "b", "c", "d", "e", "grip", "pause", "off", "long", "now", "soon", "outer", "inner", "l1",
    "l2", "l3",
];

/// The `long` tip's text: more than four lines at the card's width.
const LONG: &str = "A long tip wraps inside its card, which is at most 280 points wide, \
                    and its style keeps it to four lines, so the rest of this text, \
                    which goes on well past the fourth line of the card, is cut short \
                    there and never makes the card any taller than four lines.";

/// The nodes by name, as the view names them.
type Names = Arc<Mutex<HashMap<&'static str, NodeId>>>;

/// A key for the node named `name`.
fn id(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

/// A 40x20 control that takes a press and holds the pointer, as a button
/// does.
#[derive(PartialEq)]
struct Grip;

struct GripBody;

impl Body for GripBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Down { .. } = event {
            cx.capture();
            return Handled::Yes;
        }
        Handled::No
    }
}

impl Widget for Grip {
    type Body = GripBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> GripBody {
        GripBody
    }
}

/// A 40x20 control with a deadline of its own, as a search field's pause:
/// armed 300 ms after the pointer enters it, counted when it fires.
#[derive(PartialEq)]
struct Pauser;

#[derive(Default)]
struct PauserBody {
    fired: u32,
}

impl Body for PauserBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(40.0, 20.0))
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match event {
            Event::Enter => {
                let at = cx.now() + Duration::from_millis(300);
                assert!(cx.arm_deadline(Some(at)), "a deadline is free");
            }
            Event::Deadline { .. } => self.fired += 1,
            _ => return Handled::No,
        }
        Handled::Yes
    }
}

impl Widget for Pauser {
    type Body = PauserBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> PauserBody {
        PauserBody::default()
    }
}

/// A control `.0` high, as wide as its constraints give (at least 40),
/// with its baseline half-way down: what a row lays out.
#[derive(PartialEq)]
struct Lined(f32);

struct LinedBody;

impl Body for LinedBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let height = rd.widget::<Lined>().widget.0;
        cx.set_baseline(height / 2.0);
        cx.constraints().constrain(Size::new(40.0, height))
    }
}

impl Widget for Lined {
    type Body = LinedBody;

    fn make() -> LinedBody {
        LinedBody
    }
}

kui_core::state! {
    /// What the view reads that a test changes: the gap before the last
    /// row of [`Scene::Rows`].
    struct Shift {
        shift: kui_core::cells::Local<f32>,
        /// Tip `e` is left out of the view.
        hide: kui_core::cells::Local<bool>,
        /// A sheet over [`Scene::Rows`], which takes the hover.
        sheet: kui_core::cells::Local<PopupState>,
    }
}

/// What the window shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Scene {
    /// Five tips in a row (`a` to `e`); under them a tip on a [`Grip`]
    /// (`grip`), one on a [`Pauser`] (`pause`), one on a disabled button
    /// (`off`), and an outer tip (`outer`) with an inner
    /// one (`inner`) in it, after a gap ([`Shift`]).
    Rows,
    /// 1,000 rows of 20 points, each with a tip of this delay, in a
    /// 300x200 scroll.
    List(Duration),
    /// A 300-point row of three [`Lined`] controls, the middle one flexed,
    /// each in a tip or not; tight across when `tight`.
    Layout { tips: bool, tight: bool },
    /// An outer tip (`outer`, the default delay) around a 40x20 box and an
    /// inner tip (`inner`) of this delay.
    Nested(Duration),
    /// A plain Root: the page adds the window's [`TipHost`] itself, after
    /// tip `a`; both leave the view in one walk while `hide`.
    Plain,
}

#[derive(PartialEq)]
struct Page {
    scene: Scene,
    scroll: StateId<ScrollState>,
    shift: StateId<Shift>,
    names: ByPtr<Names>,
}

impl Page {
    fn named(&self, name: &'static str, node: Option<NodeId>) {
        self.names
            .lock()
            .unwrap()
            .insert(name, node.expect("a mount"));
    }

    /// A tip named `name` around a 40x20 control.
    fn tip(&self, ui: &mut Ui<'_>, name: &'static str) {
        let tip = ui.tip(name, STYLE).key(id(name)).show(|ui| {
            ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
        });
        self.named(name, tip);
    }

    /// [`Scene::Plain`]'s view: tip `a`, then the window's tooltip host.
    fn plain(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.shift);
        let hide = *ui.read(&page.hide);
        ui.column().show(|ui| {
            if !hide {
                self.tip(ui, "a");
                ui.add(TipHost);
            }
        });
    }

    fn rows(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.shift);
        let (shift, hide) = (*ui.read(&page.shift), *ui.read(&page.hide));
        ui.column().gap(20.0).show(|ui| {
            ui.row().gap(10.0).hug().show(|ui| {
                for name in ["a", "b", "c", "d", "e"] {
                    if !(hide && name == "e") {
                        self.tip(ui, name);
                    }
                }
            });
            ui.row().gap(10.0).hug().show(|ui| {
                let grip = ui.tip("grip", STYLE).show(|ui| {
                    ui.add(Grip);
                });
                self.named("grip", grip);
                let pause = ui.tip("pause", STYLE).show(|ui| {
                    let pauser = ui.add(Pauser);
                    self.named("pauser", pauser);
                });
                self.named("pause", pause);
                // A disabled button takes no pointer; its tip does.
                let off = ui.tip("off", STYLE).show(|ui| {
                    ui.add(Button::labeled("Off", STYLE, ()).enabled(false));
                });
                self.named("off", off);
                let long = ui.tip(LONG, STYLE).show(|ui| {
                    ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                });
                self.named("long", long);
                let now = ui.tip("now", STYLE).delay(Duration::ZERO).show(|ui| {
                    ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                });
                self.named("now", now);
                let soon = ui.tip("soon", STYLE).delay(Duration::from_millis(200));
                let soon = soon.show(|ui| {
                    ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                });
                self.named("soon", soon);
            });
            ui.row().hug().show(|ui| {
                ui.add(Spacer::fixed(Size::new(shift, 20.0)));
                let outer = ui.tip("outer", STYLE).show(|ui| {
                    ui.row().gap(20.0).hug().show(|ui| {
                        ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                        self.tip(ui, "inner");
                    });
                });
                self.named("outer", outer);
            });
        });
        let sheet = *ui.read(&page.sheet);
        let closed = PopupState::closer(Shift::sheet(self.shift));
        ui.popup(&sheet, Popup::sheet(closed)).show(|ui| {
            ui.add(Spacer::fixed(Size::new(200.0, 100.0)));
        });
    }

    fn nested(&self, ui: &mut Ui<'_>, delay: Duration) {
        let outer = ui.tip("outer", STYLE).show(|ui| {
            ui.row().gap(20.0).hug().show(|ui| {
                ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                let inner = ui.tip("inner", STYLE).delay(delay).show(|ui| {
                    ui.add(Spacer::fixed(Size::new(40.0, 20.0)));
                });
                self.named("inner", inner);
            });
        });
        self.named("outer", outer);
    }

    fn list(&self, ui: &mut Ui<'_>, delay: Duration) {
        ui.sized(SizedBox::fixed(Size::new(300.0, 200.0)))
            .show(|ui| {
                ui.scroll(self.scroll).vertical().show(|ui| {
                    ui.column().show(|ui| {
                        for row in 0..1_000_u64 {
                            let tip = ui.tip("row", STYLE).key(row).delay(delay);
                            tip.show(|ui| {
                                ui.add(Spacer::fixed(Size::new(280.0, 20.0)));
                            });
                        }
                    });
                });
            });
    }

    fn layout(&self, ui: &mut Ui<'_>, tips: bool, tight: bool) {
        let across = if tight { 30.0 } else { 100.0 };
        let fixed = SizedBox::fixed(Size::new(300.0, across));
        ui.sized(fixed).show(|ui| {
            let cross = if tight {
                Cross::Stretch
            } else {
                Cross::Baseline
            };
            let row = ui.row().gap(10.0).cross(cross).show(|ui| {
                for (name, height, flex) in
                    [("l1", 20.0, false), ("l2", 30.0, true), ("l3", 24.0, false)]
                {
                    let lined = |ui: &mut Ui<'_>| {
                        let node = if flex && !tips {
                            ui.add(Lined(height).flex(1))
                        } else {
                            ui.add(Lined(height))
                        };
                        self.named(name, node);
                    };
                    ui.keyed(id(name), |ui| {
                        if !tips {
                            lined(ui);
                        } else if flex {
                            ui.tip(name, STYLE).flex(1).show(lined);
                        } else {
                            ui.tip(name, STYLE).show(lined);
                        }
                    });
                }
            });
            self.named("row", row);
        });
    }
}

impl Component for Page {
    fn view(&self, ui: &mut Ui<'_>) {
        match self.scene {
            Scene::Rows => self.rows(ui),
            Scene::List(delay) => self.list(ui, delay),
            Scene::Layout { tips, tight } => self.layout(ui, tips, tight),
            Scene::Nested(delay) => self.nested(ui, delay),
            Scene::Plain => self.plain(ui),
        }
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    names: Names,
    shift: StateId<Shift>,
    scroll: StateId<ScrollState>,
    t0: Instant,
    /// Frames run since the last [`Self::take_frames`].
    frames: u32,
    /// The pointer, once it moved.
    at: Point,
}

impl Window {
    fn new(scene: Scene) -> Self {
        Self::opened(scene, |_| {})
    }

    /// A window whose setup runs `setup` on its lease before the root is
    /// made, so before the tip host's first Build.
    fn opened(scene: Scene, setup: impl FnOnce(&mut kui_core::phase::Lease<'_>)) -> Self {
        let mut styles = DeclaredStyles::new();
        let style = styles.declare(&TextStyle::default().font_size(12.0).max_lines(4));
        assert_eq!(style, STYLE);
        let config = Config {
            text: Some(TextConfig::new(library(), styles)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(600, 400, 1.0);
        let (themes, scroll, shift) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let scroll = lease.insert_state(ScrollState::new);
            let shift = lease.insert_state(|cx| Shift {
                shift: cx.local(0.0),
                hide: cx.local(false),
                sheet: cx.local(PopupState::new()),
            });
            setup(&mut lease);
            (themes, scroll, shift)
        };
        let names = Names::default();
        let page = Page {
            scene,
            scroll,
            shift,
            names: ByPtr::new(Arc::clone(&names)),
        };
        let mut window = Self {
            phases: match scene {
                Scene::Plain => unrooted.root(themes.root(page)),
                _ => unrooted.root(AppRoot::new(themes, page)),
            },
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            names,
            shift,
            scroll,
            t0: Instant::now(),
            frames: 0,
            at: Point::new(590.0, 390.0),
        };
        window.run(0);
        assert!(!window.phases.wants_frame(), "the window opens settled");
        window.frames = 0;
        window
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    /// A dispatch at `ms` (what waits, and the deadlines due), then the
    /// frames it asked for, each with its re-test, as a window runs them.
    fn run(&mut self, ms: u64) {
        let now = self.at(ms);
        self.phases.dispatch(&mut self.pending, now);
        for _ in 0..8 {
            if !self.phases.wants_frame() {
                break;
            }
            self.phases.frame(false, &mut self.delta);
            self.delta.reset();
            self.frames += 1;
            self.phases.rehover(now);
            self.phases.dispatch(&mut self.pending, now);
        }
    }

    /// The gap before the last row of [`Scene::Rows`] becomes `shift` at
    /// `ms`: a frame lays it out again, and its re-test may bring a tip
    /// under a resting pointer.
    fn shift(&mut self, shift: f32, ms: u64) {
        let st = self.shift;
        self.phases
            .lease()
            .update(st, |page, marks| page.shift.set(marks, shift));
        self.run(ms);
    }

    /// Tip `e` leaves the view (or comes back) at `ms`.
    fn hide(&mut self, hide: bool, ms: u64) {
        let st = self.shift;
        self.phases
            .lease()
            .update(st, |page, marks| page.hide.set(marks, hide));
        self.run(ms);
    }

    /// The sheet over [`Scene::Rows`] opens (or closes) at `ms`.
    fn sheet(&mut self, open: bool, ms: u64) {
        let st = self.shift;
        self.phases.lease().update(st, |page, marks| {
            page.sheet.edit(marks, |sheet| {
                if open {
                    sheet.open();
                } else {
                    sheet.close();
                }
            });
        });
        self.run(ms);
    }

    fn take_frames(&mut self) -> u32 {
        std::mem::take(&mut self.frames)
    }

    fn node(&self, name: &str) -> NodeId {
        self.names.lock().unwrap()[name]
    }

    /// The node named `name`'s rectangle in the window.
    fn rect(&self, name: &str) -> [f32; 4] {
        self.phases.abs_rect(self.node(name)).expect("laid out")
    }

    /// The pointer moves to `point` at `ms`.
    fn move_at(&mut self, point: Point, ms: u64) {
        self.at = point;
        let stamp = Stamp::at(self.at(ms));
        self.pending.push(Input::Move { at: point, stamp });
        self.run(ms);
    }

    /// The pointer moves onto the middle of the node named `name` at `ms`.
    fn move_to(&mut self, name: &str, ms: u64) {
        let [x, y, w, h] = self.rect(name);
        self.move_at(Point::new(x + w / 2.0, y + h / 2.0), ms);
    }

    /// The pointer moves off every tip, to the window's far corner.
    fn move_off(&mut self, ms: u64) {
        self.move_at(Point::new(590.0, 390.0), ms);
    }

    fn button(&mut self, down: bool, ms: u64) {
        let stamp = Stamp::at(self.at(ms));
        let (button, at, modifiers) = (Pointer::Primary, self.at, Modifiers::NONE);
        self.pending.push(if down {
            Input::Down {
                button,
                at,
                modifiers,
                stamp,
            }
        } else {
            Input::Up {
                button,
                at,
                modifiers,
                stamp,
            }
        });
        self.run(ms);
    }

    /// A trackpad's scroll by `dy` (down when negative) at `ms`, in
    /// `phase`.
    fn wheel(&mut self, dy: f32, phase: WheelPhase, ms: u64) {
        self.pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase,
            stamp: Stamp::at(self.at(ms)),
        });
        self.run(ms);
    }

    /// The window loses key at `ms`, to `cause`.
    fn blur(&mut self, cause: BlurCause, ms: u64) {
        let stamp = Stamp::at(self.at(ms));
        self.pending.push(Input::Blur { stamp, cause });
        self.run(ms);
    }

    /// The app resigns active (`false`) or becomes active again at `ms`, as
    /// `kui::App`'s handler tells the window's tips, between dispatches;
    /// then the dispatch at `ms` and its frames.
    fn app_active(&mut self, active: bool, ms: u64) {
        TipHost::set_app_active(&mut self.phases.lease(), active);
        self.run(ms);
    }

    /// What waits is dispatched at `ms`, then the app resigns, then the
    /// frames run: kui-app's order for a resign that came after the input
    /// of one step, before any frame.
    fn dispatch_then_resign(&mut self, ms: u64) {
        let now = self.at(ms);
        self.phases.dispatch(&mut self.pending, now);
        TipHost::set_app_active(&mut self.phases.lease(), false);
        self.run(ms);
    }

    fn key(&mut self, ms: u64) {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(NamedKey::ArrowDown),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: Text::EMPTY,
                command: None,
                stamp: Stamp::at(self.at(ms)),
            });
        }
        self.run(ms);
    }

    /// The open pop-up's root and where it was placed: the table root,
    /// other than the window's, that is not dismissed.
    fn open_popup(&self) -> Option<(NodeId, Placed)> {
        let (nodes, root) = (self.phases.nodes(), self.phases.root());
        (0..8_192)
            .filter_map(|index| nodes.id_at(index))
            .filter(|&node| node != root)
            .filter(|&node| {
                nodes
                    .node(node)
                    .is_some_and(|n| n.parent().is_none() && !n.flags().contains(NodeFlags::INERT))
            })
            .find_map(|node| Some((node, self.phases.popup_placed(node)?)))
    }

    /// The open tooltip's text.
    fn text(&self) -> NodeId {
        let (root, _) = self.open_popup().expect("the open tooltip is placed");
        let mut tree = self.phases.nodes().preorder(root).expect("mounted");
        tree.find(|&node| self.phases.body::<LabelBody>(node).is_some())
            .expect("a tooltip's text")
    }

    /// The open tooltip's card: its text's parent.
    fn card(&self) -> NodeId {
        let node = self.phases.nodes().node(self.text());
        node.and_then(|n| n.parent()).expect("its card")
    }

    /// The tip whose tooltip is open: the one its card was placed under,
    /// its middle over the anchor's, 6 points below it. `None` when no
    /// tooltip is open.
    fn shown(&self) -> Option<&'static str> {
        let open = self.phases.popups().open;
        if open == 0 {
            return None;
        }
        assert_eq!(open, 1, "one tooltip at most");
        let (_, placed) = self.open_popup().expect("the open tooltip is placed");
        assert_eq!(placed.side, Side::Below, "below its tip");
        let [_, _, width, _] = self.phases.rect(self.card()).expect("laid out");
        assert!(width > 0.0 && width <= 280.0, "the card's width {width}");
        let middle = placed.at.x + placed.anchor_mid;
        let names = self.names.lock().unwrap();
        let mut under = TIPS.into_iter().filter(|name| {
            let tip = names.get(name).and_then(|&node| self.phases.abs_rect(node));
            tip.is_some_and(|[x, y, w, h]| {
                let centred = (middle - (x + w / 2.0)).abs() <= 1.0;
                centred && (placed.at.y - (y + h + 6.0)).abs() <= 1.0
            })
        });
        let name = under.next().expect("an open tooltip is under a tip");
        assert_eq!(under.next(), None, "under one tip");
        Some(name)
    }
}

/// M9 (E5-1): nothing before the delay, not a frame; shown at 500 ms
/// below the tip, a move inside the tip not starting it again; any key
/// closes it.
#[test]
fn a_tip_shows_after_its_delay_and_nothing_runs_before() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    assert_eq!(w.take_frames(), 0, "the enter runs no frame");
    let [x, y, ..] = w.rect("a");
    w.move_at(Point::new(x + 5.0, y + 5.0), 200);
    for ms in [300, 450, 499] {
        w.run(ms);
        assert_eq!(w.shown(), None, "nothing at {ms} ms");
    }
    assert_eq!(w.take_frames(), 0, "no frame while it waits");
    w.run(500);
    assert_eq!(w.shown(), Some("a"), "shown at 500 ms");
    w.key(600);
    assert_eq!(w.shown(), None, "a key closes it");
    w.run(2_000);
    assert_eq!(
        w.shown(),
        None,
        "and it stays closed while the pointer rests"
    );
    w.take_frames();
    w.move_off(2_100);
    assert_eq!(w.take_frames(), 0, "leaving a closed tip runs no frame");
}

/// E5-2: a press on the control, a quick click or a hold, means no tip,
/// also after the release, until the pointer leaves and comes back; a
/// control that takes no pointer has a tip.
#[test]
fn a_press_on_its_control_means_no_tip_until_the_pointer_comes_back() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("grip", 0);
    w.button(true, 100);
    w.button(false, 150);
    w.run(700);
    assert_eq!(w.shown(), None, "a click within the delay");
    w.move_off(800);
    w.move_to("grip", 900);
    w.button(true, 1_000);
    w.run(1_900);
    assert_eq!(w.shown(), None, "a held press");
    w.button(false, 2_000);
    w.run(3_000);
    assert_eq!(w.shown(), None, "after its release");
    w.move_off(3_100);
    w.move_to("grip", 3_200);
    w.run(3_700);
    assert_eq!(w.shown(), Some("grip"), "back again");
    w.button(true, 3_800);
    assert_eq!(w.shown(), None, "a press on its control closes it");
    w.button(false, 3_850);
    w.run(4_500);
    assert_eq!(
        w.shown(),
        None,
        "and it stays closed while the pointer rests"
    );
    w.move_to("off", 4_600);
    w.move_off(5_000);
    w.move_to("off", 5_600);
    w.run(6_099);
    assert_eq!(w.shown(), None);
    w.run(6_100);
    assert_eq!(w.shown(), Some("off"), "a disabled button has a tip");
    w.move_off(6_200);
    w.move_to("a", 6_600);
    w.key(6_700);
    w.run(7_200);
    assert_eq!(w.shown(), None, "a key while it waits");
}

/// E5-3: a control's own deadline still fires under its tip.
#[test]
fn a_control_keeps_its_own_deadline_under_a_tip() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("pauser", 0);
    w.run(300);
    let fired = |w: &Window| {
        w.phases
            .body::<PauserBody>(w.node("pauser"))
            .expect("mounted")
            .fired
    };
    assert_eq!(fired(&w), 1, "its pause fired");
    assert_eq!(w.shown(), None);
    w.run(500);
    assert_eq!(w.shown(), Some("pause"), "and the tip still shows");
}

/// E5-5: a wheel while a tip waits starts its wait again, from the
/// wheel.
#[test]
fn a_wheel_starts_the_wait_again() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.wheel(-3.0, WheelPhase::None, 300);
    w.run(500);
    assert_eq!(w.shown(), None, "the wait starts again at the wheel");
    w.run(799);
    assert_eq!(w.shown(), None);
    w.run(800);
    assert_eq!(w.shown(), Some("a"), "500 ms after the wheel");
}

/// A tip's own delay: zero shows it in the enter's frame (not while a
/// button is held), 200 ms at 200 ms.
#[test]
fn a_tips_own_delay_replaces_the_default() {
    let mut w = Window::new(Scene::Rows);
    w.button(true, 0);
    w.move_to("now", 10);
    w.button(false, 20);
    w.run(600);
    assert_eq!(w.shown(), None, "not while a button is held");
    w.move_off(700);
    w.move_to("now", 800);
    assert_eq!(w.shown(), Some("now"), "zero: in the enter's frame");
    w.move_off(900);
    // Past the warm-up the leave started.
    w.move_to("soon", 1_300);
    w.run(1_499);
    assert_eq!(w.shown(), None);
    w.run(1_500);
    assert_eq!(w.shown(), Some("soon"), "its own 200 ms");
}

/// With all eight of the window's deadlines held, a tip's wait is refused
/// and no tip shows, not even later; once one is free, the next enter
/// waits and shows as usual.
#[test]
fn with_every_deadline_held_no_tip_shows() {
    let mut w = Window::new(Scene::Rows);
    let far = Some(w.at(3_600_000));
    let held = ["a", "b", "c", "d", "e", "grip", "pause", "off"].map(|name| w.node(name));
    {
        let mut lease = w.phases.lease();
        for node in held {
            assert!(lease.arm_deadline(node, far), "a deadline is free");
        }
    }
    let refused = w.phases.deadlines_full();
    w.move_to("inner", 0);
    w.run(2_000);
    assert_eq!(w.shown(), None, "refused: no tip");
    assert!(w.phases.deadlines_full() > refused, "the wait was refused");
    let _ = w.phases.lease().arm_deadline(held[0], None);
    w.move_off(2_100);
    w.move_to("inner", 2_200);
    w.run(2_700);
    assert_eq!(w.shown(), Some("inner"), "a deadline free again");
}

/// A tip that leaves the view while it waits shows nothing; one that
/// leaves while shown takes its tooltip with it; and the next tip shows
/// as usual.
#[test]
fn a_tip_gone_while_it_waits_or_shows_shows_nothing() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("e", 0);
    w.hide(true, 200);
    w.take_frames();
    w.run(1_000);
    assert_eq!(w.take_frames(), 0, "its wait ends with no frame");
    assert_eq!(w.phases.popups().open, 0, "nothing for a tip that left");
    w.hide(false, 1_100);
    w.move_off(1_200);
    w.move_to("e", 1_300);
    w.run(1_800);
    assert_eq!(w.shown(), Some("e"));
    w.hide(true, 1_900);
    w.run(2_500);
    assert_eq!(w.phases.popups().open, 0, "its tooltip went with it");
    w.move_to("a", 3_000);
    w.run(3_500);
    assert_eq!(w.shown(), Some("a"), "the next tip as usual");
}

/// E5-4: crossing tips quickly shows none; moving on from a shown tip
/// within 300 ms shows the next at once; later, it waits again. The
/// innermost of nested tips wins.
#[test]
fn crossing_shows_none_moving_on_warms_and_the_warmth_ends() {
    let mut w = Window::new(Scene::Rows);
    for (ms, name) in (0..).step_by(60).zip(["a", "b", "c", "d", "e"]) {
        w.move_to(name, ms);
    }
    w.move_off(300);
    w.run(2_000);
    assert_eq!(w.shown(), None, "crossing quickly shows none");
    w.move_to("a", 2_000);
    w.run(2_500);
    assert_eq!(w.shown(), Some("a"));
    w.move_to("b", 2_600);
    assert_eq!(w.shown(), Some("b"), "warm: shown in the enter's frame");
    w.move_off(2_700);
    assert_eq!(w.shown(), None, "leaving closes it");
    w.move_to("c", 3_100);
    assert_eq!(w.shown(), None, "400 ms later it is cold");
    w.run(3_600);
    assert_eq!(w.shown(), Some("c"));
    w.move_off(3_700);
    w.move_to("inner", 5_000);
    w.run(5_500);
    assert_eq!(w.shown(), Some("inner"), "the innermost wins");
    let [x, y, ..] = w.rect("outer");
    w.move_at(Point::new(x + 5.0, y + 5.0), 5_600);
    w.run(7_000);
    assert_eq!(w.shown(), None, "the outer one's enter came long ago");
}

/// E5-4: a wheel between leaving one tip and entering the next ends the
/// warmth: the next waits the full delay.
#[test]
fn a_wheel_in_between_ends_the_warmth() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.run(500);
    assert_eq!(w.shown(), Some("a"));
    let [x, y, width, _] = w.rect("a");
    w.move_at(Point::new(x + width + 5.0, y + 5.0), 600);
    w.wheel(-3.0, WheelPhase::None, 650);
    w.move_to("b", 700);
    assert_eq!(w.shown(), None, "not warm after a wheel");
    w.run(1_200);
    assert_eq!(w.shown(), Some("b"), "the full delay");
}

/// F-1066: a wheel delivered before the move onto the next tip, in one
/// dispatch, ends the warmth too: the enter's handler sees the wheel's
/// time. A modifier between them keeps their order (the queue hands a
/// span's move on before its wheel sum).
#[test]
fn a_wheel_before_the_move_in_one_dispatch_ends_the_warmth() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.run(500);
    assert_eq!(w.shown(), Some("a"));
    let [x, y, width, _] = w.rect("a");
    w.move_at(Point::new(x + width + 5.0, y + 5.0), 600);
    w.pending.push(Input::Wheel {
        delta: Point::new(0.0, -3.0),
        phase: WheelPhase::None,
        stamp: Stamp::at(w.at(700)),
    });
    w.pending.push(Input::Modifiers {
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(w.at(700)),
    });
    w.move_to("b", 700);
    assert_eq!(w.shown(), None, "not warm after a wheel");
    w.run(1_200);
    assert_eq!(w.shown(), Some("b"), "the full delay");
}

/// F-1065: the window losing key while a tip waits, to one of its own
/// panels, its own sheet or another app, means no tip until the pointer
/// leaves and comes back.
#[test]
fn the_window_losing_key_while_a_tip_waits_means_no_tip() {
    for cause in [
        BlurCause::OwnPanel,
        BlurCause::OwnSheet,
        BlurCause::Elsewhere,
    ] {
        let mut w = Window::new(Scene::Rows);
        w.move_to("a", 0);
        w.blur(cause, 200);
        w.run(500);
        assert_eq!(w.shown(), None, "{cause:?}: its wait ended");
        w.run(2_000);
        assert_eq!(w.shown(), None, "{cause:?}: while the pointer rests");
        w.move_off(2_100);
        w.move_to("a", 2_200);
        w.run(2_699);
        assert_eq!(w.shown(), None, "{cause:?}");
        w.run(2_700);
        assert_eq!(w.shown(), Some("a"), "{cause:?}: back, the full delay");
    }
}

/// F-1065: a blur in the enter's own dispatch, after it, ends the wait (a
/// blur of the enter's clock sample counts); and a wheel after a blur
/// does not start the ended wait again (the blur is read first), though
/// macOS scrolls a background window under the pointer.
#[test]
fn a_blur_with_the_enter_or_before_a_wheel_ends_the_wait() {
    let mut w = Window::new(Scene::Rows);
    let [x, y, width, height] = w.rect("a");
    w.at = Point::new(x + width / 2.0, y + height / 2.0);
    w.pending.push(Input::Move {
        at: w.at,
        stamp: Stamp::at(w.at(0)),
    });
    w.blur(BlurCause::Elsewhere, 0);
    w.run(600);
    assert_eq!(w.shown(), None, "the enter, then the blur, one dispatch");
    w.run(2_000);
    assert_eq!(w.shown(), None);

    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.blur(BlurCause::Elsewhere, 200);
    w.wheel(-3.0, WheelPhase::None, 300);
    w.run(1_000);
    assert_eq!(w.shown(), None, "a wheel after the blur");
}

/// F-1066: a deadline the dispatch fires before a later input sees a
/// wheel handled earlier in it: the wheel's stamp before the tip's
/// deadline, a modifier's after it, one dispatch. The wait starts again
/// from the wheel's dispatch, and the tip shows a full delay later.
#[test]
fn a_deadline_between_a_wheel_and_a_later_input_of_one_dispatch_sees_the_wheel() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.pending.push(Input::Wheel {
        delta: Point::new(0.0, -3.0),
        phase: WheelPhase::None,
        stamp: Stamp::at(w.at(400)),
    });
    w.pending.push(Input::Modifiers {
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(w.at(600)),
    });
    w.run(600);
    assert_eq!(w.shown(), None, "the wait started again");
    assert_eq!(w.phases.next_deadline(), Some(w.at(1_100)));
    w.run(1_100);
    assert_eq!(w.shown(), Some("a"), "a full delay after the wheel");
}

/// F-1085: a tip waiting as the app resigns active never opens, its
/// deadline disarmed; back active, the resting pointer shows nothing until
/// it leaves and comes back, and then the full delay.
#[test]
fn a_tip_waiting_as_the_app_resigns_never_opens() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    assert_eq!(w.phases.next_deadline(), Some(w.at(500)), "it waits");
    w.app_active(false, 200);
    assert_eq!(
        w.phases.next_deadline(),
        None,
        "the wait's deadline is gone"
    );
    w.run(500);
    assert_eq!(w.shown(), None, "not at its time");
    w.app_active(true, 1_000);
    w.run(2_000);
    assert_eq!(w.shown(), None, "back active, the pointer resting");
    w.move_off(2_100);
    w.move_to("a", 2_200);
    w.run(2_699);
    assert_eq!(w.shown(), None);
    w.run(2_700);
    assert_eq!(w.shown(), Some("a"), "a new hover, the full delay");
}

/// F-1085: an open tip closes as the app resigns, and the warm-up ends
/// with it: a tip the pointer just left, then the resign, then another
/// tip entered within the warm-up waits the full delay.
#[test]
fn an_open_tip_closes_as_the_app_resigns_and_its_warmth_ends() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.run(500);
    assert_eq!(w.shown(), Some("a"));
    w.app_active(false, 600);
    assert_eq!(w.shown(), None, "the resign closes it");
    w.app_active(true, 700);
    w.run(1_500);
    assert_eq!(w.shown(), None, "and it stays closed back active");

    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.run(500);
    let [x, y, width, _] = w.rect("a");
    w.move_at(Point::new(x + width + 5.0, y + 5.0), 600);
    assert_eq!(w.shown(), None, "left: warm until 900 ms");
    w.app_active(false, 650);
    w.app_active(true, 700);
    w.move_to("b", 750);
    assert_eq!(w.shown(), None, "not warm after a resign");
    w.run(1_250);
    assert_eq!(w.shown(), Some("b"), "the full delay");
}

/// F-1085: while the app is inactive no tip opens and no wait starts,
/// not even a tip with no delay; back active, a new hover shows it.
#[test]
fn while_the_app_is_inactive_no_tip_opens_and_no_wait_starts() {
    let mut w = Window::new(Scene::Rows);
    w.app_active(false, 0);
    w.move_to("a", 100);
    assert_eq!(w.phases.next_deadline(), None, "no wait");
    w.run(2_000);
    assert_eq!(w.shown(), None);

    let mut w = Window::new(Scene::Nested(Duration::ZERO));
    w.app_active(false, 0);
    w.move_to("inner", 100);
    assert_eq!(w.shown(), None, "no tip with no delay");
    assert_eq!(w.take_frames(), 0, "and nothing ran");
    w.app_active(true, 200);
    assert_eq!(w.shown(), None, "back active, the pointer resting");
    w.move_off(300);
    w.move_to("inner", 400);
    assert_eq!(w.shown(), Some("inner"), "a new hover: at once");
}

/// F-1085: a resign the window hears before its tip host first builds
/// holds once the host keeps its value.
#[test]
fn a_resign_before_the_tip_host_builds_holds_for_it() {
    let mut w = Window::opened(Scene::Rows, |lease| TipHost::set_app_active(lease, false));
    w.move_to("a", 100);
    assert_eq!(w.phases.next_deadline(), None, "no wait");
    w.run(2_000);
    assert_eq!(w.shown(), None);
    w.app_active(true, 2_100);
    w.move_off(2_200);
    w.move_to("a", 2_300);
    w.run(4_000);
    assert_eq!(w.shown(), Some("a"), "back active, a new hover's tip");
}

/// F-1085 (the council's same-dispatch case): a tip shown in the dispatch
/// just before the resign, which no frame has declared yet, is never
/// declared: shown by its deadline, fired before the blur that came with
/// the resign, or at once.
#[test]
fn a_tip_shown_in_the_dispatch_before_the_resign_is_never_declared() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.pending.push(Input::Blur {
        stamp: Stamp::at(w.at(500)),
        cause: BlurCause::Elsewhere,
    });
    w.dispatch_then_resign(500);
    assert_eq!(
        w.phases.popups().open,
        0,
        "the deadline's tip, before the blur"
    );
    w.run(1_000);
    assert_eq!(w.phases.popups().open, 0);

    let mut w = Window::new(Scene::Nested(Duration::ZERO));
    let [x, y, width, height] = w.rect("inner");
    w.at = Point::new(x + width / 2.0, y + height / 2.0);
    w.pending.push(Input::Move {
        at: w.at,
        stamp: Stamp::at(w.at(100)),
    });
    w.dispatch_then_resign(100);
    assert_eq!(w.phases.popups().open, 0, "a tip shown at once");
    w.run(1_000);
    assert_eq!(w.phases.popups().open, 0);
}

/// F-1085: within an active app a window that is not key shows a new
/// hover's tip, as AppKit's do: the full delay, or at once with none.
#[test]
fn a_window_that_is_not_key_in_an_active_app_shows_a_new_hover_s_tip() {
    let mut w = Window::new(Scene::Rows);
    w.blur(BlurCause::Elsewhere, 0);
    w.move_to("a", 100);
    w.run(599);
    assert_eq!(w.shown(), None);
    w.run(600);
    assert_eq!(w.shown(), Some("a"), "the full delay after the enter");

    let mut w = Window::new(Scene::Nested(Duration::ZERO));
    w.blur(BlurCause::OwnPanel, 0);
    w.move_to("inner", 100);
    assert_eq!(w.shown(), Some("inner"), "at once");
}

/// A long tip's card is at most 280 points wide, and its text, wrapped,
/// at most its style's four lines.
#[test]
fn a_long_tip_wraps_at_its_width_and_stops_at_four_lines() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.run(500);
    let [_, _, _, line] = w.phases.rect(w.text()).expect("laid out");
    w.move_off(600);
    w.move_to("long", 2_000);
    w.run(2_500);
    assert_eq!(w.shown(), Some("long"));
    let [_, _, width, _] = w.phases.rect(w.card()).expect("laid out");
    assert!(width <= 280.0 && width > 200.0, "wrapped at 280: {width}");
    let [_, _, _, high] = w.phases.rect(w.text()).expect("laid out");
    assert!(
        (high - 4.0 * line).abs() < 0.5,
        "four lines of {line}: {high}"
    );
}

/// E5-4: an enter a layout caused, soon after a tip closed as the pointer
/// left it, is never warm: it waits the full delay.
#[test]
fn an_enter_a_layout_caused_is_never_warm() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("inner", 0);
    w.run(500);
    assert_eq!(w.shown(), Some("inner"));
    // 60 points right of the inner tip, past the outer one's end.
    let [x, y, width, height] = w.rect("inner");
    w.move_at(Point::new(x + width / 2.0 + 60.0, y + height / 2.0), 600);
    assert_eq!(w.shown(), None, "leaving closes it");
    // The row moves 60 points right under the resting pointer: the inner
    // tip comes back under it, 50 ms after its tooltip closed.
    w.shift(60.0, 650);
    assert_eq!(w.shown(), None, "never warm");
    w.run(1_149);
    assert_eq!(w.shown(), None);
    w.run(1_150);
    assert_eq!(w.shown(), Some("inner"), "the full delay");
}

/// A delay past the clock's end shows nothing and leaves nothing armed,
/// also when it replaces an outer tip's wait: no wake with nothing to do.
#[test]
fn a_delay_past_the_clocks_end_shows_nothing_and_arms_nothing() {
    let mut w = Window::new(Scene::Nested(Duration::MAX));
    w.move_to("inner", 0);
    assert_eq!(w.phases.next_deadline(), None, "nothing armed");
    w.move_off(100);
    let [x, y, _, h] = w.rect("outer");
    w.move_at(Point::new(x + 5.0, y + h / 2.0), 1_000);
    assert_eq!(
        w.phases.next_deadline(),
        Some(w.at(1_500)),
        "the outer tip waits"
    );
    w.move_to("inner", 1_100);
    assert_eq!(
        w.phases.next_deadline(),
        None,
        "the inner tip's enter replaced that wait, and left it unarmed"
    );
    w.run(1_500);
    w.run(100_000);
    assert_eq!(w.shown(), None, "never shown");
    assert_eq!(w.take_frames(), 0, "and nothing ran");
}

/// A sheet takes the hover from a resting pointer whose tooltip a press
/// closed; when it closes, the tip enters again by the re-test, not by a
/// move, and its tooltip comes back after a fresh full wait, the pointer
/// still (ruled 2026-12-16: never at once, never kept closed).
#[test]
fn a_pop_up_closing_over_a_resting_pointer_starts_a_fresh_wait() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.run(500);
    assert_eq!(w.shown(), Some("a"));
    w.button(true, 600);
    w.button(false, 650);
    assert_eq!(w.shown(), None, "the press closes it");
    let a = w.node("a");
    assert!(w.phases.hovered().any(|node| node == a), "on the tip");
    w.sheet(true, 700);
    assert_eq!(w.phases.popups().open, 1, "the sheet alone");
    assert!(
        !w.phases.hovered().any(|node| node == a),
        "the sheet took the hover"
    );
    w.run(1_500);
    assert_eq!(w.phases.popups().open, 1, "no tooltip under the sheet");
    w.sheet(false, 2_000);
    assert_eq!(w.phases.popups().open, 0, "not at once");
    assert_eq!(
        w.phases.next_deadline(),
        Some(w.at(2_500)),
        "a fresh wait from the close"
    );
    w.run(2_499);
    assert_eq!(w.shown(), None);
    w.run(2_500);
    assert_eq!(
        w.shown(),
        Some("a"),
        "back after the full wait, the pointer still"
    );
}

/// M9a and E5-5: a list scrolling under a resting pointer mounts no
/// tooltip while it scrolls, allocates nothing and keeps one deadline;
/// after the wheel rests, one tip shows 500 ms after the last wheel. Also
/// for rows whose tips have no delay: an enter the scroll caused waits.
#[test]
fn a_list_scrolling_under_a_resting_pointer_shows_no_tip_until_it_rests() {
    for delay in [TIP_DELAY, Duration::ZERO] {
        scroll_rests(delay);
    }
}

fn scroll_rests(delay: Duration) {
    let mut w = Window::new(Scene::List(delay));
    w.move_at(Point::new(100.0, 50.0), 0);
    w.wheel(0.0, WheelPhase::Began, 0);
    let mut ms = 0;
    let mut before = None;
    while ms < 3_000 {
        ms += 16;
        // Counted once the scroll's first steps have warmed it.
        if ms == 16 * 20 {
            before = Some(Snapshot::now());
        }
        w.wheel(-7.0, WheelPhase::Changed, ms);
        assert_eq!(w.phases.popups().open, 0, "no tooltip at {ms} ms");
    }
    let allocs = Snapshot::now().since(before.expect("counted")).allocs();
    assert_eq!(allocs, 0, "no allocation while it scrolls");
    let [_, down] = ScrollState::get_offset(&w.phases.lease(), w.scroll);
    assert!(
        down > 1_000.0,
        "the list scrolled under the pointer: {down}"
    );
    assert_eq!(w.phases.deadlines_full(), 0, "never refused a deadline");
    w.run(ms + 499);
    assert_eq!(w.phases.popups().open, 0, "499 ms after the last wheel");
    w.run(ms + 500);
    assert_eq!(w.phases.popups().open, 1, "one tip after it rests");
}

/// E5-6: no deadline fires while the window is covered; after the show
/// the tip the pointer is on shows, the one it left under the cover never
/// does, and none shows once the pointer has left the window.
#[test]
fn covered_while_waiting_shows_only_where_the_pointer_is() {
    let mut w = Window::new(Scene::Rows);
    w.move_to("a", 0);
    w.phases.set_occluded(true);
    // Under the cover the pointer goes on to b and rests there.
    w.move_to("b", 100);
    w.run(1_000);
    assert_eq!(w.shown(), None, "no deadline fires while covered");
    w.phases.set_occluded(false);
    w.run(1_100);
    assert_eq!(w.shown(), Some("b"), "after the show, the tip it is on");
    w.move_off(1_200);
    w.move_to("c", 2_000);
    w.phases.set_occluded(true);
    let stamp = Stamp::at(w.at(2_100));
    w.pending.push(Input::Leave { stamp });
    w.run(2_100);
    w.phases.set_occluded(false);
    w.run(3_000);
    assert_eq!(w.shown(), None, "the pointer left the window");
}

/// The rectangles of a row's three controls and of the row.
fn laid(tips: bool, tight: bool) -> Vec<[f32; 4]> {
    let w = Window::new(Scene::Layout { tips, tight });
    ["l1", "l2", "l3", "row"]
        .iter()
        .map(|name| w.rect(name))
        .collect()
}

/// E5-7: a row of controls has the same rectangles with and without tips,
/// with a flexed one: aligned on their baselines (so a tip hands on its
/// control's: the three are of three heights), and stretched tight across.
#[test]
fn a_tip_changes_no_rectangle_and_no_baseline() {
    for tight in [false, true] {
        let (with, without) = (laid(true, tight), laid(false, tight));
        assert_eq!(with, without, "tight {tight}");
        assert!(
            without[1][2] > 40.0,
            "the flexed one takes the rest: {without:?}"
        );
        if tight {
            assert!(
                without.iter().take(3).all(|rect| rect[3] == 30.0),
                "stretched: {without:?}"
            );
        } else {
            assert_ne!(
                without[0][1], without[1][1],
                "on their baselines: {without:?}"
            );
        }
    }
}

/// A hovered tip on a plain Root that unmounts in the same walk as the
/// window's host hears its gone `Leave` with no host to find, and closes
/// nothing (a debug build does not stop on the mounted-host check); a host
/// mounted again shows tips as before.
#[test]
fn a_tip_gone_with_its_host_on_a_plain_root_leaves_quietly() {
    let mut w = Window::new(Scene::Plain);
    w.move_to("a", 0);
    w.run(600);
    assert_eq!(w.shown(), Some("a"), "the page's own host shows it");
    w.hide(true, 700);
    w.move_off(800);
    assert_eq!(w.phases.popups().open, 0, "its tooltip went with it");
    w.hide(false, 900);
    w.move_to("a", 1_000);
    w.run(1_600);
    assert_eq!(w.shown(), Some("a"), "a host mounted again shows it");
}
