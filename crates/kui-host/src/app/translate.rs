//! The input translator: one window's winit events to the host's
//! [`InputEvent`]s, on the main thread.
//!
//! The host calls [`InputTranslator::translate`] from winit's
//! `window_event`, before it sends the result to the window's loop as
//! `WindowEvent::Input`. It must run there: the [`EventClock`] reads the OS
//! time of the `NSEvent` AppKit is dispatching, which is only that event
//! while winit's handler runs.
//!
//! What it translates:
//! - `CursorMoved` → `MouseMoved`, in logical pixels;
//! - `MouseInput` → `MouseButton`, at the last cursor position, with the
//!   latest modifiers;
//! - `CursorEntered` → `WindowPointerEntered`, and `CursorLeft` →
//!   `MouseLeft`;
//! - `KeyboardInput` → `Keyboard` `Pressed` (with its repeat flag and
//!   text) or `Released`;
//! - `ModifiersChanged` → `Keyboard` `ModifiersChanged`;
//! - `Focused` → `WindowFocusGained` or `WindowFocusLost`;
//! - `DroppedFile` → `FileDropped`, at the last cursor position.
//!
//! `ScaleFactorChanged` updates the scale and yields nothing. The wheel,
//! trackpad gestures and IME are S9c's; they yield nothing here yet, and
//! neither does any other event.
//!
//! Every pointer and key event is stamped with its OS event time through
//! the host's [`EventClock`]. Focus changes and file drops arrive as
//! AppKit notifications and drag callbacks, with no `NSEvent` behind them,
//! so they are stamped with their receipt ([`EventTimestamp::now`]).
//!
//! winit sends synthetic key presses for the keys held when a window gains
//! focus, and synthetic releases for those held when it loses it. The
//! presses are dropped: the user typed nothing in this window. The
//! releases are kept, so a core that tracks held keys sees them go up.

use std::path::Path;

use winit::event::{ElementState, KeyEvent, WindowEvent};

use super::event_clock::{EventClock, OsInputKind};
use crate::input::{EventTimestamp, InputEvent, Key, KeyboardEvent, Modifiers, PhysicalKey};

/// Translates one window's winit events. One per window, on the main
/// thread; the [`EventClock`] it stamps with is the host's, one for every
/// window.
#[derive(Debug)]
pub struct InputTranslator {
    /// Physical pixels per logical pixel.
    scale_factor: f64,
    /// The latest modifiers winit reported.
    modifiers: Modifiers,
    /// The last cursor position, in logical pixels: a button press or a
    /// file drop carries no position of its own.
    cursor: (f32, f32),
}

impl InputTranslator {
    /// A translator for a window at `scale_factor`, with no modifier held
    /// and the cursor at the window's origin.
    pub fn new(scale_factor: f64) -> Self {
        Self {
            scale_factor,
            modifiers: Modifiers::default(),
            cursor: (0.0, 0.0),
        }
    }

    /// The window's scale changed (winit's `ScaleFactorChanged`, which
    /// [`Self::translate`] reads itself).
    pub const fn set_scale_factor(&mut self, scale_factor: f64) {
        self.scale_factor = scale_factor;
    }

    /// The latest modifiers winit reported.
    pub const fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Translate `event`, stamping it with `clock`. `None` for an event
    /// that is not input, or not input this translator handles (see the
    /// module doc).
    pub fn translate(&mut self, event: &WindowEvent, clock: &mut EventClock) -> Option<InputEvent> {
        match event {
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
                    KeyEvent {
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
                let pressed = *state == ElementState::Pressed;
                // A dropped synthetic press is not stamped, so the clock's
                // counts see only input that reaches the window.
                if !delivers_key(pressed, *is_synthetic) {
                    return None;
                }
                Some(self.key(
                    Key::from(logical_key.clone()),
                    PhysicalKey::from(*physical_key),
                    pressed,
                    *repeat,
                    text.as_deref(),
                    clock.stamp(OsInputKind::Key),
                ))
            }
            WindowEvent::ModifiersChanged(modifiers) => Some(
                self.modifiers_changed(modifiers.state().into(), clock.stamp(OsInputKind::Key)),
            ),
            WindowEvent::Focused(true) => Some(InputEvent::WindowFocusGained {
                timestamp: EventTimestamp::now(),
            }),
            WindowEvent::Focused(false) => Some(InputEvent::WindowFocusLost {
                timestamp: EventTimestamp::now(),
            }),
            WindowEvent::DroppedFile(path) => Some(self.dropped(path, EventTimestamp::now())),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.set_scale_factor(*scale_factor);
                None
            }
            _ => None,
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

    /// A key went down (with its repeat flag and text) or up.
    fn key(
        &self,
        key: Key,
        physical_key: PhysicalKey,
        pressed: bool,
        repeat: bool,
        text: Option<&str>,
        timestamp: EventTimestamp,
    ) -> InputEvent {
        let modifiers = self.modifiers;
        let event = if pressed {
            KeyboardEvent::Pressed {
                key,
                physical_key,
                modifiers,
                repeat,
                text: text.map(str::to_owned),
            }
        } else {
            KeyboardEvent::Released {
                key,
                physical_key,
                modifiers,
            }
        };
        InputEvent::Keyboard { event, timestamp }
    }

    /// The modifiers changed.
    const fn modifiers_changed(
        &mut self,
        modifiers: Modifiers,
        timestamp: EventTimestamp,
    ) -> InputEvent {
        self.modifiers = modifiers;
        InputEvent::Keyboard {
            event: KeyboardEvent::ModifiersChanged { modifiers },
            timestamp,
        }
    }

    /// A file was dropped at the last cursor position.
    fn dropped(&self, path: &Path, timestamp: EventTimestamp) -> InputEvent {
        InputEvent::FileDropped {
            path: path.to_path_buf(),
            x: self.cursor.0,
            y: self.cursor.1,
            timestamp,
        }
    }
}

/// Whether a key event reaches the window: every real one, and a
/// synthetic release, but not a synthetic press (module doc).
const fn delivers_key(pressed: bool, is_synthetic: bool) -> bool {
    !(pressed && is_synthetic)
}

#[cfg(test)]
mod tests {
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, MouseButton as WinitButton};
    use winit::keyboard::{KeyCode, ModifiersState, NamedKey as WinitNamed};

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
        let moved = translator.translate(&moved_to(30.0, 50.0), &mut clock);
        assert!(
            matches!(moved, Some(InputEvent::MouseMoved { x, y, .. }) if (x, y) == (15.0, 25.0)),
            "{moved:?}"
        );
        let held =
            translator.modifiers_changed(ModifiersState::SHIFT.into(), EventTimestamp::now());
        assert!(matches!(
            held,
            InputEvent::Keyboard {
                event: KeyboardEvent::ModifiersChanged { modifiers },
                ..
            } if modifiers.shift
        ));
        let pressed =
            translator.translate(&mouse(ElementState::Pressed, WinitButton::Left), &mut clock);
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
        let released = translator.translate(
            &mouse(ElementState::Released, WinitButton::Right),
            &mut clock,
        );
        assert!(matches!(
            released,
            Some(InputEvent::MouseButton {
                button: MouseButton::Right,
                pressed: false,
                ..
            })
        ));
    }

    /// A new scale applies to the next move.
    #[test]
    fn a_new_scale_applies_to_the_next_move() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        translator.set_scale_factor(4.0);
        let moved = translator.translate(&moved_to(40.0, 8.0), &mut clock);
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
            translator.translate(&entered, &mut clock),
            Some(InputEvent::WindowPointerEntered { .. })
        ));
        assert!(matches!(
            translator.translate(&left, &mut clock),
            Some(InputEvent::MouseLeft { .. })
        ));
        assert!(matches!(
            translator.translate(&WindowEvent::Focused(true), &mut clock),
            Some(InputEvent::WindowFocusGained { .. })
        ));
        assert!(matches!(
            translator.translate(&WindowEvent::Focused(false), &mut clock),
            Some(InputEvent::WindowFocusLost { .. })
        ));
    }

    /// A press carries its text, repeat flag and the held modifiers; a
    /// release carries no text.
    #[test]
    fn a_key_press_carries_its_text_and_a_release_does_not() {
        let mut translator = InputTranslator::new(1.0);
        translator.modifiers_changed(ModifiersState::CONTROL.into(), EventTimestamp::now());
        let pressed = translator.key(
            Key::from(winit::keyboard::Key::Character("a".into())),
            PhysicalKey::Code(KeyCode::KeyA),
            true,
            true,
            Some("a"),
            EventTimestamp::now(),
        );
        match pressed {
            InputEvent::Keyboard {
                event:
                    KeyboardEvent::Pressed {
                        key,
                        physical_key,
                        modifiers,
                        repeat,
                        text,
                    },
                ..
            } => {
                assert_eq!(key, Key::Character('a'));
                assert_eq!(physical_key, PhysicalKey::Code(KeyCode::KeyA));
                assert!(modifiers.control);
                assert!(repeat);
                assert_eq!(text.as_deref(), Some("a"));
            }
            other => panic!("a key press, not {other:?}"),
        }
        let released = translator.key(
            Key::from(winit::keyboard::Key::Named(WinitNamed::Enter)),
            PhysicalKey::Code(KeyCode::Enter),
            false,
            false,
            None,
            EventTimestamp::now(),
        );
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

    /// winit's synthetic presses on focus are dropped; its synthetic
    /// releases, and every real key event, are delivered.
    #[test]
    fn only_synthetic_presses_are_dropped() {
        assert!(!delivers_key(true, true));
        assert!(delivers_key(false, true));
        assert!(delivers_key(true, false) && delivers_key(false, false));
    }

    /// A drop lands at the last cursor position.
    #[test]
    fn a_dropped_file_lands_at_the_cursor() {
        let mut clock = EventClock::new();
        let mut translator = InputTranslator::new(1.0);
        translator.translate(&moved_to(7.0, 9.0), &mut clock);
        let path = std::path::PathBuf::from("/tmp/dropped.txt");
        let dropped = translator.translate(&WindowEvent::DroppedFile(path.clone()), &mut clock);
        assert!(
            matches!(&dropped, Some(InputEvent::FileDropped { path: at, x, y, .. })
                if *at == path && (*x, *y) == (7.0, 9.0)),
            "{dropped:?}"
        );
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
        ] {
            assert!(
                translator.translate(&event, &mut clock).is_none(),
                "{event:?}"
            );
        }
    }
}
