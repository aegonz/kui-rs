//! Allocation guard for the steady-state keyboard dispatch hot path.
//!
//! Keyboard input is a first-class hot path alongside the pointer: routing a
//! key to the focused element must not heap-allocate per keystroke. The focus
//! path is copied into inline `SmallVec` scratch (not `cached_focus_path.clone()`),
//! the `EventPath` the three phases walk is `SmallVec`-backed (indices + nodes
//! inline for the common shallow tree), and the bubble stack is already inline.
//! This pins that win and keeps the keyboard path symmetric with the pointer
//! path guarded by `hover_move_allocations`.

use super::support::*;

use crate::alloc_counter::AllocSnapshot;

/// A minimal focusable sink: it accepts keyboard focus and ignores every event
/// without allocating, so the only per-keystroke work measured is the
/// `route_keyboard_to_focused` → `build_event_path` → three-phase dispatch
/// pipeline itself.
#[derive(Clone)]
struct FocusSinkView {
    id: ElementId,
}

struct FocusSinkElement {
    id: ElementId,
}

impl View for FocusSinkView {
    type Element = FocusSinkElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FocusSinkElement { id: self.id }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for FocusSinkElement {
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

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }
}

impl EventHandler for FocusSinkElement {
    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }
}

impl Focusable for FocusSinkElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

fn key_press(key: Key) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key,
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

/// 50 steady-state keystrokes delivered to a stable focused element must not
/// heap-allocate. Each keystroke runs three path copies that were all `Vec`
/// allocations before this work:
/// - the command resolver's tree-descent accumulator (inline `SmallVec`),
/// - the focus-path copy in `route_keyboard_to_focused` (inline `SmallVec`),
/// - the `EventPath` `indices`/`nodes` the three phases walk (inline `SmallVec`).
///
/// Before the fix that was ~4 allocs/keystroke (~200 for 50). With all three
/// inline — and no command registered, so the resolver gathers no candidates —
/// the steady state is alloc-free. The small budget catches a regression that
/// re-introduces any per-keystroke heap copy on the keyboard hot path.
#[test]
fn steady_state_keystroke_dispatch_allocations_bounded() {
    let (handle, tx) = test_runtime_and_channel();
    let id = ElementId::new();
    let view = FocusSinkView { id };
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()) as Box<dyn AnyView>);
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Focus the sink via the keyboard (WindowFocusGained + Tab) so subsequent
    // key presses route through `route_keyboard_to_focused`.
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(key_press(Key::Named(NamedKey::Tab)));
    assert!(
        container.interaction_state().focused().is_some(),
        "precondition: the sink is keyboard-focused so key events route to it",
    );

    // Warm up: grow any reusable buffers / dispatch-record capacities before
    // measuring (ArrowDown is inert here — no tab traversal, no activation).
    for _ in 0..10u32 {
        container.handle_input(key_press(Key::Named(NamedKey::ArrowDown)));
    }

    let before = AllocSnapshot::current_thread();
    for _ in 0..50u32 {
        container.handle_input(key_press(Key::Named(NamedKey::ArrowDown)));
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert!(
        delta.allocs <= 4,
        "50 steady-state keystrokes allocated {} times (>4): the keyboard dispatch path must stay \
         alloc-free — the command-resolver descent path, the focus-path copy, and the EventPath \
         must all be inline SmallVec, not per-keystroke Vec allocations",
        delta.allocs,
    );
}
