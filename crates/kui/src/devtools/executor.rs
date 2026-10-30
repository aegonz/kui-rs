//! Input executor for the devtools channel.
//!
//! Each input verb constructs the *exact same* `InputEvent` /
//! `PointerSignalEvent` shapes that `kui-test`'s synthetic-input helpers do
//! (see `crates/kui-test/src/input.rs`), then dispatches them through a live
//! [`ViewContainer`]. This keeps the behavior a remote CLI drives over the
//! socket identical to what the headless test harness exercises.
//!
//! Target resolution (`resolve_point`) lives in [`super::query`]; the input
//! verbs here are agnostic to *how* a [`Target`] became a coordinate.

use crate::component::{EventTimestamp, InputEvent, PointerSignalEvent};
use crate::input::{
    Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey, ScrollDelta,
};
use crate::view_host::ViewContainer;

use super::command::{CommandSummary, DevtoolsCommand, DevtoolsResponse, InteractionState, Target};
use super::query::{resolve_node, resolve_point, tree_summaries};

/// Execute a command against a live container. Pure logic — the caller marks
/// the window dirty / presents a frame afterwards.
pub fn execute(container: &mut ViewContainer, cmd: &DevtoolsCommand) -> DevtoolsResponse {
    match cmd {
        DevtoolsCommand::PointerDown { target } => match resolve_point(container, target) {
            Some((x, y)) => DevtoolsResponse::Acted {
                handled: pointer_button(container, x, y, true),
                state: state_of(container),
            },
            None => not_found(target),
        },
        DevtoolsCommand::PointerMove { target } => match resolve_point(container, target) {
            Some((x, y)) => DevtoolsResponse::Acted {
                handled: move_mouse(container, x, y),
                state: state_of(container),
            },
            None => not_found(target),
        },
        DevtoolsCommand::PointerUp { target } => match resolve_point(container, target) {
            Some((x, y)) => DevtoolsResponse::Acted {
                handled: pointer_button(container, x, y, false),
                state: state_of(container),
            },
            None => not_found(target),
        },
        DevtoolsCommand::WindowFocus { focused } => DevtoolsResponse::Acted {
            handled: window_focus(container, *focused),
            state: state_of(container),
        },
        DevtoolsCommand::Hover { target } => match resolve_point(container, target) {
            Some((x, y)) => DevtoolsResponse::Acted {
                handled: move_mouse(container, x, y),
                state: state_of(container),
            },
            None => not_found(target),
        },
        DevtoolsCommand::Click { target } => match resolve_point(container, target) {
            Some((x, y)) => DevtoolsResponse::Acted {
                handled: click_at(container, x, y),
                state: state_of(container),
            },
            None => not_found(target),
        },
        DevtoolsCommand::Drag { from, to } => {
            match (resolve_point(container, from), resolve_point(container, to)) {
                (Some((fx, fy)), Some((tx, ty))) => DevtoolsResponse::Acted {
                    handled: drag(container, fx, fy, tx, ty),
                    state: state_of(container),
                },
                (None, _) => not_found(from),
                (_, None) => not_found(to),
            }
        }
        DevtoolsCommand::Type { text } => DevtoolsResponse::Acted {
            handled: type_text(container, text),
            state: state_of(container),
        },
        DevtoolsCommand::Key { name } => match key_from_name(name) {
            Some(key) => DevtoolsResponse::Acted {
                handled: press_key(container, key),
                state: state_of(container),
            },
            None => DevtoolsResponse::Error {
                message: format!("unknown key: {name}"),
            },
        },
        DevtoolsCommand::Scroll { dx, dy, at } => match resolve_point(container, at) {
            Some((x, y)) => DevtoolsResponse::Acted {
                handled: scroll(container, *dx, *dy, x, y),
                state: state_of(container),
            },
            None => not_found(at),
        },
        DevtoolsCommand::Cursor => DevtoolsResponse::Cursor {
            state: state_of(container),
        },
        DevtoolsCommand::Find { target } => match resolve_node(container, target) {
            Some(node) => DevtoolsResponse::Resolved { node },
            None => not_found(target),
        },
        DevtoolsCommand::Tree => DevtoolsResponse::Tree {
            nodes: tree_summaries(container),
        },
        DevtoolsCommand::Commands => DevtoolsResponse::Commands {
            commands: command_summaries(container),
        },
        DevtoolsCommand::WaitIdle => {
            let iterations = pump_until_idle(container);
            DevtoolsResponse::Idle { iterations }
        }
        // Screenshot lands in a later task.
        _ => DevtoolsResponse::Error {
            message: "unimplemented".into(),
        },
    }
}

/// Bounded rebuild/layout loop mirroring kui-test's `pump_until_idle`
/// (without GPU/animation-clock advancement — the live WindowTask owns the
/// frame clock; this only settles structure/layout so queries are accurate).
fn pump_until_idle(c: &mut ViewContainer) -> u32 {
    const MAX: u32 = 256;
    let mut i = 0;
    loop {
        // Intentionally ignores finite frame registrations: this loop never
        // advances the animation clock or renders, so a pending registration
        // can never retire here — including it would spin to MAX every time.
        // The live WindowTask owns the frame clock and settles animations.
        let needs = c.needs_rebuild() || c.needs_layout() || c.dirty_registry().has_dirty();
        if !needs || i >= MAX {
            return i;
        }
        if c.needs_rebuild() {
            c.rebuild();
        }
        if c.needs_layout() {
            // Renders nothing: a hover change this layout settles asks for
            // the frame that paints it.
            c.layout_outside_frame();
        }
        i += 1;
    }
}

fn not_found(target: &Target) -> DevtoolsResponse {
    DevtoolsResponse::Error {
        message: format!("target not found: {target:?}"),
    }
}

fn ts() -> EventTimestamp {
    EventTimestamp::now()
}

fn move_mouse(c: &mut ViewContainer, x: f32, y: f32) -> bool {
    c.handle_input_outcome(InputEvent::MouseMoved {
        x,
        y,
        timestamp: ts(),
    })
    .is_handled()
}

fn pointer_button(c: &mut ViewContainer, x: f32, y: f32, pressed: bool) -> bool {
    c.handle_input_outcome(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        modifiers: Modifiers::default(),
        x,
        y,
        timestamp: ts(),
    })
    .is_handled()
}

fn click_at(c: &mut ViewContainer, x: f32, y: f32) -> bool {
    let _ = pointer_button(c, x, y, true);
    pointer_button(c, x, y, false)
}

fn drag(c: &mut ViewContainer, fx: f32, fy: f32, tx: f32, ty: f32) -> bool {
    let _ = pointer_button(c, fx, fy, true);
    let _ = move_mouse(c, tx, ty);
    pointer_button(c, tx, ty, false)
}

fn window_focus(c: &mut ViewContainer, focused: bool) -> bool {
    let event = if focused {
        InputEvent::WindowFocusGained { timestamp: ts() }
    } else {
        InputEvent::WindowFocusLost { timestamp: ts() }
    };
    c.handle_input_outcome(event).is_handled()
}

fn type_text(c: &mut ViewContainer, s: &str) -> bool {
    let mut any = false;
    for ch in s.chars() {
        let key = Key::Character(ch);
        let mut buf = [0u8; 4];
        let text = ch.encode_utf8(&mut buf).to_string();
        let pressed = InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: key.clone(),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: Some(text),
            },
            timestamp: ts(),
        };
        let released = InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key,
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
            },
            timestamp: ts(),
        };
        any |= c.handle_input_outcome(pressed).is_handled();
        let _ = c.handle_input_outcome(released);
    }
    any
}

fn press_key(c: &mut ViewContainer, key: Key) -> bool {
    let pressed = InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: key.clone(),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: None,
        },
        timestamp: ts(),
    };
    let released = InputEvent::Keyboard {
        event: KeyboardEvent::Released {
            key,
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
        },
        timestamp: ts(),
    };
    let handled = c.handle_input_outcome(pressed).is_handled();
    let _ = c.handle_input_outcome(released);
    handled
}

fn scroll(c: &mut ViewContainer, dx: f64, dy: f64, x: f32, y: f32) -> bool {
    c.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: ScrollDelta::Pixels { x: dx, y: dy },
        x,
        y,
        timestamp: ts(),
    })
    .is_handled()
}

fn key_from_name(name: &str) -> Option<Key> {
    let named = match name {
        "Enter" => NamedKey::Enter,
        "Tab" => NamedKey::Tab,
        "Escape" => NamedKey::Escape,
        "Backspace" => NamedKey::Backspace,
        "Delete" => NamedKey::Delete,
        "ArrowUp" => NamedKey::ArrowUp,
        "ArrowDown" => NamedKey::ArrowDown,
        "ArrowLeft" => NamedKey::ArrowLeft,
        "ArrowRight" => NamedKey::ArrowRight,
        "Home" => NamedKey::Home,
        "End" => NamedKey::End,
        // Winit delivers the spacebar as `NamedKey::Space` and app shortcuts
        // bind it that way, so `Character(' ')` here matched no binding and
        // made a working shortcut look broken. Text insertion is unaffected —
        // the `Type` verb produces `Key::Character` on its own path.
        " " | "Space" => NamedKey::Space,
        s if s.chars().count() == 1 => return Some(Key::Character(s.chars().next().unwrap())),
        _ => return None,
    };
    Some(Key::Named(named))
}

/// Flatten `ViewContainer::command_diagnostics` into the wire shape.
///
/// Every candidate is reported, including the eliminated ones — the point of
/// the verb is to explain absence, so filtering here would defeat it.
fn command_summaries(c: &ViewContainer) -> Vec<CommandSummary> {
    c.command_diagnostics()
        .into_iter()
        .map(|entry| CommandSummary {
            id: entry.descriptor.command.id().to_string(),
            title: entry.descriptor.title.clone(),
            shortcuts: entry
                .descriptor
                .shortcuts
                .iter()
                .map(|shortcut| format!("{shortcut:?}"))
                .collect(),
            scope: format!("{:?}", entry.descriptor.scope),
            path: entry.path,
            scope_admitted: entry.scope_admitted,
            modal_blocked: entry.modal_blocked,
            enabled: entry.enabled,
        })
        .collect()
}

fn state_of(c: &ViewContainer) -> InteractionState {
    let interaction = c.interaction_state();
    let pointer_session = interaction.current_session();
    InteractionState {
        hovered: interaction.hovered().map(|id| id.raw()),
        focused: c.focused_element().map(|f| f.element_id.raw()),
        captured: interaction.captured().map(|id| id.raw()),
        pointer_session_holder: pointer_session.map(|session| session.holder.raw()),
        pointer_session_routing: pointer_session.map(|session| format!("{:?}", session.routing)),
        cursor: format!("{:?}", interaction.current_cursor()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spacebar must map to the key winit actually delivers.
    ///
    /// App shortcuts bind `Key::Named(NamedKey::Space)`; mapping the name to
    /// `Character(' ')` meant an injected Space matched no binding at all, so a
    /// working shortcut read as broken when driven through the channel.
    #[test]
    fn space_maps_to_the_named_space_key() {
        assert_eq!(key_from_name("Space"), Some(Key::Named(NamedKey::Space)));
        assert_eq!(key_from_name(" "), Some(Key::Named(NamedKey::Space)));
    }

    #[test]
    fn single_characters_still_map_to_character_keys() {
        assert_eq!(key_from_name("l"), Some(Key::Character('l')));
        assert_eq!(key_from_name("["), Some(Key::Character('[')));
    }

    #[test]
    fn named_keys_and_unknown_names_are_unchanged() {
        assert_eq!(key_from_name("Enter"), Some(Key::Named(NamedKey::Enter)));
        assert_eq!(
            key_from_name("ArrowRight"),
            Some(Key::Named(NamedKey::ArrowRight))
        );
        assert_eq!(key_from_name("NoSuchKey"), None);
    }
}
