//! Zero-allocation steady-frame tests for `W3a` (`TextField`), counted by
//! `kui-counters`' global allocator on this thread.
//!
//! Positive controls:
//! - a planted `Box::new(7_u64)` is counted as 1 allocation;
//! - the cold first frame allocates `> 0`.
//!
//! Steady-frame floor:
//! - `0` allocations on warm caret moves, selection changes, Cmd-A, pointer
//!   click/drag selection, Tab focus moves, horizontal auto-scroll on long
//!   text, typing/Backspace into pre-reserved `FieldState::with_capacity` on
//!   already-shaped strings, warm viewport resize, and warm scheme/palette/feel
//!   switches;
//! - a warm menu Paste with no line break into the focused field `0` (its
//!   text comes in the pending arena), one with line breaks `1` (kui-text's
//!   copy with the breaks as spaces), and a Cut or a Copy `1`, the
//!   clipboard's copy of its text, with a planted allocation in a Paste's
//!   count as its control;
//! - typing a brand-new unseen string reports its allocation count and adds
//!   `0` allocations beyond a twin bare `TextEngine::shape` miss on the same
//!   string, with `Pending::growths() == 0`, `over_reserve == 0`, and
//!   `chunk_moves == 0`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::input::{
    Button as Pointer, Command, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{EdgeInsets, Flex};
use kui_core::node::NodeId;
use kui_core::phase::{
    BUILD, Body, Config, Lens, MEASURE, PAINT, PLACE, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Component, Feel, FeelId, FieldState, Finish, Palette, PaletteId, Part, Scheme, SchemeId,
    TextField, TextFieldBody, Theme, Themes, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("field alloc slate")
    .with(Token::TextStrong, Srgb::hex(0xf0_f4_f8));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("field alloc teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_BAY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(4.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::Bay, Finish::Neutral)
};

static ALT_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("field alloc alt")
    .part(Part::Bay, &ALT_BAY);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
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
    struct FormAllocState {
        a: FieldState,
        b: FieldState,
    }
}

#[derive(PartialEq)]
struct AllocScreen {
    st: Option<StateId<FormAllocState>>,
    style: StyleId,
}

impl Component for AllocScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        ui.padding(EdgeInsets::all(12.0), |ui| {
            ui.column(Flex::column().gap(10.0), |ui| {
                ui.add(
                    TextField::of(FormAllocState::a(st), self.style)
                        .placeholder("Field A")
                        .width(140.0),
                );
                ui.add(
                    TextField::of(FormAllocState::b(st), self.style)
                        .placeholder("Field B")
                        .width(140.0),
                );
            });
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

fn key(named: NamedKey, modifiers: Modifiers, pressed: bool) -> Input {
    Input::Key {
        key: Key::Named(named),
        scancode: None,
        pressed,
        repeat: false,
        modifiers,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("rect");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("rect");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [x, y, x + width, y + height]
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

struct Rig {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<FormAllocState>,
    themes: Themes,
    slate: SchemeId,
    teal: PaletteId,
    alt: FeelId,
}

impl Rig {
    fn new() -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(
            &TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let cfg = Config {
            nodes: 128,
            rows: 32,
            ..Config::default()
        }
        .with_text(TextConfig::new(library(), declared));
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(320, 180, 2.0);
        let (st, themes, slate, teal, alt) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let slate = themes.add_scheme(&mut lease, SLATE);
            let teal = themes.add_palette(&mut lease, TEAL);
            let alt = themes.add_feel(&mut lease, &ALT_FEEL);
            let st = lease.insert_state(|cx| FormAllocState {
                a: FieldState::with_capacity(cx, 128),
                b: FieldState::with_capacity(cx, 128),
            });
            lease.update(st, |m, marks| {
                let _ =
                    m.a.set_text(marks, "Order-0123456789-ABCDEFGHIJKLMN-OPQRSTUVWXYZ");
            });
            (st, themes, slate, teal, alt)
        };
        let phases = unrooted.root(themes.root(AllocScreen {
            st: Some(st),
            style,
        }));
        Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            st,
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
        assert_eq!(frame.deferred, 0, "TextField must never defer lane marks");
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

    fn type_char(&mut self, ch: char) -> Visits {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let t = self.pending.text(s);
        let inp_d = Input::Key {
            key: Key::Character(ch),
            scancode: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: t,
            command: None,
            stamp: Stamp::at(Instant::now()),
        };
        let inp_u = Input::Key {
            key: Key::Character(ch),
            scancode: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(Instant::now()),
        };
        self.send(&[inp_d, inp_u])
    }
    fn warm_up(&mut self, left_a: Point, right_a: Point, mid_b: Point, away: Point) {
        for _ in 0..2 {
            self.send(&[move_to(left_a), down(left_a), move_to(right_a), up(right_a)]);
            self.send(&[
                key(NamedKey::End, Modifiers::NONE, true),
                key(NamedKey::End, Modifiers::NONE, false),
            ]);
            self.send(&[
                key(NamedKey::Backspace, Modifiers::NONE, true),
                key(NamedKey::Backspace, Modifiers::NONE, false),
            ]);
            self.type_char('Z');
            self.send(&[
                key(NamedKey::Home, Modifiers::NONE, true),
                key(NamedKey::Home, Modifiers::NONE, false),
            ]);
            self.send(&[
                key(NamedKey::ArrowRight, Modifiers::SHIFT, true),
                key(NamedKey::ArrowRight, Modifiers::SHIFT, false),
            ]);
            self.send(&[
                key(NamedKey::Tab, Modifiers::NONE, true),
                key(NamedKey::Tab, Modifiers::NONE, false),
            ]);
            self.send(&[move_to(mid_b), down(mid_b), up(mid_b), move_to(away)]);
            self.send(&[move_to(left_a), down(left_a), up(left_a)]);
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
            self.phases.set_viewport(280, 180, 2.0);
            self.frame(false);
            self.phases.set_viewport(320, 180, 2.0);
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
#[allow(clippy::too_many_lines, reason = "one table of warm interactions")]
fn warm_field_caret_selection_scroll_focus_and_cached_typing_allocate_nothing() {
    let mut rig = Rig::new();
    let (cold, _) = allocations(|| rig.frame(true));
    assert!(cold > 0, "positive control: cold first frame must allocate");

    let fields = nodes_of::<TextFieldBody<Lens<FormAllocState, FieldState>>>(&rig.phases);
    assert_eq!(fields.len(), 2);
    let b_a = bounds_of(&rig.phases, fields[0]);
    let b_b = bounds_of(&rig.phases, fields[1]);
    let left_a = Point::new(b_a[0] + 18.0, 0.5 * (b_a[1] + b_a[3]));
    let right_a = Point::new(b_a[2] - 12.0, 0.5 * (b_a[1] + b_a[3]));
    let mid_b = Point::new(0.5 * (b_b[0] + b_b[2]), 0.5 * (b_b[1] + b_b[3]));
    let away = Point::new(300.0, 170.0);

    rig.warm_up(left_a, right_a, mid_b, away);

    // Measure every warm steady interaction: strictly 0 allocations!
    for (name, inputs) in [
        ("hover field", vec![move_to(left_a)]),
        ("click place caret", vec![down(left_a), up(left_a)]),
        (
            "drag select",
            vec![down(left_a), move_to(right_a), up(right_a)],
        ),
        (
            "end horizontal scroll right",
            vec![
                key(NamedKey::End, Modifiers::NONE, true),
                key(NamedKey::End, Modifiers::NONE, false),
            ],
        ),
        (
            "home horizontal scroll left",
            vec![
                key(NamedKey::Home, Modifiers::NONE, true),
                key(NamedKey::Home, Modifiers::NONE, false),
            ],
        ),
        (
            "word select extend",
            vec![
                key(
                    NamedKey::ArrowRight,
                    Modifiers::ALT | Modifiers::SHIFT,
                    true,
                ),
                key(
                    NamedKey::ArrowRight,
                    Modifiers::ALT | Modifiers::SHIFT,
                    false,
                ),
            ],
        ),
        (
            "select all Cmd-A",
            vec![
                Input::Key {
                    key: Key::Character('a'),
                    scancode: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::SUPER,
                    text: InputText::EMPTY,
                    command: None,
                    stamp: Stamp::at(Instant::now()),
                },
                Input::Key {
                    key: Key::Character('a'),
                    scancode: None,
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::SUPER,
                    text: InputText::EMPTY,
                    command: None,
                    stamp: Stamp::at(Instant::now()),
                },
            ],
        ),
        (
            "menu Select All and Undo",
            [Command::SelectAll, Command::Undo]
                .map(|command| Input::Command {
                    command,
                    text: InputText::EMPTY,
                    stamp: Stamp::at(Instant::now()),
                })
                .to_vec(),
        ),
        (
            "tab focus to field B",
            vec![
                key(NamedKey::Tab, Modifiers::NONE, true),
                key(NamedKey::Tab, Modifiers::NONE, false),
            ],
        ),
        (
            "shift-tab focus back to field A",
            vec![
                key(NamedKey::Tab, Modifiers::SHIFT, true),
                key(NamedKey::Tab, Modifiers::SHIFT, false),
            ],
        ),
        (
            "end before cached edit",
            vec![
                key(NamedKey::End, Modifiers::NONE, true),
                key(NamedKey::End, Modifiers::NONE, false),
            ],
        ),
        (
            "backspace into cached string",
            vec![
                key(NamedKey::Backspace, Modifiers::NONE, true),
                key(NamedKey::Backspace, Modifiers::NONE, false),
            ],
        ),
    ] {
        let (allocs, v) = allocations(|| rig.send(&inputs));
        assert_eq!(allocs, 0, "{name} allocated {allocs}");
        assert_eq!(v.lane(BUILD), 0, "{name} ran Build");
        assert_eq!(v.lane(MEASURE), 0, "{name} ran Measure");
        assert_eq!(v.lane(PLACE), 0, "{name} ran Place");
    }

    // Typing 'Z' back into pre-reserved capacity on already-shaped string: 0 allocations!
    let (allocs_type_cached, v_type) = allocations(|| rig.type_char('Z'));
    assert_eq!(
        allocs_type_cached, 0,
        "typing into pre-reserved capacity on cached shape must allocate 0"
    );
    assert_eq!(
        [
            v_type.lane(BUILD),
            v_type.lane(MEASURE),
            v_type.lane(PLACE),
            v_type.lane(PAINT)
        ],
        [0, 0, 0, 1]
    );

    assert_switches_and_unseen_string(&mut rig);
}

fn assert_switches_and_unseen_string(rig: &mut Rig) {
    // Warm scheme, palette, and feel switches: 0 allocations!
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

    // Warm viewport resize (triggers Place -> placement cell -> Props): 0 allocations!
    let (allocs, v) = allocations(|| {
        rig.phases.set_viewport(280, 180, 2.0);
        rig.frame(false)
    });
    assert_eq!(allocs, 0, "warm viewport resize allocated");
    assert!(v.lane(PLACE) >= 1);

    // Brand-new unseen string: count & report keystroke allocations AND assert
    // 0 extra widget allocations beyond a twin bare `TextEngine::shape` miss on
    // the exact same string!
    let expected_unseen = {
        let lease = rig.phases.lease();
        let mut s = lease.state(rig.st).unwrap().a.text(&lease).to_owned();
        s.push('!');
        s
    };
    let mut twin_declared = DeclaredStyles::new();
    let twin_style = twin_declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let (mut twin_engine, _) = kui_text::TextEngine::prepared(&library(), &twin_declared);
    {
        let lease = rig.phases.lease();
        let prior = lease.state(rig.st).unwrap().a.text(&lease);
        let _ = twin_engine.shape(prior, twin_style, None, 2.0);
    }

    let shapes_before = rig.phases.text().unwrap().shape_invocations();
    let (unseen_field_allocs, v_new) = allocations(|| rig.type_char('!'));
    let shapes_after = rig.phases.text().unwrap().shape_invocations();

    let (twin_shape_allocs, twin_hit) = allocations(|| {
        twin_engine
            .shape(&expected_unseen, twin_style, None, 2.0)
            .is_some()
    });
    assert!(twin_hit);
    let extra_widget_allocs = unseen_field_allocs.saturating_sub(twin_shape_allocs);
    eprintln!(
        "W3a unseen-string keystroke allocations (counted & reported): \
         field={unseen_field_allocs}, twin_shape_miss={twin_shape_allocs}, \
         extra_widget={extra_widget_allocs}"
    );
    assert_eq!(
        unseen_field_allocs, twin_shape_allocs,
        "typing an unseen string must add 0 widget allocations beyond the one TextEngine::shape miss \
         (field={unseen_field_allocs}, twin={twin_shape_allocs})"
    );
    assert_eq!(
        shapes_after - shapes_before,
        1,
        "typing a brand-new unseen string must invoke exactly 1 shape miss"
    );
    assert_eq!(v_new.lane(MEASURE), 0);
    assert_eq!(v_new.lane(PLACE), 0);
    assert_eq!(rig.pending.growths(), 0);
    assert_eq!(rig.phases.paint_stats().over_reserve, 0);
    assert_eq!(rig.phases.paint_stats().chunk_moves, 0);
    {
        let lease = rig.phases.lease();
        assert_eq!(
            lease.state(rig.st).unwrap().a.text(&lease),
            expected_unseen.as_str()
        );
    }
}

/// A menu `command` for the focused field, with `text` (a Paste's) kept in
/// the pending arena, as the window's translation keeps it.
fn menu(rig: &mut Rig, command: Command, text: &str) -> Input {
    Input::Command {
        command,
        text: rig.pending.text(text),
        stamp: Stamp::at(Instant::now()),
    }
}

#[test]
fn a_fields_cut_and_copy_allocate_only_their_text_and_a_paste_nothing() {
    const PASTED: &str = "Order-0123456789";
    let mut rig = Rig::new();
    rig.frame(true);
    let fields = nodes_of::<TextFieldBody<Lens<FormAllocState, FieldState>>>(&rig.phases);
    let b_a = bounds_of(&rig.phases, fields[0]);
    let b_b = bounds_of(&rig.phases, fields[1]);
    let left_a = Point::new(b_a[0] + 18.0, 0.5 * (b_a[1] + b_a[3]));
    let right_a = Point::new(b_a[2] - 12.0, 0.5 * (b_a[1] + b_a[3]));
    let mid_b = Point::new(0.5 * (b_b[0] + b_b[2]), 0.5 * (b_b[1] + b_b[3]));
    rig.warm_up(left_a, right_a, mid_b, Point::new(300.0, 170.0));

    // Select All, Cut; Paste; Select All, Copy: each count with its own
    // frame, and the host's take of the clipboard outside it, as the main
    // thread's is.
    let round = |rig: &mut Rig, plant: bool| {
        let (cut, ()) = allocations(|| {
            let inputs = [
                menu(rig, Command::SelectAll, ""),
                menu(rig, Command::Cut, ""),
            ];
            rig.send(&inputs);
        });
        assert_eq!(rig.phases.take_clipboard().as_deref(), Some(PASTED));
        let (paste, ()) = allocations(|| {
            let paste = menu(rig, Command::Paste, PASTED);
            rig.send(&[paste]);
            if plant {
                drop(std::hint::black_box(Box::new(7_u64)));
            }
        });
        let (copy, ()) = allocations(|| {
            let inputs = [
                menu(rig, Command::SelectAll, ""),
                menu(rig, Command::Copy, ""),
            ];
            rig.send(&inputs);
        });
        assert_eq!(rig.phases.take_clipboard().as_deref(), Some(PASTED));
        [cut, paste, copy]
    };
    let inputs = [
        menu(&mut rig, Command::SelectAll, ""),
        menu(&mut rig, Command::Paste, PASTED),
    ];
    rig.send(&inputs);
    for _ in 0..4 {
        round(&mut rig, false);
    }
    assert_eq!(round(&mut rig, true), [1, 1, 1], "the planted control");
    for _ in 0..16 {
        assert_eq!(round(&mut rig, false), [1, 0, 1], "cut, paste, copy");
    }
    assert_eq!(rig.pending.growths(), 0);
    assert!(!rig.phases.take_beep(), "nothing refused");
    {
        let lease = rig.phases.lease();
        assert_eq!(lease.state(rig.st).unwrap().a.text(&lease), PASTED);
    }
    // With line breaks, the single line's copy with the breaks as spaces
    // (kui-text's `EditBuffer::normalized`): one allocation, warm.
    let broken = |rig: &mut Rig| {
        allocations(|| {
            let inputs = [
                menu(rig, Command::SelectAll, ""),
                menu(rig, Command::Paste, "Order-01\n2345\r\n6789"),
            ];
            rig.send(&inputs);
        })
        .0
    };
    for _ in 0..4 {
        broken(&mut rig);
    }
    for _ in 0..8 {
        assert_eq!(broken(&mut rig), 1, "a paste with line breaks");
    }
    let lease = rig.phases.lease();
    assert_eq!(
        lease.state(rig.st).unwrap().a.text(&lease),
        "Order-01 2345 6789"
    );
}

/// The design's measure of a Paste on the thread that builds frames (open
/// question 11): the longest of 100 steps that each select all and paste
/// 10 kB into the focused field, the dispatch and the frame after it
/// timed apart, each text new, so each is shaped fresh; 100 steps of a
/// 16-byte paste are the control, and 20 of 100 kB and 5 of 1 MB show how
/// the step grows with the paste. The pasteboard is read on the main thread before
/// this, so nothing here waits on it. A measurement, run by hand:
/// `cargo test -p kui-widgets --test field_allocations -- --ignored
/// --nocapture`.
#[test]
#[ignore = "a measurement, run by hand with --ignored --nocapture"]
fn a_10_kb_pastes_longest_step() {
    let mut rig = Rig::new();
    rig.frame(true);
    let fields = nodes_of::<TextFieldBody<Lens<FormAllocState, FieldState>>>(&rig.phases);
    let b_a = bounds_of(&rig.phases, fields[0]);
    let b_b = bounds_of(&rig.phases, fields[1]);
    let left_a = Point::new(b_a[0] + 18.0, 0.5 * (b_a[1] + b_a[3]));
    let right_a = Point::new(b_a[2] - 12.0, 0.5 * (b_a[1] + b_a[3]));
    let mid_b = Point::new(0.5 * (b_b[0] + b_b[2]), 0.5 * (b_b[1] + b_b[3]));
    rig.warm_up(left_a, right_a, mid_b, Point::new(300.0, 170.0));
    let mut report = |name: &str, bytes: usize, count: usize| {
        let texts: Vec<String> = (0..count)
            .map(|i| {
                let mut text = format!("{i:03} ");
                while text.len() < bytes {
                    text.push_str("Order-0123456789 ");
                }
                text.truncate(bytes);
                text
            })
            .collect();
        let (mut dispatches, mut frames) = (Vec::new(), Vec::new());
        let shapes = rig.phases.text().unwrap().shape_invocations();
        for text in &texts {
            let start = Instant::now();
            let inputs = [
                menu(&mut rig, Command::SelectAll, ""),
                menu(&mut rig, Command::Paste, text),
            ];
            for input in inputs {
                rig.pending.push(input);
            }
            rig.phases.dispatch(&mut rig.pending, Instant::now());
            let split = Instant::now();
            rig.frame(false);
            dispatches.push((split - start).as_secs_f64() * 1e6);
            frames.push(split.elapsed().as_secs_f64() * 1e6);
        }
        for (part, mut steps) in [("dispatch", dispatches), ("frame", frames)] {
            let first = steps[0];
            steps.sort_by(f64::total_cmp);
            println!(
                "{name} ({bytes} B pastes), {count} steps' {part}: first {first:.0} us, \
                 median {:.0} us, p90 {:.0} us, longest {:.0} us",
                steps[count / 2],
                steps[count * 9 / 10],
                steps[count - 1],
            );
        }
        println!(
            "{name}: shapes {}, pending arena growths {}",
            rig.phases.text().unwrap().shape_invocations() - shapes,
            rig.pending.growths()
        );
        let lease = rig.phases.lease();
        let pasted = lease.state(rig.st).unwrap().a.text(&lease).len();
        assert_eq!(pasted, bytes, "the last paste is the field's text");
    };
    report("control", 16, 100);
    report("10 kB", 10 << 10, 100);
    report("100 kB", 100 << 10, 20);
    report("1 MB", 1 << 20, 5);
}
