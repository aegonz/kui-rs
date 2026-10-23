//! Synthetic input dispatch.
//!
//! All inputs are constructed with monotonically-incrementing
//! [`EventTimestamp`]s so tests are reproducible across runs and machines.
//! Every dispatching method except the `*_settle_once` and `*_unpumped`
//! helpers and [`crate::Harness::scroll_momentum`] automatically calls
//! [`crate::Harness::pump_until_idle`] after dispatch so assertions observe
//! the post-event state; the `*_settle_once` helpers run exactly one frame
//! ([`crate::Harness::pump`]) per event instead, and the `*_unpumped` ones
//! run none.
//!
//! Press/release pairing mirrors the existing `click_left` helper at
//! `crates/kui/src/view_host/container/tests.rs:177-194` so behavior under
//! the framework's pointer-session machinery matches what users actually
//! see in production.

use kui::component::{
    EventOutcome, EventTimestamp, InputEvent, PointerGestureEvent, PointerSignalEvent,
};
use kui::event::{
    PointerMomentumEvent, PointerMomentumPhase, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind,
};
use kui::input::{Key, KeyboardEvent, Modifiers, MouseButton, PhysicalKey, ScrollDelta};

use crate::Harness;

/// One phase of a host-classified trackpad fling: the direct finger
/// transaction, then the OS-owned momentum tail.
///
/// Deltas are logical pixels; a negative `dy` scrolls toward later content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollPhase {
    /// Fingers down (`PanZoomStart`): the container hit-tests and latches the target.
    DirectStart,
    /// One finger-driven pan sample (`PanZoomUpdate`).
    Direct {
        /// Horizontal pan delta.
        dx: f32,
        /// Vertical pan delta.
        dy: f32,
    },
    /// Fingers lifted (`PanZoomEnd`); the tail must start within 50 ms.
    DirectEnd,
    /// One OS momentum sample.
    Momentum {
        /// Start, Update, End or Cancel.
        phase: PointerMomentumPhase,
        /// Horizontal pixel delta.
        dx: f64,
        /// Vertical pixel delta.
        dy: f64,
    },
}

impl ScrollPhase {
    /// The wheel-sequence event for this phase at `(x, y)`.
    pub fn event(
        self,
        id: WheelSequenceId,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    ) -> WheelSequenceEvent {
        let kind = match self {
            Self::DirectStart => {
                WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart { x, y, timestamp })
            }
            Self::Direct { dx, dy } => {
                WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
                    pan_delta: (dx, dy),
                    scale_delta: 0.0,
                    x,
                    y,
                    timestamp,
                })
            }
            Self::DirectEnd => {
                WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd { x, y, timestamp })
            }
            Self::Momentum { phase, dx, dy } => WheelSequenceKind::Momentum(PointerMomentumEvent {
                signal: PointerSignalEvent::Scroll {
                    delta: ScrollDelta::Pixels { x: dx, y: dy },
                    x,
                    y,
                    timestamp,
                },
                phase,
            }),
        };
        WheelSequenceEvent { id, kind }
    }
}

/// A whole fling: `DirectStart`, one `Direct` per `direct` delta, `DirectEnd`,
/// then the tail as `Start`, `Update`s and `End`.
///
/// A one-sample tail gets a zero-delta `End`; an empty tail gets no momentum
/// phases.
pub fn fling_phases(direct: &[(f32, f32)], tail: &[(f64, f64)]) -> Vec<ScrollPhase> {
    let mut phases = Vec::with_capacity(direct.len() + tail.len() + 3);
    phases.push(ScrollPhase::DirectStart);
    phases.extend(
        direct
            .iter()
            .map(|&(dx, dy)| ScrollPhase::Direct { dx, dy }),
    );
    phases.push(ScrollPhase::DirectEnd);
    let last = tail.len().saturating_sub(1);
    for (index, &(dx, dy)) in tail.iter().enumerate() {
        let phase = match index {
            0 => PointerMomentumPhase::Start,
            index if index == last => PointerMomentumPhase::End,
            _ => PointerMomentumPhase::Update,
        };
        phases.push(ScrollPhase::Momentum { phase, dx, dy });
    }
    if tail.len() == 1 {
        phases.push(ScrollPhase::Momentum {
            phase: PointerMomentumPhase::End,
            dx: 0.0,
            dy: 0.0,
        });
    }
    phases
}

impl Harness {
    /// Dispatch a `MouseMoved` event at the given window coordinates.
    pub fn move_mouse(&mut self, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch(InputEvent::MouseMoved { x, y, timestamp });
    }

    /// `move_mouse` that runs exactly one frame instead of pumping until
    /// idle. For views backed by a perpetually-busy source (e.g. a live
    /// tick stream) where `pump_until_idle` never converges.
    pub fn move_mouse_settle_once(&mut self, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_settle_once(InputEvent::MouseMoved { x, y, timestamp });
    }

    /// `move_mouse` that runs no frame: the caller drives every frame the
    /// move causes ([`crate::Harness::dispatch_unpumped`]).
    pub fn move_mouse_unpumped(&mut self, x: f32, y: f32) -> EventOutcome {
        let timestamp = self.next_timestamp();
        self.dispatch_unpumped(InputEvent::MouseMoved { x, y, timestamp })
    }

    /// `scroll` that runs no frame: the caller drives every frame the wheel
    /// sample causes ([`crate::Harness::dispatch_pointer_signal_unpumped`]).
    pub fn scroll_unpumped(&mut self, dx: f64, dy: f64, at_x: f32, at_y: f32) -> EventOutcome {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_signal_unpumped(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x: at_x,
            y: at_y,
            timestamp,
        })
    }

    /// `scroll` that runs exactly one frame instead of pumping until
    /// idle. For views backed by a perpetually-busy source.
    pub fn scroll_settle_once(&mut self, dx: f64, dy: f64, at_x: f32, at_y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_signal_settle_once(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x: at_x,
            y: at_y,
            timestamp,
        });
    }

    /// Dispatch a `MouseButton { pressed: true }` event at the given
    /// coordinates.
    pub fn mouse_down(&mut self, button: MouseButton, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch(InputEvent::MouseButton {
            button,
            pressed: true,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp,
        });
    }

    /// Dispatch a `MouseButton { pressed: false }` event at the given
    /// coordinates.
    pub fn mouse_up(&mut self, button: MouseButton, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch(InputEvent::MouseButton {
            button,
            pressed: false,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp,
        });
    }

    /// Press-and-release the left mouse button at `(x, y)`. Equivalent to
    /// [`Self::mouse_down`] + [`Self::mouse_up`] at the same point.
    ///
    /// The two events are dispatched without an intermediate settle so
    /// mid-drag bounded state (e.g. a text field's
    /// `pointer_selection_active`) cannot trap `pump_until_idle` waiting
    /// for a release that won't happen until the same call's mouse_up.
    pub fn click_at(&mut self, x: f32, y: f32) {
        let down_ts = self.next_timestamp();
        let up_ts = self.next_timestamp();
        let down = InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp: down_ts,
        };
        let up = InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: false,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp: up_ts,
        };
        // Enter the tokio runtime around dispatch so any `tokio::spawn`
        // fired by a synchronous click handler (e.g. opening a popover
        // whose `on_open` enqueues an async fetch) finds an ambient
        // context. Mirrors `Self::dispatch`, which already does this for
        // single-event dispatch — `click_at` bypasses `dispatch` so the
        // press/release pair can land back-to-back without an
        // intermediate `pump_until_idle`, but it still needs the guard.
        let handle = self.runtime_handle();
        {
            let _runtime_guard = handle.enter();
            let _ = self.container_mut().handle_input_outcome(down);
            let _ = self.container_mut().handle_input_outcome(up);
        }
        self.pump_until_idle();
    }

    /// Press-and-release the left mouse button at the centre of the
    /// element's known bounds.
    ///
    /// # Panics
    ///
    /// Panics if the element id has no recorded bounds (most commonly
    /// because the element is not present in the current frame or because
    /// no layout pass has run since the element appeared).
    pub fn click(&mut self, id: kui::interaction::ElementId) {
        let bounds = self.bounds_of(id).unwrap_or_else(|| {
            panic!("kui-test: click({id:?}) called for an element without recorded bounds")
        });
        let centre = bounds.center();
        self.click_at(centre.x, centre.y);
    }

    /// Press-and-release the left mouse button at the centre of a previously
    /// resolved [`crate::ElementHandle`].
    ///
    /// Prefers the bounds the accessibility tree reported. If the node was a
    /// synthetic group that did not carry bounds, falls back to looking up
    /// the handle's [`kui::interaction::ElementId`] in the layout cache.
    pub fn click_handle(&mut self, handle: &crate::ElementHandle) {
        let bounds = handle
            .bounds
            .or_else(|| handle.id.and_then(|id| self.bounds_of(id)))
            .unwrap_or_else(|| {
                panic!(
                    "kui-test: click_handle({:?}) called for a handle with no bounds; \
                     the element either has not been laid out yet or is not in the \
                     visible tree",
                    handle.id
                )
            });
        let centre = bounds.center();
        self.click_at(centre.x, centre.y);
    }

    /// Synthesize a left-button drag from `(from_x, from_y)` to
    /// `(to_x, to_y)`: press at the source, move once to the target,
    /// release at the target. Each event auto-pumps to idle, so by the
    /// time this returns the widget under test has observed
    /// `MouseButton(press)`, `MouseMoved`, and `MouseButton(release)`
    /// through whatever `PointerSession`-shaped recognizer it installs.
    ///
    /// Only one intermediate `MouseMoved` is emitted; tests that need
    /// to drive a multi-step path can chain `mouse_down` +
    /// `move_mouse` (any number of times) + `mouse_up` directly.
    pub fn drag(&mut self, from_x: f32, from_y: f32, to_x: f32, to_y: f32) {
        self.mouse_down(MouseButton::Left, from_x, from_y);
        self.move_mouse(to_x, to_y);
        self.mouse_up(MouseButton::Left, to_x, to_y);
    }

    /// Dispatch a stateless `Scroll` sample at the given coordinates with a
    /// pixel delta.
    pub fn scroll(&mut self, dx: f64, dy: f64, at_x: f32, at_y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_signal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x: at_x,
            y: at_y,
            timestamp,
        });
    }

    /// Begin a stateful trackpad pan-zoom gesture at the given window
    /// coordinates. Equivalent to a winit `MouseWheel { delta:
    /// PixelDelta(_), phase: Started }` event after the event-loop
    /// heuristic reclassifies it as a [`PointerGestureEvent`]. The
    /// dispatcher hit-tests once here and caches the resulting target
    /// path; subsequent [`Self::pan_zoom_update`] calls reuse that
    /// path regardless of cursor position. Close with
    /// [`Self::pan_zoom_end`] or [`Self::pan_zoom_cancel`].
    pub fn pan_zoom_start(&mut self, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_gesture(PointerGestureEvent::PanZoomStart { x, y, timestamp });
    }

    /// Dispatch a `PointerGestureEvent::PanZoomUpdate` at `(x, y)`.
    /// `pan` is the pixel-space pan delta for this update (typically
    /// the per-frame trackpad delta) and `scale` is the multiplicative
    /// zoom delta (0.0 means no zoom change for this update).
    ///
    /// The cursor position `(x, y)` is plumbed through for handlers
    /// that need it as a focal point, but the dispatcher does NOT
    /// re-hit-test against it — the cached path from
    /// [`Self::pan_zoom_start`] is reused verbatim.
    pub fn pan_zoom_update(&mut self, pan_x: f32, pan_y: f32, scale: f32, at_x: f32, at_y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_gesture(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (pan_x, pan_y),
            scale_delta: scale,
            x: at_x,
            y: at_y,
            timestamp,
        });
    }

    /// Close a stateful trackpad pan-zoom gesture started with
    /// [`Self::pan_zoom_start`]. The dispatcher routes one final
    /// `PanZoomEnd` along the cached path and then clears the latch.
    pub fn pan_zoom_end(&mut self, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_gesture(PointerGestureEvent::PanZoomEnd { x, y, timestamp });
    }

    /// Abort a stateful trackpad pan-zoom gesture started with
    /// [`Self::pan_zoom_start`]. The dispatcher routes one final
    /// `PanZoomCancel` along the cached path, clears the latch, and consumers
    /// must discard velocity rather than start momentum.
    pub fn pan_zoom_cancel(&mut self, x: f32, y: f32) {
        let timestamp = self.next_timestamp();
        self.dispatch_pointer_gesture(PointerGestureEvent::PanZoomCancel { x, y, timestamp });
    }

    /// Dispatch `phases` at `(at_x, at_y)` as one wheel sequence, running one
    /// frame ([`Self::pump`]) per phase, like the `*_settle_once` helpers; it
    /// does not pump to idle.
    ///
    /// The sequence id is fresh per call, so a tail only reaches the target
    /// its own direct phase latched. Timestamps step 16 ms per phase, inside
    /// the 50 ms direct-to-tail handoff window.
    pub fn scroll_momentum(&mut self, phases: &[ScrollPhase], at_x: f32, at_y: f32) {
        let mut sequence = None;
        for phase in phases {
            let timestamp = self.next_timestamp();
            let id = *sequence.get_or_insert(WheelSequenceId(timestamp.tick));
            let _ =
                self.dispatch_wheel_sequence_settle_once(phase.event(id, at_x, at_y, timestamp));
        }
    }

    /// Type a string of text by dispatching one keyboard event per
    /// character, with `text = Some(<the char>)` so text controls receive
    /// it as IME-style commit. Each character produces a `Pressed` event
    /// followed by a `Released` event so handlers that key off
    /// `KeyboardEvent::Released` (rare) still observe completion.
    pub fn type_text(&mut self, s: &str) {
        for ch in s.chars() {
            let key = Key::Character(ch);
            let mut buf = [0u8; 4];
            let text = ch.encode_utf8(&mut buf).to_string();
            self.press_key_inner(key.clone(), Modifiers::default(), Some(text));
            self.release_key_inner(key, Modifiers::default());
        }
    }

    /// Dispatch a Pressed + Released pair for a single key with no
    /// modifiers and no text.
    pub fn press_key(&mut self, key: Key) {
        self.press_key_inner(key.clone(), Modifiers::default(), None);
        self.release_key_inner(key, Modifiers::default());
    }

    /// Dispatch a Pressed + Released pair for a single key with the given
    /// modifier state and no text.
    pub fn press_key_with(&mut self, key: Key, modifiers: Modifiers) {
        self.press_key_inner(key.clone(), modifiers, None);
        self.release_key_inner(key, modifiers);
    }

    /// Press the Tab key (no modifiers).
    pub fn tab(&mut self) {
        self.press_key(Key::Named(kui::input::NamedKey::Tab));
    }

    /// Press Shift+Tab.
    pub fn shift_tab(&mut self) {
        let mods = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        self.press_key_with(Key::Named(kui::input::NamedKey::Tab), mods);
    }

    /// Press the Escape key (no modifiers).
    pub fn escape(&mut self) {
        self.press_key(Key::Named(kui::input::NamedKey::Escape));
    }

    fn press_key_inner(&mut self, key: Key, modifiers: Modifiers, text: Option<String>) {
        let timestamp = self.next_timestamp();
        self.dispatch_keyboard(
            KeyboardEvent::Pressed {
                key,
                physical_key: PhysicalKey::Unidentified,
                modifiers,
                repeat: false,
                text,
            },
            timestamp,
        );
    }

    fn release_key_inner(&mut self, key: Key, modifiers: Modifiers) {
        let timestamp = self.next_timestamp();
        self.dispatch_keyboard(
            KeyboardEvent::Released {
                key,
                physical_key: PhysicalKey::Unidentified,
                modifiers,
            },
            timestamp,
        );
    }

    fn dispatch_keyboard(&mut self, event: KeyboardEvent, timestamp: EventTimestamp) {
        // Use container_mut directly to skip the auto-pump after each
        // keyboard event — chained press/release pairs should ideally pump
        // only at the end, but the simplest correct behavior is to pump on
        // every dispatch and let the harness reach idle each time.
        let _ = self
            .container_mut()
            .handle_input_outcome(InputEvent::Keyboard { event, timestamp });
        self.pump_until_idle();
    }
}
