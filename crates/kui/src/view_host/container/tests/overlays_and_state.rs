//! Container state inspection and declarative overlay sync (modals, popups, reactive rebuilds).

use super::*;
use crate::component::data::LifecycleScope;
use crate::component::layout::Frame;

fn controlled_popup_container() -> (ViewContainer, Observable<bool>) {
    let (handle, tx) = test_runtime_and_channel();
    let shown = Observable::new(false);
    let view_shown = shown.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            RectView::new()
                .size(120.0, 40.0)
                .with_popup(ctx.read(&view_shown), || {
                    TextView::new("overlay").frame_size(160.0, 32.0)
                })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 240.0));
    container.rebuild();
    container.layout();
    (container, shown)
}

#[test]
fn overlay_structure_preserves_live_user_capture_and_prunes_removed_owner_ids() {
    let (mut container, shown) = controlled_popup_container();
    let user_id = container
        .id_to_path
        .iter()
        .find_map(|(id, path)| (path.as_ref() == [0]).then_some(*id))
        .expect("user root id");
    container.interaction_state_mut().request_capture(user_id);

    shown.set(true);
    container.rebuild();
    container.layout();
    let owner_ids = container.layout_owner_node_ids_snapshot();
    let overlay_owned_ids: rustc_hash::FxHashSet<_> = container
        .id_to_path
        .iter()
        .filter_map(|(id, path)| {
            (path.first() == Some(&1) && path.len() > 1 && owner_ids.contains(id)).then_some(*id)
        })
        .collect();
    assert!(!overlay_owned_ids.is_empty());
    let removed_target = *overlay_owned_ids.iter().next().expect("overlay target");
    let removed_path: LatchedPath = container.id_to_path[&removed_target]
        .iter()
        .copied()
        .collect();
    let sequence_id = WheelSequenceId(77);
    container.pointer_gesture_latch = Some(PointerGestureLatch {
        source: GestureSource::Wheel(sequence_id),
        target_id: removed_target,
        path: removed_path.clone(),
    });
    container.momentum_handoff_candidate = Some(MomentumHandoffCandidate {
        sequence_id,
        target_id: removed_target,
        path: removed_path.clone(),
        deadline: std::time::Instant::now(),
    });
    container.active_momentum_target = Some(ActiveMomentumTarget {
        sequence_id,
        target_id: removed_target,
        path: removed_path,
    });

    shown.set(false);
    container.rebuild();

    assert_eq!(container.interaction_state().captured(), Some(user_id));
    assert!(container.pointer_gesture_latch.is_none());
    assert!(container.momentum_handoff_candidate.is_none());
    assert!(container.active_momentum_target.is_none());
    let pruned_owner = container.layout_owner_node_ids_snapshot();
    assert!(overlay_owned_ids.is_disjoint(&pruned_owner));
    assert!(
        overlay_owned_ids
            .iter()
            .all(|id| !container.id_to_path.contains_key(id)),
    );
    assert_eq!(
        container.spatial_geometry_authority,
        SpatialGeometryAuthority::AwaitingLayout,
    );
}

#[test]
fn resize_plus_overlay_structure_still_forces_full_layout() {
    let (mut container, shown) = controlled_popup_container();
    let baseline = container.full_relayout_passes();

    shown.set(true);
    container.resize(Size::new(640.0, 360.0));
    container.rebuild();
    container.layout();

    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    assert_eq!(container.full_relayout_passes(), baseline + 1);
}

#[test]
fn main_tree_structure_plus_overlay_structure_still_forces_full_layout() {
    use crate::component::data::If;

    let (handle, tx) = test_runtime_and_channel();
    let swap_main = Observable::new(false);
    let show_overlay = Observable::new(false);
    let view_swap_main = swap_main.clone();
    let view_show_overlay = show_overlay.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            If::new(
                ctx.read(&view_swap_main),
                TextView::new("new main"),
                RectView::new().size(80.0, 30.0),
            )
            .with_popup(ctx.read(&view_show_overlay), || {
                TextView::new("overlay").frame_size(160.0, 32.0)
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 240.0));
    container.rebuild();
    container.layout();
    let baseline = container.full_relayout_passes();

    swap_main.set(true);
    show_overlay.set(true);
    container.rebuild();
    container.layout();

    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    assert_eq!(container.full_relayout_passes(), baseline + 1);
}

#[test]
fn test_container_environment_access() {
    let container = test_container();
    let _env = container.environment();
}

#[test]
fn test_container_environment_mut_access() {
    let mut container = test_container();
    let _env = container.environment_mut();
}

#[test]
fn test_container_overlay_layer_access() {
    let mut container = test_container();
    container.rebuild();
    assert!(container.overlay_layer().expect("layer").is_empty());
}

#[test]
fn test_container_overlay_layer_mut_access() {
    let mut container = test_container();
    container.rebuild();
    let _layer = container.overlay_layer_mut().expect("layer");
}

#[test]
fn test_container_dirty_registry() {
    let container = test_container();
    let registry = container.dirty_registry();

    // Should not have any dirty elements initially
    assert!(!registry.has_dirty());
}

#[test]
fn test_container_interaction_state() {
    let container = test_container();
    let state = container.interaction_state();

    // Should not have any hovered/focused elements initially
    assert!(state.hovered().is_none());
    assert!(state.focused().is_none());
}

#[test]
fn capture_and_release_event_results_request_redraw() {
    // Per ADR-008, the redraw signal coalesces within a frame: repeated
    // `request_redraw` calls before the scheduler cycles produce at most
    // one wake. The container schedules a frame on both event outcomes,
    // but the second `schedule_frame` is a no-op because
    // `has_scheduled_frame` is already set.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, mut rx) = tokio_mpsc::channel(4);
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty));
    let mut container = ViewContainer::new(view_factory, runtime.handle().clone(), tx);

    container.apply_event_result(&EventOutcome::capture_current(&EventContext::test_default()));
    container.apply_event_result(&EventOutcome::release());

    // One wake total: the two event results coalesce.
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());
}

#[test]
fn accessibility_only_event_result_requests_frame_without_layout() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, mut rx) = tokio_mpsc::channel(4);
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty));
    let mut container = ViewContainer::new(view_factory, runtime.handle().clone(), tx);
    let needs_layout_before = container.needs_layout();

    container.apply_event_result(&crate::component::EventOutcome::accessibility());

    assert!(rx.try_recv().is_ok());
    assert_eq!(container.needs_layout(), needs_layout_before);
}

#[test]
fn test_container_syncs_declarative_modal_overlay() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Empty.with_modal(true, || Empty)));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();

    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay()
    );
}

fn center_of_labeled_button(container: &mut ViewContainer, label: &str) -> Point {
    let update = container.accessibility_tree_update();
    let bounds = update
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.role() == accesskit::Role::Button && node.label() == Some(label))
                .then(|| node.bounds())
        })
        .flatten()
        .unwrap_or_else(|| panic!("button {label:?} must carry window-space accessibility bounds"));
    Point::new(
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    )
}

#[test]
fn transparent_full_window_provider_carrier_preserves_underlay_and_modal_input() {
    use crate::component::layout::ZStack;

    let modal_open = Observable::new(false);
    let underlay_hover_enters = Arc::new(AtomicUsize::new(0));
    let underlay_taps = Arc::new(AtomicUsize::new(0));
    let modal_taps = Arc::new(AtomicUsize::new(0));
    let modal_dismissals = Arc::new(AtomicUsize::new(0));

    let view_factory: ViewFactory = Box::new({
        let modal_open = modal_open.clone();
        let underlay_hover_enters = Arc::clone(&underlay_hover_enters);
        let underlay_taps = Arc::clone(&underlay_taps);
        let modal_taps = Arc::clone(&modal_taps);
        let modal_dismissals = Arc::clone(&modal_dismissals);
        move || {
            let watched_modal_open = modal_open.clone();
            let modal_open_for_dismiss = modal_open.clone();
            let underlay_hover_enters = Arc::clone(&underlay_hover_enters);
            let underlay_taps = Arc::clone(&underlay_taps);
            let modal_taps = Arc::clone(&modal_taps);
            let modal_dismissals = Arc::clone(&modal_dismissals);

            Box::new(ZStack::new((
                RectView::filled(Color::BLACK)
                    .size(800.0, 600.0)
                    .on_hover(move |is_hovered| {
                        if is_hovered {
                            underlay_hover_enters.fetch_add(1, Ordering::SeqCst);
                        }
                    })
                    .on_tap(move || {
                        underlay_taps.fetch_add(1, Ordering::SeqCst);
                    }),
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let is_open = ctx.read(&watched_modal_open);
                    let modal_taps_for_content = Arc::clone(&modal_taps);
                    let modal_open_for_dismiss = modal_open_for_dismiss.clone();
                    let modal_dismissals = Arc::clone(&modal_dismissals);

                    RectView::new()
                        .with_modal_scrim(is_open, Color::rgba(0, 0, 0, 160), move || {
                            let modal_taps = Arc::clone(&modal_taps_for_content);
                            Button::text("Modal action").on_click(move || {
                                modal_taps.fetch_add(1, Ordering::SeqCst);
                            })
                        })
                        .dismiss_on_backdrop(true)
                        .on_dismiss(move || {
                            modal_dismissals.fetch_add(1, Ordering::SeqCst);
                            modal_open_for_dismiss.set(false);
                        })
                })
                .allows_hit_testing(false),
            )))
        }
    });

    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    assert!(container.overlay_layer().expect("layer").is_empty());
    let underlay_point = Point::new(40.0, 40.0);
    let expected_underlay_id = container
        .hit_test_interactive(underlay_point)
        .map(|hit| hit.id)
        .expect("the transparent carrier must expose the underlay hit target");

    container.handle_input(InputEvent::MouseMoved {
        x: underlay_point.x,
        y: underlay_point.y,
        timestamp: EventTimestamp::now(),
    });
    assert_eq!(
        container.interaction_state().hovered(),
        Some(expected_underlay_id),
        "the full-window provider carrier must not replace the underlay hover target",
    );
    assert_eq!(underlay_hover_enters.load(Ordering::SeqCst), 1);

    click_left(&mut container, underlay_point.x, underlay_point.y);
    assert_eq!(
        underlay_taps.load(Ordering::SeqCst),
        1,
        "the hidden provider must pass clicks through its full-window carrier",
    );

    modal_open.set(true);
    container.rebuild();
    container.layout();
    assert!(
        container
            .overlay_layer()
            .expect("layer")
            .has_blocking_overlay(),
        "the pointer-transparent provider must still mount its modal in the overlay layer",
    );

    let modal_action_center = center_of_labeled_button(&mut container, "Modal action");

    click_left(&mut container, modal_action_center.x, modal_action_center.y);
    assert_eq!(
        modal_taps.load(Ordering::SeqCst),
        1,
        "carrier transparency must not leak into separately mounted modal content",
    );
    assert_eq!(
        underlay_taps.load(Ordering::SeqCst),
        1,
        "the modal barrier must keep clicks from reaching the underlay",
    );

    click_left(&mut container, 10.0, 10.0);
    assert_eq!(
        modal_dismissals.load(Ordering::SeqCst),
        1,
        "the separately mounted modal backdrop must remain interactive",
    );
    assert_eq!(
        underlay_taps.load(Ordering::SeqCst),
        1,
        "the dismissing backdrop click must not leak through to the underlay",
    );
    assert!(container.overlay_layer().expect("layer").is_empty());
}

#[test]
fn test_container_syncs_declarative_popup_overlay() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            TextView::new("Search")
                .frame_size(120.0, 30.0)
                .with_popup(true, || {
                    ScrollView::vertical(VStack::new((
                        TextView::new("AAPL").frame_height(24.0),
                        TextView::new("NVDA").frame_height(24.0),
                        TextView::new("MSFT").frame_height(24.0),
                    )))
                    .frame_size(160.0, 48.0)
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("layer");
    assert_eq!(layer.len(), 1);
    assert!(!layer.has_blocking_overlay());
    assert!(matches!(layer.entries()[0].kind, OverlayKind::Popup { .. }));
}

#[test]
fn test_container_updates_active_popup_content_after_factory_rebuild() {
    let query = Observable::new("s".to_string());
    let watched_query = query.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let current_query = ctx.read(&watched_query);
                let popup_text = format!("Searching {current_query}");
                Box::new(
                    TextView::new("Search")
                        .frame_size(120.0, 30.0)
                        .with_popup(true, move || {
                            TextView::new(popup_text.clone()).frame_size(160.0, 32.0)
                        }),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert!(primitive_contains_text(container.render(), "Searching s"));

    query.set("spy".to_string());
    container.rebuild();
    container.layout();
    let primitives = container.render();

    assert!(primitive_contains_text(primitives, "Searching spy"));
    assert!(!primitive_contains_text(primitives, "Searching s"));
}

#[test]
fn user_root_type_replacement_deep_unmounts_old_tree_and_mounts_new_tree_once() {
    let show_replacement = Observable::new(false);
    let watched_replacement = show_replacement.clone();
    let revision = Observable::new(0_u32);
    let watched_revision = revision.clone();
    let old_root_mounts = Arc::new(AtomicUsize::new(0));
    let old_root_unmounts = Arc::new(AtomicUsize::new(0));
    let old_child_mounts = Arc::new(AtomicUsize::new(0));
    let old_child_unmounts = Arc::new(AtomicUsize::new(0));
    let new_child_mounts = Arc::new(AtomicUsize::new(0));
    let new_child_unmounts = Arc::new(AtomicUsize::new(0));

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new({
        let old_root_mounts = Arc::clone(&old_root_mounts);
        let old_root_unmounts = Arc::clone(&old_root_unmounts);
        let old_child_mounts = Arc::clone(&old_child_mounts);
        let old_child_unmounts = Arc::clone(&old_child_unmounts);
        let new_child_mounts = Arc::clone(&new_child_mounts);
        let new_child_unmounts = Arc::clone(&new_child_unmounts);
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let _revision = ctx.read(&watched_revision);
                DynView::new({
                    if ctx.read(&watched_replacement) {
                        let new_child = LifecycleScope::new(Empty)
                            .on_mount({
                                let mounts = Arc::clone(&new_child_mounts);
                                move |_| {
                                    mounts.fetch_add(1, Ordering::SeqCst);
                                }
                            })
                            .on_unmount({
                                let unmounts = Arc::clone(&new_child_unmounts);
                                move |_| {
                                    unmounts.fetch_add(1, Ordering::SeqCst);
                                }
                            });
                        Box::new(Frame::new(new_child))
                    } else {
                        let old_child = LifecycleScope::new(Empty)
                            .on_mount({
                                let mounts = Arc::clone(&old_child_mounts);
                                move |_| {
                                    mounts.fetch_add(1, Ordering::SeqCst);
                                }
                            })
                            .on_unmount({
                                let unmounts = Arc::clone(&old_child_unmounts);
                                move |_| {
                                    unmounts.fetch_add(1, Ordering::SeqCst);
                                }
                            });
                        let old_root = LifecycleScope::new(old_child)
                            .on_mount({
                                let mounts = Arc::clone(&old_root_mounts);
                                move |_| {
                                    mounts.fetch_add(1, Ordering::SeqCst);
                                }
                            })
                            .on_unmount({
                                let unmounts = Arc::clone(&old_root_unmounts);
                                move |_| {
                                    unmounts.fetch_add(1, Ordering::SeqCst);
                                }
                            });
                        Box::new(old_root)
                    }
                })
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.rebuild();
    assert_eq!(old_root_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(old_child_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(old_root_unmounts.load(Ordering::SeqCst), 0);
    assert_eq!(old_child_unmounts.load(Ordering::SeqCst), 0);
    assert_eq!(new_child_mounts.load(Ordering::SeqCst), 0);

    show_replacement.set(true);
    assert!(container.rebuild());

    assert_eq!(old_root_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(old_child_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(new_child_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(new_child_unmounts.load(Ordering::SeqCst), 0);

    revision.set(1);
    assert!(
        container.rebuild(),
        "mount-once must be checked across a real same-type reactive reconcile",
    );
    assert_eq!(old_root_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(old_child_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(new_child_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(new_child_unmounts.load(Ordering::SeqCst), 0);
}

/// Audit B1 — the multi-window shape at the production layer: TWO real
/// `ViewContainer`s (each constructing its own `DirtyRegistry`) whose
/// retained reactive scopes read ONE shared `Observable`. A single `set()`
/// must re-render BOTH containers with the new value.
///
/// Under the pre-B1 `OnceLock` binding the observable bound whichever
/// registry touched it first, so the second container's factory was
/// marked into the FIRST container's registry: window B never saw its
/// dirty mark and rendered the stale value forever.
#[test]
fn test_two_containers_reading_one_observable_both_rerender_on_set() {
    let shared = Observable::new("alpha".to_string());

    let make_container = |obs: Observable<String>| {
        let (handle, tx) = test_runtime_and_channel();
        let view_factory: ViewFactory = Box::new(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let value = ctx.read(&obs);
                    Box::new(TextView::new(format!("Value {value}")).frame_size(160.0, 30.0))
                })
            }))
        });
        ViewContainer::new(view_factory, handle, tx)
    };
    let mut container_a = make_container(shared.clone());
    let mut container_b = make_container(shared.clone());
    for container in [&mut container_a, &mut container_b] {
        container.resize(Size::new(400.0, 300.0));
        container.rebuild();
        container.layout();
        assert!(primitive_contains_text(container.render(), "Value alpha"));
    }

    shared.set("omega".to_string());

    for (name, container) in [("A", &mut container_a), ("B", &mut container_b)] {
        container.rebuild();
        container.layout();
        let primitives = container.render();
        assert!(
            primitive_contains_text(primitives, "Value omega"),
            "container {name} must re-render the shared observable's new value"
        );
        assert!(
            !primitive_contains_text(primitives, "Value alpha"),
            "container {name} must not keep rendering the stale value"
        );
    }
}

#[test]
fn test_container_updates_active_popup_content_after_binding_write() {
    let captured_query: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let captured_query_for_view = captured_query.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let query = ctx.state(0, || "s".to_string());
                *captured_query_for_view.lock() = Some(query.clone());
                let popup_query = ctx.read(&query).unwrap_or_default();
                Box::new(TextView::new("Search").frame_size(120.0, 30.0).with_popup(
                    true,
                    move || {
                        let text = format!("Searching {popup_query}");
                        VStack::new((TextView::new(text).padding_symmetric(12.0, 10.0),))
                            .padding(4.0)
                            .frame_width(160.0)
                            .background(
                                RectView::new()
                                    .fill(Color::BLACK)
                                    .stroke(Stroke::new(Color::WHITE, 1.0))
                                    .corner_radius(7.0),
                            )
                    },
                ))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert!(primitive_contains_text(container.render(), "Searching s"));

    captured_query
        .lock()
        .as_ref()
        .expect("query binding should be captured")
        .set("spy".to_string());
    assert!(
        container.rebuild(),
        "the query binding must dirty its exact scope"
    );
    container.layout();
    let primitives = container.render();

    assert!(primitive_contains_text(primitives, "Searching spy"));
    assert!(!primitive_contains_text(primitives, "Searching s"));
}

#[test]
fn repaint_boundary_emits_slice_annotation_in_recorded_stream() {
    // End-to-end verification that RenderContext::with_repaint_boundary
    // is plumbed through ViewContainer::render_recorded.
    use crate::component::VisualModifiers;
    use crate::component::primitives::RectView;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::filled(Color::rgb(0x88, 0xcc, 0x66))
                .size(120.0, 60.0)
                .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let size = Size::new(400.0, 300.0);
    container.environment_mut().insert(TextMeasurer::new());
    container.resize(size);
    container.rebuild();
    container.layout();

    let recorded = container.render_recorded();
    assert!(
        !recorded.is_empty(),
        "boundary-wrapped rect must emit primitives"
    );
    let slices = recorded.boundary_slices();
    assert_eq!(
        slices.len(),
        1,
        "expected exactly one RepaintBoundary slice in recorded stream, got {slices:?}"
    );
    let slice = slices[0];
    assert_eq!(slice.start, 0);
    assert_eq!(slice.end, recorded.len());
    assert!(
        !slice.is_empty(),
        "boundary slice must span at least one primitive"
    );
}

#[test]
fn repaint_boundary_segmented_diff_emits_zero_damage_on_cache_hit() {
    // End-to-end Phase 1 verification: a stable RepaintBoundary
    // produces a cache-hit slice on the second frame, and the
    // segmented damage diff contributes zero damage for it.
    use crate::component::VisualModifiers;
    use crate::component::primitives::RectView;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::filled(Color::rgb(0x88, 0xcc, 0x66))
                .size(120.0, 60.0)
                .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let size = Size::new(400.0, 300.0);
    container.environment_mut().insert(TextMeasurer::new());
    container.resize(size);
    container.rebuild();
    container.layout();

    // First frame populates the boundary's primitive cache.
    let mut damage = PrimitiveDamageTracker::with_text_measurer(TextMeasurer::new());
    damage.replace_recorded(container.render_recorded());

    // Second frame: no state changes. Cache invariant should hold
    // and the slice should report cache_hit = true.
    let recorded = container.render_recorded();
    let slices = recorded.boundary_slices();
    assert_eq!(slices.len(), 1, "expected one boundary slice");
    assert!(
        slices[0].cache_hit,
        "second-frame slice for a stable boundary must report cache_hit = true, got {:?}",
        slices[0],
    );

    let damage = damage.diff_recorded_and_replace(recorded, size);
    assert!(
        damage.is_empty(),
        "segmented diff over a cache-hit slice must contribute zero damage; got {:?}",
        damage.rects(),
    );
}

#[test]
fn repaint_boundary_emits_layer_tree_with_picture_leaf_per_boundary() {
    // Phase 3: a `RepaintBoundary` submits an `Arc<Layer>` to the
    // RenderContext, and `recorded_primitives().layer_tree()` exposes
    // a root `Container` whose only child is the boundary's
    // `Picture` leaf.
    use crate::component::VisualModifiers;
    use crate::component::primitives::RectView;
    use crate::render::LayerContent;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::filled(Color::rgb(0x88, 0xcc, 0x66))
                .size(120.0, 60.0)
                .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let size = Size::new(400.0, 300.0);
    container.environment_mut().insert(TextMeasurer::new());
    container.resize(size);
    container.rebuild();
    container.layout();

    let recorded = container.render_recorded();
    let layer_tree = recorded
        .layer_tree()
        .expect("a scene with at least one RepaintBoundary must emit a layer tree");
    match &layer_tree.content {
        LayerContent::Container { children } => {
            assert_eq!(
                children.len(),
                1,
                "expected exactly one boundary leaf in the root container, got {}",
                children.len()
            );
            match &children[0].content {
                LayerContent::Picture { primitives, .. } => {
                    assert!(
                        !primitives.is_empty(),
                        "boundary picture must wrap at least one primitive"
                    );
                }
                other => panic!("expected Picture leaf, got {other:?}"),
            }
        }
        other => panic!("expected Container root, got {other:?}"),
    }
}

#[test]
fn repaint_boundary_layer_tree_arc_ptr_eq_across_stable_frames() {
    // Phase 3 end-to-end: a stable boundary must return the **same**
    // `Arc<Layer>` across frames so `LayerTreeDiffer` short-circuits
    // via `Arc::ptr_eq` and contributes zero damage.
    use crate::component::VisualModifiers;
    use crate::component::primitives::RectView;
    use crate::render::LayerContent;
    use crate::render::LayerTreeDiffer;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::filled(Color::rgb(0x88, 0xcc, 0x66))
                .size(120.0, 60.0)
                .repaint_boundary(),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let size = Size::new(400.0, 300.0);
    container.environment_mut().insert(TextMeasurer::new());
    container.resize(size);
    container.rebuild();
    container.layout();

    // Frame 1: capture the boundary's picture-leaf Arc.
    let first_leaf = {
        let recorded = container.render_recorded();
        let root = recorded.layer_tree().expect("frame 1 layer tree present");
        match &root.content {
            LayerContent::Container { children } => Arc::clone(&children[0]),
            _ => panic!("expected Container root on frame 1"),
        }
    };

    // Frame 2: the cache must replay, and the picture-leaf Arc must
    // be the SAME pointer.
    let second_leaf = {
        let recorded = container.render_recorded();
        let root = recorded.layer_tree().expect("frame 2 layer tree present");
        match &root.content {
            LayerContent::Container { children } => Arc::clone(&children[0]),
            _ => panic!("expected Container root on frame 2"),
        }
    };
    assert!(
        Arc::ptr_eq(&first_leaf, &second_leaf),
        "RepaintBoundary cache must return the same Arc<Layer> on cache hit"
    );

    // And the differ should report zero damage + one ptr_eq hit
    // when fed both frames' roots.
    let mut differ = LayerTreeDiffer::new();
    let _ = differ.diff(container.render_recorded().layer_tree().unwrap());
    let damage = differ.diff(container.render_recorded().layer_tree().unwrap());
    assert!(
        damage.is_empty(),
        "stable layer tree must contribute zero damage; got {damage:?}",
    );
    assert!(
        differ.last_stats().ptr_eq_hits >= 1,
        "differ must report at least one Arc::ptr_eq short-circuit, got {:?}",
        differ.last_stats(),
    );
}

#[test]
fn primitive_damage_covers_active_popup_text_after_binding_write() {
    let captured_query: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let captured_query_for_view = captured_query.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let query = ctx.state(0, || "s".to_string());
                *captured_query_for_view.lock() = Some(query.clone());
                let popup_query = ctx.read(&query).unwrap_or_default();
                Box::new(TextView::new("Search").frame_size(120.0, 30.0).with_popup(
                    true,
                    move || {
                        let text = format!("Searching {popup_query}");
                        VStack::new((TextView::new(text).padding_symmetric(12.0, 10.0),))
                            .padding(4.0)
                            .frame_width(160.0)
                            .background(
                                RectView::new()
                                    .fill(Color::BLACK)
                                    .stroke(Stroke::new(Color::WHITE, 1.0))
                                    .corner_radius(7.0),
                            )
                    },
                ))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let size = Size::new(800.0, 600.0);
    container.environment_mut().insert(TextMeasurer::new());
    container.resize(size);
    container.rebuild();
    container.layout();

    let mut damage = PrimitiveDamageTracker::with_text_measurer(TextMeasurer::new());
    damage.replace_recorded(container.render_recorded());

    captured_query
        .lock()
        .as_ref()
        .expect("query binding should be captured")
        .set("spy".to_string());
    assert!(
        container.rebuild(),
        "the query binding must dirty its exact scope"
    );
    container.layout();
    let recorded = container.render_recorded();
    assert!(primitive_contains_text(
        recorded.primitives(),
        "Searching spy"
    ));

    let damage = damage.diff_recorded_and_replace(recorded, size);
    assert!(
        damage
            .rects()
            .iter()
            .any(|rect| rect.intersects(&Rect::from_xywh(0.0, 30.0, 180.0, 80.0))),
        "damage should include the popup text region, got {:?}",
        damage.rects()
    );
}

#[test]
fn test_container_updates_dyn_popup_content_after_binding_write() {
    let captured_query: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let captured_query_for_view = captured_query.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let query = ctx.state(0, || "s".to_string());
                *captured_query_for_view.lock() = Some(query.clone());
                let popup_query = ctx.read(&query).unwrap_or_default();
                Box::new(TextView::new("Search").frame_size(120.0, 30.0).with_popup(
                    true,
                    move || {
                        let content: Box<dyn AnyView> = Box::new(
                            TextView::new(format!("Searching {popup_query}"))
                                .padding_symmetric(12.0, 10.0)
                                .frame_width(152.0),
                        );
                        VStack::new((DynView::new(content),))
                            .padding(4.0)
                            .frame_width(160.0)
                            .background(
                                RectView::new()
                                    .fill(Color::BLACK)
                                    .stroke(Stroke::new(Color::WHITE, 1.0))
                                    .corner_radius(7.0),
                            )
                    },
                ))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert!(primitive_contains_text(container.render(), "Searching s"));

    captured_query
        .lock()
        .as_ref()
        .expect("query binding should be captured")
        .set("spy".to_string());
    assert!(
        container.rebuild(),
        "the query binding must dirty its exact scope"
    );
    container.layout();
    let primitives = container.render();

    assert!(primitive_contains_text(primitives, "Searching spy"));
    assert!(!primitive_contains_text(primitives, "Searching s"));
}

#[test]
fn test_outside_click_dismisses_non_blocking_popup_and_runs_on_dismiss() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let dismissed = Arc::clone(&dismissed);
        move || {
            Box::new(
                TextView::new("Search")
                    .frame_size(120.0, 30.0)
                    .with_popup(true, || TextView::new("AAPL").frame_size(160.0, 32.0))
                    .on_dismiss({
                        let dismissed = Arc::clone(&dismissed);
                        move || dismissed.store(true, Ordering::SeqCst)
                    }),
            )
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 400.0,
        y: 400.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        dismissed.load(Ordering::SeqCst),
        "outside click must dismiss the popup"
    );
}

#[test]
fn outside_click_does_not_dismiss_popup_while_topology_awaits_layout() {
    let (handle, tx) = test_runtime_and_channel();
    let dismissed = Arc::new(AtomicBool::new(false));
    let swapped = Observable::new(false);
    let factory_dismissed = Arc::clone(&dismissed);
    let factory_swapped = swapped.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let swapped = ctx.read(&factory_swapped);
                let dismissed = Arc::clone(&factory_dismissed);
                let anchor: Box<dyn AnyView> = Box::new(
                    TextView::new("Search")
                        .frame_size(120.0, 30.0)
                        .with_popup(true, || TextView::new("AAPL").frame_size(160.0, 32.0))
                        .on_dismiss(move || dismissed.store(true, Ordering::SeqCst))
                        .key("anchor"),
                );
                let filler: Box<dyn AnyView> = Box::new(TextView::new("filler").key("filler"));
                if swapped {
                    Box::new(HStack::new(vec![filler, anchor]))
                } else {
                    Box::new(HStack::new(vec![anchor, filler]))
                }
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);

    swapped.set(true);
    container.rebuild();
    assert_eq!(
        container.spatial_geometry_authority,
        SpatialGeometryAuthority::AwaitingLayout,
        "the keyed reorder must reject positional geometry before layout",
    );

    let outside_press = InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 700.0,
        y: 500.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    };
    container.handle_input(outside_press.clone());
    assert!(
        !dismissed.load(Ordering::SeqCst),
        "a positional safe miss must not run the popup's outside-dismiss callback",
    );
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "the popup must remain mounted while outside geometry is unavailable",
    );

    container.layout();
    container.handle_input(outside_press);
    assert!(
        dismissed.load(Ordering::SeqCst),
        "the same authoritative outside press must dismiss after layout",
    );
}

#[test]
fn popup_provider_inside_modal_content_is_collected() {
    // Audit C-019 behavior pin: overlay content lives in the unified
    // reconciler tree (host -> layer -> overlay subtrees), so a popup
    // provider mounted INSIDE another overlay's content must have its
    // requests collected exactly like a user-view provider. The
    // registry fast path must not lose providers mounted through the
    // overlay layer's `show`/`update_overlay` paths.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Empty.with_modal(true, || {
            TextView::new("inner anchor")
                .frame_size(120.0, 30.0)
                .with_popup(true, || {
                    TextView::new("nested popup").frame_size(160.0, 32.0)
                })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(800.0, 600.0));
    // Frame 1: sync shows the modal and mounts its content subtree
    // (which contains the popup provider).
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);

    // Frame 2: the collection pass must now find the popup provider
    // inside the mounted modal content and show the nested popup.
    container.rebuild();
    container.layout();

    let layer = container.overlay_layer().expect("layer");
    assert_eq!(
        layer.len(),
        2,
        "popup provider inside modal content must be collected \
         (modal + nested popup)"
    );
    assert!(
        layer
            .entries()
            .iter()
            .any(|entry| matches!(entry.kind, OverlayKind::Popup { .. })),
        "one of the two overlays must be the nested popup"
    );

    // Steady state: the nested provider keeps being collected.
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 2);
}
