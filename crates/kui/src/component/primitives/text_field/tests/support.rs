// Test helpers shared across the text_field test submodules.

#![allow(dead_code)] // submodules may not use every helper

// Re-export text_field/mod.rs items + everything the helpers and the
// cluster tests need so each cluster file can write `use super::support::*;`
// as its only import line and pick up production types, traits, and the
// helper functions below in one shot.
pub(super) use super::super::*;

pub(super) use std::sync::atomic::{AtomicUsize, Ordering};

// layout-v2: single-pass layout API. `LayoutCtx::for_test` needs a
// `LayoutOwner` + `Transaction` owned by the caller, and `element.layout`
// takes `BoxConstraints` directly. Re-exported here so each cluster file
// keeps its single `use super::support::*;` import line.
pub(super) use crate::animation::Transaction;
pub(super) use crate::component::LayoutCtx;
pub(super) use crate::layout::{BoxConstraints, LayoutOwner};

pub(super) use crate::component::traits::{Element, Focusable, View};
pub(super) use crate::component::{EventTimestamp, FocusReason};
pub(super) use crate::environment::{Environment, KuiControlTheme};
pub(super) use crate::input::{Key, NamedKey};
pub(super) use crate::render::Primitive;
pub(super) use crate::state::FocusState;
pub(super) use crate::text::TextMeasurer;
pub(super) use parking_lot::Mutex;

pub(super) struct TestControlTheme;

impl KuiControlTheme for TestControlTheme {
    fn button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::default()
    }

    fn primary_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::primary()
    }

    fn destructive_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::destructive()
    }

    fn text_field(&self) -> TextFieldStyle {
        TextFieldStyle {
            background: Color::RED,
            ..TextFieldStyle::default()
        }
    }

    fn menu_colors(&self) -> crate::composites::MenuColors {
        crate::composites::MenuColors::default()
    }

    fn tab_bar(&self) -> crate::component::data::TabBarStyle {
        crate::component::data::TabBarStyle::default()
    }

    fn switch(&self) -> crate::composites::SwitchStyle {
        crate::composites::SwitchStyle::default()
    }
}

pub(super) fn themed_environment() -> Environment {
    let mut env = Environment::new();
    env.insert(Arc::new(TestControlTheme) as Arc<dyn KuiControlTheme>);
    env
}

pub(super) fn test_binding(initial: &str) -> Binding<String> {
    let h = crate::test_redraw::test_redraw_harness();
    let id = ElementId::new();
    let (signal, _) = crate::state::get_or_init_state(
        &h.storage,
        id,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || initial.to_string(),
    );
    Binding::new(signal, h.state_ref)
}

pub(super) fn key_event_with_modifiers(
    key: Key,
    text: Option<&str>,
    modifiers: crate::input::Modifiers,
) -> InputEvent {
    key_event_with_physical(
        key,
        crate::input::PhysicalKey::Unidentified,
        text,
        modifiers,
    )
}

pub(super) fn key_event_with_physical(
    key: Key,
    physical_key: crate::input::PhysicalKey,
    text: Option<&str>,
    modifiers: crate::input::Modifiers,
) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key,
            physical_key,
            modifiers,
            repeat: false,
            text: text.map(ToOwned::to_owned),
        },
        timestamp: EventTimestamp::now(),
    }
}

pub(super) fn key_event(key: Key, text: Option<&str>) -> InputEvent {
    key_event_with_modifiers(key, text, crate::input::Modifiers::empty())
}

pub(super) fn ime_composition(preedit: &str, cursor: Option<(usize, usize)>) -> InputEvent {
    InputEvent::ImeComposition {
        preedit: preedit.to_string(),
        cursor,
        timestamp: EventTimestamp::now(),
    }
}

pub(super) fn ime_commit(text: &str) -> InputEvent {
    InputEvent::ImeCommit {
        text: text.to_string(),
        timestamp: EventTimestamp::now(),
    }
}

pub(super) fn primary_shortcut_modifiers() -> crate::input::Modifiers {
    let mut modifiers = crate::input::Modifiers::empty();
    #[cfg(target_os = "macos")]
    {
        modifiers.super_key = true;
    }
    #[cfg(not(target_os = "macos"))]
    {
        modifiers.control = true;
    }
    modifiers
}

pub(super) fn shift_modifiers() -> crate::input::Modifiers {
    let mut modifiers = crate::input::Modifiers::empty();
    modifiers.shift = true;
    modifiers
}

pub(super) fn focus(element: &TextFieldElement) {
    element.focused.set_focused(true);
}

/// One-element resolver for [`SessionCtx::holder_mut`] in unit tests
/// that drive a [`SelectionDragHandler`] without a container.
pub(super) struct LocalTextFieldResolver<'a> {
    element: &'a mut TextFieldElement,
    bounds: Rect,
}

impl crate::interaction::HolderResolver for LocalTextFieldResolver<'_> {
    fn resolve_holder(&mut self, _id: ElementId) -> Option<crate::interaction::HolderRef<'_>> {
        Some(crate::interaction::HolderRef {
            element: self.element as &mut dyn std::any::Any,
            bounds: self.bounds,
        })
    }
}

/// Carries a session accepted by an explicit per-test request scope so unit
/// tests can drive its move/end callbacks without a dispatcher.
pub(super) struct TestSelectionDrag {
    session: crate::interaction::PointerSession,
}

impl TestSelectionDrag {
    pub(super) fn begin(
        element: &mut TextFieldElement,
        event: &InputEvent,
        bounds: Rect,
    ) -> (EventOutcome, Self) {
        let id = Element::element_id(element);
        let mut requests = crate::interaction::SessionRequestTestHarness::election();
        let event_ctx = requests.context(crate::component::EventPhase::Target, id, Some(id));
        let outcome = element.on_event(event, &event_ctx, bounds);
        let mut sessions = requests.drain();
        assert_eq!(sessions.len(), 1, "press must submit exactly one session");
        let session = sessions.pop().expect("checked one session");
        (outcome, Self { session })
    }

    pub(super) fn move_to(&mut self, element: &mut TextFieldElement, bounds: Rect, cursor: Point) {
        let holder = self.session.holder;
        let mut resolver = LocalTextFieldResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(cursor, holder).with_resolver(&mut resolver);
        self.session.handler.on_move(&mut ctx);
    }

    pub(super) fn end(
        mut self,
        element: &mut TextFieldElement,
        bounds: Rect,
        reason: crate::interaction::SessionEndReason,
    ) {
        let holder = self.session.holder;
        let mut resolver = LocalTextFieldResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(Point::ZERO, holder).with_resolver(&mut resolver);
        self.session.handler.on_end(&mut ctx, reason);
    }
}

pub(super) fn contains_text(primitives: &[Primitive], expected: &str) -> bool {
    primitives.iter().any(|primitive| match primitive {
        Primitive::Text(text) => &text.content[..] == expected,
        Primitive::Group(group) => contains_text(&group.primitives, expected),
        _ => false,
    })
}

pub(super) fn cursor_rects(primitives: &[Primitive]) -> Vec<Rect> {
    let mut rects = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect) if rect.bounds.width() == CARET_WIDTH => {
                rects.push(rect.world_bounds());
            }
            Primitive::Group(group) => rects.extend(cursor_rects(&group.primitives)),
            _ => {}
        }
    }
    rects
}

pub(super) fn selection_rects(primitives: &[Primitive], selection_color: Color) -> Vec<Rect> {
    let mut rects = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Rect(rect)
                if rect.fill == Some(crate::style::Paint::Solid(selection_color)) =>
            {
                rects.push(rect.world_bounds());
            }
            Primitive::Group(group) => {
                rects.extend(selection_rects(&group.primitives, selection_color));
            }
            _ => {}
        }
    }
    rects
}

pub(super) fn rendered_text_uses_unconstrained_shaping(
    primitives: &[Primitive],
    expected: &str,
) -> bool {
    primitives.iter().any(|primitive| match primitive {
        Primitive::Text(text) => &text.content[..] == expected && text.max_width.is_none(),
        Primitive::Group(group) => {
            rendered_text_uses_unconstrained_shaping(&group.primitives, expected)
        }
        _ => false,
    })
}

pub(super) fn filled_path_colors(primitives: &[Primitive]) -> Vec<Color> {
    let mut colors = Vec::new();
    for primitive in primitives {
        match primitive {
            Primitive::Path(path) => {
                if let Some(fill) = path.fill {
                    colors.push(fill);
                }
            }
            Primitive::Group(group) => colors.extend(filled_path_colors(&group.primitives)),
            _ => {}
        }
    }
    colors
}

pub(super) fn primitive_kind_counts(primitives: &[Primitive]) -> (usize, usize) {
    let mut circles = 0;
    let mut lines = 0;
    for primitive in primitives {
        match primitive {
            Primitive::Circle(_) => circles += 1,
            Primitive::Line(_) => lines += 1,
            Primitive::Group(group) => {
                let (nested_circles, nested_lines) = primitive_kind_counts(&group.primitives);
                circles += nested_circles;
                lines += nested_lines;
            }
            _ => {}
        }
    }
    (circles, lines)
}
