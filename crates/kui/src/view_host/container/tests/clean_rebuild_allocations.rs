//! A frame with nothing to reconcile allocates nothing in `rebuild()`.
//!
//! Production `FrameStep` calls `ViewContainer::rebuild` on every frame it
//! produces (scroll, hover, layout-only and animation frames included) and
//! leaves it to `rebuild` to decide whether anything needs reconciling. On a
//! settled tree with no dirt, that call must report no change and allocate
//! nothing: no environment clone, no build or mount context, and no overlay
//! collection buffers when no overlay request exists. Each test measures the
//! `rebuild()` call alone with the thread-local allocation counter; the
//! layout and render that follow it in a produced frame run unmeasured.

use super::*;
use crate::alloc_counter::AllocSnapshot;

/// Clean frames measured per scene, after the warm-up frames.
const MEASURED_FRAMES: usize = 4;

/// Run the frames a host produces after mount until the tree is settled.
fn settle(container: &mut ViewContainer) {
    container.resize(Size::new(320.0, 240.0));
    for _ in 0..3 {
        container.rebuild();
        container.layout();
        let _ = container.render_recorded();
    }
}

/// Produce one frame and measure its `rebuild()` call alone.
fn measured_frame(container: &mut ViewContainer) -> (bool, AllocSnapshot) {
    let before = AllocSnapshot::current_thread();
    let rebuilt = container.rebuild();
    let delta = AllocSnapshot::current_thread().delta_since(before);
    container.layout();
    let _ = container.render_recorded();
    (rebuilt, delta)
}

/// Assert that every measured clean frame reports no rebuild and records no
/// allocation, no deallocation and no bytes. Two unmeasured frames first let
/// one-time scratch growth settle outside the window.
fn assert_clean_frames_allocate_nothing(container: &mut ViewContainer, scene: &str) {
    for _ in 0..2 {
        let _ = measured_frame(container);
    }
    for frame in 0..MEASURED_FRAMES {
        let (rebuilt, delta) = measured_frame(container);
        assert!(
            !rebuilt,
            "{scene}: clean frame {frame} must report no tree or overlay change"
        );
        assert_eq!(
            delta,
            AllocSnapshot::default(),
            "{scene}: clean frame {frame}: rebuild() allocated on a frame with \
             nothing to reconcile"
        );
    }
}

fn plain_tree() -> ViewFactory {
    Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Title"),
            HStack::new((Button::text("ok"), TextView::new("status"))),
            ScrollView::new(VStack::new((
                RectView::filled(Color::RED).size(80.0, 120.0),
                TextView::new("row"),
                RectView::filled(Color::BLUE).size(80.0, 120.0),
            )))
            .frame_size(200.0, 100.0),
        )))
    })
}

/// A plain retained tree (stacks, text, a button, a scroll view): a frame
/// with no dirt takes the catch-all overlay sync, which resolves the one
/// provider every window has (the synthetic overlay host) and finds no
/// request, and must allocate nothing.
#[test]
fn clean_frame_rebuild_allocates_nothing_on_a_plain_tree() {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(plain_tree(), handle, tx);
    settle(&mut container);

    assert_clean_frames_allocate_nothing(&mut container, "plain tree");
}

/// The input-frame variant: a pointer move over a part of the window no
/// element responds to raises the input overlay-sync flag, so the next
/// `rebuild()` runs the declarative sync with the provider-generation gate.
/// With nothing to reconcile it must still allocate nothing.
#[test]
fn input_frame_rebuild_allocates_nothing_on_a_plain_tree() {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(plain_tree(), handle, tx);
    settle(&mut container);
    // Warm the input path's scratch buffers outside the measured window.
    for _ in 0..2 {
        container.handle_input(InputEvent::MouseMoved {
            x: 300.0,
            y: 220.0,
            timestamp: EventTimestamp::now(),
        });
        let _ = measured_frame(&mut container);
    }

    for frame in 0..MEASURED_FRAMES {
        container.handle_input(InputEvent::MouseMoved {
            x: 300.0,
            y: 220.0 + frame as f32,
            timestamp: EventTimestamp::now(),
        });
        assert!(
            container.overlay_sync_pending,
            "precondition: input dispatch requests the declarative overlay sync"
        );
        let (rebuilt, delta) = measured_frame(&mut container);
        assert!(
            !rebuilt,
            "input frame {frame}: a pointer move over empty space must not \
             change the tree or the overlays"
        );
        assert_eq!(
            delta,
            AllocSnapshot::default(),
            "input frame {frame}: rebuild() allocated on an input frame with \
             nothing to reconcile"
        );
    }
}

/// A tree with an overlay provider mounted (an un-hovered tooltip) that
/// emits no overlay request: the catch-all sync still resolves the provider
/// every clean frame, and with no request and no live declarative overlay it
/// has nothing to reconcile, so it must allocate nothing.
#[test]
fn clean_frame_rebuild_allocates_nothing_with_a_silent_overlay_provider() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Hover me").tooltip("Help"),
            Button::text("ok"),
            TextView::new("status"),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    settle(&mut container);
    let mut providers = Vec::new();
    container.overlay_providers.snapshot_into(&mut providers);
    assert_eq!(
        providers.len(),
        2,
        "precondition: the synthetic overlay host and the tooltip both \
         register as overlay providers"
    );
    assert!(
        container.declarative_overlays.is_empty(),
        "precondition: the un-hovered tooltip emits no overlay request"
    );

    let walks_before = container.overlay_collect_walk_invocations();
    assert_clean_frames_allocate_nothing(&mut container, "silent overlay provider");
    assert!(
        container.overlay_collect_walk_invocations() > walks_before,
        "the catch-all overlay sync must still collect requests on clean frames"
    );
}

/// The counterpart: with an overlay request present, a frame with no dirt
/// still runs the catch-all content reconcile, the designated pickup point
/// for state an overlay's `build_view` closure reads without marking
/// anything dirty. That reconcile builds its contexts and may allocate; the
/// measured count is printed for the record, not pinned.
#[test]
fn clean_frame_with_a_visible_overlay_still_reconciles_its_content() {
    let content_builds = Arc::new(AtomicUsize::new(0));
    let builds = Arc::clone(&content_builds);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        let builds = Arc::clone(&builds);
        Box::new(Empty.with_modal(true, move || {
            builds.fetch_add(1, Ordering::SeqCst);
            TextView::new("modal content")
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    settle(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: the modal is shown"
    );
    for _ in 0..2 {
        let _ = measured_frame(&mut container);
    }

    for frame in 0..MEASURED_FRAMES {
        let builds_before = content_builds.load(Ordering::SeqCst);
        let before = AllocSnapshot::current_thread();
        let rebuilt = container.rebuild();
        let delta = AllocSnapshot::current_thread().delta_since(before);
        let builds = content_builds.load(Ordering::SeqCst) - builds_before;
        container.layout();
        let _ = container.render_recorded();
        assert!(
            builds >= 1,
            "clean frame {frame}: the catch-all sync must rebuild the visible \
             modal's content"
        );
        assert!(
            !rebuilt,
            "clean frame {frame}: unchanged modal content reports no change"
        );
        println!(
            "clean frame {frame} with a visible modal: rebuild() built the \
             content {builds} time(s), {delta:?}"
        );
    }
}
