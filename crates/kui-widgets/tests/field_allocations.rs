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
//!   clipboard's shared copy of its text, which the window keeps for a
//!   Paste read before it, with a planted allocation in a Paste's count as
//!   its control;
//! - the clipboard's order: a Paste that saw the window's last write `0`,
//!   one read before it (which pastes the window's kept copy) `0`, and two
//!   writes in one dispatch `2`, each with a planted control;
//! - a paste past a default field's bound (64 KiB, with line breaks) `0`
//!   allocations and `0` shapes: it is refused before it is folded or
//!   copied;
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
use kui_core::layout::EdgeInsets;
use kui_core::node::NodeId;
use kui_core::phase::{
    BUILD, Body, Config, Lens, MEASURE, PAINT, PLACE, Phases, StateId, TextConfig,
};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, REGIONS, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::edit::HistoryLimits;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_types::PASTE_CEILING;
use kui_widgets::ab::{FieldStep, FieldTypeLoad, HistoryStepLoad};
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Component, DEFAULT_FIELD_MAX_BYTES, Feel, FeelId, FieldState, Finish, Palette, PaletteId, Part,
    Scheme, SchemeId, TextField, TextFieldBody, Theme, Themes, Token, Ui,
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
    ..*kui_widgets::probe::FEEL.recipe(Part::SUNKEN, Finish::Neutral)
};

static ALT_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("field alloc alt")
    .part(Part::SUNKEN, &ALT_BAY);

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
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        ui.padding(EdgeInsets::all(12.0)).show(|ui| {
            ui.column().gap(10.0).show(|ui| {
                // A takes any paste (the measurement's long rows); B keeps
                // the default bound (the refused rows).
                ui.add(
                    TextField::of(FormAllocState::a(st), self.style)
                        .placeholder("Field A")
                        .width(140.0)
                        .max_bytes(usize::MAX),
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
        code: None,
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
        Self::with_fonts(library())
    }

    /// A rig whose text shapes with `fonts`.
    fn with_fonts(fonts: Arc<FontLibrary>) -> Self {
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
        .with_text(TextConfig::new(fonts, declared));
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
                    m.a.set_text(marks, "Entry-0123456789-ABCDEFGHIJKLMN-OPQRSTUVWXYZ");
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
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: t,
            command: None,
            stamp: Stamp::at(Instant::now()),
        };
        let inp_u = Input::Key {
            key: Key::Character(ch),
            code: None,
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
                    code: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::SUPER,
                    text: InputText::EMPTY,
                    command: None,
                    stamp: Stamp::at(Instant::now()),
                },
                Input::Key {
                    key: Key::Character('a'),
                    code: None,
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
                    seen: 0,
                    repeat: false,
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
/// the pending arena, as the window's translation keeps it; a Paste's mark
/// from a host that took every clipboard write made so far.
fn menu(rig: &mut Rig, command: Command, text: &str) -> Input {
    let seen = if command == Command::Paste {
        rig.phases.clipboard_writes()
    } else {
        0
    };
    menu_seen(rig, command, text, seen)
}

/// [`menu`] with the mark `seen`.
fn menu_seen(rig: &mut Rig, command: Command, text: &str, seen: u32) -> Input {
    Input::Command {
        command,
        text: rig.pending.text(text),
        seen,
        repeat: false,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A rig past its cold frame and warmed up, field A focused; field B's
/// middle.
fn warm_rig() -> (Rig, Point) {
    warm_rig_with(library())
}

/// [`warm_rig`], its text shaped with `fonts`.
fn warm_rig_with(fonts: Arc<FontLibrary>) -> (Rig, Point) {
    let mut rig = Rig::with_fonts(fonts);
    rig.frame(true);
    let fields = nodes_of::<TextFieldBody<Lens<FormAllocState, FieldState>>>(&rig.phases);
    let b_a = bounds_of(&rig.phases, fields[0]);
    let b_b = bounds_of(&rig.phases, fields[1]);
    let left_a = Point::new(b_a[0] + 18.0, 0.5 * (b_a[1] + b_a[3]));
    let right_a = Point::new(b_a[2] - 12.0, 0.5 * (b_a[1] + b_a[3]));
    let mid_b = Point::new(0.5 * (b_b[0] + b_b[2]), 0.5 * (b_b[1] + b_b[3]));
    rig.warm_up(left_a, right_a, mid_b, Point::new(300.0, 170.0));
    (rig, mid_b)
}

/// The text the host's take of the clipboard carries, if any.
fn taken(rig: &mut Rig) -> Option<Arc<str>> {
    rig.phases.take_clipboard().map(|(_, text)| text)
}

#[test]
fn a_fields_cut_and_copy_allocate_only_their_text_and_a_paste_nothing() {
    const PASTED: &str = "Entry-0123456789";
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
        assert_eq!(taken(rig).as_deref(), Some(PASTED));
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
        assert_eq!(taken(rig).as_deref(), Some(PASTED));
        [cut, paste, copy]
    };
    let inputs = [
        menu(&mut rig, Command::SelectAll, ""),
        menu(&mut rig, Command::Paste, PASTED),
    ];
    rig.send(&inputs);
    // Each cut and paste is a group of the focused field's undo history,
    // which grows by doubling until it holds its most groups, then drops
    // its oldest in place: warm it past that bound first.
    let warm = 2 * usize::from(HistoryLimits::DEFAULT.groups);
    for _ in 0..warm {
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
                menu(rig, Command::Paste, "Entry-01\n2345\r\n6789"),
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
        "Entry-01 2345 6789"
    );
}

/// A run of typing in a focused field, its Undo and its Redo allocate
/// nothing once the field's undo history has grown to hold them: each
/// round types a run, undoes it, redoes it and undoes it again, so the text
/// ends as it began and the run's group takes the place of the last.
#[test]
fn warm_typing_and_its_undo_and_redo_allocate_nothing() {
    let (mut rig, _) = warm_rig();
    let round = |rig: &mut Rig, plant: bool| {
        let (allocs, ()) = allocations(|| {
            for ch in "abcd".chars() {
                rig.type_char(ch);
            }
            for command in [Command::Undo, Command::Redo, Command::Undo] {
                let input = menu(rig, command, "");
                rig.send(&[input]);
            }
            if plant {
                drop(std::hint::black_box(Box::new(7_u64)));
            }
        });
        allocs
    };
    let before = {
        let lease = rig.phases.lease();
        lease.state(rig.st).unwrap().a.text(&lease).to_owned()
    };
    for _ in 0..4 {
        round(&mut rig, false);
    }
    assert_eq!(round(&mut rig, true), 1, "the planted control");
    for _ in 0..16 {
        assert_eq!(round(&mut rig, false), 0, "typing, Undo, Redo");
    }
    assert!(!rig.phases.take_beep(), "the field answered every command");
    let lease = rig.phases.lease();
    assert_eq!(lease.state(rig.st).unwrap().a.text(&lease), before);
}

/// A user who corrects one character over and over opens an undo group with
/// each key. A field has room for them all as it takes the focus, so none
/// allocates, from the first key on. The storage goes on with the focus, so
/// neither does a field that takes it over.
#[test]
fn correcting_and_changing_fields_allocate_nothing() {
    let (mut rig, _) = warm_rig();
    let named = |rig: &mut Rig, named: NamedKey, modifiers: Modifiers| {
        rig.send(&[key(named, modifiers, true), key(named, modifiers, false)]);
    };
    let correct = |rig: &mut Rig, times: u32| {
        named(rig, NamedKey::End, Modifiers::NONE);
        for _ in 0..times {
            rig.type_char('Z');
            named(rig, NamedKey::Backspace, Modifiers::NONE);
        }
    };
    let next = |rig: &mut Rig| named(rig, NamedKey::Tab, Modifiers::NONE);
    let back = |rig: &mut Rig| named(rig, NamedKey::Tab, Modifiers::SHIFT);
    // Every text of both fields is shaped once.
    correct(&mut rig, 1);
    next(&mut rig);
    correct(&mut rig, 1);
    back(&mut rig);
    // 1,200 groups: past the history's limit and its compactions.
    let (allocs, ()) = allocations(|| correct(&mut rig, 600));
    assert_eq!(allocs, 0, "corrections in one field");
    let (allocs, ()) = allocations(|| {
        for _ in 0..4 {
            next(&mut rig);
            correct(&mut rig, 20);
            back(&mut rig);
            correct(&mut rig, 20);
        }
    });
    assert_eq!(allocs, 0, "corrections in two fields in turn");
    let (allocs, ()) = allocations(|| {
        correct(&mut rig, 1);
        drop(std::hint::black_box(Box::new(7_u64)));
    });
    assert_eq!(allocs, 1, "the planted control");
}

/// A window has one storage for Undo, about 16 KiB: its first field takes it
/// with the focus, and the next field goes on with it.
#[test]
fn a_window_has_one_undo_storage() {
    const STORAGE: u64 = 14 * 1024;
    let mut rig = Rig::new();
    rig.frame(true);
    let mut tab = || {
        let was = rig.phases.focused();
        let before = Snapshot::now();
        rig.send(&[
            key(NamedKey::Tab, Modifiers::NONE, true),
            key(NamedKey::Tab, Modifiers::NONE, false),
        ]);
        let counts = Snapshot::now().since(before);
        assert_ne!(rig.phases.focused(), was, "another field");
        (0..REGIONS)
            .map(|region| counts.region(region).alloc_bytes)
            .sum::<u64>()
    };
    let (first, second) = (tab(), tab());
    assert!(first >= STORAGE, "the control: {first} bytes");
    assert!(second < STORAGE, "{second} bytes");
}

/// The timing check's field rows (`widgets/field_type_2k`,
/// `widgets/field_group_2k`, `widgets/field_undo_2k`,
/// `widgets/field_history_2k`) allocate nothing once their load is warmed:
/// 1,024 frames each, past the history's arena compactions, after a
/// planted control.
#[test]
fn the_field_rows_allocate_nothing_once_warm() {
    let fonts = Arc::new(kui_text::testing::plex_sans());
    for step in [FieldStep::Type, FieldStep::Group, FieldStep::Undo] {
        let mut load = FieldTypeLoad::of(step, Arc::clone(&fonts));
        let (planted, ()) = allocations(|| {
            let _ = load.frame();
            drop(std::hint::black_box(Box::new(7_u64)));
        });
        assert_eq!(planted, 1, "{step:?}: the planted control");
        let (allocs, ()) = allocations(|| {
            for _ in 0..1_024 {
                let _ = load.frame();
            }
        });
        assert_eq!(allocs, 0, "{step:?}");
    }
    let mut load = HistoryStepLoad::new();
    let (planted, ()) = allocations(|| {
        let _ = load.frame();
        drop(std::hint::black_box(Box::new(7_u64)));
    });
    assert_eq!(planted, 1, "the history row: the planted control");
    let (allocs, ()) = allocations(|| {
        for _ in 0..1_024 {
            let _ = load.frame();
        }
    });
    assert_eq!(allocs, 0, "the history row");
}

/// The clipboard's order costs only its writes, each count with a
/// planted allocation as its control: a Copy allocates once (the shared
/// text the window keeps for a Paste read before it), a Paste read before
/// it nothing (it pastes the window's kept text, shared), a Paste that saw
/// it nothing (and lets the window's copy go), and two writes in one
/// dispatch twice.
#[test]
fn the_clipboards_order_costs_only_its_writes() {
    const PASTED: &str = "Entry-0123456789";
    let (mut rig, _) = warm_rig();
    let inputs = [
        menu(&mut rig, Command::SelectAll, ""),
        menu(&mut rig, Command::Paste, PASTED),
    ];
    rig.send(&inputs);
    let copy = |rig: &mut Rig| {
        let inputs = [
            menu(rig, Command::SelectAll, ""),
            menu(rig, Command::Copy, ""),
        ];
        rig.send(&inputs);
    };
    let stale = |rig: &mut Rig| {
        let seen = rig.phases.clipboard_writes().wrapping_sub(1);
        let inputs = [
            menu(rig, Command::SelectAll, ""),
            menu_seen(rig, Command::Paste, "read before it", seen),
        ];
        rig.send(&inputs);
    };
    let matched = |rig: &mut Rig| {
        let inputs = [
            menu(rig, Command::SelectAll, ""),
            menu(rig, Command::Paste, PASTED),
        ];
        rig.send(&inputs);
    };
    let twice = |rig: &mut Rig| {
        let inputs = [
            menu(rig, Command::SelectAll, ""),
            menu(rig, Command::Copy, ""),
            menu(rig, Command::Copy, ""),
        ];
        rig.send(&inputs);
    };
    let round = |rig: &mut Rig, plant: bool| {
        let steps: [&dyn Fn(&mut Rig); 4] = [&copy, &stale, &matched, &twice];
        let mut counts = [0; 4];
        for (at, step) in steps.into_iter().enumerate() {
            counts[at] = allocations(|| {
                step(rig);
                if plant {
                    drop(std::hint::black_box(Box::new(7_u64)));
                }
            })
            .0;
            // The host's take, outside the count, as the main thread's is.
            drop(taken(rig));
            let lease = rig.phases.lease();
            assert_eq!(lease.state(rig.st).unwrap().a.text(&lease), PASTED);
        }
        counts
    };
    for _ in 0..4 {
        round(&mut rig, false);
    }
    assert_eq!(round(&mut rig, true), [2, 1, 1, 3], "the planted control");
    for _ in 0..16 {
        assert_eq!(
            round(&mut rig, false),
            [1, 0, 0, 2],
            "copy, a paste read before it, one that saw it, two copies"
        );
    }
    assert_eq!(rig.pending.growths(), 0);
    assert!(!rig.phases.take_beep(), "nothing refused");
}

/// A paste past a default field's bound costs the window's thread nothing
/// past its arena copy: with the field warm and the arena grown, a 64 KiB
/// paste with CR LF, LF and U+2028 breaks into field B (the default bound)
/// allocates nothing and shapes nothing across its dispatch and the frame
/// after it, a planted allocation its control. It is refused before its
/// breaks fold, so it is never copied.
#[test]
fn a_refused_paste_allocates_and_shapes_nothing() {
    let (mut rig, mid_b) = warm_rig();
    rig.send(&[move_to(mid_b), down(mid_b), up(mid_b)]);
    let mut big = String::new();
    while big.len() < 64 << 10 {
        big.push_str("Entry-0123\r\nline two\nline three\u{2028}");
    }
    let held = {
        let lease = rig.phases.lease();
        lease.state(rig.st).unwrap().b.text(&lease).to_owned()
    };
    let refused = |rig: &mut Rig, plant: bool| {
        let first_shape = rig.phases.text().unwrap().shape_invocations();
        let (allocs, ()) = allocations(|| {
            let paste = menu(rig, Command::Paste, &big);
            rig.send(&[paste]);
            if plant {
                drop(std::hint::black_box(Box::new(7_u64)));
            }
        });
        assert!(rig.phases.take_beep(), "refused");
        let shaped = rig.phases.text().unwrap().shape_invocations() - first_shape;
        (allocs, shaped)
    };
    for _ in 0..4 {
        refused(&mut rig, false);
    }
    assert_eq!(refused(&mut rig, true), (1, 0), "the planted control");
    for _ in 0..16 {
        assert_eq!(refused(&mut rig, false), (0, 0), "allocations, shapes");
    }
    let lease = rig.phases.lease();
    assert_eq!(lease.state(rig.st).unwrap().b.text(&lease), held);
}

/// Steps' times in µs, each its arena copy and dispatch, then its frame.
type Steps = Vec<(f64, f64)>;

/// Print `steps`' parts and sums; the sums' median, p90 and longest.
fn report(name: &str, steps: &Steps) -> [f64; 3] {
    let count = steps.len();
    let at = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        [v[count / 2], v[count * 9 / 10], v[count - 1]]
    };
    let parts = [
        (
            "copy+dispatch",
            steps.iter().map(|s| s.0).collect::<Vec<_>>(),
        ),
        ("frame", steps.iter().map(|s| s.1).collect()),
        ("sum", steps.iter().map(|s| s.0 + s.1).collect()),
    ];
    let mut sums = [0.0; 3];
    for (part, values) in parts {
        let first = values[0];
        let [median, p90, longest] = at(values);
        println!(
            "{name}, {count} steps' {part}: first {first:.0} us, median {median:.0} us, \
             p90 {p90:.0} us, longest {longest:.0} us"
        );
        sums = [median, p90, longest];
    }
    sums
}

/// `count` texts of `bytes` bytes each, from `unit` repeated after a
/// number that makes each new (cut at a char boundary at or under `bytes`).
fn texts(unit: &str, bytes: usize, count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            let mut text = format!("{i:03} ");
            while text.len() < bytes {
                text.push_str(unit);
            }
            let mut end = bytes;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text
        })
        .collect()
}

/// Paste each of `texts` into the focused field, after a Select All when
/// `select`, one step each: the arena copy and dispatch, then the frame,
/// timed apart. Returns the steps and the shapes they made.
fn paste_steps(rig: &mut Rig, texts: &[String], select: bool) -> (Steps, u64) {
    let first_shape = rig.phases.text().unwrap().shape_invocations();
    let mut steps = Vec::with_capacity(texts.len());
    for text in texts {
        let start = Instant::now();
        if select {
            let all = menu(rig, Command::SelectAll, "");
            rig.pending.push(all);
        }
        let paste = menu(rig, Command::Paste, text);
        rig.pending.push(paste);
        rig.phases.dispatch(&mut rig.pending, Instant::now());
        let split = Instant::now();
        rig.frame(false);
        steps.push((
            (split - start).as_secs_f64() * 1e6,
            split.elapsed().as_secs_f64() * 1e6,
        ));
    }
    let shaped = rig.phases.text().unwrap().shape_invocations() - first_shape;
    (steps, shaped)
}

/// The design's measure of a Paste on the thread that builds frames,
/// against the frame budget: the rule for `DEFAULT_FIELD_MAX_BYTES`. Each
/// step selects all and pastes into the focused field, each text new so
/// each is shaped fresh, timed as its arena copy and dispatch (the
/// window's translate and the core's dispatch) plus the frame after it,
/// summed per step; the parts are printed apart. Rows: 2, 4, 8 and 16 KiB,
/// 100 kB and 1 MiB into field A (no bound); CJK and emoji at twice the
/// default bound and at it, with the bundled face alone and with the
/// host's curated fallback faces (the bound is the largest power of two
/// at which the curated row passes); one typed key into a field holding the
/// default bound's bytes; and a refused paste of
/// exactly `PASTE_CEILING` bytes (no Select All) into field B (the
/// default bound). It asserts the rule at the default bound on the Latin
/// row and on the curated CJK and emoji row (the longest step at most half
/// the 165 Hz period, 3.03 ms), and the refused row's median at most 60 µs
/// (1 % of that period) with no shape; that last holds on a quiet machine
/// (13-14 µs there) and can fail under other builds (27-88 µs).
/// The pasteboard is read on the main thread before any of this, so
/// nothing here waits on it. A measurement, run by hand, twice:
/// `cargo test -p kui-widgets --test field_allocations -- --ignored
/// --nocapture`.
#[test]
#[ignore = "a measurement, run by hand with --ignored --nocapture"]
#[allow(clippy::too_many_lines, reason = "one row per paste size")]
fn a_paste_steps_against_the_frame_budget() {
    const BUDGET_US: f64 = 1e6 / 165.0 / 2.0;
    const LATIN: &str = "Entry-0123456789 ";
    const WIDE: &str = "注文番号 東京 😀🚀 ";
    let (mut rig, mid_b) = warm_rig();
    let field_a = |rig: &mut Rig| {
        let lease = rig.phases.lease();
        lease.state(rig.st).unwrap().a.text(&lease).to_owned()
    };
    for (name, bytes, count) in [
        ("2 KiB", 2 << 10, 100),
        ("4 KiB", 4 << 10, 100),
        ("8 KiB", 8 << 10, 100),
        ("16 KiB", 16 << 10, 100),
        ("100 kB", 100 << 10, 20),
        ("1 MiB", 1 << 20, 5),
    ] {
        let growths = rig.pending.growths();
        let (steps, shaped) = paste_steps(&mut rig, &texts(LATIN, bytes, count), true);
        let [_, p90, longest] = report(&format!("{name} ({bytes} B pastes)"), &steps);
        println!(
            "{name}: shapes {shaped}, arena growths {}, rule 3 (longest <= {BUDGET_US:.0} us): {}",
            rig.pending.growths() - growths,
            if longest <= BUDGET_US {
                "passes"
            } else {
                "fails"
            },
        );
        assert_eq!(field_a(&mut rig).len(), bytes, "the last paste is the text");
        if bytes == DEFAULT_FIELD_MAX_BYTES {
            assert!(
                longest <= BUDGET_US,
                "rule 3 at the default bound: longest {longest:.0} us (p90 {p90:.0} us)"
            );
        }
    }
    let host = Arc::new(
        FontLibrary::builder()
            .font_data(kui_text::testing::PLEX_SANS)
            .default_family(kui_text::testing::PLEX_SANS_FAMILY)
            .build(),
    );
    let faces = host.face_count();
    let (mut wide_rig, _) = warm_rig_with(host);
    let verdict = |longest: f64| {
        if longest <= BUDGET_US {
            "passes"
        } else {
            "fails"
        }
    };
    // At twice the bound (over the budget), then at it: the first curated
    // row also pays for loading the fallback faces in its first step.
    for bytes in [2 * DEFAULT_FIELD_MAX_BYTES, DEFAULT_FIELD_MAX_BYTES] {
        let name = format!("{} KiB CJK and emoji", bytes >> 10);
        let wide = texts(WIDE, bytes, 100);
        let (steps, shaped) = paste_steps(&mut rig, &wide, true);
        let [.., longest] = report(&format!("{name}, bundled face"), &steps);
        println!(
            "{name}, bundled face: shapes {shaped}; the library holds {} face (IBM Plex \
             Sans, no host font), which has no CJK or emoji glyph: they shape as its \
             missing glyph; rule 3: {}",
            library().face_count(),
            verdict(longest),
        );
        let (steps, shaped) = paste_steps(&mut wide_rig, &wide, true);
        let [_, p90, longest] = report(&format!("{name}, curated host faces"), &steps);
        println!(
            "{name}, curated host faces: shapes {shaped}; the library holds {faces} faces \
             (IBM Plex Sans and the host's curated fallback list, Apple Color Emoji and the \
             CJK families among them); rule 3: {}",
            verdict(longest),
        );
        if bytes == DEFAULT_FIELD_MAX_BYTES {
            assert!(
                longest <= BUDGET_US,
                "the CJK and emoji row at the default bound: longest {longest:.0} us \
                 (p90 {p90:.0} us)"
            );
        }
    }
    // One typed key at the end of the default bound's bytes, each step
    // its key's down and up.
    let held = texts(LATIN, DEFAULT_FIELD_MAX_BYTES, 1).remove(0);
    rig.phases.lease().update(rig.st, |m, marks| {
        let _ = m.a.set_text(marks, &held);
    });
    rig.send(&[
        key(NamedKey::End, Modifiers::NONE, true),
        key(NamedKey::End, Modifiers::NONE, false),
    ]);
    let mut steps = Vec::new();
    for ch in ('a'..='z').cycle().take(50) {
        let start = Instant::now();
        let mut buf = [0_u8; 4];
        let text = rig.pending.text(ch.encode_utf8(&mut buf));
        for (pressed, text) in [(true, text), (false, InputText::EMPTY)] {
            rig.pending.push(Input::Key {
                key: Key::Character(ch),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        rig.phases.dispatch(&mut rig.pending, Instant::now());
        let split = Instant::now();
        rig.frame(false);
        steps.push((
            (split - start).as_secs_f64() * 1e6,
            split.elapsed().as_secs_f64() * 1e6,
        ));
    }
    report(
        &format!("a typed key into {DEFAULT_FIELD_MAX_BYTES} B"),
        &steps,
    );
    assert_eq!(field_a(&mut rig).len(), DEFAULT_FIELD_MAX_BYTES + 50);
    // A refused paste of exactly the host's ceiling into field B, at its
    // caret: the arena's copy, a length check and a beep.
    rig.send(&[move_to(mid_b), down(mid_b), up(mid_b)]);
    let _ = rig.phases.take_beep();
    let ceiling = vec!["x".repeat(PASTE_CEILING); 20];
    let (steps, shaped) = paste_steps(&mut rig, &ceiling, false);
    let [median, ..] = report("a refused PASTE_CEILING paste", &steps);
    println!("a refused PASTE_CEILING paste: shapes {shaped}");
    assert!(rig.phases.take_beep(), "refused");
    assert_eq!(shaped, 0, "a refused paste shapes nothing");
    assert!(median <= 60.0, "the refused row's median: {median:.0} us");
}
