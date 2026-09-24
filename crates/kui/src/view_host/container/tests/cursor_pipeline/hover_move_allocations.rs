//! Allocation guard for the steady-state `MouseMoved` hot path.
//!
//! A "jitter" move — the pointer shifting a few pixels while staying over the
//! SAME hovered element — is the most frequent interactive event (every frame
//! of a 120 Hz trackpad drag-free hover). It must not heap-allocate the cached
//! hover path on each move: the dispatch copies it into inline `SmallVec`
//! scratch instead of `to_vec()`. This pins that win against regression.

use super::support::*;

use crate::alloc_counter::AllocSnapshot;

/// 50 same-target jitter moves over a single hit-testing element must stay at
/// or below a tight allocation budget. The hover target never changes, so no
/// `MouseLeft`/`PointerEntered` is synthesized; the only per-move work is the
/// `MouseMoved` three-phase dispatch + cursor resolution.
///
/// The cached hover path is copied into inline `SmallVec` scratch (not a
/// per-move `to_vec()` heap alloc). The residual ~4 allocs/move come from the
/// `EventPath` construction in `build_event_path` — a separate, deeper
/// optimization. The budget below catches a regression that re-introduces the
/// per-move hover-path heap copy (which would push 50 moves from ~200 to ~250).
#[test]
fn steady_state_same_target_mouse_move_allocations_bounded() {
    let (handle, tx) = test_runtime_and_channel();
    let id = ElementId::new();
    let view = CapturingCursorView { id };
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()) as Box<dyn AnyView>);
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Establish hover on the element (x < 60 -> Crosshair) and warm up any
    // reusable buffers / lazily-grown capacities before measuring.
    container.handle_input(moved(20.0, 20.0));
    for i in 0..10u32 {
        let x = 20.0 + (i % 2) as f32 * 10.0; // alternate 20 / 30, same element
        container.handle_input(moved(x, 20.0));
    }

    let before = AllocSnapshot::current_thread();
    for i in 0..50u32 {
        let x = 20.0 + (i % 2) as f32 * 10.0;
        container.handle_input(moved(x, 20.0));
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    // ~4 allocs/move (EventPath construction) is the current floor; 220 gives
    // small headroom while still catching a re-added per-move hover-path heap
    // copy (which would lift 50 moves to ~250).
    assert!(
        delta.allocs <= 220,
        "50 same-target jitter moves allocated {} times (>220): the per-move \
         hover-path copy must stay inline (SmallVec), not heap-allocate",
        delta.allocs,
    );
}
