//! Password fields ([`TextField::secure`]), headless through the kui-core
//! harness:
//! - the field draws and shapes bullets, never its text, while the value
//!   the app reads is the real text;
//! - the caret, the selection, the clicks and the answer's geometry follow
//!   the bullets' edges in a password with multi-byte characters;
//! - the field takes text from the host's text system and answers secure
//!   (the host's Password mode), with no clear text in its own answer or
//!   the published snapshot; a plain field answers nothing (Disabled);
//! - the host's inserts and marks keep `foreign` steady (each counts one in
//!   the revision, a no-op too); a command raises it;
//! - turning `secure` off and on again follows the props: the flag, the
//!   value's refusal to hand out its selection, its `Debug`, the mode;
//! - a warm password field allocates nothing on caret moves, selection,
//!   clicks, typing, host inserts and the take;
//! - word moves and deletes treat a password as one word, so the caret
//!   never shows where its words end;
//! - a click during a composition ends it in the same dispatch, so the
//!   composition's continuation in that batch is dropped;
//! - a password longer than the answer's window gets a window around the
//!   caret, which may start inside a surrogate pair;
//! - Enter submits, and a disabled password field still draws bullets.
//!
//! The tests type mostly through keys (`Rig::type_keys`), the path a
//! plain field takes too; the host's text-system path is covered by its
//! inserts, marks and commands in the tests that send them.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Command, EditDirection, EditUnit, ImeSnapshot, ImeSnapshotLocal, Input, Key,
    Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText, TextCommand, TextEntry,
    TextInput, Utf16Range,
};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{
    Action, ActionCx, Body, Config, Lens, Phases, StateId, TextConfig, TextInputCx,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_types::ImeMode;
use kui_widgets::{
    Component, FieldState, FieldValue, TextField, TextFieldBody, Theme, Themed, Themes, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const SCALE: f32 = 2.0;

const BULLET: char = '\u{2022}';

/// A composition's caret as an input method sends it: past its end.
const AT_END: Utf16Range = Utf16Range::empty(u32::MAX);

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

fn text_config() -> (Config, StyleId) {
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
    (cfg, style)
}

fn bullets(n: usize) -> String {
    std::iter::repeat_n(BULLET, n).collect()
}

kui_core::state! {
    struct Login {
        user: FieldState,
        password: FieldState,
        secure: Local<bool>,
        enabled: Local<bool>,
        changes: Local<u32>,
        submits: Local<u32>,
    }
}

fn changed(cx: &mut ActionCx<'_>, st: StateId<Login>, (): (), (): ()) {
    cx.update(st, |m, marks| m.changes.edit(marks, |n| *n += 1));
}

fn submitted(cx: &mut ActionCx<'_>, st: StateId<Login>, (): (), (): ()) {
    cx.update(st, |m, marks| m.submits.edit(marks, |n| *n += 1));
}

type OnLogin = Action<Login, (), ()>;
type PasswordField = TextField<Lens<Login, FieldState>, OnLogin, OnLogin>;
type PasswordBody = TextFieldBody<Lens<Login, FieldState>, OnLogin, OnLogin>;
type UserBody = TextFieldBody<Lens<Login, FieldState>, (), ()>;

fn password_field(st: StateId<Login>, style: StyleId, secure: bool) -> PasswordField {
    TextField::of(Login::password(st), style)
        .placeholder("Password")
        .width(220.0)
        .secure(secure)
        .on_change(Action::new(st, (), changed))
        .on_submit(Action::new(st, (), submitted))
}

#[derive(PartialEq)]
struct LoginScreen {
    st: Option<StateId<Login>>,
    style: StyleId,
}

impl Component for LoginScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let secure = *ui.read(&m.secure);
        let enabled = *ui.read(&m.enabled);
        // Build reads the password's value: Place's write of `secure` into
        // it must neither run Build again nor defer (`Rig::frame`).
        let _empty = m.password.read_ui(ui).is_empty();
        ui.padding(EdgeInsets::all(12.0)).show(|ui| {
            ui.column().gap(10.0).show(|ui| {
                ui.add(
                    TextField::of(Login::user(st), self.style)
                        .placeholder("User")
                        .width(220.0),
                );
                ui.add(password_field(st, self.style, secure).enabled(enabled));
            });
        });
    }
}

fn now() -> Stamp {
    Stamp::at(Instant::now())
}

fn named(named: NamedKey, modifiers: Modifiers, pressed: bool) -> Input {
    Input::Key {
        key: Key::Named(named),
        code: None,
        pressed,
        repeat: false,
        modifiers,
        text: InputText::EMPTY,
        command: None,
        stamp: now(),
    }
}

fn tap(key: NamedKey, modifiers: Modifiers) -> [Input; 2] {
    [named(key, modifiers, true), named(key, modifiers, false)]
}

fn click(at: Point) -> [Input; 2] {
    [
        Input::Down {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp: now(),
        },
        Input::Up {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp: now(),
        },
    ]
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, w, h] = phases.rect(node).expect("laid out");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [x, y, x + w, y + h]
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

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-3
}

/// A frame; a password field's cross-lane writes never defer lane marks.
fn step(phases: &mut Phases, delta: &mut FrameDelta, full: bool) {
    delta.reset();
    let frame = phases.frame(full, delta);
    assert_eq!(
        frame.deferred, 0,
        "a password field's cross-lane writes must never defer lane marks"
    );
    phases.rehover(Instant::now());
}

/// The two fields' window, the password field `secure` and holding
/// `password` at first.
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Login>,
    themes: Themes,
    style: StyleId,
    user: NodeId,
    password: NodeId,
    /// The host's last text input number.
    seq: u64,
}

impl Rig {
    fn new(secure: bool, password: &str) -> Self {
        let (cfg, style) = text_config();
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport((300.0 * SCALE) as u32, (120.0 * SCALE) as u32, SCALE);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let st = lease.insert_state(|cx| {
                let password = if password.is_empty() {
                    FieldState::with_capacity(cx, 64)
                } else {
                    FieldState::with_text(cx, password)
                };
                Login {
                    user: FieldState::with_text(cx, "alice"),
                    password,
                    secure: cx.local(secure),
                    enabled: cx.local(true),
                    changes: cx.local(0),
                    submits: cx.local(0),
                }
            });
            (themes, st)
        };
        let mut phases = unrooted.root(themes.root(LoginScreen {
            st: Some(st),
            style,
        }));
        let mut delta = FrameDelta::with_capacity(CAP);
        step(&mut phases, &mut delta, true);
        let user = nodes_of::<UserBody>(&phases)[0];
        let password = nodes_of::<PasswordBody>(&phases)[0];
        Self {
            phases,
            delta,
            pending: Pending::new(),
            st,
            themes,
            style,
            user,
            password,
            seq: 0,
        }
    }

    fn frame(&mut self) {
        step(&mut self.phases, &mut self.delta, false);
    }

    fn send(&mut self, inputs: &[Input]) {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame();
    }

    /// Type `s` as keys, each a press with its text and a release.
    fn type_keys(&mut self, s: &str) {
        for ch in s.chars() {
            let mut buf = [0u8; 4];
            let text = self.pending.text(ch.encode_utf8(&mut buf));
            self.pending.push(Input::Key {
                key: Key::Character(ch),
                code: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
                text,
                command: None,
                stamp: now(),
            });
            self.pending.push(Input::Key {
                key: Key::Character(ch),
                code: None,
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: InputText::EMPTY,
                command: None,
                stamp: now(),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame();
    }

    /// Cmd-A, as a key.
    fn select_all(&mut self) {
        let key = Input::Key {
            key: Key::Character('a'),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::SUPER,
            text: InputText::EMPTY,
            command: None,
            stamp: now(),
        };
        self.send(&[key]);
    }

    fn center_of(&self, node: NodeId) -> Point {
        let [x0, y0, x1, y1] = bounds_of(&self.phases, node);
        Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1))
    }

    fn focus(&mut self, node: NodeId) {
        let at = self.center_of(node);
        self.send(&click(at));
        assert_eq!(self.phases.focused(), Some(node));
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn fresh(&mut self) -> TextEntry {
        TextEntry::fresh(self.next_seq())
    }

    /// The host's insert of `text`, as its text system sends a committed
    /// string.
    fn insert(&mut self, text: &str, entry: TextEntry) -> Input {
        Input::Text {
            input: TextInput::Insert {
                text: self.pending.text(text),
                typed: None,
                replace: None,
            },
            entry,
            stamp: now(),
        }
    }

    /// The host's mark of `text`, a composition step (a dead key's accent).
    fn mark(&mut self, text: &str, entry: TextEntry) -> Input {
        Input::Text {
            input: TextInput::Mark {
                text: self.pending.text(text),
                selected: AT_END,
                replace: None,
            },
            entry,
            stamp: now(),
        }
    }

    fn command(&mut self, command: TextCommand) -> Input {
        let entry = self.fresh();
        Input::Text {
            input: TextInput::Command(command),
            entry,
            stamp: now(),
        }
    }

    /// A menu's `command` for the focused field, with a Paste's `text` in
    /// the pending arena, as the window's translation keeps it, and its
    /// mark from a host that took every clipboard write made so far.
    fn menu(&mut self, command: Command, text: &str) -> Input {
        let seen = if command == Command::Paste {
            self.phases.clipboard_writes()
        } else {
            0
        };
        self.menu_seen(command, text, seen)
    }

    /// [`Self::menu`] with the mark `seen`.
    fn menu_seen(&mut self, command: Command, text: &str, seen: u32) -> Input {
        Input::Command {
            command,
            text: self.pending.text(text),
            seen,
            repeat: false,
            stamp: now(),
        }
    }

    /// What the next take publishes, the owner asked again.
    fn take(&mut self) -> ImeSnapshot {
        self.phases.owe_ime();
        self.phases.take_ime().expect("owed")
    }

    fn value(&mut self) -> FieldValue {
        let lease = self.phases.lease();
        lease.state(self.st).unwrap().password.get(&lease).clone()
    }

    fn changes(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).unwrap().changes.get(&lease)
    }

    fn submits(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).unwrap().submits.get(&lease)
    }

    fn set_secure(&mut self, secure: bool) {
        self.phases
            .lease()
            .update(self.st, |m, marks| m.secure.set(marks, secure));
        self.frame();
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.phases
            .lease()
            .update(self.st, |m, marks| m.enabled.set(marks, enabled));
        self.frame();
    }

    /// The program sets the password's text, as a form does.
    fn set_password(&mut self, text: &str) {
        self.phases.lease().update(self.st, |m, marks| {
            let _ = m.password.set_text(marks, text);
        });
        self.frame();
    }

    fn flags(&self, node: NodeId) -> NodeFlags {
        self.phases.nodes().node(node).expect("mounted").flags()
    }

    /// Shape `text` in the field's style and scale; whether the shape cache
    /// had it, and its `Arc`'s strong count (the cache's own included).
    fn shaped(&mut self, text: &str) -> (bool, usize) {
        let style = self.style;
        let engine = self.phases.text_mut().unwrap();
        let before = engine.shape_invocations();
        let count = Arc::strong_count(engine.shape(text, style, None, SCALE).unwrap());
        (engine.shape_invocations() == before, count)
    }

    /// `text`'s caret stops in the field's style and scale, device pixels.
    fn stops(&mut self, text: &str) -> Vec<f32> {
        let style = self.style;
        let engine = self.phases.text_mut().unwrap();
        let shaped = engine.shape(text, style, None, SCALE).unwrap();
        let (mut stops, mut bytes) = (Vec::new(), Vec::new());
        shaped.caret_stops(text, &mut stops, &mut bytes);
        stops
    }

    /// The password field's own answer to the text query, with `props`.
    fn own_answer(&self, props: Option<&Themed<PasswordField>>) -> Option<ImeSnapshotLocal> {
        let [x0, y0, x1, y1] = bounds_of(&self.phases, self.password);
        let cx = TextInputCx::new(Size::new(x1 - x0, y1 - y0));
        let body = self.phases.body::<PasswordBody>(self.password).unwrap();
        match props {
            Some(props) => body.text_input(&cx.with_props(props)),
            None => body.text_input(&cx),
        }
    }

    fn props(&self, secure: bool) -> Themed<PasswordField> {
        Themed {
            widget: password_field(self.st, self.style, secure),
            look: self.themes.look(),
        }
    }
}

/// The field draws and shapes one bullet per grapheme, never the text or any
/// prefix of it, while the value the app reads is the real text; the plain
/// field beside it shapes its own text (the probe's positive control).
#[test]
fn a_password_field_shapes_bullets_never_its_text_and_its_value_is_real() {
    let mut rig = Rig::new(true, "");
    assert!(rig.flags(rig.password).contains(NodeFlags::TEXT_INPUT));
    assert!(!rig.flags(rig.user).contains(NodeFlags::TEXT_INPUT));
    rig.focus(rig.password);
    rig.type_keys("pässwörd");
    let entry = rig.fresh();
    let bang = rig.insert("!", entry);
    rig.send(&[bang]);

    let password = "pässwörd!";
    assert_eq!(rig.value().text(), password, "the value is the real text");
    assert_eq!(
        rig.changes(),
        9,
        "each key and the host's insert fired on_change"
    );

    let drawn = bullets(9);
    assert_eq!(
        rig.shaped(&drawn),
        (true, 2),
        "the bullets are shaped, and the field's caret stops hold them"
    );
    assert_eq!(
        rig.shaped("alice"),
        (true, 2),
        "positive control: the plain field shapes its own text"
    );
    let mut prefix = String::new();
    for ch in password.chars() {
        prefix.push(ch);
        assert!(
            !rig.shaped(&prefix).0,
            "the password's text {prefix:?} reached the text engine"
        );
    }
}

/// In "aé😀b" (1, 2, 4 and 1 bytes; 1, 1, 2 and 1 UTF-16 units) the caret
/// steps over the four bullets' edges while the selection holds the text's
/// bytes, the answer's caret, selection and advances sit on the bullets'
/// edges, and a click on a bullet edge selects the text's offset there.
#[test]
fn caret_selection_and_clicks_follow_the_bullets_in_a_multibyte_password() {
    let password = "a\u{e9}\u{1F600}b";
    let edges = [0, 1, 3, 7, 8];
    let mut rig = Rig::new(true, password);
    rig.focus(rig.password);
    rig.send(&tap(NamedKey::Home, Modifiers::NONE));
    let stops = rig.stops(&bullets(4));
    assert_eq!(stops.len(), 5, "one stop per bullet edge");

    let first = rig.take().text.expect("the password field answers");
    let left = first.visible.origin.x;
    for (k, &byte) in edges.iter().enumerate() {
        let value = rig.value();
        assert_eq!(value.selection().range(), byte..byte, "caret at edge {k}");
        let answer = rig.take().text.expect("the password field answers");
        assert!(
            near(answer.caret.origin.x - left, stops[k].round() / SCALE),
            "edge {k}: caret {} against the bullet edge {}",
            answer.caret.origin.x - left,
            stops[k].round() / SCALE
        );
        rig.send(&tap(NamedKey::ArrowRight, Modifiers::NONE));
    }

    // The window holds the five units; each boundary is its bullet's edge,
    // the low surrogate's its character's start.
    let answer = rig.take().text.unwrap();
    assert_eq!(answer.utf16_len, 5);
    assert_eq!((answer.window_start, answer.window_len), (0, 5));
    let expected = [stops[0], stops[1], stops[2], stops[2], stops[3], stops[4]];
    let got: Vec<f32> = answer.advances().iter().map(|x| x - left).collect();
    assert_eq!(got.len(), expected.len());
    for (unit, (&x, &stop)) in got.iter().zip(&expected).enumerate() {
        assert!(
            near(x, stop / SCALE),
            "boundary {unit}: {x} against {}",
            stop / SCALE
        );
    }

    // Two Shift-Left from the end select "😀b": bytes 3..8, units 2..5.
    rig.send(&tap(NamedKey::ArrowLeft, Modifiers::SHIFT));
    rig.send(&tap(NamedKey::ArrowLeft, Modifiers::SHIFT));
    assert_eq!(rig.value().selection().range(), 3..8);
    let answer = rig.take().text.unwrap();
    assert_eq!(answer.selected, Utf16Range::new(2, 5));
    let union = answer.selection_union;
    assert!(near(union.origin.x - left, stops[2] / SCALE));
    assert!(near(union.size.width, (stops[4] - stops[2]) / SCALE));

    // A click on a bullet edge puts the caret at the text's offset there.
    let y = answer.visible.origin.y + 0.5 * answer.visible.size.height;
    for (k, byte) in [(3, 7), (1, 1), (2, 3)] {
        rig.send(&click(Point::new(left + stops[k] / SCALE, y)));
        assert_eq!(
            rig.value().selection().range(),
            byte..byte,
            "click on edge {k}"
        );
    }
}

/// In "e\u{301}🇺🇸x" (an e with a combining accent, a flag of two regional
/// indicators, an x: 3, 8 and 1 bytes; 2, 4 and 1 UTF-16 units) the field
/// draws three bullets, one per grapheme, not one per `char` (five); the
/// caret steps over each grapheme whole, and the answer gives a UTF-16 unit
/// inside a grapheme its grapheme's start edge.
#[test]
fn a_password_draws_one_bullet_per_grapheme() {
    let password = "e\u{301}\u{1F1FA}\u{1F1F8}x";
    let edges = [0, 3, 11, 12];
    let mut rig = Rig::new(true, password);
    rig.focus(rig.password);
    rig.send(&tap(NamedKey::Home, Modifiers::NONE));
    assert!(rig.shaped(&bullets(3)).0, "three bullets drawn");
    assert!(!rig.shaped(&bullets(5)).0, "no bullet per char");
    let stops = rig.stops(&bullets(3));
    assert_eq!(stops.len(), 4, "one stop per bullet edge");

    let first = rig.take().text.expect("the password field answers");
    let left = first.visible.origin.x;
    for (k, &byte) in edges.iter().enumerate() {
        let value = rig.value();
        assert_eq!(value.selection().range(), byte..byte, "caret at edge {k}");
        let answer = rig.take().text.expect("the password field answers");
        assert!(
            near(answer.caret.origin.x - left, stops[k].round() / SCALE),
            "edge {k}: caret {} against the bullet edge {}",
            answer.caret.origin.x - left,
            stops[k].round() / SCALE
        );
        rig.send(&tap(NamedKey::ArrowRight, Modifiers::NONE));
    }

    // The window holds the seven units: the accent's boundary is the e's
    // bullet's start edge, and each of the flag's four units the flag's.
    let answer = rig.take().text.unwrap();
    assert_eq!(answer.utf16_len, 7);
    assert_eq!((answer.window_start, answer.window_len), (0, 7));
    let expected = [
        stops[0], stops[0], stops[1], stops[1], stops[1], stops[1], stops[2], stops[3],
    ];
    let got: Vec<f32> = answer.advances().iter().map(|x| x - left).collect();
    assert_eq!(got.len(), expected.len());
    for (unit, (&x, &stop)) in got.iter().zip(&expected).enumerate() {
        assert!(
            near(x, stop / SCALE),
            "boundary {unit}: {x} against {}",
            stop / SCALE
        );
    }
}

/// A plain field takes no text (Disabled); the password field answers
/// secure (Password), its length in units, and bullets in its window: in
/// the published snapshot and in its own answer, before the core hides it.
/// Props of a plain field, or none, give no answer.
#[test]
fn the_password_field_answers_secure_with_no_clear_text() {
    let mut rig = Rig::new(true, "");
    rig.focus(rig.user);
    let plain = rig.take();
    assert_eq!(plain.mode(), ImeMode::Disabled, "positive control");
    assert!(plain.text.is_none());

    rig.focus(rig.password);
    let password = "pässwörd";
    rig.type_keys(password);
    let snapshot = rig.take();
    assert_eq!(snapshot.mode(), ImeMode::Password);
    let answer = snapshot.text.expect("the password field answers");
    assert!(answer.secure);
    assert_eq!(answer.utf16_len, 8);
    assert_eq!(answer.selected, Utf16Range::empty(8));
    assert_eq!(answer.window(), [ImeSnapshotLocal::BULLET; 8]);
    assert!(answer.font_size > 0.0);

    let own = rig
        .own_answer(Some(&rig.props(true)))
        .expect("the field answers its own props");
    assert!(own.secure);
    assert_eq!(own.window_len, 8);
    assert!(
        own.window.iter().all(|&u| u == ImeSnapshotLocal::BULLET),
        "the field's own window holds bullets only: {:?}",
        own.window()
    );
    for unit in password.encode_utf16() {
        assert!(!own.window.contains(&unit) || unit == ImeSnapshotLocal::BULLET);
    }
    assert_eq!(own.utf16_len, answer.utf16_len);
    assert!(rig.own_answer(Some(&rig.props(false))).is_none());
    assert!(rig.own_answer(None).is_none());
}

/// The host's inserts and marks keep `foreign` steady, each counting one in
/// the revision, an insert that changes nothing too; Cmd-A and a command
/// raise it (the positive controls).
#[test]
fn host_inserts_and_marks_keep_foreign_and_a_command_raises_it() {
    let mut rig = Rig::new(true, "");
    rig.focus(rig.password);
    let first = rig.take();
    let (f0, r0) = (first.foreign, first.text.unwrap().revision);

    let entry = rig.fresh();
    let s = rig.insert("s", entry);
    rig.send(&[s]);
    let after = rig.take();
    assert_eq!((after.foreign, after.text.unwrap().revision), (f0, r0 + 1));
    assert_eq!(rig.changes(), 1);

    let entry = rig.fresh();
    let start = rig.seq;
    let accent = rig.mark("\u{b4}", entry);
    rig.send(&[accent]);
    let after = rig.take();
    assert_eq!((after.foreign, after.text.unwrap().revision), (f0, r0 + 2));
    assert!(rig.value().buffer().marked().is_some());

    let seq = rig.next_seq();
    let e = rig.insert("\u{e9}", TextEntry::continues(seq, start));
    rig.send(&[e]);
    let after = rig.take();
    assert_eq!((after.foreign, after.text.unwrap().revision), (f0, r0 + 3));
    assert_eq!(rig.value().text(), "s\u{e9}");
    assert!(rig.value().buffer().marked().is_none());

    rig.select_all();
    let after = rig.take();
    let f1 = after.foreign;
    assert!(
        f1 > f0,
        "positive control: Cmd-A is a change the host did not send"
    );
    assert_eq!(
        after.text.unwrap().revision,
        r0 + 3,
        "a selection is no edit"
    );

    let entry = rig.fresh();
    let same = rig.insert("s\u{e9}", entry);
    rig.send(&[same]);
    let after = rig.take();
    assert_eq!(rig.value().text(), "s\u{e9}");
    assert_eq!(
        (after.foreign, after.text.unwrap().revision),
        (f1, r0 + 4),
        "an insert that changed nothing still counts one"
    );

    let delete = rig.command(TextCommand::Delete {
        dir: EditDirection::Backward,
        unit: EditUnit::Grapheme,
    });
    rig.send(&[delete]);
    let after = rig.take();
    assert_eq!(rig.value().text(), "s");
    assert!(after.foreign > f1, "positive control: a command raises it");
}

/// `secure(false)` makes the same field plain (a "show password" toggle):
/// no text input, a value that hands out its selection and prints its
/// text, the text shaped; `secure(true)` again restores all of it.
#[test]
fn toggling_secure_off_and_on_follows_the_props() {
    let mut rig = Rig::new(true, "hunter2");
    let value = rig.value();
    assert!(value.is_secure(), "secure from the first frame");
    assert!(rig.flags(rig.password).contains(NodeFlags::TEXT_INPUT));
    let debug = format!("{value:?}");
    assert!(
        debug.contains("<hidden>") && !debug.contains("hunter2"),
        "{debug}"
    );

    rig.focus(rig.password);
    rig.select_all();
    let value = rig.value();
    assert_eq!(value.selection().range(), 0..7);
    assert_eq!(
        value.selected_text(),
        "",
        "a password's selection is never handed out"
    );
    assert_eq!(value.text(), "hunter2");
    assert_eq!(rig.take().mode(), ImeMode::Password);

    rig.set_secure(false);
    let value = rig.value();
    assert!(!value.is_secure());
    assert!(!rig.flags(rig.password).contains(NodeFlags::TEXT_INPUT));
    assert_eq!(rig.phases.focused(), Some(rig.password), "the focus stays");
    assert_eq!(value.selected_text(), "hunter2", "positive control");
    assert!(format!("{value:?}").contains("hunter2"), "positive control");
    assert_eq!(
        rig.shaped("hunter2"),
        (true, 2),
        "the plain field shapes its text"
    );
    assert_eq!(rig.take().mode(), ImeMode::Disabled);

    rig.set_secure(true);
    let value = rig.value();
    assert!(value.is_secure());
    assert!(rig.flags(rig.password).contains(NodeFlags::TEXT_INPUT));
    assert_eq!(value.selected_text(), "");
    assert!(!format!("{value:?}").contains("hunter2"));
    assert_eq!(rig.shaped(&bullets(7)), (true, 2), "bullets again");
    assert_eq!(rig.take().mode(), ImeMode::Password);
}

/// A password field's Cut and Copy beep, put nothing on the clipboard and
/// leave the text as it was (its selection is never handed out); its Paste
/// inserts. A refused Copy writes nothing, so it moves no write number: a
/// Paste read after the window's last write pastes its read, not that
/// write. The same field with secure off copies and cuts (the positive
/// control).
#[test]
fn a_password_field_refuses_cut_and_copy_and_takes_a_paste() {
    let mut rig = Rig::new(true, "hunter2");
    rig.focus(rig.password);
    let _ = rig.phases.take_beep();
    for command in [Command::Copy, Command::Cut] {
        rig.select_all();
        let input = rig.menu(command, "");
        rig.send(&[input]);
        assert!(rig.phases.take_beep(), "{command:?} beeps");
        assert_eq!(rig.phases.take_clipboard(), None, "{command:?}");
        assert_eq!(rig.value().text(), "hunter2", "{command:?}");
    }
    let changes = rig.changes();
    rig.select_all();
    let paste = rig.menu(Command::Paste, "swordfish");
    rig.send(&[paste]);
    assert!(!rig.phases.take_beep(), "a paste is taken");
    assert_eq!(rig.value().text(), "swordfish");
    assert_eq!(rig.changes(), changes + 1, "one change");
    assert_eq!(rig.phases.take_clipboard(), None);

    // A write the host took (number 1), which the window keeps.
    rig.phases.lease().write_clipboard("earlier");
    assert_eq!(rig.phases.take_clipboard(), Some((1, Arc::from("earlier"))));
    let seen = rig.phases.clipboard_writes();
    rig.select_all();
    let copy = rig.menu(Command::Copy, "");
    let read = rig.menu_seen(Command::Paste, "read", seen);
    rig.send(&[copy, read]);
    assert!(rig.phases.take_beep(), "the Copy beeps");
    assert_eq!(rig.phases.clipboard_writes(), seen, "it moved no number");
    assert_eq!(rig.phases.take_clipboard(), None, "it asked no write");
    assert_eq!(rig.value().text(), "read", "the Paste pastes its read");

    rig.set_secure(false);
    rig.select_all();
    let copy = rig.menu(Command::Copy, "");
    rig.send(&[copy]);
    assert!(!rig.phases.take_beep(), "positive control");
    assert_eq!(rig.phases.take_clipboard(), Some((2, Arc::from("read"))));
    let cut = rig.menu(Command::Cut, "");
    rig.send(&[cut]);
    assert_eq!(rig.phases.take_clipboard(), Some((3, Arc::from("read"))));
    assert_eq!(rig.value().text(), "", "positive control: a cut deletes");
}

/// A password put in another's place (a sign-in form emptied after a
/// refusal, by `FieldState::edit` or through the value's cell) is as
/// secret as the one before it, whichever way it could leave: Cut and Copy
/// beep and put nothing on the clipboard; the host's text system hears
/// bullets; Undo brings no text back, then or once the field shows its
/// text; and the value's `Debug`, as a log line or a crash report prints
/// it, hides the text.
#[test]
fn a_replaced_password_is_as_secret() {
    for through_the_cell in [false, true] {
        let why = format!("through the cell: {through_the_cell}");
        let mut rig = Rig::new(true, "hunter2");
        rig.focus(rig.password);
        let st = rig.st;
        let replaced = rig.phases.lease().update(st, |login, marks| {
            let put = |value: &mut FieldValue| *value = FieldValue::with_text("swordfish");
            if through_the_cell {
                login.password.value.edit(marks, put);
            } else {
                login.password.edit(marks, put);
            }
        });
        assert!(replaced.is_some(), "the form");
        // Before a frame paints the new value: a log line the app writes
        // in the same handler hides it.
        if !through_the_cell {
            let printed = format!("{:?}", rig.value());
            assert!(!printed.contains("swordfish"), "at once: {printed}");
        }
        let _ = rig.phases.take_beep();
        let all = rig.menu(Command::SelectAll, "");
        let copy = rig.menu(Command::Copy, "");
        rig.send(&[all, copy]);
        assert_eq!(rig.phases.take_clipboard(), None, "{why}: at once");
        assert!(rig.phases.take_beep(), "{why}: at once");
        assert_eq!(rig.value().text(), "swordfish", "{why}");
        assert!(rig.value().is_secure(), "{why}");
        let printed = format!("{:?}", rig.value());
        assert!(!printed.contains("swordfish"), "{why}: {printed}");

        let _ = rig.phases.take_beep();
        for command in [Command::Copy, Command::Cut] {
            rig.select_all();
            let input = rig.menu(command, "");
            rig.send(&[input]);
            assert_eq!(rig.phases.take_clipboard(), None, "{why}: {command:?}");
            assert!(rig.phases.take_beep(), "{why}: {command:?} beeps");
            assert_eq!(rig.value().text(), "swordfish", "{why}: {command:?}");
        }
        let own = rig.own_answer(Some(&rig.props(true))).expect("an answer");
        assert!(own.secure && own.window_len > 0, "{why}");
        let bullet = ImeSnapshotLocal::BULLET;
        assert!(own.window.iter().all(|&unit| unit == bullet), "{why}");

        rig.type_keys("x");
        let typed = rig.value().text().to_owned();
        for shown in [false, true] {
            rig.set_secure(!shown);
            let undo = rig.menu(Command::Undo, "");
            rig.send(&[undo]);
            assert_eq!(rig.value().text(), typed, "{why}: Undo, shown: {shown}");
        }
    }
}

/// One warm interaction: its name and what it does to the rig.
type Check<'a> = (&'a str, &'a dyn Fn(&mut Rig));

/// A warm password field allocates nothing on caret moves, selection,
/// clicks, typing a character never typed before (its bullets are shaped
/// already), Backspace, the host's insert and the take; typing past the
/// longest password so far shapes new bullets and allocates (the positive
/// control).
#[test]
fn a_warm_password_field_allocates_nothing() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1, "positive control: the counter sees this thread");

    let mut rig = Rig::new(true, "");
    rig.focus(rig.password);
    let at = rig.center_of(rig.password);
    let [x0, ..] = bounds_of(&rig.phases, rig.password);
    let near_start = Point::new(x0 + 20.0, at.y);
    for _ in 0..2 {
        rig.type_keys("abcd");
        let entry = rig.fresh();
        let e = rig.insert("e", entry);
        rig.send(&[e]);
        rig.send(&tap(NamedKey::Backspace, Modifiers::NONE));
        rig.send(&tap(NamedKey::Home, Modifiers::NONE));
        rig.send(&tap(NamedKey::ArrowRight, Modifiers::SHIFT));
        rig.send(&tap(NamedKey::End, Modifiers::NONE));
        rig.send(&click(near_start));
        rig.send(&click(at));
        let _ = rig.take();
        rig.select_all();
        rig.send(&tap(NamedKey::Backspace, Modifiers::NONE));
        let _ = rig.take();
    }
    rig.type_keys("abcd");
    let _ = rig.take();

    let checks: [Check<'_>; 10] = [
        ("Home", &|rig| {
            rig.send(&tap(NamedKey::Home, Modifiers::NONE))
        }),
        ("Shift-Right", &|rig| {
            rig.send(&tap(NamedKey::ArrowRight, Modifiers::SHIFT));
        }),
        ("End", &|rig| rig.send(&tap(NamedKey::End, Modifiers::NONE))),
        ("click", &|rig| rig.send(&click(near_start))),
        ("End again", &|rig| {
            rig.send(&tap(NamedKey::End, Modifiers::NONE));
        }),
        ("Backspace", &|rig| {
            rig.send(&tap(NamedKey::Backspace, Modifiers::NONE));
        }),
        ("typing a new character", &|rig| rig.type_keys("z")),
        ("the host's insert", &|rig| {
            rig.send(&tap(NamedKey::Backspace, Modifiers::NONE));
            let entry = rig.fresh();
            let q = rig.insert("q", entry);
            rig.send(&[q]);
        }),
        ("the take", &|rig| {
            let _ = rig.take();
        }),
        ("a steady frame", &|rig| rig.frame()),
    ];
    for (what, check) in checks {
        let (allocs, ()) = allocations(|| check(&mut rig));
        assert_eq!(allocs, 0, "{what} allocated {allocs} times");
    }
    assert_eq!(rig.value().text(), "abcq");

    // Positive control: past the longest password typed so far, the new
    // bullets are shaped, and the count sees it.
    let (longer, ()) = allocations(|| rig.type_keys("xyz"));
    assert!(longer > 0, "shaping new bullets allocates");
    assert_eq!(rig.value().text(), "abcqxyz");
}

/// Option-Left and -Right, Shift-Option-Left, Option-Backspace and
/// Option-Delete treat a password as one word, so the caret never shows
/// where its words end; the host's word command too. The same field made
/// plain stops at the word's edge (the positive control).
#[test]
fn word_moves_and_deletes_treat_a_password_as_one_word() {
    let mut rig = Rig::new(true, "ab cd");
    rig.focus(rig.password);
    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    rig.send(&tap(NamedKey::ArrowLeft, Modifiers::ALT));
    assert_eq!(rig.value().selection().range(), 0..0, "Option-Left");
    rig.send(&tap(NamedKey::ArrowRight, Modifiers::ALT));
    assert_eq!(rig.value().selection().range(), 5..5, "Option-Right");
    rig.send(&tap(NamedKey::ArrowLeft, Modifiers::ALT | Modifiers::SHIFT));
    assert_eq!(rig.value().selection().range(), 0..5, "Shift-Option-Left");
    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    let word_left = rig.command(TextCommand::Move {
        dir: EditDirection::Left,
        unit: EditUnit::Word,
        extend: false,
    });
    rig.send(&[word_left]);
    assert_eq!(
        rig.value().selection().range(),
        0..0,
        "the host's word move"
    );
    rig.send(&tap(NamedKey::Delete, Modifiers::ALT));
    assert_eq!(rig.value().text(), "", "Option-Delete takes the whole text");
    rig.set_password("ab cd");
    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    rig.send(&tap(NamedKey::Backspace, Modifiers::ALT));
    assert_eq!(
        rig.value().text(),
        "",
        "Option-Backspace takes the whole text"
    );

    // Positive control: the plain field stops at the word's edge.
    rig.set_password("ab cd");
    rig.set_secure(false);
    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    rig.send(&tap(NamedKey::ArrowLeft, Modifiers::ALT));
    assert_eq!(rig.value().selection().range(), 3..3);
    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    rig.send(&tap(NamedKey::Backspace, Modifiers::ALT));
    assert_eq!(rig.value().text(), "ab ");
}

/// A click in a password field during a composition (a dead key's accent)
/// ends it at once: the field's answer loses the mark in the click's own
/// dispatch, so the composition's continuation in that batch is dropped,
/// not typed where the click put the caret. A click on the caret's own
/// place, right of the last bullet, ends it too, though it moves nothing.
/// With no click between, the continuation composes (the positive control).
#[test]
fn a_click_ends_a_composition_within_its_dispatch() {
    let mut rig = Rig::new(true, "ab");
    rig.focus(rig.password);
    rig.send(&tap(NamedKey::End, Modifiers::NONE));

    let entry = rig.fresh();
    let start = rig.seq;
    let accent = rig.mark("\u{b4}", entry);
    rig.send(&[accent]);
    let _ = rig.take();
    let seq = rig.next_seq();
    let e = rig.insert("\u{e9}", TextEntry::continues(seq, start));
    rig.send(&[e]);
    assert_eq!(rig.value().text(), "ab\u{e9}", "positive control");
    let dead = rig.phases.ime_dead();

    let entry = rig.fresh();
    let start = rig.seq;
    let accent = rig.mark("\u{b4}", entry);
    rig.send(&[accent]);
    let _ = rig.take();
    assert!(rig.value().buffer().marked().is_some());
    let [x0, ..] = bounds_of(&rig.phases, rig.password);
    let [down, up] = click(Point::new(x0 + 2.0, rig.center_of(rig.password).y));
    let seq = rig.next_seq();
    let e = rig.insert("\u{e9}", TextEntry::continues(seq, start));
    rig.send(&[down, up, e]);
    let value = rig.value();
    assert_eq!(
        value.text(),
        "ab\u{e9}\u{b4}",
        "the accent stays as typed and its continuation is dropped"
    );
    assert_eq!(value.selection().range(), 0..0, "the caret at the click");
    assert!(value.buffer().marked().is_none());
    assert_eq!(rig.phases.ime_dead(), dead + 1);

    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    let entry = rig.fresh();
    let start = rig.seq;
    let accent = rig.mark("\u{b4}", entry);
    rig.send(&[accent]);
    let _ = rig.take();
    let marked = rig.value();
    assert!(marked.buffer().marked().is_some());
    let end = marked.text().len();
    assert_eq!(marked.selection().range(), end..end);
    let [_, _, x1, _] = bounds_of(&rig.phases, rig.password);
    let [down, up] = click(Point::new(x1 - 2.0, rig.center_of(rig.password).y));
    let seq = rig.next_seq();
    let e = rig.insert("\u{e9}", TextEntry::continues(seq, start));
    rig.send(&[down, up, e]);
    let value = rig.value();
    assert_eq!(
        value.text(),
        "ab\u{e9}\u{b4}\u{b4}",
        "a click on the caret's place drops the continuation too"
    );
    assert_eq!(value.selection().range(), end..end, "the caret stays");
    assert!(value.buffer().marked().is_none());
    assert_eq!(rig.phases.ime_dead(), dead + 2);
}

/// The x of each answer boundary in a long password, relative to the
/// window's first, against the bullets' `stops`: unit `u` sits on bullet
/// edge `edge(u)`.
fn check_window(answer: &ImeSnapshotLocal, stops: &[f32], edge: impl Fn(u32) -> usize) {
    let got = answer.advances();
    assert_eq!(got.len(), usize::from(answer.window_len) + 1);
    let first = stops[edge(answer.window_start)];
    for (k, &x) in got.iter().enumerate() {
        let unit = answer.window_start + k as u32;
        let want = (stops[edge(unit)] - first) / SCALE;
        assert!(
            near(x - got[0], want),
            "unit {unit}: {} against {want}",
            x - got[0]
        );
    }
}

/// A password of 70 UTF-16 units, "😀" at units 5 and 6: with the caret at
/// the end, the answer's window is the last 64 units, starting on the low
/// surrogate, whose boundary takes the character's start; at Home it is the
/// first 64. Every boundary is its bullet's edge.
#[test]
fn a_long_passwords_window_follows_the_caret_and_may_start_inside_a_pair() {
    let password = format!("aaaaa\u{1F600}{}", "b".repeat(63));
    let mut rig = Rig::new(true, &password);
    rig.focus(rig.password);
    let stops = rig.stops(&bullets(69));
    assert_eq!(stops.len(), 70);
    let edge = |unit: u32| match unit {
        0..=5 => unit as usize,
        6 => 5,
        _ => unit as usize - 1,
    };

    rig.send(&tap(NamedKey::End, Modifiers::NONE));
    let answer = rig.take().text.expect("the password field answers");
    assert_eq!(answer.utf16_len, 70);
    assert_eq!(answer.selected, Utf16Range::empty(70));
    assert_eq!((answer.window_start, answer.window_len), (6, 64));
    assert_eq!(answer.window(), [ImeSnapshotLocal::BULLET; 64]);
    check_window(&answer, &stops, edge);

    rig.send(&tap(NamedKey::Home, Modifiers::NONE));
    let answer = rig.take().text.unwrap();
    assert_eq!((answer.window_start, answer.window_len), (0, 64));
    check_window(&answer, &stops, edge);
}

/// Enter in a password field fires `on_submit` and changes no text: the
/// login screen signs in from it. Shift-Enter does not (the control that
/// the count follows Enter alone, not any Enter press).
#[test]
fn enter_in_a_password_field_submits() {
    let mut rig = Rig::new(true, "hunter2");
    rig.focus(rig.password);
    rig.send(&tap(NamedKey::Enter, Modifiers::NONE));
    assert_eq!(rig.submits(), 1);
    assert_eq!(rig.value().text(), "hunter2");
    assert_eq!(rig.changes(), 0);
    rig.send(&tap(NamedKey::Enter, Modifiers::SHIFT));
    assert_eq!(rig.submits(), 1, "Shift-Enter does not submit");
}

/// A disabled password field takes no text and still draws bullets, never
/// its text: a password the program sets shows as bullets. Enabled again,
/// it takes text (the positive control).
#[test]
fn a_disabled_password_field_still_draws_bullets() {
    let mut rig = Rig::new(true, "");
    rig.set_enabled(false);
    let flags = rig.flags(rig.password);
    assert!(!flags.contains(NodeFlags::TEXT_INPUT) && !flags.contains(NodeFlags::FOCUSABLE));
    rig.set_password("hunter2");
    assert!(rig.value().is_secure());
    assert_eq!(rig.shaped(&bullets(7)), (true, 2), "the field drew bullets");
    let mut prefix = String::new();
    for ch in "hunter2".chars() {
        prefix.push(ch);
        assert!(
            !rig.shaped(&prefix).0,
            "the password's text {prefix:?} reached the text engine"
        );
    }
    rig.set_enabled(true);
    assert!(
        rig.flags(rig.password).contains(NodeFlags::TEXT_INPUT),
        "positive control"
    );
}
