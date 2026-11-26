//! Zero-allocation steady-frame scroll & interaction proof for `W2a`
//! (`Scroll` containing 1,000 `Label`s + `Button` + `Toggle`), counted by
//! `kui-counters`' global allocator on this thread.
//!
//! Positive controls:
//! - A planted `Box::new(7_u64)` is counted as 1 allocation.
//! - The cold first frame mounting 1,000 labels + controls allocates `> 0`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Flex, Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId,
    TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, Component, Elevation, Feel, FeelId, Finish, Label, Palette, PaletteId, Part, Root,
    Scheme, SchemeId, Scroll, ScrollBarBody, ScrollPortBody, ScrollState, Theme, Themes, Toggle,
    Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const LABELS: usize = 1_000;
const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

const SLATE: Scheme = Scheme::DARK_TITANIUM
    .derive("scroll alloc slate")
    .with(Token::Bay, Srgb::hex(0x13_17_1e));

const TEAL: Palette = Palette::PERSIMMON
    .derive("scroll alloc teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_BAY: Recipe = Recipe {
    radius: kui_core::paint::CornerRadii::all(10.0),
    ..*Feel::RUBBER.recipe(Part::Bay, Finish::Neutral)
};
static ALT_FEEL: Feel = Feel::RUBBER
    .derive("scroll alloc alt")
    .part(Part::Bay, &ALT_BAY);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 2 << 20,
    segments: 2_048,
    runs: 4_096,
    edits: 2_048,
    ids: 4_096,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

kui_core::state! {
    struct AppState {
        clicks: Local<u64>,
        checked: Local<bool>,
        viewport_h: Local<f32>,
    }
}

fn on_btn(cx: &mut ActionCx<'_>, st: StateId<AppState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.clicks.edit(marks, |n| *n += 1));
}

fn on_tog(cx: &mut ActionCx<'_>, st: StateId<AppState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.checked.edit(marks, |v| *v = !*v));
}

#[derive(PartialEq)]
struct ThousandRowScreen {
    scroll: Option<StateId<ScrollState>>,
    app: Option<StateId<AppState>>,
    style: StyleId,
    scrollbar: bool,
}

impl Component for ThousandRowScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll");
        let app = self.app.expect("app");
        let app_ref = rd.state(app);
        let checked = *rd.local(&app_ref.checked);
        let viewport_h = *rd.local(&app_ref.viewport_h);
        ui.sized(SizedBox::fixed(Size::new(280.0, viewport_h)), |ui| {
            ui.scroll(
                Scroll::new(scroll)
                    .chassis(Elevation::Bay)
                    .scrollbar(self.scrollbar),
                |ui| {
                    ui.column(Flex::column(), |ui| {
                        ui.row(Flex::row().gap(8.0), |ui| {
                            ui.add(Button::labeled(
                                "Submit",
                                self.style,
                                Action::new(app, (), on_btn),
                            ));
                            ui.add(Toggle::labeled(
                                checked,
                                "Armed",
                                self.style,
                                Action::new(app, (), on_tog),
                            ));
                        });
                        for idx in 0..LABELS {
                            let text = if idx % 2 == 0 {
                                "Even scroll row"
                            } else {
                                "Odd scroll row"
                            };
                            ui.key(idx as u64).add(Label::text(text, self.style));
                        }
                    });
                },
            );
        });
    }
}

fn find_node<B: Body>(phases: &Phases) -> NodeId {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            return node;
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    panic!("body not mounted")
}

fn move_to(at: Point) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(Instant::now()),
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

fn wheel(dy: f32, phase: WheelPhase) -> Input {
    Input::Wheel {
        delta: Point::new(0.0, dy),
        phase,
        stamp: Stamp::at(Instant::now()),
    }
}

struct Rig {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    scroll: StateId<ScrollState>,
    app: StateId<AppState>,
    themes: Themes,
    slate: SchemeId,
    teal: PaletteId,
    alt: FeelId,
}

impl Rig {
    fn new(scrollbar: bool) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
        let cfg = Config {
            nodes: 2_048,
            rows: 128,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), declared));
        let mut phases = Phases::new(
            cfg,
            || {},
            Root::new(ThousandRowScreen {
                scroll: None,
                app: None,
                style,
                scrollbar,
            }),
        );
        phases.set_viewport(640, 560, 2.0);
        let (scroll, app, themes, slate, teal, alt) = {
            let mut lease = phases.lease();
            let themes = THEME.install(&mut lease);
            assert!(Root::<ThousandRowScreen>::set_look(
                &mut lease,
                themes.look()
            ));
            let slate = themes.add_scheme(&mut lease, SLATE);
            let teal = themes.add_palette(&mut lease, TEAL);
            let alt = themes.add_feel(&mut lease, &ALT_FEEL);
            let scroll = lease.insert_state(ScrollState::new);
            let app = lease.insert_state(|cx| AppState {
                clicks: cx.local(0),
                checked: cx.local(false),
                viewport_h: cx.local(200.0),
            });
            let root = lease.root();
            let comp = &mut lease
                .body_mut::<Root<ThousandRowScreen>>(root)
                .unwrap()
                .component;
            comp.scroll = Some(scroll);
            comp.app = Some(app);
            (scroll, app, themes, slate, teal, alt)
        };
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            scroll,
            app,
            themes,
            slate,
            teal,
            alt,
        }
    }

    fn frame(&mut self, full: bool) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        let frame = self.phases.frame(full, &mut self.delta);
        assert_eq!(frame.deferred, 0, "scroll frame must defer nothing");
        self.phases.rehover(Instant::now());
        self.phases.visits().since(before)
    }

    fn send(&mut self, inputs: &[Input]) -> Visits {
        for &inp in inputs {
            self.pending.push(inp);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame(false)
    }

    fn warm_up(&mut self) {
        let inside = Point::new(40.0, 15.0);
        let away = Point::new(200.0, 100.0);
        for _ in 0..2 {
            self.send(&[move_to(inside), down(inside), up(inside)]);
            self.send(&[move_to(away), wheel(-40.0, WheelPhase::None)]);
            self.send(&[
                wheel(0.0, WheelPhase::Began),
                wheel(-12.3, WheelPhase::Changed),
                wheel(0.0, WheelPhase::Ended),
                wheel(-5.2, WheelPhase::MomentumBegan),
                wheel(-1.1, WheelPhase::Momentum),
                wheel(0.0, WheelPhase::MomentumEnded),
            ]);
            self.send(&[wheel(500.0, WheelPhase::None)]);
            self.themes.set_scheme(&mut self.phases.lease(), self.slate);
            self.frame(false);
            self.themes
                .set_scheme(&mut self.phases.lease(), SchemeId::INSTALLED);
            self.frame(false);
            self.themes.set_palette(&mut self.phases.lease(), self.teal);
            self.frame(false);
            self.themes
                .set_palette(&mut self.phases.lease(), PaletteId::INSTALLED);
            self.frame(false);
            self.themes.set_feel(&mut self.phases.lease(), self.alt);
            self.frame(false);
            self.themes
                .set_feel(&mut self.phases.lease(), FeelId::INSTALLED);
            self.frame(false);
            self.phases
                .lease()
                .update(self.app, |m, marks| m.viewport_h.set(marks, 180.0));
            self.frame(false);
            self.phases
                .lease()
                .update(self.app, |m, marks| m.viewport_h.set(marks, 200.0));
            self.frame(false);
        }
    }
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn steady_1k_label_scroll_rehover_and_theme_switches_allocate_nothing() {
    let mut rig = Rig::new(false);
    let (cold, _) = allocations(|| rig.frame(true));
    assert!(
        cold > 0,
        "positive control: cold mount of 1k labels allocates"
    );
    rig.warm_up();

    let inside = Point::new(40.0, 15.0);
    let mid = Point::new(140.0, 100.0);

    // Warm pointer hover & click on Button inside Scroll: 0 allocs.
    let (allocs, _) = allocations(|| rig.send(&[move_to(inside), down(inside), up(inside)]));
    assert_eq!(allocs, 0, "scrolled button click allocated");

    // Move pointer off the button into the label list first, then measure the
    // wheel scroll step alone: 0 allocs, [0, 0, 0, 0, 1] lanes, 0 segments, 1 RowWrite!
    rig.send(&[move_to(mid)]);
    let (allocs, v) = allocations(|| rig.send(&[wheel(-45.5, WheelPhase::None)]));
    assert_eq!(allocs, 0, "discrete wheel scroll allocated");
    assert_eq!(
        [
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PAINT),
            v.lane(PROPS),
        ],
        [0, 0, 0, 0, 1]
    );
    assert!(rig.delta.segments().is_empty());
    assert_eq!(rig.delta.rows().len(), 1);

    // Warm trackpad gesture + momentum + sub-pixel step: 0 allocs on every step!
    for (name, inputs) in [
        ("trackpad began", vec![wheel(0.0, WheelPhase::Began)]),
        ("trackpad changed", vec![wheel(-18.25, WheelPhase::Changed)]),
        ("trackpad subpx", vec![wheel(-0.05, WheelPhase::Changed)]),
        ("trackpad ended", vec![wheel(0.0, WheelPhase::Ended)]),
        (
            "momentum began",
            vec![wheel(-8.4, WheelPhase::MomentumBegan)],
        ),
        ("momentum update", vec![wheel(-3.2, WheelPhase::Momentum)]),
        ("momentum end", vec![wheel(0.0, WheelPhase::MomentumEnded)]),
    ] {
        let (allocs, _) = allocations(|| rig.send(&inputs));
        assert_eq!(allocs, 0, "{name} allocated");
        assert!(rig.delta.segments().is_empty(), "{name} wrote segments");
    }

    // Programmatic ScrollState::set_offset: 0 allocs, [0, 0, 0, 0, 1], 1 RowWrite.
    let (allocs, v) = allocations(|| {
        ScrollState::set_offset(&mut rig.phases.lease(), rig.scroll, 0.0, 210.4);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "ScrollState::set_offset allocated");
    assert_eq!(
        [
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PAINT),
            v.lane(PROPS),
        ],
        [0, 0, 0, 0, 1]
    );
    assert!(rig.delta.segments().is_empty());
    assert_eq!(rig.delta.rows().len(), 1);

    // Warm scheme, palette, and feel switches: 0 allocs.
    let (allocs, _) = allocations(|| {
        rig.themes.set_scheme(&mut rig.phases.lease(), rig.slate);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm scheme switch allocated");
    let (allocs, _) = allocations(|| {
        rig.themes.set_palette(&mut rig.phases.lease(), rig.teal);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm palette switch allocated");
    let (allocs, _) = allocations(|| {
        rig.themes.set_feel(&mut rig.phases.lease(), rig.alt);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm feel switch allocated");

    // Warm resize frame (Place queues ScrollState::extent -> Props rewrites row):
    // 0 heap allocations once the typed Place queue is warm!
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.app, |m, marks| m.viewport_h.set(marks, 160.0));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm scroll viewport resize allocated");
    assert_eq!(v.lane(PROPS), 1, "warm resize ran Scroll Props");
    assert_eq!(rig.delta.rows().len(), 1, "warm resize emitted 1 RowWrite");

    assert_eq!(rig.phases.paint_stats().over_reserve, 0);
    assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
}

#[test]
fn scroll_frame_with_scrollbar_is_two_row_writes() {
    let mut rig = Rig::new(true);
    let (cold, _) = allocations(|| rig.frame(true));
    assert!(
        cold > 0,
        "positive control: cold mount of 1k labels + scrollbar allocates"
    );
    rig.warm_up();

    let port_node = find_node::<ScrollPortBody>(&rig.phases);
    let bar_node = find_node::<ScrollBarBody>(&rig.phases);
    let port_row = rig
        .phases
        .nodes()
        .node(port_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let bar_row_y = rig
        .phases
        .nodes()
        .node(bar_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();

    let mid = Point::new(140.0, 100.0);
    rig.send(&[move_to(mid)]);

    // One wheel step with foreground scrollbar: 0 Build, 0 Measure, 0 Place,
    // 0 Paint, 2 Props (ScrollPort + ScrollBar), 2 RowWrites, 0 record bytes,
    // and 0 heap allocations!
    let (allocs, v) = allocations(|| rig.send(&[wheel(-45.5, WheelPhase::None)]));
    assert_eq!(allocs, 0, "wheel scroll with scrollbar allocated");
    assert_eq!(
        [
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PAINT),
            v.lane(PROPS),
        ],
        [0, 0, 0, 0, 2]
    );
    assert!(
        rig.delta.segments().is_empty(),
        "scrollbar scroll must upload 0 segment/record bytes"
    );
    assert_eq!(
        rig.delta.rows().len(),
        2,
        "single-axis scrollbar scroll emits exactly 2 RowWrites"
    );
    let row_ids: Vec<_> = rig.delta.rows().iter().map(|w| w.id).collect();
    assert!(row_ids.contains(&port_row));
    assert!(row_ids.contains(&bar_row_y));

    // Trackpad gesture + momentum + sub-pixel step: 0 allocs, 0 segments, 2 RowWrites!
    for (name, inputs) in [
        ("trackpad changed", vec![wheel(-18.25, WheelPhase::Changed)]),
        ("trackpad subpx", vec![wheel(-0.05, WheelPhase::Changed)]),
        ("momentum update", vec![wheel(-3.2, WheelPhase::Momentum)]),
    ] {
        let (allocs, v_step) = allocations(|| rig.send(&inputs));
        assert_eq!(allocs, 0, "{name} with scrollbar allocated");
        assert_eq!(v_step.lane(PAINT), 0, "{name} painted");
        assert_eq!(v_step.lane(PROPS), 2, "{name} props");
        assert!(rig.delta.segments().is_empty(), "{name} wrote segments");
        assert_eq!(rig.delta.rows().len(), 2, "{name} row writes");
    }

    // Programmatic set_offset: 0 allocs, [0, 0, 0, 0, 2], 0 segments, 2 RowWrites.
    let (allocs, v_set) = allocations(|| {
        ScrollState::set_offset(&mut rig.phases.lease(), rig.scroll, 0.0, 210.4);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "set_offset with scrollbar allocated");
    assert_eq!(
        [
            v_set.lane(BUILD),
            v_set.lane(MEASURE),
            v_set.lane(PLACE),
            v_set.lane(PAINT),
            v_set.lane(PROPS),
        ],
        [0, 0, 0, 0, 2]
    );
    assert!(rig.delta.segments().is_empty());
    assert_eq!(rig.delta.rows().len(), 2);

    // Warm viewport resize with scrollbar: 0 allocs, 1 Paint (ScrollBar only), 2 Props.
    let (allocs, v_resize) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.app, |m, marks| m.viewport_h.set(marks, 160.0));
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm viewport resize with scrollbar allocated");
    assert_eq!(v_resize.lane(PROPS), 2);
    assert_eq!(rig.delta.rows().len(), 2);

    assert_eq!(rig.phases.paint_stats().over_reserve, 0);
    assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
}
