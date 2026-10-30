//! Steady frames with a declarative overlay on screen.
//!
//! A frame with no dirt still runs the catch-all declarative overlay sync:
//! it rebuilds and reconciles the content of every requested overlay, so that
//! state an overlay's content closure reads without marking anything dirty is
//! picked up. These rows measure that frame with a modal shown and with a
//! hovered tooltip shown, so the allocation gate sees a regression in the
//! overlay sync, such as an overlay's content being built twice per sync.
//!
//! A measured frame is `rebuild()`, `layout()` and `render()`. The window's
//! frame step also runs the accessibility update, cursor and focus
//! bookkeeping and the snapshot hand-off; those are not measured. The
//! hovered-tooltip frame reports a positional overlay change, so while
//! assistive technology is active the frame step also rebuilds and sends the
//! accessibility tree on each such frame, and its production cost is then
//! higher than this row records.
//!
//! Run with: `cargo bench --package kui --bench bench_overlay`

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::component::{EventTimestamp, InputEvent};
use kui::layout::Size;
use kui::{
    AnyElement, AnyView, Element, Empty, OverlayKind, RectView, TextView, TooltipElement, VStack,
    ViewContainer, ViewFactory, VisualModifiers,
};

mod common;
use common::{BenchIterationPhase, build_view_container, iter_custom_with_fixed_alloc_sample};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

const VIEWPORT: Size = Size::new(320.0, 240.0);
const ALLOCATION_SAMPLE_ITERS: u64 = 128;

/// Frames produced after the overlay is requested and before the fixed
/// sample's own eight warm-up frames, so that its one-time growth falls
/// outside the sample. The modal's frames repeat exactly from the third. The
/// tooltip's box draws a blurred shadow whose group buffer the render context
/// keeps in its scratch pool on every clear, one buffer per frame until the
/// pool holds 32, so its frames repeat exactly only from the 33rd. Forty
/// frames plus the eight warm-ups start the sample on frame 49.
const SETTLE_FRAMES: usize = 40;

/// Produce one frame's rebuild, layout and render, the part of the window's
/// frame step these rows measure. Returns whether `rebuild()` reported a tree
/// or overlay change.
fn produce_frame(container: &mut ViewContainer) -> bool {
    let changed = container.rebuild();
    container.layout();
    let _ = container.render();
    changed
}

fn settle(container: &mut ViewContainer) {
    for _ in 0..SETTLE_FRAMES {
        produce_frame(container);
    }
}

/// The number of overlays on screen, and the kind of the first.
fn shown_overlays(container: &ViewContainer) -> (usize, Option<&OverlayKind>) {
    let layer = container
        .overlay_layer()
        .expect("the container has an overlay layer");
    (
        layer.len(),
        layer.entries().first().map(|entry| &entry.kind),
    )
}

/// A frame with no dirt: nothing to reconcile, lay out or repaint, and no
/// input-queued overlay sync, so `rebuild()` takes the catch-all overlay sync
/// rather than the input-synced one.
fn assert_no_dirt(container: &ViewContainer, row: &str) {
    assert!(
        !container.needs_rebuild()
            && !container.has_pending_dirty()
            && !container.needs_layout()
            && !container.overlay_sync_pending(),
        "{row}: the frame must start with no dirt, so rebuild() takes the catch-all overlay sync"
    );
}

fn find_tooltip(node: &dyn AnyElement) -> Option<&TooltipElement> {
    if let Some(tooltip) = node.as_any().downcast_ref::<TooltipElement>() {
        return Some(tooltip);
    }
    node.children()
        .iter()
        .find_map(|child| find_tooltip(child.as_ref()))
}

/// A modal declared with `with_modal` at the root of the user view, shown.
/// The content factory counts its builds.
fn modal_scene(content_builds: &Arc<AtomicUsize>) -> ViewFactory {
    let content_builds = Arc::clone(content_builds);
    Box::new(move || {
        let content_builds = Arc::clone(&content_builds);
        Box::new(Empty.with_modal(true, move || {
            content_builds.fetch_add(1, Ordering::Relaxed);
            TextView::new("modal content")
        })) as Box<dyn AnyView>
    })
}

/// A text tooltip on a control inside a stack, away from the window origin.
/// A zero show delay lets the hover show it without driving the frame
/// clock; once a delayed tooltip is shown, its frames are the same.
fn tooltip_scene() -> ViewFactory {
    Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Toolbar"),
            RectView::new()
                .size(120.0, 40.0)
                .tooltip("Help")
                .delay(Duration::ZERO),
            TextView::new("status"),
        ))) as Box<dyn AnyView>
    })
}

fn overlay_frames(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_steady_state/overlay");

    group.bench_function("visible_modal", |b| {
        let content_builds = Arc::new(AtomicUsize::new(0));
        let (_runtime, mut container) =
            build_view_container(modal_scene(&content_builds), VIEWPORT);
        settle(&mut container);
        let (shown, kind) = shown_overlays(&container);
        assert_eq!(shown, 1, "visible_modal: precondition: the modal is shown");
        assert!(
            matches!(kind, Some(OverlayKind::Modal)),
            "visible_modal: precondition: the first overlay is the modal"
        );
        let mut builds_before = 0;
        let mut changed = false;
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/overlay/visible_modal",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    assert_no_dirt(&container, "visible_modal");
                    builds_before = content_builds.load(Ordering::Relaxed);
                }
                BenchIterationPhase::Measure => {
                    changed = produce_frame(&mut container);
                }
                BenchIterationPhase::After => {
                    assert!(
                        !changed,
                        "visible_modal: unchanged modal content reports no change"
                    );
                    assert!(
                        content_builds.load(Ordering::Relaxed) > builds_before,
                        "visible_modal: the catch-all sync rebuilds the modal content"
                    );
                    assert_eq!(shown_overlays(&container).0, 1, "visible_modal");
                }
            },
        );
    });

    group.bench_function("hovered_tooltip", |b| {
        let (_runtime, mut container) = build_view_container(tooltip_scene(), VIEWPORT);
        let anchor = {
            let root = container.reconciler().root().expect("the tree is mounted");
            let tooltip = find_tooltip(root).expect("the scene holds one tooltip");
            container
                .element_bounds(Element::element_id(tooltip))
                .expect("the tooltip anchor is laid out")
        };
        container.handle_input(InputEvent::MouseMoved {
            x: anchor.left() + anchor.width() * 0.5,
            y: anchor.top() + anchor.height() * 0.5,
            timestamp: EventTimestamp::now(),
        });
        settle(&mut container);
        let (shown, kind) = shown_overlays(&container);
        assert_eq!(
            shown, 1,
            "hovered_tooltip: precondition: the tooltip is shown"
        );
        assert!(
            matches!(kind, Some(OverlayKind::Tooltip { .. })),
            "hovered_tooltip: precondition: the first overlay is the tooltip"
        );
        // The rebuild result is not asserted: the sync compares the
        // provider's request, which carries the anchor's local rect, with the
        // layer entry, whose anchor the post-layout refresh moved to window
        // coordinates, so a tooltip away from the origin reports a positional
        // change. The row records that frame's cost as it is today.
        iter_custom_with_fixed_alloc_sample(
            b,
            "frame_steady_state/overlay/hovered_tooltip",
            ALLOCATION_SAMPLE_ITERS,
            |phase| match phase {
                BenchIterationPhase::Prepare => {
                    assert_no_dirt(&container, "hovered_tooltip");
                }
                BenchIterationPhase::Measure => {
                    produce_frame(&mut container);
                }
                BenchIterationPhase::After => {
                    assert_eq!(shown_overlays(&container).0, 1, "hovered_tooltip");
                }
            },
        );
    });

    group.finish();
}

criterion_group!(benches, overlay_frames);

criterion_main!(benches);
