//! A 1Hz "clock" sibling rebuild must NOT clobber the hovered element's
//! cached hover path.
//!
//! The top-bar clock writes an `Observable` once per second. Its subtree
//! rebuilds each tick, producing a `tree_changed` frame. Before the fix,
//! `finalize_rebuild` reacted to ANY `tree_changed` by nulling the GLOBAL
//! hover + passive-hover paths — clobbering the cached hover/cursor of
//! whatever element the pointer was resting on, even though that element
//! lived in an UNRELATED, dirty-skipped subtree (e.g. a button in a bottom
//! widget bar).
//!
//! The runtime symptom: resting the pointer on a button made its hover
//! background + the OS cursor flicker off/on once a second. The clear→restore
//! cycle leaves a window — between `rebuild()` and the post-layout
//! `refresh_hover_path_after_layout` — in which the hovered element's path is
//! `None` even though the element still exists at the same place and the
//! pointer never moved. Any event arriving in that window mis-resolves, and
//! the cursor/hover visibly drops.
//!
//! `refresh_hover_path_after_layout` (capture.rs) re-resolves hover *post
//! layout* and so masks the symptom at end-of-frame for callers that always
//! pair `rebuild()` + `layout()`. The defect this test pins is the
//! over-broad invalidation at its source: `finalize_rebuild` must use
//! PRECISE invalidation — keep the hovered element's cached path live (just
//! refresh its indices) when the element still resolves, and only null it
//! when the element's subtree genuinely went away.
//!
//! This differs from `stationary_hover_after_rebuild`, which checks that
//! hover is eventually *established* for a never-entered pointer
//! (`hovered() == None`) by the post-layout refresh. Here the pointer IS
//! genuinely hovered and the contract is that an unrelated rebuild leaves the
//! cached path UNDISTURBED through the rebuild itself.

use super::support::*;

use std::sync::{Arc, Mutex};

/// A minimal [`DispatchObserver`] that records `(ElementId, event_kind)` for
/// every per-element dispatch, so the test can assert that no spurious
/// `MouseLeft` / `PointerEntered` reaches the hovered element across the clock
/// ticks. Lives here (not in `kui-test`) so the repro is self-contained in the
/// kui crate.
struct RecordingObserver {
    log: Arc<Mutex<Vec<(ElementId, &'static str)>>>,
}

impl DispatchObserver for RecordingObserver {
    fn record(
        &mut self,
        element_id: ElementId,
        _channel: DispatchChannel,
        event_kind: &'static str,
    ) {
        self.log
            .lock()
            .expect("dispatch log mutex poisoned")
            .push((element_id, event_kind));
    }
}

/// A stationary pointer rests on a genuinely-hovered interactive element
/// (element A: a `RectView` with a distinct `Crosshair` cursor) while an
/// UNRELATED sibling — a `TextView` bound to a 1Hz "clock" `Observable`
/// (element B) — rebuilds every tick.
///
/// The precise-invalidation contract: across every `tree_changed` clock tick
/// the hovered element's CACHED hover path must survive the rebuild itself
/// (not be nulled then restored). We observe the state between `rebuild()` and
/// `layout()` — the real window the over-broad clear opens — and assert the
/// cached path still resolves to element A. We additionally assert end-of-frame
/// that the cursor stays `Crosshair` and that NO `MouseLeft` / `PointerEntered`
/// is dispatched after the initial hover enter.
#[test]
fn hovered_element_path_survives_unrelated_clock_tick_rebuild() {
    let (handle, tx) = test_runtime_and_channel();

    // The "clock": a once-per-second Observable owned by the scope around the
    // VStack, rebuilding the second child's text every tick. The hovered
    // RectView has no dependency of its own, so its subtree is dirty-skipped
    // while the scope still reports a changed frame.
    let tick = Observable::new(0u32);
    let tick_for_view = tick.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let n = ctx.read(&tick_for_view);
                Box::new(VStack::new((
                    RectView::new()
                        .size(120.0, 40.0)
                        .cursor(CursorStyle::Crosshair),
                    TextView::new(format!("12:00:{n:02}")),
                ))) as Box<dyn AnyView>
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    // Record every per-element dispatch so we can assert the leave/enter
    // sequence across the ticks.
    let log: Arc<Mutex<Vec<(ElementId, &'static str)>>> = Arc::new(Mutex::new(Vec::new()));
    container.set_dispatch_observer(Box::new(RecordingObserver {
        log: Arc::clone(&log),
    }));

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Genuinely hover element A: a real MouseMoved onto the rect (laid out
    // first, at the top). This resolves the Crosshair cursor, sets the hovered
    // id, and caches the hover path.
    container.handle_input(moved(20.0, 20.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Crosshair,
        "precondition: a real MouseMoved over the rect resolves the Crosshair cursor",
    );
    let hovered_id = container
        .interaction_state()
        .hovered()
        .expect("precondition: the rect must be hovered after MouseMoved");

    // Drop everything dispatched up to and including the initial hover enter:
    // we only care about what the *clock ticks* dispatch from here on.
    log.lock().expect("dispatch log mutex poisoned").clear();

    // The clock ticks. The pointer does NOT move. Each tick is a genuine
    // `tree_changed` rebuild of an UNRELATED sibling.
    for tick_n in 1..=3u32 {
        tick.set(tick_n);

        // The 1Hz rebuild. After it (and BEFORE layout), the over-broad
        // invalidation in `finalize_rebuild` nulls the global hover path even
        // though the hovered rect was dirty-skipped and still sits at the same
        // place. Precise invalidation must instead keep the cached path live
        // and pointing at the (still-resolvable) hovered element.
        container.rebuild();

        // The tests module is a descendant of `container`, so it can read the
        // private `hover` field and the `pub(super)` `path_for_id` directly —
        // no production accessor needed.
        let cached_path = container
            .hover
            .path()
            .map(<[usize]>::to_vec)
            .unwrap_or_else(|| {
                panic!(
                    "tick {tick_n}: an unrelated sibling rebuild nulled the hovered element's \
                 cached hover path — finalize_rebuild must use precise invalidation and keep \
                 the still-resolvable hover live"
                )
            });
        let resolved = container.path_for_id(hovered_id).map(<[usize]>::to_vec);
        assert_eq!(
            Some(cached_path.clone()),
            resolved,
            "tick {tick_n}: the cached hover path must point at the still-hovered element after \
             an unrelated rebuild",
        );

        container.layout();

        // End-of-frame: cursor stays the rect's Crosshair (never a drop to
        // Default) and the same element is still hovered.
        assert_eq!(
            container.interaction_state().current_cursor(),
            CursorStyle::Crosshair,
            "tick {tick_n}: hovered rect's cursor must not flicker to Default on an unrelated \
             sibling rebuild",
        );
        assert_eq!(
            container.interaction_state().hovered(),
            Some(hovered_id),
            "tick {tick_n}: the hovered rect must remain hovered across an unrelated rebuild",
        );
    }

    // NO MouseLeft / PointerEntered was dispatched to ANY element after the
    // initial enter. The rect's subtree was dirty-skipped and the pointer
    // never moved, so a stable hover must produce zero synthesized hover
    // transitions. A spurious leave/enter is the background flicker.
    let recorded = log.lock().expect("dispatch log mutex poisoned").clone();
    let spurious: Vec<_> = recorded
        .iter()
        .filter(|(_, kind)| *kind == "MouseLeft" || *kind == "PointerEntered")
        .collect();
    assert!(
        spurious.is_empty(),
        "no MouseLeft/PointerEntered should be dispatched for a stationary hover across \
         unrelated clock-tick rebuilds, but got: {spurious:?}",
    );
}
