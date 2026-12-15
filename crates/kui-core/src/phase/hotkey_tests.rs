//! Key routing tests covering MT-D2 §3.1, §3.1b, §3.2 and §6.4: `Pass::{Preempt, Route, LastStop, Direct}`, `HOTKEYS`,
//! `MODAL` focus clearing and `key_root`, `KeyCode` pairing,
//! `focus_takes_text()`, `keys_down()`, `HeldKeys` eviction priority +
//! `Event::Cancel`, `fresh_modifiers()` / `last_key_up()`,
//! `Event::Modifiers`, and `scroll_track_jumps()` (F-928).

#![allow(clippy::too_many_lines)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui_records::{DeltaCapacity, FrameDelta};
use kui_types::{Command, CommandId, ImeSnapshotLocal, Rect, Size, Utf16Range};

use super::dispatch::TextInputCx;
use super::{Body, Config, EventCx, MeasureCx, Phases, PlaceCx, Rd, lane};
use crate::input::{
    BlurCause, Button, Event, Handled, Input, Key, KeyCode, KeysDown, Modifiers, NamedKey, Pass,
    Pending, Point, Stamp, Text, TextEntry, TextInput,
};
use crate::layout::Constraints;
use crate::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use crate::slots::At;

const POINTER: NodeFlags = NodeFlags::POINTER;
const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const CLICK_FOCUS: NodeFlags = NodeFlags::CLICK_FOCUS;
const KEYS: NodeFlags = NodeFlags::KEYS;
const TEXT_ENTRY: NodeFlags = NodeFlags::TEXT_ENTRY;
const TEXT_INPUT: NodeFlags = NodeFlags::TEXT_INPUT;
const MODAL: NodeFlags = NodeFlags::MODAL;
const HOTKEYS: NodeFlags = NodeFlags::HOTKEYS;

#[derive(Debug, Clone)]
struct Record {
    node: &'static str,
    pass: Pass,
    modal: bool,
    key_code: Option<KeyCode>,
    focus_takes_text: bool,
    keys_down: KeysDown,
    last_key_up: Option<Instant>,
    fresh_mods: Modifiers,
    track_jumps: bool,
    kind: String,
}

type Log = Arc<Mutex<Vec<Record>>>;
type Decide = Box<dyn FnMut(&mut EventCx<'_>, &Event<'_>) -> Handled + Send>;

/// Programmable test body recording every event and `EventCx` snapshot.
struct Probe {
    name: &'static str,
    size: Size,
    kids: Vec<[f32; 2]>,
    log: Log,
    /// Optional custom handler deciding `Handled` and side effects.
    decide: Decide,
    /// Optional IME snapshot for `TEXT_INPUT` nodes.
    ime: Option<ImeSnapshotLocal>,
}

impl Probe {
    fn new(
        name: &'static str,
        size: Size,
        log: Log,
        decide: impl FnMut(&mut EventCx<'_>, &Event<'_>) -> Handled + Send + 'static,
    ) -> Self {
        Self {
            name,
            size,
            kids: Vec::new(),
            log,
            decide: Box::new(decide),
            ime: None,
        }
    }

    fn container(name: &'static str, size: Size, log: Log) -> Self {
        Self::new(name, size, log, |_, _| Handled::No)
    }

    fn with_ime(mut self, text: &str, marked: Option<Utf16Range>) -> Self {
        let mut snap = ImeSnapshotLocal::empty(Rect::ZERO);
        let units: Vec<u16> = text.encode_utf16().collect();
        snap.utf16_len = units.len() as u32;
        snap.selected = Utf16Range::empty(snap.utf16_len);
        snap.marked = marked;
        self.ime = Some(snap);
        self
    }
}

fn describe(event: &Event<'_>) -> String {
    match event {
        Event::Key {
            key,
            pressed,
            repeat,
            modifiers,
            ..
        } => {
            let edge = match (*pressed, *repeat) {
                (true, false) => "down",
                (true, true) => "repeat",
                (false, _) => "up",
            };
            format!("key:{edge}:{key:?}:{modifiers:?}")
        }
        Event::Command {
            command, repeat, ..
        } => {
            if *repeat {
                format!("cmd:{command:?}:repeat")
            } else {
                format!("cmd:{command:?}")
            }
        }
        Event::Modifiers { modifiers } => format!("mods:{modifiers:?}"),
        Event::Cancel => "cancel".to_owned(),
        Event::FocusGained { by, .. } => format!("focus_gained:{by:?}"),
        Event::FocusLost => "focus_lost".to_owned(),
        Event::Down { .. } => "down".to_owned(),
        Event::Up { .. } => "up".to_owned(),
        Event::Text(text) => format!("text:{text:?}"),
        _ => "other".to_owned(),
    }
}

impl Body for Probe {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.measure(
                id,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
            child = cx.next_sibling(id);
        }
        self.size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut i = 0;
        while let Some(id) = child {
            let [x, y] = self.kids.get(i).copied().unwrap_or([0.0, 0.0]);
            cx.place(id, x, y);
            i += 1;
            child = cx.next_sibling(id);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let rec = Record {
            node: self.name,
            pass: cx.pass(),
            modal: cx.modal(),
            key_code: cx.key_code(),
            focus_takes_text: cx.focus_takes_text(),
            keys_down: cx.keys_down(),
            last_key_up: cx.last_key_up(),
            fresh_mods: cx.fresh_modifiers(),
            track_jumps: cx.scroll_track_jumps(),
            kind: describe(event),
        };
        self.log.lock().unwrap().push(rec);
        (self.decide)(cx, event)
    }

    fn text_input(&self, _cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        self.ime
    }
}

struct Rig {
    phases: Phases,
    pending: Pending,
    log: Log,
    base: Instant,
    viewport: Size,
    delta: FrameDelta,
}

impl Rig {
    fn new() -> Self {
        let log = Arc::new(Mutex::new(Vec::new()));
        let viewport = Size::new(800.0, 600.0);
        let root_body = Probe::container("root", viewport, Arc::clone(&log));
        let mut phases = Phases::new(Config::default(), || {}, root_body);
        phases.set_viewport(800, 600, 1.0);
        let delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 0,
            edits: 0,
            ids: 0,
            runs: 0,
            segments: 0,
        });
        Self {
            phases,
            pending: Pending::new(),
            log,
            base: Instant::now(),
            viewport,
            delta,
        }
    }

    fn root(&self) -> NodeId {
        self.phases.root()
    }

    fn at(&self, ms: u64) -> Instant {
        self.base + Duration::from_millis(ms)
    }

    fn stamp(&self, ms: u64) -> Stamp {
        Stamp::at(self.at(ms))
    }

    fn mount_child(
        &mut self,
        parent: NodeId,
        rect: [f32; 4],
        spec: MountSpec,
        body: Probe,
    ) -> NodeId {
        let mut lease = self.phases.lease();
        let id = lease.mount(Some(parent), At::End, spec, body).unwrap();
        if let Some(p) = lease.body_mut::<Probe>(parent) {
            p.kids.push([rect[0], rect[1]]);
        }
        id
    }

    fn mount_root(&mut self, spec: MountSpec, body: Probe) -> NodeId {
        self.phases
            .lease()
            .mount(None, At::End, spec, body)
            .unwrap()
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    fn dispatch(&mut self, inputs: &[Input], ms: u64) -> Vec<Record> {
        self.log.lock().unwrap().clear();
        for input in inputs {
            self.pending.push(*input);
        }
        let now = self.at(ms);
        self.phases.dispatch(&mut self.pending, now);
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    fn drain_log(&mut self) -> Vec<Record> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

fn spec_with(flags: NodeFlags) -> MountSpec {
    MountSpec {
        flags,
        ..MountSpec::new(NodeKind::new(1))
    }
}

fn hotkeys_spec(preempt: bool) -> MountSpec {
    MountSpec {
        flags: HOTKEYS,
        hotkeys_preempt: preempt,
        ..MountSpec::new(NodeKind::new(1))
    }
}

fn key_input(
    key: Key,
    code: Option<KeyCode>,
    pressed: bool,
    repeat: bool,
    modifiers: Modifiers,
    stamp: Stamp,
) -> Input {
    Input::Key {
        key,
        code,
        pressed,
        repeat,
        modifiers,
        text: Text::EMPTY,
        command: None,
        stamp,
    }
}

/// MT-D2 §6.4:
/// - No focus: plain key reaches `H` at `LastStop` and fires.
/// - Focus in a root without `H`: unhandled key reaches `H` at `LastStop`.
/// - An overlay root with `KEYS` does not shadow `H`.
#[test]
fn no_focus_cross_root_and_keys_overlay_reach_hotkeys_at_last_stop() {
    let mut r = Rig::new();
    let root = r.root();
    r.phases.lease().set_flags(root, KEYS).unwrap();

    // H mounted as child of main root with preempt=false.
    let _h = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| {
            if matches!(
                ev,
                Event::Key {
                    key: Key::Character('b'),
                    ..
                }
            ) && cx.pass() == Pass::LastStop
            {
                Handled::Yes
            } else {
                Handled::No
            }
        }),
    );

    // Non-modal KEYS overlay root (does not handle 'b').
    let overlay = r.mount_root(
        spec_with(NodeFlags::OVERLAY | KEYS | POINTER),
        Probe::container("overlay", r.viewport, Arc::clone(&r.log)),
    );
    let overlay_btn = r.mount_child(
        overlay,
        [10.0, 10.0, 80.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER),
        Probe::new(
            "overlay_btn",
            Size::new(80.0, 30.0),
            Arc::clone(&r.log),
            |_, _| Handled::No,
        ),
    );
    r.frame();

    // 1. No focus: overlay (KEYS root) declines -> reaches H at LastStop!
    assert_eq!(r.phases.focused(), None);
    let log = r.dispatch(
        &[
            key_input(
                Key::Character('b'),
                Some(KeyCode::KEY_B),
                true,
                false,
                Modifiers::NONE,
                r.stamp(10),
            ),
            key_input(
                Key::Character('b'),
                Some(KeyCode::KEY_B),
                true,
                true,
                Modifiers::NONE,
                r.stamp(20),
            ),
            key_input(
                Key::Character('b'),
                Some(KeyCode::KEY_B),
                false,
                false,
                Modifiers::NONE,
                r.stamp(30),
            ),
        ],
        30,
    );
    assert_eq!(
        log.len(),
        4,
        "overlay Route + H LastStop + H Direct repeat + H Direct up: {log:?}"
    );
    assert_eq!((log[0].node, log[0].pass), ("overlay", Pass::Route));
    assert_eq!(
        (log[1].node, log[1].pass, log[1].kind.as_str()),
        ("H", Pass::LastStop, "key:down:Character('b'):Modifiers(0)")
    );
    assert_eq!(
        (log[2].node, log[2].pass, log[2].kind.as_str()),
        ("H", Pass::Direct, "key:repeat:Character('b'):Modifiers(0)")
    );
    assert_eq!(
        (log[3].node, log[3].pass, log[3].kind.as_str()),
        ("H", Pass::Direct, "key:up:Character('b'):Modifiers(0)")
    );

    // 2. Focus inside overlay root (which does not contain H): unhandled key still reaches H at LastStop.
    r.phases.lease().focus(Some(overlay_btn));
    let log = r.dispatch(
        &[
            key_input(
                Key::Character('b'),
                Some(KeyCode::KEY_B),
                true,
                false,
                Modifiers::NONE,
                r.stamp(40),
            ),
            key_input(
                Key::Character('b'),
                Some(KeyCode::KEY_B),
                false,
                false,
                Modifiers::NONE,
                r.stamp(50),
            ),
        ],
        50,
    );
    let hits: Vec<(&str, Pass, &str)> = log
        .iter()
        .filter(|rec| rec.kind.starts_with("key:"))
        .map(|rec| (rec.node, rec.pass, rec.kind.as_str()))
        .collect();
    assert_eq!(
        hits,
        vec![
            (
                "overlay_btn",
                Pass::Route,
                "key:down:Character('b'):Modifiers(0)"
            ),
            (
                "overlay",
                Pass::Route,
                "key:down:Character('b'):Modifiers(0)"
            ),
            ("H", Pass::LastStop, "key:down:Character('b'):Modifiers(0)"),
            ("H", Pass::Direct, "key:up:Character('b'):Modifiers(0)"),
        ]
    );
}

/// MT-D2 §6.4:
/// A focused table with `NavKeys::ARROWS` handles arrows and declines
/// Home, Enter, and a plain letter, which reach `H` at `LastStop`.
#[test]
fn focused_arrows_only_table_declines_home_enter_and_letter_to_hotkeys_last_stop() {
    let mut r = Rig::new();
    let root = r.root();
    let _h = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| {
            if cx.pass() == Pass::LastStop && matches!(ev, Event::Key { pressed: true, .. }) {
                Handled::Yes
            } else {
                Handled::No
            }
        }),
    );
    let table = r.mount_child(
        root,
        [0.0, 0.0, 400.0, 300.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER),
        Probe::new(
            "table",
            Size::new(400.0, 300.0),
            Arc::clone(&r.log),
            |_, ev| match ev {
                Event::Key {
                    key: Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown),
                    ..
                } => Handled::Yes,
                _ => Handled::No,
            },
        ),
    );
    r.frame();
    r.phases.lease().focus(Some(table));
    r.dispatch(&[], 1);

    for (key, code, handled_by) in [
        (
            Key::Named(NamedKey::ArrowDown),
            KeyCode::ARROW_DOWN,
            "table",
        ),
        (Key::Named(NamedKey::Home), KeyCode::HOME, "H"),
        (Key::Named(NamedKey::Enter), KeyCode::ENTER, "H"),
        (Key::Character('b'), KeyCode::KEY_B, "H"),
    ] {
        let log = r.dispatch(
            &[
                key_input(key, Some(code), true, false, Modifiers::NONE, r.stamp(10)),
                key_input(key, Some(code), false, false, Modifiers::NONE, r.stamp(20)),
            ],
            20,
        );
        if handled_by == "table" {
            assert!(
                log.iter().all(|rec| rec.node == "table"),
                "ArrowDown handled by table, never reaches H: {log:?}"
            );
        } else {
            assert_eq!(
                log.len(),
                3,
                "{key:?} -> table Route, H LastStop, H Direct up: {log:?}"
            );
            assert_eq!((log[0].node, log[0].pass), ("table", Pass::Route));
            assert_eq!((log[1].node, log[1].pass), ("H", Pass::LastStop));
            assert_eq!((log[2].node, log[2].pass), ("H", Pass::Direct));
        }
    }
}

/// MT-D2 §6.4:
/// - Unhandled command reaches `H` before the beep; handled = no beep.
/// - `Command::App` with `repeat: true`: `H` drops it, emits nothing, answers Yes, no beep.
#[test]
fn commands_reach_hotkeys_before_beep_and_repeat_app_command_drops_quietly() {
    let mut r = Rig::new();
    let root = r.root();
    let fired = Arc::new(Mutex::new(Vec::<u16>::new()));
    let fired_h = Arc::clone(&fired);
    let _h = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), move |cx, ev| {
            if cx.pass() != Pass::LastStop {
                return Handled::No;
            }
            match *ev {
                Event::Command {
                    command: Command::App(CommandId(id)),
                    repeat,
                    ..
                } if id == 1 => {
                    if !repeat {
                        fired_h.lock().unwrap().push(id);
                    }
                    Handled::Yes
                }
                _ => Handled::No,
            }
        }),
    );
    r.frame();

    // Handled Command::App(1) -> H fires at LastStop, no beep!
    let log = r.dispatch(
        &[Input::Command {
            command: Command::App(CommandId(1)),
            text: Text::EMPTY,
            seen: 0,
            repeat: false,
            stamp: r.stamp(10),
        }],
        10,
    );
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].node, log[0].pass), ("H", Pass::LastStop));
    assert_eq!(*fired.lock().unwrap(), vec![1]);
    assert!(!r.phases.take_beep(), "handled command must not beep");

    // Repeated Command::App(1) -> H answers Yes, fires nothing, no beep!
    let log = r.dispatch(
        &[Input::Command {
            command: Command::App(CommandId(1)),
            text: Text::EMPTY,
            seen: 0,
            repeat: true,
            stamp: r.stamp(20),
        }],
        20,
    );
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].node, log[0].pass), ("H", Pass::LastStop));
    assert_eq!(*fired.lock().unwrap(), vec![1], "repeat emits nothing");
    assert!(!r.phases.take_beep(), "handled repeat must not beep");

    // Unhandled Command::App(99) -> H declines -> beeps!
    let log = r.dispatch(
        &[Input::Command {
            command: Command::App(CommandId(99)),
            text: Text::EMPTY,
            seen: 0,
            repeat: false,
            stamp: r.stamp(30),
        }],
        30,
    );
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].node, log[0].pass), ("H", Pass::LastStop));
    assert!(r.phases.take_beep(), "declined command must beep");
}

/// MT-D2 §6.4:
/// - Preempt beats focused `TextField`/`TEXT_ENTRY`, `MODAL` root, and a
///   pointer captor with `KEYS`; captor keeps pointer capture; repeats and
///   release come `Direct`.
/// - With `hotkeys_preempt: false`, zero `Preempt` deliveries.
/// - Composing core half: preempt `Input::Command` fires through `Preempt`
///   while a `TEXT_INPUT` node has focus and marked text.
#[test]
fn preempt_beats_text_field_modal_captor_and_composing_and_skips_when_flag_false() {
    let mut r = Rig::new();
    let root = r.root();
    let h = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(true),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| match ev {
            Event::Key {
                key: Key::Named(NamedKey::Escape),
                modifiers,
                ..
            } if cx.pass() == Pass::Preempt && modifiers.contains(Modifiers::SHIFT) => Handled::Yes,
            Event::Command {
                command: Command::App(CommandId(7)),
                ..
            } if cx.pass() == Pass::Preempt => Handled::Yes,
            _ => Handled::No,
        }),
    );

    // 1. Beats focused TEXT_ENTRY field.
    let field = r.mount_child(
        root,
        [0.0, 0.0, 200.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER | TEXT_ENTRY),
        Probe::new(
            "field",
            Size::new(200.0, 30.0),
            Arc::clone(&r.log),
            |_, _| Handled::Yes,
        ),
    );
    // 2. Pointer captor with KEYS.
    let captor = r.mount_child(
        root,
        [0.0, 40.0, 200.0, 40.0],
        spec_with(POINTER | KEYS),
        Probe::new(
            "captor",
            Size::new(200.0, 40.0),
            Arc::clone(&r.log),
            |cx, ev| {
                if matches!(ev, Event::Down { .. }) {
                    cx.capture();
                    return Handled::Yes;
                }
                Handled::Yes
            },
        ),
    );
    // 3. Composing TEXT_INPUT node.
    let ime_field = r.mount_child(
        root,
        [0.0, 90.0, 200.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER | TEXT_INPUT),
        Probe::new(
            "ime_field",
            Size::new(200.0, 30.0),
            Arc::clone(&r.log),
            |_, _| Handled::Yes,
        )
        .with_ime("ka", Some(Utf16Range { start: 0, end: 2 })),
    );
    r.frame();

    // Focus TEXT_ENTRY field and press Shift+Esc -> preempt beats field; repeats & release Direct.
    r.phases.lease().focus(Some(field));
    r.dispatch(&[], 1);
    let log = r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                true,
                false,
                Modifiers::SHIFT,
                r.stamp(10),
            ),
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                true,
                true,
                Modifiers::SHIFT,
                r.stamp(20),
            ),
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                false,
                false,
                Modifiers::SHIFT,
                r.stamp(30),
            ),
        ],
        30,
    );
    assert_eq!(
        log.len(),
        3,
        "field must never see preempt press/repeat/release: {log:?}"
    );
    assert_eq!(
        (log[0].node, log[0].pass, log[0].focus_takes_text),
        ("H", Pass::Preempt, true)
    );
    assert_eq!((log[1].node, log[1].pass), ("H", Pass::Direct));
    assert_eq!((log[2].node, log[2].pass), ("H", Pass::Direct));

    // Captor takes pointer capture; Shift+Esc beats captor AND captor keeps capture!
    r.dispatch(
        &[Input::Down {
            button: Button::Primary,
            at: Point::new(10.0, 50.0),
            modifiers: Modifiers::NONE,
            stamp: r.stamp(35),
        }],
        35,
    );
    assert_eq!(r.phases.captor(), Some(captor));
    let log = r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                true,
                false,
                Modifiers::SHIFT,
                r.stamp(40),
            ),
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                false,
                false,
                Modifiers::SHIFT,
                r.stamp(50),
            ),
        ],
        50,
    );
    assert_eq!(log.len(), 2, "captor never sees preempt press: {log:?}");
    assert_eq!((log[0].node, log[0].pass), ("H", Pass::Preempt));
    assert_eq!((log[1].node, log[1].pass), ("H", Pass::Direct));
    assert_eq!(
        r.phases.captor(),
        Some(captor),
        "captor keeps pointer capture"
    );
    // Release pointer button.
    r.dispatch(
        &[Input::Up {
            button: Button::Primary,
            at: Point::new(10.0, 50.0),
            modifiers: Modifiers::NONE,
            stamp: r.stamp(55),
        }],
        55,
    );

    // Composing TEXT_INPUT node: preempt Command::App(7) fires via Preempt!
    r.phases.lease().focus(Some(ime_field));
    r.dispatch(&[], 56);
    let mark_text = r.pending.text("ka");
    r.pending.push(Input::Text {
        input: TextInput::Mark {
            text: mark_text,
            selected: Utf16Range::empty(2),
            replace: None,
        },
        entry: TextEntry {
            seq: 1,
            comp_start: 1,
        },
        stamp: r.stamp(57),
    });
    let at57 = r.at(57);
    r.phases.dispatch(&mut r.pending, at57);
    r.drain_log();
    let log = r.dispatch(
        &[Input::Command {
            command: Command::App(CommandId(7)),
            text: Text::EMPTY,
            seen: 0,
            repeat: false,
            stamp: r.stamp(60),
        }],
        60,
    );
    assert_eq!(
        log.len(),
        1,
        "composing field never sees preempt command: {log:?}"
    );
    assert_eq!(
        (log[0].node, log[0].pass, log[0].focus_takes_text),
        ("H", Pass::Preempt, true)
    );

    // MODAL root: Shift+Esc beats modal root with cx.modal() == true!
    let modal = r.mount_root(
        spec_with(MODAL | POINTER | KEYS),
        Probe::new("modal", r.viewport, Arc::clone(&r.log), |_, _| Handled::Yes),
    );
    r.frame();
    let log = r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                true,
                false,
                Modifiers::SHIFT,
                r.stamp(70),
            ),
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                false,
                false,
                Modifiers::SHIFT,
                r.stamp(80),
            ),
        ],
        80,
    );
    let key_hits: Vec<(&str, Pass, bool)> = log
        .iter()
        .filter(|rec| rec.kind.starts_with("key:"))
        .map(|rec| (rec.node, rec.pass, rec.modal))
        .collect();
    assert_eq!(
        key_hits,
        vec![("H", Pass::Preempt, true), ("H", Pass::Direct, true)]
    );
    r.phases.lease().unmount(modal).unwrap();

    // Unmount H and remount with hotkeys_preempt: false -> ZERO Preempt deliveries.
    r.phases.lease().unmount(h).unwrap();
    let _h2 = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(false),
        Probe::new("H2", Size::ZERO, Arc::clone(&r.log), |_, _| Handled::No),
    );
    r.phases.lease().focus(Some(field));
    r.dispatch(&[], 85);
    let log = r.dispatch(
        &[key_input(
            Key::Named(NamedKey::Escape),
            Some(KeyCode::ESCAPE),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(90),
        )],
        90,
    );
    assert!(
        log.iter().all(|rec| rec.pass != Pass::Preempt),
        "hotkeys_preempt=false must never deliver Pass::Preempt: {log:?}"
    );
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].node, log[0].pass), ("field", Pass::Route));
}

/// MT-D2 §6.4:
/// `H` hears each input at most once per pass; `key_code()` for letter,
/// keypad digit, F13; press/release pair by `code`; `focus_takes_text()`
/// reflects both `TEXT_ENTRY` and `TEXT_INPUT`.
#[test]
fn key_code_pairing_once_per_pass_and_focus_takes_text_both_flags() {
    let mut r = Rig::new();
    let root = r.root();
    let _h = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(true),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, _| {
            if cx.pass() == Pass::LastStop {
                Handled::Yes
            } else {
                Handled::No
            }
        }),
    );
    let plain = r.mount_child(
        root,
        [0.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE),
        Probe::container("plain", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    let entry = r.mount_child(
        root,
        [60.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE | TEXT_ENTRY),
        Probe::container("entry", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    let ime = r.mount_child(
        root,
        [120.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE | TEXT_INPUT),
        Probe::container("ime", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    r.frame();

    // Letter, keypad digit, and F13 report exact KeyCode and H hears Preempt once + LastStop once.
    for (key, code) in [
        (Key::Character('b'), KeyCode::KEY_B),
        (Key::Character('1'), KeyCode::NUMPAD_1),
        (Key::Named(NamedKey::F13), KeyCode::F13),
    ] {
        let log = r.dispatch(
            &[
                key_input(key, Some(code), true, false, Modifiers::NONE, r.stamp(10)),
                key_input(key, Some(code), false, false, Modifiers::NONE, r.stamp(20)),
            ],
            20,
        );
        assert_eq!(
            log.len(),
            3,
            "H Preempt + H LastStop + H Direct release: {log:?}"
        );
        assert_eq!(
            (log[0].node, log[0].pass, log[0].key_code),
            ("H", Pass::Preempt, Some(code))
        );
        assert_eq!(
            (log[1].node, log[1].pass, log[1].key_code),
            ("H", Pass::LastStop, Some(code))
        );
        assert_eq!(
            (log[2].node, log[2].pass, log[2].key_code),
            ("H", Pass::Direct, Some(code))
        );
        assert!(
            !log[1].focus_takes_text,
            "no focus => focus_takes_text false"
        );
    }

    // Press as 'A' with KEY_A, release as 'a' with KEY_A -> pairs by code!
    let log = r.dispatch(
        &[
            key_input(
                Key::Character('A'),
                Some(KeyCode::KEY_A),
                true,
                false,
                Modifiers::SHIFT,
                r.stamp(30),
            ),
            key_input(
                Key::Character('a'),
                Some(KeyCode::KEY_A),
                false,
                false,
                Modifiers::NONE,
                r.stamp(40),
            ),
        ],
        40,
    );
    assert_eq!(log.len(), 3);
    assert_eq!(log[2].pass, Pass::Direct);
    assert_eq!(log[2].key_code, Some(KeyCode::KEY_A));
    assert_eq!(r.phases.keys_held().0, 0);

    // focus_takes_text() checks both TEXT_ENTRY and TEXT_INPUT dynamically.
    for (node, expect) in [(plain, false), (entry, true), (ime, true)] {
        r.phases.lease().focus(Some(node));
        r.dispatch(&[], 45);
        let log = r.dispatch(
            &[
                key_input(
                    Key::Character('z'),
                    Some(KeyCode::KEY_Z),
                    true,
                    false,
                    Modifiers::NONE,
                    r.stamp(50),
                ),
                key_input(
                    Key::Character('z'),
                    Some(KeyCode::KEY_Z),
                    false,
                    false,
                    Modifiers::NONE,
                    r.stamp(55),
                ),
            ],
            55,
        );
        let h_preempt = log
            .iter()
            .find(|rec| rec.node == "H" && rec.pass == Pass::Preempt)
            .unwrap();
        assert_eq!(h_preempt.focus_takes_text, expect, "focus={node:?}");
    }

    // Dynamic clear of TEXT_ENTRY turns focus_takes_text() false immediately.
    r.phases.lease().focus(Some(entry));
    r.phases.lease().set_flags(entry, FOCUSABLE).unwrap();
    r.dispatch(&[], 60);
    let log = r.dispatch(
        &[
            key_input(
                Key::Character('z'),
                Some(KeyCode::KEY_Z),
                true,
                false,
                Modifiers::NONE,
                r.stamp(65),
            ),
            key_input(
                Key::Character('z'),
                Some(KeyCode::KEY_Z),
                false,
                false,
                Modifiers::NONE,
                r.stamp(70),
            ),
        ],
        70,
    );
    let h_preempt = log
        .iter()
        .find(|rec| rec.node == "H" && rec.pass == Pass::Preempt)
        .unwrap();
    assert!(!h_preempt.focus_takes_text);
}

/// F-646: a focus move refreshes `focus_takes_text()` before the focus
/// events run, so `FocusLost` (to the old focus) and `FocusGained` (to the
/// new one) both read the new focus's text flags, as they read the new
/// focus. Each move below changes the answer, so a refresh left until
/// after the events reads the old focus's in both.
#[test]
fn focus_events_read_the_new_focus_takes_text() {
    let mut r = Rig::new();
    let root = r.root();
    let plain = r.mount_child(
        root,
        [0.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE),
        Probe::container("plain", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    let entry = r.mount_child(
        root,
        [60.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE | TEXT_ENTRY),
        Probe::container("entry", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    let ime = r.mount_child(
        root,
        [120.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE | TEXT_INPUT),
        Probe::container("ime", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    r.frame();
    // (to, the old focus's name, the new focus's name, the new focus's
    // answer): every step flips the answer.
    let steps = [
        (Some(entry), None, Some("entry"), true),
        (Some(plain), Some("entry"), Some("plain"), false),
        (Some(ime), Some("plain"), Some("ime"), true),
        (Some(plain), Some("ime"), Some("plain"), false),
        (Some(entry), Some("plain"), Some("entry"), true),
        (None, Some("entry"), None, false),
    ];
    for (k, (to, lost, gained, takes)) in steps.into_iter().enumerate() {
        r.phases.lease().focus(to);
        let ms = 10 * (k as u64 + 1);
        let log = r.dispatch(&[], ms);
        let focus: Vec<_> = log
            .iter()
            .filter(|rec| rec.kind.starts_with("focus_"))
            .map(|rec| (rec.node, rec.kind.as_str(), rec.focus_takes_text))
            .collect();
        let mut expected = Vec::new();
        if let Some(node) = lost {
            expected.push((node, "focus_lost", takes));
        }
        if let Some(node) = gained {
            expected.push((node, "focus_gained:Program", takes));
        }
        assert_eq!(focus, expected, "step {k}: focus {to:?}");
        assert_eq!(r.phases.focused(), to, "step {k}");
    }
    // Keyboard moves read the same: Tab from no focus to `plain`, Tab on to
    // `entry`, Shift-Tab back to `plain`.
    let tab_steps = [
        (Modifiers::NONE, None, "plain", false),
        (Modifiers::NONE, Some("plain"), "entry", true),
        (Modifiers::SHIFT, Some("entry"), "plain", false),
    ];
    for (k, (modifiers, lost, gained, takes)) in tab_steps.into_iter().enumerate() {
        let ms = 100 + 10 * k as u64;
        let tab = |pressed, at| {
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                pressed,
                false,
                modifiers,
                at,
            )
        };
        let log = r.dispatch(
            &[tab(true, r.stamp(ms)), tab(false, r.stamp(ms + 1))],
            ms + 1,
        );
        let focus: Vec<_> = log
            .iter()
            .filter(|rec| rec.kind.starts_with("focus_"))
            .map(|rec| (rec.node, rec.kind.as_str(), rec.focus_takes_text))
            .collect();
        let mut expected = Vec::new();
        if let Some(node) = lost {
            expected.push((node, "focus_lost", takes));
        }
        expected.push((gained, "focus_gained:Keyboard", takes));
        assert_eq!(focus, expected, "Tab step {k}");
    }
}

/// MT-D2 §6.4:
/// - `keys_down()` lists an unhandled held key and never a modifier.
/// - Blur with an unhandled key down empties `keys_down()`.
/// - Blur mid-press on a handled key: 1 `Cancel`, release swallowed.
#[test]
fn keys_down_unhandled_excludes_modifiers_and_blur_empties_and_cancels() {
    let mut r = Rig::new();
    let root = r.root();
    let _h = r.mount_child(
        root,
        [0.0, 0.0, 0.0, 0.0],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| match ev {
            Event::Key {
                key: Key::Character('h'),
                ..
            } if cx.pass() == Pass::LastStop => Handled::Yes,
            _ => Handled::No,
        }),
    );
    r.frame();

    // Press unhandled 'q' + modifier Shift -> 'q' in keys_down, Shift never in keys_down.
    r.dispatch(
        &[
            key_input(
                Key::Character('q'),
                Some(KeyCode::KEY_Q),
                true,
                false,
                Modifiers::NONE,
                r.stamp(10),
            ),
            key_input(
                Key::Named(NamedKey::Shift),
                Some(KeyCode::SHIFT_LEFT),
                true,
                false,
                Modifiers::SHIFT,
                r.stamp(12),
            ),
        ],
        12,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('w'),
            Some(KeyCode::KEY_W),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(15),
        )],
        15,
    );
    assert!(
        log[0].keys_down.contains(KeyCode::KEY_Q),
        "unhandled 'q' must be in keys_down"
    );
    assert!(
        !log[0].keys_down.contains(KeyCode::SHIFT_LEFT),
        "modifier must never enter keys_down"
    );
    assert_eq!(log[0].keys_down.len(), 1);

    // Blur drops Nobody entries and empties keys_down().
    let blur_log = r.dispatch(
        &[Input::Blur {
            stamp: r.stamp(20),
            cause: BlurCause::Elsewhere,
        }],
        20,
    );
    assert!(blur_log.is_empty(), "Nobody entries get no Event::Cancel");
    let after = r.dispatch(
        &[key_input(
            Key::Character('z'),
            Some(KeyCode::KEY_Z),
            true,
            false,
            Modifiers::NONE,
            r.stamp(25),
        )],
        25,
    );
    assert!(
        after[0].keys_down.is_empty(),
        "blur emptied unhandled keys_down"
    );
    r.dispatch(
        &[key_input(
            Key::Character('z'),
            Some(KeyCode::KEY_Z),
            false,
            false,
            Modifiers::NONE,
            r.stamp(26),
        )],
        26,
    );

    // Blur mid-press on handled 'h': 1 Cancel (Direct), keys_down empty, repeat & release swallowed.
    r.dispatch(
        &[key_input(
            Key::Character('h'),
            Some(KeyCode::KEY_H),
            true,
            false,
            Modifiers::NONE,
            r.stamp(30),
        )],
        30,
    );
    let blur_log = r.dispatch(
        &[Input::Blur {
            stamp: r.stamp(35),
            cause: BlurCause::Elsewhere,
        }],
        35,
    );
    assert_eq!(blur_log.len(), 1);
    assert_eq!(
        (
            blur_log[0].node,
            blur_log[0].pass,
            blur_log[0].kind.as_str()
        ),
        ("H", Pass::Direct, "cancel")
    );

    let swallow = r.dispatch(
        &[
            key_input(
                Key::Character('h'),
                Some(KeyCode::KEY_H),
                true,
                true,
                Modifiers::NONE,
                r.stamp(40),
            ),
            key_input(
                Key::Character('h'),
                Some(KeyCode::KEY_H),
                false,
                false,
                Modifiers::NONE,
                r.stamp(45),
            ),
        ],
        45,
    );
    assert!(
        swallow.is_empty(),
        "blurred press repeat and release must be swallowed: {swallow:?}"
    );
}

/// MT-D2 §6.4:
/// All three eviction scenarios:
/// 1. 9 keys all handled by `H` (hold on 1st): 9th evicts 1st -> `Event::Cancel` to `H`, 1st release reaches nobody.
/// 2. 8 `Nobody` entries + 1 `H` press (+ 1 more press): `H`'s entry kept, `Nobody` evicted, 0 `Cancel`.
/// 3. 1 `H` hold on 1st + 8 keys handled by `other`: 9th evicts `other`'s oldest (`Event::Cancel` to `other`), `H` stays!
#[test]
fn held_keys_eviction_priority_protects_hotkeys_and_cancels_evicted_node() {
    let codes = [
        (Key::Character('1'), KeyCode::DIGIT_1),
        (Key::Character('2'), KeyCode::DIGIT_2),
        (Key::Character('3'), KeyCode::DIGIT_3),
        (Key::Character('4'), KeyCode::DIGIT_4),
        (Key::Character('5'), KeyCode::DIGIT_5),
        (Key::Character('6'), KeyCode::DIGIT_6),
        (Key::Character('7'), KeyCode::DIGIT_7),
        (Key::Character('8'), KeyCode::DIGIT_8),
        (Key::Character('9'), KeyCode::DIGIT_9),
        (Key::Character('0'), KeyCode::DIGIT_0),
    ];

    // Scenario 1: 9 keys all handled by H.
    {
        let mut r = Rig::new();
        let root = r.root();
        let _h = r.mount_child(
            root,
            [0.0; 4],
            hotkeys_spec(false),
            Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, _| {
                if cx.pass() == Pass::LastStop {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }),
        );
        r.frame();
        for &(k, c) in &codes[..8] {
            r.dispatch(
                &[key_input(
                    k,
                    Some(c),
                    true,
                    false,
                    Modifiers::NONE,
                    r.stamp(10),
                )],
                10,
            );
        }
        // 9th press evicts 1st and sends Event::Cancel to H!
        let log = r.dispatch(
            &[key_input(
                codes[8].0,
                Some(codes[8].1),
                true,
                false,
                Modifiers::NONE,
                r.stamp(20),
            )],
            20,
        );
        assert!(
            log.iter()
                .any(|rec| rec.node == "H" && rec.pass == Pass::Direct && rec.kind == "cancel"),
            "9th H key must evict 1st and send Event::Cancel: {log:?}"
        );
        // The Cancel names the evicted press, so `H` can tell it from the
        // seven it still holds.
        let cancels: Vec<_> = log
            .iter()
            .filter(|rec| rec.kind == "cancel")
            .map(|rec| rec.key_code)
            .collect();
        assert_eq!(cancels, [Some(codes[0].1)], "the evicted key's code");
        // Releasing 1st reaches nobody (hold ended Cancelled, never Held).
        let rel1 = r.dispatch(
            &[key_input(
                codes[0].0,
                Some(codes[0].1),
                false,
                false,
                Modifiers::NONE,
                r.stamp(30),
            )],
            30,
        );
        assert!(rel1.is_empty(), "evicted 1st key release must reach nobody");
        // Releasing 9th reaches H.
        let rel9 = r.dispatch(
            &[key_input(
                codes[8].0,
                Some(codes[8].1),
                false,
                false,
                Modifiers::NONE,
                r.stamp(31),
            )],
            31,
        );
        assert_eq!(rel9.len(), 1);
        assert_eq!((rel9[0].node, rel9[0].pass), ("H", Pass::Direct));
    }

    // Scenario 2: 8 Nobody entries + 1 H press + 1 more Nobody press -> H stays!
    {
        let mut r = Rig::new();
        let root = r.root();
        let _h = r.mount_child(
            root,
            [0.0; 4],
            hotkeys_spec(false),
            Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| {
                if cx.pass() == Pass::LastStop
                    && matches!(
                        ev,
                        Event::Key {
                            key: Key::Character('9'),
                            ..
                        }
                    )
                {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }),
        );
        r.frame();
        for &(k, c) in &codes[..8] {
            r.dispatch(
                &[key_input(
                    k,
                    Some(c),
                    true,
                    false,
                    Modifiers::NONE,
                    r.stamp(10),
                )],
                10,
            );
        }
        // 9th handled by H -> evicts Nobody #0 (no cancel), keeps H!
        let log9 = r.dispatch(
            &[key_input(
                codes[8].0,
                Some(codes[8].1),
                true,
                false,
                Modifiers::NONE,
                r.stamp(20),
            )],
            20,
        );
        assert!(
            log9.iter().all(|rec| rec.kind != "cancel"),
            "evicting Nobody sends no Cancel"
        );
        // 10th unhandled -> evicts Nobody #1, H still kept!
        let log10 = r.dispatch(
            &[key_input(
                codes[9].0,
                Some(codes[9].1),
                true,
                false,
                Modifiers::NONE,
                r.stamp(25),
            )],
            25,
        );
        assert!(log10.iter().all(|rec| rec.kind != "cancel"));
        let rel9 = r.dispatch(
            &[key_input(
                codes[8].0,
                Some(codes[8].1),
                false,
                false,
                Modifiers::NONE,
                r.stamp(30),
            )],
            30,
        );
        assert_eq!(rel9.len(), 1, "H's press survived Nobody eviction");
        assert_eq!((rel9[0].node, rel9[0].pass), ("H", Pass::Direct));
    }

    // Scenario 3: 1 H hold on 1st + 8 keys handled by other -> evicts other's oldest with Cancel, H stays!
    {
        let mut r = Rig::new();
        let root = r.root();
        let _h = r.mount_child(
            root,
            [0.0; 4],
            hotkeys_spec(false),
            Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| {
                if cx.pass() == Pass::LastStop
                    && matches!(
                        ev,
                        Event::Key {
                            key: Key::Character('1'),
                            ..
                        }
                    )
                {
                    Handled::Yes
                } else {
                    Handled::No
                }
            }),
        );
        let other = r.mount_child(
            root,
            [0.0, 0.0, 100.0, 40.0],
            spec_with(FOCUSABLE),
            Probe::new(
                "other",
                Size::new(100.0, 40.0),
                Arc::clone(&r.log),
                |_, ev| {
                    if matches!(
                        ev,
                        Event::Key {
                            key: Key::Character('1'),
                            ..
                        }
                    ) {
                        Handled::No
                    } else {
                        Handled::Yes
                    }
                },
            ),
        );
        r.frame();
        r.phases.lease().focus(Some(other));
        r.dispatch(&[], 1);

        // 1st key -> H holds it at LastStop.
        r.dispatch(
            &[key_input(
                codes[0].0,
                Some(codes[0].1),
                true,
                false,
                Modifiers::NONE,
                r.stamp(10),
            )],
            10,
        );
        // Keys 2..=8 -> other holds 7 keys (total 8 in HeldKeys).
        for &(k, c) in &codes[1..8] {
            r.dispatch(
                &[key_input(
                    k,
                    Some(c),
                    true,
                    false,
                    Modifiers::NONE,
                    r.stamp(15),
                )],
                15,
            );
        }
        // Key 9 -> evicts other's oldest (key 2) with Event::Cancel to `other`; H stays!
        let log9 = r.dispatch(
            &[key_input(
                codes[8].0,
                Some(codes[8].1),
                true,
                false,
                Modifiers::NONE,
                r.stamp(20),
            )],
            20,
        );
        assert!(
            log9.iter()
                .any(|rec| rec.node == "other" && rec.pass == Pass::Direct && rec.kind == "cancel"),
            "other must receive Event::Cancel on eviction: {log9:?}"
        );
        assert!(
            log9.iter()
                .all(|rec| !(rec.node == "H" && rec.kind == "cancel")),
            "H must NOT be cancelled when a non-H Node exists: {log9:?}"
        );
        // Releasing key 2 (evicted from other) reaches nobody.
        let rel2 = r.dispatch(
            &[key_input(
                codes[1].0,
                Some(codes[1].1),
                false,
                false,
                Modifiers::NONE,
                r.stamp(25),
            )],
            25,
        );
        assert!(rel2.is_empty(), "evicted key 2 release must reach nobody");
        // Releasing key 1 (held by H) still reaches H!
        let rel1 = r.dispatch(
            &[key_input(
                codes[0].0,
                Some(codes[0].1),
                false,
                false,
                Modifiers::NONE,
                r.stamp(30),
            )],
            30,
        );
        assert_eq!(rel1.len(), 1, "H's hold stayed alive");
        assert_eq!((rel1[0].node, rel1[0].pass), ("H", Pass::Direct));
    }
}

/// MT-D2 §6.4:
/// `fresh_modifiers()` and `last_key_up()` across:
/// - Shift + B down/up + B -> stale
/// - Shift + `Input::Command` + B -> stale (`last_key_up` unchanged)
/// - Shift + `Input::MenuTook` (refused / repeat) + B -> stale (`last_key_up` unchanged)
/// - Shift + orphan release of X + B -> stale AND `last_key_up` == orphan release's stamp
/// - Modifier key-up does NOT move `last_key_up`
#[test]
fn fresh_modifiers_and_last_key_up_past_key_command_menu_took_and_orphan_release() {
    let mut r = Rig::new();
    let root = r.root();
    let _h = r.mount_child(
        root,
        [0.0; 4],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |_, _| Handled::No),
    );
    r.frame();

    // 1. Shift down at t=10 -> B at t=12 sees Shift fresh.
    r.dispatch(
        &[Input::Modifiers {
            modifiers: Modifiers::SHIFT,
            stamp: r.stamp(10),
        }],
        10,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(12),
        )],
        12,
    );
    assert_eq!(log[0].fresh_mods, Modifiers::SHIFT);
    assert_eq!(log[0].last_key_up, None);

    // Release B at t=20 -> next B at t=25 sees Shift stale and last_key_up == t=20.
    r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            false,
            false,
            Modifiers::SHIFT,
            r.stamp(20),
        )],
        20,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(25),
        )],
        25,
    );
    assert_eq!(log[0].fresh_mods, Modifiers::NONE, "Shift stale after B up");
    assert_eq!(log[0].last_key_up, Some(r.at(20)));
    r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            false,
            false,
            Modifiers::SHIFT,
            r.stamp(26),
        )],
        26,
    );

    // 2. Release Shift, press fresh Shift at t=30, then menu Command at t=35 -> stale, last_key_up stays t=26!
    r.dispatch(
        &[
            Input::Modifiers {
                modifiers: Modifiers::NONE,
                stamp: r.stamp(28),
            },
            Input::Modifiers {
                modifiers: Modifiers::SHIFT,
                stamp: r.stamp(30),
            },
            Input::Command {
                command: Command::App(CommandId(1)),
                text: Text::EMPTY,
                seen: 0,
                repeat: false,
                stamp: r.stamp(35),
            },
        ],
        35,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(40),
        )],
        40,
    );
    assert_eq!(
        log[0].fresh_mods,
        Modifiers::NONE,
        "Shift stale after Command"
    );
    assert_eq!(
        log[0].last_key_up,
        Some(r.at(26)),
        "Command does not move last_key_up"
    );
    r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            false,
            false,
            Modifiers::SHIFT,
            r.stamp(41),
        )],
        41,
    );

    // 3. Fresh Shift at t=50 + Input::MenuTook at t=55 (refused menu item, no Command) -> stale!
    r.dispatch(
        &[
            Input::Modifiers {
                modifiers: Modifiers::NONE,
                stamp: r.stamp(45),
            },
            Input::Modifiers {
                modifiers: Modifiers::SHIFT,
                stamp: r.stamp(50),
            },
            Input::MenuTook { stamp: r.stamp(55) },
        ],
        55,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(60),
        )],
        60,
    );
    assert_eq!(
        log[0].fresh_mods,
        Modifiers::NONE,
        "Shift stale after MenuTook (refused item)"
    );
    assert_eq!(
        log[0].last_key_up,
        Some(r.at(41)),
        "MenuTook does not move last_key_up"
    );

    // 4. Fresh Shift at t=70 + second Input::MenuTook at t=75 (menu-taken repeat) -> stale!
    r.dispatch(
        &[
            Input::Modifiers {
                modifiers: Modifiers::NONE,
                stamp: r.stamp(65),
            },
            Input::Modifiers {
                modifiers: Modifiers::SHIFT,
                stamp: r.stamp(70),
            },
            Input::MenuTook { stamp: r.stamp(75) },
        ],
        75,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(80),
        )],
        80,
    );
    assert_eq!(
        log[0].fresh_mods,
        Modifiers::NONE,
        "Shift stale after MenuTook repeat"
    );

    // 5. Fresh Shift at t=90 + orphan release of X at t=95 (no recorded press, delivered to no node!) -> stale AND last_key_up == t=95!
    r.dispatch(
        &[
            Input::Modifiers {
                modifiers: Modifiers::NONE,
                stamp: r.stamp(85),
            },
            Input::Modifiers {
                modifiers: Modifiers::SHIFT,
                stamp: r.stamp(90),
            },
        ],
        90,
    );
    let orphan = r.dispatch(
        &[key_input(
            Key::Character('x'),
            Some(KeyCode::KEY_X),
            false,
            false,
            Modifiers::SHIFT,
            r.stamp(95),
        )],
        95,
    );
    assert!(orphan.is_empty(), "orphan release delivers to no node");
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::SHIFT,
            r.stamp(100),
        )],
        100,
    );
    assert_eq!(
        log[0].fresh_mods,
        Modifiers::NONE,
        "Shift stale after orphan release"
    );
    assert_eq!(
        log[0].last_key_up,
        Some(r.at(95)),
        "orphan release still updates last_key_up"
    );

    // 6. Modifier key-up at t=110 does NOT move last_key_up.
    r.dispatch(
        &[key_input(
            Key::Named(NamedKey::Shift),
            Some(KeyCode::SHIFT_LEFT),
            false,
            false,
            Modifiers::NONE,
            r.stamp(110),
        )],
        110,
    );
    let log = r.dispatch(
        &[key_input(
            Key::Character('B'),
            Some(KeyCode::KEY_B),
            true,
            false,
            Modifiers::NONE,
            r.stamp(115),
        )],
        115,
    );
    assert_eq!(
        log[0].last_key_up,
        Some(r.at(95)),
        "modifier key-up never moves last_key_up"
    );
}

/// MT-D2 §6.4:
/// `Event::Modifiers` reaches `H` (`Pass::Direct`), and declining asks for 0 frames.
#[test]
fn event_modifiers_reaches_hotkeys_direct_and_declining_requests_no_frame() {
    let mut r = Rig::new();
    let root = r.root();
    let _h = r.mount_child(
        root,
        [0.0; 4],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |_, _| Handled::No),
    );
    r.frame();
    assert!(!r.phases.wants_frame(), "clean after initial frame");

    let log = r.dispatch(
        &[
            Input::Modifiers {
                modifiers: Modifiers::SHIFT,
                stamp: r.stamp(10),
            },
            Input::Modifiers {
                modifiers: Modifiers::NONE,
                stamp: r.stamp(20),
            },
        ],
        20,
    );
    assert_eq!(log.len(), 2);
    assert_eq!(
        (
            log[0].node,
            log[0].pass,
            log[0].key_code,
            log[0].kind.as_str()
        ),
        ("H", Pass::Direct, None, "mods:Modifiers(1)")
    );
    assert_eq!(
        (
            log[1].node,
            log[1].pass,
            log[1].key_code,
            log[1].kind.as_str()
        ),
        ("H", Pass::Direct, None, "mods:Modifiers(0)")
    );
    assert!(
        !r.phases.wants_frame(),
        "declining Event::Modifiers asks for no frame"
    );
}

/// MT-D2 §6.4: `MODAL` and focus rules:
/// - `MODAL` root mounted over focused field clears focus at next input (and `rehover()`),
///   delivers `FocusLost`.
/// - Plain `'x'` reaches neither field nor non-`in_modal` row on `H`; preempt still fires.
/// - `MODAL` root mounted mid-hold: release still reaches `H` (`Direct`).
/// - `MODAL` root mounted while focused field holds a press: first repeat after mount types
///   nothing anywhere (field included), and release still reaches field (`Direct`).
/// - Press `H` handled at `LastStop`, then focus moves: repeats & release still reach `H` (`Direct`).
/// - With no focus, `KEYS` root handles press: gets repeats until `MODAL | KEYS` mounts, then release only.
/// - Non-modal `KEYS` overlay with focus takes Escape before `H`; tooltip root takes no key.
#[test]
fn modal_focus_clear_repeat_suppression_direct_releases_and_overlays() {
    let mut r = Rig::new();
    let root = r.root();
    r.phases.lease().set_flags(root, KEYS).unwrap();

    let _h = r.mount_child(
        root,
        [0.0; 4],
        hotkeys_spec(true),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| match ev {
            Event::Key {
                key: Key::Character('p'),
                ..
            } if cx.pass() == Pass::Preempt => Handled::Yes,
            Event::Key {
                key: Key::Character('x'),
                ..
            } if cx.pass() == Pass::LastStop => {
                // Non-in_modal row: declines when modal() is true!
                if cx.modal() {
                    Handled::No
                } else {
                    Handled::Yes
                }
            }
            Event::Key {
                key: Key::Character('l'),
                ..
            } if cx.pass() == Pass::LastStop => Handled::Yes,
            _ => Handled::No,
        }),
    );

    let reverted = Arc::new(Mutex::new(false));
    let rev_flag = Arc::clone(&reverted);
    let field = r.mount_child(
        root,
        [0.0, 0.0, 200.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER | TEXT_ENTRY),
        Probe::new(
            "field",
            Size::new(200.0, 30.0),
            Arc::clone(&r.log),
            move |_, ev| {
                if matches!(ev, Event::FocusLost) {
                    *rev_flag.lock().unwrap() = true;
                }
                matches!(
                    ev,
                    Event::Key {
                        key: Key::Character('a' | 'x'),
                        ..
                    }
                )
                .then_some(Handled::Yes)
                .unwrap_or(Handled::No)
            },
        ),
    );
    let other_btn = r.mount_child(
        root,
        [0.0, 40.0, 100.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER),
        Probe::container("other_btn", Size::new(100.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();

    // 1. Focus field, start press 'a' (held by field), mount MODAL root mid-press!
    r.phases.lease().focus(Some(field));
    r.dispatch(&[], 1);
    assert_eq!(r.phases.focused(), Some(field));
    r.dispatch(
        &[key_input(
            Key::Character('a'),
            Some(KeyCode::KEY_A),
            true,
            false,
            Modifiers::NONE,
            r.stamp(10),
        )],
        10,
    );

    let modal1 = r.mount_root(
        spec_with(MODAL | POINTER | KEYS),
        Probe::container("modal1", r.viewport, Arc::clone(&r.log)),
    );
    // Next input is the FIRST REPEAT of 'a' right after modal mount (before rehover!):
    // check_modal_focus MUST clear focus BEFORE routing the repeat so repeat types nothing anywhere!
    let log = r.dispatch(
        &[key_input(
            Key::Character('a'),
            Some(KeyCode::KEY_A),
            true,
            true,
            Modifiers::NONE,
            r.stamp(20),
        )],
        20,
    );
    assert_eq!(
        r.phases.focused(),
        None,
        "MODAL mount cleared outside focus before repeat"
    );
    assert!(*reverted.lock().unwrap(), "FocusLost reverted the field");
    assert!(
        log.iter().all(|rec| !rec.kind.starts_with("key:")),
        "first repeat after MODAL mount must type nothing anywhere: {log:?}"
    );
    // Release of 'a' still reaches field Direct!
    let rel = r.dispatch(
        &[key_input(
            Key::Character('a'),
            Some(KeyCode::KEY_A),
            false,
            false,
            Modifiers::NONE,
            r.stamp(25),
        )],
        25,
    );
    assert_eq!(rel.len(), 1);
    assert_eq!(
        (rel[0].node, rel[0].pass, rel[0].kind.as_str()),
        ("field", Pass::Direct, "key:up:Character('a'):Modifiers(0)")
    );

    // 2. Under MODAL: plain 'x' reaches neither field nor non-in_modal row, while preempt 'p' fires!
    let x_log = r.dispatch(
        &[key_input(
            Key::Character('x'),
            Some(KeyCode::KEY_X),
            true,
            false,
            Modifiers::NONE,
            r.stamp(30),
        )],
        30,
    );
    assert!(
        x_log.iter().all(|rec| rec.node != "field"),
        "field must not hear 'x' under modal"
    );
    let h_last = x_log
        .iter()
        .find(|rec| rec.node == "H" && rec.pass == Pass::LastStop)
        .unwrap();
    assert!(h_last.modal, "H sees modal() == true at LastStop");
    r.dispatch(
        &[key_input(
            Key::Character('x'),
            Some(KeyCode::KEY_X),
            false,
            false,
            Modifiers::NONE,
            r.stamp(31),
        )],
        31,
    );

    let p_log = r.dispatch(
        &[
            key_input(
                Key::Character('p'),
                Some(KeyCode::KEY_P),
                true,
                false,
                Modifiers::NONE,
                r.stamp(35),
            ),
            key_input(
                Key::Character('p'),
                Some(KeyCode::KEY_P),
                false,
                false,
                Modifiers::NONE,
                r.stamp(36),
            ),
        ],
        36,
    );
    assert_eq!(p_log.len(), 2);
    assert_eq!(
        (p_log[0].node, p_log[0].pass, p_log[0].modal),
        ("H", Pass::Preempt, true)
    );
    assert_eq!((p_log[1].node, p_log[1].pass), ("H", Pass::Direct));

    r.phases.lease().unmount(modal1).unwrap();
    r.frame();

    // 3. MODAL mount clears focus on rehover() too (when frame runs before any input).
    *reverted.lock().unwrap() = false;
    r.phases.lease().focus(Some(field));
    r.dispatch(&[], 40);
    let modal_rehover = r.mount_root(
        spec_with(MODAL | POINTER | KEYS),
        Probe::container("modal_rehover", r.viewport, Arc::clone(&r.log)),
    );
    r.frame();
    r.phases.rehover(r.at(42));
    assert_eq!(
        r.phases.focused(),
        None,
        "rehover clears outside focus after MODAL mount"
    );
    assert!(*reverted.lock().unwrap());
    r.phases.lease().unmount(modal_rehover).unwrap();
    r.frame();

    // 4. MODAL mounted mid-hold on H -> release still reaches H Direct;
    //    AND press H handled at LastStop, then focus moves -> repeats & release still reach H Direct!
    r.dispatch(
        &[key_input(
            Key::Character('l'),
            Some(KeyCode::KEY_L),
            true,
            false,
            Modifiers::NONE,
            r.stamp(50),
        )],
        50,
    );
    r.phases.lease().focus(Some(other_btn));
    let modal2 = r.mount_root(
        spec_with(MODAL | POINTER | KEYS),
        Probe::container("modal2", r.viewport, Arc::clone(&r.log)),
    );
    r.frame();
    let rep_rel = r.dispatch(
        &[
            key_input(
                Key::Character('l'),
                Some(KeyCode::KEY_L),
                true,
                true,
                Modifiers::NONE,
                r.stamp(55),
            ),
            key_input(
                Key::Character('l'),
                Some(KeyCode::KEY_L),
                false,
                false,
                Modifiers::NONE,
                r.stamp(60),
            ),
        ],
        60,
    );
    let key_events: Vec<(&str, Pass)> = rep_rel
        .iter()
        .filter(|rec| rec.kind.starts_with("key:"))
        .map(|rec| (rec.node, rec.pass))
        .collect();
    assert_eq!(key_events, vec![("H", Pass::Direct), ("H", Pass::Direct)]);
    r.phases.lease().unmount(modal2).unwrap();
    r.frame();

    // 5. With no focus, KEYS root handles a press (missed by H) -> gets repeats until MODAL | KEYS mounts, then release only!
    let root_handles = Arc::new(Mutex::new(true));
    let rh = Arc::clone(&root_handles);
    let keys_root = r.mount_root(
        spec_with(KEYS | POINTER),
        Probe::new("keys_root", r.viewport, Arc::clone(&r.log), move |_, ev| {
            if *rh.lock().unwrap()
                && matches!(
                    ev,
                    Event::Key {
                        key: Key::Character('k'),
                        ..
                    }
                )
            {
                Handled::Yes
            } else {
                Handled::No
            }
        }),
    );
    r.frame();
    assert_eq!(r.phases.focused(), None);
    r.dispatch(
        &[key_input(
            Key::Character('k'),
            Some(KeyCode::KEY_K),
            true,
            false,
            Modifiers::NONE,
            r.stamp(70),
        )],
        70,
    );
    let rep_ok = r.dispatch(
        &[key_input(
            Key::Character('k'),
            Some(KeyCode::KEY_K),
            true,
            true,
            Modifiers::NONE,
            r.stamp(72),
        )],
        72,
    );
    assert_eq!(rep_ok.len(), 1);
    assert_eq!(
        (rep_ok[0].node, rep_ok[0].pass),
        ("keys_root", Pass::Direct)
    );

    let modal3 = r.mount_root(
        spec_with(MODAL | POINTER | KEYS),
        Probe::container("modal3", r.viewport, Arc::clone(&r.log)),
    );
    r.frame();
    let rep_blocked = r.dispatch(
        &[key_input(
            Key::Character('k'),
            Some(KeyCode::KEY_K),
            true,
            true,
            Modifiers::NONE,
            r.stamp(75),
        )],
        75,
    );
    assert!(
        rep_blocked.is_empty(),
        "MODAL | KEYS root mounted -> old KEYS root gets no more repeats"
    );
    let release_ok = r.dispatch(
        &[key_input(
            Key::Character('k'),
            Some(KeyCode::KEY_K),
            false,
            false,
            Modifiers::NONE,
            r.stamp(78),
        )],
        78,
    );
    assert_eq!(release_ok.len(), 1);
    assert_eq!(
        (release_ok[0].node, release_ok[0].pass),
        ("keys_root", Pass::Direct)
    );
    r.phases.lease().unmount(modal3).unwrap();
    r.phases.lease().unmount(keys_root).unwrap();

    // 6. Non-modal KEYS overlay with focus takes Escape before H; tooltip root takes no key.
    let overlay = r.mount_root(
        spec_with(NodeFlags::OVERLAY | KEYS | POINTER),
        Probe::new("overlay_esc", r.viewport, Arc::clone(&r.log), |_, ev| {
            matches!(
                ev,
                Event::Key {
                    key: Key::Named(NamedKey::Escape),
                    ..
                }
            )
            .then_some(Handled::Yes)
            .unwrap_or(Handled::No)
        }),
    );
    let ov_focus = r.mount_child(
        overlay,
        [0.0, 0.0, 100.0, 40.0],
        spec_with(FOCUSABLE),
        Probe::container("ov_focus", Size::new(100.0, 40.0), Arc::clone(&r.log)),
    );
    let tooltip = r.mount_root(
        spec_with(NodeFlags::OVERLAY),
        Probe::new(
            "tooltip",
            Size::new(100.0, 20.0),
            Arc::clone(&r.log),
            |_, _| Handled::Yes,
        ),
    );
    r.frame();
    r.phases.lease().focus(Some(ov_focus));
    r.dispatch(&[], 80);
    let esc_log = r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                true,
                false,
                Modifiers::NONE,
                r.stamp(85),
            ),
            key_input(
                Key::Named(NamedKey::Escape),
                Some(KeyCode::ESCAPE),
                false,
                false,
                Modifiers::NONE,
                r.stamp(86),
            ),
        ],
        86,
    );
    assert!(
        esc_log.iter().all(|rec| rec.node != "tooltip"),
        "tooltip takes no key"
    );
    assert!(
        esc_log
            .iter()
            .any(|rec| rec.node == "overlay_esc" && rec.pass == Pass::Route),
        "overlay takes Escape before H"
    );
    assert!(
        esc_log
            .iter()
            .all(|rec| !(rec.node == "H" && rec.pass == Pass::LastStop)),
        "overlay handled Escape so H LastStop did not run"
    );
    r.phases.lease().unmount(tooltip).unwrap();
    r.phases.lease().unmount(overlay).unwrap();
}

/// MT-D2 §6.4:
/// A `MODAL` root without `KEYS` (direct mount in release; `set_flags`
/// dropping `KEYS` in debug) mounted over a focused field in a main root
/// with a second `CLICK_FOCUS` field:
/// - After clear, unhandled Tab focuses the sheet's first `FOCUSABLE` stop
///   (none when it has none), never a main-root stop.
/// - Plain `'x'` with no focus reaches NO main-root `KEYS` node.
/// - A `KEYS` root mounted AFTER the sheet takes the no-focus Tab.
#[test]
fn modal_root_without_keys_scopes_tab_and_blocks_main_root_keys() {
    let mut r = Rig::new();
    let root = r.root();
    r.phases.lease().set_flags(root, KEYS).unwrap();

    let field1 = r.mount_child(
        root,
        [0.0, 0.0, 100.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER | TEXT_ENTRY),
        Probe::container("field1", Size::new(100.0, 30.0), Arc::clone(&r.log)),
    );
    let _field2 = r.mount_child(
        root,
        [0.0, 40.0, 100.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER | TEXT_ENTRY),
        Probe::container("field2", Size::new(100.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.phases.lease().focus(Some(field1));
    r.dispatch(&[], 1);
    assert_eq!(r.phases.focused(), Some(field1));

    // Mount MODAL root without KEYS (in debug, mount with KEYS then clear KEYS via set_flags;
    // in release, mount directly without KEYS).
    let sheet_flags = if cfg!(debug_assertions) {
        MODAL | POINTER | KEYS
    } else {
        MODAL | POINTER
    };
    let sheet = r.mount_root(
        spec_with(sheet_flags),
        Probe::container("sheet", r.viewport, Arc::clone(&r.log)),
    );
    if cfg!(debug_assertions) {
        r.phases.lease().set_flags(sheet, MODAL | POINTER).unwrap();
    }
    r.frame();

    // 1. Sheet has NO focusable stop yet: Tab clears field1 and leaves focus None (never field2!).
    r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                true,
                false,
                Modifiers::NONE,
                r.stamp(10),
            ),
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                false,
                false,
                Modifiers::NONE,
                r.stamp(11),
            ),
        ],
        11,
    );
    assert_eq!(
        r.phases.focused(),
        None,
        "empty MODAL sheet must never Tab into main root"
    );

    // 2. Plain 'x' with no focus reaches NO main-root KEYS node (and not sheet which lacks KEYS).
    let x_log = r.dispatch(
        &[
            key_input(
                Key::Character('x'),
                Some(KeyCode::KEY_X),
                true,
                false,
                Modifiers::NONE,
                r.stamp(15),
            ),
            key_input(
                Key::Character('x'),
                Some(KeyCode::KEY_X),
                false,
                false,
                Modifiers::NONE,
                r.stamp(16),
            ),
        ],
        16,
    );
    assert!(
        x_log.is_empty(),
        "MODAL without KEYS must block main-root KEYS: {x_log:?}"
    );

    // 3. Add a FOCUSABLE stop inside the sheet -> unhandled Tab focuses it!
    let sheet_btn = r.mount_child(
        sheet,
        [10.0, 10.0, 80.0, 30.0],
        spec_with(FOCUSABLE),
        Probe::container("sheet_btn", Size::new(80.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                true,
                false,
                Modifiers::NONE,
                r.stamp(20),
            ),
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                false,
                false,
                Modifiers::NONE,
                r.stamp(21),
            ),
        ],
        21,
    );
    assert_eq!(
        r.phases.focused(),
        Some(sheet_btn),
        "Tab focuses sheet's first FOCUSABLE stop"
    );

    // 4. Clear focus and mount a KEYS root AFTER the sheet -> no-focus Tab lands in that top root!
    r.phases.lease().focus(None);
    r.dispatch(&[], 25);
    let above = r.mount_root(
        spec_with(KEYS | POINTER),
        Probe::container("above", r.viewport, Arc::clone(&r.log)),
    );
    let above_btn = r.mount_child(
        above,
        [20.0, 20.0, 80.0, 30.0],
        spec_with(FOCUSABLE),
        Probe::container("above_btn", Size::new(80.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.dispatch(
        &[
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                true,
                false,
                Modifiers::NONE,
                r.stamp(30),
            ),
            key_input(
                Key::Named(NamedKey::Tab),
                Some(KeyCode::TAB),
                false,
                false,
                Modifiers::NONE,
                r.stamp(31),
            ),
        ],
        31,
    );
    assert_eq!(
        r.phases.focused(),
        Some(above_btn),
        "KEYS root above sheet takes no-focus Tab"
    );
}

/// MT-D2 §3.2 & §6.4:
/// Pin and report `size_of::<Input>()`, `size_of::<Event>()`,
/// `size_of::<HeldKeys>()`, and `size_of::<Phases>()`.
#[test]
fn input_event_and_held_keys_size_budget_report() {
    let input_size = size_of::<Input>();
    let event_size = size_of::<Event<'static>>();
    let held_size = Phases::held_keys_size();
    let phases_size = size_of::<Phases>();
    eprintln!(
        "MT-24 sizes: Input={input_size} B (largest variant: Input::Key), \
         Event={event_size} B, HeldKeys={held_size} B, Phases={phases_size} B, \
         Option<Instant>={} B",
        size_of::<Option<Instant>>()
    );
    assert!(input_size <= 88, "Input grew past 88 B: {input_size}");
    assert!(event_size <= 32, "Event grew past 32 B: {event_size}");
}

/// A key the text system types as one character on a focus that takes no
/// text (F-494's path) takes a fresh press's passes (MT-D2 §3.1): the
/// focus hears it on the route, `H` at `LastStop` takes it, then hears its
/// release `Direct`, and the release counts as a key's (`last_key_up`).
#[test]
fn a_typed_character_on_a_plain_focus_reaches_hotkeys_at_last_stop() {
    let mut r = Rig::new();
    let root = r.root();
    let button = r.mount_child(
        root,
        [0.0, 0.0, 50.0, 20.0],
        spec_with(FOCUSABLE | KEYS | POINTER),
        Probe::container("button", Size::new(50.0, 20.0), Arc::clone(&r.log)),
    );
    let _h = r.mount_child(
        root,
        [0.0; 4],
        hotkeys_spec(false),
        Probe::new("H", Size::ZERO, Arc::clone(&r.log), |cx, ev| {
            if matches!(
                ev,
                Event::Key {
                    key: Key::Character('j'),
                    pressed: true,
                    ..
                }
            ) && cx.pass() == Pass::LastStop
            {
                Handled::Yes
            } else {
                Handled::No
            }
        }),
    );
    r.frame();
    r.phases.lease().focus(Some(button));
    r.dispatch(&[], 5);
    assert_eq!(r.phases.focused(), Some(button));
    let text = r.pending.text("j");
    let typed = Input::Text {
        input: TextInput::Insert {
            text,
            typed: Some(Modifiers::NONE),
            replace: None,
        },
        entry: TextEntry::fresh(1),
        stamp: r.stamp(10),
    };
    let log = r.dispatch(&[typed], 10);
    let heard: Vec<_> = log
        .iter()
        .filter(|rec| rec.kind.starts_with("key:"))
        .map(|rec| (rec.node, rec.pass, rec.kind.split(':').nth(1).unwrap_or("")))
        .collect();
    assert_eq!(
        heard,
        [
            ("button", Pass::Route, "down"),
            ("H", Pass::LastStop, "down"),
            ("H", Pass::Direct, "up"),
        ],
        "{log:?}"
    );
    let up = log
        .iter()
        .find(|rec| rec.kind.starts_with("key:up"))
        .expect("the release");
    assert_eq!(up.last_key_up, Some(r.at(10)), "the release counts");
}

/// A sheet that asks for its own focus as it mounts takes it from the
/// focus below (its check, at the next input, keeps it), and its unmount
/// takes the focus with it: a hand-mounted `MODAL` root records no return
/// target (a pop-up's root does, `popup_tests`).
#[test]
fn a_sheet_takes_the_focus_it_asks_for_as_it_mounts() {
    let mut r = Rig::new();
    let root = r.root();
    let field = r.mount_child(
        root,
        [0.0, 0.0, 200.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER),
        Probe::container("field", Size::new(200.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.phases.lease().focus(Some(field));
    r.dispatch(&[], 1);
    assert_eq!(r.phases.focused(), Some(field));

    // A sheet mounts and asks for its own field's focus at once.
    let sheet = r.mount_root(
        spec_with(MODAL | KEYS | POINTER),
        Probe::container("sheet", Size::new(300.0, 200.0), Arc::clone(&r.log)),
    );
    let inner = r.mount_child(
        sheet,
        [0.0, 0.0, 100.0, 30.0],
        spec_with(FOCUSABLE | CLICK_FOCUS | POINTER),
        Probe::container("inner", Size::new(100.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.phases.lease().focus(Some(inner));
    let log = r.dispatch(&[], 10);
    assert_eq!(r.phases.focused(), Some(inner));
    let moves: Vec<_> = log
        .iter()
        .filter(|rec| rec.kind.starts_with("focus_"))
        .map(|rec| (rec.node, rec.kind.as_str()))
        .collect();
    assert_eq!(
        moves,
        [("field", "focus_lost"), ("inner", "focus_gained:Program")]
    );
    // The next input runs the sheet's check, which keeps it.
    let base = r.base;
    let q = |pressed, ms| {
        key_input(
            Key::Character('q'),
            Some(KeyCode::KEY_Q),
            pressed,
            false,
            Modifiers::NONE,
            Stamp::at(base + Duration::from_millis(ms)),
        )
    };
    r.dispatch(&[q(true, 12), q(false, 13)], 13);
    assert_eq!(r.phases.focused(), Some(inner), "kept by the check");

    // The sheet closes, and its focus goes with it; a second sheet mounts
    // over no focus.
    r.phases.lease().unmount(sheet).unwrap();
    r.frame();
    r.dispatch(&[q(true, 20), q(false, 21)], 21);
    assert_eq!(r.phases.focused(), None);
    let _second = r.mount_root(
        spec_with(MODAL | KEYS | POINTER),
        Probe::container("second", Size::new(300.0, 200.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.dispatch(&[q(true, 30), q(false, 31)], 31);
    assert_eq!(r.phases.focused(), None);
}

/// The modal trap holds for a fallback: a focus below a `MODAL` root that
/// unmounts before the sheet's check falls to none, not to its focusable
/// ancestor below the sheet, and not left on the gone node.
#[test]
fn a_gone_focus_under_a_sheet_falls_to_none() {
    let mut r = Rig::new();
    let root = r.root();
    let field = r.mount_child(
        root,
        [0.0, 0.0, 200.0, 30.0],
        spec_with(FOCUSABLE | POINTER),
        Probe::container("field", Size::new(200.0, 30.0), Arc::clone(&r.log)),
    );
    let inner = r.mount_child(
        field,
        [0.0, 0.0, 100.0, 30.0],
        spec_with(FOCUSABLE | POINTER),
        Probe::container("inner", Size::new(100.0, 30.0), Arc::clone(&r.log)),
    );
    r.frame();
    r.phases.lease().focus(Some(inner));
    r.dispatch(&[], 1);
    assert_eq!(r.phases.focused(), Some(inner));

    let _sheet = r.mount_root(
        spec_with(MODAL | KEYS | POINTER),
        Probe::container("sheet", Size::new(300.0, 200.0), Arc::clone(&r.log)),
    );
    r.phases.lease().unmount(inner).unwrap();
    r.frame();
    let base = r.base;
    let q = |pressed, ms| {
        key_input(
            Key::Character('q'),
            Some(KeyCode::KEY_Q),
            pressed,
            false,
            Modifiers::NONE,
            Stamp::at(base + Duration::from_millis(ms)),
        )
    };
    r.dispatch(&[q(true, 10), q(false, 11)], 11);
    assert_eq!(r.phases.focused(), None, "not the field below the sheet");
}

/// The scroll-track setting (F-928) reaches a press's handler: off until
/// set, each press reads the value set before its dispatch, and it shares
/// the input flags with Full Keyboard Access without either moving the
/// other.
#[test]
fn a_press_reads_the_scroll_track_setting() {
    let mut r = Rig::new();
    let root = r.root();
    let _bar = r.mount_child(
        root,
        [0.0, 0.0, 100.0, 100.0],
        spec_with(POINTER),
        Probe::new(
            "bar",
            Size::new(100.0, 100.0),
            Arc::clone(&r.log),
            |_, _| Handled::Yes,
        ),
    );
    r.frame();
    let press = |r: &mut Rig, ms: u64| -> Vec<(String, bool)> {
        let at = Point::new(10.0, 10.0);
        let (down, up) = (r.stamp(ms), r.stamp(ms + 1));
        r.dispatch(
            &[
                Input::Down {
                    button: Button::Primary,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: down,
                },
                Input::Up {
                    button: Button::Primary,
                    at,
                    modifiers: Modifiers::NONE,
                    stamp: up,
                },
            ],
            ms + 1,
        )
        .into_iter()
        // The press's own events: the hover's enter and leave pass by.
        .filter(|rec| rec.node == "bar" && (rec.kind == "down" || rec.kind == "up"))
        .map(|rec| (rec.kind, rec.track_jumps))
        .collect()
    };
    let pages = vec![("down".to_owned(), false), ("up".to_owned(), false)];
    let jumps = vec![("down".to_owned(), true), ("up".to_owned(), true)];

    assert!(
        !r.phases.scroll_track_jumps(),
        "a track press pages until told"
    );
    assert_eq!(press(&mut r, 10), pages);

    r.phases.set_scroll_track_jumps(true);
    assert!(r.phases.scroll_track_jumps());
    assert_eq!(press(&mut r, 20), jumps);

    // Full Keyboard Access shares the byte: neither setter moves the other.
    r.phases.set_full_keyboard_access(false);
    assert!(r.phases.scroll_track_jumps());
    assert_eq!(press(&mut r, 30), jumps);
    r.phases.set_scroll_track_jumps(false);
    assert!(!r.phases.full_keyboard_access());
    assert_eq!(press(&mut r, 40), pages);
    r.phases.set_full_keyboard_access(true);
    assert!(!r.phases.scroll_track_jumps());
    assert!(r.phases.full_keyboard_access());
}
