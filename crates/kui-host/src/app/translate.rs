//! The input translator: one window's winit events to the host's input
//! events, on the main thread.
//!
//! The host calls [`InputTranslator::translate`] from winit's
//! `window_event`, and sends the host events it gives, in order, to the
//! window's loop. It must run there: the [`EventClock`] reads the OS time
//! of the `NSEvent` AppKit is dispatching, and the wheel reads that
//! event's phases, which are only that event's while winit's handler runs.
//!
//! What it translates:
//! - `CursorMoved` → `MouseMoved`, in logical pixels;
//! - `MouseInput` → `MouseButton`, at the last cursor position, with the
//!   latest modifiers;
//! - `CursorEntered` → `WindowPointerEntered`, and `CursorLeft` →
//!   `MouseLeft`;
//! - `KeyboardInput` → `Keyboard` `Pressed` (with its repeat flag and the
//!   text it typed) or `Released`;
//! - `ModifiersChanged` → `Keyboard` `ModifiersChanged`;
//! - `Focused` → `WindowFocusGained` or `WindowFocusLost`, the loss's
//!   cause `Elsewhere`: the translator knows no sheets, and the process
//!   executor, which keeps the live-sheet table, tags a loss to the
//!   window's own sheet (`ProcessExecutor::tag_focus_loss`);
//! - `MouseWheel` → `PointerSignal` or `WheelSequence` (below).
//!
//! Each of those is one `WindowEvent::Input`, except the wheel's and a
//! noted key's (below). `ScaleFactorChanged` updates the scale and yields
//! nothing. A pinch, the other trackpad gestures and winit's IME events
//! yield nothing: winit's IME stays off, and the text system's input comes
//! from kui-host's text view instead. Nor does a file
//! drop: winit gives no position with it, and AppKit sends no moves during
//! a drag, so the last cursor position is not where it landed. Any other
//! event yields nothing.
//!
//! **The wheel.** A wheel event lands at the last cursor position, its
//! delta in logical pixels, or in lines for a wheel's click. A click, or a
//! precise scroll with no phase (some mice), is a `PointerSignal`. A
//! trackpad's scroll is a sequence, one [`WheelSequenceId`] from the
//! fingers' touch through the momentum after their lift, carried as
//! `WheelSequence` events:
//! - the fingers' part is `Direct`: `PanZoomStart` at the touch (AppKit's
//!   `MayBegin`, or its `Began` without one), a `PanZoomUpdate` per move
//!   (also for a start's own delta, so a start with a delta is two
//!   events), then `PanZoomEnd` at the lift or `PanZoomCancel`;
//! - the momentum is `Momentum`, each event a scroll signal with its
//!   phase: `Start`, `Update`, then `End`, or `Cancel`.
//!
//! winit folds AppKit's two phases, `phase` and `momentumPhase`, into one
//! `TouchPhase`, and a cancel into `Ended`, so on macOS the translator
//! reads both from the current `NSEvent`, which is the scroll winit
//! translated (a re-entrant dispatch aside, as for the clock: a read
//! whose phases winit would not have folded into the event's phase is not
//! used). Without them (another platform, or that check failing) winit's
//! phase alone decides: `Started` begins a direct sequence, `Moved` goes on
//! with the open sequence or is a signal with none open, and `Ended` and
//! `Cancelled` end the open one; momentum is then not told apart. On
//! Wayland winit reports `Ended` only on the compositor's axis stop, which
//! a wheel that scrolls without discrete steps may never get, so its
//! sequence could stay open: an idle end is owed when Linux work starts
//! (F-263).
//!
//! A touch, or the fingers' begin or change over a running momentum,
//! first ends the open sequence with a cancel (a touch during momentum:
//! AppKit may stop the momentum without its end), so a wheel event is at
//! most three host events. A begin over an open direct part goes on with
//! it, since `MayBegin` then `Began` is one sequence. A change or momentum
//! that finds nothing open opens its sequence (a missed begin), momentum
//! over an open direct part ends that part first (a missed lift), and an
//! end with nothing open yields nothing.
//!
//! So the fingers' part and the momentum each end once. A lift with no
//! momentum after it is its sequence's last event: a consumer learns that
//! the sequence is over when the next one starts. kui-app does just that:
//! it ends such a sequence for kui-core with a cancelled wheel when an
//! event of another id arrives, so momentum that opens its own sequence
//! after the lift is not taken by the latch of the sequence before it.
//!
//! Every pointer, key and modifier event is stamped with its OS event time
//! through the host's [`EventClock`]. A focus change arrives as an AppKit
//! notification with no `NSEvent` of its own, so it is stamped with its
//! receipt ([`EventClock::receipt`]), in time order with the input around
//! it.
//!
//! A press's text is what it typed. winit fills it for every press, so
//! Command+C carries `"c"` and Return `"\r"`. A press with Control or
//! Command held, or whose text holds a control character, carries none.
//! Option types on macOS, so a press with Option keeps its text. The text
//! is winit's own [`KeyText`], taken without a copy: a press allocates
//! nothing (the one text built here, Space's below, is stored inline).
//!
//! A dead key types nothing. On a US layout Option-e starts an accent:
//! AppKit gives the press no characters, but winit still fills its text from
//! the key with Option ignored ("e"), so Option-e then e would type "eé".
//! On macOS a press therefore keeps winit's text only when winit's
//! `text_with_all_modifiers`, which is AppKit's characters, has some
//! (`composed`). The next character key's text is then AppKit's: the
//! composed "é", or the accent and the key ("´q") when they do not compose.
//! The text otherwise stays winit's: AppKit's characters for an arrow, Home,
//! End or Fn-Delete are function-key code points (U+F700 to U+F8FF), which
//! would type, while winit gives those keys no text. Space is the one
//! exception: winit gives it " " whatever AppKit says, so when AppKit's
//! characters differ from that, they are the text. A dead key then Space
//! types the accent alone (on US International, ' then Space types an
//! apostrophe), and Option-Space types a no-break space, as in AppKit's own
//! text fields. Space is the only named key whose text can type (Return's,
//! Tab's, Backspace's and Escape's are control characters), so the
//! function-key code points cannot reach the text. Once a text field takes
//! its input through the input method, this path serves only the widgets
//! with the input method off.
//!
//! **⌘.** On macOS Command-period is the platform's cancel, as Escape is
//! (MT-D2 rule 8). AppKit sends it as `cancelOperation:`, and the text view
//! forwards it with a cancel note ([`KeyNote::cancel`]), so AppKit, not the
//! key's character, decides which key is the cancel (a layout whose Command
//! map differs from its own keeps AppKit's choice). A first press with that
//! note is reported as the logical key Escape with Command cleared from the
//! event's modifiers (the held modifiers still have it), its physical key
//! kept, and no text; so are its repeats. Each such press gets one Escape
//! release (key-up pairing): the key's own while Command is held (winit's
//! `sendEvent:` hands a Command key-up to the key window, which AppKit
//! alone would not), or one the translator makes, with the modifiers held
//! before it (less Command), stamped as the event that made it and sent
//! before it: when Command goes up first; when the window loses key (the
//! key's own release goes to the window that took key: winit reports the
//! modifiers released first, so the Command arm makes it, and the focus
//! loss's own arm is the backstop); or at a first press that starts the
//! alias again, on this key or another, or that is this key's and not the
//! cancel, when the release never came. After a made release the key's own
//! repeats and release are dropped, until its next first press here (one
//! held across a key loss and back is dropped too: a ⌘. key still held
//! then would otherwise repeat "."). A repeat never starts the alias (a
//! held "." stays "." when Command goes down). A composition takes ⌘.
//! before winit sees it
//! (`crate::window::text_view`), so a key that reaches the translator has
//! no marked text under it. The core and the widgets test one logical
//! cancel.
//!
//! **A noted key.** While the focus takes text, the text view routes each
//! key through the text system, and a key the system turned into commands
//! goes on to winit with a [`KeyNote`] (`crate::input::text`). The
//! translator takes the note with the key's press: the press carries no
//! text, since the system typed none, and carries the note's first
//! command; the others follow it as `Text` `Command` events, stamped as
//! the key. So a key is at most three host events.
//!
//! On X11 and Windows, winit sends synthetic key presses for the keys held
//! when a window gains focus, and synthetic releases for those held when it
//! loses it. The presses are dropped, since the user typed nothing in this
//! window; the releases are kept. On macOS winit sends neither: keys held at
//! a focus loss get no release, except the ⌘. alias's key (above). The core
//! sees `WindowFocusLost`, preceded,
//! when a modifier was held, by a `ModifiersChanged` with nothing held.

use std::borrow::Cow;

use winit::event::{ElementState, KeyEvent, MouseScrollDelta, TouchPhase, WindowEvent};

use super::event_clock::{EventClock, OsInputKind};
use crate::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind, WindowEvent as HostEvent,
};
use crate::input::{
    EventTimestamp, FocusLossCause, InputEvent, Key, KeyNote, KeyNotes, KeyText, KeyboardEvent,
    Modifiers, NamedKey, PhysicalKey, PointerGestureEvent, PointerSignalEvent, ScrollDelta,
    TextEntry, TextInputEvent,
};

/// The host events one winit event stands for, in order (module doc):
/// none, one, or for a wheel event or a noted key up to three, after the
/// release the ⌘. alias owes, if any.
#[derive(Debug, Default)]
pub struct Translated {
    events: [Option<HostEvent>; TRANSLATED],
    len: usize,
    next: usize,
}

/// The most host events one winit event stands for: a release the ⌘.
/// alias owes, then a noted key and its note's other commands.
const TRANSLATED: usize = 1 + KeyNote::COMMANDS;
// A wheel event's three fit too.
const _: () = assert!(TRANSLATED >= 3);

impl Translated {
    /// Add `event` after the others.
    fn push(&mut self, event: HostEvent) {
        self.events[self.len] = Some(event);
        self.len += 1;
    }
}

impl Iterator for Translated {
    type Item = HostEvent;

    fn next(&mut self) -> Option<HostEvent> {
        let event = self.events.get_mut(self.next)?.take()?;
        self.next += 1;
        Some(event)
    }
}

/// `input` into `out`, then the commands after the first of its key's
/// `note`, if any, stamped as the key (module doc).
fn noted_input(input: InputEvent, note: Option<KeyNote>, out: &mut Translated) {
    let timestamp = input.timestamp();
    out.push(HostEvent::Input(input));
    for &command in note.iter().flat_map(|note| &note.commands[1..]).flatten() {
        out.push(HostEvent::Input(InputEvent::Text {
            input: TextInputEvent::Command(command),
            entry: TextEntry::UNNUMBERED,
            typed: None,
            timestamp,
        }));
    }
}

/// The trackpad sequence a translator has open (module doc).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Open {
    /// None.
    #[default]
    None,
    /// The fingers are on the trackpad.
    Direct(WheelSequenceId),
    /// The fingers lifted: momentum may follow, under the same id.
    Lifted(WheelSequenceId),
    /// The momentum after the lift is running.
    Momentum(WheelSequenceId),
}

/// One wheel event's place in its sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scroll {
    /// No sequence: a wheel's click, or a precise scroll with no phase.
    Signal,
    /// The fingers' own scroll.
    Direct(Step),
    /// The momentum after the lift.
    Momentum(Step),
}

/// A step of a sequence's part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The fingers touched with no scroll yet (AppKit's `MayBegin`).
    Touch,
    /// It began.
    Begin,
    /// It went on.
    Change,
    /// It ended.
    End,
    /// It was cancelled.
    Cancel,
}

/// A scroll's two AppKit phases: raw `NSEventPhase` bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AppKitPhases {
    /// `NSEvent.phase`, the fingers'.
    phase: usize,
    /// `NSEvent.momentumPhase`.
    momentum: usize,
}

// Raw `NSEventPhase` bits (objc2-app-kit 0.3.2, `NSEvent.rs:547-565`).
const BEGAN: usize = 1;
const ENDED: usize = 1 << 3;
const CANCELLED: usize = 1 << 4;
const MAY_BEGIN: usize = 1 << 5;

/// Translates one window's winit events. One per window, on the main
/// thread; the [`EventClock`] it stamps with is the host's, one for every
/// window.
#[derive(Debug)]
pub struct InputTranslator {
    /// Physical pixels per logical pixel.
    scale_factor: f64,
    /// The latest modifiers winit reported.
    modifiers: Modifiers,
    /// The last cursor position, in logical pixels: a button press and a
    /// wheel event carry no position of their own.
    cursor: (f32, f32),
    /// The trackpad sequence open now.
    open: Open,
    /// The last sequence id given.
    sequence: u64,
    /// The text view's notes for the keys it forwards (module doc).
    notes: KeyNotes,
    /// The key whose press reported ⌘. as Escape, until its release
    /// (module doc).
    cancel: Option<CancelKey>,
    /// The Escape release the ⌘. alias owes, sent before the event that
    /// made it (module doc).
    owed: Option<InputEvent>,
}

impl InputTranslator {
    /// A translator for a window at `scale_factor`, with no modifier held
    /// and the cursor at the window's origin.
    pub fn new(scale_factor: f64) -> Self {
        Self {
            scale_factor,
            modifiers: Modifiers::default(),
            cursor: (0.0, 0.0),
            open: Open::None,
            sequence: 0,
            notes: KeyNotes::new(),
            cancel: None,
            owed: None,
        }
    }

    /// The notes this translator takes, for the window's text view to
    /// leave (module doc).
    pub fn key_notes(&self) -> KeyNotes {
        self.notes.clone()
    }

    /// The window's scale changed (winit's `ScaleFactorChanged`).
    const fn set_scale_factor(&mut self, scale_factor: f64) {
        self.scale_factor = scale_factor;
    }

    /// The latest modifiers winit reported.
    pub const fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Translate `event`, stamping it with `clock`: nothing for an event
    /// that is not input, or not input this translator handles (see the
    /// module doc).
    pub fn translate(&mut self, event: &WindowEvent, clock: &mut EventClock) -> Translated {
        let mut out = Translated::default();
        if let WindowEvent::MouseWheel { delta, phase, .. } = event {
            let timestamp = clock.stamp(OsInputKind::Wheel);
            self.wheel(*delta, *phase, appkit_phases(), timestamp, &mut out);
        } else {
            let input = self.input(event, clock);
            self.emit(input, &mut out);
        }
        out
    }

    /// `input` into `out`, with its key's note's other commands, after the
    /// release the ⌘. alias owes, if any (module doc).
    fn emit(&mut self, input: Option<(InputEvent, Option<KeyNote>)>, out: &mut Translated) {
        if let Some(release) = self.owed.take() {
            out.push(HostEvent::Input(release));
        }
        if let Some((input, note)) = input {
            noted_input(input, note, out);
        }
    }

    /// The input event `event` is, if any, with a pressed key's note; the
    /// wheel's are [`Self::wheel`]'s.
    fn input(
        &mut self,
        event: &WindowEvent,
        clock: &mut EventClock,
    ) -> Option<(InputEvent, Option<KeyNote>)> {
        let input = match event {
            WindowEvent::CursorMoved { position, .. } => {
                Some(self.moved(position.x, position.y, clock.stamp(OsInputKind::Pointer)))
            }
            WindowEvent::MouseInput { state, button, .. } => Some(self.button(
                (*button).into(),
                *state == ElementState::Pressed,
                clock.stamp(OsInputKind::Button),
            )),
            WindowEvent::CursorEntered { .. } => Some(InputEvent::WindowPointerEntered {
                timestamp: clock.stamp(OsInputKind::Entered),
            }),
            WindowEvent::CursorLeft { .. } => Some(InputEvent::MouseLeft {
                timestamp: clock.stamp(OsInputKind::Exited),
            }),
            WindowEvent::KeyboardInput {
                event:
                    event @ KeyEvent {
                        logical_key,
                        physical_key,
                        text,
                        state,
                        repeat,
                        ..
                    },
                is_synthetic,
                ..
            } => {
                // No test reaches this arm: winit's `KeyEvent` has private
                // fields. The `key`, `delivers_key` and `composed` helpers it
                // calls are tested; the arm itself is checked by reading.
                let pressed = *state == ElementState::Pressed;
                // A dropped synthetic press is not stamped, so the clock's
                // counts see only input that reaches the window (a key the
                // ⌘. alias drops did reach it; a made release is no input).
                if !delivers_key(pressed, *is_synthetic) {
                    return None;
                }
                #[cfg(target_os = "macos")]
                let text = {
                    use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
                    composed(text.as_ref(), event.text_with_all_modifiers())
                };
                #[cfg(not(target_os = "macos"))]
                let text = {
                    let _ = event;
                    text.as_ref().map(Cow::Borrowed)
                };
                let note = self.noted(*physical_key, pressed);
                let timestamp = clock.stamp(OsInputKind::Key);
                let key = Key::from(logical_key);
                let physical_key = PhysicalKey::from(*physical_key);
                let text = text.as_deref();
                let event = self.key(key, physical_key, pressed, *repeat, text, note, timestamp)?;
                return Some((event, note));
            }
            WindowEvent::ModifiersChanged(modifiers) => Some(self.modifiers_changed(
                modifiers.state().into(),
                clock.stamp(OsInputKind::Modifiers),
            )),
            WindowEvent::Focused(true) => Some(InputEvent::WindowFocusGained {
                timestamp: clock.receipt(),
            }),
            WindowEvent::Focused(false) => {
                let timestamp = clock.receipt();
                // A key held now is released in the window that took key.
                self.owe_release(timestamp);
                Some(InputEvent::WindowFocusLost {
                    cause: FocusLossCause::Elsewhere,
                    timestamp,
                })
            }
            // Not reached by a test (winit's size writer has private fields);
            // the setter it calls is tested.
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.set_scale_factor(*scale_factor);
                None
            }
            _ => None,
        };
        input.map(|input| (input, None))
    }

    /// The text view's note for the key `physical_key`, when it is pressed
    /// and noted (module doc). A note's key code gives the physical key
    /// winit makes from it, whether or not winit's table maps it back.
    fn noted(&self, physical_key: winit::keyboard::PhysicalKey, pressed: bool) -> Option<KeyNote> {
        #[cfg(target_os = "macos")]
        {
            use winit::keyboard::PhysicalKey as WinitPhysical;
            use winit::platform::scancode::PhysicalKeyExtScancode;
            pressed
                .then(|| {
                    self.notes
                        .take(|code| WinitPhysical::from_scancode(code) == physical_key)
                })
                .flatten()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (physical_key, pressed);
            None
        }
    }

    /// The cursor moved to physical `(x, y)`.
    fn moved(&mut self, x: f64, y: f64, timestamp: EventTimestamp) -> InputEvent {
        let cursor = (
            (x / self.scale_factor) as f32,
            (y / self.scale_factor) as f32,
        );
        self.cursor = cursor;
        InputEvent::MouseMoved {
            x: cursor.0,
            y: cursor.1,
            timestamp,
        }
    }

    /// A button went down or up at the last cursor position.
    const fn button(
        &self,
        button: crate::input::MouseButton,
        pressed: bool,
        timestamp: EventTimestamp,
    ) -> InputEvent {
        InputEvent::MouseButton {
            button,
            pressed,
            modifiers: self.modifiers,
            x: self.cursor.0,
            y: self.cursor.1,
            timestamp,
        }
    }

    /// A key went down (with its repeat flag and the text it typed) or up.
    /// A noted press types nothing and carries its note's first command.
    /// ⌘. (a first press with a cancel note) and its key's repeats and
    /// release are Escape, with Command cleared and no text; nothing once
    /// the alias made the key's release (module doc).
    #[allow(
        clippy::too_many_arguments,
        reason = "one key's fields, as winit gives them, and its note"
    )]
    fn key(
        &mut self,
        key: Key,
        physical_key: PhysicalKey,
        pressed: bool,
        repeat: bool,
        text: Option<&KeyText>,
        note: Option<KeyNote>,
        timestamp: EventTimestamp,
    ) -> Option<InputEvent> {
        let mut modifiers = self.modifiers;
        let cancel_note = note.is_some_and(|note| note.cancel);
        let alias = self.cancel_alias(physical_key, pressed, repeat, cancel_note, timestamp);
        if alias == Alias::Dropped {
            return None;
        }
        let cancel = alias == Alias::Escape;
        let key = if cancel {
            modifiers.super_key = false;
            Key::Named(NamedKey::Escape)
        } else {
            key
        };
        let event = if pressed {
            KeyboardEvent::Pressed {
                key,
                physical_key,
                modifiers,
                repeat,
                text: text
                    .filter(|text| !cancel && note.is_none() && typed(text, modifiers))
                    .cloned(),
                command: note.and_then(|note| note.commands[0]),
            }
        } else {
            KeyboardEvent::Released {
                key,
                physical_key,
                modifiers,
            }
        };
        Some(InputEvent::Keyboard { event, timestamp })
    }

    /// What the ⌘. alias makes of this key event of `physical_key`
    /// (module doc): a first press with a cancel note (`cancel_note`)
    /// starts the alias, and it, or any other first press of the alias's
    /// key, first owes the release that never came; the key's release ends
    /// it.
    fn cancel_alias(
        &mut self,
        physical_key: PhysicalKey,
        pressed: bool,
        repeat: bool,
        cancel_note: bool,
        timestamp: EventTimestamp,
    ) -> Alias {
        let held = self.cancel.map(CancelKey::key) == Some(physical_key);
        if pressed && !repeat {
            if CANCEL_ALIAS && cancel_note {
                self.owe_release(timestamp);
                self.cancel = Some(CancelKey::Down(physical_key));
                return Alias::Escape;
            }
            if held {
                self.owe_release(timestamp);
                self.cancel = None;
            }
            return Alias::Key;
        }
        let alias = match self.cancel {
            Some(CancelKey::Down(_)) if held => Alias::Escape,
            Some(CancelKey::Released(_)) if held => Alias::Dropped,
            _ => return Alias::Key,
        };
        if !pressed {
            self.cancel = None;
        }
        alias
    }

    /// Owe the Escape release of the ⌘. alias's key while it is down, with
    /// the modifiers held now less Command, stamped `timestamp` (module
    /// doc); the key's own repeats and release are then dropped.
    fn owe_release(&mut self, timestamp: EventTimestamp) {
        if let Some(CancelKey::Down(physical_key)) = self.cancel {
            let mut modifiers = self.modifiers;
            modifiers.super_key = false;
            self.cancel = Some(CancelKey::Released(physical_key));
            self.owed = Some(InputEvent::Keyboard {
                event: KeyboardEvent::Released {
                    key: Key::Named(NamedKey::Escape),
                    physical_key,
                    modifiers,
                },
                timestamp,
            });
        }
    }

    /// The modifiers changed. Command going up before the ⌘. alias's key
    /// owes its release, with the modifiers held before (module doc).
    fn modifiers_changed(&mut self, modifiers: Modifiers, timestamp: EventTimestamp) -> InputEvent {
        if self.modifiers.super_key && !modifiers.super_key {
            self.owe_release(timestamp);
        }
        self.modifiers = modifiers;
        InputEvent::Keyboard {
            event: KeyboardEvent::ModifiersChanged { modifiers },
            timestamp,
        }
    }

    /// A wheel event, with winit's `phase` and AppKit's `appkit` phases when
    /// read, at the last cursor position, into `out` (module doc).
    fn wheel(
        &mut self,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        appkit: Option<AppKitPhases>,
        timestamp: EventTimestamp,
        out: &mut Translated,
    ) {
        let delta = match delta {
            MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Lines { x, y },
            MouseScrollDelta::PixelDelta(at) => ScrollDelta::Pixels {
                x: at.x / self.scale_factor,
                y: at.y / self.scale_factor,
            },
        };
        let (x, y) = self.cursor;
        let signal = PointerSignalEvent::Scroll {
            delta,
            x,
            y,
            timestamp,
        };
        match (classify(phase, appkit, self.open), delta) {
            (Scroll::Direct(step), ScrollDelta::Pixels { x: dx, y: dy }) => {
                self.direct(step, (dx as f32, dy as f32), timestamp, out);
            }
            (Scroll::Momentum(step), ScrollDelta::Pixels { .. }) => {
                self.momentum(step, signal, out);
            }
            // A line delta is a wheel's click whatever its phase.
            _ => out.push(HostEvent::PointerSignal(signal)),
        }
    }

    /// A step of the fingers' scroll, moving by `pan`.
    fn direct(
        &mut self,
        step: Step,
        pan: (f32, f32),
        timestamp: EventTimestamp,
        out: &mut Translated,
    ) {
        let (x, y) = self.cursor;
        let update = PointerGestureEvent::PanZoomUpdate {
            pan_delta: pan,
            scale_delta: 0.0,
            x,
            y,
            timestamp,
        };
        let moved = pan != (0.0, 0.0);
        let id = match (step, self.open) {
            (Step::Touch, _) => {
                self.close(timestamp, out);
                self.start(timestamp, out)
            }
            (Step::Begin | Step::Change, Open::Direct(id)) => id,
            (Step::Begin | Step::Change, _) => {
                self.close(timestamp, out);
                self.start(timestamp, out)
            }
            (Step::End, Open::Direct(id)) => {
                if moved {
                    out.push(sequence(id, WheelSequenceKind::Direct(update)));
                }
                self.open = Open::Lifted(id);
                let end = PointerGestureEvent::PanZoomEnd { x, y, timestamp };
                out.push(sequence(id, WheelSequenceKind::Direct(end)));
                return;
            }
            (Step::Cancel, Open::Direct(id)) => {
                self.open = Open::None;
                let cancel = PointerGestureEvent::PanZoomCancel { x, y, timestamp };
                out.push(sequence(id, WheelSequenceKind::Direct(cancel)));
                return;
            }
            // Nothing open to end.
            (Step::End | Step::Cancel, _) => return,
        };
        // A change is a sample even when it moved nothing; a begin's own
        // delta is an update after it.
        if step == Step::Change || (step == Step::Begin && moved) {
            out.push(sequence(id, WheelSequenceKind::Direct(update)));
        }
    }

    /// A step of the momentum after the lift, carrying `signal`.
    fn momentum(&mut self, step: Step, signal: PointerSignalEvent, out: &mut Translated) {
        let (id, phase) = match (step, self.open) {
            (Step::Touch | Step::Begin | Step::Change, Open::Momentum(id)) => {
                (id, PointerMomentumPhase::Update)
            }
            // A begin, or a change after a missed begin, starts the lifted
            // sequence's momentum, or one of its own. A missed lift first
            // ends the fingers' part.
            (Step::Touch | Step::Begin | Step::Change, open) => {
                let id = match open {
                    Open::Direct(id) => {
                        let (x, y) = self.cursor;
                        let timestamp = signal.timestamp();
                        let end = PointerGestureEvent::PanZoomEnd { x, y, timestamp };
                        out.push(sequence(id, WheelSequenceKind::Direct(end)));
                        id
                    }
                    Open::Lifted(id) => id,
                    Open::None | Open::Momentum(_) => self.next_id(),
                };
                self.open = Open::Momentum(id);
                (id, PointerMomentumPhase::Start)
            }
            (Step::End | Step::Cancel, Open::Momentum(id)) => {
                self.open = Open::None;
                let phase = if step == Step::End {
                    PointerMomentumPhase::End
                } else {
                    PointerMomentumPhase::Cancel
                };
                (id, phase)
            }
            // The lift's momentum ended before it began.
            (Step::End | Step::Cancel, Open::Lifted(_)) => {
                self.open = Open::None;
                return;
            }
            (Step::End | Step::Cancel, Open::None | Open::Direct(_)) => return,
        };
        out.push(sequence(
            id,
            WheelSequenceKind::Momentum(PointerMomentumEvent { signal, phase }),
        ));
    }

    /// Open a direct sequence with its start, and give its id.
    fn start(&mut self, timestamp: EventTimestamp, out: &mut Translated) -> WheelSequenceId {
        let id = self.next_id();
        self.open = Open::Direct(id);
        let (x, y) = self.cursor;
        let start = PointerGestureEvent::PanZoomStart { x, y, timestamp };
        out.push(sequence(id, WheelSequenceKind::Direct(start)));
        id
    }

    /// End the open sequence with a cancel, if it has not ended.
    fn close(&mut self, timestamp: EventTimestamp, out: &mut Translated) {
        let (x, y) = self.cursor;
        match std::mem::take(&mut self.open) {
            Open::Direct(id) => {
                let cancel = PointerGestureEvent::PanZoomCancel { x, y, timestamp };
                out.push(sequence(id, WheelSequenceKind::Direct(cancel)));
            }
            Open::Momentum(id) => {
                let signal = PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels { x: 0.0, y: 0.0 },
                    x,
                    y,
                    timestamp,
                };
                let phase = PointerMomentumPhase::Cancel;
                out.push(sequence(
                    id,
                    WheelSequenceKind::Momentum(PointerMomentumEvent { signal, phase }),
                ));
            }
            Open::None | Open::Lifted(_) => {}
        }
    }

    /// A new sequence id.
    const fn next_id(&mut self) -> WheelSequenceId {
        self.sequence += 1;
        WheelSequenceId(self.sequence)
    }
}

/// A sequence's host event.
const fn sequence(id: WheelSequenceId, kind: WheelSequenceKind) -> HostEvent {
    HostEvent::WheelSequence(WheelSequenceEvent { id, kind })
}

/// Where a wheel event falls (module doc): by AppKit's phases when they
/// are the event winit translated, or else by winit's `phase` and the
/// sequence `open`.
fn classify(phase: TouchPhase, appkit: Option<AppKitPhases>, open: Open) -> Scroll {
    if let Some(appkit) = appkit.filter(|appkit| folded(*appkit) == phase) {
        return match (step(appkit.momentum), step(appkit.phase)) {
            (Some(momentum), _) => Scroll::Momentum(momentum),
            (None, Some(direct)) => Scroll::Direct(direct),
            (None, None) => Scroll::Signal,
        };
    }
    match (phase, open) {
        (TouchPhase::Started, _) => Scroll::Direct(Step::Begin),
        (TouchPhase::Moved, Open::Direct(_)) => Scroll::Direct(Step::Change),
        (TouchPhase::Moved, Open::Momentum(_)) => Scroll::Momentum(Step::Change),
        (TouchPhase::Moved, Open::None | Open::Lifted(_)) => Scroll::Signal,
        (TouchPhase::Ended, Open::Momentum(_)) => Scroll::Momentum(Step::End),
        (TouchPhase::Cancelled, Open::Momentum(_)) => Scroll::Momentum(Step::Cancel),
        (TouchPhase::Ended, _) => Scroll::Direct(Step::End),
        (TouchPhase::Cancelled, _) => Scroll::Direct(Step::Cancel),
    }
}

/// The step one AppKit phase is; `None` for no phase.
const fn step(bits: usize) -> Option<Step> {
    match bits {
        0 => None,
        BEGAN => Some(Step::Begin),
        ENDED => Some(Step::End),
        CANCELLED => Some(Step::Cancel),
        MAY_BEGIN => Some(Step::Touch),
        // `Changed`, `Stationary`, and any mix AppKit does not document.
        _ => Some(Step::Change),
    }
}

/// The phase winit gives a scroll with these AppKit phases (winit 0.30.13,
/// `platform_impl/macos/view.rs`, `scroll_wheel`): the momentum's begin
/// or end first, then the fingers'.
const fn folded(appkit: AppKitPhases) -> TouchPhase {
    match appkit.momentum {
        MAY_BEGIN | BEGAN => TouchPhase::Started,
        ENDED | CANCELLED => TouchPhase::Ended,
        _ => match appkit.phase {
            MAY_BEGIN | BEGAN => TouchPhase::Started,
            ENDED | CANCELLED => TouchPhase::Ended,
            _ => TouchPhase::Moved,
        },
    }
}

/// The phases of the scroll AppKit is dispatching: `None` off the main
/// thread, between events, or when the current event is not a scroll.
#[cfg(target_os = "macos")]
fn appkit_phases() -> Option<AppKitPhases> {
    use objc2_app_kit_03::{NSApplication, NSEventType};

    let mtm = objc2_06::MainThreadMarker::new()?;
    let event = NSApplication::sharedApplication(mtm).currentEvent()?;
    (event.r#type() == NSEventType::ScrollWheel).then(|| AppKitPhases {
        phase: event.phase().0,
        momentum: event.momentumPhase().0,
    })
}

/// No AppKit off macOS: winit's phase alone decides.
#[cfg(not(target_os = "macos"))]
const fn appkit_phases() -> Option<AppKitPhases> {
    None
}

/// Whether a key event reaches the window: every real one, and a
/// synthetic release, but not a synthetic press (module doc).
const fn delivers_key(pressed: bool, is_synthetic: bool) -> bool {
    !(pressed && is_synthetic)
}

/// A press's text on macOS (module doc): winit's `text`, unless AppKit gave
/// the press no characters (`all_modifiers`, winit's
/// `text_with_all_modifiers`, is None), which is a dead key. It takes
/// `all_modifiers` as the text only for Space, when they differ from its
/// " ": for the arrows and the other named keys they hold function-key code
/// points.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn composed<'a>(
    text: Option<&'a KeyText>,
    all_modifiers: Option<&str>,
) -> Option<Cow<'a, KeyText>> {
    let characters = all_modifiers?;
    let text = text?;
    Some(if text.as_str() == " " && characters != " " {
        Cow::Owned(KeyText::new(characters))
    } else {
        Cow::Borrowed(text)
    })
}

/// Whether ⌘. is reported as Escape: on macOS, where it is the cancel
/// (module doc).
const CANCEL_ALIAS: bool = cfg!(target_os = "macos");

/// The key the ⌘. alias holds (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelKey {
    /// Pressed as the cancel, its release to come.
    Down(PhysicalKey),
    /// Its release made by the translator: the key's own repeats and
    /// release are dropped.
    Released(PhysicalKey),
}

impl CancelKey {
    /// The key.
    const fn key(self) -> PhysicalKey {
        match self {
            Self::Down(key) | Self::Released(key) => key,
        }
    }
}

/// What the ⌘. alias makes of a key event (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alias {
    /// The key as winit reported it.
    Key,
    /// Escape.
    Escape,
    /// Nothing: the translator made the key's release.
    Dropped,
}

/// Whether a press's winit text is text it typed (module doc): not with
/// Control or Command held, and not a control character.
fn typed(text: &str, modifiers: Modifiers) -> bool {
    !(modifiers.control || modifiers.super_key || text.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, MouseButton as WinitButton};
    use winit::keyboard::{KeyCode, ModifiersState, NamedKey as WinitNamed};

    use kui_types::{EditDirection, TextCommand};

    use super::*;
    use crate::input::{MouseButton, NamedKey};

    /// winit's placeholder device, which the translator never reads.
    const fn device() -> DeviceId {
        DeviceId::dummy()
    }

    fn moved_to(x: f64, y: f64) -> WindowEvent {
        WindowEvent::CursorMoved {
            device_id: device(),
            position: PhysicalPosition::new(x, y),
        }
    }

    fn mouse(state: ElementState, button: WinitButton) -> WindowEvent {
        WindowEvent::MouseInput {
            device_id: device(),
            state,
            button,
        }
    }

    /// A move is in logical pixels, and a press after it lands where the
    /// cursor is, with the modifiers held.
    #[test]
    fn a_press_lands_at_the_last_move_with_the_held_modifiers() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(2.0);
        let moved = translator
            .input(&moved_to(30.0, 50.0), &mut clock)
            .map(|(input, _)| input);
        assert!(
            matches!(moved, Some(InputEvent::MouseMoved { x, y, .. }) if (x, y) == (15.0, 25.0)),
            "{moved:?}"
        );
        let held = translator
            .input(
                &WindowEvent::ModifiersChanged(ModifiersState::SHIFT.into()),
                &mut clock,
            )
            .map(|(input, _)| input);
        assert!(matches!(
            held,
            Some(InputEvent::Keyboard {
                event: KeyboardEvent::ModifiersChanged { modifiers },
                ..
            }) if modifiers.shift && !modifiers.control
        ));
        assert!(translator.modifiers().shift);
        let pressed = translator
            .input(&mouse(ElementState::Pressed, WinitButton::Left), &mut clock)
            .map(|(input, _)| input);
        match pressed {
            Some(InputEvent::MouseButton {
                button,
                pressed,
                modifiers,
                x,
                y,
                ..
            }) => {
                assert_eq!(button, MouseButton::Left);
                assert!(pressed);
                assert!(modifiers.shift && !modifiers.control);
                assert_eq!((x, y), (15.0, 25.0));
            }
            other => panic!("a button press, not {other:?}"),
        }
        let released = translator
            .input(
                &mouse(ElementState::Released, WinitButton::Right),
                &mut clock,
            )
            .map(|(input, _)| input);
        assert!(
            matches!(
                released,
                Some(InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed: false,
                    modifiers,
                    x,
                    y,
                    ..
                }) if modifiers.shift && (x, y) == (15.0, 25.0)
            ),
            "{released:?}"
        );
    }

    /// A new scale applies to the next move.
    #[test]
    fn a_new_scale_applies_to_the_next_move() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        translator.set_scale_factor(4.0);
        let moved = translator
            .input(&moved_to(40.0, 8.0), &mut clock)
            .map(|(input, _)| input);
        assert!(
            matches!(moved, Some(InputEvent::MouseMoved { x, y, .. }) if (x, y) == (10.0, 2.0)),
            "{moved:?}"
        );
    }

    /// The cursor's entry and exit, and the window's focus, each make
    /// their event.
    #[test]
    fn entry_exit_and_focus_make_their_events() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        let entered = WindowEvent::CursorEntered {
            device_id: device(),
        };
        let left = WindowEvent::CursorLeft {
            device_id: device(),
        };
        assert!(matches!(
            translator
                .input(&entered, &mut clock)
                .map(|(input, _)| input),
            Some(InputEvent::WindowPointerEntered { .. })
        ));
        assert!(matches!(
            translator.input(&left, &mut clock).map(|(input, _)| input),
            Some(InputEvent::MouseLeft { .. })
        ));
        // A focus change is stamped with its receipt.
        assert!(matches!(
            translator.input(&WindowEvent::Focused(true), &mut clock).map(|(input, _)| input),
            Some(InputEvent::WindowFocusGained { timestamp })
                if timestamp.instant == timestamp.received
        ));
        assert!(matches!(
            translator.input(&WindowEvent::Focused(false), &mut clock).map(|(input, _)| input),
            Some(InputEvent::WindowFocusLost {
                cause: FocusLossCause::Elsewhere,
                timestamp,
            }) if timestamp.instant == timestamp.received
        ));
    }

    /// A press carries its text, repeat flag and the held modifiers; a
    /// release carries no text.
    #[test]
    fn a_key_press_carries_its_text_and_a_release_does_not() {
        let mut translator = InputTranslator::new(1.0);
        translator.modifiers_changed(ModifiersState::ALT.into(), EventTimestamp::now());
        let pressed = translator
            .key(
                Key::from(winit::keyboard::Key::Character("a".into())),
                PhysicalKey::Code(KeyCode::KeyA),
                true,
                true,
                Some(&KeyText::new_inline("a")),
                None,
                EventTimestamp::now(),
            )
            .expect("a key event");
        match pressed {
            InputEvent::Keyboard {
                event:
                    KeyboardEvent::Pressed {
                        key,
                        physical_key,
                        modifiers,
                        repeat,
                        text,
                        command,
                    },
                ..
            } => {
                assert_eq!(command, None, "no note, no command");
                assert_eq!(key, Key::Character('a'));
                assert_eq!(physical_key, PhysicalKey::Code(KeyCode::KeyA));
                assert!(modifiers.alt && !modifiers.control);
                assert!(repeat);
                assert_eq!(text.as_deref(), Some("a"));
            }
            other => panic!("a key press, not {other:?}"),
        }
        let released = translator
            .key(
                Key::from(winit::keyboard::Key::Named(WinitNamed::Enter)),
                PhysicalKey::Code(KeyCode::Enter),
                false,
                false,
                None,
                None,
                EventTimestamp::now(),
            )
            .expect("a key event");
        assert!(matches!(
            released,
            InputEvent::Keyboard {
                event: KeyboardEvent::Released {
                    key: Key::Named(NamedKey::Enter),
                    ..
                },
                ..
            }
        ));
    }

    /// The cancel note AppKit's `cancelOperation:` leaves for the "." key.
    const CANCEL: Option<KeyNote> = Some(KeyNote::cancel(47));

    /// The input events `translator` reports for `key` on the "." key, with
    /// `note`, as [`InputTranslator::translate`] sends them.
    fn period(
        translator: &mut InputTranslator,
        key: char,
        pressed: bool,
        repeat: bool,
        note: Option<KeyNote>,
    ) -> Vec<InputEvent> {
        let text = KeyText::new_inline(".");
        let input = translator.key(
            Key::Character(key),
            PhysicalKey::Code(KeyCode::Period),
            pressed,
            repeat,
            pressed.then_some(&text),
            note,
            EventTimestamp::now(),
        );
        emitted(translator, input.map(|input| (input, note)))
    }

    /// The input events `translator` reports when the held modifiers become
    /// `modifiers`.
    fn held(translator: &mut InputTranslator, modifiers: ModifiersState) -> Vec<InputEvent> {
        let input = translator.modifiers_changed(modifiers.into(), EventTimestamp::now());
        emitted(translator, Some((input, None)))
    }

    /// `input` as [`InputTranslator::translate`] sends it, as input events.
    fn emitted(
        translator: &mut InputTranslator,
        input: Option<(InputEvent, Option<KeyNote>)>,
    ) -> Vec<InputEvent> {
        let mut out = Translated::default();
        translator.emit(input, &mut out);
        out.map(|event| match event {
            HostEvent::Input(input) => input,
            other => panic!("an input event, not {other:?}"),
        })
        .collect()
    }

    /// The one event in `events`.
    fn one(events: &[InputEvent]) -> &InputEvent {
        assert_eq!(events.len(), 1, "{events:?}");
        &events[0]
    }

    /// The press `event` is: its key, whether Command is in its modifiers,
    /// and its text.
    fn pressed(event: &InputEvent) -> (Key, bool, Option<&str>) {
        match event {
            InputEvent::Keyboard {
                event:
                    KeyboardEvent::Pressed {
                        key,
                        physical_key,
                        modifiers,
                        text,
                        command,
                        ..
                    },
                ..
            } => {
                assert_eq!(*physical_key, PhysicalKey::Code(KeyCode::Period));
                assert_eq!(*command, None);
                (key.clone(), modifiers.super_key, text.as_deref())
            }
            other => panic!("a press, not {other:?}"),
        }
    }

    /// The release `event` is: its key, and whether Command is in its
    /// modifiers.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn released(event: &InputEvent) -> (Key, bool) {
        match event {
            InputEvent::Keyboard {
                event:
                    KeyboardEvent::Released {
                        key,
                        physical_key,
                        modifiers,
                    },
                ..
            } => {
                assert_eq!(*physical_key, PhysicalKey::Code(KeyCode::Period));
                (key.clone(), modifiers.super_key)
            }
            other => panic!("a release, not {other:?}"),
        }
    }

    /// `event`'s stamp's tick, unique to the event that made the stamp.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn tick(event: &InputEvent) -> u64 {
        event.timestamp().tick
    }

    /// The modifiers in the release `event`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn released_with(event: &InputEvent) -> Modifiers {
        match event {
            InputEvent::Keyboard {
                event: KeyboardEvent::Released { modifiers, .. },
                ..
            } => *modifiers,
            other => panic!("a release, not {other:?}"),
        }
    }

    /// Escape, as the cancel reports.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    const ESCAPE: Key = Key::Named(NamedKey::Escape);

    /// ⌘. (a first press with a cancel note) is Escape with Command cleared
    /// and its physical key kept, as are its repeats, with or without a
    /// note, and its own release while Command is held. When Command goes
    /// up first, the release is made before the modifier change, and the
    /// key's own repeats and release are dropped; the next press is ".".
    #[cfg(target_os = "macos")]
    #[test]
    fn command_period_is_escape_and_its_release_pairs() {
        let mut translator = InputTranslator::new(1.0);
        held(&mut translator, ModifiersState::SUPER);
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)), (ESCAPE, false, None), "the cancel");
        let repeat = period(&mut translator, '.', true, true, CANCEL);
        assert_eq!(pressed(one(&repeat)), (ESCAPE, false, None), "a repeat");
        let unnoted = period(&mut translator, '.', true, true, None);
        assert_eq!(
            pressed(one(&unnoted)),
            (ESCAPE, false, None),
            "types nothing"
        );
        let up = period(&mut translator, '.', false, false, None);
        assert_eq!(released(one(&up)), (ESCAPE, false), "its own release");
        assert_eq!(held(&mut translator, ModifiersState::empty()).len(), 1);
        // Command goes up first.
        held(&mut translator, ModifiersState::SUPER);
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, ESCAPE);
        let lifted = held(&mut translator, ModifiersState::empty());
        assert_eq!(lifted.len(), 2, "{lifted:?}");
        assert_eq!(released(&lifted[0]), (ESCAPE, false), "made, and first");
        assert!(matches!(
            lifted[1],
            InputEvent::Keyboard {
                event: KeyboardEvent::ModifiersChanged { .. },
                ..
            }
        ));
        assert_eq!(tick(&lifted[0]), tick(&lifted[1]), "stamped as the change");
        assert!(
            period(&mut translator, '.', true, true, None).is_empty(),
            "dropped"
        );
        // Command back down: the key's noted repeat and release are dropped.
        assert_eq!(held(&mut translator, ModifiersState::SUPER).len(), 1);
        assert!(
            period(&mut translator, '.', true, true, CANCEL).is_empty(),
            "dropped"
        );
        assert!(
            period(&mut translator, '.', false, false, None).is_empty(),
            "dropped"
        );
        assert_eq!(held(&mut translator, ModifiersState::empty()).len(), 1);
        let again = period(&mut translator, '.', true, false, None);
        assert_eq!(
            pressed(one(&again)),
            (Key::Character('.'), false, Some("."))
        );
        let up = period(&mut translator, '.', false, false, None);
        assert_eq!(released(one(&up)).0, Key::Character('.'));
    }

    /// A first press of the alias's key whose release never came is sent
    /// after a made release: the cancel's again, or a key that is not the
    /// cancel, with all its note's commands (four events, the most one
    /// winit event makes).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_lost_release_is_made_at_the_next_press() {
        let mut translator = InputTranslator::new(1.0);
        held(&mut translator, ModifiersState::SUPER);
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, ESCAPE);
        let again = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(again.len(), 2, "{again:?}");
        assert_eq!(released(&again[0]), (ESCAPE, false));
        assert_eq!(pressed(&again[1]).0, ESCAPE);
        held(
            &mut translator,
            ModifiersState::SUPER | ModifiersState::CONTROL,
        );
        let mut note = KeyNote::new(47);
        for dir in [
            EditDirection::Left,
            EditDirection::Right,
            EditDirection::Forward,
        ] {
            assert!(note.push(TextCommand::Move {
                dir,
                unit: kui_types::EditUnit::Word,
                extend: false,
            }));
        }
        let other = period(&mut translator, '.', true, false, Some(note));
        assert_eq!(other.len(), 4, "{other:?}");
        assert_eq!(released(&other[0]), (ESCAPE, false));
        assert!(matches!(
            &other[1],
            InputEvent::Keyboard {
                event: KeyboardEvent::Pressed { key, .. },
                ..
            } if *key == Key::Character('.')
        ));
        assert!(
            other[2..]
                .iter()
                .all(|event| matches!(event, InputEvent::Text { .. }))
        );
        let up = period(&mut translator, '.', false, false, None);
        assert_eq!(released(one(&up)).0, Key::Character('.'));
    }

    /// A made release carries the modifiers held before it, less Command,
    /// and the stamp of the event that made it, which it precedes. At a key
    /// loss winit reports the modifiers released first: that change makes
    /// the release, the focus loss is one event, and the key's own release
    /// is dropped. A cancel press on another key makes the first key's
    /// release.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_made_release_is_stamped_and_held_as_before() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        held(
            &mut translator,
            ModifiersState::SUPER | ModifiersState::SHIFT,
        );
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, ESCAPE);
        let lifted = held(&mut translator, ModifiersState::empty());
        assert_eq!(lifted.len(), 2, "{lifted:?}");
        let modifiers = released_with(&lifted[0]);
        assert!(modifiers.shift && !modifiers.super_key, "{modifiers:?}");
        // Again at the next cancel press, stamped as the press.
        held(&mut translator, ModifiersState::SUPER);
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, ESCAPE);
        let again = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(again.len(), 2, "{again:?}");
        assert_eq!(released(&again[0]), (ESCAPE, false));
        assert_eq!(tick(&again[0]), tick(&again[1]), "stamped as the press");
        // A key loss, in winit's order.
        let lifted = held(&mut translator, ModifiersState::empty());
        assert_eq!(released(&lifted[0]), (ESCAPE, false));
        assert_eq!(lifted.len(), 2, "{lifted:?}");
        let lost: Vec<_> = translator
            .translate(&WindowEvent::Focused(false), &mut clock)
            .collect();
        assert!(
            matches!(
                lost[..],
                [HostEvent::Input(InputEvent::WindowFocusLost { .. })]
            ),
            "{lost:?}"
        );
        assert!(
            period(&mut translator, '.', false, false, None).is_empty(),
            "dropped"
        );
        // A cancel press on another key while the first is down.
        held(&mut translator, ModifiersState::SUPER);
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, ESCAPE);
        let decimal = PhysicalKey::Code(KeyCode::NumpadDecimal);
        let input = translator.key(
            Key::Character('.'),
            decimal,
            true,
            false,
            None,
            Some(KeyNote::cancel(65)),
            EventTimestamp::now(),
        );
        let other = emitted(&mut translator, input.map(|input| (input, None)));
        assert_eq!(other.len(), 2, "{other:?}");
        assert_eq!(released(&other[0]), (ESCAPE, false), "the first key's");
        assert!(matches!(
            &other[1],
            InputEvent::Keyboard {
                event: KeyboardEvent::Pressed { key, physical_key, .. },
                ..
            } if *key == ESCAPE && *physical_key == decimal
        ));
    }

    /// Only a first press AppKit sent as the cancel starts the alias: "."
    /// with Command but no cancel note stays "."; a held "." whose repeat
    /// comes with the note once Command goes down stays ".". The focus
    /// loss's own arm, the backstop (winit reports the modifiers released
    /// first), makes the release when Command is still held, before the
    /// focus loss and stamped as it, and drops the key's own repeats.
    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_first_cancel_press_starts_the_alias() {
        let dot = Key::Character('.');
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        held(&mut translator, ModifiersState::SUPER);
        let unnoted = period(&mut translator, '.', true, false, None);
        assert_eq!(pressed(one(&unnoted)), (dot.clone(), true, None), "no note");
        let up = period(&mut translator, '.', false, false, None);
        assert_eq!(released(one(&up)), (dot.clone(), true));
        // A held ".", then Command: its noted repeat is still ".".
        held(&mut translator, ModifiersState::empty());
        let typed = period(&mut translator, '.', true, false, None);
        assert_eq!(pressed(one(&typed)), (dot.clone(), false, Some(".")));
        held(&mut translator, ModifiersState::SUPER);
        let repeat = period(&mut translator, '.', true, true, CANCEL);
        assert_eq!(pressed(one(&repeat)).0, dot, "a repeat starts no alias");
        let up = period(&mut translator, '.', false, false, None);
        assert_eq!(released(one(&up)).0, dot);
        // The window losing key, Command still held.
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, ESCAPE);
        let lost: Vec<_> = translator
            .translate(&WindowEvent::Focused(false), &mut clock)
            .collect();
        assert_eq!(lost.len(), 2, "{lost:?}");
        match (&lost[0], &lost[1]) {
            (
                HostEvent::Input(release),
                HostEvent::Input(lost @ InputEvent::WindowFocusLost { .. }),
            ) => {
                assert_eq!(released(release), (ESCAPE, false));
                assert_eq!(tick(release), tick(lost), "stamped as the focus loss");
            }
            other => panic!("the made release, then the focus loss, not {other:?}"),
        }
        assert!(
            period(&mut translator, '.', true, true, None).is_empty(),
            "dropped"
        );
        let next = period(&mut translator, '.', true, false, None);
        assert_eq!(pressed(one(&next)).0, dot);
    }

    /// Elsewhere a cancel note is no alias: Command-period is macOS's.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_cancel_note_is_no_alias_elsewhere() {
        let mut translator = InputTranslator::new(1.0);
        let press = period(&mut translator, '.', true, false, CANCEL);
        assert_eq!(pressed(one(&press)).0, Key::Character('.'));
    }

    /// A noted press types nothing, whatever winit's text, and carries its
    /// note's first command; its release carries neither.
    #[test]
    fn a_noted_press_types_nothing_and_carries_its_first_command() {
        let mut translator = InputTranslator::new(1.0);
        let mut note = KeyNote::new(0);
        assert!(note.push(TextCommand::SelectAll));
        let pressed = translator
            .key(
                Key::Character('a'),
                PhysicalKey::Code(KeyCode::KeyA),
                true,
                false,
                Some(&KeyText::new_inline("a")),
                Some(note),
                EventTimestamp::now(),
            )
            .expect("a key event");
        assert!(
            matches!(
                pressed,
                InputEvent::Keyboard {
                    event: KeyboardEvent::Pressed {
                        text: None,
                        command: Some(TextCommand::SelectAll),
                        ..
                    },
                    ..
                }
            ),
            "{pressed:?}"
        );
        let unmapped = translator
            .key(
                Key::Named(NamedKey::Enter),
                PhysicalKey::Code(KeyCode::Enter),
                true,
                false,
                Some(&KeyText::new_inline("\r")),
                Some(KeyNote::new(36)),
                EventTimestamp::now(),
            )
            .expect("a key event");
        assert!(
            matches!(
                unmapped,
                InputEvent::Keyboard {
                    event: KeyboardEvent::Pressed {
                        text: None,
                        command: None,
                        ..
                    },
                    ..
                }
            ),
            "a note with no mapped command still drops the text: {unmapped:?}"
        );
    }

    /// The translator takes the view's note for a pressed key by the
    /// physical key winit makes from its code, even a code winit's table
    /// does not map back, and leaves it for a release or another key.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_pressed_key_takes_its_note() {
        use winit::keyboard::PhysicalKey as WinitPhysical;
        use winit::platform::scancode::PhysicalKeyExtScancode;
        let translator = InputTranslator::new(1.0);
        let a = WinitPhysical::Code(KeyCode::KeyA);
        let b = WinitPhysical::Code(KeyCode::KeyB);
        let note = KeyNote::new(a.to_scancode().expect("a macOS key code"));
        translator.key_notes().push(note);
        assert_eq!(translator.noted(a, false), None, "a release takes none");
        assert_eq!(translator.noted(b, true), None, "another key takes none");
        assert_eq!(translator.noted(a, true), Some(note));
        assert_eq!(translator.noted(a, true), None, "taken once");
        // The ISO key left of 1 (0x0A), which winit reports as the
        // backquote (0x32), and the PC menu key (0x6E), which it leaves
        // unidentified: neither code maps back.
        for code in [0x0A, 0x6E] {
            let key = WinitPhysical::from_scancode(code);
            assert_ne!(key.to_scancode(), Some(code), "{code:#x} maps back");
            translator.key_notes().push(KeyNote::new(code));
            assert_eq!(
                translator.noted(key, true),
                Some(KeyNote::new(code)),
                "{code:#x}"
            );
        }
    }

    /// A noted key's commands after the first follow the key as command
    /// events, stamped as the key: at most three host events.
    #[test]
    fn a_noted_key_s_other_commands_follow_it() {
        let timestamp = EventTimestamp::now();
        let key = InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key: Key::Character('a'),
                physical_key: PhysicalKey::Code(KeyCode::KeyA),
                modifiers: Modifiers::default(),
            },
            timestamp,
        };
        let mut note = KeyNote::new(0);
        let words = |dir| TextCommand::Move {
            dir,
            unit: kui_types::EditUnit::Word,
            extend: false,
        };
        for dir in [
            EditDirection::Left,
            EditDirection::Right,
            EditDirection::Forward,
        ] {
            assert!(note.push(words(dir)));
        }
        let mut out = Translated::default();
        noted_input(key.clone(), Some(note), &mut out);
        let events: Vec<_> = out.collect();
        assert_eq!(events.len(), 3);
        assert!(matches!(
            &events[0],
            HostEvent::Input(InputEvent::Keyboard { .. })
        ));
        for (event, dir) in events[1..]
            .iter()
            .zip([EditDirection::Right, EditDirection::Forward])
        {
            match event {
                HostEvent::Input(InputEvent::Text {
                    input: TextInputEvent::Command(command),
                    entry: TextEntry::UNNUMBERED,
                    typed: None,
                    timestamp: at,
                }) => {
                    assert_eq!(*command, words(dir));
                    assert_eq!(at.instant, timestamp.instant, "stamped as the key");
                }
                other => panic!("a command, not {other:?}"),
            }
        }
        let mut out = Translated::default();
        noted_input(key, None, &mut out);
        assert_eq!(out.count(), 1, "a key with no note is one event");
    }

    /// A shortcut and a control character type nothing; Shift and Option
    /// type.
    #[test]
    fn only_typed_text_rides_a_press() {
        let text_of = |text: &str, modifiers: ModifiersState| {
            let mut translator = InputTranslator::new(1.0);
            translator.modifiers_changed(modifiers.into(), EventTimestamp::now());
            match translator
                .key(
                    Key::from(winit::keyboard::Key::Character(text.into())),
                    PhysicalKey::Code(KeyCode::KeyA),
                    true,
                    false,
                    Some(&KeyText::new(text)),
                    None,
                    EventTimestamp::now(),
                )
                .expect("a key event")
            {
                InputEvent::Keyboard {
                    event: KeyboardEvent::Pressed { text, .. },
                    ..
                } => text,
                other => panic!("a key press, not {other:?}"),
            }
        };
        assert_eq!(text_of("c", ModifiersState::SUPER), None);
        assert_eq!(text_of("a", ModifiersState::CONTROL), None);
        assert_eq!(
            text_of("a", ModifiersState::CONTROL | ModifiersState::ALT),
            None
        );
        for control in ["\r", "\t", "\u{8}", "\u{1b}", "\u{7f}"] {
            assert_eq!(
                text_of(control, ModifiersState::empty()),
                None,
                "{control:?}"
            );
        }
        assert_eq!(text_of("A", ModifiersState::SHIFT).as_deref(), Some("A"));
        assert_eq!(text_of("ø", ModifiersState::ALT).as_deref(), Some("ø"));
        assert_eq!(text_of(" ", ModifiersState::empty()).as_deref(), Some(" "));
    }

    /// A dead key types nothing: AppKit gives Option-e no characters (winit's
    /// `text_with_all_modifiers` is None), so winit's "e" is dropped, and the
    /// next press keeps its composed "é". A plain key keeps its text, and so
    /// does Control-a, whose characters (U+0001) differ from its text: the
    /// gate is their presence, not their equality (`typed` drops it later).
    /// An arrow and Fn-Delete, whose characters are function-key code
    /// points, get none: winit gave them no text, and AppKit's is not taken.
    #[test]
    fn a_dead_key_types_nothing() {
        fn kept<'a>(text: &'a KeyText, characters: &str) -> Option<Cow<'a, KeyText>> {
            composed(Some(text), Some(characters))
        }
        let e = KeyText::new("e");
        let a = KeyText::new("a");
        let accented = KeyText::new("é");
        assert_eq!(composed(Some(&e), None), None, "Option-e, a dead key");
        assert_eq!(kept(&accented, "é").as_deref(), Some(&accented), "then e");
        assert_eq!(kept(&e, "e").as_deref(), Some(&e), "a plain e");
        assert_eq!(kept(&a, "\u{1}").as_deref(), Some(&a), "Control-a");
        assert_eq!(composed(None, None), None, "a dead key with no modifier");
        for (key, characters) in [("an arrow", "\u{F702}"), ("Fn-Delete", "\u{F728}")] {
            assert_eq!(composed(None, Some(characters)), None, "{key}");
        }
    }

    /// Space types AppKit's characters when they differ from winit's " ",
    /// whatever they are: a dead key then Space types the dead key's
    /// character alone (an apostrophe on US International, the accent on
    /// US), and Option-Space a no-break space. A plain Space types " ", and
    /// Control-Space types nothing, as `typed` drops it.
    #[test]
    fn space_types_appkits_characters() {
        let typed_space = |characters: &str, modifiers: ModifiersState| {
            let mut translator = InputTranslator::new(1.0);
            translator.modifiers_changed(modifiers.into(), EventTimestamp::now());
            let space = KeyText::new(" ");
            let text = composed(Some(&space), Some(characters));
            match translator
                .key(
                    Key::from(winit::keyboard::Key::Named(WinitNamed::Space)),
                    PhysicalKey::Code(KeyCode::Space),
                    true,
                    false,
                    text.as_deref(),
                    None,
                    EventTimestamp::now(),
                )
                .expect("a key event")
            {
                InputEvent::Keyboard {
                    event: KeyboardEvent::Pressed { text, .. },
                    ..
                } => text,
                other => panic!("a key press, not {other:?}"),
            }
        };
        let none = ModifiersState::empty();
        for characters in ["'", "\u{b4}", "~", "\u{2c6}"] {
            assert_eq!(
                typed_space(characters, none).as_deref(),
                Some(characters),
                "a dead key then Space"
            );
        }
        assert_eq!(
            typed_space("\u{a0}", ModifiersState::ALT).as_deref(),
            Some("\u{a0}"),
            "Option-Space"
        );
        assert_eq!(
            typed_space(" ", none).as_deref(),
            Some(" "),
            "a plain Space"
        );
        for characters in [" ", "\0"] {
            assert_eq!(
                typed_space(characters, ModifiersState::CONTROL),
                None,
                "Control-Space"
            );
        }
    }

    /// winit's synthetic presses on focus are dropped; its synthetic
    /// releases, and every real key event, are delivered.
    #[test]
    fn only_synthetic_presses_are_dropped() {
        assert!(!delivers_key(true, true));
        assert!(delivers_key(false, true));
        assert!(delivers_key(true, false) && delivers_key(false, false));
    }

    /// What is not input this translator handles yields nothing.
    #[test]
    fn other_events_yield_nothing() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        for event in [
            WindowEvent::RedrawRequested,
            WindowEvent::Occluded(true),
            WindowEvent::CloseRequested,
            WindowEvent::ThemeChanged(winit::window::Theme::Dark),
            WindowEvent::DroppedFile("/tmp/dropped.txt".into()),
        ] {
            assert!(
                translator
                    .input(&event, &mut clock)
                    .map(|(input, _)| input)
                    .is_none(),
                "{event:?}"
            );
        }
    }

    /// A press allocates nothing: winit's text is taken inline, or shared
    /// when it is too long to inline (F-205a).
    #[test]
    fn a_key_press_allocates_nothing() {
        let mut translator = InputTranslator::new(1.0);
        let texts = [
            KeyText::new_inline("a"),
            KeyText::new("a press's text longer than 23 bytes"),
        ];
        assert!(!texts[0].is_heap_allocated() && texts[1].is_heap_allocated());
        let timestamp = EventTimestamp::now();
        let before = crate::alloc_counter::thread_snapshot();
        for text in &texts {
            let pressed = translator
                .key(
                    Key::Character('a'),
                    PhysicalKey::Code(KeyCode::KeyA),
                    true,
                    false,
                    Some(text),
                    None,
                    timestamp,
                )
                .expect("a key event");
            let InputEvent::Keyboard {
                event:
                    KeyboardEvent::Pressed {
                        text: Some(typed), ..
                    },
                ..
            } = pressed
            else {
                panic!("a key press with text, not {pressed:?}");
            };
            assert_eq!(&typed, text);
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(delta.is_zero(), "a key press allocated: {delta:?}");
    }

    // AppKit's `NSEventPhase` bits the wheel tests use beyond the module's.
    const STATIONARY: usize = 1 << 1;
    const CHANGED: usize = 1 << 2;

    /// `event`, in a line: a signal's delta, or a sequence's id, part and
    /// step.
    fn short(event: &HostEvent) -> String {
        let delta = |signal: &PointerSignalEvent| match signal {
            PointerSignalEvent::Scroll {
                delta: ScrollDelta::Lines { x, y },
                ..
            } => format!("lines {x} {y}"),
            PointerSignalEvent::Scroll {
                delta: ScrollDelta::Pixels { x, y },
                ..
            } => format!("px {x} {y}"),
        };
        let HostEvent::WheelSequence(WheelSequenceEvent {
            id: WheelSequenceId(id),
            kind,
        }) = event
        else {
            return match event {
                HostEvent::PointerSignal(signal) => format!("signal {}", delta(signal)),
                other => format!("{other:?}"),
            };
        };
        match kind {
            WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart { .. }) => {
                format!("direct {id} start")
            }
            WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
                pan_delta: (x, y),
                ..
            }) => format!("direct {id} update {x} {y}"),
            WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd { .. }) => {
                format!("direct {id} end")
            }
            WheelSequenceKind::Direct(PointerGestureEvent::PanZoomCancel { .. }) => {
                format!("direct {id} cancel")
            }
            WheelSequenceKind::Momentum(PointerMomentumEvent { signal, phase }) => {
                format!("momentum {id} {phase:?} {}", delta(signal))
            }
        }
    }

    /// What a precise scroll by physical `dy`, with winit's `phase` and
    /// AppKit's `(phase, momentumPhase)` when read, gives.
    fn scroll(
        translator: &mut InputTranslator,
        dy: f64,
        phase: TouchPhase,
        appkit: Option<(usize, usize)>,
    ) -> Vec<String> {
        let mut out = Translated::default();
        translator.wheel(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, dy)),
            phase,
            appkit.map(|(phase, momentum)| AppKitPhases { phase, momentum }),
            EventTimestamp::now(),
            &mut out,
        );
        out.map(|event| short(&event)).collect()
    }

    /// A wheel's click and a precise scroll with no phase are signals, at
    /// the last cursor position, in logical pixels or lines; a line delta
    /// is a click whatever its phase.
    #[test]
    fn a_click_and_a_phaseless_scroll_are_signals() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(2.0);
        translator
            .input(&moved_to(30.0, 50.0), &mut clock)
            .map(|(input, _)| input);
        let wheel = |delta| WindowEvent::MouseWheel {
            device_id: device(),
            delta,
            phase: TouchPhase::Moved,
        };
        let mut events =
            translator.translate(&wheel(MouseScrollDelta::LineDelta(0.0, 1.0)), &mut clock);
        assert!(
            matches!(
                events.next(),
                Some(HostEvent::PointerSignal(PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Lines { x: dx, y: dy },
                    x,
                    y,
                    ..
                })) if (dx, dy, x, y) == (0.0, 1.0, 15.0, 25.0)
            ),
            "a click at the cursor"
        );
        assert!(events.next().is_none());
        assert_eq!(
            scroll(&mut translator, 10.0, TouchPhase::Moved, Some((0, 0))),
            ["signal px 0 5"]
        );
        assert_eq!(
            scroll(&mut translator, 10.0, TouchPhase::Moved, None),
            ["signal px 0 5"]
        );
        let mut out = Translated::default();
        translator.wheel(
            MouseScrollDelta::LineDelta(0.0, 2.0),
            TouchPhase::Started,
            Some(AppKitPhases {
                phase: BEGAN,
                momentum: 0,
            }),
            EventTimestamp::now(),
            &mut out,
        );
        assert_eq!(
            out.map(|event| short(&event)).collect::<Vec<_>>(),
            ["signal lines 0 2"]
        );
        assert_eq!(translator.open, Open::None, "a click opens no sequence");
    }

    /// The fingers' scroll and the momentum after their lift are one
    /// sequence; the next scroll is another. A begin's own delta is an
    /// update after its start.
    #[test]
    fn a_scroll_and_its_momentum_are_one_sequence() {
        let mut translator = InputTranslator::new(1.0);
        let mut at = |dy, phase, appkit| scroll(&mut translator, dy, phase, Some(appkit));
        assert_eq!(
            at(0.0, TouchPhase::Started, (MAY_BEGIN, 0)),
            ["direct 1 start"]
        );
        assert_eq!(
            at(3.0, TouchPhase::Started, (BEGAN, 0)),
            ["direct 1 update 0 3"]
        );
        assert_eq!(
            at(4.0, TouchPhase::Moved, (CHANGED, 0)),
            ["direct 1 update 0 4"]
        );
        assert_eq!(
            at(0.0, TouchPhase::Moved, (STATIONARY, 0)),
            ["direct 1 update 0 0"]
        );
        assert_eq!(at(0.0, TouchPhase::Ended, (ENDED, 0)), ["direct 1 end"]);
        assert_eq!(
            at(9.0, TouchPhase::Started, (0, BEGAN)),
            ["momentum 1 Start px 0 9"]
        );
        assert_eq!(
            at(5.0, TouchPhase::Moved, (0, CHANGED)),
            ["momentum 1 Update px 0 5"]
        );
        assert_eq!(
            at(0.0, TouchPhase::Ended, (0, ENDED)),
            ["momentum 1 End px 0 0"]
        );
        assert_eq!(
            at(2.0, TouchPhase::Started, (BEGAN, 0)),
            ["direct 2 start", "direct 2 update 0 2"]
        );
        assert_eq!(
            at(1.0, TouchPhase::Ended, (ENDED, 0)),
            ["direct 2 update 0 1", "direct 2 end"]
        );
        // No momentum: the next scroll is the next sequence.
        assert_eq!(at(0.0, TouchPhase::Started, (BEGAN, 0)), ["direct 3 start"]);
    }

    /// A touch lifted with no scroll is a cancel, which winit folds into
    /// `Ended`; and a cancelled momentum is a cancel.
    #[test]
    fn a_cancel_is_told_from_an_end() {
        let mut translator = InputTranslator::new(1.0);
        let mut at = |dy, phase, appkit| scroll(&mut translator, dy, phase, Some(appkit));
        assert_eq!(
            at(0.0, TouchPhase::Started, (MAY_BEGIN, 0)),
            ["direct 1 start"]
        );
        assert_eq!(
            at(0.0, TouchPhase::Ended, (CANCELLED, 0)),
            ["direct 1 cancel"]
        );
        assert_eq!(at(0.0, TouchPhase::Started, (BEGAN, 0)), ["direct 2 start"]);
        assert_eq!(at(0.0, TouchPhase::Ended, (ENDED, 0)), ["direct 2 end"]);
        assert_eq!(
            at(6.0, TouchPhase::Started, (0, BEGAN)),
            ["momentum 2 Start px 0 6"]
        );
        assert_eq!(
            at(0.0, TouchPhase::Ended, (0, CANCELLED)),
            ["momentum 2 Cancel px 0 0"]
        );
        assert_eq!(translator.open, Open::None);
    }

    /// A touch during momentum, or a scroll begun over it, first ends the
    /// momentum with a cancel, and a touch over an open direct part ends
    /// that part: a wheel event is then up to three host events.
    #[test]
    fn a_sequence_begun_over_an_open_one_cancels_it() {
        let mut translator = InputTranslator::new(1.0);
        let mut at = |dy, phase, appkit| scroll(&mut translator, dy, phase, Some(appkit));
        at(0.0, TouchPhase::Started, (BEGAN, 0));
        at(0.0, TouchPhase::Ended, (ENDED, 0));
        at(9.0, TouchPhase::Started, (0, BEGAN));
        assert_eq!(
            at(0.0, TouchPhase::Started, (MAY_BEGIN, 0)),
            ["momentum 1 Cancel px 0 0", "direct 2 start"]
        );
        assert_eq!(
            at(0.0, TouchPhase::Started, (MAY_BEGIN, 0)),
            ["direct 2 cancel", "direct 3 start"]
        );
        at(0.0, TouchPhase::Ended, (ENDED, 0));
        at(9.0, TouchPhase::Started, (0, BEGAN));
        assert_eq!(
            at(2.0, TouchPhase::Started, (BEGAN, 0)),
            [
                "momentum 3 Cancel px 0 0",
                "direct 4 start",
                "direct 4 update 0 2"
            ]
        );
    }

    /// A change, or momentum, with no begin before it opens its sequence;
    /// an end with none open gives nothing.
    #[test]
    fn a_missed_begin_opens_the_sequence_and_a_lone_end_gives_nothing() {
        let mut translator = InputTranslator::new(1.0);
        let mut at = |dy, phase, appkit| scroll(&mut translator, dy, phase, Some(appkit));
        assert!(at(0.0, TouchPhase::Ended, (ENDED, 0)).is_empty());
        assert!(at(0.0, TouchPhase::Ended, (0, ENDED)).is_empty());
        assert_eq!(
            at(4.0, TouchPhase::Moved, (CHANGED, 0)),
            ["direct 1 start", "direct 1 update 0 4"]
        );
        at(0.0, TouchPhase::Ended, (ENDED, 0));
        assert_eq!(
            at(5.0, TouchPhase::Moved, (0, CHANGED)),
            ["momentum 1 Start px 0 5"]
        );
        at(0.0, TouchPhase::Ended, (0, ENDED));
        assert_eq!(
            at(5.0, TouchPhase::Moved, (0, CHANGED)),
            ["momentum 2 Start px 0 5"]
        );
        // A lift whose momentum ends before it begins closes the sequence.
        at(0.0, TouchPhase::Ended, (0, ENDED));
        at(0.0, TouchPhase::Started, (BEGAN, 0));
        at(0.0, TouchPhase::Ended, (ENDED, 0));
        assert!(at(0.0, TouchPhase::Ended, (0, ENDED)).is_empty());
        // Momentum over an open direct part: the lift was missed.
        at(0.0, TouchPhase::Started, (BEGAN, 0));
        at(2.0, TouchPhase::Moved, (CHANGED, 0));
        assert_eq!(
            at(9.0, TouchPhase::Started, (0, BEGAN)),
            ["direct 4 end", "momentum 4 Start px 0 9"]
        );
        at(0.0, TouchPhase::Ended, (0, ENDED));
        assert_eq!(translator.open, Open::None);
    }

    /// Without AppKit's phases, or with phases winit would not have folded
    /// into the event's own (a re-entrant read), winit's phase decides, and
    /// momentum is not told apart.
    #[test]
    fn without_appkits_phases_winits_decides() {
        let mut translator = InputTranslator::new(1.0);
        let mut at = |dy, phase| scroll(&mut translator, dy, phase, None);
        assert_eq!(at(3.0, TouchPhase::Moved), ["signal px 0 3"]);
        assert!(at(0.0, TouchPhase::Ended).is_empty());
        assert_eq!(
            at(3.0, TouchPhase::Started),
            ["direct 1 start", "direct 1 update 0 3"]
        );
        assert_eq!(at(0.0, TouchPhase::Started), Vec::<String>::new());
        assert_eq!(at(4.0, TouchPhase::Moved), ["direct 1 update 0 4"]);
        assert_eq!(at(0.0, TouchPhase::Ended), ["direct 1 end"]);
        assert_eq!(at(2.0, TouchPhase::Moved), ["signal px 0 2"]);
        assert_eq!(at(0.0, TouchPhase::Started), ["direct 2 start"]);
        assert_eq!(at(0.0, TouchPhase::Cancelled), ["direct 2 cancel"]);
        // A stale read: AppKit's cancel would fold into `Ended`, not `Moved`.
        let mut translator = InputTranslator::new(1.0);
        scroll(&mut translator, 0.0, TouchPhase::Started, Some((BEGAN, 0)));
        assert_eq!(
            scroll(
                &mut translator,
                1.0,
                TouchPhase::Moved,
                Some((CANCELLED, 0))
            ),
            ["direct 1 update 0 1"]
        );
        // A momentum already open goes on and ends by winit's phase alone.
        scroll(&mut translator, 0.0, TouchPhase::Ended, Some((ENDED, 0)));
        scroll(&mut translator, 9.0, TouchPhase::Started, Some((0, BEGAN)));
        assert_eq!(
            scroll(&mut translator, 5.0, TouchPhase::Moved, None),
            ["momentum 1 Update px 0 5"]
        );
        assert_eq!(
            scroll(&mut translator, 0.0, TouchPhase::Ended, None),
            ["momentum 1 End px 0 0"]
        );
    }

    /// Input is one `Input` host event, and what is not input none.
    #[test]
    fn input_is_one_host_event() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        let mut moved = translator.translate(&moved_to(4.0, 6.0), &mut clock);
        assert!(matches!(
            moved.next(),
            Some(HostEvent::Input(InputEvent::MouseMoved { x, y, .. })) if (x, y) == (4.0, 6.0)
        ));
        assert!(moved.next().is_none());
        assert!(
            translator
                .translate(&WindowEvent::RedrawRequested, &mut clock)
                .next()
                .is_none()
        );
    }
}
