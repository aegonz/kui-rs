//! Behavioral, entry-mode, tick-stepping, error-ring, stepper, dirty-field,
//! `TextField::entry(true)`, `NodeFlags::TEXT_ENTRY`, and zero-literal-colour
//! tests for `MT-23` (`RD §1.3`, `MT-D2 §6.3`).

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Command, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point,
    Stamp, Text as InputText,
};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::numeric::{Fixed, Snap, Step, Steps};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, EventCx, Lens, LensAtMut, MEASURE, PAINT, PLACE, Phases,
    StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, Paint, Paint32, QuadRec, flags};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextShaping, TextStyle};
use kui_widgets::feel::{Feel, Finish, Layer, Part, Recipe, State, StateLook};
use kui_widgets::theme::{Palette, Scheme, Srgb, Token};
use kui_widgets::{
    Button, Component, FieldState, NumError, NumField, NumFieldBody, NumFieldState, NumSelection,
    Root, STEPPER_HOLD_DELAY, STEPPER_REPEAT_INTERVAL, TextField, TextFieldBody, Theme, Themes, Ui,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

/// Distinct `Finish::Negative` recipe on `Part::FIELD_RING` using `Token::Danger`
/// so tests prove error state resolves `(Part::FIELD_RING, Finish::Negative)`
/// while focused non-error resolves `(Part::FIELD_RING, Finish::Neutral)` (`Token::Accent`).
static NEGATIVE_FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 3.0,
    width: 2.0,
    token: Token::Danger,
}]);

/// Distinct `State::Blocked` ink (`Token::MutedDim`) on `Part::MICRO_KEY` so
/// tests verify `NumField::blocked` paints `Part::MICRO_KEY` in `State::Blocked`.
static BLOCKABLE_MICRO_KEY: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::MICRO_KEY, Finish::Neutral);
    let mut states = base.states;
    states[State::Blocked as usize] = StateLook {
        ink: Token::MutedDim,
        ..states[State::Blocked as usize]
    };
    Recipe { states, ..base }
};

static NUM_TEST_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("NumFieldTest")
    .with(Part::FIELD_RING, Finish::Negative, &NEGATIVE_FIELD_RING)
    .part(Part::MICRO_KEY, &BLOCKABLE_MICRO_KEY);

const NUM_TEST_SCHEME: Scheme = kui_widgets::probe::SCHEME
    .derive("NumFieldScheme")
    .with(Token::TextStrong, Srgb::hex(0xf0_f2_f5))
    .with(Token::MutedDim, Srgb::hex(0x64_6c_78))
    .with(Token::Danger, Srgb::hex(0xee_22_33));

const NUM_TEST_PALETTE: Palette = kui_widgets::probe::PALETTE
    .derive("NumFieldPalette")
    .with(Token::Accent, Srgb::hex(0x11_88_ee));

const TEST_THEME: Theme = Theme::new(NUM_TEST_SCHEME, NUM_TEST_PALETTE, &NUM_TEST_FEEL);

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn config() -> (Config, StyleId, StyleId) {
    let mut declared = DeclaredStyles::new();
    let numeric = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible)
            .shaping(TextShaping::Numeric),
    );
    let plain = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, numeric, plain)
}

const fn fx(raw: i64, scale: u8) -> Fixed {
    Fixed::new(raw, scale)
}

fn two_tier_steps() -> Steps {
    Steps::try_new(&[
        Step {
            from: fx(0, 2),
            step: fx(5, 2),
        },
        Step {
            from: fx(300, 2),
            step: fx(10, 2),
        },
    ])
    .expect("two-tier steps")
}

fn three_tier_steps() -> Steps {
    Steps::try_new(&[
        Step {
            from: fx(0, 2),
            step: fx(1, 2),
        },
        Step {
            from: fx(100, 2),
            step: fx(5, 2),
        },
        Step {
            from: fx(300, 2),
            step: fx(10, 2),
        },
    ])
    .expect("three-tier steps")
}

fn step_frame(phases: &mut Phases, delta: &mut FrameDelta, full: bool) -> Visits {
    delta.reset();
    let before = phases.visits();
    let frame = phases.frame(full, delta);
    assert_eq!(frame.deferred, 0, "no deferred lane marks");
    phases.rehover(Instant::now());
    phases.visits().since(before)
}

fn dispatch_at(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    inputs: &[Input],
    now: Instant,
) -> Visits {
    for &inp in inputs {
        pending.push(inp);
    }
    phases.dispatch(pending, now);
    step_frame(phases, delta, false)
}

fn dispatch(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    inputs: &[Input],
) -> Visits {
    dispatch_at(phases, pending, delta, inputs, Instant::now())
}

fn key_named(named: NamedKey, modifiers: Modifiers, repeat: bool) -> Input {
    Input::Key {
        key: Key::Named(named),
        code: None,
        pressed: true,
        repeat,
        modifiers,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn key_char(pending: &mut Pending, ch: &str) -> Input {
    let c = ch.chars().next().expect("non-empty char");
    Input::Key {
        key: Key::Character(c),
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: pending.text(ch),
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn paste_cmd(pending: &mut Pending, text: &str) -> Input {
    Input::Command {
        command: Command::Paste,
        text: pending.text(text),
        seen: 0,
        repeat: false,
        stamp: Stamp::at(Instant::now()),
    }
}

fn cmd(command: Command) -> Input {
    Input::Command {
        command,
        text: InputText::EMPTY,
        seen: 0,
        repeat: false,
        stamp: Stamp::at(Instant::now()),
    }
}

fn down_at(at: Point, modifiers: Modifiers, now: Instant) -> Input {
    Input::Down {
        button: Pointer::Primary,
        at,
        modifiers,
        stamp: Stamp::at(now),
    }
}

fn move_at(at: Point, now: Instant) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(now),
    }
}

fn up_at(at: Point, now: Instant) -> Input {
    Input::Up {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(now),
    }
}

/// A press and release of `button` at `at`, 20 ms apart.
fn press(button: Pointer, at: Point, now: Instant) -> [Input; 2] {
    [
        Input::Down {
            button,
            at,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now),
        },
        Input::Up {
            button,
            at,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now + Duration::from_millis(20)),
        },
    ]
}

/// Drains `phases` until `style`'s numeric table lands.
fn wait_for_numeric(phases: &mut Phases, style: StyleId) {
    let engine = phases.text_mut().expect("text engine");
    kui_text::testing::wait_for_numeric_worker(
        &library(),
        || {
            engine.drain_numeric();
            engine.numeric(style).map(|_| ())
        },
        "numeric table did not land",
    );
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

/// Inspect all `QuadRec` and `GlyphRec` emitted for `node` via full replay.
fn segment_records(phases: &Phases, node: NodeId) -> (Vec<QuadRec>, Vec<GlyphRec>) {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    if let Some(write) = delta
        .segments()
        .iter()
        .find(|seg| seg.id.index() == node.index())
    {
        for run in delta.runs_of(write) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                quads.extend_from_slice(qs);
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                glyphs.extend_from_slice(gs);
            }
        }
    }
    (quads, glyphs)
}

fn assert_zero_literal_paints(quads: &[QuadRec], glyphs: &[GlyphRec]) {
    for q in quads {
        assert_eq!(
            q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
            0,
            "NumField quad must use palette slots, never literal colours: {q:?}"
        );
    }
    for g in glyphs {
        assert_eq!(
            g.flags() & (flags::LIT0 | flags::LIT1),
            0,
            "NumField glyph must use palette slots, never literal colours: {g:?}"
        );
    }
}

/// Palette word of `token` in the installed root look (for verifying which
/// token drew a ring or glyph run without hardcoding slot numbers).
fn slot_of(themes: Themes, token: Token) -> Paint32 {
    themes.look().paint(token).word()
}

// Records any key event that bubbled unhandled past a focused child to a
// `NodeFlags::KEYS` root (proving refused letters, unhandled Esc, and Enter
// consumption).
kui_core::state! {
    struct BubbleLog {
        keys: Local<Vec<Key>>,
    }
}

// ---------------------------------------------------------------------------
// 1. NodeFlags::TEXT_ENTRY on TextField & NumField (and cleared when disabled)
// ---------------------------------------------------------------------------

kui_core::state! {
    struct FlagState {
        enabled: Local<bool>,
        plain: FieldState,
        secret: FieldState,
        price: NumFieldState,
    }
}

#[derive(PartialEq)]
struct FlagScreen {
    st: StateId<FlagState>,
    numeric: StyleId,
    plain: StyleId,
}

impl Component for FlagScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let enabled = *ui.read(&ui.state(self.st).enabled);
        ui.column().gap(8.0).show(|ui| {
            ui.add(TextField::of(FlagState::plain(self.st), self.plain).enabled(enabled));
            ui.add(
                TextField::of(FlagState::secret(self.st), self.plain)
                    .secure(true)
                    .enabled(enabled),
            );
            ui.add(
                NumField::of(FlagState::price(self.st), self.numeric)
                    .stepper(true)
                    .enabled(enabled),
            );
        });
    }
}

#[test]
fn text_entry_flag_set_on_enabled_text_and_num_fields_only() {
    let (cfg, numeric, plain) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| FlagState {
            enabled: cx.local(true),
            plain: FieldState::new(cx),
            secret: FieldState::new(cx),
            price: NumFieldState::new(cx, fx(295, 2)),
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(FlagScreen { st, numeric, plain }));
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let text_nodes = nodes_of::<TextFieldBody<Lens<FlagState, FieldState>>>(&phases);
    let num_nodes = nodes_of::<NumFieldBody<Lens<FlagState, NumFieldState>>>(&phases);
    assert_eq!(text_nodes.len(), 2);
    assert_eq!(num_nodes.len(), 1);

    for &node in text_nodes.iter().chain(num_nodes.iter()) {
        let flags = phases.nodes().node(node).expect("mounted").flags();
        assert!(
            flags.contains(NodeFlags::TEXT_ENTRY),
            "enabled field must carry TEXT_ENTRY: {flags:?}"
        );
        assert!(flags.contains(NodeFlags::FOCUSABLE));
    }
    // Plain TextField & NumField do NOT set TEXT_INPUT (IME stays off); secure TextField does.
    assert!(
        !phases
            .nodes()
            .node(text_nodes[0])
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_INPUT)
    );
    assert!(
        phases
            .nodes()
            .node(text_nodes[1])
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_INPUT)
    );
    assert!(
        !phases
            .nodes()
            .node(num_nodes[0])
            .unwrap()
            .flags()
            .contains(NodeFlags::TEXT_INPUT)
    );

    // Disable all three: TEXT_ENTRY and FOCUSABLE clear dynamically.
    phases.lease().update(st, |s, marks| {
        s.enabled.set(marks, false);
    });
    step_frame(&mut phases, &mut delta, false);
    for &node in text_nodes.iter().chain(num_nodes.iter()) {
        let flags = phases.nodes().node(node).expect("mounted").flags();
        assert!(
            !flags.contains(NodeFlags::TEXT_ENTRY),
            "disabled field must clear TEXT_ENTRY: {flags:?}"
        );
        assert!(!flags.contains(NodeFlags::FOCUSABLE));
    }

    // Re-enable: TEXT_ENTRY returns.
    phases.lease().update(st, |s, marks| {
        s.enabled.set(marks, true);
    });
    step_frame(&mut phases, &mut delta, false);
    for &node in text_nodes.iter().chain(num_nodes.iter()) {
        let flags = phases.nodes().node(node).expect("mounted").flags();
        assert!(flags.contains(NodeFlags::TEXT_ENTRY));
    }
}

// ---------------------------------------------------------------------------
// 2. TextField::entry(true) vs plain TextField
// ---------------------------------------------------------------------------

kui_core::state! {
    struct TextEntryState {
        symbol: FieldState,
        plain: FieldState,
        submits: Local<Vec<String>>,
    }
}

fn on_symbol_submit(cx: &mut ActionCx<'_>, st: StateId<TextEntryState>, (): (), (): ()) {
    cx.update(st, |s, marks| {
        let text = s.symbol.value.current().text().to_owned();
        s.submits.edit(marks, |v| v.push(text));
    });
}

#[derive(PartialEq)]
struct TextEntryScreen {
    st: StateId<TextEntryState>,
    style: StyleId,
}

impl Component for TextEntryScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            ui.add(
                TextField::of(TextEntryState::symbol(self.st), self.style)
                    .entry(true)
                    .on_submit(Action::new(self.st, (), on_symbol_submit)),
            );
            ui.add(TextField::of(TextEntryState::plain(self.st), self.style));
            ui.add(Button::new(()));
        });
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end entry-mode sequence across click, Enter, Escape, and FocusLost"
)]
fn text_field_entry_mode_selects_commits_escapes_and_reverts_on_focus_lost() {
    let (cfg, _, plain) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| TextEntryState {
            symbol: FieldState::with_text(cx, "AAPL"),
            plain: FieldState::with_text(cx, "NOTE"),
            submits: cx.local(Vec::new()),
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(TextEntryScreen { st, style: plain }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    type EntryBody =
        TextFieldBody<Lens<TextEntryState, FieldState>, (), Action<TextEntryState, (), ()>>;
    type PlainBody = TextFieldBody<Lens<TextEntryState, FieldState>, (), ()>;
    let entry_node = nodes_of::<EntryBody>(&phases)[0];
    let plain_node = nodes_of::<PlainBody>(&phases)[0];

    // Click entry field -> focuses and selects all ("AAPL") without collapsing selection.
    let b = bounds_of(&phases, entry_node);
    let mid = Point::new(0.5 * (b[0] + b[2]), 0.5 * (b[1] + b[3]));
    let now = Instant::now();
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[down_at(mid, Modifiers::NONE, now), up_at(mid, now)],
    );
    assert_eq!(phases.focused(), Some(entry_node));
    {
        let lease = phases.lease();
        assert_eq!(
            lease.state(st).unwrap().symbol.get(&lease).selected_text(),
            "AAPL"
        );
    }

    // Typing "NVDA" replaces selected "AAPL".
    let keys = [
        key_char(&mut pending, "N"),
        key_char(&mut pending, "V"),
        key_char(&mut pending, "D"),
        key_char(&mut pending, "A"),
    ];
    dispatch(&mut phases, &mut pending, &mut delta, &keys);
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "NVDA");
    }

    // Bare Enter commits via on_submit and clears focus; held Enter repeat fires no second submit.
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            key_named(NamedKey::Enter, Modifiers::NONE, false),
            key_named(NamedKey::Enter, Modifiers::NONE, true),
        ],
    );
    assert_eq!(phases.focused(), None, "Enter in entry mode clears focus");
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "NVDA");
        assert_eq!(*lease.state(st).unwrap().submits.get(&lease), vec!["NVDA"]);
    }

    // Refocus programmatically -> selects "NVDA", type "TSLA", Esc restores "NVDA" & clears focus.
    phases.lease().focus(Some(entry_node));
    let keys = [
        key_char(&mut pending, "T"),
        key_char(&mut pending, "S"),
        key_char(&mut pending, "L"),
        key_char(&mut pending, "A"),
    ];
    dispatch(&mut phases, &mut pending, &mut delta, &keys);
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "TSLA");
    }
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[key_named(NamedKey::Escape, Modifiers::NONE, false)],
    );
    assert_eq!(phases.focused(), None, "Esc in entry mode clears focus");
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "NVDA");
        assert_eq!(lease.state(st).unwrap().submits.get(&lease).len(), 1);
    }

    // Refocus, type "META", move focus to plain_node (FocusLost) -> reverts to "NVDA".
    phases.lease().focus(Some(entry_node));
    let keys = [
        key_char(&mut pending, "M"),
        key_char(&mut pending, "E"),
        key_char(&mut pending, "T"),
        key_char(&mut pending, "A"),
    ];
    dispatch(&mut phases, &mut pending, &mut delta, &keys);
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "META");
    }
    phases.lease().focus(Some(plain_node));
    dispatch(&mut phases, &mut pending, &mut delta, &[]);
    assert_eq!(phases.focused(), Some(plain_node));
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "NVDA");
    }

    // Plain TextField (entry == false): Escape stays unhandled (keeps focus & text).
    let keys = [
        key_char(&mut pending, "!"),
        key_named(NamedKey::Escape, Modifiers::NONE, false),
    ];
    dispatch(&mut phases, &mut pending, &mut delta, &keys);
    assert_eq!(
        phases.focused(),
        Some(plain_node),
        "non-entry TextField leaves Escape unhandled and keeps focus"
    );
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().plain.text(&lease), "NOTE!");
    }
}

/// Verify unhandled Escape on plain `TextField` bubbles up to a `KEYS` parent
/// (`Handled::No`), whereas `TextField::entry(true)` consumes Escape (`Handled::Yes`).
#[test]
fn plain_text_field_bubbles_escape_while_entry_text_field_consumes_it() {
    let (cfg, _, plain) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 2.0);
    let (st_entry, st_plain, log, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st_entry = lease.insert_state(|cx| FieldState::with_text(cx, "SPY"));
        let st_plain = lease.insert_state(|cx| FieldState::with_text(cx, "QQQ"));
        let log = lease.insert_state(|cx| BubbleLog {
            keys: cx.local(Vec::new()),
        });
        (st_entry, st_plain, log, themes)
    };

    // Custom root that captures bubbled keys (`NodeFlags::KEYS`).
    struct BubbleRoot {
        inner: Root<TwoTextFields>,
        log: StateId<BubbleLog>,
    }
    #[derive(PartialEq)]
    struct TwoTextFields {
        entry: StateId<FieldState>,
        plain: StateId<FieldState>,
        style: StyleId,
    }
    impl Component for TwoTextFields {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().gap(8.0).show(|ui| {
                ui.add(TextField::new(self.entry, self.style).entry(true));
                ui.add(TextField::new(self.plain, self.style));
            });
        }
    }
    impl Body for BubbleRoot {
        fn build(
            &mut self,
            rd: &kui_core::phase::Rd<'_, lane::Build>,
            cx: &mut kui_core::phase::BuildCx<'_>,
        ) {
            self.inner.build(rd, cx);
        }
        fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
            if let Event::Key {
                key, pressed: true, ..
            } = *event
            {
                let log = self.log;
                cx.lease().update(log, |s, marks| {
                    s.keys.edit(marks, |v| v.push(key));
                });
                return Handled::Yes;
            }
            Handled::No
        }
    }

    let mut phases = unrooted.root(BubbleRoot {
        inner: themes.root(TwoTextFields {
            entry: st_entry,
            plain: st_plain,
            style: plain,
        }),
        log,
    });
    let root = phases.root();
    phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let nodes = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases);
    let (entry_node, plain_node) = (nodes[0], nodes[1]);

    // Entry field consumes Escape (root sees nothing).
    phases.lease().focus(Some(entry_node));
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[key_named(NamedKey::Escape, Modifiers::NONE, false)],
    );
    {
        let lease = phases.lease();
        assert!(lease.state(log).unwrap().keys.get(&lease).is_empty());
    }

    // Plain field returns Handled::No on Escape (root receives Escape).
    phases.lease().focus(Some(plain_node));
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[key_named(NamedKey::Escape, Modifiers::NONE, false)],
    );
    {
        let lease = phases.lease();
        assert_eq!(
            *lease.state(log).unwrap().keys.get(&lease),
            vec![Key::Named(NamedKey::Escape)]
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Full NumField rig: boundary stepping, schedules, clamp, dirty-field,
//    paste, refused letters, entry mode, stepper, narrow hide, blocked/stale
// ---------------------------------------------------------------------------

kui_core::state! {
    struct TicketState {
        limit: NumFieldState,
        steps: Local<Option<Steps>>,
        blocked: Local<bool>,
        stale: Local<bool>,
        committed: Local<Vec<Fixed>>,
    }
}

fn on_limit_commit(cx: &mut ActionCx<'_>, st: StateId<TicketState>, (): (), value: Fixed) {
    cx.update(st, |s, marks| {
        s.committed.edit(marks, |v| v.push(value));
    });
}

#[derive(PartialEq)]
struct TicketView {
    st: StateId<TicketState>,
    style: StyleId,
    clamp: Option<(Fixed, Fixed)>,
    stepper: bool,
    entry: bool,
    width: Option<f32>,
    enabled: bool,
}

impl Component for TicketView {
    fn view(&self, ui: &mut Ui<'_>) {
        let mut field = NumField::of(TicketState::limit(self.st), self.style)
            .steps_of(TicketState::steps(self.st))
            .stepper(self.stepper)
            .entry(self.entry)
            .blocked(TicketState::blocked(self.st))
            .stale(TicketState::stale(self.st))
            .enabled(self.enabled)
            .on_commit(Action::new(self.st, (), on_limit_commit));
        if let Some((min, max)) = self.clamp {
            field = field.clamp(min, max);
        }
        if let Some(w) = self.width {
            field = field.width(w);
        }
        ui.column().gap(8.0).show(|ui| {
            ui.add(field);
            ui.add(Button::new(()));
        });
    }
}

struct BubbleTicketRoot {
    inner: Root<TicketView>,
    log: StateId<BubbleLog>,
}

impl Body for BubbleTicketRoot {
    fn build(
        &mut self,
        rd: &kui_core::phase::Rd<'_, lane::Build>,
        cx: &mut kui_core::phase::BuildCx<'_>,
    ) {
        self.inner.build(rd, cx);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Key {
            key, pressed: true, ..
        } = *event
        {
            let log = self.log;
            cx.lease().update(log, |s, marks| {
                s.keys.edit(marks, |v| v.push(key));
            });
            return Handled::Yes;
        }
        Handled::No
    }
}

type TicketNumBody = NumFieldBody<
    Lens<TicketState, NumFieldState>,
    Lens<TicketState, Local<Option<Steps>>>,
    Action<TicketState, (), Fixed>,
    Lens<TicketState, Local<bool>>,
    Lens<TicketState, Local<bool>>,
>;

struct TicketRig {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<TicketState>,
    log: StateId<BubbleLog>,
    themes: Themes,
    style: StyleId,
    field: NodeId,
    other_btn: NodeId,
}

impl TicketRig {
    fn new(
        initial: Fixed,
        steps: Option<Steps>,
        clamp: Option<(Fixed, Fixed)>,
        stepper: bool,
        entry: bool,
        width: Option<f32>,
    ) -> Self {
        Self::at_scale(initial, steps, clamp, stepper, entry, width, 2.0)
    }

    /// [`Self::new`] on a viewport of device scale `scale`.
    fn at_scale(
        initial: Fixed,
        steps: Option<Steps>,
        clamp: Option<(Fixed, Fixed)>,
        stepper: bool,
        entry: bool,
        width: Option<f32>,
        scale: f32,
    ) -> Self {
        let (cfg, numeric, _) = config();
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport(360, 200, scale);
        let (st, log, themes) = {
            let mut lease = unrooted.lease();
            let themes = TEST_THEME.install(&mut lease);
            let st = lease.insert_state(|cx| TicketState {
                limit: NumFieldState::new(cx, initial),
                steps: cx.local(steps),
                blocked: cx.local(false),
                stale: cx.local(false),
                committed: cx.local(Vec::new()),
            });
            let log = lease.insert_state(|cx| BubbleLog {
                keys: cx.local(Vec::new()),
            });
            (st, log, themes)
        };
        let mut phases = unrooted.root(BubbleTicketRoot {
            inner: themes.root(TicketView {
                st,
                style: numeric,
                clamp,
                stepper,
                entry,
                width,
                enabled: true,
            }),
            log,
        });
        let root = phases.root();
        phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();

        let mut delta = FrameDelta::with_capacity(CAP);
        step_frame(&mut phases, &mut delta, true);
        let field = nodes_of::<TicketNumBody>(&phases)[0];
        let other_btn = nodes_of::<kui_widgets::ButtonBody<(), ()>>(&phases)[0];

        Self {
            phases,
            delta,
            pending: Pending::new(),
            st,
            log,
            themes,
            style: numeric,
            field,
            other_btn,
        }
    }

    fn selection(&mut self) -> NumSelection {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().limit.get(&lease).selection()
    }

    fn val(&mut self) -> Fixed {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().limit.committed(&lease)
    }

    fn live(&mut self) -> Fixed {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().limit.live(&lease)
    }

    fn text(&mut self) -> String {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().limit.text(&lease).to_owned()
    }

    fn dirty(&mut self) -> bool {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().limit.is_dirty(&lease)
    }

    fn error(&mut self) -> Option<NumError> {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().limit.error(&lease)
    }

    fn committed(&mut self) -> Vec<Fixed> {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().committed.get(&lease).clone()
    }

    fn bubbled(&mut self) -> Vec<Key> {
        let lease = self.phases.lease();
        lease.state(self.log).unwrap().keys.get(&lease).clone()
    }

    fn ring_paints(&self) -> Vec<Paint32> {
        let (quads, glyphs) = segment_records(&self.phases, self.field);
        assert_zero_literal_paints(&quads, &glyphs);
        let clear = Paint::CLEAR.word();
        let accent = slot_of(self.themes, Token::Accent);
        let danger = slot_of(self.themes, Token::Danger);
        quads
            .iter()
            .filter_map(|q| {
                (q.fill() == clear && (q.border() == accent || q.border() == danger))
                    .then_some(q.border())
            })
            .collect()
    }
}

#[test]
fn numfield_boundary_stepping_both_ways_and_shift_x5() {
    let mut rig = TicketRig::new(fx(295, 2), Some(two_tier_steps()), None, true, false, None);
    rig.phases.lease().focus(Some(rig.field));

    // 2.95 -> 3.00 -> 2.95 -> 3.00 -> 3.10 -> 3.00
    for (key, expected, text) in [
        (NamedKey::ArrowUp, fx(300, 2), "3.00"),
        (NamedKey::ArrowDown, fx(295, 2), "2.95"),
        (NamedKey::ArrowUp, fx(300, 2), "3.00"),
        (NamedKey::ArrowUp, fx(310, 2), "3.10"),
        (NamedKey::ArrowDown, fx(300, 2), "3.00"),
    ] {
        dispatch(
            &mut rig.phases,
            &mut rig.pending,
            &mut rig.delta,
            &[key_named(key, Modifiers::NONE, false)],
        );
        assert_eq!(rig.val(), expected);
        assert_eq!(rig.text(), text);
        assert!(!rig.dirty());
    }

    // Shift x5 across the 3.00 boundary both ways: 2.95 +5 ticks = 3.40; 3.10 -5 ticks = 2.80.
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(295, 2));
    });
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::SHIFT, false)],
    );
    assert_eq!(rig.val(), fx(340, 2));
    assert_eq!(rig.text(), "3.40");

    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(310, 2));
    });
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowDown, Modifiers::SHIFT, false)],
    );
    assert_eq!(rig.val(), fx(280, 2));
    assert_eq!(rig.text(), "2.80");

    assert_eq!(
        rig.committed(),
        vec![
            fx(300, 2),
            fx(295, 2),
            fx(300, 2),
            fx(310, 2),
            fx(300, 2),
            fx(340, 2),
            fx(280, 2),
        ]
    );
}

#[test]
fn numfield_snap_directions_and_1_step_and_3_step_schedules() {
    // 1-step schedule (0.05): verify Snap::Down, Snap::Up, Snap::Nearest.
    let one_step = Steps::uniform(fx(5, 2));
    assert_eq!(one_step.snap(fx(297, 2), Snap::Down), fx(295, 2));
    assert_eq!(one_step.snap(fx(297, 2), Snap::Up), fx(300, 2));
    assert_eq!(one_step.snap(fx(297, 2), Snap::Nearest), fx(295, 2));
    assert_eq!(one_step.snap(fx(298, 2), Snap::Nearest), fx(300, 2));
    // Exact midpoint rounds up.
    assert_eq!(one_step.snap(fx(2975, 3), Snap::Nearest), fx(3000, 3));

    // 3-step schedule: 0.01 below 1.00, 0.05 from 1.00, 0.10 from 3.00.
    let three = three_tier_steps();
    assert_eq!(three.snap(fx(994, 3), Snap::Down), fx(990, 3));
    assert_eq!(three.snap(fx(994, 3), Snap::Up), fx(1000, 3));
    assert_eq!(three.snap(fx(102, 2), Snap::Down), fx(100, 2));
    assert_eq!(three.snap(fx(102, 2), Snap::Up), fx(105, 2));
    assert_eq!(three.snap(fx(304, 2), Snap::Down), fx(300, 2));
    assert_eq!(three.snap(fx(304, 2), Snap::Up), fx(310, 2));
    assert_eq!(three.snap(fx(305, 2), Snap::Nearest), fx(310, 2));

    // Step through both boundaries live inside NumField.
    let mut rig = TicketRig::new(fx(99, 2), Some(three), None, false, false, None);
    rig.phases.lease().focus(Some(rig.field));
    for (key, expected) in [
        (NamedKey::ArrowUp, fx(100, 2)),
        (NamedKey::ArrowUp, fx(105, 2)),
        (NamedKey::ArrowDown, fx(100, 2)),
        (NamedKey::ArrowDown, fx(99, 2)),
    ] {
        dispatch(
            &mut rig.phases,
            &mut rig.pending,
            &mut rig.delta,
            &[key_named(key, Modifiers::NONE, false)],
        );
        assert_eq!(rig.val(), expected);
    }

    // Jump near 3.00 boundary and cross it too.
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(295, 2));
    });
    for (key, expected) in [
        (NamedKey::ArrowUp, fx(300, 2)),
        (NamedKey::ArrowUp, fx(310, 2)),
        (NamedKey::ArrowDown, fx(300, 2)),
        (NamedKey::ArrowDown, fx(295, 2)),
    ] {
        dispatch(
            &mut rig.phases,
            &mut rig.pending,
            &mut rig.delta,
            &[key_named(key, Modifiers::NONE, false)],
        );
        assert_eq!(rig.val(), expected);
    }
}

#[test]
fn numfield_schedule_change_while_focused_updates_error_ring_and_stepping() {
    let penny = Steps::uniform(fx(1, 2));
    let mut rig = TicketRig::new(fx(295, 2), Some(penny), None, true, false, None);
    rig.phases.lease().focus(Some(rig.field));
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &[]);

    // Type "2.97": valid on penny schedule -> focus ring is Neutral (Accent).
    let inputs = [
        cmd(Command::SelectAll),
        key_char(&mut rig.pending, "2"),
        key_char(&mut rig.pending, "."),
        key_char(&mut rig.pending, "9"),
        key_char(&mut rig.pending, "7"),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.text(), "2.97");
    assert_eq!(rig.error(), None);
    assert_eq!(
        rig.ring_paints(),
        vec![slot_of(rig.themes, Token::Accent)],
        "valid focused field draws Neutral FIELD_RING"
    );

    // Switch contract's Steps cell to 0.05/0.10 while still focused!
    rig.phases.lease().update(rig.st, |s, marks| {
        s.steps.set(marks, Some(two_tier_steps()));
    });
    let visits = step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(visits.lane(BUILD), 0, "schedule switch builds 0");
    assert_eq!(visits.lane(MEASURE), 0, "schedule switch measures 0");
    assert_eq!(visits.lane(PLACE), 0, "schedule switch places 0");
    assert_eq!(visits.lane(PAINT), 1, "schedule switch repaints field only");
    assert_eq!(
        rig.ring_paints(),
        vec![slot_of(rig.themes, Token::Danger)],
        "schedule change immediately flips FIELD_RING to Finish::Negative"
    );

    // Enter refuses off-step commit under new schedule.
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::Enter, Modifiers::NONE, false)],
    );
    assert_eq!(rig.error(), Some(NumError::OffStep));
    assert!(rig.committed().is_empty(), "off-step Enter must not commit");
    assert_eq!(rig.val(), fx(295, 2));

    // Up arrow steps off-step 2.97 onto the new 0.05/0.10 grid (3.00) and clears error ring!
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::NONE, false)],
    );
    assert_eq!(rig.val(), fx(300, 2));
    assert_eq!(rig.text(), "3.00");
    assert_eq!(rig.error(), None);
    assert_eq!(rig.committed(), vec![fx(300, 2)]);
    assert_eq!(
        rig.ring_paints(),
        vec![slot_of(rig.themes, Token::Accent)],
        "stepping onto valid grid restores Neutral FIELD_RING"
    );
}

#[test]
fn numfield_clamp_bounds_and_out_of_range_error() {
    let mut rig = TicketRig::new(
        fx(10, 2),
        Some(two_tier_steps()),
        Some((fx(5, 2), fx(500, 2))),
        true,
        false,
        None,
    );
    rig.phases.lease().focus(Some(rig.field));

    // Shift+Down clamps to min (0.05).
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowDown, Modifiers::SHIFT, false)],
    );
    assert_eq!(rig.val(), fx(5, 2));

    // Typing below min ("0.00") shows Negative FIELD_RING and refuses commit.
    let inputs = [
        cmd(Command::SelectAll),
        key_char(&mut rig.pending, "0"),
        key_char(&mut rig.pending, "."),
        key_char(&mut rig.pending, "0"),
        key_char(&mut rig.pending, "0"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.error(), Some(NumError::BelowMin));
    assert_eq!(rig.val(), fx(5, 2));
    assert_eq!(rig.ring_paints(), vec![slot_of(rig.themes, Token::Danger)]);

    // Typing above max ("5.10") shows Negative FIELD_RING and refuses commit.
    let inputs = [
        cmd(Command::SelectAll),
        key_char(&mut rig.pending, "5"),
        key_char(&mut rig.pending, "."),
        key_char(&mut rig.pending, "1"),
        key_char(&mut rig.pending, "0"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.error(), Some(NumError::AboveMax));
    assert_eq!(rig.val(), fx(5, 2));
    assert_eq!(rig.ring_paints(), vec![slot_of(rig.themes, Token::Danger)]);

    // Valid in-range on-step value commits cleanly.
    let inputs = [
        cmd(Command::SelectAll),
        key_char(&mut rig.pending, "4"),
        key_char(&mut rig.pending, "."),
        key_char(&mut rig.pending, "9"),
        key_char(&mut rig.pending, "0"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.val(), fx(490, 2));
    assert_eq!(rig.error(), None);

    // Shift+Up from 4.90 clamps to max (5.00).
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::SHIFT, false)],
    );
    assert_eq!(rig.val(), fx(500, 2));
}

/// Dispatches `inputs` 600 ms after the last batch (no multi-click, no hold).
fn keys(rig: &mut TicketRig, t: &mut Instant, inputs: &[Input]) {
    *t += Duration::from_millis(600);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        inputs,
        *t,
    );
}

/// A primary click at `at`, 600 ms after the last batch.
fn click(rig: &mut TicketRig, t: &mut Instant, at: Point, modifiers: Modifiers) {
    *t += Duration::from_millis(600);
    let up = *t + Duration::from_millis(20);
    let inputs = [down_at(at, modifiers, *t), up_at(at, up)];
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &inputs,
        up,
    );
}

/// F-645 (a): a step that cannot move a clean value (a press at a clamp
/// wall) commits nothing, by key, by Shift+key and by the stepper; the step
/// that reaches the wall, and a draft committed at the wall, commit once.
#[test]
fn numfield_press_at_each_clamp_wall_commits_nothing() {
    let (min, max) = (fx(5, 2), fx(500, 2));
    let mut rig = TicketRig::new(
        fx(490, 2),
        Some(two_tier_steps()),
        Some((min, max)),
        true,
        false,
        Some(180.0),
    );
    let b = bounds_of(&rig.phases, rig.field);
    let mid_y = 0.5 * (b[1] + b[3]);
    let plus_pt = Point::new(b[2] - 14.0, mid_y);
    let minus_pt = Point::new(b[2] - 42.0, mid_y);
    rig.phases.lease().focus(Some(rig.field));
    let mut t = Instant::now();

    // Positive control: the step onto the top wall commits once.
    let up = key_named(NamedKey::ArrowUp, Modifiers::NONE, false);
    keys(&mut rig, &mut t, &[up]);
    assert_eq!(rig.val(), max);
    assert_eq!(rig.committed(), vec![max], "the step onto the wall commits");

    // At the top wall: Up, Shift+Up and the `+` stepper (plain and Shift)
    // leave the value and commit nothing.
    for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
        keys(
            &mut rig,
            &mut t,
            &[key_named(NamedKey::ArrowUp, modifiers, false)],
        );
        click(&mut rig, &mut t, plus_pt, modifiers);
    }
    assert_eq!(rig.val(), max);
    assert_eq!(rig.text(), "5.00");
    assert_eq!(rig.committed(), vec![max], "no commit at the top wall");

    // A draft typed at the wall ("5" for 5.00) is committed by the step that
    // cannot move it: one commit, and the field is clean again.
    let inputs = [
        cmd(Command::SelectAll),
        key_char(&mut rig.pending, "5"),
        key_named(NamedKey::ArrowUp, Modifiers::NONE, false),
    ];
    keys(&mut rig, &mut t, &inputs);
    assert!(!rig.dirty());
    assert_eq!(
        rig.committed(),
        vec![max, max],
        "a draft at the wall commits once"
    );

    // The bottom wall: an app write puts the field there, then Down,
    // Shift+Down and the `-` stepper (plain and Shift) commit nothing.
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, min);
    });
    step_frame(&mut rig.phases, &mut rig.delta, false);
    for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
        keys(
            &mut rig,
            &mut t,
            &[key_named(NamedKey::ArrowDown, modifiers, false)],
        );
        click(&mut rig, &mut t, minus_pt, modifiers);
    }
    assert_eq!(rig.val(), min);
    assert_eq!(rig.text(), "0.05");
    assert_eq!(
        rig.committed(),
        vec![max, max],
        "no commit at the bottom wall"
    );

    // Positive control at the bottom: a step off the wall commits again.
    click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
    assert_eq!(rig.val(), fx(10, 2));
    assert_eq!(rig.committed(), vec![max, max, fx(10, 2)]);
}

/// A step from a draft that does not parse starts from the app's latest
/// value (`live`), not from the older committed one; at a wall it commits
/// nothing, since no draft turned into a value (nor does a draft Enter
/// would refuse).
#[test]
fn numfield_step_from_an_unparsable_draft_starts_at_the_app_value() {
    let mut rig = TicketRig::new(
        fx(310, 2),
        Some(two_tier_steps()),
        Some((fx(5, 2), fx(500, 2))),
        false,
        false,
        None,
    );
    rig.phases.lease().focus(Some(rig.field));
    let mut t = Instant::now();
    let up = key_named(NamedKey::ArrowUp, Modifiers::NONE, false);

    // Draft "-" (no number), then the app writes 3.50 under it.
    let inputs = [cmd(Command::SelectAll), key_char(&mut rig.pending, "-")];
    keys(&mut rig, &mut t, &inputs);
    assert!(rig.dirty());
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(350, 2));
    });
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!((rig.val(), rig.live()), (fx(310, 2), fx(350, 2)));
    // Up steps from 3.50, not from 3.10.
    keys(&mut rig, &mut t, &[up]);
    assert_eq!(rig.val(), fx(360, 2));
    assert_eq!(rig.committed(), vec![fx(360, 2)]);

    // At the top wall, Up from a draft that does not parse commits nothing
    // and shows the value again.
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(500, 2));
    });
    step_frame(&mut rig.phases, &mut rig.delta, false);
    let inputs = [cmd(Command::SelectAll), key_char(&mut rig.pending, "-")];
    keys(&mut rig, &mut t, &inputs);
    keys(&mut rig, &mut t, &[up]);
    assert_eq!(rig.val(), fx(500, 2));
    assert_eq!(rig.text(), "5.00");
    assert!(!rig.dirty());
    assert_eq!(rig.committed(), vec![fx(360, 2)], "no commit at the wall");

    // Nor from a number Enter would refuse (999 is over the 5.00 cap): the
    // step lands on the app's value and throws the draft away.
    let inputs = [
        cmd(Command::SelectAll),
        key_char(&mut rig.pending, "9"),
        key_char(&mut rig.pending, "9"),
        key_char(&mut rig.pending, "9"),
    ];
    keys(&mut rig, &mut t, &inputs);
    assert!(rig.error().is_some(), "Enter would refuse 999");
    keys(&mut rig, &mut t, &[up]);
    assert_eq!(rig.text(), "5.00");
    assert!(!rig.dirty());
    assert_eq!(
        rig.committed(),
        vec![fx(360, 2)],
        "no commit for a refused draft"
    );
}

#[test]
fn numfield_dirty_field_app_write_rule_and_paint_only_updates() {
    let mut rig = TicketRig::new(
        fx(295, 2),
        Some(two_tier_steps()),
        Some((fx(0, 2), fx(999_999, 2))),
        true,
        true,
        None,
    );

    // Clean app write applies immediately and marks Paint only (0 Build/Measure/Place).
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(310, 2));
    });
    let visits = step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(visits.lane(BUILD), 0);
    assert_eq!(visits.lane(MEASURE), 0);
    assert_eq!(visits.lane(PLACE), 0);
    assert_eq!(visits.lane(PAINT), 1);
    assert_eq!(rig.val(), fx(310, 2));
    assert_eq!(rig.live(), fx(310, 2));
    assert_eq!(rig.text(), "3.10");
    assert!(!rig.dirty());

    // User focuses and begins typing ("2.9") -> field is dirty.
    rig.phases.lease().focus(Some(rig.field));
    let inputs = [
        key_char(&mut rig.pending, "2"),
        key_char(&mut rig.pending, "."),
        key_char(&mut rig.pending, "9"),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert!(rig.dirty());
    assert_eq!(rig.text(), "2.9");

    // App write while dirty MUST NOT overwrite user's typing; updates `live()` only.
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(320, 2));
    });
    let visits = step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(visits.lane(BUILD), 0);
    assert_eq!(visits.lane(MEASURE), 0);
    assert_eq!(visits.lane(PLACE), 0);
    assert_eq!(rig.text(), "2.9", "user typing must never be overwritten");
    assert!(rig.dirty());
    assert_eq!(rig.val(), fx(310, 2));
    assert_eq!(rig.live(), fx(320, 2), "live row reflects latest app write");

    // Esc discards dirty draft, reveals live app value (3.20), and leaves focus.
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::Escape, Modifiers::NONE, false)],
    );
    assert!(!rig.dirty());
    assert_eq!(rig.val(), fx(320, 2));
    assert_eq!(rig.text(), "3.20");
    assert_eq!(rig.phases.focused(), None);
}

#[test]
fn numfield_paste_commas_malformed_and_refused_letters() {
    let mut rig = TicketRig::new(fx(100, 2), Some(two_tier_steps()), None, false, false, None);
    rig.phases.lease().focus(Some(rig.field));

    // Paste with grouping commas parses cleanly and commits.
    let inputs = [
        cmd(Command::SelectAll),
        paste_cmd(&mut rig.pending, "1,234.50"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.error(), None);
    assert_eq!(rig.val(), fx(123_450, 2));
    assert_eq!(rig.text(), "1234.50");
    assert_eq!(rig.committed(), vec![fx(123_450, 2)]);

    // Paste malformed ("1.2.3") shows Negative FIELD_RING and refuses commit.
    let inputs = [
        cmd(Command::SelectAll),
        paste_cmd(&mut rig.pending, "1.2.3"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.error(), Some(NumError::Parse));
    assert_eq!(rig.val(), fx(123_450, 2));
    assert_eq!(rig.committed().len(), 1);
    assert_eq!(rig.ring_paints(), vec![slot_of(rig.themes, Token::Danger)]);

    // Paste non-numeric ("abc") also errors and refuses commit.
    let inputs = [
        cmd(Command::SelectAll),
        paste_cmd(&mut rig.pending, "abc"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.error(), Some(NumError::Parse));
    assert_eq!(rig.committed().len(), 1);

    // Refused letter key ('B') does not alter text and returns Handled::No
    // (bubbles to root KEYS handler, matching MT-D2:215).
    let inputs = [key_char(&mut rig.pending, "B")];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.text(), "abc");
    assert_eq!(rig.bubbled(), vec![Key::Character('B')]);
}

#[test]
fn numfield_entry_mode_full_lifecycle() {
    let mut rig = TicketRig::new(
        fx(10, 0),
        Some(Steps::uniform(fx(1, 0))),
        Some((fx(1, 0), fx(999, 0))),
        true,
        true,
        None,
    );

    // Focus selects all ("10"); typing "37" replaces it.
    rig.phases.lease().focus(Some(rig.field));
    let inputs = [
        key_char(&mut rig.pending, "3"),
        key_char(&mut rig.pending, "7"),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.text(), "37");
    assert!(rig.dirty());

    // Enter commits 37, clears focus, and does NOT bubble Enter to root confirm!
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::Enter, Modifiers::NONE, false)],
    );
    assert_eq!(rig.val(), fx(37, 0));
    assert_eq!(rig.text(), "37");
    assert!(!rig.dirty());
    assert_eq!(rig.phases.focused(), None);
    assert_eq!(rig.committed(), vec![fx(37, 0)]);
    assert!(
        rig.bubbled().is_empty(),
        "Enter is the field's Enter, never also a ticket confirm"
    );

    // A held Enter repeat right after commit fires no confirm / second commit.
    // (Check both unfocused and if a repeat ever reached the focused field.)
    rig.phases.lease().focus(Some(rig.field));
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::Enter, Modifiers::NONE, true)],
    );
    assert_eq!(rig.committed(), vec![fx(37, 0)]);
    assert!(rig.bubbled().is_empty());

    // Esc restores 37 and clears focus.
    let inputs = [
        key_char(&mut rig.pending, "9"),
        key_char(&mut rig.pending, "9"),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.text(), "99");
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::Escape, Modifiers::NONE, false)],
    );
    assert_eq!(rig.val(), fx(37, 0));
    assert_eq!(rig.text(), "37");
    assert!(!rig.dirty());
    assert_eq!(rig.phases.focused(), None);
    assert_eq!(rig.committed(), vec![fx(37, 0)]);

    // Click to focus keeps select-all so typing "42" replaces "37".
    let b = bounds_of(&rig.phases, rig.field);
    let text_pt = Point::new(b[0] + 16.0, 0.5 * (b[1] + b[3]));
    let now = Instant::now();
    let inputs = [
        down_at(text_pt, Modifiers::NONE, now),
        up_at(text_pt, now),
        key_char(&mut rig.pending, "4"),
        key_char(&mut rig.pending, "2"),
    ];
    dispatch(&mut rig.phases, &mut rig.pending, &mut rig.delta, &inputs);
    assert_eq!(rig.phases.focused(), Some(rig.field));
    assert_eq!(rig.text(), "42");
    assert!(rig.dirty());

    // Clicking away onto a button reverts "42" -> "37": the button takes no
    // focus from a click, so the press focuses nothing and lands outside the
    // entry field, which leaves (`BLUR_OUTSIDE`, then FocusLost).
    let btn_b = bounds_of(&rig.phases, rig.other_btn);
    let btn_pt = Point::new(0.5 * (btn_b[0] + btn_b[2]), 0.5 * (btn_b[1] + btn_b[3]));
    let now2 = Instant::now();
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[down_at(btn_pt, Modifiers::NONE, now2), up_at(btn_pt, now2)],
    );
    assert_eq!(rig.phases.focused(), None, "the button takes no focus");
    assert_eq!(rig.text(), "37", "click away reverts uncommitted draft");
    assert!(!rig.dirty());
    assert_eq!(rig.committed(), vec![fx(37, 0)]);
}

/// In entry mode a step (key or stepper) edits the draft as typing does:
/// Enter commits once with the last value, Escape and a blur revert and
/// commit nothing.
#[test]
fn numfield_entry_mode_steps_edit_the_draft_until_enter() {
    let mut rig = TicketRig::new(
        fx(10, 0),
        Some(Steps::uniform(fx(1, 0))),
        Some((fx(1, 0), fx(999, 0))),
        true,
        true,
        Some(180.0),
    );
    let b = bounds_of(&rig.phases, rig.field);
    let plus_pt = Point::new(b[2] - 14.0, 0.5 * (b[1] + b[3]));
    let btn_b = bounds_of(&rig.phases, rig.other_btn);
    let btn_pt = Point::new(0.5 * (btn_b[0] + btn_b[2]), 0.5 * (btn_b[1] + btn_b[3]));
    let up = key_named(NamedKey::ArrowUp, Modifiers::NONE, false);
    let down = key_named(NamedKey::ArrowDown, Modifiers::NONE, false);
    let enter = key_named(NamedKey::Enter, Modifiers::NONE, false);
    let escape = key_named(NamedKey::Escape, Modifiers::NONE, false);
    let mut t = Instant::now();

    // Up, Up: the draft reads 12, all selected; nothing commits yet.
    rig.phases.lease().focus(Some(rig.field));
    keys(&mut rig, &mut t, &[up, up]);
    assert_eq!(rig.text(), "12");
    assert_eq!(rig.selection(), NumSelection::all(2));
    assert!(rig.dirty());
    assert_eq!(rig.val(), fx(10, 0));
    assert!(
        rig.committed().is_empty(),
        "a step in entry mode commits nothing"
    );
    // Enter commits once, with the last value, and leaves the field.
    keys(&mut rig, &mut t, &[enter]);
    assert_eq!(rig.committed(), vec![fx(12, 0)]);
    assert_eq!(rig.val(), fx(12, 0));
    assert!(!rig.dirty());
    assert_eq!(rig.phases.focused(), None);

    // Up, Up, a digit (it replaces the stepped draft), Escape: back to 12,
    // no commit.
    rig.phases.lease().focus(Some(rig.field));
    keys(&mut rig, &mut t, &[up, up]);
    assert_eq!(rig.text(), "14");
    let seven = key_char(&mut rig.pending, "7");
    keys(&mut rig, &mut t, &[seven]);
    assert_eq!(rig.text(), "7", "a digit replaces the stepped draft");
    keys(&mut rig, &mut t, &[escape]);
    assert_eq!(rig.text(), "12");
    assert!(!rig.dirty());
    assert_eq!(rig.phases.focused(), None);
    assert_eq!(rig.committed(), vec![fx(12, 0)], "Escape commits nothing");

    // Up, Up, then a click on the button (a press outside that focuses
    // nothing, so the field leaves): back to 12, no commit.
    rig.phases.lease().focus(Some(rig.field));
    keys(&mut rig, &mut t, &[up, up]);
    assert_eq!(rig.text(), "14");
    click(&mut rig, &mut t, btn_pt, Modifiers::NONE);
    assert_eq!(rig.phases.focused(), None);
    assert_eq!(rig.text(), "12");
    assert!(!rig.dirty());
    assert_eq!(rig.committed(), vec![fx(12, 0)], "a blur commits nothing");

    // Up then Down lands on the app's value: the field is clean again.
    rig.phases.lease().focus(Some(rig.field));
    keys(&mut rig, &mut t, &[up, down]);
    assert_eq!(rig.text(), "12");
    assert_eq!(rig.selection(), NumSelection::all(2));
    assert!(!rig.dirty());
    keys(&mut rig, &mut t, &[escape]);
    assert_eq!(rig.committed(), vec![fx(12, 0)]);

    // The stepper: two clicks on `+` focus the field and edit the draft; a
    // blur reverts them.
    click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
    click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
    assert_eq!(rig.phases.focused(), Some(rig.field));
    assert_eq!(rig.text(), "14");
    assert!(rig.dirty());
    assert_eq!(
        rig.committed(),
        vec![fx(12, 0)],
        "a stepper click commits nothing"
    );
    click(&mut rig, &mut t, btn_pt, Modifiers::NONE);
    assert_eq!(rig.text(), "12");
    assert_eq!(rig.committed(), vec![fx(12, 0)]);

    // A stepper click then Enter commits once.
    click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
    keys(&mut rig, &mut t, &[enter]);
    assert_eq!(rig.committed(), vec![fx(12, 0), fx(13, 0)]);
    assert_eq!(rig.val(), fx(13, 0));
    assert_eq!(rig.phases.focused(), None);
}

/// In entry mode a held `+` repeats into the draft: a move over the key at
/// the hold delay, then (a second press) the long press. Nothing commits,
/// and Escape after the release reverts all of it.
#[test]
fn numfield_entry_mode_stepper_hold_edits_the_draft() {
    let mut rig = TicketRig::new(
        fx(13, 0),
        Some(Steps::uniform(fx(1, 0))),
        Some((fx(1, 0), fx(999, 0))),
        true,
        true,
        Some(180.0),
    );
    let b = bounds_of(&rig.phases, rig.field);
    let plus_pt = Point::new(b[2] - 14.0, 0.5 * (b[1] + b[3]));
    let escape = key_named(NamedKey::Escape, Modifiers::NONE, false);
    let mut t = Instant::now();
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[down_at(plus_pt, Modifiers::NONE, t)],
        t,
    );
    assert_eq!(rig.text(), "14");
    let at = t + STEPPER_HOLD_DELAY;
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[move_at(plus_pt, at)],
        at,
    );
    assert_eq!(rig.text(), "15", "a move past the hold delay repeats");
    let at = at + Duration::from_millis(10);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[up_at(plus_pt, at)],
        at,
    );
    t = at + Duration::from_millis(600);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[down_at(plus_pt, Modifiers::NONE, t)],
        t,
    );
    assert_eq!(rig.text(), "16");
    let deadline = rig
        .phases
        .next_deadline()
        .expect("the stepper hold arms the long press");
    rig.phases.dispatch(&mut rig.pending, deadline);
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(rig.text(), "17", "the long press repeats");
    let at = deadline + Duration::from_millis(10);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[up_at(plus_pt, at)],
        at,
    );
    assert!(rig.dirty());
    assert!(rig.committed().is_empty(), "a hold commits nothing");
    t = at;
    keys(&mut rig, &mut t, &[escape]);
    assert_eq!(rig.text(), "13");
    assert!(!rig.dirty());
    assert!(rig.committed().is_empty());
}

/// Bounds are run-time data: `min > max` keeps the stricter cap,
/// `(max, max)`, and stops nothing.
#[test]
fn numfield_clamp_with_min_over_max_keeps_the_max() {
    let rig = TicketRig::new(fx(4, 0), None, None, false, false, None);
    let field = NumField::of(TicketState::limit(rig.st), rig.style).clamp(fx(5, 0), fx(3, 0));
    assert_eq!(field.clamp, Some((fx(3, 0), fx(3, 0))));
    let field = NumField::of(TicketState::limit(rig.st), rig.style).clamp(fx(3, 0), fx(5, 0));
    assert_eq!(field.clamp, Some((fx(3, 0), fx(5, 0))));
}

/// A clean app write keeps an entry field's select-all, so typing still
/// replaces the whole value; a field showing a caret keeps a caret.
#[test]
fn numfield_clean_app_write_keeps_select_all() {
    let mut rig = TicketRig::new(
        fx(10, 0),
        Some(Steps::uniform(fx(1, 0))),
        Some((fx(1, 0), fx(999, 0))),
        false,
        true,
        None,
    );
    let mut t = Instant::now();

    // Entry focus selects all; an app write lands while the field is clean.
    rig.phases.lease().focus(Some(rig.field));
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(rig.selection(), NumSelection::all(2));
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(250, 0));
    });
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(rig.text(), "250");
    assert_eq!(rig.selection(), NumSelection::all(3), "select-all survives");
    let inputs = [
        key_char(&mut rig.pending, "3"),
        key_char(&mut rig.pending, "7"),
        key_named(NamedKey::Enter, Modifiers::NONE, false),
    ];
    keys(&mut rig, &mut t, &inputs);
    assert_eq!(
        rig.committed(),
        vec![fx(37, 0)],
        "typing replaced the whole value"
    );

    // A caret stays a caret (at the end) through an app write.
    let mut rig = TicketRig::new(fx(10, 0), None, None, false, false, None);
    rig.phases.lease().focus(Some(rig.field));
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert!(rig.selection().is_caret());
    rig.phases.lease().update(rig.st, |s, marks| {
        s.limit.set(marks, fx(250, 0));
    });
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(rig.selection(), NumSelection::caret(3));
}

/// An app write of the value a focused, clean field already shows changes
/// nothing: a partial selection and a caret the user placed mid-text both
/// survive it, the next digit lands at the caret, and the write marks no
/// Paint. A feed that re-sets the same price every tick must not move the
/// caret under the user.
#[test]
fn numfield_unchanged_app_write_keeps_the_caret_and_selection() {
    fn app_write(rig: &mut TicketRig, value: Fixed) -> Visits {
        rig.phases.lease().update(rig.st, |s, marks| {
            s.limit.set(marks, value);
        });
        step_frame(&mut rig.phases, &mut rig.delta, false)
    }

    let mut rig = TicketRig::new(fx(1200, 2), None, None, false, false, Some(180.0));
    let mut t = Instant::now();
    rig.phases.lease().focus(Some(rig.field));
    step_frame(&mut rig.phases, &mut rig.delta, false);

    // Positive control: a write of a new value repaints the field.
    let visits = app_write(&mut rig, fx(1250, 2));
    assert_eq!(visits.lane(PAINT), 1, "a changed app write marks Paint");
    assert_eq!(rig.text(), "12.50");

    // Shift+Left twice selects "50"; the same value written again keeps it.
    let shift_left = key_named(NamedKey::ArrowLeft, Modifiers::SHIFT, false);
    keys(&mut rig, &mut t, &[shift_left, shift_left]);
    let partial = NumSelection { anchor: 5, head: 3 };
    assert_eq!(rig.selection(), partial);
    let visits = app_write(&mut rig, fx(1250, 2));
    assert_eq!(
        visits.lane(PAINT),
        0,
        "an unchanged app write marks no Paint"
    );
    assert_eq!(rig.selection(), partial, "the partial selection survives");

    // A caret between "12" and ".50" stays there through the same write.
    let inputs = [
        key_named(NamedKey::Home, Modifiers::NONE, false),
        key_named(NamedKey::ArrowRight, Modifiers::NONE, false),
        key_named(NamedKey::ArrowRight, Modifiers::NONE, false),
    ];
    keys(&mut rig, &mut t, &inputs);
    assert_eq!(rig.selection(), NumSelection::caret(2));
    let visits = app_write(&mut rig, fx(1250, 2));
    assert_eq!(
        visits.lane(PAINT),
        0,
        "an unchanged app write marks no Paint"
    );
    assert_eq!(rig.selection(), NumSelection::caret(2), "the caret stays");
    assert!(!rig.dirty());

    // The next digit lands at the caret, not at the end.
    let seven = key_char(&mut rig.pending, "7");
    keys(&mut rig, &mut t, &[seven]);
    assert_eq!(rig.text(), "127.50", "the digit lands at the caret");
}

/// A right click focuses an entry field (select-all); the left click after
/// it is a new press and places a caret. Only the primary press that gave
/// the focus keeps the select-all.
#[test]
fn entry_fields_keep_select_all_only_for_the_press_that_focused_them() {
    // NumField.
    let mut rig = TicketRig::new(fx(1234, 0), None, None, false, true, Some(180.0));
    let b = bounds_of(&rig.phases, rig.field);
    let text_pt = Point::new(b[0] + 16.0, 0.5 * (b[1] + b[3]));
    let mut t = Instant::now();
    let right = press(Pointer::Secondary, text_pt, t);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &right,
        t + Duration::from_millis(20),
    );
    assert_eq!(rig.phases.focused(), Some(rig.field));
    assert_eq!(rig.selection(), NumSelection::all(4));
    click(&mut rig, &mut t, text_pt, Modifiers::NONE);
    assert!(rig.selection().is_caret(), "the left click places a caret");
    // Control: a left click that gives the focus keeps the select-all.
    rig.phases.lease().focus(None);
    step_frame(&mut rig.phases, &mut rig.delta, false);
    click(&mut rig, &mut t, text_pt, Modifiers::NONE);
    assert_eq!(rig.selection(), NumSelection::all(4));

    // Entry TextField.
    let (cfg, _, plain) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| TextEntryState {
            symbol: FieldState::with_text(cx, "AAPL"),
            plain: FieldState::with_text(cx, "NOTE"),
            submits: cx.local(Vec::new()),
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(TextEntryScreen { st, style: plain }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    type EntryBody =
        TextFieldBody<Lens<TextEntryState, FieldState>, (), Action<TextEntryState, (), ()>>;
    let entry_node = nodes_of::<EntryBody>(&phases)[0];
    let b = bounds_of(&phases, entry_node);
    let mid = Point::new(0.5 * (b[0] + b[2]), 0.5 * (b[1] + b[3]));
    let selected = |phases: &mut Phases| {
        let lease = phases.lease();
        lease
            .state(st)
            .unwrap()
            .symbol
            .get(&lease)
            .selected_text()
            .to_owned()
    };
    t += Duration::from_millis(600);
    let right = press(Pointer::Secondary, mid, t);
    let up = t + Duration::from_millis(20);
    dispatch_at(&mut phases, &mut pending, &mut delta, &right, up);
    assert_eq!(phases.focused(), Some(entry_node));
    assert_eq!(selected(&mut phases), "AAPL");
    t += Duration::from_millis(600);
    let left = press(Pointer::Primary, mid, t);
    let up = t + Duration::from_millis(20);
    dispatch_at(&mut phases, &mut pending, &mut delta, &left, up);
    assert_eq!(selected(&mut phases), "", "the left click places a caret");
    // Control: a left click that gives the focus keeps the select-all.
    phases.lease().focus(None);
    step_frame(&mut phases, &mut delta, false);
    t += Duration::from_millis(600);
    let left = press(Pointer::Primary, mid, t);
    let up = t + Duration::from_millis(20);
    dispatch_at(&mut phases, &mut pending, &mut delta, &left, up);
    assert_eq!(selected(&mut phases), "AAPL");
}

/// At scale 1 (whole-pixel digit pitch) on the landed numeric table, the
/// caret NumField places from its own stops sits on the digit the core
/// painted, a click between two digits puts the caret between them, and a
/// drag selects the digits it crosses.
#[test]
fn numfield_caret_follows_the_painted_digits_at_scale_one() {
    let mut rig = TicketRig::new(fx(123_456_789, 2), None, None, false, false, Some(240.0));
    rig.phases.set_viewport(360, 200, 1.0);
    wait_for_numeric(&mut rig.phases, rig.style);
    step_frame(&mut rig.phases, &mut rig.delta, true);
    assert_eq!(rig.text(), "1234567.89");
    let b = bounds_of(&rig.phases, rig.field);
    let mid_y = 0.5 * (b[1] + b[3]);
    let caret_paint = slot_of(rig.themes, Token::Accent);
    let soft = slot_of(rig.themes, Token::AccentSoft);
    let mut t = Instant::now();

    // The glyph origins, in the row's units (the node's own while the text
    // fits and nothing scrolls).
    let (_, glyphs) = segment_records(&rig.phases, rig.field);
    let xs: Vec<f32> = glyphs.iter().map(|g| g.origin[0]).collect();
    assert_eq!(xs.len(), 10, "one glyph per byte");
    let pitch = xs[1] - xs[0];
    assert!(pitch > 2.0, "digits have a pitch: {xs:?}");
    // A point a quarter pitch right of glyph `k`'s left edge: the nearest
    // caret stop is `k`.
    let at = |k: usize| Point::new(b[0] + xs[k] + 0.25 * pitch, mid_y);

    let mut carets = vec![xs[0]];
    for (k, &x) in xs.iter().enumerate().skip(1) {
        click(&mut rig, &mut t, at(k), Modifiers::NONE);
        assert_eq!(
            rig.selection(),
            NumSelection::caret(u8::try_from(k).unwrap()),
            "a click on glyph {k}'s left quarter puts the caret before it"
        );
        let (quads, _) = segment_records(&rig.phases, rig.field);
        let caret: Vec<[f32; 4]> = quads
            .iter()
            .filter(|q| q.fill() == caret_paint && q.rect[2] - q.rect[0] <= 2.0)
            .map(|q| q.rect)
            .collect();
        assert_eq!(caret.len(), 1, "one caret quad: {caret:?}");
        assert!(
            (caret[0][0] - x).abs() <= 1.0,
            "the caret before glyph {k} sits at its left edge: caret {:?}, glyph x {x}",
            caret[0],
        );
        carets.push(caret[0][0]);
    }
    // Whole-pixel pitch both ways: each caret step equals the painted
    // digits' step exactly, so no drift builds up along the number.
    let steps = carets.windows(2).zip(xs.windows(2)).enumerate().skip(1);
    for (k, (caret, glyph)) in steps {
        let (caret_step, glyph_step) = (caret[1] - caret[0], glyph[1] - glyph[0]);
        assert!(
            (caret_step - glyph_step).abs() <= 0.01,
            "caret step {caret_step} vs glyph step {glyph_step} before glyph {}: \
             carets {carets:?}, glyph xs {xs:?}",
            k + 1
        );
    }

    // A drag from glyph 2 to glyph 6 selects bytes 2..6 and paints them.
    t += Duration::from_millis(600);
    let inputs = [
        down_at(at(2), Modifiers::NONE, t),
        move_at(at(4), t + Duration::from_millis(16)),
        move_at(at(6), t + Duration::from_millis(32)),
        up_at(at(6), t + Duration::from_millis(48)),
    ];
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &inputs,
        t + Duration::from_millis(48),
    );
    assert_eq!(rig.selection(), NumSelection { anchor: 2, head: 6 });
    let (quads, _) = segment_records(&rig.phases, rig.field);
    let band: Vec<[f32; 4]> = quads
        .iter()
        .filter(|q| q.fill() == soft)
        .map(|q| q.rect)
        .collect();
    assert_eq!(band.len(), 1, "one selection band: {band:?}");
    assert!(
        (band[0][0] - xs[2]).abs() <= 1.0 && (band[0][2] - xs[6]).abs() <= 1.0,
        "the band spans glyphs 2 to 5: band {:?}, glyph xs {xs:?}",
        band[0]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end stepper click, 400 ms hold repeat, stationary LongPress, and narrow-hide sequence"
)]
fn numfield_stepper_click_400ms_hold_repeat_and_narrow_hide() {
    // Not in entry mode: each step commits at once (entry-mode steps edit
    // the draft; see `numfield_entry_mode_steps_edit_the_draft_until_enter`).
    let mut rig = TicketRig::new(
        fx(295, 2),
        Some(two_tier_steps()),
        None,
        true,
        false,
        Some(180.0),
    );
    let b = bounds_of(&rig.phases, rig.field);
    let mid_y = 0.5 * (b[1] + b[3]);
    // Plus micro key sits near the right edge; minus micro key sits just left of it.
    let plus_pt = Point::new(b[2] - 14.0, mid_y);
    let minus_pt = Point::new(b[2] - 42.0, mid_y);

    // Click `+`: steps 2.95 -> 3.00 and keeps focus on the field.
    let t0 = Instant::now();
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[
            down_at(plus_pt, Modifiers::NONE, t0),
            up_at(plus_pt, t0 + Duration::from_millis(20)),
        ],
        t0 + Duration::from_millis(20),
    );
    assert_eq!(rig.val(), fx(300, 2));
    assert_eq!(rig.phases.focused(), Some(rig.field));

    // Click `-`: steps 3.00 -> 2.95.
    let t1 = t0 + Duration::from_millis(50);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[
            down_at(minus_pt, Modifiers::NONE, t1),
            up_at(minus_pt, t1 + Duration::from_millis(20)),
        ],
        t1 + Duration::from_millis(20),
    );
    assert_eq!(rig.val(), fx(295, 2));

    // Pointer-hold auto-repeat after 400 ms on `+`:
    let t2 = t1 + Duration::from_millis(100);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[down_at(plus_pt, Modifiers::NONE, t2)],
        t2,
    );
    assert_eq!(rig.val(), fx(300, 2), "initial press steps once");

    // Before 400 ms: no repeat yet.
    let t_before = t2 + Duration::from_millis(300);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[move_at(plus_pt, t_before)],
        t_before,
    );
    assert_eq!(rig.val(), fx(300, 2), "no repeat before 400 ms");

    // At 400 ms: first auto-repeat fires (+1 -> 3.10).
    let t_at = t2 + STEPPER_HOLD_DELAY;
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[move_at(plus_pt, t_at)],
        t_at,
    );
    assert_eq!(rig.val(), fx(310, 2), "auto-repeat fires at 400 ms");

    // After repeat interval: fires again (+1 -> 3.20).
    let t_next = t_at + STEPPER_REPEAT_INTERVAL;
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[move_at(plus_pt, t_next)],
        t_next,
    );
    assert_eq!(rig.val(), fx(320, 2), "subsequent repeat fires");

    // Release stops auto-repeat.
    let t_up = t_next + Duration::from_millis(10);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[up_at(plus_pt, t_up)],
        t_up,
    );

    // Stationary hold with zero moves: GESTURES arms LongPress deadline and repeats!
    let t3 = t_up + Duration::from_millis(100);
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[down_at(plus_pt, Modifiers::NONE, t3)],
        t3,
    );
    assert_eq!(rig.val(), fx(330, 2));
    let deadline = rig
        .phases
        .next_deadline()
        .expect("stepper hold arms LongPress deadline via GESTURES");
    rig.phases.dispatch(&mut rig.pending, deadline);
    step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(rig.val(), fx(340, 2), "stationary LongPress fires repeat");
    dispatch_at(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[up_at(plus_pt, deadline + Duration::from_millis(10))],
        deadline + Duration::from_millis(10),
    );

    // Narrow width hides stepper micro keys while Up/Down still step.
    let (wide_quads, wide_glyphs) = segment_records(&rig.phases, rig.field);
    let mut narrow = TicketRig::new(
        fx(295, 2),
        Some(two_tier_steps()),
        None,
        true,
        false,
        Some(64.0),
    );
    let (narrow_quads, narrow_glyphs) = segment_records(&narrow.phases, narrow.field);
    assert!(
        narrow_quads.len() < wide_quads.len(),
        "narrow NumField hides MicroKey quads: narrow={} wide={}",
        narrow_quads.len(),
        wide_quads.len()
    );
    assert!(
        narrow_glyphs.len() < wide_glyphs.len(),
        "narrow NumField hides '-'/'+' glyphs: narrow={} wide={}",
        narrow_glyphs.len(),
        wide_glyphs.len()
    );
    // Up/Down still step on the narrow field.
    narrow.phases.lease().focus(Some(narrow.field));
    dispatch(
        &mut narrow.phases,
        &mut narrow.pending,
        &mut narrow.delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::NONE, false)],
    );
    assert_eq!(narrow.val(), fx(300, 2));
}

/// A stepper field at its natural width (no `.width`) shows its keys: a
/// 1-to-3-digit clamp range measures narrower than the text room the keys
/// need, so Measure keeps that room, and a click on `+` steps the value and
/// commits once, at device scale 1 and 2.
#[test]
fn numfield_stepper_at_its_natural_width_shows_and_hits_its_keys() {
    for scale in [1.0, 2.0] {
        for max in [99, 999] {
            let mut rig = TicketRig::at_scale(
                fx(5, 0),
                None,
                Some((fx(1, 0), fx(max, 0))),
                true,
                false,
                None,
                scale,
            );
            let b = bounds_of(&rig.phases, rig.field);
            let width = b[2] - b[0];
            assert!(
                width < 120.0,
                "scale {scale}, clamp(1, {max}): the field keeps its natural width, {width} pt"
            );
            let plus_pt = Point::new(b[2] - 14.0, 0.5 * (b[1] + b[3]));
            let mut t = Instant::now();
            click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
            assert_eq!(
                rig.val(),
                fx(6, 0),
                "scale {scale}, clamp(1, {max}): `+` steps 5 to 6"
            );
            assert_eq!(
                rig.committed(),
                vec![fx(6, 0)],
                "scale {scale}, clamp(1, {max}): one commit"
            );
        }
    }
}

/// The stepper keys hide one device pixel below the text room they need,
/// not at it: each edge of the layout is snapped, so a field one device
/// pixel narrower than its natural width still shows and hits its keys,
/// and a field two device pixels narrower does not.
#[test]
fn numfield_stepper_keys_allow_one_device_pixel_of_slack() {
    let rig = |width: Option<f32>, scale: f32| {
        TicketRig::at_scale(
            fx(5, 0),
            None,
            Some((fx(1, 0), fx(99, 0))),
            true,
            false,
            width,
            scale,
        )
    };
    let plus_steps = |mut rig: TicketRig| {
        let b = bounds_of(&rig.phases, rig.field);
        let plus_pt = Point::new(b[2] - 14.0, 0.5 * (b[1] + b[3]));
        let mut t = Instant::now();
        click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
        let stepped = rig.val() == fx(6, 0);
        let commits = if stepped { vec![fx(6, 0)] } else { Vec::new() };
        assert_eq!(
            rig.committed(),
            commits,
            "a step commits once, no step none"
        );
        stepped
    };
    for scale in [1.0, 2.0] {
        let natural = {
            let r = rig(None, scale);
            let b = bounds_of(&r.phases, r.field);
            b[2] - b[0]
        };
        let px = 1.0 / scale;
        assert!(
            plus_steps(rig(Some(natural - px), scale)),
            "scale {scale}: one device pixel under {natural} pt still shows the keys"
        );
        assert!(
            !plus_steps(rig(Some(natural - 2.0 * px), scale)),
            "scale {scale}: two device pixels under {natural} pt hides the keys"
        );
    }
}

#[test]
fn numfield_blocked_is_look_only_and_stale_uses_muted_dim_ink() {
    let mut rig = TicketRig::new(fx(295, 2), Some(two_tier_steps()), None, true, false, None);
    let strong = slot_of(rig.themes, Token::TextStrong);
    let muted = slot_of(rig.themes, Token::MutedDim);

    // Normal: text digits ("2.95", 4 glyphs) and stepper keys ("-", "+") draw in TextStrong.
    let (_, glyphs_normal) = segment_records(&rig.phases, rig.field);
    assert_eq!(glyphs_normal.len(), 6, "2 stepper glyphs + 4 price digits");
    assert!(
        glyphs_normal.iter().all(|g| g.color() == strong),
        "clean enabled text and stepper keys use TextStrong"
    );

    // Stale: switches the 4 price-digit glyphs to MutedDim with 0 Build/Measure/Place
    // (stepper keys remain interactive TextStrong).
    rig.phases.lease().update(rig.st, |s, marks| {
        s.stale.set(marks, true);
    });
    let visits = step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(visits.lane(BUILD), 0);
    assert_eq!(visits.lane(MEASURE), 0);
    assert_eq!(visits.lane(PLACE), 0);
    assert_eq!(visits.lane(PAINT), 1);
    let (_, glyphs_stale) = segment_records(&rig.phases, rig.field);
    assert_eq!(glyphs_stale.len(), 6);
    assert!(
        glyphs_stale[2..].iter().all(|g| g.color() == muted),
        "stale price digits draw in MutedDim"
    );
    assert!(
        glyphs_stale[..2].iter().all(|g| g.color() == strong),
        "stepper keys keep normal ink while price source is stale"
    );

    // Clear stale, enable blocked: look changes (MutedDim + State::Blocked) while staying interactive!
    rig.phases.lease().update(rig.st, |s, marks| {
        s.stale.set(marks, false);
        s.blocked.set(marks, true);
    });
    let visits = step_frame(&mut rig.phases, &mut rig.delta, false);
    assert_eq!(visits.lane(BUILD), 0);
    assert_eq!(visits.lane(MEASURE), 0);
    assert_eq!(visits.lane(PLACE), 0);
    let (_, glyphs_blocked) = segment_records(&rig.phases, rig.field);
    assert!(glyphs_blocked.iter().all(|g| g.color() == muted));

    // Blocked is look-only: focus and arrow step still work!
    rig.phases.lease().focus(Some(rig.field));
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::NONE, false)],
    );
    assert_eq!(rig.val(), fx(300, 2));
    assert_eq!(rig.committed(), vec![fx(300, 2)]);
}

// ---------------------------------------------------------------------------
// 4. LensAtMut source (array of NumFieldState inside a state! struct)
// ---------------------------------------------------------------------------

kui_core::state! {
    struct MultiLegState {
        prices: [NumFieldState; 2],
    }
}

fn leg_get(state: &MultiLegState, at: u32) -> &NumFieldState {
    &state.prices[at as usize]
}

fn leg_get_mut(state: &mut MultiLegState, at: u32) -> &mut NumFieldState {
    &mut state.prices[at as usize]
}

#[derive(PartialEq)]
struct MultiLegView {
    st: StateId<MultiLegState>,
    style: StyleId,
}

impl Component for MultiLegView {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            ui.add(
                NumField::of(LensAtMut::new(self.st, leg_get, leg_get_mut, 0), self.style)
                    .steps(two_tier_steps()),
            );
            ui.add(
                NumField::of(LensAtMut::new(self.st, leg_get, leg_get_mut, 1), self.style)
                    .steps(two_tier_steps()),
            );
        });
    }
}

#[test]
fn numfield_lens_at_mut_binds_independent_array_elements() {
    let (cfg, numeric, _) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| MultiLegState {
            prices: [
                NumFieldState::new(cx, fx(295, 2)),
                NumFieldState::new(cx, fx(500, 2)),
            ],
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(MultiLegView { st, style: numeric }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    type LegBody = NumFieldBody<LensAtMut<MultiLegState, NumFieldState>, Steps>;
    let nodes = nodes_of::<LegBody>(&phases);
    assert_eq!(nodes.len(), 2);

    phases.lease().focus(Some(nodes[0]));
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::NONE, false)],
    );
    phases.lease().focus(Some(nodes[1]));
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[key_named(NamedKey::ArrowDown, Modifiers::NONE, false)],
    );

    let lease = phases.lease();
    let s = lease.state(st).unwrap();
    assert_eq!(s.prices[0].committed(&lease), fx(300, 2));
    assert_eq!(s.prices[1].committed(&lease), fx(490, 2));

    // Verify zero literal colours on both.
    for &node in &nodes {
        let (q, g) = segment_records(&phases, node);
        assert_zero_literal_paints(&q, &g);
    }
}

#[test]
fn numfield_exact_integer_precision_fixed_sizing_and_disabled() {
    // 1. Exact integer precision past f64's 53-bit mantissa (2^53 + 1 = 9_007_199_254_740_993):
    //    any f64 round-trip (even with `.round()`) loses the unit digit!
    let beyond_f64 = fx(9_007_199_254_740_993, 2);
    let mut rig = TicketRig::new(
        beyond_f64,
        Some(Steps::uniform(fx(1, 2))),
        None,
        false,
        false,
        None,
    );
    rig.phases.lease().focus(Some(rig.field));
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowUp, Modifiers::NONE, false)],
    );
    assert_eq!(rig.val(), fx(9_007_199_254_740_994, 2));
    assert_eq!(rig.text(), "90071992547409.94");
    dispatch(
        &mut rig.phases,
        &mut rig.pending,
        &mut rig.delta,
        &[key_named(NamedKey::ArrowDown, Modifiers::NONE, false)],
    );
    assert_eq!(rig.val(), beyond_f64);
    assert_eq!(rig.text(), "90071992547409.93");

    // 2. Fixed sizing from clamp's widest value: box width stays invariant across
    //    short ("0.05") and wide ("9999.99") values.
    let mut sized = TicketRig::new(
        fx(5, 2),
        Some(two_tier_steps()),
        Some((fx(5, 2), fx(999_999, 2))),
        true,
        false,
        None,
    );
    let rect_small = sized.phases.rect(sized.field).expect("rect");
    sized.phases.lease().update(sized.st, |s, marks| {
        s.limit.set(marks, fx(999_999, 2));
    });
    let visits = step_frame(&mut sized.phases, &mut sized.delta, false);
    assert_eq!(visits.lane(MEASURE), 0);
    assert_eq!(visits.lane(PLACE), 0);
    let rect_large = sized.phases.rect(sized.field).expect("rect");
    assert_eq!(rect_small, rect_large, "clamp-derived width never jumps");

    // 3. Disabled NumField ignores clicks and keys and never fires on_commit.
    let (cfg, numeric, _) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 160, 2.0);
    let (st, log, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| TicketState {
            limit: NumFieldState::new(cx, fx(295, 2)),
            steps: cx.local(Some(two_tier_steps())),
            blocked: cx.local(false),
            stale: cx.local(false),
            committed: cx.local(Vec::new()),
        });
        let log = lease.insert_state(|cx| BubbleLog {
            keys: cx.local(Vec::new()),
        });
        (st, log, themes)
    };
    let mut phases = unrooted.root(BubbleTicketRoot {
        inner: themes.root(TicketView {
            st,
            style: numeric,
            clamp: None,
            stepper: true,
            entry: true,
            width: None,
            enabled: false,
        }),
        log,
    });
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    let node = nodes_of::<TicketNumBody>(&phases)[0];
    let b = bounds_of(&phases, node);
    let plus_pt = Point::new(b[2] - 14.0, 0.5 * (b[1] + b[3]));
    let now = Instant::now();
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            down_at(plus_pt, Modifiers::NONE, now),
            up_at(plus_pt, now),
            key_named(NamedKey::ArrowUp, Modifiers::NONE, false),
        ],
    );
    assert_eq!(phases.focused(), None);
    let lease = phases.lease();
    assert_eq!(lease.state(st).unwrap().limit.committed(&lease), fx(295, 2));
    assert!(lease.state(st).unwrap().committed.get(&lease).is_empty());
}

// ---------------------------------------------------------------------------
// Click focus and outside presses on a NumField and an entry TextField
// ---------------------------------------------------------------------------

/// A click on a NumField focuses it; a click on a button then leaves the
/// focus, and the draft, on the field (a field that does not leave on
/// commit has no outside-press rule).
#[test]
fn a_click_focuses_a_numfield_and_a_button_click_leaves_the_focus_there() {
    let mut rig = TicketRig::new(fx(37, 0), None, None, false, false, Some(180.0));
    let mut t = Instant::now();
    let b = bounds_of(&rig.phases, rig.field);
    let field_pt = Point::new(b[0] + 16.0, 0.5 * (b[1] + b[3]));
    let btn_b = bounds_of(&rig.phases, rig.other_btn);
    let btn_pt = Point::new(0.5 * (btn_b[0] + btn_b[2]), 0.5 * (btn_b[1] + btn_b[3]));

    click(&mut rig, &mut t, field_pt, Modifiers::NONE);
    assert_eq!(rig.phases.focused(), Some(rig.field));
    let inputs = [
        key_char(&mut rig.pending, "4"),
        key_char(&mut rig.pending, "2"),
    ];
    keys(&mut rig, &mut t, &inputs);
    assert!(rig.dirty());
    let draft = rig.text();

    click(&mut rig, &mut t, btn_pt, Modifiers::NONE);
    assert_eq!(
        rig.phases.focused(),
        Some(rig.field),
        "a button takes no focus from a click"
    );
    assert_eq!(rig.text(), draft, "the draft stays");
    assert!(rig.dirty());
}

/// An entry NumField, focused and dirty, leaves on a press in empty space
/// (it focuses nothing and lands outside the field), and the draft reverts;
/// a press on its own stepper keeps the focus and steps the draft.
#[test]
fn an_entry_numfield_leaves_on_a_press_in_empty_space_and_keeps_its_stepper() {
    let mut rig = TicketRig::new(
        fx(37, 0),
        Some(Steps::uniform(fx(1, 0))),
        Some((fx(1, 0), fx(999, 0))),
        true,
        true,
        Some(180.0),
    );
    let mut t = Instant::now();
    let b = bounds_of(&rig.phases, rig.field);
    let plus_pt = Point::new(b[2] - 14.0, 0.5 * (b[1] + b[3]));
    let btn_b = bounds_of(&rig.phases, rig.other_btn);
    // Below the button, inside the window: no node but the root is there.
    let empty = Point::new(300.0, btn_b[3] + 20.0);
    assert!(empty.y < 200.0, "the empty point is inside the viewport");

    rig.phases.lease().focus(Some(rig.field));
    let inputs = [
        key_char(&mut rig.pending, "4"),
        key_char(&mut rig.pending, "2"),
    ];
    keys(&mut rig, &mut t, &inputs);
    assert_eq!(rig.text(), "42");

    click(&mut rig, &mut t, plus_pt, Modifiers::NONE);
    assert_eq!(
        rig.phases.focused(),
        Some(rig.field),
        "its stepper keeps it"
    );
    assert_eq!(rig.text(), "43");
    assert!(rig.dirty());

    click(&mut rig, &mut t, empty, Modifiers::NONE);
    assert_eq!(rig.phases.focused(), None, "an outside press leaves");
    assert_eq!(rig.text(), "37", "and the draft reverts");
    assert!(!rig.dirty());
    assert!(rig.committed().is_empty(), "nothing commits");
}

/// An entry `TextField`, focused by a click and edited, leaves on a press in
/// empty space and its text reverts; a plain `TextField` keeps the focus on
/// the same press, as it sets no `BLUR_OUTSIDE`.
#[test]
fn an_entry_text_field_leaves_on_a_press_in_empty_space_and_a_plain_one_stays() {
    let (cfg, _, plain) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| TextEntryState {
            symbol: FieldState::with_text(cx, "alpha"),
            plain: FieldState::with_text(cx, "note"),
            submits: cx.local(Vec::new()),
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(TextEntryScreen { st, style: plain }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    type EntryBody =
        TextFieldBody<Lens<TextEntryState, FieldState>, (), Action<TextEntryState, (), ()>>;
    type PlainBody = TextFieldBody<Lens<TextEntryState, FieldState>, (), ()>;
    let entry_node = nodes_of::<EntryBody>(&phases)[0];
    let plain_node = nodes_of::<PlainBody>(&phases)[0];
    let btn = nodes_of::<kui_widgets::ButtonBody<(), ()>>(&phases)[0];
    let mid = |phases: &Phases, node| {
        let b = bounds_of(phases, node);
        Point::new(0.5 * (b[0] + b[2]), 0.5 * (b[1] + b[3]))
    };
    // Below the button, inside the window: no node but the root is there.
    let empty = Point::new(300.0, bounds_of(&phases, btn)[3] + 20.0);
    assert!(empty.y < 200.0, "the empty point is inside the viewport");
    let now = Instant::now();
    let press = |at: Point| [down_at(at, Modifiers::NONE, now), up_at(at, now)];

    let at = mid(&phases, entry_node);
    dispatch(&mut phases, &mut pending, &mut delta, &press(at));
    assert_eq!(phases.focused(), Some(entry_node), "a click focuses it");
    let typed = [
        key_char(&mut pending, "b"),
        key_char(&mut pending, "e"),
        key_char(&mut pending, "t"),
        key_char(&mut pending, "a"),
    ];
    dispatch(&mut phases, &mut pending, &mut delta, &typed);
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "beta");
    }
    dispatch(&mut phases, &mut pending, &mut delta, &press(empty));
    assert_eq!(phases.focused(), None, "an outside press leaves");
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().symbol.text(&lease), "alpha");
        assert!(lease.state(st).unwrap().submits.get(&lease).is_empty());
    }

    let at = mid(&phases, plain_node);
    dispatch(&mut phases, &mut pending, &mut delta, &press(at));
    assert_eq!(phases.focused(), Some(plain_node), "a click focuses it");
    let typed = [key_char(&mut pending, "!")];
    dispatch(&mut phases, &mut pending, &mut delta, &typed);
    dispatch(&mut phases, &mut pending, &mut delta, &press(empty));
    assert_eq!(phases.focused(), Some(plain_node), "a plain field stays");
    {
        let lease = phases.lease();
        assert_eq!(lease.state(st).unwrap().plain.text(&lease).len(), 5);
    }
}

// ---------------------------------------------------------------------------
// Plain-key hotkeys and a focused NumField (the N2 verdict)
// ---------------------------------------------------------------------------

/// A hotkey node with a plain-key row for every character, as the input
/// contract's keyboard rows are by default (they skip while text has the
/// keys): at the last stop it fires an unmodified character only while the
/// focus does not take text, and records each one it sees.
struct PlainKeyHotkeys {
    seen: std::sync::Arc<std::sync::Mutex<Vec<(char, bool)>>>,
    fired: std::sync::Arc<std::sync::Mutex<Vec<char>>>,
}

/// A root that takes nothing, for the hotkey node to sit below: the node
/// is a leaf, never a root (MT-D2 §3.1).
struct BareRoot;

impl Body for BareRoot {}

impl Body for PlainKeyHotkeys {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Key {
            key: Key::Character(c),
            pressed: true,
            modifiers,
            ..
        } = *event
        else {
            return Handled::No;
        };
        if cx.pass() != kui_core::input::Pass::LastStop || modifiers != Modifiers::NONE {
            return Handled::No;
        }
        let takes_text = cx.focus_takes_text();
        self.seen.lock().unwrap().push((c, takes_text));
        if takes_text {
            return Handled::No;
        }
        self.fired.lock().unwrap().push(c);
        Handled::Yes
    }
}

/// A letter or a space typed into a focused NumField fires no plain-key
/// hotkey: the field declines it, so it reaches the hotkey node at the last
/// stop, but the focus takes text (`TEXT_ENTRY`), so the row skips. With no
/// focus, or the focus on a button, the same key fires; a digit the field
/// takes never reaches the hotkey node. The hotkey node is a stand-in whose
/// own check does what a keyboard row's `Skip` does; the real `Hotkeys`
/// node (MT-29) should run this check again with its own rows.
#[test]
fn a_letter_typed_into_a_focused_numfield_fires_no_plain_key_hotkey() {
    use kui_core::node::{CatalogId, MountSpec, NodeKind};
    use kui_core::slots::At;

    let (cfg, numeric, _) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(360, 200, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = TEST_THEME.install(&mut lease);
        let st = lease.insert_state(|cx| TicketState {
            limit: NumFieldState::new(cx, fx(37, 0)),
            steps: cx.local(Some(Steps::uniform(fx(1, 0)))),
            blocked: cx.local(false),
            stale: cx.local(false),
            committed: cx.local(Vec::new()),
        });
        (st, themes)
    };
    // No root that takes keys: a key the field declines goes on to the
    // hotkey node's last stop.
    let mut phases = unrooted.root(themes.root(TicketView {
        st,
        style: numeric,
        clamp: None,
        stepper: false,
        entry: false,
        width: Some(180.0),
        enabled: true,
    }));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let fired = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let bare = phases
        .lease()
        .mount(
            None,
            At::End,
            MountSpec::new(NodeKind::of(CatalogId::TEST, 201)),
            BareRoot,
        )
        .unwrap();
    phases
        .lease()
        .mount(
            Some(bare),
            At::End,
            MountSpec {
                flags: NodeFlags::HOTKEYS,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 200))
            },
            PlainKeyHotkeys {
                seen: std::sync::Arc::clone(&seen),
                fired: std::sync::Arc::clone(&fired),
            },
        )
        .unwrap();
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    let field = nodes_of::<TicketNumBody>(&phases)[0];
    let button = nodes_of::<kui_widgets::ButtonBody<(), ()>>(&phases)[0];

    // A click focuses the field (it carries CLICK_FOCUS).
    let b = bounds_of(&phases, field);
    let at = Point::new(b[0] + 16.0, 0.5 * (b[1] + b[3]));
    let now = Instant::now();
    dispatch(
        &mut phases,
        &mut pending,
        &mut delta,
        &[down_at(at, Modifiers::NONE, now), up_at(at, now)],
    );
    assert_eq!(phases.focused(), Some(field));

    let q = key_char(&mut pending, "q");
    let space = key_char(&mut pending, " ");
    dispatch(&mut phases, &mut pending, &mut delta, &[q, space]);
    assert_eq!(
        *seen.lock().unwrap(),
        [('q', true), (' ', true)],
        "the field declines both, and the hotkey node sees the focus take text"
    );
    assert!(
        fired.lock().unwrap().is_empty(),
        "no plain-key hotkey fires while the NumField has the focus"
    );
    {
        let lease = phases.lease();
        let limit = &lease.state(st).unwrap().limit;
        assert_eq!(limit.text(&lease), "37");
        assert!(!limit.is_dirty(&lease));
    }

    // The control: with no focus, and with the focus on the button, the
    // same key fires.
    phases.lease().focus(None);
    let q = key_char(&mut pending, "q");
    dispatch(&mut phases, &mut pending, &mut delta, &[q]);
    phases.lease().focus(Some(button));
    let q = key_char(&mut pending, "q");
    dispatch(&mut phases, &mut pending, &mut delta, &[q]);
    assert_eq!(*fired.lock().unwrap(), ['q', 'q']);
    assert_eq!(
        seen.lock().unwrap()[2..],
        [('q', false), ('q', false)],
        "a button's focus does not take text"
    );

    // A digit typed into the focused field is the field's: the hotkey node
    // never sees it.
    phases.lease().focus(Some(field));
    let four = key_char(&mut pending, "4");
    dispatch(&mut phases, &mut pending, &mut delta, &[four]);
    assert_eq!(
        seen.lock().unwrap().len(),
        4,
        "the digit stops at the field"
    );
    assert_eq!(*fired.lock().unwrap(), ['q', 'q']);
    {
        let lease = phases.lease();
        assert!(lease.state(st).unwrap().limit.is_dirty(&lease), "it typed");
    }
}
