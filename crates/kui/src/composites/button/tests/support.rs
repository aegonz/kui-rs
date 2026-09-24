//! Helpers shared across the button test submodules.

#![allow(dead_code)]

pub(super) use super::super::*;

pub(super) use crate::component::{EventTimestamp, FocusReason};
pub(super) use crate::component::{HStack, RectView, Spacer, SymbolView, TextView};
pub(super) use crate::environment::{ControlSize, Environment, KuiControlTheme};
pub(super) use crate::icon::SymbolDocument;
pub(super) use crate::input::{CursorStyle, Modifiers, PhysicalKey};
pub(super) use crate::render::{Primitive, TextPrimitive};
pub(super) use crate::style::TextOverflow;
pub(super) use std::sync::atomic::{AtomicU32, Ordering};

/// One-element resolver for [`SessionCtx::holder_mut`] that drives a
/// [`ButtonPressHandler`] without standing up a container.
pub(super) struct LocalButtonResolver<'a> {
    element: &'a mut ButtonElement,
    bounds: Rect,
}

impl crate::interaction::HolderResolver for LocalButtonResolver<'_> {
    fn resolve_holder(&mut self, _id: ElementId) -> Option<crate::interaction::HolderRef<'_>> {
        Some(crate::interaction::HolderRef {
            element: self.element as &mut dyn std::any::Any,
            bounds: self.bounds,
        })
    }
}

/// Carries the session accepted by an explicit per-test request scope so unit
/// tests can drive its end callback without a dispatcher.
pub(super) struct TestButtonPress {
    pub(super) session: crate::interaction::PointerSession,
}

impl TestButtonPress {
    pub(super) fn begin(
        element: &mut ButtonElement,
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

    pub(super) fn end(
        mut self,
        element: &mut ButtonElement,
        bounds: Rect,
        cursor: Point,
        reason: crate::interaction::SessionEndReason,
    ) {
        let holder = self.session.holder;
        let mut resolver = LocalButtonResolver { element, bounds };
        let mut ctx =
            crate::interaction::SessionCtx::new(cursor, holder).with_resolver(&mut resolver);
        self.session.handler.on_end(&mut ctx, reason);
    }
}

pub(super) struct TestControlTheme;

impl KuiControlTheme for TestControlTheme {
    fn button(&self) -> ButtonStyle {
        ButtonStyle {
            background: Color::RED,
            ..ButtonStyle::default()
        }
    }

    fn primary_button(&self) -> ButtonStyle {
        ButtonStyle {
            background: Color::BLUE,
            ..ButtonStyle::primary()
        }
    }

    fn destructive_button(&self) -> ButtonStyle {
        ButtonStyle {
            background: Color::GREEN,
            ..ButtonStyle::destructive()
        }
    }

    fn text_field(&self) -> crate::component::primitives::TextFieldStyle {
        crate::component::primitives::TextFieldStyle::default()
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

pub(super) struct SlimSizingTheme;

impl KuiControlTheme for SlimSizingTheme {
    fn button(&self) -> ButtonStyle {
        ButtonStyle {
            // Distinct from baseline so we can observe inheritance.
            min_size: Size::new(0.0, 22.0),
            padding: EdgeInsets::symmetric(4.0, 2.0),
            font_size: 11.0,
            ..ButtonStyle::default()
        }
    }

    fn primary_button(&self) -> ButtonStyle {
        ButtonStyle::primary()
    }

    fn destructive_button(&self) -> ButtonStyle {
        ButtonStyle::destructive()
    }

    fn text_field(&self) -> crate::component::primitives::TextFieldStyle {
        crate::component::primitives::TextFieldStyle::default()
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

pub(super) fn slim_sizing_environment() -> Environment {
    let mut env = Environment::new();
    env.insert(Arc::new(SlimSizingTheme) as Arc<dyn KuiControlTheme>);
    env
}

pub(super) fn test_icon() -> Arc<SymbolDocument> {
    Arc::new(
        SymbolDocument::from_svg(
            r##"<svg width="12" height="12" viewBox="0 0 12 12">
                <path d="M0 0 H12 V12 H0 Z" fill="#000"/>
            </svg>"##,
        )
        .expect("test icon should parse"),
    )
}

pub(super) fn render_button<C: View>(button: Button<C>) -> Vec<Primitive> {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = button.build(&mut build_ctx);
    // layout-v2: single-pass `layout` both measures and positions the child,
    // so the old explicit `layout_children` arrange pass is gone.
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);
    render_ctx.into_primitives()
}

/// Build + layout a button, drive it into the hovered state via a
/// `MouseMoved` inside its bounds, then render. Mirrors [`render_button`]
/// but exercises the hover-resolved content path.
pub(super) fn render_button_hovered<C: View>(button: Button<C>) -> Vec<Primitive> {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = button.build(&mut build_ctx);
    let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
    element.on_event(
        &InputEvent::MouseMoved {
            x: size.width * 0.5,
            y: size.height * 0.5,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(
        element.is_hovered(),
        "button should be hovered after MouseMoved"
    );
    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);
    render_ctx.into_primitives()
}

pub(super) fn find_text_primitive(primitives: &[Primitive]) -> Option<&TextPrimitive> {
    primitives.iter().find_map(|primitive| match primitive {
        Primitive::Text(text) => Some(text),
        Primitive::Group(group) => find_text_primitive(&group.primitives),
        _ => None,
    })
}

pub(super) fn find_static_graphic_primitive(
    primitives: &[Primitive],
) -> Option<&crate::render::StaticGraphicPrimitive> {
    primitives.iter().find_map(|primitive| match primitive {
        Primitive::StaticGraphic(graphic) => Some(graphic),
        Primitive::Group(group) => find_static_graphic_primitive(&group.primitives),
        _ => None,
    })
}
