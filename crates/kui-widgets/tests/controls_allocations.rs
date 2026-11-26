//! Zero-allocation steady-frame & warm-switch tests for W1a-2c (text-bearing
//! `Button` and `Toggle`), counted by `kui-counters`' global allocator on this
//! thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` is counted as 1 allocation,
//! and the cold first frame allocates `> 0`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::layout::Flex;
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, PAINT, PLACE, Phases, Rd, StateId, TextConfig,
    lane,
};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, ButtonBody, Component, Feel, FeelId, Finish, Palette, PaletteId, Part, Root, Scheme,
    SchemeId, Text, Theme, Themes, Toggle, ToggleBody, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

const SLATE: Scheme = Scheme::DARK_TITANIUM
    .derive("controls alloc slate")
    .with(Token::TextStrong, Srgb::hex(0xf0_f4_f8));

const TEAL: Palette = Palette::PERSIMMON
    .derive("controls alloc teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_KEY: Recipe = Recipe {
    radius: kui_core::paint::CornerRadii::all(4.0),
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
};
static ALT_FEEL: Feel = Feel::RUBBER
    .derive("controls alloc alt")
    .part(Part::Key, &ALT_KEY);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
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
    struct Model {
        clicks: Local<u64>,
        checked: Local<bool>,
        finish: Local<Finish>,
        enabled: Local<bool>,
        shared_label: Local<ByPtr<Arc<str>>>,
    }
}

fn on_btn(cx: &mut ActionCx<'_>, st: StateId<Model>, (): (), (): ()) {
    cx.update(st, |m, marks| m.clicks.edit(marks, |n| *n += 1));
}

fn on_tog(cx: &mut ActionCx<'_>, st: StateId<Model>, (): (), (): ()) {
    cx.update(st, |m, marks| m.checked.edit(marks, |v| *v = !*v));
}

#[derive(PartialEq)]
struct Screen {
    st: Option<StateId<Model>>,
    style: StyleId,
}

impl Component for Screen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = rd.state(st);
        let checked = *rd.local(&m.checked);
        let finish = *rd.local(&m.finish);
        let enabled = *rd.local(&m.enabled);
        let lbl = rd.local(&m.shared_label).share();
        ui.column(Flex::column().gap(10.0), |ui| {
            ui.add(
                Button::labeled(
                    Text::from(lbl.share()),
                    self.style,
                    Action::new(st, (), on_btn),
                )
                .finish(finish)
                .enabled(enabled),
            );
            ui.add(
                Toggle::labeled(checked, lbl, self.style, Action::new(st, (), on_tog))
                    .finish(finish)
                    .enabled(enabled),
            );
        });
    }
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

fn key(named: NamedKey, pressed: bool) -> Input {
    Input::Key {
        key: Key::Named(named),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        stamp: Stamp::at(Instant::now()),
    }
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("rect");
    let (mut origin_x, mut origin_y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("rect");
        origin_x += rect[0];
        origin_y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    Point::new(origin_x + 0.5 * width, origin_y + 0.5 * height)
}

fn find_body<B: Body>(phases: &Phases) -> NodeId {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            return node;
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    panic!("body not found")
}

struct Rig {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Model>,
    themes: Themes,
    slate: SchemeId,
    teal: PaletteId,
    alt: FeelId,
    lbl_a: ByPtr<Arc<str>>,
    lbl_b: ByPtr<Arc<str>>,
}

impl Rig {
    fn new() -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
        let cfg = Config {
            nodes: 128,
            rows: 32,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), declared));
        let mut phases = Phases::new(cfg, || {}, Root::new(Screen { st: None, style }));
        phases.set_viewport(320, 200, 2.0);
        let lbl_a = ByPtr::new(Arc::<str>::from("Submit"));
        let lbl_b = ByPtr::new(Arc::<str>::from("Cancel"));
        let (st, themes, slate, teal, alt) = {
            let mut lease = phases.lease();
            let themes = THEME.install(&mut lease);
            assert!(Root::<Screen>::set_look(&mut lease, themes.look()));
            let slate = themes.add_scheme(&mut lease, SLATE);
            let teal = themes.add_palette(&mut lease, TEAL);
            let alt = themes.add_feel(&mut lease, &ALT_FEEL);
            let st = lease.insert_state(|cx| Model {
                clicks: cx.local(0),
                checked: cx.local(false),
                finish: cx.local(Finish::Neutral),
                enabled: cx.local(true),
                shared_label: cx.local(lbl_a.share()),
            });
            let root = lease.root();
            lease.body_mut::<Root<Screen>>(root).unwrap().component.st = Some(st);
            (st, themes, slate, teal, alt)
        };
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            st,
            themes,
            slate,
            teal,
            alt,
            lbl_a,
            lbl_b,
        }
    }

    fn frame(&mut self, full: bool) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame(full, &mut self.delta);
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

    fn warm_up(&mut self, btn_pt: Point, tog_pt: Point, away: Point) {
        for _ in 0..2 {
            self.send(&[move_to(btn_pt), down(btn_pt), up(btn_pt)]);
            self.send(&[move_to(tog_pt), down(tog_pt), up(tog_pt)]);
            self.send(&[move_to(away)]);
            self.send(&[key(NamedKey::Tab, true), key(NamedKey::Tab, false)]);
            self.send(&[key(NamedKey::Space, true), key(NamedKey::Space, false)]);
            self.send(&[key(NamedKey::Tab, true), key(NamedKey::Tab, false)]);
            self.send(&[key(NamedKey::Enter, true), key(NamedKey::Enter, false)]);
            let b = self.lbl_b.share();
            self.phases.lease().update(self.st, |m, marks| {
                m.shared_label.set(marks, b);
                m.finish.set(marks, Finish::Primary);
            });
            self.frame(false);
            self.phases.lease().update(self.st, |m, marks| {
                m.enabled.set(marks, false);
            });
            self.frame(false);
            let a = self.lbl_a.share();
            self.phases.lease().update(self.st, |m, marks| {
                m.shared_label.set(marks, a);
                m.finish.set(marks, Finish::Neutral);
                m.enabled.set(marks, true);
                m.checked.set(marks, false);
            });
            self.frame(false);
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
        }
    }
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

type InteractionStep = (&'static str, Vec<Input>, bool, Option<NodeId>, u64, bool);

fn warm_interaction_steps(
    btn: NodeId,
    tog: NodeId,
    btn_pt: Point,
    tog_pt: Point,
    away: Point,
) -> [InteractionStep; 12] {
    [
        ("button hover", vec![move_to(btn_pt)], true, None, 0, false),
        (
            "button press",
            vec![down(btn_pt)],
            true,
            Some(btn),
            0,
            false,
        ),
        (
            "button release",
            vec![up(btn_pt)],
            true,
            Some(btn),
            1,
            false,
        ),
        (
            "toggle click on",
            vec![move_to(tog_pt), down(tog_pt), up(tog_pt)],
            true,
            Some(tog),
            0,
            true,
        ),
        (
            "checked toggle leave",
            vec![move_to(away)],
            false,
            Some(tog),
            0,
            false,
        ),
        (
            "checked toggle hover",
            vec![move_to(tog_pt)],
            false,
            Some(tog),
            0,
            false,
        ),
        (
            "toggle click off",
            vec![down(tog_pt), up(tog_pt)],
            true,
            Some(tog),
            0,
            true,
        ),
        (
            "tab to button",
            vec![key(NamedKey::Tab, true), key(NamedKey::Tab, false)],
            true,
            Some(btn),
            0,
            false,
        ),
        (
            "space button",
            vec![key(NamedKey::Space, true), key(NamedKey::Space, false)],
            true,
            Some(btn),
            1,
            false,
        ),
        (
            "tab to toggle",
            vec![key(NamedKey::Tab, true), key(NamedKey::Tab, false)],
            true,
            Some(tog),
            0,
            false,
        ),
        (
            "space toggle",
            vec![key(NamedKey::Space, true), key(NamedKey::Space, false)],
            true,
            Some(tog),
            0,
            true,
        ),
        (
            "enter toggle",
            vec![key(NamedKey::Enter, true), key(NamedKey::Enter, false)],
            true,
            Some(tog),
            0,
            true,
        ),
    ]
}

fn assert_warm_interactions_zero_alloc(
    rig: &mut Rig,
    btn: NodeId,
    tog: NodeId,
    btn_pt: Point,
    tog_pt: Point,
    away: Point,
) {
    let read_model = |rig: &mut Rig| -> (u64, bool) {
        let lease = rig.phases.lease();
        let m = lease.state(rig.st).expect("model");
        (*m.clicks.get(&lease), *m.checked.get(&lease))
    };
    let (mut expected_clicks, mut expected_checked) = read_model(rig);
    assert!(!expected_checked, "warm-up ends unchecked");

    // Warm pointer hover/press/click on Button and Toggle + checked-hover 0 Paint
    // + keyboard Tab/Space/Enter on both Button and Toggle (W1a-2c R5).
    for (name, inputs, expect_paint, expect_focus, click_delta, flips_checked) in
        warm_interaction_steps(btn, tog, btn_pt, tog_pt, away)
    {
        let (allocs, v) = allocations(|| rig.send(&inputs));
        assert_eq!(allocs, 0, "{name} allocated");
        if expect_paint {
            assert!(v.lane(PAINT) >= 1, "{name} must repaint");
        } else {
            assert_eq!(
                [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
                [0, 0, 0, 0],
                "{name} must not repaint"
            );
        }
        if let Some(want_focus) = expect_focus {
            assert_eq!(rig.phases.focused(), Some(want_focus), "{name} focus");
        }
        let (clicks, checked) = read_model(rig);
        expected_clicks += click_delta;
        if flips_checked {
            expected_checked = !expected_checked;
        }
        assert_eq!(clicks, expected_clicks, "{name} clicks");
        assert_eq!(checked, expected_checked, "{name} checked");
    }
}

#[test]
fn warm_labeled_button_and_toggle_interactions_and_switches_allocate_nothing() {
    let mut rig = Rig::new();
    let (cold, _) = allocations(|| rig.frame(true));
    assert!(cold > 0, "positive control: cold first frame must allocate");

    let btn = find_body::<ButtonBody<Action<Model, (), ()>>>(&rig.phases);
    let tog = find_body::<ToggleBody<Action<Model, (), ()>>>(&rig.phases);
    let btn_pt = center_of(&rig.phases, btn);
    let tog_pt = center_of(&rig.phases, tog);
    let away = Point::new(300.0, 190.0);

    rig.warm_up(btn_pt, tog_pt, away);
    assert_warm_interactions_zero_alloc(&mut rig, btn, tog, btn_pt, tog_pt, away);

    // Warm shared Text prop swap + finish + enabled rebinds: 0 allocs.
    let next_lbl = rig.lbl_b.share();
    let (allocs, _) = allocations(|| {
        rig.phases.lease().update(rig.st, |m, marks| {
            m.shared_label.set(marks, next_lbl);
            m.finish.set(marks, Finish::Primary);
        });
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm prop rebind allocated");

    // Warm scheme, palette, and feel switches: 0 allocs.
    let (allocs, v) = allocations(|| {
        rig.themes.set_scheme(&mut rig.phases.lease(), rig.slate);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm scheme switch allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );

    let (allocs, v) = allocations(|| {
        rig.themes.set_palette(&mut rig.phases.lease(), rig.teal);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm palette switch allocated");
    assert_eq!(
        [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)],
        [0, 0, 0, 0]
    );

    let (allocs, v) = allocations(|| {
        rig.themes.set_feel(&mut rig.phases.lease(), rig.alt);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm feel switch allocated");
    assert!(v.lane(PAINT) >= 2);

    let stats = rig.phases.paint_stats();
    assert_eq!(stats.over_reserve, 0);
    assert_eq!(stats.chunk_moves, 0);
}
