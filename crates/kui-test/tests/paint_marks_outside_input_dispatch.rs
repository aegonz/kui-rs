//! Paint marks a handler makes outside the input entry points.
//!
//! Some handlers run on the UI thread without an input event: a command
//! sent by menu or toolbar glue (`ViewContainer::dispatch_command`) and the
//! focus events a programmatic focus request delivers while a frame drains
//! it. A handler there that calls `DirtyFlags::mark_paint` itself sets a flag
//! no ancestor aggregate covers. The frame's paint-flag clear must still
//! reach it: the container compares the mark count once per frame, at the
//! clear, so the whole-tree clear runs and the flag does not survive (debug
//! builds check that no flag survives a scoped clear).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kui::component::{
    AnyView, BuildContext, CommandContext, CommandProvider, DirtyFlags, Element, EventContext,
    EventHandler, EventOutcome, Focusable, InputEvent, LayoutCtx, VStack, View,
};
use kui::frame::Lane;
use kui::input::Command;
use kui::interaction::{ElementId, FocusBehavior};
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui::state::{FocusRequest, notify_focus_request_armed};
use kui_test::Harness;

/// Branches per stack level: `FAN` stacks of `FAN` leaves.
const FAN: usize = 6;

fn leaf_size(constraints: BoxConstraints) -> Size {
    let width = if constraints.has_bounded_width() {
        constraints.max.width
    } else {
        100.0
    };
    constraints.constrain(Size::new(width, 10.0))
}

/// A flagged leaf with no handlers.
#[derive(Clone)]
struct FlagLeafView;

struct FlagLeafElement {
    id: ElementId,
    dirty: DirtyFlags,
}

impl View for FlagLeafView {
    type Element = FlagLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FlagLeafElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for FlagLeafElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        leaf_size(constraints)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// Where the probe makes its own paint mark.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkIn {
    /// In `on_command`, returning a plain `handled()`.
    Command,
    /// In `on_event` for `FocusGained`, returning a plain `handled()`.
    FocusGained,
}

/// Shared between the test and the probe element.
#[derive(Default)]
struct ProbeState {
    marks: AtomicUsize,
    observed_needs_paint: AtomicBool,
    focus_requested: AtomicBool,
}

#[derive(Clone)]
struct ProbeView {
    mark_in: MarkIn,
    state: Arc<ProbeState>,
}

struct ProbeElement {
    id: ElementId,
    mark_in: MarkIn,
    state: Arc<ProbeState>,
    dirty: DirtyFlags,
}

impl View for ProbeView {
    type Element = ProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ProbeElement {
            id: ElementId::new(),
            mark_in: self.mark_in,
            state: self.state.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl ProbeElement {
    fn mark(&mut self) -> EventOutcome {
        self.state.marks.fetch_add(1, Ordering::Relaxed);
        self.dirty.mark_paint();
        EventOutcome::handled()
    }
}

impl Element for ProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        leaf_size(constraints)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        self.state
            .observed_needs_paint
            .store(self.dirty.needs_paint(), Ordering::Relaxed);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }
}

impl EventHandler for ProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if self.mark_in == MarkIn::FocusGained && matches!(event, InputEvent::FocusGained { .. }) {
            return self.mark();
        }
        EventOutcome::ignored()
    }
}

impl Focusable for ProbeElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }

    fn pending_focus_request(&self) -> Option<FocusRequest> {
        self.state
            .focus_requested
            .load(Ordering::Relaxed)
            .then_some(FocusRequest::Focus)
    }

    fn clear_pending_focus_request(&mut self) {
        self.state.focus_requested.store(false, Ordering::Relaxed);
    }
}

impl CommandProvider for ProbeElement {
    fn on_command(
        &mut self,
        _command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.mark_in == MarkIn::Command {
            return self.mark();
        }
        EventOutcome::ignored()
    }
}

/// `FAN` stacks of `FAN` leaves; the last leaf of the last stack is the
/// probe. The harness is settled with every flag clean.
fn tree_with_probe(mark_in: MarkIn) -> (Harness, Arc<ProbeState>) {
    let state = Arc::new(ProbeState::default());
    let view = ProbeView {
        mark_in,
        state: state.clone(),
    };
    let mut h = Harness::builder()
        .size(800.0, 600.0)
        .record_dispatch(false)
        .build(move || -> Box<dyn AnyView> {
            let stacks: Vec<Box<dyn AnyView>> = (0..FAN)
                .map(|stack| {
                    let leaves: Vec<Box<dyn AnyView>> = (0..FAN)
                        .map(|leaf| {
                            if stack == FAN - 1 && leaf == FAN - 1 {
                                Box::new(view.clone()) as Box<dyn AnyView>
                            } else {
                                Box::new(FlagLeafView) as Box<dyn AnyView>
                            }
                        })
                        .collect();
                    Box::new(VStack::new(leaves)) as Box<dyn AnyView>
                })
                .collect();
            Box::new(VStack::new(stacks))
        });
    h.pump_until_idle();
    h.request_frame(Lane::Paint);
    h.pump();
    (h, state)
}

fn paint_frame(h: &mut Harness) {
    h.request_frame(Lane::Paint);
    h.pump();
}

#[test]
fn a_command_handler_paint_mark_is_cleared() {
    let (mut h, state) = tree_with_probe(MarkIn::Command);
    h.tab();
    assert!(h.focused().is_some(), "Tab must focus the probe");
    paint_frame(&mut h);

    let overrides = h.paint_clear_overrides();
    let outcome = h
        .container_mut()
        .dispatch_command(Command::new("probe.mark"));
    assert!(
        outcome.is_handled(),
        "the focused probe handles the command"
    );
    assert_eq!(state.marks.load(Ordering::Relaxed), 1);
    paint_frame(&mut h);
    assert!(
        state.observed_needs_paint.load(Ordering::Relaxed),
        "the frame after the command must render the probe paint-dirty"
    );
    assert_eq!(h.paint_clear_overrides(), overrides + 1);

    paint_frame(&mut h);
    assert!(
        !state.observed_needs_paint.load(Ordering::Relaxed),
        "the clear after the command's frame must have cleared the probe's paint flag"
    );
}

#[test]
fn a_focus_event_handler_paint_mark_is_cleared() {
    let (mut h, state) = tree_with_probe(MarkIn::FocusGained);
    assert!(h.focused().is_none());

    let overrides = h.paint_clear_overrides();
    state.focus_requested.store(true, Ordering::Relaxed);
    notify_focus_request_armed();
    paint_frame(&mut h);
    assert!(
        h.focused().is_some(),
        "the frame must apply the focus request"
    );
    assert_eq!(state.marks.load(Ordering::Relaxed), 1);
    assert_eq!(h.paint_clear_overrides(), overrides + 1);

    paint_frame(&mut h);
    assert!(
        !state.observed_needs_paint.load(Ordering::Relaxed),
        "the clear after the focus request's frame must have cleared the probe's paint flag"
    );
}
