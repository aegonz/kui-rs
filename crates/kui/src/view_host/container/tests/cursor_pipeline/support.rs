//! Helpers shared across the cursor_pipeline test submodules.

#![allow(dead_code)]

// Re-export everything from the parent `container/tests` module so cluster
// files write `use super::support::*;` as their only `use` line.
pub(super) use super::super::*;

pub(super) use crate::component::layout::Padding;
pub(super) use crate::component::{
    BuildContext, Element, EventHandler, EventOutcome, LayoutCtx, View,
};
pub(super) use crate::gesture::{Gesture, PointerId, PressPhase};
pub(super) use crate::input::CursorStyle;
pub(super) use crate::interaction::ElementId;
pub(super) use crate::layout::{BoxConstraints, EdgeInsets, Point};
pub(super) use crate::render::RenderContext;

pub(super) fn moved(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    }
}

pub(super) fn mouse_button(pressed: bool, x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

#[derive(Clone)]
pub(super) struct CapturingCursorView {
    pub(super) id: ElementId,
}

pub(super) struct CapturingCursorElement {
    pub(super) id: ElementId,
}

#[derive(Clone)]
pub(super) struct MarginCursorView {
    pub(super) id: ElementId,
}

pub(super) struct MarginCursorElement {
    pub(super) id: ElementId,
}

impl View for CapturingCursorView {
    type Element = CapturingCursorElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CapturingCursorElement { id: self.id }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for CapturingCursorElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(120.0, 40.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn cursor_style_at(&self, local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        Some(if local_pos.x < 60.0 {
            CursorStyle::Crosshair
        } else {
            CursorStyle::Move
        })
    }
}

impl View for MarginCursorView {
    type Element = MarginCursorElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        MarginCursorElement { id: self.id }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for MarginCursorElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(20.0, 20.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        EdgeInsets::all(8.0)
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        Some(CursorStyle::Crosshair)
    }
}
