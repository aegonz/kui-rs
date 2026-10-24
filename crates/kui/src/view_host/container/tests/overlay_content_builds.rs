//! A visible declarative overlay's content is built once per sync.
//!
//! On a frame with no dirt, `rebuild()` runs the catch-all declarative
//! overlay sync, which rebuilds every requested overlay's content so that
//! state a `build_view` closure reads without marking anything dirty is
//! picked up. That reconcile is a contract; building the same content a
//! second time in the same sync is not. Each overlay provider must reach
//! the sync exactly once, so the collection pass must emit one request per
//! provider: an element that also forwards collection to a child the pass
//! visits on its own would emit that child's request twice, and the sync
//! would build and reconcile its content twice.

use super::*;
use crate::composites::{ContextMenu, MenuItem};

/// No-dirt frames measured per scene, after the settle frames.
const FRAMES: usize = 8;

/// A modal content factory that counts its builds.
fn counting_modal_content(
    builds: &Arc<AtomicUsize>,
) -> impl Fn() -> TextView + Clone + Send + Sync + 'static {
    let builds = Arc::clone(builds);
    move || {
        builds.fetch_add(1, Ordering::SeqCst);
        TextView::new("modal content")
    }
}

/// Mount and settle the scene, then produce `FRAMES` frames with no dirt
/// and return how many times the modal content was built across them.
fn content_builds_over_clean_frames(
    view_factory: ViewFactory,
    builds: &Arc<AtomicUsize>,
    scene: &str,
) -> usize {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 240.0));
    for _ in 0..3 {
        container.rebuild();
        container.layout();
        let _ = container.render_recorded();
    }
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "{scene}: precondition: the modal is shown"
    );

    let before = builds.load(Ordering::SeqCst);
    for frame in 0..FRAMES {
        assert!(
            !container.needs_rebuild() && !container.overlay_sync_pending,
            "{scene}: frame {frame} must have no dirt, so rebuild() takes the \
             catch-all overlay sync"
        );
        assert!(
            !container.rebuild(),
            "{scene}: frame {frame}: unchanged modal content reports no change"
        );
        container.layout();
        let _ = container.render_recorded();
    }
    builds.load(Ordering::SeqCst) - before
}

/// A modal at the root of the user view: the catch-all sync of each
/// no-dirt frame builds its content once, so `FRAMES` frames build it
/// `FRAMES` times.
#[test]
fn clean_frames_build_a_root_modal_content_once_per_sync() {
    let builds = Arc::new(AtomicUsize::new(0));
    let content = counting_modal_content(&builds);
    let view_factory: ViewFactory = Box::new(move || {
        let content = content.clone();
        Box::new(Empty.with_modal(true, content))
    });

    let built = content_builds_over_clean_frames(view_factory, &builds, "root modal");
    assert_eq!(
        built, FRAMES,
        "root modal: {FRAMES} no-dirt frames built the content {built} times; \
         the catch-all sync must build it exactly once per frame"
    );
}

/// A modal wrapped in a context menu, below the root: the context menu
/// emits only its own menu request, so the catch-all sync still builds the
/// modal's content once per no-dirt frame.
#[test]
fn clean_frames_build_a_context_menu_child_modal_content_once_per_sync() {
    let builds = Arc::new(AtomicUsize::new(0));
    let content = counting_modal_content(&builds);
    let view_factory: ViewFactory = Box::new(move || {
        let content = content.clone();
        Box::new(VStack::new((
            ContextMenu::new(
                Empty.with_modal(true, content),
                vec![MenuItem::new("copy", "Copy")],
            ),
            TextView::new("status"),
        )))
    });

    let built = content_builds_over_clean_frames(view_factory, &builds, "context menu child");
    assert_eq!(
        built, FRAMES,
        "context menu child: {FRAMES} no-dirt frames built the modal content \
         {built} times; the catch-all sync must build it exactly once per frame"
    );
}
